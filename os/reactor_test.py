"""Verify R24 PCI IRQ-driven VirtIO-Net + multi-connection TCP Socket FDs + poll() Reactor."""

from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import os
import re
import socket
import stat
import subprocess
import urllib.request

import fs_test


ROOT = Path(__file__).resolve().parents[1]
USERLAND = ROOT / "os" / "userland"
USERLAND_TARGET = ROOT / "os" / "target" / "userland"


def build_reactor():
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
    return (out / "reactor").read_bytes()


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    del linker
    folder = Path(target_dir) / "reactor" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    reactor_elf = build_reactor()

    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    archive = fs_test.write_entries(
        folder / "reactor.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, reactor_elf),
        ],
    )
    boot = folder / "reactor.img"
    boot.write_bytes(image(archive).read_bytes())

    host_port = pick_free_port()

    def fetch_path(path):
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(f"http://127.0.0.1:{host_port}{path}", timeout=10) as r:
            if r.status != 200:
                raise RuntimeError(f"Expected 200 for {path}, got {r.status}")
            return json.loads(r.read().decode("utf-8"))

    with qemu_monitor(
        boot,
        folder / "serial.log",
        folder / "qemu.stderr.log",
        virtio_net=True,
        net_hostfwd=f"tcp:127.0.0.1:{host_port}-:8080",
    ) as (_, process, logs):
        def listening():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "reactor: panic", "process: fault ")):
                    raise RuntimeError(line)
            return True if any("reactor: listening port=8080" in l for l in lines) else None

        wait_for(listening, process, "waiting for /bin/reactor poll loop", timeout=15)

        # Fire 3 concurrent host TCP clients simultaneously into QianOS's single-process poll() Reactor!
        paths = ["/client-1", "/client-2", "/client-3"]
        with ThreadPoolExecutor(max_workers=3) as pool:
            results = list(pool.map(fetch_path, paths))

        for path, obj in zip(paths, results):
            if obj.get("reactor") != "QianOS-R24" or obj.get("path") != path:
                raise RuntimeError(f"Unexpected Reactor response for {path}: {obj}")

        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "reactor: panic", "process: fault ")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for reactor clean exit", timeout=15)

    fs_lines = [l for l in lines if l.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=240 pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError("Reactor test failed or leaked pages:\n" + "\n".join(lines[-25:]))

    comp_line = next((l for l in lines if l.startswith("reactor: complete ")), "")
    m = re.search(r"served=3 max_concurrent=(\d+) pci_irqs=(\d+)", comp_line)
    if not m or int(m[2]) == 0:
        raise RuntimeError(f"Expected >=1 real PCI VirtIO-Net hardware IRQ (got: {comp_line!r})")

    print(
        f"QEMU PCI-IRQ VirtIO + poll() Reactor: 3 concurrent host TCP clients served via unified Socket FDs "
        f"(pci_irqs={m[2]}, max_concurrent={m[1]}, pages={boot_m[1]}/{done_m[1]})"
    )
