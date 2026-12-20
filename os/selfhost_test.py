"""Verify R26 In-OS Self-Hosted Modern Qian Compiler (/bin/qianc) compiling & running Comet Dash inside QianOS."""

from pathlib import Path
import os
import re
import stat
import subprocess

import fs_test
import net_boot_test


ROOT = Path(__file__).resolve().parents[1]
USERLAND = ROOT / "os" / "userland"
USERLAND_TARGET = ROOT / "os" / "target" / "userland"
SECTOR = 512
SECTORS = 512
COMET_MASKS = net_boot_test.COMET_MASKS
COMET_FINAL_HASH = net_boot_test.COMET_FINAL_HASH


def build_userland_selfhost():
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
        (out / "qianc").read_bytes(),
        (out / "vm").read_bytes(),
    )


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    del linker
    folder = Path(target_dir) / "selfhost" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)

    sh_elf, qianc_elf, vm_elf = build_userland_selfhost()
    comet_src = (ROOT / "examples" / "comet.qian").read_bytes()

    vdisk = folder / "selfhost-qfs.img"
    vdisk.write_bytes(bytes(SECTORS * SECTOR))
    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    file_mode = stat.S_IFREG | 0o644

    # Inside QianOS: copy real comet.qian source onto QianFS, compile it with Ring-3 /bin/qianc
    # directly into /disk/bin/comet.qbc, then execute it on Ring-3 /bin/vm and verify exact hash!
    rc = (
        "mount format\n"
        "mkdir /src\n"
        "mkdir /bin\n"
        "cp /src/comet.qian /disk/src/comet.qian\n"
        "exec /bin/qianc /disk/src/comet.qian /disk/bin/comet.qbc\n"
        f"play /disk/bin/comet.qbc {COMET_MASKS}\n"
        "output 260\n"
        "exit\n"
    ).encode("ascii")

    archive = fs_test.write_entries(
        folder / "selfhost.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, sh_elf),
            ("bin/qianc", exe_mode, qianc_elf),
            ("bin/vm", exe_mode, vm_elf),
            ("etc", dir_mode, b""),
            ("etc/rc.sh", file_mode, rc),
            ("src", dir_mode, b""),
            ("src/comet.qian", file_mode, comet_src),
        ],
    )
    boot = folder / "selfhost.img"
    boot.write_bytes(image(archive).read_bytes())

    with qemu_monitor(
        boot,
        folder / "serial.log",
        folder / "qemu.stderr.log",
        virtio_drive=vdisk,
        persistent_data=True,
    ) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "sh: script error", "qianc: panic", "vm: panic")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for QianOS self-hosted /bin/qianc compile + run", timeout=25)

    fs_lines = [l for l in lines if l.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=260 pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError("Self-host test failed or leaked pages:\n" + "\n".join(lines[-25:]))

    comp_line = next((l for l in lines if l.startswith("qianc: compiled ")), "")
    if not comp_line:
        raise RuntimeError("Missing qianc compiled log line")
    if not any(f"console: frame=16 buttons=0 hash={COMET_FINAL_HASH}" in l for l in lines):
        raise RuntimeError("In-OS compiled comet.qbc frame hash did not match cross-runtime ground truth")

    print(
        f"QEMU QianOS Self-Hosted Compiler: /bin/qianc compiled examples/comet.qian ({len(comet_src)} B) "
        f"inside QianOS -> QianFS v2 -> Ring-3 /bin/vm verified (hash={COMET_FINAL_HASH}, pages={boot_m[1]}/{done_m[1]})"
    )
