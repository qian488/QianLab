"""Verify R31 True In-OS Native Bootstrap (/bin/qiancc -> native x86-64 ELF64 -> Ring-3 exec, zero NASM/ld)."""

import os
from pathlib import Path
import re
import stat
import subprocess

import fs_test


ROOT = Path(__file__).resolve().parents[1]
USERLAND = ROOT / "os" / "userland"
USERLAND_TARGET = ROOT / "os" / "target" / "userland"
SECTOR = 512
SECTORS = 512

BOOTSTRAP_QIAN = """
fn fib(n) {
  if n <= 1 { return n; }
  return fib(n - 1) + fib(n - 2);
}

let acc = 0;
let i = 0;
let limit = 100 + 200 * 10;
while i < limit {
  acc = acc + i + 0;
  i = i + 1;
}
print(acc + fib(14));
""".encode("utf-8")
EXPECTED_OUTPUT = sum(range(2100)) + 377  # 2204327


def build_userland_bootstrap():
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
    return (out / "sh").read_bytes(), (out / "qiancc").read_bytes()


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    del linker
    folder = Path(target_dir) / "bootstrap" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)

    sh_elf, qiancc_elf = build_userland_bootstrap()
    vdisk = folder / "bootstrap-qfs.img"
    vdisk.write_bytes(bytes(SECTORS * SECTOR))

    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    file_mode = stat.S_IFREG | 0o644

    # Boot 1: Inside QianOS, compile /disk/src/bench.qian directly to native x86-64 ELF64
    # (/disk/bin/bench.elf) using Ring-3 /bin/qiancc (no NASM, no linker!), then chain-exec it!
    rc = (
        "mount format\n"
        "mkdir /src\n"
        "mkdir /bin\n"
        "cp /src/bench.qian /disk/src/bench.qian\n"
        "exec /bin/qiancc /disk/src/bench.qian /disk/bin/bench.elf\n"
        "chain /disk/bin/bench.elf\n"
    ).encode("ascii")

    archive = fs_test.write_entries(
        folder / "bootstrap.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, sh_elf),
            ("bin/qiancc", exe_mode, qiancc_elf),
            ("src", dir_mode, b""),
            ("src/bench.qian", file_mode, BOOTSTRAP_QIAN),
            ("etc", dir_mode, b""),
            ("etc/rc.sh", file_mode, rc),
        ],
    )
    boot = folder / "bootstrap.img"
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
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "qiancc: panic", "process: fault ")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for in-OS /bin/qiancc native ELF bootstrap", timeout=20)

    qiancc_line = next((l for l in lines if l.startswith("qiancc: native-elf ")), "")
    if not qiancc_line or "folded=" not in qiancc_line:
        raise RuntimeError("Missing qiancc native-elf compilation log:\n" + "\n".join(lines[-25:]))

    fs_lines = [l for l in lines if l.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(rf"fs: complete status=0 output={EXPECTED_OUTPUT} pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError(
            f"Bootstrap native ELF output mismatch (expected {EXPECTED_OUTPUT}) or page leak:\n"
            + "\n".join(lines[-25:])
        )

    print(
        f"QEMU Native Self-Bootstrap (/bin/qiancc -> ELF64 -> Ring-3 exec): "
        f"{qiancc_line} | output={EXPECTED_OUTPUT} | pages={boot_m[1]}/{done_m[1]}"
    )
