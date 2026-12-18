//! WebAssembly host for the QianLab cartridge runtime.
//!
//! Inputs and outputs are owned by the instance. Read the exported memory again
//! after each call, since allocating any buffer may grow the WebAssembly memory.

use qian_frontend::{compile, Span};
use qian_vm::{
    escape_json, format_save_slots, parse_save_slots, Bytecode, DisplayCommand, Execution, Vm,
    CONSOLE_INSTRUCTIONS_PER_FRAME, CONSOLE_MAX_CALL_DEPTH, SCREEN_HEIGHT, SCREEN_WIDTH,
};
use std::cell::RefCell;
use std::fmt::Write;

const PIXELS: usize = SCREEN_WIDTH as usize * SCREEN_HEIGHT as usize;
const BLACK_SCREEN: [u8; PIXELS] = [0; PIXELS];
const MAX_SOURCE_BYTES: usize = 64 * 1024;
const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

thread_local! {
    static HOST: RefCell<Host> = RefCell::new(Host::default());
}

#[derive(Clone, Debug)]
struct Diagnostic {
    kind: &'static str,
    message: String,
    span: Option<Span>,
}

impl Diagnostic {
    fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            span: None,
        }
    }
}

fn compile_source(input: &[u8]) -> Result<Bytecode, Diagnostic> {
    if input.len() > MAX_SOURCE_BYTES {
        return Err(Diagnostic::new("input", "source exceeds 64 KiB"));
    }
    let source = std::str::from_utf8(input)
        .map_err(|_| Diagnostic::new("input", "source is not valid UTF-8"))?;
    compile(source).map_err(|error| Diagnostic {
        kind: "compile",
        message: error.message,
        span: Some(error.span),
    })
}

struct Cartridge {
    vm: Vm,
    execution: Execution<'static>,
    pending: [u8; PIXELS],
    displayed: [u8; PIXELS],
    tones: Vec<u16>,
    state: CartridgeState,
}

enum CartridgeState {
    Running,
    Finished,
    Failed(Diagnostic),
}

impl Cartridge {
    fn load(bytecode: Bytecode) -> Result<Self, Diagnostic> {
        let mut vm = Vm {
            max_instructions: usize::MAX,
            max_instructions_per_frame: Some(CONSOLE_INSTRUCTIONS_PER_FRAME),
            max_call_depth: CONSOLE_MAX_CALL_DEPTH,
            capture_render_events: false,
            ..Vm::default()
        };
        vm.set_display_capture(true);
        let execution = Execution::start_owned(bytecode)
            .map_err(|error| Diagnostic::new("bytecode", error.to_string()))?;
        Ok(Self {
            vm,
            execution,
            pending: BLACK_SCREEN,
            displayed: BLACK_SCREEN,
            tones: Vec::new(),
            state: CartridgeState::Running,
        })
    }

    fn advance(
        &mut self,
        buttons: u8,
        output: &mut Vec<String>,
    ) -> Result<&'static str, Diagnostic> {
        self.tones.clear();
        match &self.state {
            CartridgeState::Finished => return Ok("finished"),
            CartridgeState::Failed(error) => return Err(error.clone()),
            CartridgeState::Running => {}
        }
        self.execution.set_buttons(buttons);
        let mut output_bytes = 0;
        loop {
            let result = self.execution.step(&mut self.vm).map_err(|error| {
                let kind = if error.is_resource_limit() {
                    "budget"
                } else {
                    "runtime"
                };
                Diagnostic::new(kind, error.to_string())
            })?;
            for line in self.vm.output.drain(..) {
                output_bytes += line.len() + 1;
                if output_bytes > MAX_OUTPUT_BYTES {
                    return Err(Diagnostic::new("budget", "frame output exceeds 8 MiB"));
                }
                output.push(line);
            }
            self.vm.events.clear();
            for command in self.vm.drain_display() {
                match command {
                    DisplayCommand::Screen(color) => self.pending.fill(color),
                    DisplayCommand::Pixel { x, y, color } => {
                        self.pending[usize::from(y) * usize::from(SCREEN_WIDTH) + usize::from(x)] =
                            color;
                    }
                    DisplayCommand::Tone { freq, duration_ms } => {
                        if freq > 0 && self.tones.len() < 32 {
                            self.tones.push(freq);
                            self.tones.push(duration_ms);
                        }
                    }
                    DisplayCommand::Present => {
                        self.displayed = self.pending;
                        return Ok("presented");
                    }
                }
            }
            if result.is_some() {
                self.state = CartridgeState::Finished;
                return Ok("finished");
            }
        }
    }
}

#[derive(Default)]
struct Host {
    input: Vec<u8>,
    result: String,
    bytecode: Vec<u8>,
    save_text: String,
    cartridge: Option<Cartridge>,
}

impl Host {
    fn sync_save_text(&mut self) {
        self.save_text = self
            .cartridge
            .as_ref()
            .map(|cartridge| format_save_slots(cartridge.execution.save_slots()))
            .unwrap_or_default();
    }

    fn frame(&self) -> i64 {
        self.cartridge
            .as_ref()
            .map_or(0, |cartridge| cartridge.execution.frame())
    }

