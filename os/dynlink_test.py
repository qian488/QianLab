"""Verify R25 ELF64 dynamic linker: ET_DYN libqian.so, DT_RELA/GOT relocation, and shared RX code frames."""

from pathlib import Path
import re
import stat
import subprocess

import fs_test


LIBQIAN_ASM = r"""
bits 64
default rel
global qian_calc:function
global qian_set_factor:function

section .text
; i64 qian_calc(i64 a, i64 b) -> a * (*factor_ptr) + b
; Uses an R_X86_64_RELATIVE-relocated pointer in .data to prove dynamic relocation!
qian_calc:
    mov rax, [rel factor_ptr]       ; relocated pointer -> &factor_val
    mov rcx, [rax]                  ; load private per-process factor_val
    imul rdi, rcx
    lea rax, [rdi + rsi]
    ret

; void qian_set_factor(i64 new_factor)
qian_set_factor:
    mov rax, [rel factor_ptr]
    mov [rax], rdi
    ret

section .data
align 8
factor_val: dq 10
factor_ptr: dq factor_val           ; emits real R_X86_64_RELATIVE relocation in .rela.dyn!
"""

CLIENT_ASM = r"""
bits 64
default rel
global _start

section .text
_start:
    ; dlopen("/lib/libqian.so", 0x50000000) -> syscall 78
    mov eax, 78
    lea rdi, [rel lib_path]
    mov rsi, lib_path_len
    mov rdx, 0x50000000
    int 0x80
    cmp rax, 0x50000000
    jne .fail_dlopen

    ; dlsym(0x50000000, "qian_calc") -> syscall 79
    mov eax, 79
    mov rdi, 0x50000000
    lea rsi, [rel sym_calc]
    mov rdx, sym_calc_len
    int 0x80
    test rax, rax
    js .fail_dlsym
    mov r12, rax

    ; dlsym(0x50000000, "qian_set_factor") -> syscall 79
    mov eax, 79
    mov rdi, 0x50000000
    lea rsi, [rel sym_set]
    mov rdx, sym_set_len
    int 0x80
    test rax, rax
    js .fail_dlsym
    mov r13, rax

%ifdef ROLE_INIT
    ; Call qian_calc(3, 7) with default factor=10 -> expect 37
    mov rdi, 3
    mov rsi, 7
    call r12
    cmp rax, 37
    jne .fail_val

    ; Mutate PID 1's private .data factor to 100 -> qian_calc(3, 7) == 307
    mov rdi, 100
    call r13
    mov rdi, 3
    mov rsi, 7
    call r12
    cmp rax, 307
    jne .fail_val

    ; Spawn independent /bin/peer (brand-new CR3, NOT forked!) which also dlopens libqian.so!
    mov eax, 7
    lea rdi, [rel peer_path]
    mov rsi, peer_path_len
    int 0x80
    test rax, rax
    js .fail_spawn
    mov r14, rax

    mov eax, 8                      ; wait(peer) -> expect 45 (proves peer's .data is isolated!)
    mov rdi, r14
    int 0x80
    cmp rax, 45
    jne .fail_wait

    ; Confirm PID 1's own factor is STILL 100 after peer ran
    mov rdi, 3
    mov rsi, 7
    call r12
    cmp rax, 307
    jne .fail_val

    mov edi, 307
    mov eax, 2
    int 0x80
    xor edi, edi
    mov eax, 1
    int 0x80
    ud2
%else
    ; Peer process (independent CR3): call qian_calc(4, 5) with private default factor=10 -> 45
    mov rdi, 4
    mov rsi, 5
    call r12
    mov rdi, rax                    ; exit with status=45
    mov eax, 1
    int 0x80
    ud2
%endif

.fail_dlopen: mov edi, 10
              jmp .exit
.fail_dlsym:  mov edi, 11
              jmp .exit
.fail_val:    mov edi, 12
              jmp .exit
.fail_spawn:  mov edi, 13
              jmp .exit
.fail_wait:   mov edi, 14
.exit:
    mov eax, 1
    int 0x80
    ud2

section .data
lib_path:      db "/lib/libqian.so"
lib_path_len:  equ $ - lib_path
sym_calc:      db "qian_calc"
sym_calc_len:  equ $ - sym_calc
sym_set:       db "qian_set_factor"
sym_set_len:   equ $ - sym_set
peer_path:     db "/bin/peer"
peer_path_len: equ $ - peer_path
"""


def build_shared_lib(linker, folder):
    asm = folder / "libqian.asm"
    obj = folder / "libqian.o"
    so = folder / "libqian.so"
    asm.write_text(LIBQIAN_ASM, encoding="utf-8")
    subprocess.run(["nasm", "-f", "elf64", "-o", str(obj), str(asm)], check=True)
    subprocess.run(
        [str(linker), "-flavor", "gnu", "-shared", "-z", "max-page-size=4096", "-o", str(so), str(obj)],
        check=True,
    )
    return so.read_bytes()


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = Path(target_dir) / "dynlink" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)

    so_bytes = build_shared_lib(linker, folder)
    client_src = folder / "client.asm"
    client_src.write_text(CLIENT_ASM, encoding="utf-8")
    init_elf = fs_test.link_program(linker, folder, "init", client_src, ("ROLE_INIT",))
    peer_elf = fs_test.link_program(linker, folder, "peer", client_src)

    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    archive = fs_test.write_entries(
        folder / "dynlink.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, init_elf),
            ("bin/peer", exe_mode, peer_elf),
            ("lib", dir_mode, b""),
            ("lib/libqian.so", exe_mode, so_bytes),
        ],
    )
    boot = folder / "dynlink.img"
    boot.write_bytes(image(archive).read_bytes())

    with qemu_monitor(
        boot,
        folder / "serial.log",
        folder / "qemu.stderr.log",
    ) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault ")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for ELF dynlink completion", timeout=15)

    fs_lines = [l for l in lines if l.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=307 pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError("Dynlink test failed or leaked pages:\n" + "\n".join(lines[-25:]))

    p1_frames = re.findall(r"dynlink: map-rx pid=1 .* frame=(0x[0-9a-f]+) shared=0", "\n".join(lines))
    p2_shared = re.findall(r"dynlink: map-rx pid=2 .* frame=(0x[0-9a-f]+) shared=1", "\n".join(lines))
    relocs = re.findall(r"dynlink: relocate pid=(\d+) .* relas=(\d+)", "\n".join(lines))

    if not p1_frames or not p2_shared or set(p1_frames) != set(p2_shared):
        raise RuntimeError(f"Expected PID 2 to share exact physical RX code frames with PID 1: p1={p1_frames}, p2={p2_shared}")
    if len(relocs) < 2 or any(int(c) == 0 for _, c in relocs):
        raise RuntimeError(f"Expected >=1 DT_RELA relocation in both processes: {relocs}")

    print(
        f"QEMU ELF64 Dynamic Linker: libqian.so ({len(so_bytes)} B) shared {len(p2_shared)} RX code frame(s) "
        f"({p2_shared[0]}) across PID 1 & PID 2, applied DT_RELA relocations, isolated .data "
        f"(pages={boot_m[1]}/{done_m[1]})"
    )
