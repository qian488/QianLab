"""Build and exercise the BIOS disk image using the host toolchain and QEMU."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import time


HERE = Path(__file__).resolve().parent
TARGET = "x86_64-unknown-none"
TARGET_DIR = HERE / "target"
IMAGE = TARGET_DIR / "os.img"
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


def build(release, objcopy):
    profile = "release" if release else "debug"
    # Cargo passes trailing rustc arguments only to the kernel binary. The host
    # compiler and build scripts keep their normal linker configuration.
    command = ["cargo", "rustc", "--locked", "--target", TARGET, "--target-dir", str(TARGET_DIR)]
    if release:
        command.append("--release")
    command += ["--", "-C", f"link-arg=-T{HERE / 'kernel.ld'}", "-C", "relocation-model=static"]
    subprocess.run(command, cwd=HERE, check=True)
    artifacts = TARGET_DIR / TARGET / profile
    kernel = artifacts / "kernel.bin"
    subprocess.run([objcopy, "-O", "binary", artifacts / "qian-kernel-lab", kernel], check=True)
    data = kernel.read_bytes()
    sectors = (len(data) + 511) // 512
    if not 1 <= sectors <= (0x80000 - 0x10000) // 512:
        raise RuntimeError(f"Kernel size {len(data)} bytes exceeds the BIOS loader's memory window")
    boot = artifacts / "boot.bin"
    subprocess.run(["nasm", "-f", "bin", f"-DKERNEL_SECTORS={sectors}", "-o", boot,
                    HERE / "boot.asm"], check=True)
    sector = boot.read_bytes()
    if len(sector) != 512 or sector[-2:] != b"\x55\xaa":
        raise RuntimeError("Invalid BIOS boot sector")
    disk = TARGET_DIR / "os.img.tmp"
    # The BIOS sees a regular IDE disk and only the boot and kernel sectors are read.
    with disk.open("wb") as stream:
        stream.write(sector)
        stream.write(data)
        stream.truncate(2 * 1024 * 1024)
    disk.replace(IMAGE)
    print(f"Boot image {IMAGE} ({sectors} kernel sectors)", flush=True)


def qemu_args():
    # QEMU treats a comma inside a -drive value as a separator unless doubled.
    image = str(IMAGE).replace(",", ",,")
    return ["qemu-system-x86_64", "-machine", "pc,accel=tcg", "-m", "32M",
            "-drive", f"format=raw,file={image}", "-boot", "c", "-no-reboot", "-snapshot"]


def wait_for(predicate, process, detail):
    deadline = time.monotonic() + 15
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


def smoke_once(run, release):
    folder = TARGET_DIR / "smoke" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    serial = folder / f"run-{run}.log"
    errors = folder / f"run-{run}.stderr.log"
    before = folder / f"run-{run}-before.ppm"
    after = folder / f"run-{run}-after.ppm"
    with socket.socket() as reserved:
        reserved.bind(("127.0.0.1", 0))
        port = reserved.getsockname()[1]
    command = qemu_args() + [
        "-display", "none", "-serial", "file:" + str(serial),
        "-monitor", "none", "-qmp", f"tcp:127.0.0.1:{port},server=on,wait=off",
    ]
    hidden = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0
    serial.write_text("", encoding="utf-8")
    with errors.open("wb") as err, subprocess.Popen(command, stderr=err, creationflags=hidden) as process:
        try:
            def connect():
                try:
                    return socket.create_connection(("127.0.0.1", port), timeout=2)
                except ConnectionRefusedError:
                    return None

            def logs():
                return serial.read_text(encoding="utf-8", errors="replace")

            def send_key(connection, name):
                qmp_command(connection, "send-key", {"keys": [{"type": "qcode", "data": name}]})

            with wait_for(connect, process, "connecting to QMP") as channel, channel.makefile("rwb") as qmp:
                greeting = json.loads(qmp.readline())
                if "QMP" not in greeting:
                    raise RuntimeError("Invalid QMP greeting")
                qmp_command(qmp, "qmp_capabilities")
                wait_for(lambda: set(BOOT_LINES).issubset(logs().splitlines()), process,
                         "waiting for BIOS, VM, VGA and timer output")
                qmp_command(qmp, "screendump", {"filename": str(before)})
                send_key(qmp, "right")
                wait_for(lambda: "keyboard: x=160 y=92 color=12" in logs(), process,
                         "waiting for the right arrow IRQ")
                send_key(qmp, "spc")
                wait_for(lambda: "keyboard: x=160 y=92 color=14" in logs(), process,
                         "waiting for the spacebar IRQ")
                qmp_command(qmp, "screendump", {"filename": str(after)})
                start_pixel = image_pixels(before.read_bytes())
                end_pixel = image_pixels(after.read_bytes())
                if (start_pixel(154, 96) == start_pixel(10, 10)
                        or end_pixel(154, 96) != end_pixel(10, 10)
                        or end_pixel(164, 96) in (end_pixel(10, 10), start_pixel(164, 96))):
                    raise RuntimeError("Framebuffer did not show the expected movement and color change")
                send_key(qmp, "a")
                wait_for(lambda: "keyboard: x=152 y=92 color=14" in logs(), process,
                         "waiting for the A key IRQ")
                send_key(qmp, "f1")
                wait_for(lambda: "exception: vector=6 error=0x0 rip=0x" in logs(), process,
                         "waiting for the invalid-opcode exception")
        except (RuntimeError, OSError, ValueError) as error:
            raise RuntimeError(f"{error}\nSerial log: {serial}\nQEMU errors: {errors}") from error
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
    print(f"Cold start {run} passed BIOS boot, Qian VM, timer, keyboard, framebuffer and exception")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["check", "build", "run", "smoke", "clean"], nargs="?", default="check")
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--count", type=int, choices=range(1, 21), default=5, metavar="1..20")
    args = parser.parse_args()
    try:
        if args.action == "clean":
            if TARGET_DIR.exists():
                if TARGET_DIR.resolve() != HERE / "target":
                    raise RuntimeError(f"Refusing to clean target directory outside {HERE}")
                shutil.rmtree(TARGET_DIR)
            return 0
        objcopy = check(args.action in ("run", "smoke"))
        if args.action == "check":
            print(f"Build tools ready for {TARGET}")
            return 0
        build(args.release, objcopy)
        if args.action == "run":
            return subprocess.call(qemu_args() + ["-serial", "stdio", "-monitor", "none"])
        if args.action == "smoke":
            for run in range(1, args.count + 1):
                smoke_once(run, args.release)
    except (OSError, RuntimeError, ValueError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        if os.environ.get("GITHUB_ACTIONS") == "true":
            message = str(error).replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
            print(f"::error title=QEMU lab {args.action} failed::{message}")
        return 2 if args.action == "check" else 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
