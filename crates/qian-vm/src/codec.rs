use super::{Builtin, Bytecode, Function, Instruction, Value, ValueType, VmError};
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
#[cfg(feature = "std")]
use std::io::{self, Read, Write};

const MAX_DECODE_ITEMS: usize = 1_000_000;
const MAX_DECODE_STRING_BYTES: usize = 16 * 1024 * 1024;

// A compact, deterministic binary format for qian compile/disasm.
impl Bytecode {
    /// Encode bytecode into a deterministic byte vector, including on `no_std` targets.
    pub fn encode_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.magic);
        out.push(self.format_version);
        out.push(self.isa_version);
        push_u32(&mut out, self.entry as u32);
        push_u32(&mut out, self.functions.len() as u32);
        for f in &self.functions {
            push_str(&mut out, &f.name);
            push_u32(&mut out, f.params.len() as u32);
            for p in &f.params {
                push_str(&mut out, p);
            }
            push_u32(&mut out, f.locals as u32);
            push_u32(&mut out, f.code.len() as u32);
            for ins in &f.code {
                encode_instruction_vec(&mut out, ins);
            }
        }
        out
    }

    #[cfg(feature = "std")]
    pub fn encode<W: Write>(&self, mut w: W) -> io::Result<()> {
        w.write_all(&self.encode_bytes())
    }
    /// Decode bytecode held in a byte slice, including on no_std targets.
    pub fn decode_bytes(bytes: &[u8]) -> Result<Self, VmError> {
        Self::decode_from(bytes)
    }

    #[cfg(feature = "std")]
    pub fn decode<R: Read>(r: R) -> io::Result<Self> {
        Self::decode_from(Stream(r))
    }

    fn decode_from<R: Input>(mut r: R) -> Result<Self, R::Error> {
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic)?;
        let format_version = read_u8(&mut r)?;
        let isa_version = read_u8(&mut r)?;
        if magic != *b"QBC0" {
            return Err(R::invalid("invalid bytecode magic"));
        }
        if format_version != 1 || !matches!(isa_version, 1 | 2) {
            return Err(R::invalid("unsupported bytecode version"));
        }
        let entry = read_u32(&mut r)? as usize;
        let count = read_count(&mut r, "function count")?;
        if entry >= count {
            return Err(R::invalid("invalid entry function"));
        }
        let mut functions = Vec::new();
        for _ in 0..count {
            let name = read_str(&mut r)?;
            let pc = read_count(&mut r, "parameter count")?;
            let mut params = Vec::new();
            for _ in 0..pc {
                params.push(read_str(&mut r)?);
            }
            let locals = read_count(&mut r, "local count")?;
            let ic = read_count(&mut r, "instruction count")?;
            let mut code = Vec::new();
            for _ in 0..ic {
                let instruction = decode_instruction(&mut r)?;
                if isa_version == 1 && instruction.requires_isa_2() {
                    return Err(R::invalid("instruction requires ISA 2"));
                }
                code.push(instruction);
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
trait Input {
    type Error;
    fn read_exact(&mut self, buffer: &mut [u8]) -> Result<(), Self::Error>;
    fn invalid(message: impl Into<String>) -> Self::Error;
}

impl Input for &[u8] {
    type Error = VmError;

    fn read_exact(&mut self, buffer: &mut [u8]) -> Result<(), Self::Error> {
        let (source, remaining) = self
            .split_at_checked(buffer.len())
            .ok_or_else(|| VmError("unexpected end of bytecode".into()))?;
        buffer.copy_from_slice(source);
        *self = remaining;
        Ok(())
    }

    fn invalid(message: impl Into<String>) -> Self::Error {
        VmError(message.into())
    }
}

#[cfg(feature = "std")]
struct Stream<R>(R);

#[cfg(feature = "std")]
impl<R: Read> Input for Stream<R> {
    type Error = io::Error;

    fn read_exact(&mut self, buffer: &mut [u8]) -> io::Result<()> {
        self.0.read_exact(buffer)
    }

    fn invalid(message: impl Into<String>) -> Self::Error {
        io::Error::new(io::ErrorKind::InvalidData, message.into())
    }
}

fn push_u32(out: &mut Vec<u8>, n: u32) {
    out.extend_from_slice(&n.to_le_bytes());
}
fn read_u32<R: Input>(r: &mut R) -> Result<u32, R::Error> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}
fn read_u8<R: Input>(r: &mut R) -> Result<u8, R::Error> {
    let mut b = [0];
    r.read_exact(&mut b)?;
    Ok(b[0])
}
fn read_count<R: Input>(r: &mut R, label: &str) -> Result<usize, R::Error> {
    let count = read_u32(r)? as usize;
    if count > MAX_DECODE_ITEMS {
        return Err(R::invalid(format!("{label} exceeds decoder limit")));
    }
    Ok(count)
}
fn push_str(out: &mut Vec<u8>, s: &str) {
    push_u32(out, s.len() as u32);
    out.extend_from_slice(s.as_bytes());
}
fn read_str<R: Input>(r: &mut R) -> Result<String, R::Error> {
    let n = read_u32(r)? as usize;
    if n > MAX_DECODE_STRING_BYTES {
        return Err(R::invalid("string exceeds decoder limit"));
    }
    let mut b = vec![0; n];
    r.read_exact(&mut b)?;
    String::from_utf8(b).map_err(|error| R::invalid(error.to_string()))
}
fn encode_instruction_vec(out: &mut Vec<u8>, i: &Instruction) {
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
        Instruction::Array(_) => 24,
        Instruction::Object(_) => 25,
        Instruction::Index => 26,
        Instruction::Builtin(_) => 27,
        Instruction::CheckType(_) => 28,
    };
    out.push(tag);
    match i {
        Instruction::Const(v) => encode_value_vec(out, v),
        Instruction::Load(n)
        | Instruction::Store(n)
        | Instruction::Jump(n)
        | Instruction::JumpIfFalse(n)
        | Instruction::Print(n)
        | Instruction::Emit(n)
        | Instruction::Array(n) => push_u32(out, *n as u32),
        Instruction::Call(name, n) | Instruction::Render(name, n) => {
            push_str(out, name);
            push_u32(out, *n as u32);
        }
        Instruction::Object(keys) => {
            push_u32(out, keys.len() as u32);
            for key in keys {
                push_str(out, key);
            }
        }
        Instruction::Builtin(function) => out.push(*function as u8),
        Instruction::CheckType(expected) => out.push(*expected as u8),
        _ => {}
    }
}
fn decode_instruction<R: Input>(r: &mut R) -> Result<Instruction, R::Error> {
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
        24 => Ok(Instruction::Array(read_count(r, "array length")?)),
        25 => Ok(Instruction::Object(
            (0..read_count(r, "object field count")?)
                .map(|_| read_str(r))
                .collect::<Result<_, _>>()?,
        )),
        26 => Ok(Instruction::Index),
        27 => Builtin::decode(read_u8(r)?)
            .map(Instruction::Builtin)
            .ok_or_else(|| R::invalid("unknown builtin")),
        28 => Ok(Instruction::CheckType(match read_u8(r)? {
            0 => ValueType::Null,
            1 => ValueType::Bool,
            2 => ValueType::Number,
            3 => ValueType::String,
            4 => ValueType::Array,
            5 => ValueType::Object,
            _ => return Err(R::invalid("unknown value type")),
        })),
        _ => Err(R::invalid("unknown instruction")),
    }
}
fn encode_value_vec(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Null => out.push(0),
        Value::Bool(b) => {
            out.push(1);
            out.push(*b as u8);
        }
        Value::Number(n) => {
            out.push(2);
            out.extend_from_slice(&n.to_le_bytes());
        }
        Value::String(s) => {
            out.push(3);
            push_str(out, s);
        }
        Value::Array(values) => {
            out.push(4);
            push_u32(out, values.len() as u32);
            for value in values.iter() {
                encode_value_vec(out, value);
            }
        }
        Value::Object(fields) => {
            out.push(5);
            push_u32(out, fields.len() as u32);
            for (key, value) in fields.iter() {
                push_str(out, key);
                encode_value_vec(out, value);
            }
        }
    }
}
fn decode_value<R: Input>(r: &mut R) -> Result<Value, R::Error> {
    decode_value_at_depth(r, 0)
}

