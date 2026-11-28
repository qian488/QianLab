use std::fmt;
use std::io::{self, Read, Write};

const MAX_DECODE_ITEMS: usize = 1_000_000;
const MAX_DECODE_STRING_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(i64),
    String(String),
}

impl Value {
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(v) => *v,
            Value::Number(v) => *v != 0,
            Value::String(v) => !v.is_empty(),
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
        }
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
        Self {
            magic: *b"QBC0",
            format_version: 1,
            isa_version: 1,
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
impl std::error::Error for VmError {}

impl VmError {
    /// Returns true when execution stopped because a configured VM budget was reached.
    pub fn is_resource_limit(&self) -> bool {
        matches!(
            self.0.as_str(),
            "instruction budget exhausted" | "maximum call depth exceeded"
        )
    }
}

struct Frame {
    function: usize,
    ip: usize,
    locals: Vec<Value>,
}

pub struct Vm {
    pub output: Vec<String>,
    pub events: Vec<String>,
    pub max_instructions: usize,
    pub max_call_depth: usize,
}

impl Default for Vm {
    fn default() -> Self {
        Self {
            output: Vec::new(),
            events: Vec::new(),
            max_instructions: 1_000_000,
            max_call_depth: 1024,
        }
    }
}

impl Vm {
    pub fn run(&mut self, bytecode: &Bytecode) -> Result<Value, VmError> {
        if bytecode.magic != *b"QBC0" {
            return Err(VmError("invalid bytecode magic".into()));
        }
        if bytecode.format_version != 1 || bytecode.isa_version != 1 {
            return Err(VmError("unsupported bytecode version".into()));
        }
        if bytecode.entry >= bytecode.functions.len() {
            return Err(VmError("invalid entry function".into()));
        }
        let mut stack: Vec<Value> = Vec::new();
        let main_locals = vec![Value::Null; bytecode.functions[bytecode.entry].locals];
        let mut frames = vec![Frame {
            function: bytecode.entry,
            ip: 0,
            locals: main_locals,
        }];
        let mut steps = 0usize;
        loop {
            steps += 1;
            if steps > self.max_instructions {
                return Err(VmError("instruction budget exhausted".into()));
            }
            let frame_idx = frames.len() - 1;
            let function_idx = frames[frame_idx].function;
            let ip = frames[frame_idx].ip;
            let function = bytecode
                .functions
                .get(function_idx)
                .ok_or_else(|| VmError("invalid function index".into()))?;
            let instruction = function
                .code
                .get(ip)
                .cloned()
                .ok_or_else(|| VmError("instruction pointer out of bounds".into()))?;
            frames[frame_idx].ip += 1;
            match instruction.clone() {
                Instruction::Const(v) => stack.push(v),
                Instruction::Load(slot) => stack.push(
                    frames[frame_idx]
                        .locals
                        .get(slot)
                        .cloned()
                        .ok_or_else(|| VmError("local slot out of bounds".into()))?,
                ),
                Instruction::Store(slot) => {
                    let v = stack
                        .pop()
                        .ok_or_else(|| VmError("stack underflow".into()))?;
                    if slot >= frames[frame_idx].locals.len() {
                        return Err(VmError("local slot out of bounds".into()));
                    }
                    frames[frame_idx].locals[slot] = v;
                }
                Instruction::Pop => {
                    stack
                        .pop()
                        .ok_or_else(|| VmError("stack underflow".into()))?;
                }
                Instruction::Add | Instruction::Sub | Instruction::Mul | Instruction::Div => {
                    let b = pop_number(&mut stack)?;
                    let a = pop_number(&mut stack)?;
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
                    stack.push(Value::Number(
                        value.ok_or_else(|| VmError("integer overflow".into()))?,
                    ));
                }
                Instruction::Eq => {
                    let b = stack
                        .pop()
                        .ok_or_else(|| VmError("stack underflow".into()))?;
                    let a = stack
                        .pop()
                        .ok_or_else(|| VmError("stack underflow".into()))?;
                    stack.push(Value::Bool(a == b));
                }
                Instruction::Ne => {
                    let b = stack
                        .pop()
                        .ok_or_else(|| VmError("stack underflow".into()))?;
                    let a = stack
                        .pop()
                        .ok_or_else(|| VmError("stack underflow".into()))?;
                    stack.push(Value::Bool(a != b));
                }
                Instruction::Lt | Instruction::Le | Instruction::Gt | Instruction::Ge => {
                    let b = pop_number(&mut stack)?;
                    let a = pop_number(&mut stack)?;
                    let value = match instruction {
                        Instruction::Lt => a < b,
                        Instruction::Le => a <= b,
                        Instruction::Gt => a > b,
                        Instruction::Ge => a >= b,
                        _ => false,
                    };
                    stack.push(Value::Bool(value));
                }
                Instruction::Not => {
                    let v = stack
                        .pop()
                        .ok_or_else(|| VmError("stack underflow".into()))?;
                    stack.push(Value::Bool(!v.is_truthy()));
                }
                Instruction::Neg => {
                    let v = pop_number(&mut stack)?;
                    stack.push(Value::Number(
                        v.checked_neg()
                            .ok_or_else(|| VmError("integer overflow".into()))?,
                    ));
                }
                Instruction::Jump(target) => {
                    if target >= function.code.len() {
                        return Err(VmError("jump target out of bounds".into()));
                    }
                    frames[frame_idx].ip = target;
                }
                Instruction::JumpIfFalse(target) => {
                    let v = stack
                        .pop()
                        .ok_or_else(|| VmError("stack underflow".into()))?;
                    if !v.is_truthy() {
                        if target >= function.code.len() {
                            return Err(VmError("jump target out of bounds".into()));
                        }
                        frames[frame_idx].ip = target;
                    }
                }
                Instruction::Call(name, argc) => {
                    let target = bytecode
                        .functions
                        .iter()
                        .position(|f| f.name == name)
                        .ok_or_else(|| VmError(format!("unknown function `{}`", name)))?;
                    if frames.len() >= self.max_call_depth {
                        return Err(VmError("maximum call depth exceeded".into()));
                    }
                    if argc > stack.len() {
                        return Err(VmError("stack underflow on call".into()));
                    }
                    let args = stack.split_off(stack.len() - argc);
                    let f = &bytecode.functions[target];
                    if args.len() != f.params.len() {
                        return Err(VmError(format!(
                            "function `{}` expects {} arguments, got {}",
                            name,
                            f.params.len(),
                            args.len()
                        )));
                    }
                    let mut locals = vec![Value::Null; f.locals.max(f.params.len())];
                    for (i, arg) in args.into_iter().enumerate() {
                        locals[i] = arg;
                    }
                    frames.push(Frame {
                        function: target,
                        ip: 0,
                        locals,
                    });
                }
                Instruction::Print(argc) => {
                    let args = take_args(&mut stack, argc)?;
                    let text = args
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(" ");
                    self.output.push(text);
                    stack.push(Value::Null);
                }
                Instruction::Emit(argc) => {
                    let args = take_args(&mut stack, argc)?;
                    let text = args
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(" ");
                    self.events.push(text.clone());
                    stack.push(Value::Null);
                }
                Instruction::Render(kind, argc) => {
                    let args = take_args(&mut stack, argc)?;
                    let encoded = args.iter().map(value_to_json).collect::<Vec<_>>().join(",");
                    self.events.push(format!(
                        "{{\"type\":\"render.{}\",\"args\":[{}]}}",
                        escape_json(&kind),
                        encoded
                    ));
                    stack.push(Value::Null);
                }
                Instruction::Return => {
                    let value = stack.pop().unwrap_or(Value::Null);
                    frames.pop();
                    if frames.is_empty() {
                        return Ok(value);
                    }
                    stack.push(value);
                }
                Instruction::Halt => return Ok(stack.pop().unwrap_or(Value::Null)),
            }
        }
    }
}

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

// A compact, deterministic binary format for qian compile/disasm.
impl Bytecode {
    pub fn encode<W: Write>(&self, mut w: W) -> io::Result<()> {
        w.write_all(&self.magic)?;
        w.write_all(&[self.format_version, self.isa_version])?;
        write_u32(&mut w, self.entry as u32)?;
        write_u32(&mut w, self.functions.len() as u32)?;
        for f in &self.functions {
            write_str(&mut w, &f.name)?;
            write_u32(&mut w, f.params.len() as u32)?;
            for p in &f.params {
                write_str(&mut w, p)?;
            }
            write_u32(&mut w, f.locals as u32)?;
            write_u32(&mut w, f.code.len() as u32)?;
            for ins in &f.code {
                encode_instruction(&mut w, ins)?;
            }
        }
        Ok(())
    }
    pub fn decode<R: Read>(mut r: R) -> io::Result<Self> {
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic)?;
        let format_version = read_u8(&mut r)?;
        let isa_version = read_u8(&mut r)?;
        let entry = read_u32(&mut r)? as usize;
        let count = read_count(&mut r, "function count")?;
        let mut functions = Vec::with_capacity(count);
        for _ in 0..count {
            let name = read_str(&mut r)?;
            let pc = read_count(&mut r, "parameter count")?;
            let mut params = Vec::with_capacity(pc);
            for _ in 0..pc {
                params.push(read_str(&mut r)?);
            }
            let locals = read_count(&mut r, "local count")?;
            let ic = read_count(&mut r, "instruction count")?;
            let mut code = Vec::with_capacity(ic);
            for _ in 0..ic {
                code.push(decode_instruction(&mut r)?);
            }
            functions.push(Function {
                name,
                params,
                locals,
                code,
            });
        }
        Ok(Self {
            magic,
            format_version,
            isa_version,
            functions,
            entry,
        })
    }
}
fn write_u32<W: Write>(w: &mut W, n: u32) -> io::Result<()> {
    w.write_all(&n.to_le_bytes())
}
fn read_u32<R: Read>(r: &mut R) -> io::Result<u32> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}
fn read_u8<R: Read>(r: &mut R) -> io::Result<u8> {
    let mut b = [0];
    r.read_exact(&mut b)?;
    Ok(b[0])
}
fn read_count<R: Read>(r: &mut R, label: &str) -> io::Result<usize> {
    let count = read_u32(r)? as usize;
    if count > MAX_DECODE_ITEMS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} exceeds decoder limit", label),
        ));
    }
    Ok(count)
}
fn write_str<W: Write>(w: &mut W, s: &str) -> io::Result<()> {
    write_u32(w, s.len() as u32)?;
    w.write_all(s.as_bytes())
}
fn read_str<R: Read>(r: &mut R) -> io::Result<String> {
    let n = read_u32(r)? as usize;
    if n > MAX_DECODE_STRING_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "string exceeds decoder limit",
        ));
    }
    let mut b = vec![0; n];
    r.read_exact(&mut b)?;
    String::from_utf8(b).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
