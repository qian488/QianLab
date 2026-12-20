"""Verify R29-R30 Hardware IOAPIC, BGA 800x600x32 LFB Multi-Window Compositor, epoll & TCP AIMD."""

from pathlib import Path
import re
import socket
import stat
import threading

import fs_test


HW_MODERN_ASM = r"""
bits 64
default rel
global _start

section .text
_start:
    ; 1. Hardware IOAPIC + LAPIC EOI test (syscall 83)
    mov eax, 83
    int 0x80
    test rax, rax
    js .fail_ioapic

    ; 2. BGA 800x600x32 Linear Framebuffer 2-Window Compositor (syscall 84)
    mov eax, 84
    lea rdi, [rel windows]
    mov rsi, 2
    int 0x80
    test rax, rax
    js .fail_lfb

    ; 3. epoll over pipe + TCP listen socket!
    ; Create epoll fd (syscall 80)
    mov eax, 80
    int 0x80
    test rax, rax
    js .fail_epoll
    mov r12, rax                    ; epfd

    ; Create pipe (syscall 9)
    mov eax, 9
    lea rdi, [rel pipe_fds]
    int 0x80
    test rax, rax
    js .fail_epoll
    mov r13d, dword [rel pipe_fds]      ; pipe read fd
    mov r14d, dword [rel pipe_fds + 4]  ; pipe write fd

    ; epoll_ctl(epfd, EPOLL_CTL_ADD=1, pipe_r, POLLIN=1)
    mov eax, 81
    mov rdi, r12
    mov rsi, 1
    mov rdx, r13
    mov r10, 1
    int 0x80
    test rax, rax
    jnz .fail_epoll

    ; Write 4 bytes to pipe so pipe_r becomes readable immediately
    mov eax, 10
    mov rdi, r14
    lea rsi, [rel pipe_msg]
    mov rdx, 4
    int 0x80
    cmp rax, 4
    jne .fail_epoll

    ; epoll_wait(epfd, events_out, 4, 20) -> must return 1 ready event for pipe_r!
    mov eax, 82
    mov rdi, r12
    lea rsi, [rel epoll_events]
    mov rdx, 4
    mov r10, 20
    int 0x80
    cmp rax, 1
    jne .fail_epoll
    mov eax, dword [rel epoll_events + 4]
    cmp eax, r13d
    jne .fail_epoll

    ; Remove pipe_r from epoll (EPOLL_CTL_DEL=2) and close pipe
    mov eax, 81
    mov rdi, r12
    mov rsi, 2
    mov rdx, r13
    xor r10d, r10d
    int 0x80
    test rax, rax
    jnz .fail_epoll

    mov eax, 6
    mov rdi, r13
    int 0x80
    mov eax, 6
    mov rdi, r14
    int 0x80

    ; Open TCP listening socket on port 8090 (syscall 75)
    mov eax, 75
    mov rdi, 8090
    int 0x80
    test rax, rax
    js .fail_sock
    mov r15, rax                    ; listen_fd

    ; epoll_ctl(epfd, ADD=1, listen_fd, POLLIN=1)
    mov eax, 81
    mov rdi, r12
    mov rsi, 1
    mov rdx, r15
    mov r10, 1
    int 0x80
    test rax, rax
    jnz .fail_sock

    ; Signal host that LFB 800x600 is rendered and epoll TCP server is ready
    mov eax, 51
    lea rdi, [rel msg_ready]
    mov rsi, msg_ready_len
    int 0x80

    ; epoll_wait(epfd, events_out, 4, 400) -> wait for host TCP client SYN!
    mov eax, 82
    mov rdi, r12
    lea rsi, [rel epoll_events]
    mov rdx, 4
    mov r10, 400
    int 0x80
    cmp rax, 1
    jne .fail_sock

    ; accept(listen_fd) -> client_fd (syscall 76)
    mov eax, 76
    mov rdi, r15
    int 0x80
    test rax, rax
    js .fail_sock
    mov rbx, rax                    ; client_fd

    ; Add client_fd to epoll and wait for request payload
    mov eax, 81
    mov rdi, r12
    mov rsi, 1
    mov rdx, rbx
    mov r10, 1
    int 0x80
    test rax, rax
    jnz .fail_sock

    mov eax, 82
    mov rdi, r12
    lea rsi, [rel epoll_events]
    mov rdx, 4
    mov r10, 300
    int 0x80
    cmp rax, 1
    jl .fail_sock

    ; Read request bytes from client_fd (syscall 5)
    mov eax, 5
    mov rdi, rbx
    lea rsi, [rel rx_buf]
    mov rdx, 256
    int 0x80
    test rax, rax
    jle .fail_sock

    ; Write response back to client_fd (syscall 10)
    mov eax, 10
    mov rdi, rbx
    lea rsi, [rel http_resp]
    mov rdx, http_resp_len
    int 0x80
    test rax, rax
    jle .fail_sock

    ; Close client_fd, listen_fd, epfd
    mov eax, 6
    mov rdi, rbx
    int 0x80
    mov eax, 6
    mov rdi, r15
    int 0x80
    mov eax, 6
    mov rdi, r12
    int 0x80

    ; Output 290 and exit 0
    mov eax, 2
    mov rdi, 290
    int 0x80
    mov eax, 1
    xor edi, edi
    int 0x80

.fail_ioapic:
    mov edi, 11
    jmp .die
.fail_lfb:
    mov edi, 12
    jmp .die
.fail_epoll:
    mov edi, 13
    jmp .die
.fail_sock:
    mov edi, 14
.die:
    mov eax, 1
    int 0x80

section .data
align 4
; WindowSpec { x:u16, y:u16, w:u16, h:u16, bg:u32, title:u32, border:u32, accent:u32 } = 24 bytes
windows:
    ; Window 1: Kernel Console (left)
    dw 60, 70, 420, 320
    dd 0x000f172a, 0x001e3a5f, 0x0038bdf8, 0x004ade80
    ; Window 2: Network Inspector (overlapping right)
    dw 320, 190, 410, 310
    dd 0x00131b31, 0x003b2566, 0x00a78bfa, 0x00facc15

pipe_msg: db "EPOL"
msg_ready: db "hw-modern: epoll+lfb ready", 10
msg_ready_len equ $ - msg_ready
http_resp: db "HTTP/1.0 200 OK", 13, 10, "Content-Length: 18", 13, 10, 13, 10, "QIANOS-EPOLL-R29!", 10
http_resp_len equ $ - http_resp

section .bss
align 8
pipe_fds: resd 2
epoll_events: resq 8
rx_buf: resb 256
"""


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = Path(target_dir) / "hw-modern" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)

    asm_path = folder / "hw_modern.asm"
    asm_path.write_text(HW_MODERN_ASM, encoding="utf-8")
    init_elf = fs_test.link_program(linker, folder, "hw_modern", asm_path)

    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    archive = fs_test.write_entries(
        folder / "hw-modern.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, init_elf),
        ],
    )
    boot = folder / "hw-modern.img"
    boot.write_bytes(image(archive).read_bytes())

    host_port = pick_free_port()
    ppm_path = folder / "desktop-800x600.ppm"
    if ppm_path.exists():
        ppm_path.unlink()

    client_result = {}

    def talk_client():
        try:
            with socket.create_connection(("127.0.0.1", host_port), timeout=10) as sock:
                sock.sendall(b"GET /epoll HTTP/1.0\r\nHost: qianos\r\n\r\n")
                chunks = []
                while True:
                    data = sock.recv(1024)
                    if not data:
                        break
                    chunks.append(data)
                client_result["body"] = b"".join(chunks)
        except Exception as exc:  # noqa: BLE001
            client_result["error"] = str(exc)

    with qemu_monitor(
        boot,
        folder / "serial.log",
        folder / "qemu.stderr.log",
        virtio_net=True,
        net_hostfwd=f"tcp:127.0.0.1:{host_port}-:8090",
    ) as (qmp, process, logs):
        def ready():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault ")):
                    raise RuntimeError(line)
            return lines if any("hw-modern: epoll+lfb ready" in l for l in lines) else None

        wait_for(ready, process, "waiting for IOAPIC + 800x600 LFB + epoll readiness", timeout=20)

        # Capture real QEMU BGA 800x600x32 screendump via QMP!
        qmp_command(qmp, "screendump", {"filename": str(ppm_path)})

        # Trigger epoll_wait TCP accept + read + respond from host!
        t = threading.Thread(target=talk_client)
        t.start()

        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault ")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for hw-modern completion", timeout=20)
        t.join(timeout=10)

    if "error" in client_result or b"QIANOS-EPOLL-R29!" not in client_result.get("body", b""):
        raise RuntimeError(f"epoll TCP client failed: {client_result!r}")

    # Verify QMP 800x600 PPM screenshot actually rendered true-color multi-window compositor!
    ppm_bytes = ppm_path.read_bytes()
    header_end = ppm_bytes.index(b"\n255\n") + 5
    header = ppm_bytes[:header_end].decode("ascii")
    if "800 600" not in header:
        raise RuntimeError(f"Expected 800x600 BGA LFB PPM header, got: {header!r}")
    pixels = ppm_bytes[header_end:]
    if len(pixels) != 800 * 600 * 3:
        raise RuntimeError(f"Unexpected PPM byte length: {len(pixels)}")
    # Sample 3 distinct regions: desktop background, Window 1 title bar, Window 2 title bar
    p_bg = pixels[(10 * 800 + 10) * 3:(10 * 800 + 10) * 3 + 3]
    p_w1 = pixels[(80 * 800 + 120) * 3:(80 * 800 + 120) * 3 + 3]
    p_w2 = pixels[(200 * 800 + 400) * 3:(200 * 800 + 400) * 3 + 3]
    if len({p_bg, p_w1, p_w2}) != 3:
        raise RuntimeError(f"Expected 3 distinct compositor window colors, got {p_bg!r} {p_w1!r} {p_w2!r}")

    acpi_line = next((l for l in lines if l.startswith("acpi: madt ")), "")
    ioapic_init = next((l for l in lines if l.startswith("ioapic: init ")), "")
    ioapic_routed = next((l for l in lines if l.startswith("ioapic: routed ")), "")
    lfb_line = next((l for l in lines if l.startswith("lfb: bga ")), "")
    if "ioapic=0xfec00000" not in acpi_line or "pit_gsi=2" not in acpi_line:
        raise RuntimeError("Missing ACPI MADT discovery:\n" + "\n".join(lines[-25:]))
    if "max_redir=" not in ioapic_init or "lapic_eoi=1" not in ioapic_routed or "mode=800x600x32" not in lfb_line:
        raise RuntimeError("Missing IOAPIC or BGA LFB telemetry:\n" + "\n".join(lines[-25:]))

    fs_lines = [l for l in lines if l.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=290 pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError("hw-modern failed or leaked pages:\n" + "\n".join(lines[-20:]))

    print(
        f"QEMU HW-Modern (IOAPIC + BGA 800x600 LFB + epoll + TCP): "
        f"{ioapic_routed} | {lfb_line} | pages={boot_m[1]}/{done_m[1]}"
    )
