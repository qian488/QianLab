"""Verify R21 Kernel passive-open TCP server + Ring-3 /bin/httpd over QEMU SLIRP hostfwd."""

from pathlib import Path
import os
import re
import socket
import stat
import subprocess
import urllib.error
import urllib.request

import fs_test
import net_boot_test


ROOT = Path(__file__).resolve().parents[1]
USERLAND = ROOT / "os" / "userland"
USERLAND_TARGET = ROOT / "os" / "target" / "userland"
SECTOR = 512
SECTORS = 512  # 256 KiB VirtIO-Blk disk


def fnv1a_32(data: bytes) -> str:
    h = 0x811C9DC5
    for b in data:
        h = ((h ^ b) * 0x01000193) & 0xFFFFFFFF
    return f"{h:08x}"


def build_userland_httpd():
    env = os.environ.copy()
    env["RUSTFLAGS"] = f"-C link-arg=-T{USERLAND / 'user.ld'} -C relocation-model=static"
    subprocess.run(
        [
            "cargo",
            "build",
            "--release",
            "--bins",
            "--target",
            "x86_64-unknown-none",
            "--target-dir",
            str(USERLAND_TARGET),
            "--locked",
        ],
        cwd=USERLAND,
        env=env,
        check=True,
    )
    out = USERLAND_TARGET / "x86_64-unknown-none" / "release"
    return (out / "sh").read_bytes(), (out / "httpd").read_bytes()


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    del linker
    folder = Path(target_dir) / "httpd" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)

    cli = net_boot_test.build_cli()
    sh_elf, httpd_elf = build_userland_httpd()
    comet_qbc = net_boot_test.build_comet_qbc(cli, folder)
    index_html = (
        "<!doctype html>\n"
        "<html lang=\"en\"><head><meta charset=\"utf-8\"><title>QianOS 2.0 httpd</title></head>\n"
        "<body><h1>Hello from QianOS 2.0 Ring-3 /bin/httpd!</h1>\n"
        "<p>Served directly from QianFS v2 over VirtIO-Net RFC 793 TCP server.</p></body></html>\n"
    ).encode("utf-8")

    index_hash = fnv1a_32(index_html)
    comet_hash = fnv1a_32(comet_qbc)

    vdisk = folder / "httpd-qfs.img"
    vdisk.write_bytes(bytes(SECTORS * SECTOR))
    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    file_mode = stat.S_IFREG | 0o644

    rc = (
        "mount format\n"
        "mkdir /www\n"
        "cp /www/index.html /disk/www/index.html\n"
        "cp /www/comet.qbc /disk/www/comet.qbc\n"
        "exec /bin/httpd 8080 3\n"
        "output 201\n"
        "exit\n"
    ).encode("ascii")

    archive = fs_test.write_entries(
        folder / "httpd.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, sh_elf),
            ("bin/httpd", exe_mode, httpd_elf),
            ("etc", dir_mode, b""),
            ("etc/rc.sh", file_mode, rc),
            ("www", dir_mode, b""),
            ("www/index.html", file_mode, index_html),
            ("www/comet.qbc", file_mode, comet_qbc),
        ],
    )
    boot = folder / "httpd.img"
    boot.write_bytes(image(archive).read_bytes())

    host_port = pick_free_port()
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    with qemu_monitor(
        boot,
        folder / "serial.log",
        folder / "qemu.stderr.log",
        virtio_drive=vdisk,
        virtio_net=True,
        net_hostfwd=f"tcp:127.0.0.1:{host_port}-:8080",
        persistent_data=True,
    ) as (_, process, logs):
        def listening():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "sh: script error", "httpd: panic")):
                    raise RuntimeError(line)
            return True if any("httpd: listening port=8080" in line for line in lines) else None

        wait_for(listening, process, "waiting for QianOS /bin/httpd to start listening", timeout=20)

        # 1. Host GET / -> QianOS serves /disk/www/index.html (200 OK)
        with opener.open(f"http://127.0.0.1:{host_port}/", timeout=10) as resp1:
            if resp1.status != 200:
                raise RuntimeError(f"Expected 200 for /, got {resp1.status}")
            if resp1.headers.get("Server") != "QianOS-2.0-httpd":
                raise RuntimeError(f"Unexpected Server header: {resp1.headers.get('Server')}")
            if "text/html" not in (resp1.headers.get("Content-Type") or ""):
                raise RuntimeError(f"Unexpected Content-Type: {resp1.headers.get('Content-Type')}")
            got_html = resp1.read()
            if got_html != index_html:
                raise RuntimeError(f"index.html body mismatch ({len(got_html)} vs {len(index_html)} B)")

        # 2. Host GET /comet.qbc -> QianOS streams 5,012 B from QianFS v2 indirect block across 4 TCP MSS segments!
        with opener.open(f"http://127.0.0.1:{host_port}/comet.qbc", timeout=10) as resp2:
            if resp2.status != 200:
                raise RuntimeError(f"Expected 200 for /comet.qbc, got {resp2.status}")
            got_qbc = resp2.read()
            if got_qbc != comet_qbc:
                raise RuntimeError(f"comet.qbc body mismatch ({len(got_qbc)} vs {len(comet_qbc)} B)")

        # 3. Host GET /missing.txt -> QianOS returns 404 Not Found
        try:
            opener.open(f"http://127.0.0.1:{host_port}/missing.txt", timeout=10)
            raise RuntimeError("Expected 404 Not Found for /missing.txt, got 200")
        except urllib.error.HTTPError as err:
            if err.code != 404:
                raise RuntimeError(f"Expected HTTP 404, got {err.code}")
            err_body = err.read()
            if b"404 Not Found" not in err_body:
                raise RuntimeError(f"Unexpected 404 body: {err_body!r}")

        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "sh: script error", "httpd: panic")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for QianOS /bin/httpd clean shutdown", timeout=20)

    fs_lines = [l for l in lines if l.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=201 pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError("httpd test failed or leaked pages:\n" + "\n".join(lines[-30:]))

    syn_rx = sum(1 for l in lines if "net: tcp-srv rx flags=SYN " in l)
    est_rx = sum(1 for l in lines if "net: tcp-srv rx flags=ACK " in l and "state=ESTABLISHED" in l)
    tx_segs = sum(1 for l in lines if "net: tcp-srv tx flags=PSH|ACK " in l)
    fin_tx = sum(1 for l in lines if "net: tcp-srv tx flags=FIN|ACK " in l and "state=FIN_WAIT_1" in l)

    if syn_rx < 3 or est_rx < 3 or fin_tx < 3:
        raise RuntimeError(
            f"Expected 3 passive opens & closes (SYN={syn_rx}, EST={est_rx}, FIN={fin_tx})"
        )
    if tx_segs < 6:
        raise RuntimeError(f"Expected multi-MSS TX segmentation (>=6 PSH|ACK segments, got {tx_segs})")
    if not any(f"httpd: served req=1 method=GET path=/ status=200 body={len(index_html)} hash={index_hash}" in l for l in lines):
        raise RuntimeError("Missing expected httpd req=1 log")
    if not any(f"httpd: served req=2 method=GET path=/comet.qbc status=200 body={len(comet_qbc)} hash={comet_hash}" in l for l in lines):
        raise RuntimeError("Missing expected httpd req=2 log")
    if not any("httpd: served req=3 method=GET path=/missing.txt status=404" in l for l in lines):
        raise RuntimeError("Missing expected httpd req=3 404 log")
    if not any("httpd: shutdown served=3" in l for l in lines):
        raise RuntimeError("Missing expected httpd shutdown log")

    print(
        f"QEMU QianOS httpd: 3x RFC793 passive open (LISTEN->SYN_RCVD->ESTABLISHED->FIN_WAIT_1->CLOSED), "
        f"{tx_segs} TX MSS segments serving / ({len(index_html)} B), /comet.qbc ({len(comet_qbc)} B from QianFS v2), "
        f"and 404 to real host TCP client (pages={boot_m[1]}/{done_m[1]})"
    )
