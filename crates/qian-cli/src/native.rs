use qian_frontend::{compile_with_debug, FrontendError, FunctionDebugInfo, Span};
use qian_vm::{Function, Instruction, Value, ValueType, Vm};
use std::collections::VecDeque;
use std::fmt::Write;
use std::fs;

pub fn compile_file(path: &str, out: &str) -> Result<(), (i32, String)> {
    let (bytecode, debug) = compile_with_debug(&super::read_source(path)?)
        .map_err(|error| super::source_error(path, error))?;
    let assembly = lower(
        &bytecode.functions[bytecode.entry],
        &debug.functions[bytecode.entry],
    )
    .map_err(|error| super::source_error(path, error))?;
    fs::write(out, assembly).map_err(|error| (2, format!("{out}: {error}")))
}

#[derive(Clone, Copy)]
enum Operation {
    Number(i64),
    Bool(bool),
    Load(usize),
    Store(usize),
    Pop,
    Arithmetic(&'static str),
    Neg,
    Compare(&'static str),
    Jump(usize),
    Branch(usize),
    CheckNumber,
    Print,
    Halt,
}

impl TryFrom<&Instruction> for Operation {
    type Error = String;

    fn try_from(instruction: &Instruction) -> Result<Self, Self::Error> {
        use Instruction::*;

        Ok(match instruction {
            Const(Value::Number(value)) => Self::Number(*value),
            Const(Value::Bool(value)) => Self::Bool(*value),
            Load(slot) => Self::Load(*slot),
            Store(slot) => Self::Store(*slot),
            Pop => Self::Pop,
            Add => Self::Arithmetic("add"),
            Sub => Self::Arithmetic("sub"),
            Mul => Self::Arithmetic("imul"),
            Neg => Self::Neg,
            Eq => Self::Compare("sete"),
            Ne => Self::Compare("setne"),
            Lt => Self::Compare("setl"),
            Le => Self::Compare("setle"),
            Gt => Self::Compare("setg"),
            Ge => Self::Compare("setge"),
            Jump(target) => Self::Jump(*target),
            JumpIfFalse(target) => Self::Branch(*target),
            CheckType(ValueType::Number) => Self::CheckNumber,
            Print(1) => Self::Print,
            Print(_) => return Err("print requires one integer argument".into()),
            Halt => Self::Halt,
            other => return Err(format!("{other:?} is outside the native subset")),
        })
    }
}

fn native_error(debug: &FunctionDebugInfo, ip: usize, message: &str) -> FrontendError {
    let span = debug
        .spans
        .iter()
        .take(ip.saturating_add(1))
        .rev()
        .flatten()
        .next()
        .copied()
        .unwrap_or(Span { line: 1, column: 1 });
    FrontendError {
        message: format!("native compilation: {message}"),
        span,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StackValue {
    Integer,
    Bool,
    Null,
}

#[derive(Clone)]
struct State {
    stack: Vec<StackValue>,
    initialized: Vec<bool>,
    printed: bool,
}

impl State {
    fn pop(&mut self) -> Result<StackValue, &'static str> {
        self.stack.pop().ok_or("operand stack underflow")
    }

    fn pop_integer(&mut self) -> Result<(), &'static str> {
        if self.pop()? == StackValue::Integer {
            Ok(())
        } else {
            Err("expected an integer operand")
        }
    }

    fn apply(&mut self, operation: Operation) -> Result<(), &'static str> {
        use StackValue::*;

        match operation {
            Operation::Number(_) => self.stack.push(Integer),
            Operation::Bool(_) => self.stack.push(Bool),
            Operation::Load(slot) => {
                if !self.initialized[slot] {
                    return Err("local variable may be uninitialized");
                }
                self.stack.push(Integer);
            }
            Operation::Store(slot) => {
                self.pop_integer()?;
                self.initialized[slot] = true;
            }
            Operation::Pop => {
                if self.pop()? == Bool {
                    return Err("a boolean may only be used as a branch condition");
                }
            }
            Operation::Arithmetic(_) | Operation::Compare(_) => {
                self.pop_integer()?;
                self.pop_integer()?;
                self.stack
                    .push(if matches!(operation, Operation::Compare(_)) {
                        Bool
                    } else {
                        Integer
                    });
            }
            Operation::Neg => {
                self.pop_integer()?;
                self.stack.push(Integer);
            }
            Operation::Branch(_) => {
                if self.pop()? == Null {
                    return Err("expected an integer or boolean branch condition");
                }
            }
            Operation::CheckNumber => {
                self.pop_integer()?;
                self.stack.push(Integer);
            }
            Operation::Print => {
                self.pop_integer()?;
                if self.printed {
                    return Err("a path may print at most one integer");
                }
                self.printed = true;
                self.stack.push(Null);
            }
            Operation::Halt if !self.stack.is_empty() => {
                return Err("operand stack must be empty at halt");
            }
            Operation::Halt | Operation::Jump(_) => {}
        }
        Ok(())
    }

    fn merge(&mut self, predecessor: &Self) -> Result<bool, &'static str> {
        if self.stack != predecessor.stack {
            return Err("control-flow paths have different operand stack heights or types");
        }
        let mut changed = predecessor.printed && !self.printed;
        self.printed |= predecessor.printed;
        for (local, &other) in self.initialized.iter_mut().zip(&predecessor.initialized) {
            if *local && !other {
                *local = false;
                changed = true;
            }
        }
        Ok(changed)
    }
}

