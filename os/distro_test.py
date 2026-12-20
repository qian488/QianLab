"""R28 Unified QianOS Distro: 2-CPU SMP + QianFS + /bin/sh + /bin/qianc + /bin/vm + /bin/httpd POST /api/compile."""

import json
import os
from pathlib import Path
import re
import socket
import stat
import subprocess
import urllib.request

import dynlink_test
import fs_test


ROOT = Path(__file__).resolve().parents[1]
USERLAND = ROOT / "os" / "userland"
USERLAND_TARGET = ROOT / "os" / "target" / "userland"
SECTOR = 512
SECTORS = 512

WEB_IDE_HTML = """<!doctype html>
<html lang="zh-CN">
<head><meta charset="utf-8"><title>QianOS Web IDE</title></head>
<body>
  <h1>QianOS Web IDE (Live In-OS Compiler)</h1>
  <textarea id="src" rows="6" cols="50">screen(1);
pixel(4, 4, 15);
present();</textarea><br/>
  <button onclick="run()">Compile &amp; Run in QianOS</button>
  <pre id="out"></pre>
  <script>
    async function run() {
      const r = await fetch('/api/compile', { method: 'POST', body: document.getElementById('src').value });
      document.getElementById('out').textContent = await r.text();
    }
  </script>
</body>
</html>
""".encode("utf-8")


def build_distro_binaries(folder: Path, linker: Path):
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
    libqian_so = dynlink_test.build_shared_lib(linker, folder)
    return {
        "sh": (out / "sh").read_bytes(),
        "httpd": (out / "httpd").read_bytes(),
        "qianc": (out / "qianc").read_bytes(),
        "vm": (out / "vm").read_bytes(),
        "reactor": (out / "reactor").read_bytes(),
        "libqian.so": libqian_so,
    }


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def build_distro_archive(folder: Path, bins: dict, rc_bytes: bytes, name: str):
    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    file_mode = stat.S_IFREG | 0o644
    comet_src = (ROOT / "examples" / "comet.qian").read_bytes()
    return fs_test.write_entries(
        folder / name,
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, bins["sh"]),
            ("bin/httpd", exe_mode, bins["httpd"]),
            ("bin/qianc", exe_mode, bins["qianc"]),
            ("bin/vm", exe_mode, bins["vm"]),
            ("bin/reactor", exe_mode, bins["reactor"]),
            ("lib", dir_mode, b""),
            ("lib/libqian.so", file_mode, bins["libqian.so"]),
            ("www", dir_mode, b""),
            ("www/index.html", file_mode, WEB_IDE_HTML),
            ("src", dir_mode, b""),
            ("src/comet.qian", file_mode, comet_src),
            ("etc", dir_mode, b""),
            ("etc/smp-scheduler-mode", file_mode, b"balanced-process"),
            ("etc/smp-ready-policy", file_mode, b"static"),
            ("etc/smp-stop-wait", file_mode, b"epoch"),
            ("etc/rc.sh", file_mode, rc_bytes),
        ],
    )


