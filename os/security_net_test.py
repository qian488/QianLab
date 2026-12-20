"""Verify R34 ASLR (randomized dlopen), rlimit (RLIMIT_AS & RLIMIT_CPU SIGXCPU), RFC 1035 DNS, and Windowed TCP."""

from pathlib import Path
import re
import socket
import stat
import threading

import dynlink_test
import fs_test


SECURITY_NET_ASM = r"""
bits 64
default rel
global _start

section .text
_start:
    ; 1. Hardware PRNG entropy (SYS_GETRANDOM = 85)
    mov eax, 85
    mov rdi, 1
    int 0x80
    mov r12, rax
    mov eax, 85
    mov rdi, 2
    int 0x80
    cmp rax, r12
    je .fail_rng

    ; 2. ASLR dlopen("/lib/libqian.so", base=0) twice -> must yield two distinct randomized bases!
    mov eax, 78
    lea rdi, [rel lib_path]
    mov rsi, lib_path_len
    xor edx, edx                    ; base = 0 triggers ASLR!
    int 0x80
    cmp rax, 0x50000000
    jb .fail_aslr
    cmp rax, 0x5f000000
    jae .fail_aslr
    mov r13, rax                    ; base1

    mov eax, 78
    lea rdi, [rel lib_path]
    mov rsi, lib_path_len
    xor edx, edx                    ; base = 0 triggers ASLR again!
    int 0x80
    cmp rax, 0x50000000
    jb .fail_aslr
    cmp rax, 0x5f000000
    jae .fail_aslr
    cmp rax, r13
    je .fail_aslr                   ; must be distinct randomized base!
    mov r14, rax                    ; base2

    ; Call relocated qian_calc(6, 7) from ASLR-randomized base1 -> 6*10 + 7 = 67
    mov eax, 79
    mov rdi, r13
    lea rsi, [rel sym_calc]
    mov rdx, sym_calc_len
    int 0x80
    test rax, rax
    js .fail_aslr
    mov rdi, 6
    mov rsi, 7
    call rax
    cmp rax, 67
    jne .fail_aslr

    ; 3. RLIMIT_AS: cap anonymous mapping to 2 pages -> 4-page mmap must fail with -12 (ENOMEM)
    mov eax, 86
    xor edi, edi                    ; resource 0 = RLIMIT_AS_PAGES
    mov rsi, 2
    int 0x80
    test rax, rax
    jnz .fail_rlimit

    ; Try 4-page anonymous mmap (syscall 13: addr, len, prot, flags) -> expect -12 (ENOMEM)
    mov eax, 13
    mov rdi, 0x62000000
    mov rsi, 16384                  ; 4 pages > limit 2
    mov rdx, 3                      ; RW
    xor r10d, r10d
    int 0x80
    cmp rax, -12
    jne .fail_rlimit

    ; 1-page anonymous mmap must succeed and be unmapped cleanly
    mov eax, 13
    mov rdi, 0x62000000
    mov rsi, 4096                   ; 1 page <= limit 2
    mov rdx, 3
    xor r10d, r10d
    int 0x80
    cmp rax, 0x62000000
    jne .fail_rlimit
    mov eax, 14                     ; munmap
    mov rdi, 0x62000000
    mov rsi, 4096
    int 0x80
    test rax, rax
    jnz .fail_rlimit

    ; 4. RLIMIT_CPU: fork a CPU-hog child capped at 4 ticks -> must be killed with SIGXCPU (152)
    mov eax, 15                     ; fork
    int 0x80
    test rax, rax
    js .fail_cpu
    jnz .parent_wait_cpu

    ; Child: set RLIMIT_CPU = 4 ticks and spin forever
    mov eax, 86
    mov edi, 1                      ; resource 1 = RLIMIT_CPU_TICKS
    mov rsi, 4
    int 0x80
.spin:
    pause
    jmp .spin

.parent_wait_cpu:
    mov rdi, rax
    mov eax, 8                      ; wait(child_pid)
    int 0x80
    cmp rax, 152                    ; 128 + SIGXCPU(24)
    jne .fail_cpu

    ; 5. RFC 1035 DNS lookup via SYS_NET_DNS (87): query "qianos.lab" from gateway 10.0.2.2:<DNS_PORT>
    mov eax, 87
    mov edi, 0x0a000202             ; 10.0.2.2
    mov esi, __DNS_PORT__
    lea rdx, [rel dns_name]
    mov r10, dns_name_len
    int 0x80
    cmp rax, 0x0a000263             ; expected 10.0.2.99
    jne .fail_dns

    ; 6. Windowed multi-segment TCP server response (>4.5 KiB = 4 MSS frames, in_flight=2+)
    mov eax, 51
    lea rdi, [rel msg_ready]
    mov rsi, msg_ready_len
    int 0x80

    mov byte [rel req_buf], 0       ; resolve post-fork COW on req_buf before off-lock syscall 69
    mov eax, 69                     ; SYS_NET_TCP_ACCEPT(port=8091, buf, timeout=400)
    mov edi, 8091
    lea rsi, [rel req_buf]
    mov rdx, 512
    mov r10, 400
    int 0x80
    test rax, rax
    jle .fail_tcp

    ; Build 4,600 B HTTP/1.0 response in resp_buf (header + 4500 'W' bytes -> 4 MSS chunks)
    lea rdi, [rel resp_buf]
    lea rsi, [rel resp_hdr]
    mov rcx, resp_hdr_len
    rep movsb
    mov al, 'W'
    mov rcx, 4500
    rep stosb

    mov eax, 70                     ; SYS_NET_TCP_RESPOND
    lea rdi, [rel resp_buf]
    mov rsi, resp_hdr_len + 4500
    int 0x80
    cmp rax, resp_hdr_len + 4500
    jne .fail_tcp

    ; Success! Output 340 and exit 0
    mov eax, 2
    mov rdi, 340
    int 0x80
    mov eax, 1
    xor edi, edi
    int 0x80

.fail_rng:
    mov edi, 21
    jmp .die
.fail_aslr:
    mov edi, 22
    jmp .die
.fail_rlimit:
    mov edi, 23
    jmp .die
.fail_cpu:
    mov edi, 24
    jmp .die
.fail_dns:
    mov edi, 25
    jmp .die
.fail_tcp:
    mov edi, 26
.die:
    mov eax, 1
    int 0x80

section .data
lib_path: db "/lib/libqian.so"
lib_path_len equ $ - lib_path
sym_calc: db "qian_calc"
sym_calc_len equ $ - sym_calc
dns_name: db "qianos.lab"
dns_name_len equ $ - dns_name
msg_ready: db "sec-net: tcp-window ready", 10
msg_ready_len equ $ - msg_ready
resp_hdr: db "HTTP/1.0 200 OK", 13, 10, "Content-Length: 4500", 13, 10, 13, 10
resp_hdr_len equ $ - resp_hdr

section .bss
align 8
req_buf: resb 512
resp_buf: resb 5120
"""