fn decode_value_at_depth<R: Input>(r: &mut R, depth: usize) -> Result<Value, R::Error> {
    if depth > 128 {
        return Err(R::invalid("value nesting exceeds decoder limit"));
    }
    match read_u8(r)? {
        0 => Ok(Value::Null),
        1 => Ok(Value::Bool(read_u8(r)? != 0)),
        2 => {
            let mut b = [0; 8];
            r.read_exact(&mut b)?;
            Ok(Value::Number(i64::from_le_bytes(b)))
        }
        3 => Ok(Value::String(read_str(r)?)),
        4 => {
            let values = (0..read_count(r, "array length")?)
                .map(|_| decode_value_at_depth(r, depth + 1))
                .collect::<Result<_, _>>()?;
            Ok(Value::Array(Arc::new(values)))
        }
        5 => {
            let fields = (0..read_count(r, "object field count")?)
                .map(|_| Ok((read_str(r)?, decode_value_at_depth(r, depth + 1)?)))
                .collect::<Result<_, _>>()?;
            Ok(Value::Object(Arc::new(fields)))
        }
        _ => Err(R::invalid("unknown value")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISA_1: &[u8] = &[
        b'Q', b'B', b'C', b'0', 1, 1, 0, 0, 0, 0, 1, 0, 0, 0, 4, 0, 0, 0, b'm', b'a', b'i', b'n',
        0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 2, 42, 0, 0, 0, 0, 0, 0, 0, 22,
    ];

    #[test]
    fn decodes_existing_isa_one_bytecode() {
        let bytecode = Bytecode::decode_bytes(ISA_1).unwrap();
        assert_eq!(bytecode.isa_version, 1);
        assert_eq!(
            crate::Vm::default().run(&bytecode).unwrap(),
            Value::Number(42)
        );
        assert_eq!(
            Bytecode::decode_bytes(&ISA_1[..ISA_1.len() - 1])
                .unwrap_err()
                .0,
            "unexpected end of bytecode"
        );
    }

    #[test]
    fn rejects_new_instructions_in_isa_one() {
        let mut bytes = ISA_1.to_vec();
        *bytes.last_mut().unwrap() = 26;
        assert_eq!(
            Bytecode::decode_bytes(&bytes).unwrap_err().0,
            "instruction requires ISA 2"
        );
    }
}
