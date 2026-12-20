//! `no_std` x86-64 direct machine-code assembler, basic-block constant folder,
//! and static ELF64 executable emitter for QianOS (zero NASM / zero linker).

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use qian_vm::{Bytecode, Function, Instruction, Value};

pub const ELF_CODE_VADDR: u64 = 0x4000_1000;
const ELF_CODE_OFFSET: usize = 0x1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileStats {
    pub folded_ops: usize,
    pub text_bytes: usize,
    pub elf_bytes: usize,
    pub functions: usize,
}

/// Optimize a Qian `Bytecode` (basic-block constant folding & algebraic identities) and emit
/// a self-contained static x86-64 ELF64 executable targeting QianOS `int 0x80` ABI.
pub fn compile_program_to_elf64(bytecode: &Bytecode) -> Result<(Vec<u8>, CompileStats), String> {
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

    // Map function names -> label IDs
    let mut fn_labels: BTreeMap<String, usize> = BTreeMap::new();
    let entry_label = asm.new_label();
    let trap_label = asm.new_label();
    fn_labels.insert(entry_fn.name.clone(), entry_label);
    for (f, _) in &non_entry {
        let lbl = asm.new_label();
        fn_labels.insert(f.name.clone(), lbl);
    }

    // Entry point at offset 0 of .text (ELF_CODE_VADDR)
    asm.bind_label(entry_label);
    emit_function(
        &mut asm,
        entry_fn,
        &entry_code,
        true,
        &fn_labels,
        trap_label,
    )?;

    // User functions
    for (f, code) in &non_entry {
        let lbl = fn_labels[&f.name];
        asm.bind_label(lbl);
        emit_function(&mut asm, f, code, false, &fn_labels, trap_label)?;
    }

    // Shared runtime trap handler: SYS_EXIT(4)
    asm.bind_label(trap_label);
    asm.mov_edi_imm32(4);
    asm.mov_eax_imm32(1);
    asm.int80();

    let text = asm.finish()?;
    let elf = wrap_elf64(&text);
    let stats = CompileStats {
        folded_ops,
        text_bytes: text.len(),
        elf_bytes: elf.len(),
        functions: bytecode.functions.len(),
    };
    Ok((elf, stats))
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

        // Check algebraic identity & binary constant fold within the current basic block.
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

    // Remap all Jump / JumpIfFalse targets through ip_map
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

fn emit_function(
    asm: &mut X64Emitter,
    func: &Function,
    code: &[Instruction],
    is_entry: bool,
    fn_labels: &BTreeMap<String, usize>,
    trap_label: usize,
) -> Result<(), String> {
    let locals = func.locals.max(func.params.len());
    let frame_bytes = (locals * 8).div_ceil(16) * 16;

    // Prologue
    asm.push_rbp();
    asm.mov_rbp_rsp();
    if frame_bytes > 0 {
        asm.sub_rsp_imm32(frame_bytes as u32);
    }

    // Copy stack parameters into local slots 0..params.len()
    // Caller pushed arg0, arg1, ..., arg_{k-1}; after `call` + `push rbp`,
    // arg_{i} is at [rbp + 16 + 8 * (params - 1 - i)].
    let param_count = func.params.len();
    for i in 0..param_count {
        let src_off = 16 + 8 * (param_count - 1 - i);
        let dst_off = -(((i + 1) * 8) as i32);
        asm.mov_rax_rbp_disp(src_off as i32);
        asm.mov_rbp_disp_rax(dst_off);
    }

    // Create a label for every bytecode IP (+ end sentinel)
    let mut ip_labels = Vec::with_capacity(code.len() + 1);
    for _ in 0..=code.len() {
        ip_labels.push(asm.new_label());
    }

    for (ip, ins) in code.iter().enumerate() {
        asm.bind_label(ip_labels[ip]);
        match ins {
            Instruction::Const(Value::Number(v)) => {
                asm.movabs_rax(*v as u64);
                asm.push_rax();
            }
            Instruction::Const(Value::Bool(b)) => {
                asm.movabs_rax(u64::from(*b));
                asm.push_rax();
            }
            Instruction::Const(Value::Null) => {
                asm.xor_eax_eax();
                asm.push_rax();
            }
            Instruction::Load(slot) => {
                let off = -(((*slot + 1) * 8) as i32);
                asm.mov_rax_rbp_disp(off);
                asm.push_rax();
            }
            Instruction::Store(slot) => {
                let off = -(((*slot + 1) * 8) as i32);
                asm.pop_rax();
                asm.mov_rbp_disp_rax(off);
            }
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
                asm.setcc_al(0x94); // sete
                asm.movzx_rax_al();
                asm.push_rax();
            }
            Instruction::Eq => emit_cmp(asm, 0x94),
            Instruction::Ne => emit_cmp(asm, 0x95),
            Instruction::Lt => emit_cmp(asm, 0x9c),
            Instruction::Le => emit_cmp(asm, 0x9e),
            Instruction::Gt => emit_cmp(asm, 0x9f),
            Instruction::Ge => emit_cmp(asm, 0x9d),
            Instruction::Jump(target) => {
                let lbl = *ip_labels
                    .get(*target)
                    .ok_or_else(|| "jump target out of bounds".to_string())?;
                asm.jmp_label(lbl);
            }
            Instruction::JumpIfFalse(target) => {
                let lbl = *ip_labels
                    .get(*target)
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
                asm.mov_eax_imm32(2); // SYS_SET_OUTPUT
                asm.int80();
            }
            Instruction::Return => {
                asm.pop_rax();
                if is_entry {
                    asm.xor_edi_edi();
                    asm.mov_eax_imm32(1); // SYS_EXIT(0)
                    asm.int80();
                } else {
                    asm.mov_rsp_rbp();
                    asm.pop_rbp();
                    asm.ret();
                }
            }
            Instruction::Halt => {
                asm.xor_edi_edi();
                asm.mov_eax_imm32(1); // SYS_EXIT(0)
                asm.int80();
            }
            other => {
                return Err(alloc::format!(
                    "unsupported instruction in native x86-64 backend: {other:?}"
                ));
            }
        }
    }

    asm.bind_label(ip_labels[code.len()]);
    if is_entry {
        asm.xor_edi_edi();
        asm.mov_eax_imm32(1);
        asm.int80();
    } else {
        asm.xor_eax_eax();
        asm.mov_rsp_rbp();
        asm.pop_rbp();
        asm.ret();
    }
    Ok(())
}

