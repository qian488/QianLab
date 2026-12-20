"""Verify R23 Buddy + Slab allocator lab and POSIX signals (SIGUSR1+sigreturn, SIGTERM, PS/2 Ctrl-C SIGINT)."""

from pathlib import Path
import re
import stat

import fs_test


BUDDY_SIGNAL_ASM = r"""
bits 64
default rel
global _start

section .text
_start:
    ; 1. Exercise Kernel Buddy + Slab allocator lab (syscall 74)
    mov eax, 74
    int 0x80
    test rax, rax
    js .fail_buddy
    mov r15, rax                    ; save splits*100 + coalesces

    ; 2. Register SIGUSR1 (10) handler + sigreturn trampoline (syscall 72)
    mov eax, 72
    mov edi, 10
    lea rsi, [rel sigusr1_handler]
    lea rdx, [rel sig_trampoline]
    int 0x80
    test rax, rax
    jnz .fail_sigaction

    ; 3. Fork child 1 (PID 2): catches SIGUSR1, proves register preservation across sigreturn, exits 42
    mov eax, 15
    int 0x80
    test rax, rax
    js .fail_fork
    jz .child_caught

    mov r12, rax                    ; child 1 PID
    ; Give child 1 a tick to enter its wait loop, then send SIGUSR1 (10)
    mov eax, 39
    int 0x80
    mov rbx, rax
.delay1:
    mov eax, 39
    int 0x80
    sub rax, rbx
    cmp rax, 2
    jb .delay1

    mov eax, 71                     ; SYS_KILL(pid, 10)
    mov rdi, r12
    mov esi, 10
    int 0x80
    test rax, rax
    jnz .fail_kill

    mov eax, 8                      ; wait(child1) -> expect 42
    mov rdi, r12
    int 0x80
    cmp rax, 42
    jne .fail_wait1

    ; 4. Fork child 2 (PID 3): default SIGTERM (15) -> expect status 128 + 15 = 143
    mov eax, 15
    int 0x80
    test rax, rax
    js .fail_fork
    jz .child_spin

    mov r13, rax
    mov eax, 71                     ; SYS_KILL(child2, 15)
    mov rdi, r13
    mov esi, 15
    int 0x80
    test rax, rax
    jnz .fail_kill

    mov eax, 8                      ; wait(child2) -> expect 143
    mov rdi, r13
    int 0x80
    cmp rax, 143
    jne .fail_wait2

    ; 5. Fork child 3 (PID 4): infinite loop interrupted by real PS/2 Ctrl-C -> expect 128 + 2 = 130
    mov eax, 15
    int 0x80
    test rax, rax
    js .fail_fork
    jz .child_ctrlc

    mov r14, rax
    ; Signal host via serial that child 3 is spinning and ready for Ctrl-C
    mov eax, 51
    lea rdi, [rel msg_ready]
    mov rsi, msg_ready_len
    int 0x80

    mov eax, 8                      ; wait(child3) -> expect 130 (SIGINT)
    mov rdi, r14
    int 0x80
    cmp rax, 130
    jne .fail_wait3

    ; Output Buddy splits*100 + coalesces and exit 0
    mov rdi, r15
    mov eax, 2
    int 0x80
    xor edi, edi
    mov eax, 1
    int 0x80
    ud2

.child_caught:
    ; Put sentinel value in rbx & r13 to prove sigreturn restores ALL GPRs untouched
    mov rbx, 0x1122334455667788
    mov r13, 0xCAFEBABEDEADBEEF
.wait_sig:
    cmp qword [rel caught_signo], 10
    jne .wait_sig
    mov rax, 0x1122334455667788
    cmp rbx, rax
    jne .fail_reg
    mov rax, 0xCAFEBABEDEADBEEF
    cmp r13, rax
    jne .fail_reg
    mov edi, 42
    mov eax, 1
    int 0x80
    ud2

.child_spin:
    jmp .child_spin

.child_ctrlc:
    jmp .child_ctrlc

.fail_buddy:     mov edi, 10
                 jmp .exit
.fail_sigaction: mov edi, 11
                 jmp .exit
.fail_fork:      mov edi, 12
                 jmp .exit
.fail_kill:      mov edi, 13
                 jmp .exit
.fail_wait1:     mov edi, 14
                 jmp .exit
.fail_wait2:     mov edi, 15
                 jmp .exit
.fail_wait3:     mov edi, 16
                 jmp .exit
.fail_reg:       mov edi, 17
.exit:
    mov eax, 1
    int 0x80
    ud2

sigusr1_handler:
    ; Clobber caller-saved & callee-saved registers to test full context save/restore!
    mov [rel caught_signo], rdi
    mov rbx, 0xDEAD
    mov r13, 0xBEEF
    ret

sig_trampoline:
    mov eax, 73                     ; SYS_SIGRETURN
    int 0x80
    ud2

section .data
msg_ready:     db "signal-test: awaiting-ctrl-c", 10
msg_ready_len: equ $ - msg_ready

section .bss
alignb 16
caught_signo: resq 1
"""


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = Path(target_dir) / "buddy-signal" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    src = folder / "buddy_signal.asm"
    src.write_text(BUDDY_SIGNAL_ASM, encoding="utf-8")
    elf = fs_test.link_program(linker, folder, "buddy_signal", src)

    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    archive = fs_test.write_entries(
        folder / "buddy-signal.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, elf),
        ],
    )
    boot = folder / "buddy-signal.img"
    boot.write_bytes(image(archive).read_bytes())

    with qemu_monitor(
        boot,
        folder / "serial.log",
        folder / "qemu.stderr.log",
    ) as (qmp, process, logs):
        def ready_for_ctrlc():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault ")):
                    raise RuntimeError(line)
            return True if any("signal-test: awaiting-ctrl-c" in l for l in lines) else None

        wait_for(ready_for_ctrlc, process, "waiting for signal-test Ctrl-C readiness", timeout=15)

        # Inject real PS/2 Left-Ctrl + C keypresses via QMP!
        qmp_command(qmp, "send-key", {
            "keys": [
                {"type": "qcode", "data": "ctrl"},
                {"type": "qcode", "data": "c"},
            ],
            "hold-time": 50,
        })

        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault ")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for buddy-signal completion", timeout=15)

    fs_lines = [l for l in lines if l.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=(\d+) pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[2]:
        raise RuntimeError("Buddy+Signal test failed or leaked pages:\n" + "\n".join(lines[-30:]))

    if not any("buddy: complete free_pages=256 order8=1 " in l and "slabs_reclaimed=2" in l for l in lines):
        raise RuntimeError("Buddy/Slab allocator did not coalesce back to order8=1 or reclaim 2 slabs")
    if not any("signal: deliver pid=2 signo=10 " in l for l in lines):
        raise RuntimeError("Missing SIGUSR1 delivery to PID 2")
    if not any("signal: return pid=2 " in l for l in lines):
        raise RuntimeError("Missing SYS_SIGRETURN resume for PID 2")
    if not any("signal: terminate pid=3 signo=15 status=143" in l for l in lines):
        raise RuntimeError("Missing default SIGTERM termination for PID 3")
    if not any("signal: ctrl-c target_pid=4 signo=2" in l for l in lines):
        raise RuntimeError("Missing PS/2 Ctrl-C SIGINT delivery to PID 4")
    if not any("signal: terminate pid=4 signo=2 status=130" in l for l in lines):
        raise RuntimeError("Missing SIGINT termination status 130 for PID 4")

    print(
        f"QEMU Buddy+Slab & POSIX Signals: Order0-8 split/coalesce + 256B Slab reclaim, "
        f"SIGUSR1+sigreturn GPR restore, SIGTERM (143), and PS/2 Ctrl-C SIGINT (130) verified "
        f"(pages={boot_m[1]}/{done_m[2]})"
    )