def pick_free_tcp_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = Path(target_dir) / "security-net" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)

    # Start a lightweight RFC 1035 host UDP DNS server answering "qianos.lab" -> 10.0.2.99
    dns_sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    dns_sock.bind(("127.0.0.1", 0))
    dns_sock.settimeout(1.0)
    dns_port = dns_sock.getsockname()[1]
    stop_dns = threading.Event()
    dns_queries = []

    def serve_dns():
        while not stop_dns.is_set():
            try:
                data, addr = dns_sock.recvfrom(512)
            except socket.timeout:
                continue
            except OSError:
                break
            dns_queries.append(data)
            if len(data) >= 12 and b"\x06qianos\x03lab\x00" in data:
                reply = bytearray(data)
                reply[2] = 0x81  # QR=1, RD=1
                reply[3] = 0x80  # RA=1, RCODE=0
                reply[6:8] = (1).to_bytes(2, "big")  # ANCOUNT=1
                reply.extend(
                    bytes([
                        0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x04,
                        10, 0, 2, 99,
                    ])
                )
                dns_sock.sendto(bytes(reply), addr)

    dns_thread = threading.Thread(target=serve_dns, daemon=True)
    dns_thread.start()

    libqian_so = dynlink_test.build_shared_lib(linker, folder)
    asm_path = folder / "security_net.asm"
    asm_path.write_text(
        SECURITY_NET_ASM.replace("__DNS_PORT__", str(dns_port)),
        encoding="utf-8",
    )
    init_elf = fs_test.link_program(linker, folder, "security_net", asm_path)

    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    file_mode = stat.S_IFREG | 0o644
    archive = fs_test.write_entries(
        folder / "security-net.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, init_elf),
            ("lib", dir_mode, b""),
            ("lib/libqian.so", file_mode, libqian_so),
        ],
    )
    boot = folder / "security-net.img"
    boot.write_bytes(image(archive).read_bytes())

    host_tcp_port = pick_free_tcp_port()
    tcp_res = {}

    def fetch_windowed():
        try:
            with socket.create_connection(("127.0.0.1", host_tcp_port), timeout=10) as s:
                s.sendall(b"GET /window HTTP/1.0\r\nHost: qianos\r\n\r\n")
                chunks = []
                while True:
                    d = s.recv(4096)
                    if not d:
                        break
                    chunks.append(d)
                tcp_res["data"] = b"".join(chunks)
        except Exception as exc:  # noqa: BLE001
            tcp_res["error"] = str(exc)

    try:
        with qemu_monitor(
            boot,
            folder / "serial.log",
            folder / "qemu.stderr.log",
            virtio_net=True,
            net_hostfwd=f"tcp:127.0.0.1:{host_tcp_port}-:8091",
        ) as (_, process, logs):
            def ready():
                lines = logs().split("\n")[:-1]
                for line in lines:
                    if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault ")):
                        raise RuntimeError(line)
                return lines if any("sec-net: tcp-window ready" in l for l in lines) else None

            wait_for(ready, process, "waiting for ASLR/rlimit/DNS & TCP window readiness", timeout=20)

            t = threading.Thread(target=fetch_windowed)
            t.start()

            def completed():
                lines = logs().split("\n")[:-1]
                for line in lines:
                    if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault ")):
                        raise RuntimeError(line)
                return lines if any(line.startswith("fs: complete ") for line in lines) else None

            lines = wait_for(completed, process, "waiting for security-net completion", timeout=20)
            t.join(timeout=10)
    finally:
        stop_dns.set()
        dns_sock.close()
        dns_thread.join(timeout=3)

    if "error" in tcp_res or b"W" * 4500 not in tcp_res.get("data", b""):
        raise RuntimeError(f"Windowed TCP transfer failed: {tcp_res.get('error', len(tcp_res.get('data', b'')))}")

    aslr_lines = [l for l in lines if l.startswith("aslr: dlopen ")]
    rlimit_enomem = any("rlimit: enomem " in l for l in lines)
    rlimit_sigxcpu = any("rlimit: sigxcpu " in l for l in lines)
    dns_line = next((l for l in lines if l.startswith("net: dns resolved ")), "")
    multi_flight = any("in_flight=2" in l for l in lines)

    if len(aslr_lines) < 2 or not rlimit_enomem or not rlimit_sigxcpu or "10.0.2.99" not in dns_line or not multi_flight:
        raise RuntimeError(
            f"Missing R34 telemetry (aslr={len(aslr_lines)}, enomem={rlimit_enomem}, "
            f"sigxcpu={rlimit_sigxcpu}, dns={dns_line!r}, multi_flight={multi_flight}):\n"
            + "\n".join(lines[-30:])
        )

    fs_lines = [l for l in lines if l.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=340 pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError("security-net failed or leaked pages:\n" + "\n".join(lines[-25:]))

    print(
        f"QEMU Security+Net (ASLR + RLIMIT_AS/CPU + DNS + Windowed TCP): "
        f"aslr_bases=2, sigxcpu=152, {dns_line}, in_flight>=2, pages={boot_m[1]}/{done_m[1]}"
    )
