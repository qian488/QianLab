use qian_frontend::{DebugInfo, FunctionDebugInfo};
use qian_vm::{escape_json, Bytecode, Instruction, Snapshot, Value, VmError};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, Write};

const MAX_TRACE_BYTES: usize = 3 * 1024 * 1024;
const MAX_TRACE_STEPS: usize = 8_000;
const STACK_PREVIEW: usize = 8;
const COLLECTION_PREVIEW: usize = 6;

pub(super) struct SourceMap<'a>(HashMap<&'a str, &'a FunctionDebugInfo>);

impl<'a> SourceMap<'a> {
    pub(super) fn new(bytecode: &'a Bytecode, debug: &'a DebugInfo) -> Self {
        Self(
            bytecode
                .functions
                .iter()
                .zip(&debug.functions)
                .map(|(function, info)| (function.name.as_str(), info))
                .collect(),
        )
    }
}

pub(super) struct Recorder<'a> {
    sources: &'a SourceMap<'a>,
    steps: Vec<String>,
    bytes: usize,
    truncated: bool,
}

impl<'a> Recorder<'a> {
    pub(super) fn new(sources: &'a SourceMap<'a>) -> Self {
        Self {
            sources,
            steps: Vec::new(),
            bytes: 0,
            truncated: false,
        }
    }

