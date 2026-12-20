"""Verify R35 True Dual-Firmware UEFI (OVMF) -> Main QianOS Kernel Chain-Boot + ACPI 2.0 + IOAPIC + Ring-3 /bin/init."""

from pathlib import Path
import re
import shutil
import stat
import subprocess
import time

import fs_test


ROOT = Path(__file__).resolve().parents[1]
UEFI_CRATE = ROOT / "os" / "uefi-boot"
UEFI_TARGET = ROOT / "os" / "target" / "uefi"

UEFI_INIT_ASM = r"""
bits 64
default rel
global _start

section .text
_start:
    ; Exercise ACPI 2.0 MADT discovery (from UEFI RSDP handoff!) + Hardware IOAPIC routing (syscall 83)
    mov eax, 83
    int 0x80
    test rax, rax
    js .fail

    ; Output 350 and exit 0 cleanly
    mov eax, 2
    mov rdi, 350
    int 0x80
    mov eax, 1
    xor edi, edi
    int 0x80

.fail:
    mov eax, 1
    mov edi, 42
    int 0x80
"""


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


def verify(image, release: bool, target_dir: Path, *, linker: Path):
    folder = Path(target_dir) / "uefi" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)

    # 1. Build Ring-3 /bin/init and embed it into the REAL main QianOS kernel binary (QIANOS.BIN)!
    asm_path = folder / "uefi_init.asm"
    asm_path.write_text(UEFI_INIT_ASM, encoding="utf-8")
    init_elf = fs_test.link_program(linker, folder, "uefi_init", asm_path)
    dir_mode = stat.S_IFDIR | 0o755
    exe_mode = stat.S_IFREG | 0o755
    archive = fs_test.write_entries(
        folder / "uefi-initramfs.cpio",
        [
            ("bin", dir_mode, b""),
            ("bin/init", exe_mode, init_elf),
        ],
    )
    # Build main kernel flat binary via existing BIOS image builder, then extract exact kernel.bin!
    _bios_img = image(archive)
    profile = "release" if release else "debug"
    kernel_bin = Path(target_dir) / "x86_64-unknown-none" / profile / "kernel.bin"
    if not kernel_bin.is_file():
        # Extract raw kernel sectors (LBA 3+) directly from the built disk image
        raw_img = _bios_img.read_bytes()
        kernel_bin = folder / "QIANOS.BIN"
        kernel_bin.write_bytes(raw_img[3 * 512:])

    # 2. Build UEFI PE32+ bootloader (BOOTX64.EFI)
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
    efi_bin = UEFI_TARGET / "x86_64-unknown-uefi" / profile / "qian-uefi-boot.efi"

    # 3. Populate virtual FAT32 EFI System Partition with BOOTX64.EFI + QIANOS.BIN
    esp = folder / "esp"
    boot_dir = esp / "EFI" / "BOOT"
    boot_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(efi_bin, boot_dir / "BOOTX64.EFI")
    shutil.copy2(kernel_bin, boot_dir / "QIANOS.BIN")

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
                if "fs: complete " in text or "fs: error" in text or "memory: error" in text or "kernel panic:" in text:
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
    handoff = next((l for l in lines if l.startswith("uefi-handoff: ")), "")
    acpi = next((l for l in lines if l.startswith("acpi: madt ")), "")
    ioapic = next((l for l in lines if l.startswith("ioapic: routed ")), "")
    fs_lines = [l for l in lines if l.startswith("fs: ")]

    if not (gop and handoff and acpi and ioapic and len(fs_lines) >= 2):
        raise RuntimeError(
            "UEFI -> Main QianOS Kernel chain-boot incomplete:\n" + "\n".join(lines[-35:])
        )
    if "rev=2" not in acpi or "cpus=2" not in acpi or "pit_gsi=2" not in acpi:
        raise RuntimeError(f"Expected UEFI ACPI 2.0 MADT with 2 CPUs & pit_gsi=2, got: {acpi!r}")
    if "lapic_eoi=1" not in ioapic:
        raise RuntimeError(f"IOAPIC routing under UEFI failed: {ioapic!r}")

    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(r"fs: complete status=0 output=350 pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError("UEFI-booted QianOS kernel failed or leaked pages:\n" + "\n".join(lines[-25:]))

    print(
        f"QEMU UEFI -> Main QianOS Kernel (Dual-Firmware): "
        f"{gop} | {acpi} | {ioapic} | output=350 | pages={boot_m[1]}/{done_m[1]}"
    )
