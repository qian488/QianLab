"""Verify R36 Interactive 800x600 QianOS Graphical Desktop (PS/2 Mouse IRQ12, Drag, Focus, 8x8 Font, QMP Screendump)."""

import os
from pathlib import Path
import re
import stat
import subprocess
import time

import fs_test


ROOT = Path(__file__).resolve().parents[1]
USERLAND = ROOT / "os" / "userland"
USERLAND_TARGET = ROOT / "os" / "target" / "userland"


def build_desktop_elf() -> bytes:
    env = os.environ.copy()
    env["RUSTFLAGS"] = f"-C link-arg=-T{USERLAND / 'user.ld'} -C relocation-model=static"
    subprocess.run(
        [
            "cargo",
            "build",
            "--release",
            "--bin",
            "desktop",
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
    return (USERLAND_TARGET / "x86_64-unknown-none" / "release" / "desktop").read_bytes()


def prepare_interactive(image, release, target_dir):
    folder = Path(target_dir) / "desktop" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    desktop_elf = build_desktop_elf()
    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    archive = fs_test.write_entries(
        folder / "desktop.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, desktop_elf),
        ],
    )
    boot = folder / "desktop.img"
    boot.write_bytes(image(archive).read_bytes())
    return boot


def send_mouse_rel(qmp_command, qmp, dx: int, dy: int):
    events = []
    if dx != 0:
        events.append({"type": "rel", "data": {"axis": "x", "value": dx}})
    if dy != 0:
        events.append({"type": "rel", "data": {"axis": "y", "value": dy}})
    if events:
        qmp_command(qmp, "input-send-event", {"events": events})


def send_mouse_btn(qmp_command, qmp, down: bool):
    qmp_command(
        qmp,
        "input-send-event",
        {"events": [{"type": "btn", "data": {"down": down, "button": "left"}}]},
    )


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    del linker
    folder = Path(target_dir) / "desktop" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    boot = prepare_interactive(image, release, target_dir)

    ppm1 = folder / "desktop-before.ppm"
    ppm2 = folder / "desktop-after.ppm"
    for p in (ppm1, ppm2):
        if p.exists():
            p.unlink()

    with qemu_monitor(
        boot,
        folder / "serial.log",
        folder / "qemu.stderr.log",
    ) as (qmp, process, logs):
        def ready():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "desktop: panic", "process: fault ")):
                    raise RuntimeError(line)
            return lines if any(l.startswith("desktop: ready ") for l in lines) else None

        wait_for(ready, process, "waiting for 800x600 desktop readiness", timeout=20)
        qmp_command(qmp, "screendump", {"filename": str(ppm1)})

        # 1. Move PS/2 mouse from (400, 300) onto Cartridge window title bar (~(470, 130))!
        for _ in range(7):
            send_mouse_rel(qmp_command, qmp, 10, -24)
            time.sleep(0.05)

        # 2. Press left button (focus Cartridge window + grab title bar) and drag it right/down!
        send_mouse_btn(qmp_command, qmp, True)
        time.sleep(0.08)
        for _ in range(5):
            send_mouse_rel(qmp_command, qmp, 12, 8)
            time.sleep(0.05)
        send_mouse_btn(qmp_command, qmp, False)
        time.sleep(0.08)

        # 3. Type "hi" + Enter into the graphical terminal window via PS/2 keyboard!
        for key in ("h", "i", "ret"):
            qmp_command(qmp, "send-key", {"keys": [{"type": "qcode", "data": key}]})
            time.sleep(0.06)

        time.sleep(0.15)
        qmp_command(qmp, "screendump", {"filename": str(ppm2)})

        # 4. Press ESC to exit desktop cleanly
        qmp_command(qmp, "send-key", {"keys": [{"type": "qcode", "data": "esc"}]})

        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "desktop: panic", "process: fault ")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for desktop clean exit", timeout=20)

    b1 = ppm1.read_bytes()
    b2 = ppm2.read_bytes()
    if b"800 600" not in b1[:32] or b"800 600" not in b2[:32]:
        raise RuntimeError("Expected 800x600 PPM screendumps from interactive desktop")
    if b1 == b2:
        raise RuntimeError("Expected interactive mouse drag & typing to change 800x600 desktop framebuffer")

    mouse_line = next((l for l in lines if l.startswith("mouse: ps2 irq12 enabled")), "")
    exit_line = next((l for l in lines if l.startswith("desktop: exit ")), "")
    if not mouse_line or not exit_line:
        raise RuntimeError("Missing mouse IRQ12 or desktop exit telemetry:\n" + "\n".join(lines[-25:]))

    m_exit = re.search(r"pkts=(\d+) drags=(\d+) keys=(\d+) focused=(\d+)", exit_line)
    if not m_exit or int(m_exit[1]) < 5 or int(m_exit[2]) < 1 or int(m_exit[3]) < 3 or int(m_exit[4]) != 1:
        raise RuntimeError(f"Expected live mouse packets, window drag, focus=1, and keys>=3, got: {exit_line!r}")

    fs_lines = [l for l in lines if l.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=360 pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError("Desktop test failed or leaked pages:\n" + "\n".join(lines[-25:]))

    print(
        f"QEMU Interactive 800x600 Desktop (PS/2 Mouse + Drag + Focus + 8x8 Font): "
        f"{exit_line} | pages={boot_m[1]}/{done_m[1]}"
    )