def prepare_interactive(image, release, target_dir, linker):
    folder = Path(target_dir) / "distro" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    bins = build_distro_binaries(folder, linker)

    vdisk = folder / "distro-qfs.img"
    first_boot = not vdisk.is_file()
    if first_boot:
        vdisk.write_bytes(bytes(SECTORS * SECTOR))

    rc = (
        ("mount format\n" if first_boot else "mount\n")
        + "mkdir /www\n"
        + "mkdir /src\n"
        + "mkdir /bin\n"
        + "cp /www/index.html /disk/www/index.html\n"
        + "cp /src/comet.qian /disk/src/comet.qian\n"
        + "bg /bin/httpd 8080 0\n"
    ).encode("ascii")
    archive = build_distro_archive(folder, bins, rc, "distro-interactive.cpio")
    boot_img = folder / "distro.img"
    boot_img.write_bytes(image(archive).read_bytes())
    print(f"QianOS Distro ready: open http://127.0.0.1:8080/ once httpd logs listening (disk={vdisk})")
    return boot_img, vdisk


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = Path(target_dir) / "distro" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    bins = build_distro_binaries(folder, linker)

    vdisk = folder / "distro-test-qfs.img"
    vdisk.write_bytes(bytes(SECTORS * SECTOR))

    # Boot 1: Unified 2-CPU SMP distro:
    # 1. Shell writes a .qian program inline, compiles via /bin/qianc, runs via /bin/vm.
    # 2. Starts bg /bin/httpd 8080 3 on 2-CPU SMP.
    # 3. Host fetches GET /, GET /api/status, and POST /api/compile with a real .qian program!
    rc_boot1 = (
        "mount format\n"
        "mkdir /www\n"
        "mkdir /src\n"
        "mkdir /bin\n"
        "cp /www/index.html /disk/www/index.html\n"
        "cp /src/comet.qian /disk/src/comet.qian\n"
        "write /disk/src/shell.qian screen(2);\\npixel(1, 1, 14);\\npresent();\\n\n"
        "compile /disk/src/shell.qian /disk/bin/shell.qbc\n"
        "play /disk/bin/shell.qbc 0\n"
        "bg /bin/httpd 8080 3\n"
        "waitall\n"
        "output 280\n"
        "exit\n"
    ).encode("ascii")
    archive1 = build_distro_archive(folder, bins, rc_boot1, "distro-boot1.cpio")
    boot1 = folder / "distro-boot1.img"
    boot1.write_bytes(image(archive1).read_bytes())

    host_port = pick_free_port()
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with qemu_monitor(
        boot1,
        folder / "boot1.log",
        folder / "boot1.stderr.log",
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
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "sh: panic", "httpd: panic")):
                    raise RuntimeError(line)
            return lines if any("httpd: listening port=8080" in line for line in lines) else None

        wait_for(ready, process, "waiting for unified distro httpd", timeout=25)

        # 1. GET /
        with opener.open(f"http://127.0.0.1:{host_port}/", timeout=10) as r:
            index_body = r.read()
            if r.status != 200 or b"QianOS Web IDE" not in index_body:
                raise RuntimeError(f"GET / mismatch: status={r.status}")

        # 2. GET /api/status
        with opener.open(f"http://127.0.0.1:{host_port}/api/status", timeout=10) as r:
            st = json.loads(r.read().decode("utf-8"))
            if r.status != 200 or st.get("os") != "QianOS 2.0":
                raise RuntimeError(f"GET /api/status mismatch: {st!r}")

        # 3. POST /api/compile — real remote browser -> QianOS in-OS compile & VM run!
        remote_qian = b"let a = 6 * 7;\nscreen(3);\npixel(5, 5, 15);\npresent();\n"
        req = urllib.request.Request(
            f"http://127.0.0.1:{host_port}/api/compile",
            data=remote_qian,
            method="POST",
            headers={"Content-Type": "text/plain; charset=utf-8"},
        )
        with opener.open(req, timeout=15) as r:
            comp = json.loads(r.read().decode("utf-8"))
            if r.status != 200 or not comp.get("ok") or comp.get("compile_status") != 0 or comp.get("vm_status") != 0:
                raise RuntimeError(f"POST /api/compile failed: {comp!r}")
            if comp.get("src_bytes") != len(remote_qian) or comp.get("qbc_bytes", 0) <= 0:
                raise RuntimeError(f"POST /api/compile bad metrics: {comp!r}")

        def completed1():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "sh: panic", "httpd: panic")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("smp-scale: complete ") for line in lines) else None

        lines1 = wait_for(completed1, process, "waiting for distro boot1 completion", timeout=20)

    c1 = next((l for l in lines1 if l.startswith("smp-scale: complete ")), "")
    m1 = re.search(r"pages-before=(\d+) pages-after=(\d+)", c1)
    if not m1 or m1[1] != m1[2]:
        raise RuntimeError(f"Distro boot1 page conservation failed: {c1!r}")

    # Boot 2: Cold reboot WITHOUT NIC, reusing persistent QianFS disk — verify POSTed program persisted & runs offline!
    rc_boot2 = (
        "mount\n"
        "ls /src\n"
        "ls /bin\n"
        "cat /disk/src/web.qian\n"
        "play /disk/bin/web.qbc 0\n"
        "output 281\n"
        "exit\n"
    ).encode("ascii")
    archive2 = build_distro_archive(folder, bins, rc_boot2, "distro-boot2.cpio")
    boot2 = folder / "distro-boot2.img"
    boot2.write_bytes(image(archive2).read_bytes())

    with qemu_monitor(
        boot2,
        folder / "boot2.log",
        folder / "boot2.stderr.log",
        cpus=2,
        threaded_tcg=True,
        virtio_drive=vdisk,
        persistent_data=True,
    ) as (_, process, logs):
        def completed2():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "sh: panic")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("smp-scale: complete ") for line in lines) else None

        lines2 = wait_for(completed2, process, "waiting for distro boot2 offline persistence", timeout=20)

    c2 = next((l for l in lines2 if l.startswith("smp-scale: complete ")), "")
    m2 = re.search(r"pages-before=(\d+) pages-after=(\d+)", c2)
    if not m2 or m2[1] != m2[2]:
        raise RuntimeError(f"Distro boot2 page conservation failed: {c2!r}")
    if not any("fdc87d41" in l for l in lines2) or not any("process: exit pid=2 status=0" in l for l in lines2):
        raise RuntimeError("Distro boot2 failed to execute persisted /disk/bin/web.qbc offline")

    print(
        f"QEMU Unified Distro (2-CPU SMP + POST /api/compile + Cold Reboot): "
        f"remote_src={comp['src_bytes']}B -> qbc={comp['qbc_bytes']}B (hash={comp['qbc_hash']}), "
        f"boot1 pages={m1[1]}/{m1[2]}, boot2 offline pages={m2[1]}/{m2[2]}"
    )
