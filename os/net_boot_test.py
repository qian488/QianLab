"""Verify R19 end-to-end pipeline: VirtIO-Net UDP fetch -> Unified VFS / QianFS v2 -> Cold-Reboot exec & Ring-3 VM."""

from pathlib import Path
import os
import re
import socket
import stat
import struct
import subprocess
import threading

import fs_test


ROOT = Path(__file__).resolve().parents[1]
USERLAND = ROOT / "os" / "userland"
USERLAND_TARGET = ROOT / "os" / "target" / "userland"
SECTOR = 512
SECTORS = 512  # 256 KiB VirtIO-Blk disk
COMET_MASKS = "0,8,8,16,0,4,4,0,8,0,0,0,8,0,4,0"
COMET_FINAL_HASH = "d24ada7e"


def build_cli():
    subprocess.run(
        ["cargo", "build", "--locked", "-p", "qian-cli"],
        cwd=ROOT,
        check=True,
    )
    return ROOT / "target" / "debug" / ("qian.exe" if os.name == "nt" else "qian")


def build_userland():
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
    return (out / "sh").read_bytes(), (out / "vm").read_bytes()


def build_native_elf(cli, linker, folder):
    src = folder / "fib.qian"
    src.write_text(
        "fn fib(n) { if n <= 1 { return n; } return fib(n - 1) + fib(n - 2); } print(fib(10));\n",
        encoding="utf-8",
    )
    asm = folder / "fib.asm"
    subprocess.run(
        [str(cli), "native", str(src), "-o", str(asm), "--target", "qian-os-elf"],
        cwd=ROOT,
        check=True,
    )
    return fs_test.link_program(linker, folder, "fib", asm)


def build_comet_qbc(cli, folder):
    qbc = folder / "comet.qbc"
    subprocess.run(
        [str(cli), "compile", str(ROOT / "examples" / "comet.qian"), "-o", str(qbc)],
        cwd=ROOT,
        check=True,
    )
    return qbc.read_bytes()


def run_boot(image, folder, name, entries, vdisk, qemu_monitor, wait_for, *, virtio_net):
    archive = fs_test.write_entries(folder / f"{name}.cpio", entries)
    boot = folder / f"{name}.img"
    boot.write_bytes(image(archive).read_bytes())
    with qemu_monitor(
        boot,
        folder / f"{name}.log",
        folder / f"{name}.stderr.log",
        virtio_drive=vdisk,
        virtio_net=virtio_net,
        persistent_data=True,
    ) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "sh: script error")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, f"waiting for QianOS 2.0 net-boot {name}", timeout=25)
    return lines


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = Path(target_dir) / "net-boot" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)

    cli = build_cli()
    sh_elf, vm_elf = build_userland()
    native_elf = build_native_elf(cli, linker, folder)
    comet_qbc = build_comet_qbc(cli, folder)

    assets = {
        "native.elf": native_elf,
        "comet.qbc": comet_qbc,
    }
    served_chunks = {"native.elf": 0, "comet.qbc": 0}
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
            text = data.decode("ascii", errors="ignore").strip()
            parts = text.split()
            if len(parts) == 3 and parts[0] == "GET" and parts[1] in assets:
                name = parts[1]
                offset = int(parts[2])
                blob = assets[name]
                chunk = blob[offset:offset + 512]
                if chunk:
                    served_chunks[name] += 1
                pkt = b"QK" + struct.pack("<IH", offset, len(chunk)) + chunk
                sock.sendto(pkt, addr)

    worker = threading.Thread(target=server_loop, daemon=True)
    worker.start()

    vdisk = folder / "net-boot-qfs.img"
    vdisk.write_bytes(bytes(SECTORS * SECTOR))
    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    file_mode = stat.S_IFREG | 0o644

    try:
        rc1 = (
            "mount format\n"
            "ping 10.0.2.2\n"
            "mkdir /bin\n"
            "mkdir /games\n"
            f"fetch {host_port} native.elf /disk/bin/native.elf\n"
            f"fetch {host_port} comet.qbc /disk/games/comet.qbc\n"
            "ls /bin\n"
            "ls /games\n"
            "output 191\n"
            "exit\n"
        ).encode("ascii")
        lines1 = run_boot(
            image,
            folder,
            "boot1-provision",
            [
                ("bin", dir_mode, b""),
                ("bin/init", exe_mode, sh_elf),
                ("etc", dir_mode, b""),
                ("etc/rc.sh", file_mode, rc1),
            ],
            vdisk,
            qemu_monitor,
            wait_for,
            virtio_net=True,
        )
    finally:
        stop_event.set()
        sock.close()
        worker.join(timeout=2)

    fs1 = [l for l in lines1 if l.startswith("fs: ")]
    b1 = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs1[0])
    d1 = re.fullmatch(r"fs: complete status=0 output=191 pages=(\d+)", fs1[1])
    if not b1 or not d1 or b1[1] != d1[1]:
        raise RuntimeError("Boot 1 provisioning failed or leaked pages:\n" + "\n".join(lines1[-25:]))
    if not any("sh: fetch ok remote=native.elf dest=/disk/bin/native.elf" in l for l in lines1):
        raise RuntimeError("Boot 1 did not fetch native.elf")
    if not any("sh: fetch ok remote=comet.qbc dest=/disk/games/comet.qbc" in l for l in lines1):
        raise RuntimeError("Boot 1 did not fetch comet.qbc")

    # Boot 2: Cold reboot with NO network device; run fetched native.elf & comet.qbc strictly from QianFS!
    rc2 = (
        "mount\n"
        "exec /disk/bin/native.elf\n"
        f"play /disk/games/comet.qbc {COMET_MASKS}\n"
        "output 192\n"
        "exit\n"
    ).encode("ascii")
    lines2 = run_boot(
        image,
        folder,
        "boot2-offline-exec",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, sh_elf),
            ("bin/vm", exe_mode, vm_elf),
            ("etc", dir_mode, b""),
            ("etc/rc.sh", file_mode, rc2),
        ],
        vdisk,
        qemu_monitor,
        wait_for,
        virtio_net=False,
    )

    fs2 = [l for l in lines2 if l.startswith("fs: ")]
    b2 = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs2[0])
    d2 = re.fullmatch(r"fs: complete status=0 output=192 pages=(\d+)", fs2[1])
    if not b2 or not d2 or b2[1] != d2[1]:
        raise RuntimeError("Boot 2 offline execution failed or leaked pages:\n" + "\n".join(lines2[-25:]))
    if not any("sh: exec path=/disk/bin/native.elf status=0" in l for l in lines2):
        raise RuntimeError("Boot 2 did not execute /disk/bin/native.elf cleanly")
    if not any(f"console: frame=16 buttons=0 hash={COMET_FINAL_HASH}" in l for l in lines2):
        raise RuntimeError("Boot 2 Comet Dash frame hash did not match cross-runtime ground truth")

    print(
        f"QEMU QianOS 2.0 net-boot: VirtIO-Net UDP fetched native.elf ({len(native_elf)} B) + "
        f"comet.qbc ({len(comet_qbc)} B) -> QianFS v2 -> offline cold-reboot exec & VM verified "
        f"(hash={COMET_FINAL_HASH}, pages={b1[1]}/{b2[1]})"
    )