fn emit_cmp(asm: &mut X64Emitter, cc: u8) {
    asm.pop_rcx();
    asm.pop_rax();
    asm.cmp_rax_rcx();
    asm.setcc_al(cc);
    asm.movzx_rax_al();
    asm.push_rax();
}

/// Minimal direct x86-64 machine-code emitter with rel32 label fixups.
struct X64Emitter {
    bytes: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, usize)>, // (patch_offset, label_id)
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
    fn ret(&mut self) {
        self.emit(&[0xc3]);
    }
    fn int80(&mut self) {
        self.emit(&[0xcd, 0x80]);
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
    fn movabs_rax(&mut self, val: u64) {
        self.emit(&[0x48, 0xb8]);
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
/// compliant with QianOS's `os/src/elf.rs` loader (`PF_R | PF_X`, entry at `0x4000_1000`).
fn wrap_elf64(text: &[u8]) -> Vec<u8> {
    let total = ELF_CODE_OFFSET + text.len();
    let mut elf = vec![0u8; total];

    // ELF64 Header (64 bytes)
    elf[0..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2; // ELFCLASS64
    elf[5] = 1; // ELFDATA2LSB
    elf[6] = 1; // EV_CURRENT
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    elf[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
    elf[24..32].copy_from_slice(&ELF_CODE_VADDR.to_le_bytes()); // e_entry
    elf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    elf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    elf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    elf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum

    // Program Header 0: PT_LOAD (RX) at offset 0x1000 -> vaddr 0x4000_1000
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
    fn folds_constants_and_emits_valid_elf64_binary() {
        let bytecode = Bytecode::new(vec![Function {
            name: "main".to_string(),
            params: Vec::new(),
            locals: 1,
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
                Instruction::Print(1),
                Instruction::Halt,
            ],
        }]);
        let (elf, stats) = compile_program_to_elf64(&bytecode).unwrap();
        assert_eq!(&elf[0..4], b"\x7fELF");
        assert_eq!(u16::from_le_bytes([elf[16], elf[17]]), 2); // ET_EXEC
        assert_eq!(u16::from_le_bytes([elf[18], elf[19]]), 62); // EM_X86_64
        assert_eq!(
            u64::from_le_bytes(elf[24..32].try_into().unwrap()),
            ELF_CODE_VADDR
        );
        assert!(stats.folded_ops >= 3);
        assert!(stats.text_bytes > 0);
        assert_eq!(elf.len(), ELF_CODE_OFFSET + stats.text_bytes);
    }
}
