"""Verify R18 VirtIO-Net PCI driver + Ethernet/ARP/IPv4/ICMP/UDP stack end-to-end in QEMU."""

from pathlib import Path
import re
import socket
import stat
import struct
import threading

import fs_test


NET_ASM = r"""
bits 64
default rel
global _start

section .text
_start:
    ; 1. SYS_NET_INFO (64): probe VirtIO-Net PCI and check local IP == 10.0.2.15 (0x0a00020f)
    mov eax, 64
    int 0x80
    cmp eax, 0x0a00020f
    jne .fail_info

    ; 2. SYS_NET_PING (65): ARP resolve + ICMP Echo Request/Reply to gateway 10.0.2.2 (seq=1)
    mov eax, 65
    mov edi, 0x0a000202
    mov esi, 1
    int 0x80
    test rax, rax
    js .fail_ping

    ; 3. Read ephemeral host UDP port (u16 LE) from /etc/udp-port via unified VFS open/read/close
    mov eax, 4
    lea rdi, [rel path_port]
    mov rsi, path_port_len
    xor edx, edx
    int 0x80
    test rax, rax
    js .fail_port
    mov r12, rax

    mov eax, 5
    mov rdi, r12
    lea rsi, [rel port_buf]
    mov rdx, 2
    int 0x80
    cmp rax, 2
    jne .fail_port

    mov eax, 6
    mov rdi, r12
    int 0x80

    movzx r13d, word [rel port_buf]     ; dst_port = host ephemeral UDP port
    mov r14d, 40000
    shl r14d, 16
    or r14d, r13d                       ; ports = (40000 << 16) | dst_port

    ; 4. SYS_NET_UDP_SEND (66): send "QIAN-UDP-PING" to 10.0.2.2:<host_port>
    mov eax, 66
    mov edi, 0x0a000202
    mov esi, r14d
    lea rdx, [rel udp_tx_msg]
    mov r10, udp_tx_len
    int 0x80
    cmp rax, udp_tx_len
    jne .fail_tx

    ; 5. SYS_NET_UDP_RECV (67): receive "QIAN-UDP-PONG-R18" on local port 40000
    mov eax, 67
    mov edi, 40000
    lea rsi, [rel rx_buf]
    mov edx, 64
    mov r10, 250
    int 0x80
    cmp rax, udp_rx_len
    jne .fail_rx

    xor ecx, ecx
    lea rsi, [rel rx_buf]
    lea rdi, [rel udp_rx_expected]
.cmp_rx:
    mov al, [rsi + rcx]
    cmp al, [rdi + rcx]
    jne .fail_rx
    inc ecx
    cmp ecx, udp_rx_len
    jne .cmp_rx

    mov edi, 180
    mov eax, 2
    int 0x80
    xor edi, edi
    mov eax, 1
    int 0x80
    ud2

.fail_info: mov edi, 10
            jmp .exit
.fail_ping: mov edi, 11
            jmp .exit
.fail_port: mov edi, 12
            jmp .exit
.fail_tx:   mov edi, 13
            jmp .exit
.fail_rx:   mov edi, 14
.exit:
    mov eax, 1
    int 0x80
    ud2

section .data
path_port:       db "/etc/udp-port"
path_port_len:   equ $ - path_port
udp_tx_msg:      db "QIAN-UDP-PING"
udp_tx_len:      equ $ - udp_tx_msg
udp_rx_expected: db "QIAN-UDP-PONG-R18"
udp_rx_len:      equ $ - udp_rx_expected

section .bss
alignb 4096
port_buf: resb 16
rx_buf:   resb 128
"""


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = Path(target_dir) / "virtio-net" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    src = folder / "net_probe.asm"
    src.write_text(NET_ASM, encoding="utf-8")
    elf = fs_test.link_program(linker, folder, "net_probe", src)

    # Start host UDP echo server on an ephemeral loopback port; QEMU SLIRP forwards 10.0.2.2:<port> here.
    received = []
    stop_event = threading.Event()
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", 0))
    sock.settimeout(0.2)
    host_port = sock.getsockname()[1]

    def server_loop():
        while not stop_event.is_set():
            try:
                data, addr = sock.recvfrom(2048)
            except socket.timeout:
                continue
            except OSError:
                break
            received.append(data)
            if data == b"QIAN-UDP-PING":
                sock.sendto(b"QIAN-UDP-PONG-R18", addr)

    worker = threading.Thread(target=server_loop, daemon=True)
    worker.start()

    try:
        archive = fs_test.write_entries(folder / "virtio-net.cpio", [
            ("bin", stat.S_IFDIR | 0o755, b""),
            ("bin/init", stat.S_IFREG | 0o755, elf),
            ("etc", stat.S_IFDIR | 0o755, b""),
            ("etc/udp-port", stat.S_IFREG | 0o644, struct.pack("<H", host_port)),
        ])
        boot = folder / "virtio-net.img"
        boot.write_bytes(image(archive).read_bytes())

        with qemu_monitor(
            boot,
            folder / "serial.log",
            folder / "qemu.stderr.log",
            virtio_net=True,
        ) as (_, process, logs):
            def completed():
                lines = logs().split("\n")[:-1]
                for line in lines:
                    if line.startswith(("fs: error", "memory: error", "kernel panic:", "exception:", "process: fault ")):
                        raise RuntimeError(line)
                return lines if any(line.startswith("fs: complete ") for line in lines) else None

            lines = wait_for(completed, process, "waiting for VirtIO-Net ARP/ICMP/UDP verification")
    finally:
        stop_event.set()
        sock.close()
        worker.join(timeout=2)

    fs_lines = [line for line in lines if line.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=180 pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError("VirtIO-Net test failed or leaked pages:\n" + "\n".join(lines[-30:]))
    if not any("virtio-net: pci " in line and "mac=52:54:00:12:34:56" in line for line in lines):
        raise RuntimeError("Missing VirtIO-Net PCI MAC probe log")
    if not any("net: arp resolved ip=10.0.2.2 " in line for line in lines):
        raise RuntimeError("Missing ARP resolution log for 10.0.2.2")
    if not any("net: icmp rx type=echo-reply src=10.0.2.2 " in line for line in lines):
        raise RuntimeError("Missing ICMP Echo Reply log from 10.0.2.2")
    if b"QIAN-UDP-PING" not in received:
        raise RuntimeError(f"Host UDP server did not receive guest packet (got {received!r})")

    print(
        f"QEMU VirtIO-Net: PCI dual-virtqueue DMA, ARP, ICMP ping and Host<->Guest UDP verified "
        f"(port={host_port}, pages={boot_m[1]})"
    )
