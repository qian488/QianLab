"""Verify R22 2-CPU SMP off-RUNTIME-lock VirtIO-Net /bin/httpd + concurrent QianFS /bin/worker."""

import json
from pathlib import Path
import os
import re
import socket
import stat
import subprocess
import urllib.request

import fs_test
import net_boot_test


ROOT = Path(__file__).resolve().parents[1]
USERLAND = ROOT / "os" / "userland"
USERLAND_TARGET = ROOT / "os" / "target" / "userland"
SECTOR = 512
SECTORS = 512


def build_userland_smp_httpd():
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
    return (
        (out / "sh").read_bytes(),
        (out / "httpd").read_bytes(),
        (out / "worker").read_bytes(),
    )


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    del linker
    folder = Path(target_dir) / "smp-httpd" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)

    cli = net_boot_test.build_cli()
    sh_elf, httpd_elf, worker_elf = build_userland_smp_httpd()
    comet_qbc = net_boot_test.build_comet_qbc(cli, folder)
    index_html = (
        "<!doctype html><html><body><h1>QianOS 2.0 SMP httpd (2 vCPUs)</h1></body></html>\n"
    ).encode("utf-8")

    vdisk = folder / "smp-httpd-qfs.img"
    vdisk.write_bytes(bytes(SECTORS * SECTOR))
    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    file_mode = stat.S_IFREG | 0o644

    rc = (
        "mount format\n"
        "mkdir /www\n"
        "cp /www/index.html /disk/www/index.html\n"
        "cp /www/comet.qbc /disk/www/comet.qbc\n"
        "bg /bin/httpd 8080 4\n"
        "bg /bin/worker 16\n"
        "waitall\n"
        "output 202\n"
        "exit\n"
    ).encode("ascii")

    archive = fs_test.write_entries(
        folder / "smp-httpd.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, sh_elf),
            ("bin/httpd", exe_mode, httpd_elf),
            ("bin/worker", exe_mode, worker_elf),
            ("etc", dir_mode, b""),
            ("etc/rc.sh", file_mode, rc),
            ("etc/smp-scheduler-mode", file_mode, b"balanced-process"),
            ("etc/smp-ready-policy", file_mode, b"static"),
            ("etc/smp-stop-wait", file_mode, b"epoch"),
            ("www", dir_mode, b""),
            ("www/index.html", file_mode, index_html),
            ("www/comet.qbc", file_mode, comet_qbc),
        ],
    )
    boot = folder / "smp-httpd.img"
    boot.write_bytes(image(archive).read_bytes())

    host_port = pick_free_port()
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    with qemu_monitor(
        boot,
        folder / "serial.log",
        folder / "qemu.stderr.log",
        cpus=2,
        threaded_tcg=True,
        virtio_drive=vdisk,
        virtio_net=True,
        net_hostfwd=f"tcp:127.0.0.1:{host_port}-:8080",
        persistent_data=True,
    ) as (_, process, logs):
        def ready():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "smp-concurrent: error", "sh: script error", "httpd: panic", "worker: panic")):
                    raise RuntimeError(line)
            has_httpd = any("httpd: listening port=8080" in l for l in lines)
            has_worker = any("worker: live.txt seeded" in l for l in lines)
            return True if (has_httpd and has_worker) else None

        wait_for(ready, process, "waiting for 2-CPU /bin/httpd and /bin/worker readiness", timeout=25)

        # 1. Dynamic JSON /api/status served off-RUNTIME from Ring-3 /bin/httpd
        with opener.open(f"http://127.0.0.1:{host_port}/api/status", timeout=10) as r1:
            status_obj = json.loads(r1.read().decode("utf-8"))
            if status_obj.get("os") != "QianOS 2.0" or status_obj.get("port") != 8080 or status_obj.get("ticks", 0) <= 0:
                raise RuntimeError(f"Unexpected /api/status payload: {status_obj}")

        # 2. Dynamic JSON /api/files reflecting live QianFS directory including live.txt created by worker!
        with opener.open(f"http://127.0.0.1:{host_port}/api/files", timeout=10) as r2:
            files_obj = json.loads(r2.read().decode("utf-8"))
            files = set(files_obj.get("files", []))
            if not {"index.html", "comet.qbc", "live.txt"}.issubset(files):
                raise RuntimeError(f"Missing expected files in /api/files: {files_obj}")

        # 3. Live file /live.txt concurrently written by worker on peer CPU
        with opener.open(f"http://127.0.0.1:{host_port}/live.txt", timeout=10) as r3:
            live_text = r3.read().decode("ascii")
            if not re.fullmatch(r"SMP-CPU0-ROUND-\d\d\n", live_text):
                raise RuntimeError(f"Corrupt or unexpected /live.txt content: {live_text!r}")

        # 4. 5,012 B /comet.qbc streamed across 4 TCP MSS segments from QianFS v2 indirect block
        with opener.open(f"http://127.0.0.1:{host_port}/comet.qbc", timeout=10) as r4:
            got_qbc = r4.read()
            if got_qbc != comet_qbc:
                raise RuntimeError(f"SMP /comet.qbc mismatch ({len(got_qbc)} vs {len(comet_qbc)} B)")

        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "smp-concurrent: error", "sh: script error", "httpd: panic", "worker: panic")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("smp-scale: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for 2-CPU SMP httpd + worker completion", timeout=30)

    done_lines = [l for l in lines if l.startswith("smp-scale: complete ")]
    done_m = re.fullmatch(
        r"smp-scale: complete cpus=2 online-mask=0x3 stopped-mask=0x3 pages-before=(\d+) pages-after=(\d+)",
        done_lines[-1],
    )
    if not done_m or done_m[1] != done_m[2]:
        raise RuntimeError("SMP httpd leaked pages or failed:\n" + "\n".join(lines[-25:]))

    cpu0_off = sum(1 for l in lines if l.startswith("smp-concurrent: off-lock storage cpu=0 "))
    cpu1_off = sum(1 for l in lines if l.startswith("smp-concurrent: off-lock storage cpu=1 "))
    if cpu0_off < 10 or cpu1_off < 8:
        raise RuntimeError(f"Expected off-RUNTIME net/storage syscalls on BOTH CPUs (cpu0={cpu0_off}, cpu1={cpu1_off})")
    if not any("worker: complete rounds=16 " in l for l in lines):
        raise RuntimeError("Worker did not complete all 16 QianFS rounds")
    if not any("httpd: shutdown served=4" in l for l in lines):
        raise RuntimeError("httpd did not serve all 4 requests cleanly")
    if "process: exit pid=1 status=0" not in lines:
        raise RuntimeError("Init /bin/sh did not exit cleanly with status 0")

    print(
        f"QEMU 2-CPU SMP httpd+QianFS: CPU0={cpu0_off} & CPU1={cpu1_off} off-RUNTIME syscalls, "
        f"/api/status (ticks={status_obj['ticks']}), /api/files ({len(files)} entries), "
        f"live={live_text.strip()}, /comet.qbc (5012 B) verified (pages={done_m[1]}/{done_m[2]})"
    )
