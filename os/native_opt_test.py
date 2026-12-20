"""Verify R26 qian native --opt (SSA folding, DCE, block budget coalescing, Linear Scan RegAlloc) in QEMU with real RDTSC."""

import json
from pathlib import Path
import re
import stat
import subprocess

import fs_test
import net_boot_test


ROOT = Path(__file__).resolve().parents[1]

BENCH_QIAN = """
fn fib(n) {
  if n <= 1 { return n; }
  return fib(n - 1) + fib(n - 2);
}

let acc = 0;
let i = 0;
let limit = 100 + 200 * 10;
while i < limit {
  acc = acc + i + 0;
  i = i + 1;
}
print(acc + fib(14));
"""
EXPECTED_RESULT = sum(range(2100)) + 377  # 2203950 + 377 = 2204327

RUNNER_ASM = r"""
bits 64
default rel
global _start

section .text
_start:
    ; Measure unoptimized native ELF via RDTSC
    rdtsc
    shl rdx, 32
    or rax, rdx
    mov r12, rax

    mov eax, 7
    lea rdi, [rel path_unopt]
    mov rsi, path_unopt_len
    int 0x80
    test rax, rax
    js .fail
    mov rdi, rax
    mov eax, 8
    int 0x80
    test rax, rax
    jnz .fail

    rdtsc
    shl rdx, 32
    or rax, rdx
    sub rax, r12
    mov r13, rax                    ; unopt_cycles

    ; Measure SSA+RegAlloc optimized native ELF via RDTSC
    rdtsc
    shl rdx, 32
    or rax, rdx
    mov r12, rax

    mov eax, 7
    lea rdi, [rel path_opt]
    mov rsi, path_opt_len
    int 0x80
    test rax, rax
    js .fail
    mov rdi, rax
    mov eax, 8
    int 0x80
    test rax, rax
    jnz .fail

    rdtsc
    shl rdx, 32
    or rax, rdx
    sub rax, r12
    mov r14, rax                    ; opt_cycles

    ; Log both RDTSC measurements to serial
    lea rdi, [rel msg_unopt]
    mov rsi, msg_unopt_len
    mov eax, 51
    int 0x80
    mov rdi, r13
    call print_u64

    lea rdi, [rel msg_opt]
    mov rsi, msg_opt_len
    mov eax, 51
    int 0x80
    mov rdi, r14
    call print_u64

    lea rdi, [rel msg_nl]
    mov rsi, 1
    mov eax, 51
    int 0x80

    mov edi, 261
    mov eax, 2
    int 0x80
    xor edi, edi
    mov eax, 1
    int 0x80
    ud2

.fail:
    mov edi, 1
    mov eax, 1
    int 0x80
    ud2

print_u64:
    mov rax, rdi
    lea rcx, [rel num_buf + 23]
    mov byte [rcx], 0
    mov r8, 10
.loop:
    xor edx, edx
    div r8
    add dl, '0'
    dec rcx
    mov [rcx], dl
    test rax, rax
    jnz .loop
    mov rdi, rcx
    lea rsi, [rel num_buf + 23]
    sub rsi, rcx
    mov eax, 51
    int 0x80
    ret

section .data
path_unopt:     db "/bin/bench_unopt"
path_unopt_len: equ $ - path_unopt
path_opt:       db "/bin/bench_opt"
path_opt_len:   equ $ - path_opt
msg_unopt:      db "native-bench: unopt_tsc="
msg_unopt_len:  equ $ - msg_unopt
msg_opt:        db " opt_tsc="
msg_opt_len:    equ $ - msg_opt
msg_nl:         db 10

section .bss
alignb 16
num_buf: resb 24
"""


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = Path(target_dir) / "native-opt" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    cli = net_boot_test.build_cli()

    src = folder / "bench.qian"
    src.write_text(BENCH_QIAN, encoding="utf-8")

    # Sanity check expected output via Qian VM CLI
    vm_out = subprocess.run([str(cli), "run", str(src)], cwd=ROOT, capture_output=True, text=True, check=True)
    if vm_out.stdout.strip() != str(EXPECTED_RESULT):
        raise RuntimeError(f"VM output mismatch: {vm_out.stdout!r} != {EXPECTED_RESULT}")

    asm_unopt = folder / "bench_unopt.asm"
    asm_opt = folder / "bench_opt.asm"
    subprocess.run([str(cli), "native", str(src), "-o", str(asm_unopt), "--target", "qian-os-elf"], cwd=ROOT, check=True)
    subprocess.run([str(cli), "native", str(src), "-o", str(asm_opt), "--target", "qian-os-elf", "--opt"], cwd=ROOT, check=True)

    unopt_text = asm_unopt.read_text(encoding="utf-8")
    opt_text = asm_opt.read_text(encoding="utf-8")
    unopt_checks = unopt_text.count("sub r11,")
    opt_checks = opt_text.count("sub r11,")
    if opt_checks >= unopt_checks:
        raise RuntimeError(f"Expected --opt to coalesce budget checks ({opt_checks} vs {unopt_checks})")
    if "mov rax, 2100" not in opt_text or "rbx" not in opt_text:
        raise RuntimeError("Expected SSA constant folding (2100) and rbx register allocation in --opt output")

    elf_unopt = fs_test.link_program(linker, folder, "bench_unopt", asm_unopt)
    elf_opt = fs_test.link_program(linker, folder, "bench_opt", asm_opt)

    runner_src = folder / "runner.asm"
    runner_src.write_text(RUNNER_ASM, encoding="utf-8")
    runner_elf = fs_test.link_program(linker, folder, "runner", runner_src)

    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    archive = fs_test.write_entries(
        folder / "native-opt.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, runner_elf),
            ("bin/bench_unopt", exe_mode, elf_unopt),
            ("bin/bench_opt", exe_mode, elf_opt),
        ],
    )
    boot = folder / "native-opt.img"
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

        lines = wait_for(completed, process, "waiting for native --opt RDTSC benchmark", timeout=15)

    fs_lines = [l for l in lines if l.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=261 pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError("Native --opt test failed or leaked pages:\n" + "\n".join(lines[-25:]))

    # Verify both child processes exited with status=0 and exact RDTSC line is present
    if "process: exit pid=2 status=0" not in lines or "process: exit pid=3 status=0" not in lines:
        raise RuntimeError("Native benchmark child exited with non-zero status:\n" + "\n".join(lines[-20:]))

    bench_line = next((l for l in lines if l.startswith("native-bench: ")), "")
    bm = re.search(r"unopt_tsc=(\d+) opt_tsc=(\d+)", bench_line)
    if not bm:
        raise RuntimeError(f"Missing native-bench RDTSC line: {bench_line!r}")

    # Second quick boot running bench_opt directly as /bin/init so fs: complete verifies exact output=2204327!
    verify_archive = fs_test.write_entries(
        folder / "native-opt-verify.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, elf_opt),
        ],
    )
    verify_boot = folder / "native-opt-verify.img"
    verify_boot.write_bytes(image(verify_archive).read_bytes())
    with qemu_monitor(
        verify_boot,
        folder / "verify.log",
        folder / "verify.stderr.log",
    ) as (_, process, logs):
        def done_verify():
            vlines = logs().split("\n")[:-1]
            for line in vlines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault ")):
                    raise RuntimeError(line)
            return vlines if any(line.startswith("fs: complete ") for line in vlines) else None

        vlines = wait_for(done_verify, process, "verifying --opt exact integer output", timeout=15)

    vfs = [l for l in vlines if l.startswith("fs: ")]
    vb = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", vfs[0])
    vd = re.fullmatch(rf"fs: complete status=0 output={EXPECTED_RESULT} pages=(\d+)", vfs[1])
    if not vb or not vd or vb[1] != vd[1]:
        raise RuntimeError(f"Optimized ELF output mismatch (expected {EXPECTED_RESULT}):\n" + "\n".join(vlines[-15:]))

    unopt_tsc, opt_tsc = int(bm[1]), int(bm[2])
    speedup = round(unopt_tsc / max(opt_tsc, 1), 2)
    summary = {
        "expected_result": EXPECTED_RESULT,
        "unopt_asm_lines": len(unopt_text.splitlines()),
        "opt_asm_lines": len(opt_text.splitlines()),
        "unopt_budget_checks": unopt_checks,
        "opt_budget_checks": opt_checks,
        "unopt_elf_bytes": len(elf_unopt),
        "opt_elf_bytes": len(elf_opt),
        "unopt_tsc": unopt_tsc,
        "opt_tsc": opt_tsc,
        "speedup": speedup,
    }
    (folder / "bench.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")

    print(
        f"QEMU qian native --opt: result={EXPECTED_RESULT} parity verified, "
        f"budget_checks {unopt_checks}->{opt_checks}, elf {len(elf_unopt)}->{len(elf_opt)} B, "
        f"RDTSC unopt={unopt_tsc} opt={opt_tsc} ({speedup}x, pages={boot_m[1]}/{done_m[1]})"
    )
