"""Verify 2-CPU SMP off-RUNTIME-lock QianFS + VirtIO-Blk concurrent storage I/O."""

from pathlib import Path
import re
import stat

import fs_test


SECTOR = 512
SECTORS = 256

SMP_QFS_ASM = r"""
bits 64
default rel
global _start

section .text
_start:
%ifdef PHASE_SMP
    ; PID 1 (CPU 0): Mount and format QianFS on VirtIO-Blk
    mov eax, 57
    mov rdi, 1
    int 0x80
    test rax, rax
    jnz .fail_mount

    ; mkdir /smp
    mov eax, 58
    lea rdi, [rel path_smp]
    mov rsi, path_smp_len
    int 0x80
    test rax, rax
    jnz .fail_mkdir

    ; Write initial file so CPU 1 child can concurrently list/read while CPU 0 rewrites it
    mov eax, 59
    lea rdi, [rel path_log]
    mov rsi, path_log_len
    lea rdx, [rel payload]
    mov r10, 8
    int 0x80
    cmp rax, 8
    jne .fail_write

    ; Fork child (PID 2, independent address-space root, dispatched on CPU 1)
    mov eax, 15
    int 0x80
    test rax, rax
    js .fail_fork
    jz .child

    ; --- Parent (PID 1, CPU 0): 8 rounds of off-RUNTIME QianFS writes + readbacks ---
    mov r12, rax                    ; child pid
    mov byte [rel read_buf], 0      ; resolve COW before SYS_QFS_READ
    mov byte [rel payload], 'R'     ; resolve COW on payload buffer
    xor r13d, r13d                  ; round = 0..8
.parent_round:
    mov eax, r13d
    add al, '0'
    mov [rel payload + 7], al       ; "ROUND-00" .. "ROUND-07"

    mov eax, 59
    lea rdi, [rel path_log]
    mov rsi, path_log_len
    lea rdx, [rel payload]
    mov r10, 8
    int 0x80
    cmp rax, 8
    jne .fail_write

    mov eax, 60
    lea rdi, [rel path_log]
    mov rsi, path_log_len
    lea rdx, [rel read_buf]
    mov r10, 64
    int 0x80
    cmp rax, 8
    jne .fail_read

    ; Verify last byte matches current round digit
    mov al, [rel read_buf + 7]
    mov dl, r13b
    add dl, '0'
    cmp al, dl
    jne .fail_read

    inc r13d
    cmp r13d, 8
    jne .parent_round

    ; Wait for child (CPU 1) to exit cleanly with status 0
    mov eax, 8
    mov rdi, r12
    int 0x80
    test rax, rax
    jnz .fail_wait

    ; Final output 777 and exit 0
    mov edi, 777
    mov eax, 2
    int 0x80
    xor edi, edi
    mov eax, 1
    int 0x80
    ud2

.child:
    ; --- Child (PID 2, CPU 1): concurrent CPU compute + off-RUNTIME QianFS reads/lists ---
    mov byte [rel read_buf], 0      ; resolve COW before SYS_QFS_LIST / SYS_QFS_READ
    xor r14d, r14d                  ; 8 concurrent rounds
.child_round:
    ; Short CPU compute burst + local runtime query (syscall 37 field 0)
    mov ecx, 2000
.spin:
    dec ecx
    jnz .spin
    mov eax, 37
    xor edi, edi
    int 0x80

    ; Concurrent off-RUNTIME QianFS list /smp (serializes on QFS_STATE, not RUNTIME)
    mov eax, 62
    lea rdi, [rel path_smp]
    mov rsi, path_smp_len
    lea rdx, [rel read_buf]
    mov r10, 64
    int 0x80
    cmp rax, 8                      ; "log.dat\n"
    jne .fail_child

    ; Concurrent off-RUNTIME QianFS read /smp/log.dat
    mov eax, 60
    lea rdi, [rel path_log]
    mov rsi, path_log_len
    lea rdx, [rel read_buf]
    mov r10, 64
    int 0x80
    cmp rax, 8
    jne .fail_child

    ; Prefix must always be "ROUND-0" (atomic journaled write visibility)
    mov al, [rel read_buf]
    cmp al, 'R'
    jne .fail_child
    mov al, [rel read_buf + 6]
    cmp al, '0'
    jne .fail_child

    inc r14d
    cmp r14d, 8
    jne .child_round

    xor edi, edi
    mov eax, 1
    int 0x80
    ud2
%endif

%ifdef PHASE_VERIFY
    ; Cold reboot verification: mount clean (return 0) and confirm "ROUND-07" persisted
    mov eax, 57
    xor edi, edi
    int 0x80
    test rax, rax
    jnz .fail_mount

    mov eax, 60
    lea rdi, [rel path_log]
    mov rsi, path_log_len
    lea rdx, [rel read_buf]
    mov r10, 64
    int 0x80
    cmp rax, 8
    jne .fail_read

    xor ecx, ecx
    lea rsi, [rel read_buf]
    lea rdi, [rel expected_final]
.cmp_final:
    mov al, [rsi + rcx]
    cmp al, [rdi + rcx]
    jne .fail_read
    inc ecx
    cmp ecx, 8
    jne .cmp_final

    mov edi, 888
    mov eax, 2
    int 0x80
    xor edi, edi
    mov eax, 1
    int 0x80
    ud2
%endif

.fail_mount: mov edi, 10
             jmp .exit
.fail_mkdir: mov edi, 11
             jmp .exit
.fail_write: mov edi, 12
             jmp .exit
.fail_read:  mov edi, 13
             jmp .exit
.fail_fork:  mov edi, 14
             jmp .exit
.fail_wait:  mov edi, 15
             jmp .exit
.fail_child: mov edi, 16
.exit:
    mov eax, 1
    int 0x80
    ud2

section .data
path_smp:       db "/smp"
path_smp_len:   equ $ - path_smp
path_log:       db "/smp/log.dat"
path_log_len:   equ $ - path_log
payload:        db "ROUND-00"
expected_final: db "ROUND-07"

section .bss
align 4096
read_buf: resb 256
"""