fn encode_instruction<W: Write>(w: &mut W, i: &Instruction) -> io::Result<()> {
    let tag = match i {
        Instruction::Const(_) => 0,
        Instruction::Load(_) => 1,
        Instruction::Store(_) => 2,
        Instruction::Pop => 3,
        Instruction::Add => 4,
        Instruction::Sub => 5,
        Instruction::Mul => 6,
        Instruction::Div => 7,
        Instruction::Eq => 8,
        Instruction::Ne => 9,
        Instruction::Lt => 10,
        Instruction::Le => 11,
        Instruction::Gt => 12,
        Instruction::Ge => 13,
        Instruction::Not => 14,
        Instruction::Neg => 15,
        Instruction::Jump(_) => 16,
        Instruction::JumpIfFalse(_) => 17,
        Instruction::Call(_, _) => 18,
        Instruction::Print(_) => 19,
        Instruction::Emit(_) => 20,
        Instruction::Render(_, _) => 23,
        Instruction::Return => 21,
        Instruction::Halt => 22,
    };
    w.write_all(&[tag])?;
    match i {
        Instruction::Const(v) => encode_value(w, v),
        Instruction::Load(n)
        | Instruction::Store(n)
        | Instruction::Jump(n)
        | Instruction::JumpIfFalse(n)
        | Instruction::Print(n)
        | Instruction::Emit(n) => write_u32(w, *n as u32),
        Instruction::Call(name, n) | Instruction::Render(name, n) => {
            write_str(w, name)?;
            write_u32(w, *n as u32)
        }
        _ => Ok(()),
    }
}
fn decode_instruction<R: Read>(r: &mut R) -> io::Result<Instruction> {
    let t = read_u8(r)?;
    let operand = |r: &mut R| read_u32(r).map(|v| v as usize);
    match t {
        0 => Ok(Instruction::Const(decode_value(r)?)),
        1 => Ok(Instruction::Load(operand(r)?)),
        2 => Ok(Instruction::Store(operand(r)?)),
        3 => Ok(Instruction::Pop),
        4 => Ok(Instruction::Add),
        5 => Ok(Instruction::Sub),
        6 => Ok(Instruction::Mul),
        7 => Ok(Instruction::Div),
        8 => Ok(Instruction::Eq),
        9 => Ok(Instruction::Ne),
        10 => Ok(Instruction::Lt),
        11 => Ok(Instruction::Le),
        12 => Ok(Instruction::Gt),
        13 => Ok(Instruction::Ge),
        14 => Ok(Instruction::Not),
        15 => Ok(Instruction::Neg),
        16 => Ok(Instruction::Jump(operand(r)?)),
        17 => Ok(Instruction::JumpIfFalse(operand(r)?)),
        18 => {
            let name = read_str(r)?;
            let argc = operand(r)?;
            Ok(Instruction::Call(name, argc))
        }
        19 => Ok(Instruction::Print(operand(r)?)),
        20 => Ok(Instruction::Emit(operand(r)?)),
        21 => Ok(Instruction::Return),
        22 => Ok(Instruction::Halt),
        23 => {
            let name = read_str(r)?;
            let argc = operand(r)?;
            Ok(Instruction::Render(name, argc))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown instruction",
        )),
    }
}
fn encode_value<W: Write>(w: &mut W, v: &Value) -> io::Result<()> {
    match v {
        Value::Null => w.write_all(&[0]),
        Value::Bool(b) => w.write_all(&[1, *b as u8]),
        Value::Number(n) => {
            w.write_all(&[2])?;
            w.write_all(&n.to_le_bytes())
        }
        Value::String(s) => {
            w.write_all(&[3])?;
            write_str(w, s)
        }
    }
}
fn decode_value<R: Read>(r: &mut R) -> io::Result<Value> {
    match read_u8(r)? {
        0 => Ok(Value::Null),
        1 => Ok(Value::Bool(read_u8(r)? != 0)),
        2 => {
            let mut b = [0; 8];
            r.read_exact(&mut b)?;
            Ok(Value::Number(i64::from_le_bytes(b)))
        }
        3 => Ok(Value::String(read_str(r)?)),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "unknown value")),
    }
}

fn escape_json(value: &str) -> String {
    value
        .chars()
        .flat_map(|ch| match ch {
            '"' => "\\\"".chars().collect::<Vec<_>>(),
            '\\' => "\\\\".chars().collect(),
            '\n' => "\\n".chars().collect(),
            '\r' => "\\r".chars().collect(),
            '\t' => "\\t".chars().collect(),
            c => vec![c],
        })
        .collect()
}

fn value_to_json(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(v) => v.to_string(),
        Value::Number(v) => v.to_string(),
        Value::String(v) => format!("\"{}\"", escape_json(v)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut b = Vec::new();
        bc.encode(&mut b).unwrap();
        assert_eq!(Bytecode::decode(&b[..]).unwrap(), bc);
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