struct Analysis {
    operations: Vec<Operation>,
    stack_depths: Vec<Option<usize>>,
    max_stack_depth: usize,
}

fn analyze(function: &Function, debug: &FunctionDebugInfo) -> Result<Analysis, FrontendError> {
    let code_len = function.code.len();
    if code_len == 0 || !function.params.is_empty() {
        return Err(native_error(
            debug,
            0,
            "expected a parameterless entry point",
        ));
    }

    let mut leaders = vec![false; code_len];
    leaders[0] = true;
    let mut operations = Vec::with_capacity(code_len);
    for (ip, instruction) in function.code.iter().enumerate() {
        let operation = Operation::try_from(instruction)
            .map_err(|message| native_error(debug, ip, &message))?;
        match operation {
            Operation::Jump(target) | Operation::Branch(target) => {
                *leaders
                    .get_mut(target)
                    .ok_or_else(|| native_error(debug, ip, "jump target is out of bounds"))? = true;
            }
            Operation::Load(slot) | Operation::Store(slot) if slot >= function.locals => {
                return Err(native_error(debug, ip, "local slot is out of bounds"));
            }
            _ => {}
        }
        if matches!(
            operation,
            Operation::Jump(_) | Operation::Branch(_) | Operation::Halt
        ) && ip + 1 < code_len
        {
            leaders[ip + 1] = true;
        }
        operations.push(operation);
    }

    let blocks: Vec<usize> = leaders
        .into_iter()
        .enumerate()
        .filter_map(|(ip, leader)| leader.then_some(ip))
        .collect();
    let mut states = vec![None; blocks.len()];
    states[0] = Some(State {
        stack: Vec::new(),
        initialized: vec![false; function.locals],
        printed: false,
    });
    let mut pending = VecDeque::from([0]);
    let mut stack_depths = vec![None; code_len];
    let mut max_stack_depth = 0;

    while let Some(block) = pending.pop_front() {
        let start = blocks[block];
        let end = blocks.get(block + 1).copied().unwrap_or(code_len);
        let mut state = states[block].as_ref().unwrap().clone();
        for ip in start..end {
            stack_depths[ip] = Some(state.stack.len());
            state
                .apply(operations[ip])
                .map_err(|message| native_error(debug, ip, message))?;
            max_stack_depth = max_stack_depth.max(state.stack.len());
        }

        let successors = match operations[end - 1] {
            Operation::Halt => [None, None],
            Operation::Jump(target) => [Some(target), None],
            Operation::Branch(target) => [Some(end), Some(target)],
            _ => [Some(end), None],
        };
        for next in successors.into_iter().flatten() {
            let target = blocks.binary_search(&next).map_err(|_| {
                native_error(debug, end - 1, "execution falls outside the entry point")
            })?;
            match &mut states[target] {
                Some(previous) => {
                    if previous
                        .merge(&state)
                        .map_err(|message| native_error(debug, next, message))?
                    {
                        pending.push_back(target);
                    }
                }
                slot @ None => {
                    *slot = Some(state.clone());
                    pending.push_back(target);
                }
            }
        }
    }

    Ok(Analysis {
        operations,
        stack_depths,
        max_stack_depth,
    })
}