    pub(super) fn capture(&mut self, state: &Snapshot<'_>) -> Option<PendingStep> {
        if self.truncated || self.steps.len() == MAX_TRACE_STEPS {
            self.truncated = true;
            return None;
        }
        let instruction = state.instruction?;
        let source = self.sources.0.get(state.function);
        let span = source
            .and_then(|info| info.spans.get(state.pc))
            .copied()
            .flatten();
        let mut json = format!(
            r#"{{"function":{},"pc":{},"depth":{},"instruction":{},"stackBeforeDepth":{},"stackBefore":{}"#,
            quoted(state.function),
            state.pc,
            state.call_depth,
            instruction_json(instruction),
            state.stack.len(),
            stack_json(state.stack),
        );
        if let Some(span) = span {
            write!(json, r#", "line":{},"column":{}"#, span.line, span.column).unwrap();
        }
        let detail = match instruction {
            Instruction::Store(slot) => {
                let name = source.and_then(|info| info.locals.get(*slot));
                match (name, state.locals.get(*slot)) {
                    (Some(name), Some(before)) if state.stack.last() != Some(before) => {
                        Detail::Change {
                            name: quoted(name),
                            before: value_json(before, 0),
                            slot: *slot,
                        }
                    }
                    _ => Detail::None,
                }
            }
            Instruction::JumpIfFalse(_) => {
                Detail::Branch(state.stack.last().is_some_and(Value::is_truthy))
            }
            Instruction::Call(name, argc) => Detail::Call {
                name: quoted(name),
                args: arguments_json(state.stack, *argc),
                returned: false,
            },
            Instruction::Builtin(function) => Detail::Call {
                name: quoted(function.name()),
                args: arguments_json(state.stack, function.arguments().len()),
                returned: true,
            },
            Instruction::Return => Detail::Call {
                name: quoted(state.function),
                args: "[]".into(),
                returned: true,
            },
            Instruction::Render(kind, argc) => Detail::Effect {
                kind: quoted(&format!("render.{kind}")),
                args: arguments_json(state.stack, *argc),
            },
            Instruction::Print(argc) | Instruction::Emit(argc) => Detail::Effect {
                kind: quoted(if matches!(instruction, Instruction::Print(_)) {
                    "vm.output"
                } else {
                    "vm.emit"
                }),
                args: arguments_json(state.stack, *argc),
            },
            _ => Detail::None,
        };
        Some(PendingStep { json, detail })
    }

    pub(super) fn record(
        &mut self,
        pending: PendingStep,
        after: &Snapshot<'_>,
        result: &Result<Option<Value>, VmError>,
    ) {
        let PendingStep { mut json, detail } = pending;
        write!(
            json,
            r#", "stackAfterDepth":{},"stackAfter":{}"#,
            after.stack.len(),
            stack_json(after.stack)
        )
        .unwrap();
        match result {
            Err(error) => write!(json, r#", "error":{}"#, quoted(&error.0)).unwrap(),
            Ok(value) => match detail {
                Detail::Change { name, before, slot } => {
                    if let Some(value) = after.locals.get(slot) {
                        write!(
                            json,
                            r#", "change":{{"name":{name},"before":{before},"after":{}}}"#,
                            value_json(value, 0)
                        )
                        .unwrap();
                    }
                }
                Detail::Branch(branch) => write!(json, r#", "branch":{branch}"#).unwrap(),
                Detail::Call {
                    name,
                    args,
                    returned,
                } => {
                    write!(json, r#", "call":{{"name":{name},"args":{args}"#).unwrap();
                    if returned {
                        let result = value.as_ref().or_else(|| after.stack.last());
                        let result =
                            result.map_or_else(|| "null".into(), |value| value_json(value, 0));
                        write!(json, r#", "returned":true,"result":{result}"#).unwrap();
                    }
                    json.push('}');
                }
                Detail::Effect { kind, args } => {
                    write!(json, r#", "effect":{{"type":{kind},"args":{args}}}"#).unwrap()
                }
                Detail::None => {}
            },
        }
        json.push('}');
        self.bytes += json.len() + 1;
        if self.bytes <= MAX_TRACE_BYTES {
            self.steps.push(json);
        } else {
            self.truncated = true;
        }
    }

    pub(super) fn write(
        self,
        writer: &mut impl Write,
        frame: i64,
        buttons: u8,
        complete: bool,
        from_frame_start: bool,
    ) -> io::Result<()> {
        writeln!(
            writer,
            concat!(
                r#"{{"type":"vm.trace","frame":{frame},"buttons":{buttons},"complete":{complete},"#,
                r#""fromFrameStart":{from_frame_start},"truncated":{},"steps":[{}]}}"#,
            ),
            self.truncated,
            self.steps.join(","),
            frame = frame,
            buttons = buttons,
            complete = complete,
            from_frame_start = from_frame_start
        )
    }
}

pub(super) struct PendingStep {
    json: String,
    detail: Detail,
}

enum Detail {
    None,
    Change {
        name: String,
        before: String,
        slot: usize,
    },
    Branch(bool),
    Call {
        name: String,
        args: String,
        returned: bool,
    },
    Effect {
        kind: String,
        args: String,
    },
}

fn quoted(text: &str) -> String {
    format!(r#""{}""#, escape_json(text))
}

fn preview_text(text: &str) -> String {
    let mut chars = text.chars();
    let mut prefix: String = chars.by_ref().take(80).collect();
    if chars.next().is_some() {
        prefix.push('…');
    }
    prefix
}

fn instruction_json(instruction: &Instruction) -> String {
    match instruction {
        Instruction::Const(Value::String(text)) => {
            quoted(&format!("Const(String({:?}))", preview_text(text)))
        }
        Instruction::Object(keys) if keys.len() > COLLECTION_PREVIEW => {
            quoted(&format!("Object({} fields)", keys.len()))
        }
        _ => quoted(&format!("{instruction:?}")),
    }
}

fn value_json(value: &Value, depth: usize) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => {
            if value.unsigned_abs() > 9_007_199_254_740_991 {
                quoted(&value.to_string())
            } else {
                value.to_string()
            }
        }
        Value::String(text) => quoted(&preview_text(text)),
        Value::Array(values) if depth < 2 => {
            let mut items: Vec<_> = values
                .iter()
                .take(COLLECTION_PREVIEW)
                .map(|value| value_json(value, depth + 1))
                .collect();
            if values.len() > COLLECTION_PREVIEW {
                items.push(quoted("…"));
            }
            format!("[{}]", items.join(","))
        }
        Value::Object(values) if depth < 2 && values.len() <= COLLECTION_PREVIEW => {
            let fields = values
                .iter()
                .map(|(name, value)| format!("{}:{}", quoted(name), value_json(value, depth + 1)))
                .collect::<Vec<_>>();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(values) => quoted(&format!("[…{}]", values.len())),
        Value::Object(values) => quoted(&format!("{{…{}}}", values.len())),
    }
}

fn stack_json(stack: &[Value]) -> String {
    let preview = &stack[stack.len().saturating_sub(STACK_PREVIEW)..];
    let values = preview.iter().map(|value| value_json(value, 0));
    format!("[{}]", values.collect::<Vec<_>>().join(","))
}

fn arguments_json(stack: &[Value], count: usize) -> String {
    let args = &stack[stack.len().saturating_sub(count)..];
    let mut values: Vec<_> = args
        .iter()
        .take(STACK_PREVIEW)
        .map(|value| value_json(value, 0))
        .collect();
    if args.len() > STACK_PREVIEW {
        values.push(quoted("…"));
    }
    format!("[{}]", values.join(","))
}
