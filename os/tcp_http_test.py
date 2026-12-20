"""Verify R20 Kernel TCP state machine + HTTP/1.0 client over VirtIO-Net SLIRP."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import re
import stat
import threading

import fs_test
import net_boot_test


SECTOR = 512
SECTORS = 512  # 256 KiB VirtIO-Blk disk
COMET_MASKS = net_boot_test.COMET_MASKS
COMET_FINAL_HASH = net_boot_test.COMET_FINAL_HASH


def fnv1a_32(data: bytes) -> str:
    h = 0x811C9DC5
    for b in data:
        h = ((h ^ b) * 0x01000193) & 0xFFFFFFFF
    return f"{h:08x}"


def build_hello_payload() -> bytes:
    lines = []
    idx = 0
    total = 0
    while total < 2048:
        line = f"QIANOS-R20-TCP-HTTP-STREAM-SEGMENT-{idx:04d}\n".encode("ascii")
        lines.append(line)
        total += len(line)
        idx += 1
    return b"".join(lines)[:2048]


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    del linker
    folder = Path(target_dir) / "tcp-http" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)

    cli = net_boot_test.build_cli()
    sh_elf, vm_elf = net_boot_test.build_userland()
    hello_bytes = build_hello_payload()
    comet_qbc = net_boot_test.build_comet_qbc(cli, folder)

    hello_hash = fnv1a_32(hello_bytes)
    comet_hash = fnv1a_32(comet_qbc)

    routes = {
        "/hello.txt": (hello_bytes, "text/plain; charset=utf-8"),
        "/comet.qbc": (comet_qbc, "application/octet-stream"),
    }
    served_paths = []

    class QianHttpHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.0"

        def do_GET(self):
            item = routes.get(self.path)
            if item is None:
                body = b"Not Found\n"
                self.send_response(404)
                self.send_header("Content-Type", "text/plain")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            body, ctype = item
            served_paths.append(self.path)
            self.send_response(200)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("X-QianOS-Lab", "R20-TCP-HTTP")
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), QianHttpHandler)
    host_port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()

    vdisk = folder / "tcp-http-qfs.img"
    vdisk.write_bytes(bytes(SECTORS * SECTOR))
    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    file_mode = stat.S_IFREG | 0o644

    rc = (
        "mount format\n"
        "mkdir /http\n"
        f"http {host_port} /hello.txt /disk/http/hello.txt\n"
        f"http {host_port} /comet.qbc /disk/http/comet.qbc\n"
        "cat /disk/http/hello.txt\n"
        f"play /disk/http/comet.qbc {COMET_MASKS}\n"
        "output 200\n"
        "exit\n"
    ).encode("ascii")

    archive = fs_test.write_entries(
        folder / "tcp-http.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, sh_elf),
            ("bin/vm", exe_mode, vm_elf),
            ("etc", dir_mode, b""),
            ("etc/rc.sh", file_mode, rc),
        ],
    )
    boot = folder / "tcp-http.img"
    boot.write_bytes(image(archive).read_bytes())

    try:
        with qemu_monitor(
            boot,
            folder / "serial.log",
            folder / "qemu.stderr.log",
            virtio_drive=vdisk,
            virtio_net=True,
            persistent_data=True,
        ) as (_, process, logs):
            def completed():
                lines = logs().split("\n")[:-1]
                for line in lines:
                    if line.startswith(("fs: error", "memory: error", "kernel panic:", "sh: script error")):
                        raise RuntimeError(line)
                return lines if any(line.startswith("fs: complete ") for line in lines) else None

            lines = wait_for(completed, process, "waiting for QianOS R20 TCP/HTTP test", timeout=25)
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)

    fs_lines = [l for l in lines if l.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=200 pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError("TCP/HTTP test failed or leaked pages:\n" + "\n".join(lines[-30:]))

    syn_count = sum(1 for l in lines if "net: tcp tx flags=SYN " in l and "state=SYN_SENT" in l)
    synack_count = sum(1 for l in lines if "net: tcp rx flags=SYN|ACK " in l and "state=ESTABLISHED" in l)
    psh_count = sum(1 for l in lines if "net: tcp rx flags=PSH|ACK " in l)
    fin_count = sum(1 for l in lines if "net: tcp rx flags=FIN|ACK " in l and "state=CLOSED" in l)

    if syn_count < 2 or synack_count < 2 or fin_count < 2:
        raise RuntimeError(
            f"Expected >=2 full TCP handshakes/closes (got SYN={syn_count}, SYN|ACK={synack_count}, FIN|ACK={fin_count})"
        )
    if psh_count < 4:
        raise RuntimeError(f"Expected multi-segment TCP reassembly (>=4 PSH|ACK segments, got {psh_count})")

    expect_hello = f"sh: http ok path=/hello.txt dest=/disk/http/hello.txt bytes={len(hello_bytes)} hash={hello_hash}"
    expect_comet = f"sh: http ok path=/comet.qbc dest=/disk/http/comet.qbc bytes={len(comet_qbc)} hash={comet_hash}"
    if not any(expect_hello in l for l in lines):
        raise RuntimeError(f"Missing expected hello.txt HTTP log: {expect_hello}")
    if not any(expect_comet in l for l in lines):
        raise RuntimeError(f"Missing expected comet.qbc HTTP log: {expect_comet}")
    if not any(f"console: frame=16 buttons=0 hash={COMET_FINAL_HASH}" in l for l in lines):
        raise RuntimeError("HTTP-downloaded comet.qbc did not render expected frame hash")
    if served_paths != ["/hello.txt", "/comet.qbc"]:
        raise RuntimeError(f"Unexpected HTTP server access log: {served_paths}")

    print(
        f"QEMU TCP/HTTP: 2x RFC793 3-way handshake + {psh_count} PSH|ACK segments + FIN teardown, "
        f"HTTP/1.0 200 GET /hello.txt ({len(hello_bytes)} B) & /comet.qbc ({len(comet_qbc)} B) -> "
        f"QianFS v2 -> Ring-3 VM verified (hash={COMET_FINAL_HASH}, pages={boot_m[1]}/{done_m[1]})"
    )