fn lower(function: &Function, debug: &FunctionDebugInfo) -> Result<String, FrontendError> {
    let analysis = analyze(function, debug)?;
    // Number of signed-displacement stack bytes rounded up to maintain SysV alignment.
    let frame_bytes = function
        .locals
        .checked_add(analysis.max_stack_depth)
        .and_then(|slots| slots.checked_mul(8))
        .and_then(|bytes| bytes.checked_next_multiple_of(16))
        .filter(|&bytes| i32::try_from(bytes).is_ok())
        .ok_or_else(|| native_error(debug, 0, "stack frame is too large"))?;

    let mut assembly = String::new();
    writeln!(
        assembly,
        concat!(
            "; Qian native x86-64, Linux System V\n",
            "bits 64\n",
            "default rel\n",
            "global main:function\n",
            "extern printf\n",
            "extern write\n\n",
            "section .text\n",
            "main:\n",
            "    push rbp\n",
            "    mov rbp, rsp\n",
            "    sub rsp, {}\n",
            "    xor r10d, r10d               ; pending print flag\n",
            "    mov r11, {}              ; VM instruction budget",
        ),
        frame_bytes,
        Vm::default().max_instructions,
    )
    .unwrap();

    for (ip, (&operation, depth)) in analysis
        .operations
        .iter()
        .zip(analysis.stack_depths)
        .enumerate()
    {
        let Some(depth) = depth else { continue };
        writeln!(
            assembly,
            ".ip_{ip}: ; bytecode {ip} {:?}",
            function.code[ip]
        )
        .unwrap();
        if let Some(span) = debug.spans.get(ip).copied().flatten() {
            writeln!(assembly, "    ; source {}:{}", span.line, span.column).unwrap();
        }
        assembly.push_str("    sub r11, 1\n    js .instruction_budget_exhausted\n");
        emit(&mut assembly, operation, function.locals, depth);
    }

    assembly.push_str(concat!(
        ".halt:\n",
        "    test r10d, r10d\n",
        "    jz .success\n",
        "    lea rdi, [rel integer_format]\n",
        "    mov rsi, r9\n",
        "    xor eax, eax\n",
        "    call printf wrt ..plt\n",
        ".success:\n",
        "    xor eax, eax\n",
        "    leave\n",
        "    ret\n",
        ".integer_overflow:\n",
        "    mov edi, 2\n",
        "    lea rsi, [rel overflow_text]\n",
        "    mov edx, overflow_len\n",
        "    call write wrt ..plt\n",
        "    mov eax, 4\n",
        "    leave\n",
        "    ret\n",
        ".instruction_budget_exhausted:\n",
        "    mov edi, 2\n",
        "    lea rsi, [rel budget_text]\n",
        "    mov edx, budget_len\n",
        "    call write wrt ..plt\n",
        "    mov eax, 5\n",
        "    leave\n",
        "    ret\n\n",
        "section .rodata\n",
        "integer_format: db '%ld', 10, 0\n",
        "overflow_text: db 'integer overflow', 10\n",
        "overflow_len: equ $ - overflow_text\n",
        "budget_text: db 'instruction budget exhausted', 10\n",
        "budget_len: equ $ - budget_text\n\n",
        "section .note.GNU-stack noalloc noexec nowrite progbits\n",
    ));
    Ok(assembly)
}

