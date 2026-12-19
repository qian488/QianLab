"""Verify VirtIO-Blk legacy PCI split-virtqueue DMA read, write, flush, and cold-reboot persistence."""

from pathlib import Path
import re
import stat

import fs_test


SECTOR = 512
SECTORS = 256

PROBE_ASM = r"""
bits 64
default rel
global _start

section .text
_start:
    ; 1. Query VirtIO-Blk capacity via SYS_VBLK_INFO (53)
    mov eax, 53
    int 0x80
    cmp rax, 256
    jne .fail_cap

    ; 2. Read initial 4 sectors (2048 bytes) from LBA 4 and verify pattern
    mov eax, 54
    mov rdi, 4
    lea rsi, [rel read_buf]
    mov rdx, 4
    int 0x80
    cmp rax, 2048
    jne .fail_read1

    xor ecx, ecx
    lea rsi, [rel read_buf]
.check_init:
    movzx eax, byte [rsi + rcx]
    mov edx, ecx
    add edx, 0x37
    and edx, 0xff
    cmp eax, edx
    jne .fail_pattern
    inc ecx
    cmp ecx, 2048
    jne .check_init

%ifdef WRITE_PHASE
    ; 3. Fill write_buf (8 sectors = 4096 bytes) with new pattern and write to LBA 16
    xor ecx, ecx
    lea rdi, [rel write_buf]
.fill:
    mov eax, ecx
    xor eax, 0xa5
    mov [rdi + rcx], al
    inc ecx
    cmp ecx, 4096
    jne .fill

    mov eax, 55
    mov rdi, 16
    lea rsi, [rel write_buf]
    mov rdx, 8
    int 0x80
    cmp rax, 4096
    jne .fail_write

    ; 4. Flush via SYS_VBLK_FLUSH (56)
    mov eax, 56
    int 0x80
    test rax, rax
    jnz .fail_flush

    ; 5. Out-of-bounds read must return -22 (EINVAL)
    mov eax, 54
    mov rdi, 254
    lea rsi, [rel read_buf]
    mov rdx, 4
    int 0x80
    cmp rax, -22
    jne .fail_oob
%else
    ; Cold reboot verify: read back 8 sectors from LBA 16 and verify every byte
    mov eax, 54
    mov rdi, 16
    lea rsi, [rel read_buf]
    mov rdx, 8
    int 0x80
    cmp rax, 4096
    jne .fail_read2

    xor ecx, ecx
    lea rsi, [rel read_buf]
.check_persisted:
    movzx eax, byte [rsi + rcx]
    mov edx, ecx
    xor edx, 0xa5
    and edx, 0xff
    cmp eax, edx
    jne .fail_persisted
    inc ecx
    cmp ecx, 4096
    jne .check_persisted
%endif

    mov edi, 42
    mov eax, 2
    int 0x80
    xor edi, edi
    mov eax, 1
    int 0x80
    ud2

.fail_cap:       mov edi, 10
                 jmp .exit
.fail_read1:     mov edi, 11
                 jmp .exit
.fail_pattern:   mov edi, 12
                 jmp .exit
.fail_write:     mov edi, 13
                 jmp .exit
.fail_flush:     mov edi, 14
                 jmp .exit
.fail_oob:       mov edi, 15
                 jmp .exit
.fail_read2:     mov edi, 16
                 jmp .exit
.fail_persisted: mov edi, 17
.exit:
    mov eax, 1
    int 0x80
    ud2

section .bss
align 4096
read_buf:  resb 4096
write_buf: resb 4096
"""


def run_once(boot_img, vdisk, folder, name, qemu_monitor, wait_for):
    with qemu_monitor(
        boot_img,
        folder / f"{name}.log",
        folder / f"{name}.stderr.log",
        virtio_drive=vdisk,
        persistent_data=True,
    ) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "exception:", "process: fault ")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        return wait_for(completed, process, f"waiting for virtio-blk {name}")


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "virtio-blk" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    src = folder / "probe.asm"
    src.write_text(PROBE_ASM, encoding="utf-8")

    # Initialize 256-sector VirtIO disk with known pattern at LBA 4..7
    raw = bytearray(SECTORS * SECTOR)
    for i in range(2048):
        raw[4 * SECTOR + i] = (i + 0x37) & 0xff
    vdisk = folder / "virtio.img"
    vdisk.write_bytes(raw)

    for name, defines in (("write", ("WRITE_PHASE=1",)), ("cold-read", ())):
        elf = fs_test.link_program(linker, folder, name, src, defines)
        archive = fs_test.write_entries(folder / f"{name}.cpio", [
            ("bin", stat.S_IFDIR | 0o755, b""),
            ("bin/init", stat.S_IFREG | 0o755, elf),
        ])
        boot = folder / f"{name}.img"
        boot.write_bytes(image(archive).read_bytes())
        lines = run_once(boot, vdisk, folder, name, qemu_monitor, wait_for)
        if not any(re.match(r"^virtio-blk: pci slot=\d+ fn=\d+ io=0x[0-9a-f]+ qsz=\d+ sectors=256 ", line) for line in lines):
            raise RuntimeError(f"{name}: missing virtio-blk PCI discovery log")
        fs_lines = [line for line in lines if line.startswith("fs: ")]
        boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
        done_m = re.fullmatch(r"fs: complete status=0 output=42 pages=(\d+)", fs_lines[1])
        if not boot_m or not done_m or boot_m[1] != done_m[1]:
            raise RuntimeError(f"{name}: unexpected completion or page leak:\n" + "\n".join(fs_lines))

    # Host-side exact byte check of persisted disk image
    expected = bytearray(raw)
    for i in range(4096):
        expected[16 * SECTOR + i] = (i ^ 0xa5) & 0xff
    if vdisk.read_bytes() != expected:
        raise RuntimeError("virtio-blk host disk image did not match persisted 4 KiB DMA write")

    print("QEMU VirtIO-Blk: PCI split-virtqueue 4 KiB DMA write, flush, OOB check and cold-reboot read verified")