def run_phase(image, linker, folder, src, vdisk, name, define, expected_out, cpus, qemu_monitor, wait_for):
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    elf = fs_test.link_program(linker, folder, name, src, (define,))
    entries = [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, elf),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
        ("etc/smp-stop-wait", regular, b"epoch"),
    ]
    archive = fs_test.write_entries(folder / f"{name}.cpio", entries)
    boot = folder / f"{name}.img"
    boot.write_bytes(image(archive).read_bytes())
    with qemu_monitor(
        boot,
        folder / f"{name}.log",
        folder / f"{name}.stderr.log",
        cpus=cpus,
        threaded_tcg=cpus > 1,
        virtio_drive=vdisk,
        persistent_data=True,
    ) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "smp-concurrent: error", "process: fault ")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("smp-concurrent: complete ") for line in lines) else None

        lines = wait_for(completed, process, f"waiting for SMP QianFS {name}")

    done_lines = [line for line in lines if line.startswith("smp-concurrent: complete ")]
    done_m = re.fullmatch(
        rf"smp-concurrent: complete cpus={cpus} pages-before=(\d+) pages-after=(\d+)",
        done_lines[-1],
    )
    if not done_m or done_m[1] != done_m[2]:
        raise RuntimeError(f"SMP QianFS {name} failed or leaked pages:\n" + "\n".join(done_lines))
    if "process: exit pid=1 status=0" not in lines:
        raise RuntimeError(f"SMP QianFS {name}: init did not exit with status 0\n" + "\n".join(lines[-20:]))
    return lines, done_m[1]


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = Path(target_dir) / "smp-qfs" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    src = folder / "smp_qfs.asm"
    src.write_text(SMP_QFS_ASM, encoding="utf-8")

    vdisk = folder / "smp-qfs-disk.img"
    vdisk.write_bytes(bytes(SECTORS * SECTOR))

    # Boot 1: 2-CPU concurrent SMP run with off-RUNTIME QianFS/VirtIO-Blk I/O on both CPUs
    lines1, pages1 = run_phase(
        image, linker, folder, src, vdisk, "smp-run", "PHASE_SMP", 777, 2, qemu_monitor, wait_for,
    )
    if "process: exit pid=2 status=0" not in lines1:
        raise RuntimeError("SMP QianFS smp-run: child pid=2 did not exit with status 0")
    cpu0_off_lock = sum(1 for l in lines1 if l.startswith("smp-concurrent: off-lock storage cpu=0 pid=1 "))
    cpu1_off_lock = sum(1 for l in lines1 if l.startswith("smp-concurrent: off-lock storage cpu=1 pid=2 "))
    if cpu0_off_lock < 16 or cpu1_off_lock < 16:
        raise RuntimeError(
            f"Expected off-RUNTIME storage syscalls on both CPUs (cpu0={cpu0_off_lock}, cpu1={cpu1_off_lock})"
        )

    # Boot 2: Cold reboot on 2 CPUs to verify final journaled state persisted cleanly
    _, pages2 = run_phase(
        image, linker, folder, src, vdisk, "smp-verify", "PHASE_VERIFY", 888, 2, qemu_monitor, wait_for,
    )

    print(
        f"QEMU SMP QianFS: 2-CPU off-RUNTIME storage verified "
        f"(cpu0={cpu0_off_lock} ops, cpu1={cpu1_off_lock} ops, cold-reboot persisted, "
        f"pages={pages1}/{pages2})"
    )
