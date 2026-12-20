"""Build and exercise the BIOS disk image using the host toolchain and QEMU."""

import argparse
from contextlib import contextmanager
from functools import partial
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time

import async_disk_test
import atomic_lock_test
import advanced_test
import bootstrap_test
import buddy_signal_test
import computer_test
import descriptor_test
import desktop_test
import distro_test
import dynlink_test
import elf_test
import exec_test
import execution_test
import file_cache_budget_test
import file_mapping_test
import fork_test
import fs_test
import futex_test
import httpd_test
import hw_modern_test
import io_scheduling_test
import keyboard_test
import memory_pressure_test
import mixed_pressure_test
import native_opt_test
import net_boot_test
import page_reclaim_policy_test
import paging_test
import pipe_test
import poll_test
import pressure_scheduling_test
import process_test
import qfs_test
import reactor_test
import runtime_disk_test
import scheduler_test
import security_net_test
import selfhost_test
import shmem_test
import smp_concurrency_test
import smp_httpd_test
import smp_performance_test
import smp_locality_bench
import smp_locality_test
import smp_qfs_test
import smp_scaling_bench
import smp_scaling_test
import uefi_test
import smp_scheduler_test
import smp_r12_test
import smp_test
import storage_test
import swap_in_scheduling_test
import sync_test
import tcp_http_test
import timed_futex_test
import virtio_blk_test
import virtio_net_test
import vmem_test


HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
TARGET = "x86_64-unknown-none"
TARGET_DIR = HERE / "target"
IMAGE = TARGET_DIR / "os.img"
CONSOLE_IMAGE = TARGET_DIR / "console.img"
REPLAY_IMAGE = TARGET_DIR / "replay.img"
MEMORY_IMAGE = TARGET_DIR / "memory.img"
NATIVE_IMAGE = TARGET_DIR / "native.img"
SCHEDULER_IMAGE = TARGET_DIR / "scheduler.img"
ADVANCED_IMAGE = TARGET_DIR / "advanced.img"
ELF_IMAGE = TARGET_DIR / "elf.img"
INITRAMFS_IMAGE = TARGET_DIR / "initramfs.img"
DEFAULT_CARTRIDGE = HERE.parent / "examples" / "lantern.qian"
BOOT_LINES = (
    "Hello OS",
    "qian-kernel-lab: booted",
    "qian-vm: result 42",
    "framebuffer: 320x200 ready",
    "interrupt: timer tick",
)


def capture(*command):
    return subprocess.check_output(command, cwd=HERE, encoding="utf-8").strip()


def check(require_qemu):
    required = {
        "cargo": "install stable Rust with rustup",
        "rustc": "install stable Rust with rustup",
        "nasm": "install NASM and add it to PATH",
    }
    if require_qemu:
        required["qemu-system-x86_64"] = "install QEMU and add it to PATH"
    missing = [f"{tool}: {hint}" for tool, hint in required.items() if not shutil.which(tool)]
    if not missing:
        target_lib = Path(capture("rustc", "--print", "target-libdir", "--target", TARGET))
        if not any(target_lib.glob("libcore-*.rlib")):
            missing.append(f"Rust target {TARGET}: rustup target add {TARGET}")
        sysroot = Path(capture("rustc", "--print", "sysroot"))
        host = next(line.removeprefix("host: ") for line in capture("rustc", "-vV").splitlines()
                    if line.startswith("host: "))
        objcopy = sysroot / "lib" / "rustlib" / host / "bin" / (
            "llvm-objcopy.exe" if os.name == "nt" else "llvm-objcopy"
        )
        if not objcopy.is_file():
            missing.append("llvm-objcopy: rustup component add llvm-tools")
    if missing:
        raise RuntimeError("QEMU lab dependencies are missing\n  " + "\n  ".join(missing))
    return objcopy


