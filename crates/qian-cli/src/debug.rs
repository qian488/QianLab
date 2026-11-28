use qian_frontend::{compile_with_debug, DebugInfo};
use qian_vm::{
    escape_json, value_to_json, Builtin, Bytecode, Execution, Instruction, Value, Vm, VmError,
};
use std::collections::HashSet;
use std::io::{self, BufRead, Write};

mod trace;

pub fn run(path: &str, json: bool) -> Result<(), (i32, String)> {
    let (bytecode, debug) = if json {
        let (bytecode, debug) = compile_with_debug(&super::read_source(path)?)
            .map_err(|error| super::source_error(path, error))?;
        (bytecode, Some(debug))
    } else {
        (super::load_source(path)?, None)
    };
    session(
        &bytecode,
        debug.as_ref(),
        io::stdin().lock(),
        io::stdout().lock(),
    )
    .map_err(|error| (2, error.to_string()))
}

pub fn run_events(bytecode: &Bytecode, mut writer: impl Write) -> Result<(), (i32, String)> {
    let mut execution = Execution::start(bytecode).map_err(super::runtime_error)?;
    let mut vm = Vm::default();
    loop {
        if step_and_write(&mut execution, &mut vm, &mut writer, true)
            .map_err(|error| (2, error.to_string()))?
            .map_err(super::runtime_error)?
            .is_some()
        {
            return writer.flush().map_err(|error| (2, error.to_string()));
        }
    }
}

fn session(
    bytecode: &Bytecode,
    debug: Option<&DebugInfo>,
    reader: impl BufRead,
    mut writer: impl Write,
) -> io::Result<()> {
    let json = debug.is_some();
    let sources = debug.map(|debug| trace::SourceMap::new(bytecode, debug));
    let mut execution = Execution::start(bytecode).map_err(io::Error::other)?;
    let mut vm = Vm::default();
    let console = bytecode.functions.iter().any(|function| {
        function.code.iter().any(|instruction| match instruction {
            Instruction::Builtin(Builtin::Buttons | Builtin::Frame) => true,
            Instruction::Render(kind, _) => matches!(kind.as_str(), "screen" | "pixel"),
            _ => false,
        })
    });
    if console {
        super::replay::configure_console(&mut vm);
    }
    let mut breakpoints = HashSet::new();
    let mut status = "paused";
    let mut error = None;
    let mut buttons = 0;
    let mut frame_start = 0;
    if !json {
        writeln!(
            writer,
            "Commands: step, frame [buttons], continue, break <function>:<pc>, quit"
        )?;
    }
    write_state(&mut writer, &execution, status, None, json, console)?;

    for line in reader.lines() {
        let line = line?;
        let command = line.trim();
        if command == "quit" {
            break;
        }
        if status != "paused" {
            write_state(
                &mut writer,
                &execution,
                status,
                error.as_deref(),
                json,
                console,
            )?;
            continue;
        }

        let mut command_error = None;
        let (command, mut trace) = match (command.strip_prefix("trace "), sources.as_ref()) {
            (Some(command), Some(sources))
                if matches!(command, "step" | "frame") || command.starts_with("frame ") =>
            {
                (command, Some(trace::Recorder::new(sources)))
            }
            _ => (command, None),
        };
        let command = if let Some(mask) = command.strip_prefix("frame ") {
            match super::replay::parse_mask(mask) {
                Some(mask) => {
                    buttons = mask;
                    execution.set_buttons(buttons);
                    "frame"
                }
                None => {
                    write_state(
                        &mut writer,
                        &execution,
                        status,
                        Some("expected a button mask in 0..31"),
                        json,
                        console,
                    )?;
                    continue;
                }
            }
        } else {
            if command == "frame" {
                buttons = 0;
                execution.set_buttons(buttons);
            }
            command
        };
        let start = execution.snapshot().instructions;
        let start_frame = execution.frame();
        let from_frame_start = start == frame_start;
        let instruction_limit = start.saturating_add(1_000_000);
        match command {
            "step" | "frame" | "continue" => loop {
                let before = execution.snapshot();
                let present = matches!(before.instruction,
                    Some(Instruction::Render(kind, _)) if kind == "present");
                let pending = trace.as_mut().and_then(|trace| trace.capture(&before));
                let result = step_and_write(&mut execution, &mut vm, &mut writer, json)?;
                let state = execution.snapshot();
                if let (Some(trace), Some(pending)) = (&mut trace, pending) {
                    trace.record(pending, &state, &result);
                }
                match result {
                    Ok(Some(_)) => {
                        status = "finished";
                        break;
                    }
                    Err(problem) => {
                        status = "error";
                        error = Some(problem.to_string());
                        break;
                    }
                    Ok(None) => {}
                }
                if present {
                    frame_start = state.instructions;
                }
                if command == "step"
                    || (command == "frame" && present)
                    || breakpoints.contains(&(state.function, state.pc))
                {
                    break;
                }
                if console && state.instructions >= instruction_limit {
                    command_error = Some("debugger command instruction limit reached");
                    break;
                }
            },
            _ => match command
                .strip_prefix("break ")
                .and_then(|target| target.rsplit_once(':'))
            {
                Some((name, pc)) => match pc.parse::<usize>().ok().and_then(|pc| {
                    bytecode
                        .functions
                        .iter()
                        .find(|function| function.name == name && pc < function.code.len())
                        .map(|function| (function.name.as_str(), pc))
                }) {
                    Some(target) => {
                        breakpoints.insert(target);
                    }
                    None => command_error = Some("unknown breakpoint location"),
                },
                None => command_error = Some("unknown debugger command"),
            },
        }
        if let Some(trace) = trace {
            let frame = execution.frame();
            trace.write(
                &mut writer,
                frame,
                buttons,
                frame > start_frame,
                from_frame_start,
            )?;
        }
        write_state(
            &mut writer,
            &execution,
            status,
            error.as_deref().or(command_error),
            json,
            console,
        )?;
    }
    Ok(())
}

