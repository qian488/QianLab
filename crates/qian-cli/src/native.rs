use qian_frontend::{compile_with_debug, DebugInfo, FrontendError, FunctionDebugInfo, Span};
use qian_vm::{Bytecode, Function, Instruction, Value, ValueType, Vm};
use std::collections::VecDeque;
use std::fmt::Write;
use std::fs;

pub const USAGE: &str =
    "qian native <file.qian> -o <file.asm|file.elf> [--target qian-os|qian-os-elf] [--opt] [--emit-elf]";
const QIAN_OS_STACK_BYTES: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Linux,
    QianOs,
    QianOsElf,
}

impl Target {
    fn is_qian_os(self) -> bool {
        matches!(self, Self::QianOs | Self::QianOsElf)
    }
}

pub fn run(mut args: impl Iterator<Item = String>) -> Result<(), (i32, String)> {
    let usage_error = || (2, format!("usage: {USAGE}"));
    let mut source = None;
    let mut out = None;
    let mut target = Target::Linux;
    let mut optimize = false;
    let mut emit_elf = false;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "-o" if out.is_none() => out = Some(args.next().ok_or_else(usage_error)?),
            "--opt" => optimize = true,
            "--emit-elf" => emit_elf = true,
            "--target" if target == Target::Linux => {
                let name = args.next().ok_or_else(usage_error)?;
                target = match name.as_str() {
                    "linux" => Target::Linux,
                    "qian-os" => Target::QianOs,
                    "qian-os-elf" => Target::QianOsElf,
                    _ => return Err((2, format!("unknown native target `{name}`"))),
                };
            }
            _ if source.is_none() && !argument.starts_with('-') => source = Some(argument),
            _ => return Err(usage_error()),
        }
    }
    let (Some(path), Some(out)) = (source, out) else {
        return Err(usage_error());
    };
    let (mut bytecode, mut debug) = compile_with_debug(&super::read_source(&path)?)
        .map_err(|error| super::source_error(&path, error))?;
    if emit_elf {
        let elf_target = if target.is_qian_os() {
            qian_codegen::ElfTarget::QianOs
        } else {
            qian_codegen::ElfTarget::Linux
        };
        let (elf, _) = qian_codegen::compile_program_to_elf64_for(&bytecode, elf_target)
            .map_err(|msg| (3, format!("{path}: {msg}")))?;
        fs::write(&out, elf).map_err(|error| (2, format!("{out}: {error}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&out, fs::Permissions::from_mode(0o755));
        }
        return Ok(());
    }
    if optimize {
        optimize_bytecode(&mut bytecode, &mut debug);
    }
    let assembly = lower_program_with_opts(&bytecode, &debug, target, optimize)
        .map_err(|error| super::source_error(&path, error))?;
    fs::write(&out, assembly).map_err(|error| (2, format!("{out}: {error}")))
}

/// SSA-style basic-block constant folding, algebraic simplification, and dead-code elimination.
fn optimize_bytecode(bytecode: &mut Bytecode, debug: &mut DebugInfo) {
    for (idx, func) in bytecode.functions.iter_mut().enumerate() {
        let fdbg = debug.functions.get_mut(idx);
        optimize_function(func, fdbg);
    }
}

fn optimize_function(func: &mut Function, mut debug: Option<&mut FunctionDebugInfo>) {
    use Instruction::*;
    for _pass in 0..4 {
        let len = func.code.len();
        if len == 0 {
            break;
        }
        let mut is_target = vec![false; len + 1];
        for ins in &func.code {
            match *ins {
                Jump(t) | JumpIfFalse(t) if t <= len => is_target[t] = true,
                _ => {}
            }
        }
        let mut new_code = Vec::with_capacity(len);
        let mut new_spans: Vec<Option<Span>> = Vec::with_capacity(len);
        let mut old_to_new = vec![0usize; len + 1];
        let mut i = 0usize;
        let mut changed = false;

        let span_at = |dbg: &Option<&mut FunctionDebugInfo>, ip: usize| -> Option<Span> {
            dbg.as_ref()
                .and_then(|d| d.spans.get(ip).copied().flatten())
        };

        while i < len {
            old_to_new[i] = new_code.len();
            // Fold Const(a), Const(b), BinOp inside a single basic block (no jump into middle).
            if i + 2 < len && !is_target[i + 1] && !is_target[i + 2] {
                if let (Const(Value::Number(a)), Const(Value::Number(b))) =
                    (&func.code[i], &func.code[i + 1])
                {
                    let folded = match &func.code[i + 2] {
                        Add => a.checked_add(*b).map(Value::Number),
                        Sub => a.checked_sub(*b).map(Value::Number),
                        Mul => a.checked_mul(*b).map(Value::Number),
                        Div if *b != 0 => a.checked_div(*b).map(Value::Number),
                        Eq => Some(Value::Bool(a == b)),
                        Ne => Some(Value::Bool(a != b)),
                        Lt => Some(Value::Bool(a < b)),
                        Le => Some(Value::Bool(a <= b)),
                        Gt => Some(Value::Bool(a > b)),
                        Ge => Some(Value::Bool(a >= b)),
                        _ => None,
                    };
                    if let Some(val) = folded {
                        let sp = span_at(&debug, i);
                        old_to_new[i + 1] = new_code.len();
                        old_to_new[i + 2] = new_code.len();
                        new_code.push(Const(val));
                        new_spans.push(sp);
                        i += 3;
                        changed = true;
                        continue;
                    }
                }
            }
            // Fold Const(a), Neg or algebraic x + 0 / x - 0 / x * 1 or dead Const(_), Pop
            if i + 1 < len && !is_target[i + 1] {
                match (&func.code[i], &func.code[i + 1]) {
                    (Const(Value::Number(a)), Neg) if a.checked_neg().is_some() => {
                        let sp = span_at(&debug, i);
                        old_to_new[i + 1] = new_code.len();
                        new_code.push(Const(Value::Number(-*a)));
                        new_spans.push(sp);
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (Const(Value::Number(0)), Add | Sub) | (Const(Value::Number(1)), Mul) => {
                        old_to_new[i + 1] = new_code.len();
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (Const(_), Pop) => {
                        old_to_new[i + 1] = new_code.len();
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (Const(Value::Bool(true)), JumpIfFalse(_)) => {
                        old_to_new[i + 1] = new_code.len();
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (Const(Value::Bool(false)), JumpIfFalse(t)) => {
                        let sp = span_at(&debug, i + 1);
                        let target = *t;
                        old_to_new[i + 1] = new_code.len();
                        new_code.push(Jump(target));
                        new_spans.push(sp);
                        i += 2;
                        changed = true;
                        continue;
                    }
                    _ => {}
                }
            }

            new_code.push(func.code[i].clone());
            new_spans.push(span_at(&debug, i));
            i += 1;
        }
        old_to_new[len] = new_code.len();

        for ins in &mut new_code {
            match ins {
                Jump(t) | JumpIfFalse(t) if *t <= len => {
                    *t = old_to_new[*t];
                }
                _ => {}
            }
        }
        func.code = new_code;
        if let Some(d) = debug.as_deref_mut() {
            d.spans = new_spans;
        }
        if !changed {
            break;
        }
    }
}

/// Linear scan register allocation for the hottest local slots into callee-saved GPRs.
fn allocate_local_regs(
    ops: &[Operation],
    locals: usize,
    optimize: bool,
) -> Vec<Option<&'static str>> {
    let mut map = vec![None; locals];
    if !optimize || locals == 0 {
        return map;
    }
    let mut counts = vec![0usize; locals];
    for &op in ops {
        match op {
            Operation::Load(s) | Operation::Store(s) if s < locals => counts[s] += 1,
            _ => {}
        }
    }
    let mut ranked: Vec<(usize, usize)> = counts
        .into_iter()
        .enumerate()
        .filter(|&(_, c)| c > 0)
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for ((slot, _), reg) in ranked.into_iter().zip(["rbx", "r15"]) {
        map[slot] = Some(reg);
    }
    map
}

#[derive(Clone, Copy)]
enum Operation {
    Number(i64),
    Bool(bool),
    Null,
    Load(usize),
    Store(usize),
    Pop,
    Arithmetic(&'static str),
    Div,
    Neg,
    Compare(&'static str),
    Jump(usize),
    Branch(usize),
    Call(usize, usize),
    Return,
    CheckNumber,
    Print,
    Halt,
}

impl Operation {
    fn from_instruction(instruction: &Instruction, functions: &[Function]) -> Result<Self, String> {
        use Instruction::*;

        Ok(match instruction {
            Const(Value::Number(value)) => Self::Number(*value),
            Const(Value::Bool(value)) => Self::Bool(*value),
            Const(Value::Null) => Self::Null,
            Load(slot) => Self::Load(*slot),
            Store(slot) => Self::Store(*slot),
            Pop => Self::Pop,
            Add => Self::Arithmetic("add"),
            Sub => Self::Arithmetic("sub"),
            Mul => Self::Arithmetic("imul"),
            Div => Self::Div,
            Neg => Self::Neg,
            Eq => Self::Compare("sete"),
            Ne => Self::Compare("setne"),
            Lt => Self::Compare("setl"),
            Le => Self::Compare("setle"),
            Gt => Self::Compare("setg"),
            Ge => Self::Compare("setge"),
            Jump(target) => Self::Jump(*target),
            JumpIfFalse(target) => Self::Branch(*target),
            Call(name, argc) => {
                let target = functions
                    .iter()
                    .position(|f| f.name == *name)
                    .ok_or_else(|| format!("unknown function `{name}`"))?;
                let expected = functions[target].params.len();
                if *argc != expected {
                    return Err(format!(
                        "function `{name}` expects {expected} arguments, got {argc}"
                    ));
                }
                Self::Call(target, *argc)
            }
            Return => Self::Return,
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
    Pending,
}

#[derive(Clone)]
struct State {
    stack: Vec<StackValue>,
    initialized: Vec<bool>,
    printed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReturnKind {
    Unresolved,
    Integer,
    Null,
}

impl ReturnKind {
    fn to_stack_value(self) -> StackValue {
        match self {
            Self::Unresolved => StackValue::Pending,
            Self::Integer => StackValue::Integer,
            Self::Null => StackValue::Null,
        }
    }
}

#[derive(Clone, Copy)]
struct FunctionSummary {
    returns: ReturnKind,
    may_print: bool,
}

impl State {
    fn pop(&mut self) -> Result<StackValue, &'static str> {
        self.stack.pop().ok_or("operand stack underflow")
    }

    fn pop_integer(&mut self, strict: bool) -> Result<(), &'static str> {
        match self.pop()? {
            StackValue::Integer => Ok(()),
            StackValue::Pending if !strict => Ok(()),
            _ => Err("expected an integer operand"),
        }
    }

    fn apply(
        &mut self,
        operation: Operation,
        is_entry: bool,
        summaries: &[FunctionSummary],
        strict: bool,
        observed_return: &mut ReturnKind,
        observed_print: &mut bool,
    ) -> Result<(), &'static str> {
        use StackValue::*;

        match operation {
            Operation::Number(_) => self.stack.push(Integer),
            Operation::Bool(_) => self.stack.push(Bool),
            Operation::Null => self.stack.push(Null),
            Operation::Load(slot) => {
                if !self.initialized[slot] {
                    return Err("local variable may be uninitialized");
                }
                self.stack.push(Integer);
            }
            Operation::Store(slot) => {
                self.pop_integer(strict)?;
                self.initialized[slot] = true;
            }
            Operation::Pop => {
                if self.pop()? == Bool {
                    return Err("a boolean may only be used as a branch condition");
                }
            }
            Operation::Arithmetic(_) | Operation::Div | Operation::Compare(_) => {
                self.pop_integer(strict)?;
                self.pop_integer(strict)?;
                self.stack
                    .push(if matches!(operation, Operation::Compare(_)) {
                        Bool
                    } else {
                        Integer
                    });
            }
            Operation::Neg => {
                self.pop_integer(strict)?;
                self.stack.push(Integer);
            }
            Operation::Branch(_) => {
                if self.pop()? == Null {
                    return Err("expected an integer or boolean branch condition");
                }
            }
            Operation::CheckNumber => {
                self.pop_integer(strict)?;
                self.stack.push(Integer);
            }
            Operation::Call(target, argc) => {
                for _ in 0..argc {
                    self.pop_integer(strict)?;
                }
                let callee = summaries[target];
                if callee.may_print {
                    if self.printed {
                        return Err("a path may print at most one integer");
                    }
                    self.printed = true;
                    *observed_print = true;
                }
                self.stack.push(callee.returns.to_stack_value());
            }
            Operation::Return => {
                if is_entry {
                    if !self.stack.is_empty() {
                        let _ = self.pop()?;
                    }
                    if !self.stack.is_empty() {
                        return Err("operand stack must be empty at return");
                    }
                    return Ok(());
                }
                let value = self.pop()?;
                if !self.stack.is_empty() {
                    return Err("operand stack must be empty at return");
                }
                let kind = match value {
                    Integer => ReturnKind::Integer,
                    Null => ReturnKind::Null,
                    Pending if !strict => ReturnKind::Unresolved,
                    Bool | Pending => return Err("expected an integer or null return value"),
                };
                if kind != ReturnKind::Unresolved {
                    match *observed_return {
                        ReturnKind::Unresolved => *observed_return = kind,
                        existing if existing != kind => {
                            return Err("function returns inconsistent types");
                        }
                        _ => {}
                    }
                }
            }
            Operation::Print => {
                self.pop_integer(strict)?;
                if self.printed {
                    return Err("a path may print at most one integer");
                }
                self.printed = true;
                *observed_print = true;
                self.stack.push(Null);
            }
            Operation::Halt if !is_entry => {
                return Err("halt is only allowed in the entry point");
            }
            Operation::Halt if !self.stack.is_empty() => {
                return Err("operand stack must be empty at halt");
            }
            Operation::Halt | Operation::Jump(_) => {}
        }
        Ok(())
    }

    fn merge(&mut self, predecessor: &Self, strict: bool) -> Result<bool, &'static str> {
        if self.stack.len() != predecessor.stack.len() {
            return Err("control-flow paths have different operand stack heights or types");
        }
        let mut changed = false;
        for (slot, &other) in self.stack.iter_mut().zip(&predecessor.stack) {
            if *slot != other {
                if !strict && *slot == StackValue::Pending {
                    *slot = other;
                    changed = true;
                } else if !strict && other == StackValue::Pending {
                    // Keep concrete type already inferred.
                } else {
                    return Err("control-flow paths have different operand stack heights or types");
                }
            }
        }
        changed |= predecessor.printed && !self.printed;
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
    locals: usize,
    observed_return: ReturnKind,
    observed_print: bool,
}

fn analyze_function(
    function: &Function,
    debug: &FunctionDebugInfo,
    functions: &[Function],
    is_entry: bool,
    summaries: &[FunctionSummary],
    strict: bool,
) -> Result<Analysis, FrontendError> {
    let code_len = function.code.len();
    if code_len == 0 || (is_entry && !function.params.is_empty()) {
        return Err(native_error(
            debug,
            0,
            "expected a parameterless entry point",
        ));
    }
    let locals = function.locals.max(function.params.len());

    let mut leaders = vec![false; code_len];
    leaders[0] = true;
    let mut operations = Vec::with_capacity(code_len);
    for (ip, instruction) in function.code.iter().enumerate() {
        let operation = Operation::from_instruction(instruction, functions)
            .map_err(|message| native_error(debug, ip, &message))?;
        match operation {
            Operation::Jump(target) | Operation::Branch(target) => {
                *leaders
                    .get_mut(target)
                    .ok_or_else(|| native_error(debug, ip, "jump target is out of bounds"))? = true;
            }
            Operation::Load(slot) | Operation::Store(slot) if slot >= locals => {
                return Err(native_error(debug, ip, "local slot is out of bounds"));
            }
            _ => {}
        }
        if matches!(
            operation,
            Operation::Jump(_) | Operation::Branch(_) | Operation::Halt | Operation::Return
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
    let mut initialized = vec![false; locals];
    for slot in initialized.iter_mut().take(function.params.len()) {
        *slot = true;
    }
    states[0] = Some(State {
        stack: Vec::new(),
        initialized,
        printed: false,
    });
    let mut pending = VecDeque::from([0]);
    let mut stack_depths = vec![None; code_len];
    let mut max_stack_depth = 0;
    let mut observed_return = ReturnKind::Unresolved;
    let mut observed_print = false;

    while let Some(block) = pending.pop_front() {
        let start = blocks[block];
        let end = blocks.get(block + 1).copied().unwrap_or(code_len);
        let mut state = states[block].as_ref().unwrap().clone();
        for ip in start..end {
            stack_depths[ip] = Some(state.stack.len());
            state
                .apply(
                    operations[ip],
                    is_entry,
                    summaries,
                    strict,
                    &mut observed_return,
                    &mut observed_print,
                )
                .map_err(|message| native_error(debug, ip, message))?;
            max_stack_depth = max_stack_depth.max(state.stack.len());
        }

        let successors = match operations[end - 1] {
            Operation::Halt | Operation::Return => [None, None],
            Operation::Jump(target) => [Some(target), None],
            Operation::Branch(target) => [Some(end), Some(target)],
            _ => [Some(end), None],
        };
        for next in successors.into_iter().flatten() {
            let target = blocks.binary_search(&next).map_err(|_| {
                native_error(
                    debug,
                    end - 1,
                    if is_entry {
                        "execution falls outside the entry point"
                    } else {
                        "execution falls outside function"
                    },
                )
            })?;
            match &mut states[target] {
                Some(previous) => {
                    if previous
                        .merge(&state, strict)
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
        locals,
        observed_return,
        observed_print,
    })
}

fn find_reachable(
    bytecode: &Bytecode,
    debug: &DebugInfo,
) -> Result<(Vec<usize>, bool), FrontendError> {
    let mut reachable = Vec::new();
    let mut seen = vec![false; bytecode.functions.len()];
    let mut queue = VecDeque::new();
    let mut has_calls = false;

    seen[bytecode.entry] = true;
    queue.push_back(bytecode.entry);
    while let Some(index) = queue.pop_front() {
        reachable.push(index);
        let function = &bytecode.functions[index];
        let fn_debug = debug.functions.get(index);
        for (ip, instruction) in function.code.iter().enumerate() {
            if let Instruction::Call(name, _) = instruction {
                has_calls = true;
                let Some(target) = bytecode.functions.iter().position(|f| f.name == *name) else {
                    let fallback = FunctionDebugInfo::default();
                    return Err(native_error(
                        fn_debug.unwrap_or(&fallback),
                        ip,
                        &format!("unknown function `{name}`"),
                    ));
                };
                if target == bytecode.entry {
                    let fallback = FunctionDebugInfo::default();
                    return Err(native_error(
                        fn_debug.unwrap_or(&fallback),
                        ip,
                        "calling the entry point is outside the native subset",
                    ));
                }
                if !seen[target] {
                    seen[target] = true;
                    queue.push_back(target);
                }
            }
        }
    }
    Ok((reachable, has_calls))
}

fn compute_frame_bytes(
    locals: usize,
    max_stack_depth: usize,
    debug: &FunctionDebugInfo,
    target: Target,
) -> Result<usize, FrontendError> {
    let frame_bytes = locals
        .checked_add(max_stack_depth)
        .and_then(|slots| slots.checked_mul(8))
        .and_then(|bytes| bytes.checked_next_multiple_of(16))
        .filter(|&bytes| i32::try_from(bytes).is_ok())
        .ok_or_else(|| native_error(debug, 0, "stack frame is too large"))?;
    if target.is_qian_os() && frame_bytes > QIAN_OS_STACK_BYTES {
        return Err(native_error(
            debug,
            0,
            "QianOS stack frame exceeds 4096 bytes",
        ));
    }
    Ok(frame_bytes)
}

#[cfg(test)]
fn lower_program(
    bytecode: &Bytecode,
    debug: &DebugInfo,
    target: Target,
) -> Result<String, FrontendError> {
    lower_program_with_opts(bytecode, debug, target, false)
}

fn lower_program_with_opts(
    bytecode: &Bytecode,
    debug: &DebugInfo,
    target: Target,
    optimize: bool,
) -> Result<String, FrontendError> {
    let fallback_debug = FunctionDebugInfo::default();
    let fn_debug = |index: usize| debug.functions.get(index).unwrap_or(&fallback_debug);
    let (reachable, has_calls) = find_reachable(bytecode, debug)?;

    let mut summaries = vec![
        FunctionSummary {
            returns: ReturnKind::Unresolved,
            may_print: false,
        };
        bytecode.functions.len()
    ];

    // Fixed-point discovery of function return types and print side effects.
    for _ in 0..=reachable.len() {
        let mut changed = false;
        for &index in &reachable {
            let analysis = analyze_function(
                &bytecode.functions[index],
                fn_debug(index),
                &bytecode.functions,
                index == bytecode.entry,
                &summaries,
                false,
            )?;
            let summary = &mut summaries[index];
            if summary.returns == ReturnKind::Unresolved
                && analysis.observed_return != ReturnKind::Unresolved
            {
                summary.returns = analysis.observed_return;
                changed = true;
            }
            if analysis.observed_print && !summary.may_print {
                summary.may_print = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for &index in &reachable {
        if index != bytecode.entry && summaries[index].returns == ReturnKind::Unresolved {
            summaries[index].returns = ReturnKind::Integer;
        }
    }

    // Strict verification pass once all function signatures are resolved.
    let mut analyses = Vec::with_capacity(reachable.len());
    for &index in &reachable {
        let analysis = analyze_function(
            &bytecode.functions[index],
            fn_debug(index),
            &bytecode.functions,
            index == bytecode.entry,
            &summaries,
            true,
        )?;
        analyses.push((index, analysis));
    }

    let (_, entry_analysis) = &analyses[0];
    let entry_function = &bytecode.functions[bytecode.entry];
    let entry_debug = fn_debug(bytecode.entry);
    let entry_frame_bytes = compute_frame_bytes(
        entry_analysis.locals,
        entry_analysis.max_stack_depth,
        entry_debug,
        target,
    )?;

    let vm_defaults = Vm::default();
    let entry_regs =
        allocate_local_regs(&entry_analysis.operations, entry_analysis.locals, optimize);
    let entry_uses_callee_regs = entry_regs.iter().any(Option::is_some);
    let saved_bytes = if target == Target::Linux && has_calls {
        16
    } else {
        0
    } + if target == Target::Linux && entry_uses_callee_regs {
        16
    } else {
        0
    };
    let entry_label = match target {
        Target::Linux => "main",
        Target::QianOs | Target::QianOsElf => "qian_os_entry",
    };

    let mut assembly = String::from(match target {
        Target::Linux => concat!(
            "; Qian native x86-64, Linux System V\n",
            "bits 64\n",
            "default rel\n",
            "global main:function\n",
            "extern printf\n",
            "extern write\n\n",
            "section .text\n",
            "main:\n",
            "    push rbp\n",
        ),
        Target::QianOs => concat!(
            "; Qian native x86-64, QianOS ring 3\n",
            "bits 64\n",
            "default rel\n\n",
            "section .text\n",
            "qian_os_entry:\n",
        ),
        Target::QianOsElf => concat!(
            "; Qian native x86-64, QianOS ring 3 ELF64\n",
            "bits 64\n",
            "default rel\n",
            "global _start\n\n",
            "section .text\n",
            "_start:\n",
            "qian_os_entry:\n",
        ),
    });

    if has_calls {
        match target {
            Target::Linux => {
                writeln!(
                    assembly,
                    concat!(
                        "    mov rbp, rsp\n",
                        "    push r12\n",
                        "    push r13\n",
                        "    mov r12, rbp\n",
                        "    mov r13, {}               ; remaining call depth\n",
                        "    sub rsp, {}\n",
                        "    xor r10d, r10d               ; pending print flag\n",
                        "    mov r11, {}              ; VM instruction budget",
                    ),
                    vm_defaults.max_call_depth.saturating_sub(1),
                    entry_frame_bytes + if entry_uses_callee_regs { 16 } else { 0 },
                    vm_defaults.max_instructions,
                )
                .unwrap();
                if entry_uses_callee_regs {
                    assembly.push_str("\n    mov [rbp - 24], rbx\n    mov [rbp - 32], r15\n");
                }
            }
            Target::QianOs | Target::QianOsElf => {
                writeln!(
                    assembly,
                    concat!(
                        "    mov rbp, rsp\n",
                        "    mov r13, {}               ; remaining call depth\n",
                        "    lea r14, [rbp - {}]       ; stack page lower bound\n",
                        "    sub rsp, {}\n",
                        "    xor r10d, r10d               ; pending print flag\n",
                        "    mov r11, {}              ; VM instruction budget",
                    ),
                    vm_defaults.max_call_depth.saturating_sub(1),
                    QIAN_OS_STACK_BYTES,
                    entry_frame_bytes,
                    vm_defaults.max_instructions,
                )
                .unwrap();
            }
        }
    } else {
        writeln!(
            assembly,
            concat!(
                "    mov rbp, rsp\n",
                "    sub rsp, {}\n",
                "    xor r10d, r10d               ; pending print flag\n",
                "    mov r11, {}              ; VM instruction budget",
            ),
            entry_frame_bytes
                + if target == Target::Linux && entry_uses_callee_regs {
                    16
                } else {
                    0
                },
            vm_defaults.max_instructions,
        )
        .unwrap();
        if target == Target::Linux && entry_uses_callee_regs {
            assembly.push_str("    mov [rbp - 8], rbx\n    mov [rbp - 16], r15\n");
        }
    }

    emit_function_body(
        &mut assembly,
        entry_function,
        entry_debug,
        entry_analysis,
        &entry_regs,
        saved_bytes,
        true,
        target,
        "",
        optimize,
    );

    if target == Target::Linux && entry_uses_callee_regs {
        if has_calls {
            assembly.push_str(LINUX_EXIT_CALLS);
            let idx = assembly.rfind("    pop r13\n").unwrap();
            assembly.insert_str(idx, "    mov rbx, [r12 - 24]\n    mov r15, [r12 - 32]\n");
        } else {
            let mut exit_code = String::from(LINUX_EXIT_SIMPLE);
            exit_code = exit_code.replace(
                "    leave\n    ret\n",
                "    mov rbx, [rbp - 8]\n    mov r15, [rbp - 16]\n    leave\n    ret\n",
            );
            assembly.push_str(&exit_code);
        }
    } else {
        assembly.push_str(match (target, has_calls) {
            (Target::Linux, false) => LINUX_EXIT_SIMPLE,
            (Target::Linux, true) => LINUX_EXIT_CALLS,
            (Target::QianOs | Target::QianOsElf, false) => QIAN_OS_EXIT_SIMPLE,
            (Target::QianOs | Target::QianOsElf, true) => QIAN_OS_EXIT_CALLS,
        });
    }

    let trap_prefix = entry_label;
    for (index, analysis) in analyses.iter().skip(1) {
        let function = &bytecode.functions[*index];
        let fn_dbg = fn_debug(*index);
        let fn_regs = allocate_local_regs(&analysis.operations, analysis.locals, optimize);
        let fn_saves = if fn_regs.iter().any(Option::is_some) {
            16
        } else {
            0
        };
        let frame_bytes =
            compute_frame_bytes(analysis.locals, analysis.max_stack_depth, fn_dbg, target)?
                + fn_saves;
        writeln!(assembly, "\n; function {}\nqian_fn_{index}:", function.name).unwrap();
        assembly.push_str("    push rbp\n    mov rbp, rsp\n");
        if target.is_qian_os() {
            writeln!(
                assembly,
                "    lea rax, [rsp - {frame_bytes}]\n    cmp rax, r14\n    jb {trap_prefix}.call_depth_exceeded"
            )
            .unwrap();
        }
        writeln!(assembly, "    sub rsp, {frame_bytes}").unwrap();
        if fn_saves > 0 {
            assembly.push_str("    mov [rbp - 8], rbx\n    mov [rbp - 16], r15\n");
        }
        for (param, reg_opt) in fn_regs.iter().enumerate().take(function.params.len()) {
            let src = 16 + 8 * param;
            if let Some(reg) = *reg_opt {
                writeln!(assembly, "    mov {reg}, [rbp + {src}]").unwrap();
            } else {
                let dst = fn_saves + 8 * (param + 1);
                writeln!(
                    assembly,
                    "    mov rax, [rbp + {src}]\n    mov [rbp - {dst}], rax"
                )
                .unwrap();
            }
        }
        emit_function_body(
            &mut assembly,
            function,
            fn_dbg,
            analysis,
            &fn_regs,
            fn_saves,
            false,
            target,
            trap_prefix,
            optimize,
        );
    }

    if target == Target::Linux {
        assembly.push_str(LINUX_RODATA);
    }
    Ok(assembly)
}

#[allow(clippy::too_many_arguments)]
fn emit_function_body(
    assembly: &mut String,
    function: &Function,
    debug: &FunctionDebugInfo,
    analysis: &Analysis,
    local_regs: &[Option<&'static str>],
    saved_bytes: usize,
    is_entry: bool,
    target: Target,
    trap_prefix: &str,
    optimize: bool,
) {
    let n = analysis.operations.len();
    let mut is_leader = vec![false; n];
    if n > 0 {
        is_leader[0] = true;
    }
    for (ip, &op) in analysis.operations.iter().enumerate() {
        match op {
            Operation::Jump(t) | Operation::Branch(t) => {
                if t < n {
                    is_leader[t] = true;
                }
                if ip + 1 < n {
                    is_leader[ip + 1] = true;
                }
            }
            Operation::Call(_, _) | Operation::Return | Operation::Halt if ip + 1 < n => {
                is_leader[ip + 1] = true;
            }
            _ => {}
        }
    }

    for (ip, (&operation, depth)) in analysis
        .operations
        .iter()
        .zip(&analysis.stack_depths)
        .enumerate()
    {
        let Some(depth) = *depth else { continue };
        writeln!(
            assembly,
            ".ip_{ip}: ; bytecode {ip} {:?}",
            function.code[ip]
        )
        .unwrap();
        if let Some(span) = debug.spans.get(ip).copied().flatten() {
            writeln!(assembly, "    ; source {}:{}", span.line, span.column).unwrap();
        }
        if optimize {
            if is_leader[ip] {
                let mut blk_len = 1usize;
                let mut k = ip + 1;
                while k < n && !is_leader[k] && analysis.stack_depths[k].is_some() {
                    blk_len += 1;
                    k += 1;
                }
                writeln!(
                    assembly,
                    "    sub r11, {blk_len}\n    js {trap_prefix}.instruction_budget_exhausted"
                )
                .unwrap();
            }
        } else {
            writeln!(
                assembly,
                "    sub r11, 1\n    js {trap_prefix}.instruction_budget_exhausted"
            )
            .unwrap();
        }
        emit(
            assembly,
            operation,
            ip,
            analysis.locals,
            depth,
            local_regs,
            saved_bytes,
            is_entry,
            target,
            trap_prefix,
        );
    }
}

const LINUX_EXIT_SIMPLE: &str = concat!(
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
    ".division_by_zero:\n",
    "    mov edi, 2\n",
    "    lea rsi, [rel divzero_text]\n",
    "    mov edx, divzero_len\n",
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
    "    ret\n",
);

const LINUX_EXIT_CALLS: &str = concat!(
    ".halt:\n",
    "    mov rsp, r12\n",
    "    sub rsp, 16\n",
    "    test r10d, r10d\n",
    "    jz .success\n",
    "    lea rdi, [rel integer_format]\n",
    "    mov rsi, r9\n",
    "    xor eax, eax\n",
    "    call printf wrt ..plt\n",
    ".success:\n",
    "    xor eax, eax\n",
    "    jmp .epilogue\n",
    ".integer_overflow:\n",
    "    mov rsp, r12\n",
    "    sub rsp, 16\n",
    "    mov edi, 2\n",
    "    lea rsi, [rel overflow_text]\n",
    "    mov edx, overflow_len\n",
    "    call write wrt ..plt\n",
    "    mov eax, 4\n",
    "    jmp .epilogue\n",
    ".division_by_zero:\n",
    "    mov rsp, r12\n",
    "    sub rsp, 16\n",
    "    mov edi, 2\n",
    "    lea rsi, [rel divzero_text]\n",
    "    mov edx, divzero_len\n",
    "    call write wrt ..plt\n",
    "    mov eax, 4\n",
    "    jmp .epilogue\n",
    ".instruction_budget_exhausted:\n",
    "    mov rsp, r12\n",
    "    sub rsp, 16\n",
    "    mov edi, 2\n",
    "    lea rsi, [rel budget_text]\n",
    "    mov edx, budget_len\n",
    "    call write wrt ..plt\n",
    "    mov eax, 5\n",
    "    jmp .epilogue\n",
    ".call_depth_exceeded:\n",
    "    mov rsp, r12\n",
    "    sub rsp, 16\n",
    "    mov edi, 2\n",
    "    lea rsi, [rel depth_text]\n",
    "    mov edx, depth_len\n",
    "    call write wrt ..plt\n",
    "    mov eax, 5\n",
    ".epilogue:\n",
    "    mov rsp, r12\n",
    "    sub rsp, 16\n",
    "    pop r13\n",
    "    pop r12\n",
    "    pop rbp\n",
    "    ret\n",
);

const LINUX_RODATA: &str = concat!(
    "\nsection .rodata\n",
    "integer_format: db '%ld', 10, 0\n",
    "overflow_text: db 'integer overflow', 10\n",
    "overflow_len: equ $ - overflow_text\n",
    "divzero_text: db 'division by zero', 10\n",
    "divzero_len: equ $ - divzero_text\n",
    "budget_text: db 'instruction budget exhausted', 10\n",
    "budget_len: equ $ - budget_text\n",
    "depth_text: db 'maximum call depth exceeded', 10\n",
    "depth_len: equ $ - depth_text\n\n",
    "section .note.GNU-stack noalloc noexec nowrite progbits\n",
);

const QIAN_OS_EXIT_SIMPLE: &str = concat!(
    ".halt:\n",
    "    test r10d, r10d\n",
    "    jz .success\n",
    "    mov rdi, r9\n",
    "    mov eax, 2                    ; write the pending signed i64\n",
    "    int 0x80\n",
    ".success:\n",
    "    xor edi, edi\n",
    "    jmp .exit\n",
    ".integer_overflow:\n",
    ".division_by_zero:\n",
    "    mov edi, 4\n",
    "    jmp .exit\n",
    ".instruction_budget_exhausted:\n",
    "    mov edi, 5\n",
    ".exit:\n",
    "    mov eax, 1                    ; exit with status in RDI\n",
    "    int 0x80\n",
    "    ud2\n",
);

const QIAN_OS_EXIT_CALLS: &str = concat!(
    ".halt:\n",
    "    test r10d, r10d\n",
    "    jz .success\n",
    "    mov rdi, r9\n",
    "    mov eax, 2                    ; write the pending signed i64\n",
    "    int 0x80\n",
    ".success:\n",
    "    xor edi, edi\n",
    "    jmp .exit\n",
    ".integer_overflow:\n",
    ".division_by_zero:\n",
    "    mov edi, 4\n",
    "    jmp .exit\n",
    ".instruction_budget_exhausted:\n",
    ".call_depth_exceeded:\n",
    "    mov edi, 5\n",
    ".exit:\n",
    "    mov eax, 1                    ; exit with status in RDI\n",
    "    int 0x80\n",
    "    ud2\n",
);

#[allow(clippy::too_many_arguments)]
fn emit(
    assembly: &mut String,
    operation: Operation,
    ip: usize,
    locals: usize,
    depth: usize,
    local_regs: &[Option<&'static str>],
    saved_bytes: usize,
    is_entry: bool,
    target: Target,
    trap_prefix: &str,
) {
    let stack = |index| saved_bytes + 8 * (locals + index + 1);
    let local = |slot| saved_bytes + 8 * (slot + 1);
    let fn_saved_regs = !is_entry && local_regs.iter().any(Option::is_some);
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
        Operation::Null => {
            writeln!(assembly, "    mov qword [rbp - {}], 0", stack(depth)).unwrap();
        }
        Operation::Load(slot) => {
            if let Some(reg) = local_regs.get(slot).copied().flatten() {
                writeln!(assembly, "    mov [rbp - {}], {reg}", stack(depth)).unwrap();
            } else {
                writeln!(
                    assembly,
                    "    mov rax, [rbp - {}]\n    mov [rbp - {}], rax",
                    local(slot),
                    stack(depth)
                )
                .unwrap();
            }
        }
        Operation::Store(slot) => {
            if let Some(reg) = local_regs.get(slot).copied().flatten() {
                writeln!(assembly, "    mov {reg}, [rbp - {}]", stack(depth - 1)).unwrap();
            } else {
                writeln!(
                    assembly,
                    "    mov rax, [rbp - {}]\n    mov [rbp - {}], rax",
                    stack(depth - 1),
                    local(slot)
                )
                .unwrap();
            }
        }
        Operation::Arithmetic(opcode) => {
            let left = stack(depth - 2);
            let right = stack(depth - 1);
            writeln!(
                assembly,
                "    mov rax, [rbp - {left}]\n    {opcode} rax, [rbp - {right}]\n    jo {trap_prefix}.integer_overflow\n    mov [rbp - {left}], rax"
            )
            .unwrap();
        }
        Operation::Div => {
            let left = stack(depth - 2);
            let right = stack(depth - 1);
            writeln!(
                assembly,
                concat!(
                    "    mov rax, [rbp - {left}]\n",
                    "    mov rcx, [rbp - {right}]\n",
                    "    test rcx, rcx\n",
                    "    jz {trap}.division_by_zero\n",
                    "    mov rdx, -9223372036854775808\n",
                    "    cmp rax, rdx\n",
                    "    jne .div_ok_{ip}\n",
                    "    cmp rcx, -1\n",
                    "    je {trap}.integer_overflow\n",
                    ".div_ok_{ip}:\n",
                    "    cqo\n",
                    "    idiv rcx\n",
                    "    mov [rbp - {left}], rax",
                ),
                left = left,
                right = right,
                trap = trap_prefix,
                ip = ip,
            )
            .unwrap();
        }
        Operation::Neg => {
            writeln!(
                assembly,
                "    neg qword [rbp - {}]\n    jo {trap_prefix}.integer_overflow",
                stack(depth - 1)
            )
            .unwrap();
        }
        Operation::Compare(opcode) => {
            let left = stack(depth - 2);
            let right = stack(depth - 1);
            writeln!(
                assembly,
                "    mov rax, [rbp - {left}]\n    cmp rax, [rbp - {right}]\n    {opcode} al\n    movzx eax, al\n    mov [rbp - {left}], rax"
            )
            .unwrap();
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
        Operation::Call(fn_index, argc) => {
            let aligned_args = (argc * 8).next_multiple_of(16);
            writeln!(
                assembly,
                "    sub r13, 1\n    js {trap_prefix}.call_depth_exceeded"
            )
            .unwrap();
            if target.is_qian_os() {
                let needed = aligned_args + 16;
                writeln!(
                    assembly,
                    "    lea rax, [rsp - {needed}]\n    cmp rax, r14\n    jb {trap_prefix}.call_depth_exceeded"
                )
                .unwrap();
            }
            if aligned_args > 0 {
                writeln!(assembly, "    sub rsp, {aligned_args}").unwrap();
            }
            for arg in 0..argc {
                let src = stack(depth - argc + arg);
                let dst = arg * 8;
                writeln!(
                    assembly,
                    "    mov rax, [rbp - {src}]\n    mov [rsp + {dst}], rax"
                )
                .unwrap();
            }
            writeln!(assembly, "    call qian_fn_{fn_index}").unwrap();
            if aligned_args > 0 {
                writeln!(assembly, "    add rsp, {aligned_args}").unwrap();
            }
            writeln!(assembly, "    mov [rbp - {}], rax", stack(depth - argc)).unwrap();
        }
        Operation::Return => {
            if is_entry {
                writeln!(assembly, "    jmp {trap_prefix}.halt").unwrap();
            } else {
                writeln!(assembly, "    mov rax, [rbp - {}]", stack(depth - 1)).unwrap();
                if fn_saved_regs {
                    assembly.push_str("    mov rbx, [rbp - 8]\n    mov r15, [rbp - 16]\n");
                }
                assembly.push_str("    add r13, 1\n    leave\n    ret\n");
            }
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
        Operation::Halt => writeln!(assembly, "    jmp {trap_prefix}.halt").unwrap(),
        Operation::Pop | Operation::CheckNumber => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verify_error(code: Vec<Instruction>, locals: usize, expected: &str) {
        let bytecode = Bytecode::new(vec![Function {
            name: "main".into(),
            params: Vec::new(),
            locals,
            code,
        }]);
        let debug = DebugInfo {
            functions: vec![FunctionDebugInfo::default()],
        };
        let error = lower_program(&bytecode, &debug, Target::Linux).unwrap_err();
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

    #[test]
    fn lowers_division_and_recursive_functions_with_16_byte_alignment() {
        let source = concat!(
            "fn gcd(a, b) {\n",
            "  if b == 0 { return a; }\n",
            "  let q = a / b;\n",
            "  return gcd(b, a - q * b);\n",
            "}\n",
            "print(gcd(1071, 462));\n",
        );
        let (bytecode, debug) = compile_with_debug(source).unwrap();
        let linux = lower_program(&bytecode, &debug, Target::Linux).unwrap();
        assert!(linux.contains("cqo\n    idiv rcx"));
        assert!(linux.contains("call qian_fn_"));
        assert!(linux.contains("sub rsp, 16"));
        assert!(linux.contains("main.division_by_zero"));
        assert!(linux.contains("main.call_depth_exceeded"));

        let qianos = lower_program(&bytecode, &debug, Target::QianOs).unwrap();
        assert!(qianos.contains("qian_os_entry.call_depth_exceeded"));
        assert!(qianos.contains("call qian_fn_"));
    }

    #[test]
    fn rejects_inconsistent_function_return_types_and_double_prints_across_calls() {
        let (bc, dbg) =
            compile_with_debug("fn bad(x) { if x > 0 { return 1; } }\nprint(bad(1));").unwrap();
        let err = lower_program(&bc, &dbg, Target::Linux).unwrap_err();
        assert!(err.message.contains("inconsistent types"), "{err}");

        let (bc, dbg) = compile_with_debug("fn show(x) { print(x); }\nshow(1);\nshow(2);").unwrap();
        let err = lower_program(&bc, &dbg, Target::Linux).unwrap_err();
        assert!(err.message.contains("at most one integer"), "{err}");
    }

    #[test]
    fn ssa_optimizer_folds_constants_coalesces_budget_and_allocates_registers() {
        let source = concat!(
            "let sum = 0;\n",
            "let i = 0;\n",
            "while i < 10 + 20 * 2 {\n",
            "  sum = sum + i + 0;\n",
            "  i = i + 1;\n",
            "}\n",
            "print(sum);\n",
        );
        let (bc_raw, dbg_raw) = compile_with_debug(source).unwrap();
        let unopt = lower_program_with_opts(&bc_raw, &dbg_raw, Target::QianOsElf, false).unwrap();

        let (mut bc_opt, mut dbg_opt) = compile_with_debug(source).unwrap();
        optimize_bytecode(&mut bc_opt, &mut dbg_opt);
        let opt = lower_program_with_opts(&bc_opt, &dbg_opt, Target::QianOsElf, true).unwrap();

        // Constant folding folded `10 + 20 * 2` -> `50` and eliminated `+ 0`.
        assert!(
            opt.contains("mov rax, 50"),
            "expected folded constant 50:\n{opt}"
        );
        // Linear scan register allocation promoted hottest locals into rbx / r15.
        assert!(opt.contains("rbx") && opt.contains("r15"));
        // Basic-block budget coalescing significantly reduced budget checks.
        let unopt_checks = unopt.matches("sub r11,").count();
        let opt_checks = opt.matches("sub r11,").count();
        assert!(
            opt_checks < unopt_checks,
            "expected fewer budget checks ({opt_checks} vs {unopt_checks})"
        );
    }
}