def build(release, objcopy, cartridge=None, replay=None, memory_lab=False, native_programs=None,
          scheduler_lab=False, keyboard_case=None, elf_programs=None, elf_failure_test=False,
          initramfs=None, advanced_lab=False, smp_lab=False, smp_scheduler_lab=False,
          smp_concurrent_default=False, smp_performance_lab=False, smp_balanced_default=False,
          save=None):
    profile = "release" if release else "debug"
    image = CONSOLE_IMAGE if cartridge else IMAGE
    if replay:
        image = REPLAY_IMAGE
    if memory_lab:
        image = MEMORY_IMAGE
    if native_programs is not None:
        image = NATIVE_IMAGE
    if scheduler_lab:
        image = SCHEDULER_IMAGE
    if advanced_lab:
        image = ADVANCED_IMAGE
    if keyboard_case is not None:
        image = TARGET_DIR / f"keyboard-{keyboard_case}.img"
    if elf_programs is not None:
        image = ELF_IMAGE
    if initramfs is not None:
        if not 0 < initramfs.stat().st_size <= 512 * 1024:
            raise RuntimeError("Initramfs archive must contain 1 to 524288 bytes")
        image = INITRAMFS_IMAGE
    if smp_scheduler_lab:
        if initramfs is None:
            raise RuntimeError("SMP scheduling requires an initramfs with user tasks")
        image = TARGET_DIR / "smp-scheduler.img"
    elif smp_lab:
        image = TARGET_DIR / "smp.img"
    environment = os.environ.copy()
    environment.pop("QIAN_OS_CARTRIDGE", None)
    environment.pop("QIAN_OS_REPLAY", None)
    environment.pop("QIAN_OS_SAVE", None)
    environment.pop("QIAN_OS_MEMORY", None)
    environment.pop("QIAN_OS_NATIVE_PROGRAMS", None)
    environment.pop("QIAN_OS_SCHEDULER", None)
    environment.pop("QIAN_OS_ADVANCED", None)
    environment.pop("QIAN_OS_KEYBOARD_CASE", None)
    environment.pop("QIAN_OS_ELF_PROGRAMS", None)
    environment.pop("QIAN_OS_ELF_FAILURE_TEST", None)
    environment.pop("QIAN_OS_INITRAMFS", None)
    environment.pop("QIAN_OS_SMP", None)
    environment.pop("QIAN_OS_SMP_SCHEDULER", None)
    environment.pop("QIAN_OS_SMP_CONCURRENT", None)
    environment.pop("QIAN_OS_SMP_PERFORMANCE", None)
    environment.pop("QIAN_OS_SMP_BALANCED", None)
    if smp_scheduler_lab:
        environment["QIAN_OS_SMP_SCHEDULER"] = "1"
    if smp_concurrent_default:
        environment["QIAN_OS_SMP_CONCURRENT"] = "1"
    if smp_performance_lab:
        environment["QIAN_OS_SMP_PERFORMANCE"] = "1"
    if smp_balanced_default:
        environment["QIAN_OS_SMP_BALANCED"] = "1"
    if smp_lab:
        environment["QIAN_OS_SMP"] = "1"
    if cartridge:
        environment["QIAN_OS_CARTRIDGE"] = str(cartridge)
    if replay:
        environment["QIAN_OS_REPLAY"] = ",".join(map(str, replay))
    if save is not None:
        environment["QIAN_OS_SAVE"] = save
    if memory_lab:
        environment["QIAN_OS_MEMORY"] = "1"
    if native_programs is not None:
        environment["QIAN_OS_NATIVE_PROGRAMS"] = str(native_programs)
    if scheduler_lab:
        environment["QIAN_OS_SCHEDULER"] = "1"
    if advanced_lab:
        environment["QIAN_OS_ADVANCED"] = "1"
    if keyboard_case is not None:
        environment["QIAN_OS_KEYBOARD_CASE"] = keyboard_case
    if elf_programs is not None:
        environment["QIAN_OS_ELF_PROGRAMS"] = str(elf_programs)
    if elf_failure_test:
        environment["QIAN_OS_ELF_FAILURE_TEST"] = "1"
    if initramfs is not None:
        environment["QIAN_OS_INITRAMFS"] = str(initramfs.resolve())
    # Cargo passes trailing rustc arguments only to the kernel binary. The host
    # compiler and build scripts keep their normal linker configuration.
    command = ["cargo", "rustc", "--locked", "--target", TARGET, "--target-dir", str(TARGET_DIR)]
    if release:
        command.append("--release")
    command += ["--", "-C", f"link-arg=-T{HERE / 'kernel.ld'}", "-C", "relocation-model=static"]
    subprocess.run(command, cwd=HERE, env=environment, check=True)
    artifacts = TARGET_DIR / TARGET / profile
    kernel = artifacts / "kernel.bin"
    subprocess.run([objcopy, "-O", "binary", artifacts / "qian-kernel-lab", kernel], check=True)
    data = kernel.read_bytes()
    sectors = (len(data) + 511) // 512
    if not 1 <= sectors <= (0x1e0000 - 0x100000) // 512:
        raise RuntimeError(f"Kernel size {len(data)} bytes exceeds the Stage-2 high-memory window")
    boot = artifacts / "boot.bin"
    stage2 = artifacts / "stage2.bin"
    subprocess.run(["nasm", "-f", "bin", "-o", boot, HERE / "boot.asm"], check=True)
    subprocess.run(["nasm", "-f", "bin", f"-DKERNEL_SECTORS={sectors}", "-o", stage2,
                    HERE / "stage2.asm"], check=True)
    sector = boot.read_bytes()
    stage2_bytes = stage2.read_bytes()
    if len(sector) != 512 or sector[-2:] != b"\x55\xaa":
        raise RuntimeError("Invalid BIOS boot sector")
    if len(stage2_bytes) != 1024:
        raise RuntimeError("Invalid Stage-2 boot loader size")
    disk = image.with_suffix(".img.tmp")
    # LBA 0: Stage 1 MBR, LBA 1..2: Stage 2 high-memory loader, LBA 3..: kernel image.
    with disk.open("wb") as stream:
        stream.write(sector)
        stream.write(stage2_bytes)
        stream.write(data)
        stream.truncate(2 * 1024 * 1024)
    disk.replace(image)
    print(f"Boot image {image} ({sectors} kernel sectors)", flush=True)
    return image


def qemu_args(image, memory_mib=32, *, data_drive=None, virtio_drive=None, virtio_net=False,
              net_hostfwd=None, persistent_data=False, cpus=1, threaded_tcg=False,
              explicit_topology=False):
    # QEMU treats a comma inside a -drive value as a separator unless doubled.
    image = str(image).replace(",", ",,")
    boot_drive = f"format=raw,file={image}" + (",snapshot=on" if persistent_data else "")
    machine = ["-machine", "pc", "-accel", "tcg,thread=multi"] if threaded_tcg else [
        "-machine", "pc,accel=tcg",
    ]
    topology = f"cpus={cpus},sockets=1,cores={cpus},threads=1" if explicit_topology or cpus > 2 else str(cpus)
    command = ["qemu-system-x86_64", *machine, "-m", f"{memory_mib}M",
               "-smp", topology, "-drive", boot_drive, "-boot", "c", "-no-reboot"]
    if not persistent_data:
        command += ["-snapshot"]
    if isinstance(data_drive, dict):
        block = {"driver": "raw", "node-name": "qian-data", "file": data_drive}
        command += ["-blockdev", json.dumps(block),
                    "-device", "ide-hd,drive=qian-data,bus=ide.1,unit=0,werror=report"]
    elif data_drive is not None:
        filename = str(data_drive).replace(",", ",,")
        command += ["-drive", f"if=ide,index=2,media=disk,format=raw,file={filename}"]
    if virtio_drive is not None:
        filename = str(virtio_drive).replace(",", ",,")
        command += [
            "-drive", f"if=none,id=qian-vblk,format=raw,file={filename}",
            "-device", "virtio-blk-pci,drive=qian-vblk,disable-modern=on",
        ]
    if virtio_net:
        netdev = "user,id=qian-net"
        if net_hostfwd:
            netdev += f",hostfwd={net_hostfwd}"
        command += [
            "-netdev", netdev,
            "-device", "virtio-net-pci,netdev=qian-net,disable-modern=on,mac=52:54:00:12:34:56",
        ]
    return command