fn emit(assembly: &mut String, operation: Operation, locals: usize, depth: usize) {
    let stack = |index| 8 * (locals + index + 1);
    let local = |slot| 8 * (slot + 1);
    match operation {
        Operation::Number(value) => {
            writeln!(
                assembly,
                "    mov rax, {value}\n    mov [rbp - {}], rax",
                stack(depth)
            )
            .unwrap();
        }
        Operation::Bool(value) => {
            writeln!(
                assembly,
                "    mov qword [rbp - {}], {}",
                stack(depth),
                u8::from(value)
            )
            .unwrap();
        }
        Operation::Load(slot) => {
            writeln!(
                assembly,
                "    mov rax, [rbp - {}]\n    mov [rbp - {}], rax",
                local(slot),
                stack(depth)
            )
            .unwrap();
        }
        Operation::Store(slot) => {
            writeln!(
                assembly,
                "    mov rax, [rbp - {}]\n    mov [rbp - {}], rax",
                stack(depth - 1),
                local(slot)
            )
            .unwrap();
        }
        Operation::Arithmetic(opcode) => {
            let left = stack(depth - 2);
            let right = stack(depth - 1);
            writeln!(assembly, "    mov rax, [rbp - {left}]\n    {opcode} rax, [rbp - {right}]\n    jo .integer_overflow\n    mov [rbp - {left}], rax").unwrap();
        }
        Operation::Neg => {
            writeln!(
                assembly,
                "    neg qword [rbp - {}]\n    jo .integer_overflow",
                stack(depth - 1)
            )
            .unwrap();
        }
        Operation::Compare(opcode) => {
            let left = stack(depth - 2);
            let right = stack(depth - 1);
            writeln!(assembly, "    mov rax, [rbp - {left}]\n    cmp rax, [rbp - {right}]\n    {opcode} al\n    movzx eax, al\n    mov [rbp - {left}], rax").unwrap();
        }
        Operation::Jump(target) => writeln!(assembly, "    jmp .ip_{target}").unwrap(),
        Operation::Branch(target) => {
            writeln!(
                assembly,
                "    cmp qword [rbp - {}], 0\n    jz .ip_{target}",
                stack(depth - 1)
            )
            .unwrap();
        }
        Operation::Print => {
            // The VM publishes its buffered output only after successful execution.
            writeln!(
                assembly,
                "    mov r9, [rbp - {}]\n    mov r10d, 1",
                stack(depth - 1)
            )
            .unwrap();
        }
        Operation::Halt => assembly.push_str("    jmp .halt\n"),
        Operation::Pop | Operation::CheckNumber => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verify_error(code: Vec<Instruction>, locals: usize, expected: &str) {
        let function = Function {
            name: "main".into(),
            params: Vec::new(),
            locals,
            code,
        };
        let error = lower(&function, &FunctionDebugInfo::default()).unwrap_err();
        assert!(error.message.contains(expected), "{error}");
    }

    #[test]
    fn rejects_invalid_jump_targets_and_local_slots() {
        verify_error(
            vec![Instruction::Jump(1)],
            0,
            "jump target is out of bounds",
        );
        verify_error(
            vec![Instruction::Load(1), Instruction::Halt],
            1,
            "local slot is out of bounds",
        );
        verify_error(
            vec![Instruction::Pop, Instruction::Halt],
            0,
            "operand stack underflow",
        );
    }

    #[test]
    fn rejects_mismatched_stack_depths_and_types_at_joins() {
        use Instruction::*;

        verify_error(
            vec![
                Const(Value::Bool(true)),
                JumpIfFalse(4),
                Const(Value::Number(1)),
                Jump(5),
                Jump(5),
                Halt,
            ],
            0,
            "different operand stack heights or types",
        );
        verify_error(
            vec![
                Const(Value::Bool(true)),
                JumpIfFalse(4),
                Const(Value::Number(1)),
                Jump(5),
                Const(Value::Bool(false)),
                JumpIfFalse(7),
                Halt,
                Halt,
            ],
            0,
            "different operand stack heights or types",
        );
    }

    #[test]
    fn requires_local_initialization_on_every_input_path() {
        use Instruction::*;

        verify_error(
            vec![
                Const(Value::Bool(true)),
                JumpIfFalse(4),
                Const(Value::Number(1)),
                Store(0),
                Load(0),
                Pop,
                Halt,
            ],
            1,
            "local variable may be uninitialized",
        );
    }
}