    fn write_result(&mut self, result: Result<&str, Diagnostic>, frame: i64, output: &[String]) {
        self.result.clear();
        let status = result.as_ref().copied().unwrap_or("error");
        write!(
            &mut self.result,
            r#"{{"status":"{status}","frame":{frame},"output":["#
        )
        .unwrap();
        for (index, line) in output.iter().enumerate() {
            if index != 0 {
                self.result.push(',');
            }
            write!(&mut self.result, r#""{}""#, escape_json(line)).unwrap();
        }
        self.result.push(']');
        if let Err(error) = result {
            write!(
                &mut self.result,
                r#", "kind":"{}","message":"{}""#,
                error.kind,
                escape_json(&error.message),
            )
            .unwrap();
            if let Some(span) = error.span {
                write!(
                    &mut self.result,
                    r#", "line":{},"column":{}"#,
                    span.line, span.column
                )
                .unwrap();
            }
        }
        self.result.push('}');
    }

    fn load(&mut self, bytecode: Result<Bytecode, Diagnostic>) {
        self.cartridge = None;
        let result = bytecode.and_then(Cartridge::load).map(|cartridge| {
            self.cartridge = Some(cartridge);
            "ready"
        });
        self.sync_save_text();
        self.write_result(result, 0, &[]);
    }

    fn load_save(&mut self) {
        let result = std::str::from_utf8(&self.input)
            .map_err(|_| Diagnostic::new("input", "save data is not valid UTF-8"))
            .and_then(|text| {
                parse_save_slots(text).map_err(|error| Diagnostic::new("input", error.to_string()))
            })
            .and_then(|slots| {
                let cartridge = self.cartridge.as_mut().ok_or_else(|| {
                    Diagnostic::new("state", "load a cartridge before restoring save data")
                })?;
                cartridge.execution.set_save_slots(slots);
                Ok("ready")
            });
        self.sync_save_text();
        let frame = self.frame();
        self.write_result(result, frame, &[]);
    }

    fn advance(&mut self, buttons: u32) {
        let mut output = Vec::new();
        let result = if buttons > 31 {
            Err(Diagnostic::new("input", "expected a button mask in 0..31"))
        } else if let Some(cartridge) = self.cartridge.as_mut() {
            cartridge
                .advance(buttons as u8, &mut output)
                .inspect_err(|error| {
                    cartridge.state = CartridgeState::Failed(error.clone());
                })
        } else {
            Err(Diagnostic::new(
                "state",
                "load a cartridge before running a frame",
            ))
        };
        self.sync_save_text();
        let frame = self.frame();
        self.write_result(result, frame, &output);
    }
}

#[no_mangle]
pub extern "C" fn qian_input_reserve(byte_len: usize) -> *mut u8 {
    HOST.with_borrow_mut(|host| {
        if byte_len > MAX_INPUT_BYTES {
            host.input.clear();
            let problem = Diagnostic::new("input", "input exceeds 16 MiB");
            host.write_result(Err(problem), host.frame(), &[]);
            return std::ptr::null_mut();
        }
        host.input.resize(byte_len, 0);
        host.input.as_mut_ptr()
    })
}

#[no_mangle]
pub extern "C" fn qian_load_source() {
    HOST.with_borrow_mut(|host| host.load(compile_source(&host.input)));
}

#[no_mangle]
pub extern "C" fn qian_load_bytecode() {
    HOST.with_borrow_mut(|host| {
        let bytecode = Bytecode::decode_bytes(&host.input)
            .map_err(|error| Diagnostic::new("bytecode", error.to_string()));
        host.load(bytecode);
    });
}

#[no_mangle]
pub extern "C" fn qian_compile_source() {
    HOST.with_borrow_mut(|host| {
        host.bytecode.clear();
        let result = compile_source(&host.input).and_then(|bytecode| {
            bytecode
                .encode(&mut host.bytecode)
                .map_err(|error| Diagnostic::new("bytecode", error.to_string()))?;
            Ok("compiled")
        });
        host.write_result(result, host.frame(), &[]);
    });
}

#[no_mangle]
pub extern "C" fn qian_frame(buttons: u32) {
    HOST.with_borrow_mut(|host| host.advance(buttons));
}

#[no_mangle]
pub extern "C" fn qian_result_ptr() -> *const u8 {
    HOST.with_borrow(|host| host.result.as_ptr())
}

#[no_mangle]
pub extern "C" fn qian_result_len() -> usize {
    HOST.with_borrow(|host| host.result.len())
}

#[no_mangle]
pub extern "C" fn qian_pixels_ptr() -> *const u8 {
    HOST.with_borrow(|host| {
        host.cartridge
            .as_ref()
            .map_or(BLACK_SCREEN.as_ptr(), |cartridge| {
                cartridge.displayed.as_ptr()
            })
    })
}

#[no_mangle]
pub extern "C" fn qian_bytecode_ptr() -> *const u8 {
    HOST.with_borrow(|host| host.bytecode.as_ptr())
}

#[no_mangle]
pub extern "C" fn qian_bytecode_len() -> usize {
    HOST.with_borrow(|host| host.bytecode.len())
}

#[no_mangle]
pub extern "C" fn qian_tones_ptr() -> *const u16 {
    HOST.with_borrow(|host| {
        host.cartridge
            .as_ref()
            .map_or(core::ptr::null(), |cartridge| cartridge.tones.as_ptr())
    })
}

#[no_mangle]
pub extern "C" fn qian_tones_len() -> usize {
    HOST.with_borrow(|host| {
        host.cartridge
            .as_ref()
            .map_or(0, |cartridge| cartridge.tones.len())
    })
}

#[no_mangle]
pub extern "C" fn qian_save_ptr() -> *const u8 {
    HOST.with_borrow(|host| host.save_text.as_ptr())
}

#[no_mangle]
pub extern "C" fn qian_save_len() -> usize {
    HOST.with_borrow(|host| host.save_text.len())
}

#[no_mangle]
pub extern "C" fn qian_load_save() {
    HOST.with_borrow_mut(Host::load_save);
}