def wait_for(predicate, process, detail, *, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"QEMU exited with status {process.returncode} while {detail}")
        value = predicate()
        if value:
            return value
        time.sleep(0.04)
    raise RuntimeError(f"Timed out while {detail}")


def qmp_command(connection, name, arguments=None):
    command = {"execute": name}
    if arguments is not None:
        command["arguments"] = arguments
    connection.write(json.dumps(command).encode() + b"\n")
    connection.flush()
    while line := connection.readline():
        response = json.loads(line)
        if "error" in response:
            raise RuntimeError(f"QMP {name} failed: {response['error']}")
        if "return" in response:
            return response["return"]
    raise RuntimeError(f"QMP disconnected during {name}")


def image_pixels(file):
    header = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", file)
    if not header:
        raise RuntimeError("QEMU did not produce a raw RGB PPM screenshot")
    width, height = map(int, header.groups())
    if (width, height) not in ((320, 200), (640, 400), (640, 200)):
        raise RuntimeError(f"Unexpected QEMU screenshot dimensions {width}x{height}")
    rgb = file[header.end():]
    if len(rgb) != width * height * 3:
        raise RuntimeError("QEMU screenshot has incomplete pixel data")

    def pixel(x, y):
        index = ((y * height // 200) * width + x * width // 320) * 3
        return rgb[index:index + 3]

    return pixel


@contextmanager
def qemu_monitor(image, serial, errors, memory_mib=32, *, deterministic=False,
                 data_drive=None, virtio_drive=None, virtio_net=False, net_hostfwd=None,
                 persistent_data=False, cpus=1, record_profile=None, threaded_tcg=False,
                 explicit_topology=False):
    with socket.socket() as reserved:
        reserved.bind(("127.0.0.1", 0))
        port = reserved.getsockname()[1]
    serial.write_text("", encoding="utf-8")
    command = qemu_args(image, memory_mib, data_drive=data_drive, virtio_drive=virtio_drive,
                        virtio_net=virtio_net, net_hostfwd=net_hostfwd,
                        persistent_data=persistent_data, cpus=cpus,
                        threaded_tcg=threaded_tcg, explicit_topology=explicit_topology) + [
        "-display", "none", "-serial", "file:" + str(serial), "-monitor", "none",
        "-qmp", f"tcp:127.0.0.1:{port},server=on,wait=off",
    ]
    if deterministic:
        command += ["-icount", "shift=3,sleep=off"]
    if record_profile is not None:
        disk_path = data_drive
        while isinstance(disk_path, dict):
            disk_path = disk_path.get("image", disk_path.get("filename"))
        run = {"profile": record_profile, "command": command,
               "boot_sha256": hashlib.sha256(image.read_bytes()).hexdigest()}
        if disk_path is not None:
            run["data_sha256"] = hashlib.sha256(Path(disk_path).read_bytes()).hexdigest()
        serial.with_suffix(".run.json").write_text(json.dumps(run, indent=2) + "\n", encoding="utf-8")
    hidden = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0
    with errors.open("wb") as err, subprocess.Popen(command, stderr=err, creationflags=hidden) as process:
        try:
            def connect():
                try:
                    return socket.create_connection(("127.0.0.1", port), timeout=2)
                except ConnectionRefusedError:
                    return None

            def logs():
                return serial.read_text(encoding="utf-8", errors="replace")

            with wait_for(connect, process, "connecting to QMP") as channel, channel.makefile("rwb") as qmp:
                channel.settimeout(15)
                greeting = json.loads(qmp.readline())
                if "QMP" not in greeting:
                    raise RuntimeError("Invalid QMP greeting")
                qmp_command(qmp, "qmp_capabilities")
                yield qmp, process, logs
        except (RuntimeError, OSError, ValueError) as error:
            raise RuntimeError(f"{error}\nSerial log: {serial}\nQEMU errors: {errors}") from error
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()


def smoke_once(image, run, release, cartridge):
    folder = TARGET_DIR / "smoke" / ("release" if release else "debug")
    if cartridge:
        folder /= "console"
    folder.mkdir(parents=True, exist_ok=True)
    serial = folder / f"run-{run}.log"
    errors = folder / f"run-{run}.stderr.log"
    before = folder / f"run-{run}-before.ppm"
    after = folder / f"run-{run}-after.ppm"
    with qemu_monitor(image, serial, errors) as (qmp, process, logs):
        if cartridge:
            smoke_console(qmp, process, logs, before, after)
        else:
            smoke_demo(qmp, process, logs, before, after)
    evidence = ("cartridge, PIT, PS/2 held keys and 10x VGA display" if cartridge
                else "BIOS boot, Qian VM, timer, keyboard, framebuffer and exception")
    print(f"Cold start {run} passed {evidence}")


def smoke_demo(qmp, process, logs, before, after):
    def send_key(name):
        qmp_command(qmp, "send-key", {"keys": [{"type": "qcode", "data": name}]})

    wait_for(lambda: set(BOOT_LINES).issubset(logs().splitlines()), process,
             "waiting for BIOS, VM, VGA and timer output")
    qmp_command(qmp, "screendump", {"filename": str(before)})
    send_key("right")
    wait_for(lambda: "keyboard: x=160 y=92 color=12" in logs(), process,
             "waiting for the right arrow IRQ")
    send_key("spc")
    wait_for(lambda: "keyboard: x=160 y=92 color=14" in logs(), process,
             "waiting for the spacebar IRQ")
    qmp_command(qmp, "screendump", {"filename": str(after)})
    start_pixel = image_pixels(before.read_bytes())
    end_pixel = image_pixels(after.read_bytes())
    if (start_pixel(154, 96) == start_pixel(10, 10)
            or end_pixel(154, 96) != end_pixel(10, 10)
            or end_pixel(164, 96) in (end_pixel(10, 10), start_pixel(164, 96))):
        raise RuntimeError("Framebuffer did not show the expected movement and color change")
    send_key("a")
    wait_for(lambda: "keyboard: x=152 y=92 color=14" in logs(), process,
             "waiting for the A key IRQ")
    send_key("f1")
    wait_for(lambda: "exception: vector=6 error=0x0 rip=0x" in logs(), process,
             "waiting for the invalid-opcode exception")


FRAME_LINE = re.compile(r"^console: frame=(\d+) buttons=(\d+) hash=([0-9a-f]{8})$", re.MULTILINE)
CONSOLE_PALETTE = [
    0x000000, 0x0000AA, 0x00AA00, 0x00AAAA, 0xAA0000, 0xAA00AA, 0xAA5500, 0xAAAAAA,
    0x555555, 0x5555FF, 0x55FF55, 0x55FFFF, 0xFF5555, 0xFF55FF, 0xFFFF55, 0xFFFFFF,
]


def console_pixels(screenshot):
    pixel = image_pixels(screenshot.read_bytes())
    colors = []
    for y in range(0, 200, 10):
        for x in range(0, 320, 10):
            rgb = pixel(x, y)
            if rgb != pixel(x + 9, y + 9):
                raise RuntimeError("VGA screenshot did not scale all logical pixels to 10x10")
            # The VGA DAC exposes 6-bit channel levels, so QEMU's 8-bit output
            # can differ from the cartridge palette by a few RGB units.
            rounded = bytes(((channel + 42) // 85) * 85 for channel in rgb)
            color = int.from_bytes(rounded, "big")
            if color not in CONSOLE_PALETTE or any(abs(a - b) > 3 for a, b in zip(rgb, rounded)):
                raise RuntimeError(f"VGA returned a color outside the console palette: {rgb.hex()}")
            colors.append(CONSOLE_PALETTE.index(color))
    return colors


def console_logs(logs):
    data = logs()
    for line in data.splitlines():
        if line.startswith(("console: error", "kernel panic:", "memory: error", "exception:")):
            raise RuntimeError(line)
    return data


def memory_test(image, release):
    runs = ((32, "f2", 0x40001000, 0, "memory: probing unmapped"),
            (64, "f3", 0x10000, 5, "user: probing supervisor address"),
            (32, "f4", 0x40004000, 7, "user: probing read-only address"),
            (32, "f5", 0x40004000, 0x15, "user: probing non-executable address"))
    folder = TARGET_DIR / "memory" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    pages = {}
    for ram, key, address, error, marker in runs:
        name = f"{ram}m-{key}"
        with qemu_monitor(image, folder / f"{name}.log", folder / f"{name}.stderr.log", ram) as (
                qmp, process, logs):
            def ready():
                data = console_logs(logs)
                return data if "memory: lab ready" in data.splitlines() else None

            data = wait_for(ready, process, "waiting for the memory and ring 3 lab")
            counts = re.search(r"^memory: pages=(\d+) cr3=(0x[0-9a-f]+)$", data, re.MULTILINE)
            alias = re.search(r"^memory: alias frame=(0x[0-9a-f]+) a=(0x[0-9a-f]+) "
                              r"b=(0x[0-9a-f]+) value=0x5149414e4d454d31$", data, re.MULTILINE)
            isolation = re.search(r"^user: isolated address=0x40004000 roots=(0x[0-9a-f]+),"
                                  r"(0x[0-9a-f]+) exits=7,7$", data, re.MULTILINE)
            writes = re.findall(r"^user: write_byte=(0x[0-9a-f]+)$", data, re.MULTILINE)
            if (not counts or not alias or not isolation or writes != ["0x41", "0x42"]
                    or isolation[1] == isolation[2] or int(alias[1], 16) < 0x200000
                    or int(counts[2], 16) == 0x1000 or int(counts[2], 16) % 4096
                    or alias.group(2, 3) != ("0x40000000", "0x40001000")
                    or f"memory: recycled frame={alias[1]}" not in data.splitlines()):
                raise RuntimeError("Memory lab did not confirm paging, alias reuse and ring 3 isolation")
            count = int(counts[1])
            if pages.setdefault(ram, count) != count:
                raise RuntimeError(f"E820 page count changed between boots with {ram} MiB")
            qmp_command(qmp, "send-key", {"keys": [{"type": "qcode", "data": key}]})

            def fault():
                output = logs()
                for line in output.split("\n")[:-1]:
                    if line.startswith(("memory: error", "kernel panic:")):
                        raise RuntimeError(line)
                    if line.startswith("exception:") and re.fullmatch(
                            rf"exception: vector=14 error={error:#x} rip=0x[0-9a-f]+ cr2={address:#x}",
                            line):
                        if marker not in output:
                            raise RuntimeError("Page fault occurred before the expected probe")
                        if key == "f2":
                            return True
                        recovered = f"user: recovered vector=14 pages={count}->{count}"
                        if "user: follow-up passed" in output.splitlines():
                            if recovered not in output.splitlines():
                                raise RuntimeError("User fault recovery did not restore available pages")
                            return True
                        return None
                    if line.startswith("exception:"):
                        raise RuntimeError(line)
                return None

            wait_for(fault, process, f"waiting for page fault at {address:#x}")
            print(f"QEMU {ram} MiB ({key.upper()}): {count} pages, ring 3 isolation, "
                  f"#PF error={error:#x} CR2={address:#x}")
    if not 0 < pages[32] < pages[64]:
        raise RuntimeError(f"Usable E820 page count did not grow with RAM: {pages}")


def native_test(objcopy, release, source, linux):
    host_target = ROOT / "target"
    subprocess.run(["cargo", "build", "--locked", "--manifest-path", ROOT / "Cargo.toml",
                    "--target-dir", host_target, "-p", "qian-cli"], cwd=ROOT, check=True)
    cli = host_target / "debug" / ("qian.exe" if os.name == "nt" else "qian")
    cases = []
    payload = bytearray()
    with tempfile.TemporaryDirectory(prefix="qian-native-test-") as scratch:
        folder = Path(scratch)
        if source is not None:
            inputs = [source]
        else:
            inputs = [ROOT / "crates/qian-cli/tests/fixtures/native-sum.qian"]
            extra = {
                "negative": "let x = -4; if x < -3 { print(x * 2 - 1); } else { print(0); }",
                "minimum": "print(-9223372036854775807 - 1);",
                "division": "print(-43 / 5);",
                "div-zero": "print(10 / 0);",
                "div-overflow": "print((-9223372036854775807 - 1) / -1);",
                "call-args": "fn mix(a, b, c) { return (a * b + c) / 2; } print(mix(7, -3, 5));",
                "recursion-gcd": "fn gcd(a, b) { if b == 0 { return a; } let q = a / b; return gcd(b, a - q * b); } print(gcd(1071, 462));",
                "recursion-fib": "fn fib(n) { if n <= 1 { return n; } return fib(n - 1) + fib(n - 2); } print(fib(10));",
                "recursion-depth-ok": "fn deep(n) { if n == 0 { return 0; } return deep(n - 1) + 1; } print(deep(30));",
                "call-depth": "fn inf(n) { return inf(n + 1); } print(inf(0));",
                "overflow": "print(9223372036854775807 + 1);",
                "discard-output": "print(1); 9223372036854775807 + 1;",
                "budget": "while true {}",
                "no-output": "let x = 55;",
            }
            for name, text in extra.items():
                path = folder / f"{name}.qian"
                path.write_text(text, encoding="utf-8")
                inputs.append(path)

        for index, path in enumerate(inputs):
            assembly = folder / f"program-{index}.asm"
            binary = assembly.with_suffix(".bin")
            subprocess.run([cli, "native", path, "-o", assembly, "--target", "qian-os"], check=True)
            subprocess.run(["nasm", "-w+error", "-f", "bin", assembly, "-o", binary], check=True)
            code = binary.read_bytes()
            if not 1 <= len(code) <= 4096:
                raise RuntimeError(f"{path.name}: native code must fit in one 4 KiB user page")

            vm = subprocess.run([cli, "run", path], capture_output=True, timeout=15)
            if vm.returncode not in (0, 4, 5) or (
                    vm.stdout and (vm.returncode != 0 or not re.fullmatch(rb"-?\d+\r?\n", vm.stdout))):
                raise RuntimeError(f"{path.name}: unexpected VM output or status {vm.returncode}")
            output = vm.stdout.decode("ascii").strip() or "none"
            cases.append((path.stem, vm.returncode, output))

            if linux:
                obj = assembly.with_suffix(".o")
                elf = assembly.with_suffix(".elf")
                subprocess.run([cli, "native", path, "-o", assembly], check=True)
                subprocess.run(["nasm", "-w+error", "-f", "elf64", assembly, "-o", obj], check=True)
                subprocess.run(["cc", obj, "-o", elf], check=True)
                native = subprocess.run([elf], capture_output=True, timeout=15)
                if (native.returncode, native.stdout, native.stderr) != (vm.returncode, vm.stdout, vm.stderr):
                    raise RuntimeError(f"{path.name}: Linux ELF and VM differ")

            payload.extend(len(code).to_bytes(2, "little"))
            payload.extend(code)

        embedded = folder / "native-programs.bin"
        embedded.write_bytes(payload)
        image = build(release, objcopy, native_programs=embedded)

    output_folder = TARGET_DIR / "native" / ("release" if release else "debug")
    output_folder.mkdir(parents=True, exist_ok=True)
    with qemu_monitor(image, output_folder / "serial.log", output_folder / "qemu.stderr.log") as (_, process, logs):
        def completed():
            data = logs()
            if error := re.search(r"^(?:memory: error|kernel panic:).+$", data, re.MULTILINE):
                raise RuntimeError(error[0])
            return data if re.search(r"^native: complete cases=\d+ pages=\d+\n", data, re.MULTILINE) else None

        data = wait_for(completed, process, "waiting for native programs to exit")

    events = [line for line in data.splitlines()
              if line.startswith(("exception:", "user: recovered", "native:"))]
    if len(events) != len(cases) + 5:
        raise RuntimeError("Unexpected number of user fault and native execution records")
    if not re.fullmatch(r"exception: vector=14 error=0x5 rip=0x[0-9a-f]+ cr2=0x10000", events[0]):
        raise RuntimeError(f"Unexpected user page fault: {events[0]}")
    if not re.fullmatch(r"exception: vector=6 error=0x0 rip=0x[0-9a-f]+", events[2]):
        raise RuntimeError(f"Unexpected invalid-opcode fault: {events[2]}")
    pages = re.fullmatch(r"user: recovered vector=14 pages=([1-9]\d*)->\1", events[1])
    if not pages or events[3] != f"user: recovered vector=6 pages={pages[1]}->{pages[1]}":
        raise RuntimeError("User faults did not release all pages")
    print(f"Recovered ring 3 page fault and invalid opcode, {pages[1]} free pages after each")
    for index, (name, status, value) in enumerate(cases):
        expected = f"native: case={index} status={status} output={value}"
        if events[index + 4] != expected:
            raise RuntimeError(f"{name}: expected {expected}, got {events[index + 4]}")
        targets = "VM, Linux ELF and QianOS" if linux else "VM and QianOS"
        print(f"{name}: {targets} matched, status={status} output={value}")
    if events[-1] != f"native: complete cases={len(cases)} pages={pages[1]}":
        raise RuntimeError("Native lab did not finish with all user pages released")


def smoke_console(qmp, process, logs, before, after):
    def frame(buttons, previous):
        def find():
            for match in FRAME_LINE.finditer(console_logs(logs)):
                sequence, mask, _ = match.groups()
                if int(sequence) > previous and int(mask) == buttons:
                    return int(sequence)
            return None

        return wait_for(find, process, f"waiting for cartridge frame with buttons={buttons}")

    def key(name, down):
        qmp_command(qmp, "input-send-event", {"events": [{"type": "key", "data": {
            "key": {"type": "qcode", "data": name}, "down": down,
        }}]})

    first = frame(0, 0)
    qmp_command(qmp, "screendump", {"filename": str(before)})
    key("spc", True)
    action = frame(16, first)
    key("spc", False)
    neutral = frame(0, action)
    key("right", True)
    moving = frame(8, neutral)
    key("d", True)
    key("right", False)
    key("spc", True)
    simultaneous = frame(24, moving)
    key("spc", False)
    alias = frame(8, simultaneous)
    key("d", False)
    frame(0, alias)
    qmp_command(qmp, "screendump", {"filename": str(after)})

    if console_pixels(before) == console_pixels(after):
        raise RuntimeError("VGA did not show the cartridge's response to input")


def replay_console(image, masks):
    folder = TARGET_DIR / "replay"
    folder.mkdir(parents=True, exist_ok=True)
    with qemu_monitor(image, folder / "serial.log", folder / "qemu.stderr.log") as (qmp, process, logs):
        def completed_replay():
            data = console_logs(logs)
            return data if "console: replay complete" in data else None

        data = wait_for(completed_replay, process, "waiting for the cartridge replay to finish")
        frames = [match.groups() for match in FRAME_LINE.finditer(data)]
        if [(int(frame), int(mask)) for frame, mask, _ in frames] != list(enumerate(masks, 1)):
            raise RuntimeError("QEMU did not submit exactly one frame for each replay mask")
        screenshot = folder / "frame.ppm"
        qmp_command(qmp, "screendump", {"filename": str(screenshot)})
        digest = 0x811c9dc5
        for color in console_pixels(screenshot):
            digest = ((digest ^ color) * 0x01000193) & 0xffffffff
        if f"{digest:08x}" != frames[-1][2]:
            raise RuntimeError("Final VGA screenshot does not match the cartridge frame hash")
        for frame, mask, digest in frames:
            print(f"console: frame={frame} buttons={mask} hash={digest}")
        for line in data.splitlines():
            if line.startswith("console: save="):
                print(line)


def replay_masks(value):
    try:
        masks = [int(mask) for mask in value.split(",")]
    except ValueError as error:
        raise argparse.ArgumentTypeError("expected comma-separated button masks") from error
    if len(masks) > 4096 or any(mask < 0 or mask > 31 for mask in masks):
        raise argparse.ArgumentTypeError("provide up to 4096 button masks, each in 0..31")
    return masks


def main():
    archive_tests = {
        "fs-test": fs_test,
        "process-test": process_test,
        "pipe-test": pipe_test,
        "exec-test": exec_test,
        "execution-test": execution_test,
        "paging-test": paging_test,
        "vmem-test": vmem_test,
        "fork-test": fork_test,
        "shmem-test": shmem_test,
        "futex-test": futex_test,
        "timed-futex-test": timed_futex_test,
        "atomic-lock-test": atomic_lock_test,
        "poll-test": poll_test,
        "descriptor-test": descriptor_test,
        "file-mapping-test": file_mapping_test,
        "file-cache-budget-test": file_cache_budget_test,
        "memory-pressure-test": memory_pressure_test,
        "mixed-pressure-test": mixed_pressure_test,
        "page-reclaim-policy-test": page_reclaim_policy_test,
        "io-scheduling-test": io_scheduling_test,
        "pressure-scheduling-test": pressure_scheduling_test,
        "swap-in-scheduling-test": swap_in_scheduling_test,
        "runtime-disk-test": runtime_disk_test,
        "sync-test": sync_test,
        "storage-test": storage_test,
        "async-disk-test": async_disk_test,
        "smp-scheduler-test": smp_scheduler_test,
        "smp-concurrency-test": smp_concurrency_test,
        "smp-performance-test": smp_performance_test,
        "smp-scaling-test": smp_scaling_test,
        "smp-scaling-bench": smp_scaling_bench,
        "smp-locality-test": smp_locality_test,
        "smp-locality-bench": smp_locality_bench,
        "smp-r12-test": smp_r12_test,
        "computer-test": computer_test,
        "virtio-blk-test": virtio_blk_test,
        "virtio-net-test": virtio_net_test,
        "net-boot-test": net_boot_test,
        "tcp-http-test": tcp_http_test,
        "httpd-test": httpd_test,
        "smp-httpd-test": smp_httpd_test,
        "buddy-signal-test": buddy_signal_test,
        "reactor-test": reactor_test,
        "dynlink-test": dynlink_test,
        "selfhost-test": selfhost_test,
        "native-opt-test": native_opt_test,
        "distro-test": distro_test,
        "hw-modern-test": hw_modern_test,
        "bootstrap-test": bootstrap_test,
        "security-net-test": security_net_test,
        "desktop-test": desktop_test,
        "qfs-test": qfs_test,
        "smp-qfs-test": smp_qfs_test,
    }
    smoke_tests = {"smp-performance-test", "smp-scaling-bench", "smp-locality-bench", "smp-r12-test"}
    tests_without_input = {"fs-test", "vmem-test", "file-mapping-test", "runtime-disk-test",
                           "storage-test", "async-disk-test", "execution-test", "paging-test",
                           "sync-test", "file-cache-budget-test", "memory-pressure-test",
                           "mixed-pressure-test", "page-reclaim-policy-test", "io-scheduling-test",
                           "pressure-scheduling-test", "swap-in-scheduling-test", "smp-concurrency-test",
                           "smp-performance-test", "smp-scaling-test", "smp-scaling-bench",
                           "smp-locality-test", "smp-locality-bench", "smp-r12-test",
                           "virtio-blk-test", "virtio-net-test", "net-boot-test", "tcp-http-test",
                           "httpd-test", "smp-httpd-test", "reactor-test", "dynlink-test",
                           "selfhost-test", "native-opt-test", "distro-test", "bootstrap-test", "security-net-test", "qfs-test", "smp-qfs-test"}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["check", "build", "run", "computer", "distro", "desktop", "smoke", "replay", "memory-test",
                                           "native-test", "scheduler-test", "advanced-test", "keyboard-test", "elf-test", "smp-test", "uefi-test",
                                           *archive_tests, "clean"],
                        nargs="?", default="check")
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--smoke", action="store_true", help="run the shortened SMP benchmark or stress suite")
    parser.add_argument("--count", type=int, choices=range(1, 21), default=5, metavar="1..20")
    parser.add_argument("--cartridge", type=Path, nargs="?", const=DEFAULT_CARTRIDGE, metavar="PATH",
                        help="embed a .qian or .qbc cartridge (default: examples/lantern.qian)")
    parser.add_argument("--buttons", type=replay_masks, metavar="MASK,MASK,...",
                        help="button masks for deterministic cartridge replay")
    parser.add_argument("--save", metavar="V0,V1,...",
                        help="initial comma-separated cartridge save slots for build, run, or replay")
    parser.add_argument("--source", type=Path, metavar="FILE.qian",
                        help="run an integer script instead of the default native-test cases")
    parser.add_argument("--linux", action="store_true",
                        help="also compare native-test with a Linux x86-64 ELF linked by cc")
    parser.add_argument("--elf", type=Path, metavar="FILE.elf",
                        help="boot a statically linked QianOS ELF64 user program with run")
    parser.add_argument("--initramfs", type=Path, metavar="FILE.cpio",
                        help="boot /bin/init from an uncompressed cpio newc archive with run")
    parser.add_argument("--smp", type=int, choices=range(1, 5), metavar="{1,2,3,4}",
                        help="run an initramfs using the SMP scheduler")
    smp_mode = parser.add_mutually_exclusive_group()
    smp_mode.add_argument("--smp-concurrent", action="store_true",
                          help="run an initramfs with independent per-CPU scheduling")
    smp_mode.add_argument("--smp-balanced", action="store_true",
                          help="run an initramfs with per-CPU queues and load balancing")
    args = parser.parse_args()
    if args.smoke and args.action not in smoke_tests:
        parser.error("--smoke requires an SMP benchmark or stress action")
    if args.action == "replay" and args.buttons is None:
        parser.error("replay requires --buttons MASK,MASK,...")
    if args.action != "replay" and args.buttons is not None:
        parser.error("--buttons is only supported by replay")
    if args.action == "replay" and args.cartridge is None:
        args.cartridge = DEFAULT_CARTRIDGE
    if args.action not in ("build", "run", "smoke", "replay") and args.cartridge is not None:
        parser.error("--cartridge requires build, run, smoke, or replay")
    if args.action not in ("build", "run", "replay") and args.save is not None:
        parser.error("--save requires build, run, or replay")
    if args.action != "native-test" and (args.source is not None or args.linux):
        parser.error("--source and --linux require native-test")
    if args.elf is not None and (args.action != "run" or args.cartridge is not None):
        parser.error("--elf requires run and cannot be used with --cartridge")
    if args.initramfs is not None and (args.action != "run" or args.cartridge is not None or args.elf is not None):
        parser.error("--initramfs requires run and cannot be combined with --elf or --cartridge")
    if args.smp is not None and (args.action != "run" or args.initramfs is None):
        parser.error("--smp requires run --initramfs")
    if args.smp_concurrent and args.smp is None:
        parser.error("--smp-concurrent requires run --initramfs --smp")
    if args.smp_balanced and args.smp is None:
        parser.error("--smp-balanced requires run --initramfs --smp")
    if args.linux and (sys.platform != "linux" or platform.machine() != "x86_64"):
        parser.error("--linux requires a Linux x86-64 host")
    try:
        if args.action == "clean":
            if TARGET_DIR.exists():
                if TARGET_DIR.resolve() != HERE / "target":
                    raise RuntimeError(f"Refusing to clean target directory outside {HERE}")
                shutil.rmtree(TARGET_DIR)
            return 0
        objcopy = check(args.action in archive_tests or args.action in (
            "run", "computer", "distro", "desktop", "smoke", "replay", "memory-test", "native-test", "scheduler-test", "advanced-test", "keyboard-test", "elf-test",
            "smp-test", "uefi-test",
        ))
        if args.action == "check":
            print(f"Build tools ready for {TARGET}")
            return 0
        if args.action == "desktop":
            image_builder = lambda archive: build(args.release, objcopy, initramfs=archive)
            boot_img = desktop_test.prepare_interactive(image_builder, args.release, TARGET_DIR)
            return subprocess.call(qemu_args(boot_img) + ["-serial", "stdio", "-monitor", "none"])
        if args.action == "uefi-test":
            linker = objcopy.with_name("rust-lld.exe" if os.name == "nt" else "rust-lld")
            if not linker.is_file():
                raise RuntimeError(f"Rust ELF linker not found: {linker}")
            image_builder = lambda archive: build(args.release, objcopy, initramfs=archive)
            uefi_test.verify(image_builder, args.release, TARGET_DIR, linker=linker)
            return 0
        if args.action == "distro":
            linker = objcopy.with_name("rust-lld.exe" if os.name == "nt" else "rust-lld")
            if not linker.is_file():
                raise RuntimeError(f"Rust ELF linker not found: {linker}")
            image_builder = lambda archive: build(args.release, objcopy, initramfs=archive, smp_scheduler_lab=True)
            boot_img, qfs_disk = distro_test.prepare_interactive(image_builder, args.release, TARGET_DIR, linker)
            return subprocess.call(
                qemu_args(boot_img, cpus=2, threaded_tcg=True, explicit_topology=True)
                + [
                    "-drive", f"file={qfs_disk},if=none,format=raw,id=qfs0",
                    "-device", "virtio-blk-pci,drive=qfs0,disable-modern=on",
                    "-netdev", "user,id=n0,hostfwd=tcp:127.0.0.1:8080-:8080",
                    "-device", "virtio-net-pci,netdev=n0,disable-modern=on,mac=52:54:00:12:34:56",
                    "-serial", "stdio", "-monitor", "none",
                ]
            )
        if args.action == "computer":
            linker = objcopy.with_name("rust-lld.exe" if os.name == "nt" else "rust-lld")
            if not linker.is_file():
                raise RuntimeError(f"Rust ELF linker not found: {linker}")
            image_builder = lambda archive: build(args.release, objcopy, initramfs=archive)
            boot_img, save_disk = computer_test.prepare_interactive(image_builder, args.release, TARGET_DIR, linker)
            return subprocess.call(
                qemu_args(boot_img, data_drive=save_disk, persistent_data=True)
                + ["-serial", "stdio", "-monitor", "none"]
            )
        if args.action == "native-test":
            source = args.source.resolve(strict=True) if args.source is not None else None
            if source is not None and (source.suffix != ".qian" or not source.is_file()):
                raise RuntimeError("Native source must be a .qian file")
            native_test(objcopy, args.release, source, args.linux)
            return 0
        if args.action == "smp-test":
            image = build(args.release, objcopy, smp_lab=True)
            smp_test.verify(image, args.release, TARGET_DIR, qemu_monitor, wait_for, qmp_command=qmp_command)
            return 0
        if args.action == "keyboard-test":
            def image_for_case(case):
                return build(args.release, objcopy, keyboard_case=case)

            keyboard_test.verify(image_for_case, args.release, TARGET_DIR, qemu_monitor, wait_for,
                                 qmp_command=qmp_command)
            return 0
        if args.action == "elf-test":
            def image_for_cases(bundle):
                return build(args.release, objcopy, elf_programs=bundle, elf_failure_test=True)

            linker = objcopy.with_name("rust-lld.exe" if os.name == "nt" else "rust-lld")
            if not linker.is_file():
                raise RuntimeError(f"Rust ELF linker not found: {linker}")
            elf_test.verify(image_for_cases, args.release, TARGET_DIR, qemu_monitor, wait_for,
                            linker=linker)
            return 0
        if args.action == "advanced-test":
            def image_for_advanced():
                return build(args.release, objcopy, advanced_lab=True)

            advanced_test.verify(image_for_advanced(), args.release, TARGET_DIR,
                                 qemu_monitor, wait_for)
            return 0
        if args.action in archive_tests:
            def image_for_archive(archive):
                return build(args.release, objcopy, initramfs=archive,
                             smp_scheduler_lab=args.action in {"smp-scheduler-test", "smp-concurrency-test",
                                                               "smp-performance-test", "smp-scaling-test",
                                                               "smp-scaling-bench", "smp-locality-test",
                                                               "smp-locality-bench", "smp-r12-test",
                                                               "smp-qfs-test", "smp-httpd-test", "distro-test"},
                             smp_performance_lab=args.action in {"smp-performance-test", "smp-scaling-bench",
                                                                 "smp-locality-bench"})

            linker = objcopy.with_name("rust-lld.exe" if os.name == "nt" else "rust-lld")
            if not linker.is_file():
                raise RuntimeError(f"Rust ELF linker not found: {linker}")
            options = {"linker": linker}
            if args.action in smoke_tests:
                options["smoke"] = args.smoke
            if args.action not in tests_without_input:
                options["qmp_command"] = qmp_command
            if args.action == "computer-test":
                options["console_pixels"] = console_pixels
            monitor = qemu_monitor
            if args.action in {"memory-pressure-test", "mixed-pressure-test", "page-reclaim-policy-test",
                               "io-scheduling-test", "pressure-scheduling-test", "swap-in-scheduling-test",
                               "smp-scheduler-test", "smp-concurrency-test", "smp-performance-test",
                               "smp-scaling-test", "smp-scaling-bench", "smp-locality-test",
                               "smp-locality-bench", "smp-r12-test"}:
                monitor = partial(qemu_monitor, record_profile="release" if args.release else "debug")
            archive_tests[args.action].verify(image_for_archive, args.release, TARGET_DIR,
                                             monitor, wait_for, **options)
            return 0
        if args.elf is not None:
            with args.elf.open("rb") as source:
                program = source.read(256 * 1024 + 1)
            if len(program) > 256 * 1024:
                raise RuntimeError("ELF file exceeds the size limit")
            with tempfile.TemporaryDirectory(prefix="qian-elf-") as scratch:
                bundle = Path(scratch) / "elf-programs.bin"
                bundle.write_bytes(len(program).to_bytes(4, "little") + program)
                image = build(args.release, objcopy, elf_programs=bundle)
            return subprocess.call(qemu_args(image) + ["-serial", "stdio", "-monitor", "none"])
        if args.cartridge:
            args.cartridge = args.cartridge.resolve(strict=True)
            if args.cartridge.suffix not in (".qbc", ".qian") or not args.cartridge.is_file():
                raise RuntimeError("Cartridge must be a .qian source file or .qbc bytecode file")
        image = build(args.release, objcopy, args.cartridge, args.buttons,
                      memory_lab=args.action == "memory-test", scheduler_lab=args.action == "scheduler-test",
                      initramfs=args.initramfs, smp_scheduler_lab=args.smp is not None,
                      smp_concurrent_default=args.smp_concurrent, smp_balanced_default=args.smp_balanced,
                      save=args.save)
        if args.action == "run":
            return subprocess.call(qemu_args(image, cpus=args.smp or 1,
                                             threaded_tcg=(args.smp or 1) > 2 or
                                             (args.smp_concurrent or args.smp_balanced) and args.smp == 2,
                                             explicit_topology=args.smp_balanced)
                                   + ["-serial", "stdio", "-monitor", "none"])
        if args.action == "replay":
            replay_console(image, args.buttons)
        if args.action == "smoke":
            for run in range(1, args.count + 1):
                smoke_once(image, run, args.release, args.cartridge)
        if args.action == "memory-test":
            memory_test(image, args.release)
        if args.action == "scheduler-test":
            scheduler_test.verify(image, args.release, TARGET_DIR, qemu_monitor, wait_for)
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        if os.environ.get("GITHUB_ACTIONS") == "true":
            message = str(error).replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
            print(f"::error title=QEMU lab {args.action} failed::{message}")
        return 2 if args.action == "check" else 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