fn step_and_write(
    execution: &mut Execution<'_>,
    vm: &mut Vm,
    writer: &mut impl Write,
    json: bool,
) -> io::Result<Result<Option<Value>, VmError>> {
    let render = matches!(
        execution.snapshot().instruction,
        Some(Instruction::Render(..))
    );
    let result = execution.step(vm);
    for text in vm.output.drain(..) {
        write_event(writer, "vm.output", &text, json)?;
    }
    for text in vm.events.drain(..) {
        if json && render {
            writeln!(writer, "{text}")?;
        } else {
            write_event(writer, "vm.emit", &text, json)?;
        }
    }
    Ok(result)
}

fn write_event(writer: &mut impl Write, kind: &str, text: &str, json: bool) -> io::Result<()> {
    if json {
        writeln!(
            writer,
            r#"{{"type":"{}","text":"{}"}}"#,
            kind,
            escape_json(text)
        )
    } else {
        writeln!(writer, "{text}")
    }
}

fn write_state(
    writer: &mut impl Write,
    execution: &Execution<'_>,
    status: &str,
    message: Option<&str>,
    json: bool,
    console: bool,
) -> io::Result<()> {
    let state = execution.snapshot();
    if json {
        let instruction = state.instruction.map_or_else(
            || "null".into(),
            |instruction| format!(r#""{}""#, escape_json(&format!("{instruction:?}"))),
        );
        let values = |slice: &[Value]| {
            slice
                .iter()
                .map(value_to_json)
                .collect::<Vec<_>>()
                .join(",")
        };
        let message = message.map_or_else(String::new, |message| {
            format!(r#","message":"{}""#, escape_json(message))
        });
        writeln!(
            writer,
            concat!(
                r#"{{"type":"vm.state","status":"{}","instructions":{},"stackDepth":{},"heapBytes":{},"#,
                r#""callDepth":{},"frame":{},"console":{},"function":"{}","pc":{},"instruction":{},"stack":[{}],"locals":[{}]{}}}"#
            ),
            status,
            state.instructions,
            state.stack.len(),
            execution.heap_bytes(),
            state.call_depth,
            execution.frame(),
            console,
            escape_json(state.function),
            state.pc,
            instruction,
            values(state.stack),
            values(state.locals),
            message,
        )?;
    } else {
        writeln!(
            writer,
            "{status} {}:{:04} {:?}",
            state.function, state.pc, state.instruction
        )?;
        writeln!(writer, "stack {:?}  locals {:?}", state.stack, state.locals)?;
        if let Some(message) = message {
            writeln!(writer, "{message}")?;
        }
    }
    writer.flush()
}
