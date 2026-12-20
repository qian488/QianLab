#![cfg_attr(not(feature = "std"), no_std)]

#[macro_use]
extern crate alloc;

use alloc::borrow::Cow;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

mod builtins;
pub use builtins::Builtin;

mod codec;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(i64),
    String(String),
    Array(Arc<Vec<Value>>),
    Object(Arc<BTreeMap<String, Value>>),
}

impl Value {
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(v) => *v,
            Value::Number(v) => *v != 0,
            Value::String(v) => !v.is_empty(),
            Value::Array(v) => !v.is_empty(),
            Value::Object(v) => !v.is_empty(),
        }
    }

    pub fn kind(&self) -> ValueType {
        match self {
            Self::Null => ValueType::Null,
            Self::Bool(_) => ValueType::Bool,
            Self::Number(_) => ValueType::Number,
            Self::String(_) => ValueType::String,
            Self::Array(_) => ValueType::Array,
            Self::Object(_) => ValueType::Object,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => write!(f, "null"),
            Value::Bool(v) => write!(f, "{}", v),
            Value::Number(v) => write!(f, "{}", v),
            Value::String(v) => write!(f, "{}", v),
            Value::Array(_) | Value::Object(_) => f.write_str(&value_to_json(self)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ValueType {
    Null,
    Bool,
    Number,
    String,
    Array,
    Object,
}

impl fmt::Display for ValueType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Null => "null",
            Self::Bool => "bool",
            Self::Number => "number",
            Self::String => "string",
            Self::Array => "array",
            Self::Object => "object",
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Instruction {
    Const(Value),
    Load(usize),
    Store(usize),
    Pop,
    Add,
    Sub,
    Mul,
    Div,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Not,
    Neg,
    Jump(usize),
    JumpIfFalse(usize),
    Call(String, usize),
    Print(usize),
    Emit(usize),
    /// Host-facing rendering event such as `render.cube` or `render.rotate`.
    Render(String, usize),
    Return,
    Halt,
    Array(usize),
    Object(Vec<String>),
    Index,
    Builtin(Builtin),
    CheckType(ValueType),
}

impl Instruction {
    fn requires_isa_2(&self) -> bool {
        matches!(
            self,
            Self::Array(_)
                | Self::Object(_)
                | Self::Index
                | Self::Builtin(_)
                | Self::CheckType(_)
                | Self::Const(Value::Array(_) | Value::Object(_))
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Function {
    pub name: String,
    pub params: Vec<String>,
    pub locals: usize,
    pub code: Vec<Instruction>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bytecode {
    pub magic: [u8; 4],
    pub format_version: u8,
    pub isa_version: u8,
    pub functions: Vec<Function>,
    pub entry: usize,
}

impl Bytecode {
    pub fn new(functions: Vec<Function>) -> Self {
        let isa_version = if functions
            .iter()
            .flat_map(|function| &function.code)
            .any(Instruction::requires_isa_2)
        {
            2
        } else {
            1
        };
        Self {
            magic: *b"QBC0",
            format_version: 1,
            isa_version,
            functions,
            entry: 0,
        }
    }
    pub fn disassemble(&self) -> String {
        let mut out = format!(
            "QBC0 format={} isa={} entry={}\n",
            self.format_version, self.isa_version, self.entry
        );
        for (idx, f) in self.functions.iter().enumerate() {
            out.push_str(&format!(
                "function {} {}({}) locals={}\n",
                idx,
                f.name,
                f.params.join(", "),
                f.locals
            ));
            for (pc, ins) in f.code.iter().enumerate() {
                out.push_str(&format!("  {:04} {:?}\n", pc, ins));
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct VmError(pub String);

impl fmt::Display for VmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl core::error::Error for VmError {}

impl VmError {
    /// Returns true when execution stopped because a configured VM budget was reached.
    pub fn is_resource_limit(&self) -> bool {
        matches!(
            self.0.as_str(),
            "instruction budget exhausted"
                | "frame instruction budget exhausted"
                | "maximum call depth exceeded"
                | "collection exceeds value budget"
        )
    }
}

struct Frame {
    function: usize,
    ip: usize,
    base: usize,
    len: usize,
}

pub const SCREEN_WIDTH: u8 = 32;
pub const SCREEN_HEIGHT: u8 = 20;
pub const PALETTE_SIZE: u8 = 16;
pub const SAVE_SLOTS: usize = 16;
pub const MAX_TONE_FREQ: u16 = 4000;
pub const MAX_TONE_MS: u16 = 1000;
pub const CONSOLE_INSTRUCTIONS_PER_FRAME: usize = 100_000;
pub const CONSOLE_MAX_CALL_DEPTH: usize = 64;
const BUTTON_MASK: u8 = 0b0001_1111;

/// Commands for the indexed-color display and audio, in program order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayCommand {
    Screen(u8),
    Pixel { x: u8, y: u8, color: u8 },
    Tone { freq: u16, duration_ms: u16 },
    Present,
}

/// Parses comma-separated signed 64-bit save slot values (missing trailing slots default to 0).
pub fn parse_save_slots(text: &str) -> Result<[i64; SAVE_SLOTS], VmError> {
    let mut slots = [0i64; SAVE_SLOTS];
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(slots);
    }
    for (index, part) in trimmed.split(',').enumerate() {
        if index >= SAVE_SLOTS {
            return Err(VmError(format!(
                "save data supports at most {SAVE_SLOTS} slots"
            )));
        }
        slots[index] = part
            .trim()
            .parse::<i64>()
            .map_err(|_| VmError(format!("invalid save value at slot {index}")))?;
    }
    Ok(slots)
}

/// Formats all 16 save slots as a canonical comma-separated string.
pub fn format_save_slots(slots: &[i64; SAVE_SLOTS]) -> String {
    let mut out = String::new();
    for (index, value) in slots.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        out.push_str(&value.to_string());
    }
    out
}

pub struct Vm {
    pub output: Vec<String>,
    pub events: Vec<String>,
    pub max_instructions: usize,
    pub max_call_depth: usize,
    /// Optional instruction limit from program start or the previous `present()`.
    pub max_instructions_per_frame: Option<usize>,
    /// Whether render instructions also write JSON to `events`.
    pub capture_render_events: bool,
    /// Host display queue. `None` disables typed display capture.
    pub display_commands: Option<Vec<DisplayCommand>>,
}

impl Default for Vm {
    fn default() -> Self {
        Self {
            output: Vec::new(),
            events: Vec::new(),
            max_instructions: 1_000_000,
            max_call_depth: 1024,
            max_instructions_per_frame: None,
            capture_render_events: true,
            display_commands: None,
        }
    }
}

/// In-flight execution of a single bytecode program.
pub struct Execution<'a> {
    bytecode: Cow<'a, Bytecode>,
    call_targets: Vec<Vec<Option<usize>>>,
    is_isa_v1: bool,
    stack: Vec<Value>,
    locals: Vec<Value>,
    frames: Vec<Frame>,
    instructions: usize,
    frame_instructions: usize,
    stopped: bool,
    buttons: u8,
    frame: i64,
    save_slots: [i64; SAVE_SLOTS],
}

/// State immediately before the next instruction.
pub struct Snapshot<'a> {
    pub function: &'a str,
    pub pc: usize,
    pub instruction: Option<&'a Instruction>,
    pub instructions: usize,
    pub stack: &'a [Value],
    pub locals: &'a [Value],
    pub call_depth: usize,
}

impl Vm {
    pub fn set_display_capture(&mut self, enabled: bool) {
        if enabled {
            self.display_commands.get_or_insert_with(Vec::new);
        } else {
            self.display_commands = None;
        }
    }

    pub fn take_display(&mut self) -> Vec<DisplayCommand> {
        self.display_commands
            .as_mut()
            .map(core::mem::take)
            .unwrap_or_default()
    }

    /// Consume queued display commands while keeping the queue's allocation.
    pub fn drain_display(&mut self) -> impl Iterator<Item = DisplayCommand> + '_ {
        self.display_commands
            .as_mut()
            .map(|commands| commands.drain(..))
            .into_iter()
            .flatten()
    }

    pub fn run(&mut self, bytecode: &Bytecode) -> Result<Value, VmError> {
        let mut execution = Execution::start(bytecode)?;
        execution.run_until_halt(self)
    }
}

impl<'a> Execution<'a> {
    pub fn start(bytecode: &'a Bytecode) -> Result<Self, VmError> {
        Self::from_bytecode(Cow::Borrowed(bytecode))
    }

    fn from_bytecode(bytecode: Cow<'a, Bytecode>) -> Result<Self, VmError> {
        if bytecode.magic != *b"QBC0" {
            return Err(VmError("invalid bytecode magic".into()));
        }
        if bytecode.format_version != 1 || !matches!(bytecode.isa_version, 1 | 2) {
            return Err(VmError("unsupported bytecode version".into()));
        }
        if bytecode.entry >= bytecode.functions.len() {
            return Err(VmError("invalid entry function".into()));
        }
        let is_isa_v1 = bytecode.isa_version == 1;
        let call_targets: Vec<Vec<Option<usize>>> = bytecode
            .functions
            .iter()
            .map(|func| {
                func.code
                    .iter()
                    .map(|ins| match ins {
                        Instruction::Call(name, _) => {
                            bytecode.functions.iter().position(|f| f.name == *name)
                        }
                        _ => None,
                    })
                    .collect()
            })
            .collect();
        let entry = bytecode.entry;
        let entry_locals = bytecode.functions[entry].locals;
        let mut locals = Vec::with_capacity(entry_locals.max(32));
        locals.resize(entry_locals, Value::Null);
        let mut frames = Vec::with_capacity(16);
        frames.push(Frame {
            function: entry,
            ip: 0,
            base: 0,
            len: entry_locals,
        });
        Ok(Self {
            bytecode,
            call_targets,
            is_isa_v1,
            stack: Vec::with_capacity(64),
            locals,
            frames,
            instructions: 0,
            frame_instructions: 0,
            stopped: false,
            buttons: 0,
            frame: 0,
            save_slots: [0; SAVE_SLOTS],
        })
    }

    /// Execute instructions in a tight loop until the program halts or errors.
    pub fn run_until_halt(&mut self, vm: &mut Vm) -> Result<Value, VmError> {
        loop {
            if let Some(result) = self.step(vm)? {
                return Ok(result);
            }
        }
    }

    /// Replace the button state observed by the next instruction.
    pub fn set_buttons(&mut self, buttons: u8) {
        self.buttons = buttons & BUTTON_MASK;
    }

    /// Read the persistent cartridge save slots.
    pub fn save_slots(&self) -> &[i64; SAVE_SLOTS] {
        &self.save_slots
    }

    /// Preload cartridge save slots (for deterministic replay or host restore).
    pub fn set_save_slots(&mut self, slots: [i64; SAVE_SLOTS]) {
        self.save_slots = slots;
    }

    /// Number of completed `present()` calls in this execution.
    pub fn frame(&self) -> i64 {
        self.frame
    }

    pub fn snapshot(&self) -> Snapshot<'_> {
        let frame = self.frames.last();
        let function = frame.map(|frame| &self.bytecode.functions[frame.function]);
        let pc = frame.map_or(0, |frame| frame.ip);
        Snapshot {
            function: function.map_or("", |function| function.name.as_str()),
            pc,
            instruction: if self.stopped {
                None
            } else {
                function.and_then(|function| function.code.get(pc))
            },
            instructions: self.instructions,
            stack: &self.stack,
            locals: frame.map_or(&[], |frame| {
                &self.locals[frame.base..frame.base + frame.len]
            }),
            call_depth: self.frames.len(),
        }
    }

    /// Estimate bytes in live string and collection payloads in the operand stack
    /// and all frames. Shared collections count once. Spare capacity, allocator
    /// overhead, bytecode, and host output are outside this estimate.
    pub fn heap_bytes(&self) -> usize {
        let mut seen = BTreeSet::new();
        self.stack
            .iter()
            .chain(self.locals.iter())
            .fold(0usize, |total, value| {
                total.saturating_add(heap_bytes(value, &mut seen))
            })
    }

    /// Execute one instruction, yielding the result when the program halts.
    #[inline]
    pub fn step(&mut self, vm: &mut Vm) -> Result<Option<Value>, VmError> {
        if self.stopped {
            return Err(VmError("execution has stopped".into()));
        }
        let result = self.step_instruction(vm);
        self.stopped = !matches!(result, Ok(None));
        result
    }

    #[inline]
    fn step_instruction(&mut self, vm: &mut Vm) -> Result<Option<Value>, VmError> {
        if self.instructions >= vm.max_instructions {
            return Err(VmError("instruction budget exhausted".into()));
        }
        if vm
            .max_instructions_per_frame
            .is_some_and(|limit| self.frame_instructions >= limit)
        {
            return Err(VmError("frame instruction budget exhausted".into()));
        }
        self.instructions += 1;
        self.frame_instructions += 1;
        let bytecode = self.bytecode.as_ref();
        let frames = &mut self.frames;
        let stack = &mut self.stack;
        let locals = &mut self.locals;
        let frame_idx = frames.len() - 1;
        let frame_ref = &mut frames[frame_idx];
        let function_idx = frame_ref.function;
        let ip = frame_ref.ip;
        let local_base = frame_ref.base;
        let local_len = frame_ref.len;
        let function = bytecode
            .functions
            .get(function_idx)
            .ok_or_else(|| VmError("invalid function index".into()))?;
        let instruction = function
            .code
            .get(ip)
            .ok_or_else(|| VmError("instruction pointer out of bounds".into()))?;
        if self.is_isa_v1 && instruction.requires_isa_2() {
            return Err(VmError("instruction requires ISA 2".into()));
        }
        frame_ref.ip = ip + 1;
        match instruction {
            Instruction::Const(value) => match value {
                Value::Null => stack.push(Value::Null),
                Value::Bool(b) => stack.push(Value::Bool(*b)),
                Value::Number(n) => stack.push(Value::Number(*n)),
                other => push_checked(stack, other.clone())?,
            },
            Instruction::Load(slot) => {
                if *slot >= local_len {
                    return Err(VmError("local slot out of bounds".into()));
                }
                let val = match &locals[local_base + *slot] {
                    Value::Null => Value::Null,
                    Value::Bool(b) => Value::Bool(*b),
                    Value::Number(n) => Value::Number(*n),
                    other => other.clone(),
                };
                stack.push(val);
            }
            Instruction::Store(slot) => {
                let v = stack
                    .pop()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                if *slot >= local_len {
                    return Err(VmError("local slot out of bounds".into()));
                }
                locals[local_base + *slot] = v;
            }
            Instruction::Pop => {
                stack
                    .pop()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
            }
            Instruction::Add | Instruction::Sub | Instruction::Mul | Instruction::Div => {
                let b = pop_number(stack)?;
                let top = stack
                    .last_mut()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                let a = match *top {
                    Value::Number(v) => v,
                    _ => return Err(VmError(format!("expected number, got {}", top))),
                };
                let value = match instruction {
                    Instruction::Add => a.checked_add(b),
                    Instruction::Sub => a.checked_sub(b),
                    Instruction::Mul => a.checked_mul(b),
                    Instruction::Div => {
                        if b == 0 {
                            return Err(VmError("division by zero".into()));
                        } else {
                            a.checked_div(b)
                        }
                    }
                    _ => None,
                };
                *top = Value::Number(value.ok_or_else(|| VmError("integer overflow".into()))?);
            }
            Instruction::Eq => {
                let b = stack
                    .pop()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                let top = stack
                    .last_mut()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                *top = Value::Bool(*top == b);
            }
            Instruction::Ne => {
                let b = stack
                    .pop()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                let top = stack
                    .last_mut()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                *top = Value::Bool(*top != b);
            }
            Instruction::Lt | Instruction::Le | Instruction::Gt | Instruction::Ge => {
                let b = pop_number(stack)?;
                let top = stack
                    .last_mut()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                let a = match *top {
                    Value::Number(v) => v,
                    _ => return Err(VmError(format!("expected number, got {}", top))),
                };
                let value = match instruction {
                    Instruction::Lt => a < b,
                    Instruction::Le => a <= b,
                    Instruction::Gt => a > b,
                    Instruction::Ge => a >= b,
                    _ => false,
                };
                *top = Value::Bool(value);
            }
            Instruction::Not => {
                let top = stack
                    .last_mut()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                *top = Value::Bool(!top.is_truthy());
            }
            Instruction::Neg => {
                let top = stack
                    .last_mut()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                let v = match *top {
                    Value::Number(n) => n,
                    _ => return Err(VmError(format!("expected number, got {}", top))),
                };
                *top = Value::Number(
                    v.checked_neg()
                        .ok_or_else(|| VmError("integer overflow".into()))?,
                );
            }
            Instruction::Jump(target) => {
                if *target >= function.code.len() {
                    return Err(VmError("jump target out of bounds".into()));
                }
                frames[frame_idx].ip = *target;
            }
            Instruction::JumpIfFalse(target) => {
                let v = stack
                    .pop()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                if !v.is_truthy() {
                    if *target >= function.code.len() {
                        return Err(VmError("jump target out of bounds".into()));
                    }
                    frames[frame_idx].ip = *target;
                }
            }
            Instruction::Call(name, argc) => {
                let target = self
                    .call_targets
                    .get(function_idx)
                    .and_then(|row| row.get(ip))
                    .copied()
                    .flatten()
                    .ok_or_else(|| VmError(format!("unknown function `{}`", name)))?;
                if frames.len() >= vm.max_call_depth {
                    return Err(VmError("maximum call depth exceeded".into()));
                }
                if *argc > stack.len() {
                    return Err(VmError("stack underflow on call".into()));
                }
                let f = &bytecode.functions[target];
                if *argc != f.params.len() {
                    stack.truncate(stack.len() - *argc);
                    return Err(VmError(format!(
                        "function `{}` expects {} arguments, got {}",
                        name,
                        f.params.len(),
                        argc
                    )));
                }
                let new_len = f.locals.max(f.params.len());
                let new_base = locals.len();
                let arg_start = stack.len() - *argc;
                locals.extend(stack.drain(arg_start..));
                if new_len > *argc {
                    locals.resize(new_base + new_len, Value::Null);
                }
                frames.push(Frame {
                    function: target,
                    ip: 0,
                    base: new_base,
                    len: new_len,
                });
            }
            Instruction::Print(argc) => {
                let args = take_args(stack, *argc)?;
                let text = args
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ");
                vm.output.push(text);
                stack.push(Value::Null);
            }
            Instruction::Emit(argc) => {
                let args = take_args(stack, *argc)?;
                let text = args
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ");
                vm.events.push(text);
                stack.push(Value::Null);
            }
            Instruction::Render(kind, argc) => {
                let start = stack
                    .len()
                    .checked_sub(*argc)
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                let args = &stack[start..];
                if kind == "sprite" {
                    let pixels = sprite_commands(args)?;
                    if let Some(commands) = &mut vm.display_commands {
                        commands.extend(pixels);
                    }
                } else if let Some(command) = display_command(kind, args)? {
                    if command == DisplayCommand::Present {
                        self.frame = self
                            .frame
                            .checked_add(1)
                            .ok_or_else(|| VmError("frame counter overflow".into()))?;
                        self.frame_instructions = 0;
                    }
                    if let Some(commands) = &mut vm.display_commands {
                        commands.push(command);
                    }
                }
                if vm.capture_render_events {
                    let encoded = args.iter().map(value_to_json).collect::<Vec<_>>().join(",");
                    vm.events.push(format!(
                        "{{\"type\":\"render.{}\",\"args\":[{}]}}",
                        escape_json(kind),
                        encoded
                    ));
                }
                stack.truncate(start);
                stack.push(Value::Null);
            }
            Instruction::Array(count) => {
                let values = take_args(stack, *count)?;
                push_checked(stack, Value::Array(Arc::new(values)))?;
            }
            Instruction::Object(keys) => {
                let count = keys.len();
                if count > stack.len() {
                    return Err(VmError("stack underflow".into()));
                }
                let start = stack.len() - count;
                let mut map = BTreeMap::new();
                for (key, value) in keys.iter().zip(stack.drain(start..)) {
                    map.insert(key.clone(), value);
                }
                push_checked(stack, Value::Object(Arc::new(map)))?;
            }
            Instruction::Index => {
                let key = stack
                    .pop()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                let container = stack
                    .pop()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                stack.push(index_value(&container, &key)?);
            }
            Instruction::Builtin(function) => {
                let args = take_args(stack, function.arguments().len())?;
                push_checked(
                    stack,
                    function.run(
                        args,
                        self.instructions,
                        self.buttons,
                        self.frame,
                        &mut self.save_slots,
                    )?,
                )?;
            }
            Instruction::CheckType(expected) => {
                let value = stack
                    .last()
                    .ok_or_else(|| VmError("stack underflow".into()))?;
                if value.kind() != *expected {
                    return Err(VmError(format!(
                        "expected {expected}, got {}",
                        value.kind()
                    )));
                }
            }
            Instruction::Return => {
                let value = stack.pop().unwrap_or(Value::Null);
                if let Some(popped) = frames.pop() {
                    locals.truncate(popped.base);
                }
                if frames.is_empty() {
                    return Ok(Some(value));
                }
                stack.push(value);
            }
            Instruction::Halt => {
                frames.clear();
                locals.clear();
                return Ok(Some(stack.pop().unwrap_or(Value::Null)));
            }
        }
        Ok(None)
    }
}

impl Execution<'static> {
    /// Start an execution that owns its bytecode and can outlive its loader.
    pub fn start_owned(bytecode: Bytecode) -> Result<Self, VmError> {
        Self::from_bytecode(Cow::Owned(bytecode))
    }
}

fn display_command(kind: &str, args: &[Value]) -> Result<Option<DisplayCommand>, VmError> {
    let command = match (kind, args) {
        ("screen", [color]) => {
            DisplayCommand::Screen(display_number(color, PALETTE_SIZE, "screen color")?)
        }
        ("screen", _) => return Err(VmError("screen expects one argument".into())),
        ("pixel", [x, y, color]) => DisplayCommand::Pixel {
            x: display_number(x, SCREEN_WIDTH, "pixel x")?,
            y: display_number(y, SCREEN_HEIGHT, "pixel y")?,
            color: display_number(color, PALETTE_SIZE, "pixel color")?,
        },
        ("pixel", _) => return Err(VmError("pixel expects three arguments".into())),
        ("tone", [freq, duration]) => DisplayCommand::Tone {
            freq: tone_number(freq, 0, MAX_TONE_FREQ, "tone frequency")?,
            duration_ms: tone_number(duration, 1, MAX_TONE_MS, "tone duration")?,
        },
        ("tone", _) => return Err(VmError("tone expects two arguments".into())),
        ("present", []) => DisplayCommand::Present,
        _ => return Ok(None),
    };
    Ok(Some(command))
}

fn tone_number(value: &Value, min: u16, max: u16, name: &str) -> Result<u16, VmError> {
    let number = match value {
        Value::Number(number) => u16::try_from(*number)
            .ok()
            .filter(|number| (*number >= min) && (*number <= max)),
        _ => None,
    };
    number.ok_or_else(|| VmError(format!("{name} must be an integer in {min}..{max}")))
}

fn sprite_commands(args: &[Value]) -> Result<Vec<DisplayCommand>, VmError> {
    let [Value::Number(origin_x), Value::Number(origin_y), Value::Array(rows)] = args else {
        return Err(VmError(
            "sprite expects (number, number, array of strings)".into(),
        ));
    };
    if rows.len() > usize::from(SCREEN_HEIGHT) {
        return Err(VmError(format!(
            "sprite height must be at most {SCREEN_HEIGHT}"
        )));
    }
    let mut commands = Vec::new();
    for (dy, row) in rows.iter().enumerate() {
        let Value::String(text) = row else {
            return Err(VmError("sprite rows must be strings".into()));
        };
        for (dx, ch) in text.chars().enumerate() {
            if dx >= usize::from(SCREEN_WIDTH) {
                return Err(VmError(format!(
                    "sprite width must be at most {SCREEN_WIDTH}"
                )));
            }
            let color = match ch {
                '.' | ' ' => None,
                '0'..='9' => Some(ch as u8 - b'0'),
                'a'..='f' => Some(ch as u8 - b'a' + 10),
                'A'..='F' => Some(ch as u8 - b'A' + 10),
                _ => {
                    return Err(VmError(format!(
                        "invalid sprite pixel `{ch}` (expected 0-9, a-f, or .)"
                    )))
                }
            };
            if let Some(color) = color {
                let x = origin_x.saturating_add(dx as i64);
                let y = origin_y.saturating_add(dy as i64);
                if (0..i64::from(SCREEN_WIDTH)).contains(&x)
                    && (0..i64::from(SCREEN_HEIGHT)).contains(&y)
                {
                    commands.push(DisplayCommand::Pixel {
                        x: x as u8,
                        y: y as u8,
                        color,
                    });
                }
            }
        }
    }
    Ok(commands)
}

fn display_number(value: &Value, limit: u8, name: &str) -> Result<u8, VmError> {
    let number = match value {
        Value::Number(number) => u8::try_from(*number).ok().filter(|number| *number < limit),
        _ => None,
    };
    number.ok_or_else(|| VmError(format!("{name} must be an integer in 0..{}", limit - 1)))
}

const MAX_VALUE_DEPTH: usize = 128;
const MAX_VALUE_ITEMS: usize = 65_536;
const MAX_VALUE_TEXT_BYTES: usize = 16 * 1024 * 1024;

#[inline]
fn push_checked(stack: &mut Vec<Value>, value: Value) -> Result<(), VmError> {
    if matches!(value, Value::Null | Value::Bool(_) | Value::Number(_)) {
        stack.push(value);
        return Ok(());
    }
    let mut items = MAX_VALUE_ITEMS;
    let mut bytes = MAX_VALUE_TEXT_BYTES;
    if !fits_value_budget(&value, 0, &mut items, &mut bytes) {
        return Err(VmError("collection exceeds value budget".into()));
    }
    stack.push(value);
    Ok(())
}

fn fits_value_budget(value: &Value, depth: usize, items: &mut usize, bytes: &mut usize) -> bool {
    if depth > MAX_VALUE_DEPTH || !consume_budget(items, 1) {
        return false;
    }
    match value {
        Value::String(text) => consume_budget(bytes, text.len()),
        Value::Array(values) => values
            .iter()
            .all(|value| fits_value_budget(value, depth + 1, items, bytes)),
        Value::Object(fields) => fields.iter().all(|(key, value)| {
            consume_budget(bytes, key.len()) && fits_value_budget(value, depth + 1, items, bytes)
        }),
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
    }
}

fn consume_budget(remaining: &mut usize, amount: usize) -> bool {
    if let Some(balance) = remaining.checked_sub(amount) {
        *remaining = balance;
        true
    } else {
        false
    }
}

fn heap_bytes(value: &Value, seen: &mut BTreeSet<usize>) -> usize {
    match value {
        Value::String(text) => text.len(),
        Value::Array(values) if seen.insert(Arc::as_ptr(values) as usize) => values
            .iter()
            .fold(core::mem::size_of_val(values.as_slice()), |bytes, value| {
                bytes.saturating_add(heap_bytes(value, seen))
            }),
        Value::Object(fields) if seen.insert(Arc::as_ptr(fields) as usize) => {
            fields.iter().fold(0usize, |bytes, (key, value)| {
                bytes
                    .saturating_add(core::mem::size_of::<(String, Value)>())
                    .saturating_add(key.len())
                    .saturating_add(heap_bytes(value, seen))
            })
        }
        _ => 0,
    }
}

#[inline]
fn index_value(value: &Value, index: &Value) -> Result<Value, VmError> {
    match (value, index) {
        (Value::Array(array), Value::Number(index)) => usize::try_from(*index)
            .ok()
            .and_then(|index| array.get(index).cloned())
            .ok_or_else(|| VmError(format!("array index {index} out of bounds"))),
        (Value::Object(object), Value::String(key)) => {
            Ok(object.get(key).cloned().unwrap_or(Value::Null))
        }
        (Value::Array(_), _) => Err(VmError("array index must be a number".into())),
        (Value::Object(_), _) => Err(VmError("object key must be a string".into())),
        _ => Err(VmError(format!("cannot index {}", value.kind()))),
    }
}

#[inline]
fn pop_number(stack: &mut Vec<Value>) -> Result<i64, VmError> {
    match stack
        .pop()
        .ok_or_else(|| VmError("stack underflow".into()))?
    {
        Value::Number(v) => Ok(v),
        other => Err(VmError(format!("expected number, got {}", other))),
    }
}
fn take_args(stack: &mut Vec<Value>, count: usize) -> Result<Vec<Value>, VmError> {
    if count > stack.len() {
        return Err(VmError("stack underflow".into()));
    }
    Ok(stack.split_off(stack.len() - count))
}

pub fn escape_json(value: &str) -> String {
    use core::fmt::Write;
    let mut escaped = String::new();
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character <= '\u{1f}' => {
                write!(escaped, "\\u{:04x}", u32::from(character)).unwrap();
            }
            character => escaped.push(character),
        }
    }
    escaped
}

pub fn value_to_json(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(v) => v.to_string(),
        Value::Number(v) => v.to_string(),
        Value::String(v) => format!("\"{}\"", escape_json(v)),
        Value::Array(v) => {
            let values = v.iter().map(value_to_json).collect::<Vec<_>>().join(",");
            format!("[{values}]")
        }
        Value::Object(v) => {
            let entries = v
                .iter()
                .map(|(key, value)| format!("\"{}\":{}", escape_json(key), value_to_json(value)))
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{entries}}}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "std")]
    use std::io;

    #[test]
    fn heap_estimate_counts_shared_collections_once() {
        let array = Value::Array(Arc::new(vec![Value::String("abc".into())]));
        let bytecode = Bytecode::new(vec![Function {
            name: "main".into(),
            params: Vec::new(),
            locals: 1,
            code: vec![
                Instruction::Const(array),
                Instruction::Store(0),
                Instruction::Load(0),
                Instruction::Halt,
            ],
        }]);
        let mut vm = Vm::default();
        let mut execution = Execution::start(&bytecode).unwrap();
        assert_eq!(execution.heap_bytes(), 0);
        for _ in 0..3 {
            execution.step(&mut vm).unwrap();
            assert_eq!(execution.heap_bytes(), core::mem::size_of::<Value>() + 3);
        }
    }

    #[test]
    fn resource_budget_rejects_deep_constants_and_expanded_collections() {
        let mut deep = Value::Null;
        for _ in 0..=MAX_VALUE_DEPTH {
            deep = Value::Array(Arc::new(vec![deep]));
        }
        let mut wide = Value::Null;
        for _ in 0..16 {
            wide = Value::Array(Arc::new(vec![wide.clone(), wide]));
        }
        let mut vm = Vm::default();
        for value in [deep, wide] {
            let bytecode = Bytecode::new(vec![Function {
                name: "main".into(),
                params: Vec::new(),
                locals: 0,
                code: vec![Instruction::Const(value), Instruction::Halt],
            }]);
            assert!(vm.run(&bytecode).unwrap_err().is_resource_limit());
        }
    }

    #[test]
    fn arithmetic_and_encode() {
        let bc = Bytecode::new(vec![Function {
            name: "main".into(),
            params: vec![],
            locals: 0,
            code: vec![
                Instruction::Const(Value::Number(2)),
                Instruction::Const(Value::Number(3)),
                Instruction::Add,
                Instruction::Halt,
            ],
        }]);
        let mut vm = Vm::default();
        assert_eq!(vm.run(&bc).unwrap(), Value::Number(5));
        #[cfg(feature = "std")]
        {
            let mut b = Vec::new();
            bc.encode(&mut b).unwrap();
            assert_eq!(Bytecode::decode(&b[..]).unwrap(), bc);
        }
    }

    #[test]
    fn render_events_are_json() {
        let bc = Bytecode::new(vec![Function {
            name: "main".into(),
            params: vec![],
            locals: 0,
            code: vec![
                Instruction::Const(Value::Number(4)),
                Instruction::Render("cube".into(), 1),
                Instruction::Halt,
            ],
        }]);
        let mut vm = Vm::default();
        vm.run(&bc).unwrap();
        assert_eq!(
            vm.events,
            vec![r#"{"type":"render.cube","args":[4]}"#.to_string()]
        );
    }

    #[test]
    fn instruction_budget_stops_non_terminating_code() {
        let bc = Bytecode::new(vec![Function {
            name: "main".into(),
            params: vec![],
            locals: 0,
            code: vec![Instruction::Jump(0)],
        }]);
        let mut vm = Vm {
            max_instructions: 8,
            ..Vm::default()
        };
        let error = vm.run(&bc).unwrap_err();
        assert_eq!(error.to_string(), "instruction budget exhausted");
    }

    #[test]
    fn frame_budget_renews_at_present_and_preserves_the_total_limit() {
        let bytecode = Bytecode::new(vec![Function {
            name: "main".into(),
            params: vec![],
            locals: 0,
            code: vec![
                Instruction::Render("present".into(), 0),
                Instruction::Pop,
                Instruction::Jump(0),
            ],
        }]);
        let mut vm = Vm {
            max_instructions: 7,
            max_instructions_per_frame: Some(3),
            capture_render_events: false,
            ..Vm::default()
        };
        let mut execution = Execution::start(&bytecode).unwrap();
        for _ in 0..7 {
            assert!(execution.step(&mut vm).unwrap().is_none());
        }
        assert_eq!(execution.frame(), 3);
        assert_eq!(
            execution.step(&mut vm).unwrap_err().0,
            "instruction budget exhausted"
        );

        vm.max_instructions_per_frame = Some(2);
        let mut execution = Execution::start(&bytecode).unwrap();
        for _ in 0..3 {
            assert!(execution.step(&mut vm).unwrap().is_none());
        }
        let error = execution.step(&mut vm).unwrap_err();
        assert_eq!(error.0, "frame instruction budget exhausted");
        assert!(error.is_resource_limit());
        assert_eq!(execution.frame(), 1);
    }

    #[test]
    fn call_depth_limit_stops_recursive_bytecode() {
        let bc = Bytecode::new(vec![
            Function {
                name: "main".into(),
                params: vec![],
                locals: 0,
                code: vec![Instruction::Call("recurse".into(), 0), Instruction::Halt],
            },
            Function {
                name: "recurse".into(),
                params: vec![],
                locals: 0,
                code: vec![Instruction::Call("recurse".into(), 0), Instruction::Return],
            },
        ]);
        let mut vm = Vm {
            max_call_depth: 4,
            ..Vm::default()
        };
        let error = vm.run(&bc).unwrap_err();
        assert_eq!(error.to_string(), "maximum call depth exceeded");
    }

    #[test]
    fn calls_move_arguments_in_order_and_keep_the_arity_error_snapshot() {
        let mut bytecode = Bytecode::new(vec![
            Function {
                name: "main".into(),
                params: vec![],
                locals: 0,
                code: vec![
                    Instruction::Const(Value::Number(99)),
                    Instruction::Const(Value::Number(21)),
                    Instruction::Const(Value::Number(3)),
                    Instruction::Call("subtract".into(), 2),
                    Instruction::Halt,
                ],
            },
            Function {
                name: "subtract".into(),
                params: vec!["left".into(), "right".into()],
                locals: 3,
                code: vec![
                    Instruction::Load(0),
                    Instruction::Load(1),
                    Instruction::Sub,
                    Instruction::Return,
                ],
            },
        ]);
        let mut vm = Vm::default();
        assert_eq!(vm.run(&bytecode).unwrap(), Value::Number(18));

        bytecode.functions[1].params.pop();
        let mut execution = Execution::start(&bytecode).unwrap();
        for _ in 0..3 {
            assert!(execution.step(&mut vm).unwrap().is_none());
        }
        let error = execution.step(&mut vm).unwrap_err();
        assert_eq!(error.0, "function `subtract` expects 1 arguments, got 2");
        assert_eq!(execution.snapshot().stack, &[Value::Number(99)]);
    }

    #[test]
    fn vm_rejects_invalid_control_flow_and_stack_access() {
        let invalid_jump = Bytecode::new(vec![Function {
            name: "main".into(),
            params: vec![],
            locals: 0,
            code: vec![Instruction::Jump(1)],
        }]);
        let mut vm = Vm::default();
        assert_eq!(
            vm.run(&invalid_jump).unwrap_err().to_string(),
            "jump target out of bounds"
        );

        let underflow = Bytecode::new(vec![Function {
            name: "main".into(),
            params: vec![],
            locals: 0,
            code: vec![Instruction::Add, Instruction::Halt],
        }]);
        assert_eq!(
            vm.run(&underflow).unwrap_err().to_string(),
            "stack underflow"
        );
    }

    #[test]
    #[cfg(feature = "std")]
    fn decode_rejects_unknown_instruction_tags() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"QBC0");
        bytes.extend_from_slice(&[1, 1]);
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(b"main");
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.push(255);
        let error = Bytecode::decode(&bytes[..]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    #[cfg(feature = "std")]
    fn decode_rejects_unreasonably_large_tables() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"QBC0");
        bytes.extend_from_slice(&[1, 1]);
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        let error = Bytecode::decode(&bytes[..]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("function count"));
    }
}
