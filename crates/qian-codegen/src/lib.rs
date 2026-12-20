//! `no_std` unified x86-64 direct machine-code assembler, basic-block constant folder,
//! 5-register callee-saved allocator (`rbx`/`r12`–`r15`), peephole superinstruction fuser
//! (`reg += imm`, `reg += reg`, fused `cmp + jcc`), and static ELF64 emitter for both
//! QianOS (`int 0x80`) and Linux x86-64 (`syscall`) — zero NASM / zero linker.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use qian_vm::{Bytecode, Function, Instruction, Value};

pub const ELF_CODE_VADDR: u64 = 0x4000_1000;
const ELF_CODE_OFFSET: usize = 0x1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfTarget {
    QianOs,
    Linux,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalReg {
    Rbx,
    R12,
    R13,
    R14,
    R15,
}

impl LocalReg {
    const ALL: [LocalReg; 5] = [
        LocalReg::Rbx,
        LocalReg::R12,
        LocalReg::R13,
        LocalReg::R14,
        LocalReg::R15,
    ];

    const fn hi(self) -> u8 {
        match self {
            LocalReg::Rbx => 0,
            LocalReg::R12 | LocalReg::R13 | LocalReg::R14 | LocalReg::R15 => 1,
        }
    }

    const fn lo(self) -> u8 {
        match self {
            LocalReg::Rbx => 3,
            LocalReg::R12 => 4,
            LocalReg::R13 => 5,
            LocalReg::R14 => 6,
            LocalReg::R15 => 7,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileStats {
    pub folded_ops: usize,
    pub regs_allocated: usize,
    pub text_bytes: usize,
    pub elf_bytes: usize,
    pub functions: usize,
}

/// Optimize a Qian `Bytecode` and emit a self-contained static x86-64 ELF64 executable
/// targeting QianOS `int 0x80` ABI.
pub fn compile_program_to_elf64(bytecode: &Bytecode) -> Result<(Vec<u8>, CompileStats), String> {
    compile_program_to_elf64_for(bytecode, ElfTarget::QianOs)
}

/// Optimize a Qian `Bytecode` (basic-block constant folding + linear-scan register allocation
/// on `rbx`/`r15`) and emit a self-contained static x86-64 ELF64 executable for `target`.
pub fn compile_program_to_elf64_for(
    bytecode: &Bytecode,
    target: ElfTarget,
) -> Result<(Vec<u8>, CompileStats), String> {
    let entry_fn = bytecode
        .functions
        .get(bytecode.entry)
        .ok_or_else(|| "missing entry function".to_string())?;
    let mut folded_ops = 0usize;
    let entry_code = optimize_basic_blocks(&entry_fn.code, &mut folded_ops);
    let mut non_entry = Vec::new();
    for (idx, f) in bytecode.functions.iter().enumerate() {
        if idx != bytecode.entry {
            non_entry.push((f, optimize_basic_blocks(&f.code, &mut folded_ops)));
        }
    }

    let mut asm = X64Emitter::new();
    let mut regs_allocated = 0usize;

    let mut fn_labels: BTreeMap<String, usize> = BTreeMap::new();
    let entry_label = asm.new_label();
    let trap_label = asm.new_label();
    let print_linux_label = asm.new_label();
    fn_labels.insert(entry_fn.name.clone(), entry_label);
    for (f, _) in &non_entry {
        let lbl = asm.new_label();
        fn_labels.insert(f.name.clone(), lbl);
    }

    // Entry point at offset 0 of .text (ELF_CODE_VADDR)
    asm.bind_label(entry_label);
    regs_allocated += emit_function(
        &mut asm,
        entry_fn,
        &entry_code,
        true,
        target,
        &fn_labels,
        trap_label,
        print_linux_label,
    )?;

    // User functions
    for (f, code) in &non_entry {
        let lbl = fn_labels[&f.name];
        asm.bind_label(lbl);
        regs_allocated += emit_function(
            &mut asm,
            f,
            code,
            false,
            target,
            &fn_labels,
            trap_label,
            print_linux_label,
        )?;
    }

    // Shared runtime trap handler: exit(4)
    asm.bind_label(trap_label);
    match target {
        ElfTarget::QianOs => {
            asm.mov_edi_imm32(4);
            asm.mov_eax_imm32(1);
            asm.int80();
        }
        ElfTarget::Linux => {
            asm.mov_edi_imm32(4);
            asm.mov_eax_imm32(60);
            asm.syscall();
        }
    }

    // Built-in Linux signed i64 decimal stdout helper (zero libc)
    if target == ElfTarget::Linux {
        emit_linux_print_i64(&mut asm, print_linux_label);
    }

    let text = asm.finish()?;
    let elf = wrap_elf64(&text);
    let stats = CompileStats {
        folded_ops,
        regs_allocated,
        text_bytes: text.len(),
        elf_bytes: elf.len(),
        functions: bytecode.functions.len(),
    };
    Ok((elf, stats))
}

/// Assign up to 5 hottest local slots to callee-saved `rbx`, `r12`, `r13`, `r14`, `r15`.
fn allocate_registers(locals: usize, code: &[Instruction]) -> Vec<Option<LocalReg>> {
    let mut assign = vec![None; locals];
    if locals == 0 {
        return assign;
    }
    let mut weights = vec![0usize; locals];
    for ins in code {
        match *ins {
            Instruction::Load(s) | Instruction::Store(s) if s < locals => weights[s] += 1,
            _ => {}
        }
    }
    let mut ranked: Vec<(usize, usize)> = weights
        .into_iter()
        .enumerate()
        .filter(|&(_, w)| w > 0)
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (idx, &(slot, _)) in ranked.iter().take(LocalReg::ALL.len()).enumerate() {
        assign[slot] = Some(LocalReg::ALL[idx]);
    }
    assign
}

/// Basic-block constant folding and algebraic simplification preserving exact jump targets.
fn optimize_basic_blocks(code: &[Instruction], folded: &mut usize) -> Vec<Instruction> {
    let n = code.len();
    if n == 0 {
        return Vec::new();
    }
    let mut is_leader = vec![false; n];
    is_leader[0] = true;
    for (ip, ins) in code.iter().enumerate() {
        match *ins {
            Instruction::Jump(t) | Instruction::JumpIfFalse(t) => {
                if t < n {
                    is_leader[t] = true;
                }
                if ip + 1 < n {
                    is_leader[ip + 1] = true;
                }
            }
            Instruction::Call(_, _) | Instruction::Return | Instruction::Halt if ip + 1 < n => {
                is_leader[ip + 1] = true;
            }
            _ => {}
        }
    }

    let mut out = Vec::with_capacity(n);
    let mut ip_map = vec![0usize; n + 1];
    let mut block_start_out = 0usize;

    for (ip, ins) in code.iter().enumerate() {
        if is_leader[ip] {
            block_start_out = out.len();
        }
        ip_map[ip] = out.len();

        let len = out.len();
        if len >= block_start_out + 2 {
            if let (
                Some(Instruction::Const(Value::Number(a))),
                Some(Instruction::Const(Value::Number(b))),
            ) = (out.get(len - 2), out.get(len - 1))
            {
                let folded_val = match ins {
                    Instruction::Add => a.checked_add(*b),
                    Instruction::Sub => a.checked_sub(*b),
                    Instruction::Mul => a.checked_mul(*b),
                    Instruction::Div if *b != 0 => a.checked_div(*b),
                    _ => None,
                };
                if let Some(res) = folded_val {
                    out.pop();
                    out.pop();
                    out.push(Instruction::Const(Value::Number(res)));
                    *folded += 1;
                    continue;
                }
            }
        }
        if len > block_start_out {
            if let Some(Instruction::Const(Value::Number(k))) = out.last() {
                let nop = matches!(
                    (ins, *k),
                    (Instruction::Add | Instruction::Sub, 0)
                        | (Instruction::Mul | Instruction::Div, 1)
                );
                if nop {
                    out.pop();
                    *folded += 1;
                    continue;
                }
            }
        }
        out.push(ins.clone());
    }
    ip_map[n] = out.len();

    for ins in &mut out {
        match ins {
            Instruction::Jump(t) | Instruction::JumpIfFalse(t) if *t <= n => {
                *t = ip_map[*t];
            }
            _ => {}
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn emit_function(
    asm: &mut X64Emitter,
    func: &Function,
    code: &[Instruction],
    is_entry: bool,
    target: ElfTarget,
    fn_labels: &BTreeMap<String, usize>,
    trap_label: usize,
    print_linux_label: usize,
) -> Result<usize, String> {
    let locals = func.locals.max(func.params.len());
    let regs = allocate_registers(locals, code);
    let used_regs: Vec<LocalReg> = LocalReg::ALL
        .iter()
        .copied()
        .filter(|r| regs.contains(&Some(*r)))
        .collect();
    let regs_used = used_regs.len();
    let save_bytes = if !is_entry && regs_used > 0 {
        regs_used * 8
    } else {
        0
    };
    let spilled_locals = regs.iter().filter(|r| r.is_none()).count();
    let frame_bytes = (save_bytes + spilled_locals * 8).div_ceil(16) * 16;

    // Assign compact negative RBP offsets only for spilled locals
    let mut spill_offsets = vec![0i32; locals];
    let mut next_spill = save_bytes;
    for (slot, reg_opt) in regs.iter().enumerate() {
        if reg_opt.is_none() {
            next_spill += 8;
            spill_offsets[slot] = -(next_spill as i32);
        }
    }

    // Prologue
    asm.push_rbp();
    asm.mov_rbp_rsp();
    if frame_bytes > 0 {
        asm.sub_rsp_imm32(frame_bytes as u32);
    }
    if save_bytes > 0 {
        for (idx, &reg) in used_regs.iter().enumerate() {
            asm.mov_rbp_disp_reg(-(((idx + 1) * 8) as i32), reg);
        }
    }

    // Copy stack parameters into their assigned register or spilled local slot
    let param_count = func.params.len();
    for (i, reg_opt) in regs.iter().enumerate().take(param_count) {
        let src_off = (16 + 8 * (param_count - 1 - i)) as i32;
        match *reg_opt {
            Some(reg) => asm.mov_reg_rbp_disp(reg, src_off),
            None => {
                asm.mov_rax_rbp_disp(src_off);
                asm.mov_rbp_disp_rax(spill_offsets[i]);
            }
        }
    }

    let mut is_target = vec![false; code.len() + 1];
    for ins in code {
        match *ins {
            Instruction::Jump(dst) | Instruction::JumpIfFalse(dst) if dst <= code.len() => {
                is_target[dst] = true;
            }
            _ => {}
        }
    }
    let interior_clear = |ip: usize, len: usize| -> bool {
        ip + len <= code.len() && (1..len).all(|k| !is_target[ip + k])
    };

    let mut ip_labels = Vec::with_capacity(code.len() + 1);
    for _ in 0..=code.len() {
        ip_labels.push(asm.new_label());
    }

    let mut ip = 0usize;
    while ip < code.len() {
        asm.bind_label(ip_labels[ip]);

        // Superinstruction 1: Load(r1) + Const(imm32) + Add/Sub + Store(r1) -> single add/sub r1, imm32
        if interior_clear(ip, 4) {
            if let (
                Instruction::Load(s1),
                Instruction::Const(Value::Number(imm)),
                op @ (Instruction::Add | Instruction::Sub),
                Instruction::Store(s2),
            ) = (&code[ip], &code[ip + 1], &code[ip + 2], &code[ip + 3])
            {
                if s1 == s2 {
                    if let (Some(reg), Ok(imm32)) =
                        (regs.get(*s1).copied().flatten(), i32::try_from(*imm))
                    {
                        match op {
                            Instruction::Add => asm.add_reg_imm32(reg, imm32),
                            Instruction::Sub => asm.sub_reg_imm32(reg, imm32),
                            _ => unreachable!(),
                        }
                        ip += 4;
                        continue;
                    }
                }
            }
        }

        // Superinstruction 2: Load(r1) + Load(r2) + Add/Sub + Store(r1) -> single add/sub r1, r2
        if interior_clear(ip, 4) {
            if let (
                Instruction::Load(s1),
                Instruction::Load(s2),
                op @ (Instruction::Add | Instruction::Sub),
                Instruction::Store(s3),
            ) = (&code[ip], &code[ip + 1], &code[ip + 2], &code[ip + 3])
            {
                if s1 == s3 {
                    if let (Some(r1), Some(r2)) = (
                        regs.get(*s1).copied().flatten(),
                        regs.get(*s2).copied().flatten(),
                    ) {
                        match op {
                            Instruction::Add => asm.add_reg_reg(r1, r2),
                            Instruction::Sub => asm.sub_reg_reg(r1, r2),
                            _ => unreachable!(),
                        }
                        ip += 4;
                        continue;
                    }
                }
            }
        }

        // Superinstruction 3: Fused Compare + JumpIfFalse (zero stack push/pop, zero setcc/movzx)
        if interior_clear(ip, 4) {
            if let (
                Instruction::Load(s1),
                rhs,
                cmp @ (Instruction::Eq
                | Instruction::Ne
                | Instruction::Lt
                | Instruction::Le
                | Instruction::Gt
                | Instruction::Ge),
                Instruction::JumpIfFalse(dst),
            ) = (&code[ip], &code[ip + 1], &code[ip + 2], &code[ip + 3])
            {
                if let (Some(r1), Some(&lbl)) =
                    (regs.get(*s1).copied().flatten(), ip_labels.get(*dst))
                {
                    let inv_cc = match cmp {
                        Instruction::Eq => 0x85, // jne
                        Instruction::Ne => 0x84, // je
                        Instruction::Lt => 0x8d, // jge
                        Instruction::Le => 0x8f, // jg
                        Instruction::Gt => 0x8e, // jle
                        Instruction::Ge => 0x8c, // jl
                        _ => unreachable!(),
                    };
                    match rhs {
                        Instruction::Const(Value::Number(imm)) => {
                            if let Ok(imm32) = i32::try_from(*imm) {
                                asm.cmp_reg_imm32(r1, imm32);
                                asm.jcc_label(inv_cc, lbl);
                                ip += 4;
                                continue;
                            }
                        }
                        Instruction::Load(s2) => {
                            if let Some(r2) = regs.get(*s2).copied().flatten() {
                                asm.cmp_reg_reg(r1, r2);
                                asm.jcc_label(inv_cc, lbl);
                                ip += 4;
                                continue;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        // Superinstruction 4: Direct register store from constant or register (zero push/pop)
        if interior_clear(ip, 2) {
            match (&code[ip], &code[ip + 1]) {
                (Instruction::Const(Value::Number(v)), Instruction::Store(s)) => {
                    if let Some(reg) = regs.get(*s).copied().flatten() {
                        asm.mov_reg_imm64(reg, *v);
                        ip += 2;
                        continue;
                    }
                }
                (Instruction::Const(Value::Bool(b)), Instruction::Store(s)) => {
                    if let Some(reg) = regs.get(*s).copied().flatten() {
                        asm.mov_reg_imm64(reg, i64::from(*b));
                        ip += 2;
                        continue;
                    }
                }
                (Instruction::Load(src), Instruction::Store(dst)) => {
                    if let (Some(r_src), Some(r_dst)) = (
                        regs.get(*src).copied().flatten(),
                        regs.get(*dst).copied().flatten(),
                    ) {
                        if r_src != r_dst {
                            asm.mov_reg_reg(r_dst, r_src);
                        }
                        ip += 2;
                        continue;
                    }
                }
                (Instruction::Load(src), Instruction::Print(1)) => {
                    if let Some(r_src) = regs.get(*src).copied().flatten() {
                        asm.mov_rdi_reg(r_src);
                        emit_print_rdi(asm, target, print_linux_label);
                        ip += 2;
                        continue;
                    }
                }
                (Instruction::Load(src), Instruction::Return) if !is_entry => {
                    if let Some(r_src) = regs.get(*src).copied().flatten() {
                        asm.mov_rax_reg(r_src);
                        emit_epilogue(asm, &used_regs, save_bytes);
                        ip += 2;
                        continue;
                    }
                }
                _ => {}
            }
        }

        match &code[ip] {
            Instruction::Const(Value::Number(v)) => {
                asm.mov_rax_imm64(*v);
                asm.push_rax();
            }
            Instruction::Const(Value::Bool(b)) => {
                asm.mov_rax_imm64(i64::from(*b));
                asm.push_rax();
            }
            Instruction::Const(Value::Null) => {
                asm.xor_eax_eax();
                asm.push_rax();
            }
            Instruction::Load(slot) => match regs.get(*slot).copied().flatten() {
                Some(reg) => asm.push_reg(reg),
                None => {
                    asm.mov_rax_rbp_disp(spill_offsets[*slot]);
                    asm.push_rax();
                }
            },
            Instruction::Store(slot) => match regs.get(*slot).copied().flatten() {
                Some(reg) => asm.pop_reg(reg),
                None => {
                    asm.pop_rax();
                    asm.mov_rbp_disp_rax(spill_offsets[*slot]);
                }
            },
            Instruction::Pop => {
                asm.pop_rax();
            }
            Instruction::Add => {
                asm.pop_rcx();
                asm.pop_rax();
                asm.add_rax_rcx();
                asm.push_rax();
            }
            Instruction::Sub => {
                asm.pop_rcx();
                asm.pop_rax();
                asm.sub_rax_rcx();
                asm.push_rax();
            }
            Instruction::Mul => {
                asm.pop_rcx();
                asm.pop_rax();
                asm.imul_rax_rcx();
                asm.push_rax();
            }
            Instruction::Div => {
                asm.pop_rcx();
                asm.pop_rax();
                asm.test_rcx_rcx();
                asm.je_label(trap_label);
                asm.cqo();
                asm.idiv_rcx();
                asm.push_rax();
            }
            Instruction::Neg => {
                asm.pop_rax();
                asm.neg_rax();
                asm.push_rax();
            }
            Instruction::Not => {
                asm.pop_rax();
                asm.test_rax_rax();
                asm.setcc_al(0x94);
                asm.movzx_rax_al();
                asm.push_rax();
            }
            Instruction::Eq => emit_cmp(asm, 0x94),
            Instruction::Ne => emit_cmp(asm, 0x95),
            Instruction::Lt => emit_cmp(asm, 0x9c),
            Instruction::Le => emit_cmp(asm, 0x9e),
            Instruction::Gt => emit_cmp(asm, 0x9f),
            Instruction::Ge => emit_cmp(asm, 0x9d),
            Instruction::Jump(dst) => {
                let lbl = *ip_labels
                    .get(*dst)
                    .ok_or_else(|| "jump target out of bounds".to_string())?;
                asm.jmp_label(lbl);
            }
            Instruction::JumpIfFalse(dst) => {
                let lbl = *ip_labels
                    .get(*dst)
                    .ok_or_else(|| "branch target out of bounds".to_string())?;
                asm.pop_rax();
                asm.test_rax_rax();
                asm.je_label(lbl);
            }
            Instruction::Call(name, argc) => {
                let target_lbl = *fn_labels
                    .get(name)
                    .ok_or_else(|| alloc::format!("unsupported function call: {name}"))?;
                asm.call_label(target_lbl);
                if *argc > 0 {
                    asm.add_rsp_imm32((*argc * 8) as u32);
                }
                asm.push_rax();
            }
            Instruction::Print(1) => {
                asm.pop_rdi();
                emit_print_rdi(asm, target, print_linux_label);
            }
            Instruction::Return => {
                asm.pop_rax();
                if is_entry {
                    emit_exit_zero(asm, target);
                } else {
                    emit_epilogue(asm, &used_regs, save_bytes);
                }
            }
            Instruction::Halt => {
                emit_exit_zero(asm, target);
            }
            other => {
                return Err(alloc::format!(
                    "unsupported instruction in native x86-64 backend: {other:?}"
                ));
            }
        }
        ip += 1;
    }

    asm.bind_label(ip_labels[code.len()]);
    if is_entry {
        emit_exit_zero(asm, target);
    } else {
        asm.xor_eax_eax();
        emit_epilogue(asm, &used_regs, save_bytes);
    }
    Ok(regs_used)
}

fn emit_print_rdi(asm: &mut X64Emitter, target: ElfTarget, print_linux_label: usize) {
    match target {
        ElfTarget::QianOs => {
            asm.mov_eax_imm32(2); // SYS_SET_OUTPUT
            asm.int80();
        }
        ElfTarget::Linux => {
            asm.call_label(print_linux_label);
        }
    }
}

fn emit_epilogue(asm: &mut X64Emitter, used_regs: &[LocalReg], save_bytes: usize) {
    if save_bytes > 0 {
        for (idx, &reg) in used_regs.iter().enumerate() {
            asm.mov_reg_rbp_disp(reg, -(((idx + 1) * 8) as i32));
        }
    }
    asm.mov_rsp_rbp();
    asm.pop_rbp();
    asm.ret();
}

fn emit_exit_zero(asm: &mut X64Emitter, target: ElfTarget) {
    asm.xor_edi_edi();
    match target {
        ElfTarget::QianOs => {
            asm.mov_eax_imm32(1);
            asm.int80();
        }
        ElfTarget::Linux => {
            asm.mov_eax_imm32(60);
            asm.syscall();
        }
    }
}

/// Emit standalone Linux x86-64 signed decimal printer (`rdi` -> stdout + `\n`) preserving `rbx`/`r15`.
fn emit_linux_print_i64(asm: &mut X64Emitter, label: usize) {
    let nonneg_lbl = asm.new_label();
    let loop_lbl = asm.new_label();
    let write_lbl = asm.new_label();

    asm.bind_label(label);
    asm.push_rbp();
    asm.mov_rbp_rsp();
    asm.sub_rsp_imm32(32);
    asm.emit(&[0x48, 0x8d, 0x75, 0xff]); // lea rsi, [rbp - 1]
    asm.emit(&[0xc6, 0x06, 0x0a]); // mov byte [rsi], '\n'
    asm.emit(&[0x49, 0xc7, 0xc0, 0x01, 0x00, 0x00, 0x00]); // mov r8, 1
    asm.emit(&[0x45, 0x31, 0xc9]); // xor r9d, r9d
    asm.emit(&[0x48, 0x89, 0xf8]); // mov rax, rdi
    asm.test_rax_rax();
    asm.jge_label(nonneg_lbl);
    asm.emit(&[0x41, 0xb9, 0x01, 0x00, 0x00, 0x00]); // mov r9d, 1
    asm.neg_rax();
    asm.bind_label(nonneg_lbl);
    asm.emit(&[0x49, 0xc7, 0xc2, 0x0a, 0x00, 0x00, 0x00]); // mov r10, 10
    asm.bind_label(loop_lbl);
    asm.emit(&[0x31, 0xd2]); // xor edx, edx
    asm.emit(&[0x49, 0xf7, 0xf2]); // div r10 (unsigned)
    asm.emit(&[0x80, 0xc2, 0x30]); // add dl, '0'
    asm.emit(&[0x48, 0xff, 0xce]); // dec rsi
    asm.emit(&[0x88, 0x16]); // mov [rsi], dl
    asm.emit(&[0x49, 0xff, 0xc0]); // inc r8
    asm.test_rax_rax();
    asm.jne_label(loop_lbl);
    asm.emit(&[0x45, 0x85, 0xc9]); // test r9d, r9d
    asm.je_label(write_lbl);
    asm.emit(&[0x48, 0xff, 0xce]); // dec rsi
    asm.emit(&[0xc6, 0x06, 0x2d]); // mov byte [rsi], '-'
    asm.emit(&[0x49, 0xff, 0xc0]); // inc r8
    asm.bind_label(write_lbl);
    asm.mov_eax_imm32(1); // SYS_write
    asm.mov_edi_imm32(1); // stdout
    asm.emit(&[0x4c, 0x89, 0xc2]); // mov rdx, r8
    asm.syscall();
    asm.mov_rsp_rbp();
    asm.pop_rbp();
    asm.ret();
}

fn emit_cmp(asm: &mut X64Emitter, cc: u8) {
    asm.pop_rcx();
    asm.pop_rax();
    asm.cmp_rax_rcx();
    asm.setcc_al(cc);
    asm.movzx_rax_al();
    asm.push_rax();
}

/// Direct x86-64 machine-code emitter with rel32 label fixups.
struct X64Emitter {
    bytes: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, usize)>,
}

impl X64Emitter {
    fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(1024),
            labels: Vec::new(),
            fixups: Vec::new(),
        }
    }

    fn new_label(&mut self) -> usize {
        let id = self.labels.len();
        self.labels.push(None);
        id
    }

    fn bind_label(&mut self, id: usize) {
        self.labels[id] = Some(self.bytes.len());
    }

    fn emit(&mut self, slice: &[u8]) {
        self.bytes.extend_from_slice(slice);
    }

    fn push_rbp(&mut self) {
        self.emit(&[0x55]);
    }
    fn pop_rbp(&mut self) {
        self.emit(&[0x5d]);
    }
    fn push_rax(&mut self) {
        self.emit(&[0x50]);
    }
    fn pop_rax(&mut self) {
        self.emit(&[0x58]);
    }
    fn push_reg(&mut self, reg: LocalReg) {
        if reg.hi() == 1 {
            self.emit(&[0x41]);
        }
        self.emit(&[0x50 | reg.lo()]);
    }
    fn pop_reg(&mut self, reg: LocalReg) {
        if reg.hi() == 1 {
            self.emit(&[0x41]);
        }
        self.emit(&[0x58 | reg.lo()]);
    }
    fn pop_rcx(&mut self) {
        self.emit(&[0x59]);
    }
    fn pop_rdi(&mut self) {
        self.emit(&[0x5f]);
    }
    fn mov_rbp_rsp(&mut self) {
        self.emit(&[0x48, 0x89, 0xe5]);
    }
    fn mov_rsp_rbp(&mut self) {
        self.emit(&[0x48, 0x89, 0xec]);
    }
    fn mov_rax_reg(&mut self, src: LocalReg) {
        self.emit(&[0x48 | (src.hi() << 2), 0x89, 0xc0 | (src.lo() << 3)]);
    }
    fn mov_rdi_reg(&mut self, src: LocalReg) {
        self.emit(&[0x48 | (src.hi() << 2), 0x89, 0xc7 | (src.lo() << 3)]);
    }
    fn mov_reg_reg(&mut self, dst: LocalReg, src: LocalReg) {
        self.emit(&[
            0x48 | (src.hi() << 2) | dst.hi(),
            0x89,
            0xc0 | (src.lo() << 3) | dst.lo(),
        ]);
    }
    fn mov_reg_imm64(&mut self, dst: LocalReg, val: i64) {
        if val == 0 {
            if dst.hi() == 1 {
                self.emit(&[0x45]);
            }
            self.emit(&[0x31, 0xc0 | (dst.lo() << 3) | dst.lo()]);
        } else if let Ok(u32_val) = u32::try_from(val) {
            if dst.hi() == 1 {
                self.emit(&[0x41]);
            }
            self.emit(&[0xb8 | dst.lo()]);
            self.emit(&u32_val.to_le_bytes());
        } else if let Ok(i32_val) = i32::try_from(val) {
            self.emit(&[0x48 | dst.hi(), 0xc7, 0xc0 | dst.lo()]);
            self.emit(&i32_val.to_le_bytes());
        } else {
            self.emit(&[0x48 | dst.hi(), 0xb8 | dst.lo()]);
            self.emit(&(val as u64).to_le_bytes());
        }
    }
    fn mov_rax_imm64(&mut self, val: i64) {
        if val == 0 {
            self.xor_eax_eax();
        } else if let Ok(u32_val) = u32::try_from(val) {
            self.mov_eax_imm32(u32_val);
        } else if let Ok(i32_val) = i32::try_from(val) {
            self.emit(&[0x48, 0xc7, 0xc0]);
            self.emit(&i32_val.to_le_bytes());
        } else {
            self.emit(&[0x48, 0xb8]);
            self.emit(&(val as u64).to_le_bytes());
        }
    }
    fn ret(&mut self) {
        self.emit(&[0xc3]);
    }
    fn int80(&mut self) {
        self.emit(&[0xcd, 0x80]);
    }
    fn syscall(&mut self) {
        self.emit(&[0x0f, 0x05]);
    }
    fn xor_eax_eax(&mut self) {
        self.emit(&[0x31, 0xc0]);
    }
    fn xor_edi_edi(&mut self) {
        self.emit(&[0x31, 0xff]);
    }
    fn mov_eax_imm32(&mut self, val: u32) {
        self.emit(&[0xb8]);
        self.emit(&val.to_le_bytes());
    }
    fn mov_edi_imm32(&mut self, val: u32) {
        self.emit(&[0xbf]);
        self.emit(&val.to_le_bytes());
    }
    fn sub_rsp_imm32(&mut self, val: u32) {
        self.emit(&[0x48, 0x81, 0xec]);
        self.emit(&val.to_le_bytes());
    }
    fn add_rsp_imm32(&mut self, val: u32) {
        self.emit(&[0x48, 0x81, 0xc4]);
        self.emit(&val.to_le_bytes());
    }
    fn mov_rax_rbp_disp(&mut self, disp: i32) {
        self.emit(&[0x48, 0x8b, 0x85]);
        self.emit(&disp.to_le_bytes());
    }
    fn mov_rbp_disp_rax(&mut self, disp: i32) {
        self.emit(&[0x48, 0x89, 0x85]);
        self.emit(&disp.to_le_bytes());
    }
    fn mov_rbp_disp_reg(&mut self, disp: i32, src: LocalReg) {
        self.emit(&[0x48 | (src.hi() << 2), 0x89, 0x85 | (src.lo() << 3)]);
        self.emit(&disp.to_le_bytes());
    }
    fn mov_reg_rbp_disp(&mut self, dst: LocalReg, disp: i32) {
        self.emit(&[0x48 | (dst.hi() << 2), 0x8b, 0x85 | (dst.lo() << 3)]);
        self.emit(&disp.to_le_bytes());
    }
    fn add_reg_reg(&mut self, dst: LocalReg, src: LocalReg) {
        self.emit(&[
            0x48 | (src.hi() << 2) | dst.hi(),
            0x01,
            0xc0 | (src.lo() << 3) | dst.lo(),
        ]);
    }
    fn sub_reg_reg(&mut self, dst: LocalReg, src: LocalReg) {
        self.emit(&[
            0x48 | (src.hi() << 2) | dst.hi(),
            0x29,
            0xc0 | (src.lo() << 3) | dst.lo(),
        ]);
    }
    fn cmp_reg_reg(&mut self, lhs: LocalReg, rhs: LocalReg) {
        self.emit(&[
            0x48 | (rhs.hi() << 2) | lhs.hi(),
            0x39,
            0xc0 | (rhs.lo() << 3) | lhs.lo(),
        ]);
    }
    fn add_reg_imm32(&mut self, dst: LocalReg, imm: i32) {
        if let Ok(imm8) = i8::try_from(imm) {
            self.emit(&[0x48 | dst.hi(), 0x83, 0xc0 | dst.lo(), imm8 as u8]);
        } else {
            self.emit(&[0x48 | dst.hi(), 0x81, 0xc0 | dst.lo()]);
            self.emit(&imm.to_le_bytes());
        }
    }
    fn sub_reg_imm32(&mut self, dst: LocalReg, imm: i32) {
        if let Ok(imm8) = i8::try_from(imm) {
            self.emit(&[0x48 | dst.hi(), 0x83, 0xe8 | dst.lo(), imm8 as u8]);
        } else {
            self.emit(&[0x48 | dst.hi(), 0x81, 0xe8 | dst.lo()]);
            self.emit(&imm.to_le_bytes());
        }
    }
    fn cmp_reg_imm32(&mut self, dst: LocalReg, imm: i32) {
        if let Ok(imm8) = i8::try_from(imm) {
            self.emit(&[0x48 | dst.hi(), 0x83, 0xf8 | dst.lo(), imm8 as u8]);
        } else {
            self.emit(&[0x48 | dst.hi(), 0x81, 0xf8 | dst.lo()]);
            self.emit(&imm.to_le_bytes());
        }
    }
    fn jcc_label(&mut self, cc: u8, lbl: usize) {
        self.emit(&[0x0f, cc]);
        let patch = self.bytes.len();
        self.emit(&[0, 0, 0, 0]);
        self.fixups.push((patch, lbl));
    }
    fn add_rax_rcx(&mut self) {
        self.emit(&[0x48, 0x01, 0xc8]);
    }
    fn sub_rax_rcx(&mut self) {
        self.emit(&[0x48, 0x29, 0xc8]);
    }
    fn imul_rax_rcx(&mut self) {
        self.emit(&[0x48, 0x0f, 0xaf, 0xc1]);
    }
    fn cqo(&mut self) {
        self.emit(&[0x48, 0x99]);
    }
    fn idiv_rcx(&mut self) {
        self.emit(&[0x48, 0xf7, 0xf9]);
    }
    fn neg_rax(&mut self) {
        self.emit(&[0x48, 0xf7, 0xd8]);
    }
    fn test_rax_rax(&mut self) {
        self.emit(&[0x48, 0x85, 0xc0]);
    }
    fn test_rcx_rcx(&mut self) {
        self.emit(&[0x48, 0x85, 0xc9]);
    }
    fn cmp_rax_rcx(&mut self) {
        self.emit(&[0x48, 0x39, 0xc8]);
    }
    fn setcc_al(&mut self, cc: u8) {
        self.emit(&[0x0f, cc, 0xc0]);
    }
    fn movzx_rax_al(&mut self) {
        self.emit(&[0x48, 0x0f, 0xb6, 0xc0]);
    }
    fn jmp_label(&mut self, lbl: usize) {
        self.emit(&[0xe9]);
        let patch = self.bytes.len();
        self.emit(&[0, 0, 0, 0]);
        self.fixups.push((patch, lbl));
    }
    fn je_label(&mut self, lbl: usize) {
        self.emit(&[0x0f, 0x84]);
        let patch = self.bytes.len();
        self.emit(&[0, 0, 0, 0]);
        self.fixups.push((patch, lbl));
    }
    fn jne_label(&mut self, lbl: usize) {
        self.emit(&[0x0f, 0x85]);
        let patch = self.bytes.len();
        self.emit(&[0, 0, 0, 0]);
        self.fixups.push((patch, lbl));
    }
    fn jge_label(&mut self, lbl: usize) {
        self.emit(&[0x0f, 0x8d]);
        let patch = self.bytes.len();
        self.emit(&[0, 0, 0, 0]);
        self.fixups.push((patch, lbl));
    }
    fn call_label(&mut self, lbl: usize) {
        self.emit(&[0xe8]);
        let patch = self.bytes.len();
        self.emit(&[0, 0, 0, 0]);
        self.fixups.push((patch, lbl));
    }

    fn finish(mut self) -> Result<Vec<u8>, String> {
        for (patch, lbl) in self.fixups {
            let target = self.labels[lbl].ok_or_else(|| "unresolved label".to_string())?;
            let rel = (target as isize) - ((patch + 4) as isize);
            let rel32 =
                i32::try_from(rel).map_err(|_| "branch displacement overflow".to_string())?;
            self.bytes[patch..patch + 4].copy_from_slice(&rel32.to_le_bytes());
        }
        Ok(self.bytes)
    }
}

/// Wrap raw x86-64 machine code in a page-aligned static ELF64 `ET_EXEC` binary
/// (`PF_R | PF_X`, entry at `0x4000_1000`).
fn wrap_elf64(text: &[u8]) -> Vec<u8> {
    let total = ELF_CODE_OFFSET + text.len();
    let mut elf = vec![0u8; total];

    elf[0..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2; // ELFCLASS64
    elf[5] = 1; // ELFDATA2LSB
    elf[6] = 1; // EV_CURRENT
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    elf[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
    elf[24..32].copy_from_slice(&ELF_CODE_VADDR.to_le_bytes());
    elf[32..40].copy_from_slice(&64u64.to_le_bytes());
    elf[52..54].copy_from_slice(&64u16.to_le_bytes());
    elf[54..56].copy_from_slice(&56u16.to_le_bytes());
    elf[56..58].copy_from_slice(&1u16.to_le_bytes());

    let ph = 64usize;
    elf[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    elf[ph + 4..ph + 8].copy_from_slice(&5u32.to_le_bytes()); // PF_R | PF_X
    elf[ph + 8..ph + 16].copy_from_slice(&(ELF_CODE_OFFSET as u64).to_le_bytes());
    elf[ph + 16..ph + 24].copy_from_slice(&ELF_CODE_VADDR.to_le_bytes());
    elf[ph + 24..ph + 32].copy_from_slice(&ELF_CODE_VADDR.to_le_bytes());
    elf[ph + 32..ph + 40].copy_from_slice(&(text.len() as u64).to_le_bytes());
    elf[ph + 40..ph + 48].copy_from_slice(&(text.len() as u64).to_le_bytes());
    elf[ph + 48..ph + 56].copy_from_slice(&0x1000u64.to_le_bytes());

    elf[ELF_CODE_OFFSET..].copy_from_slice(text);
    elf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_constants_allocates_registers_and_emits_qianos_and_linux_elf64() {
        let bytecode = Bytecode::new(vec![Function {
            name: "main".to_string(),
            params: Vec::new(),
            locals: 2,
            code: vec![
                Instruction::Const(Value::Number(100)),
                Instruction::Const(Value::Number(200)),
                Instruction::Const(Value::Number(10)),
                Instruction::Mul,
                Instruction::Add,
                Instruction::Const(Value::Number(0)),
                Instruction::Add,
                Instruction::Store(0),
                Instruction::Load(0),
                Instruction::Store(1),
                Instruction::Load(1),
                Instruction::Print(1),
                Instruction::Halt,
            ],
        }]);
        let (q_elf, q_stats) = compile_program_to_elf64_for(&bytecode, ElfTarget::QianOs).unwrap();
        assert_eq!(&q_elf[0..4], b"\x7fELF");
        assert!(q_stats.folded_ops >= 3);
        assert_eq!(q_stats.regs_allocated, 2);
        assert_eq!(q_elf.len(), ELF_CODE_OFFSET + q_stats.text_bytes);

        let (l_elf, l_stats) = compile_program_to_elf64_for(&bytecode, ElfTarget::Linux).unwrap();
        assert_eq!(&l_elf[0..4], b"\x7fELF");
        assert_eq!(l_stats.regs_allocated, 2);
        // Linux ELF embeds standalone decimal stdout routine + syscall
        assert!(l_stats.text_bytes > q_stats.text_bytes);
        assert!(l_elf[ELF_CODE_OFFSET..]
            .windows(2)
            .any(|w| w == [0x0f, 0x05]));
    }
}
