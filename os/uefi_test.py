"""Verify R33 Real 64-bit UEFI (Tianocore OVMF) Boot, GOP Framebuffer, ACPI 2.0 XSDT/MADT & ExitBootServices."""

import os
from pathlib import Path
import shutil
import subprocess
import time


ROOT = Path(__file__).resolve().parents[1]
UEFI_CRATE = ROOT / "os" / "uefi-boot"
UEFI_TARGET = ROOT / "os" / "target" / "uefi"


def find_ovmf_code() -> Path:
    candidates = [
        Path(r"C:\Users\Administrator\AppData\Local\QianLab-QEMU\share\edk2-x86_64-code.fd"),
        Path("/usr/share/OVMF/OVMF_CODE_4M.fd"),
        Path("/usr/share/OVMF/OVMF_CODE.fd"),
        Path("/usr/share/ovmf/OVMF.fd"),
        Path("/usr/share/qemu/OVMF.fd"),
        Path("/usr/share/edk2/ovmf/OVMF_CODE.fd"),
    ]
    qemu = shutil.which("qemu-system-x86_64")
    if qemu:
        qdir = Path(qemu).resolve().parent
        candidates.insert(0, qdir / "share" / "edk2-x86_64-code.fd")
    for p in candidates:
        if p.is_file():
            return p
    raise RuntimeError(
        "OVMF UEFI firmware not found (install ovmf on Linux or QEMU edk2-x86_64-code.fd on Windows)"
    )


def verify(release: bool, target_dir: Path):
    folder = Path(target_dir) / "uefi" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)

    cmd = [
        "cargo",
        "build",
        "--target",
        "x86_64-unknown-uefi",
        "--target-dir",
        str(UEFI_TARGET),
    ]
    if release:
        cmd.append("--release")
    subprocess.run(cmd, cwd=UEFI_CRATE, check=True)

    profile = "release" if release else "debug"
    efi_bin = UEFI_TARGET / "x86_64-unknown-uefi" / profile / "qian-uefi-boot.efi"
    if not efi_bin.is_file():
        raise RuntimeError(f"Expected UEFI PE32+ image not found: {efi_bin}")

    esp = folder / "esp"
    boot_dir = esp / "EFI" / "BOOT"
    boot_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(efi_bin, boot_dir / "BOOTX64.EFI")

    ovmf_code = find_ovmf_code()
    serial_log = folder / "serial.log"
    stderr_log = folder / "qemu.stderr.log"
    serial_log.write_text("", encoding="utf-8")

    qemu_cmd = [
        "qemu-system-x86_64",
        "-machine", "pc,accel=tcg",
        "-smp", "2",
        "-m", "64M",
        "-drive", f"if=pflash,format=raw,readonly=on,file={ovmf_code}",
        "-drive", f"format=raw,file=fat:rw:{esp}",
        "-vga", "std",
        "-display", "none",
        "-serial", f"file:{serial_log}",
        "-monitor", "none",
        "-no-reboot",
    ]
    with stderr_log.open("wb") as err_f:
        proc = subprocess.Popen(qemu_cmd, stdout=subprocess.DEVNULL, stderr=err_f)
        deadline = time.monotonic() + 30.0
        try:
            while time.monotonic() < deadline:
                if proc.poll() is not None:
                    break
                text = serial_log.read_text(encoding="utf-8", errors="replace")
                if "uefi: complete status=0" in text:
                    time.sleep(0.2)
                    break
                time.sleep(0.1)
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()

    lines = serial_log.read_text(encoding="utf-8", errors="replace").splitlines()
    gop = next((l for l in lines if l.startswith("uefi: gop fb=")), "")
    acpi = next((l for l in lines if l.startswith("uefi: acpi rsdp=")), "")
    ebs = next((l for l in lines if l.startswith("uefi: exit-boot-services ok")), "")
    done = next((l for l in lines if l.startswith("uefi: complete status=0")), "")

    if not (gop and acpi and ebs and done):
        raise RuntimeError(
            "UEFI OVMF boot verification incomplete:\n" + "\n".join(lines[-30:])
        )
    if "ioapic=0xfec00000" not in acpi or "pit_gsi=2" not in acpi or "cpus=2" not in acpi:
        raise RuntimeError(f"Unexpected UEFI ACPI MADT values: {acpi!r}")

    print(f"QEMU UEFI (OVMF 2-CPU): {gop} | {acpi} | {ebs}")
