"""Verify QianFS crash-consistent redo-journaled filesystem over VirtIO-Blk in QEMU."""

from pathlib import Path
import re
import stat
import struct
import zlib

import fs_test


SECTOR = 512
SECTORS = 256
JOURNAL_HDR_LBA = 16
JOURNAL_DATA_LBA = 17
INODE_START_LBA = 1
INODE_BYTES = 64

QFS_ASM = r"""
bits 64
default rel
global _start

section .text
_start:
%ifdef PHASE_CREATE
    ; Mount and format empty VirtIO disk
    mov eax, 57
    mov rdi, 1
    int 0x80
    test rax, rax
    jnz .fail_mount

    ; mkdir /saves
    mov eax, 58
    lea rdi, [rel path_saves]
    mov rsi, path_saves_len
    int 0x80
    test rax, rax
    jnz .fail_mkdir

    ; write /saves/hero.dat = "QIAN-HERO-V1" (12 bytes)
    mov eax, 59
    lea rdi, [rel path_hero]
    mov rsi, path_hero_len
    lea rdx, [rel data_v1]
    mov r10, 12
    int 0x80
    cmp rax, 12
    jne .fail_write1

    ; fill big_buf (1500 bytes across 3 sectors) and write /notes.txt
    xor ecx, ecx
    lea rdi, [rel big_buf]
.fill_big:
    mov eax, ecx
    add eax, 19
    mov [rdi + rcx], al
    inc ecx
    cmp ecx, 1500
    jne .fill_big

    mov eax, 59
    lea rdi, [rel path_notes]
    mov rsi, path_notes_len
    lea rdx, [rel big_buf]
    mov r10, 1500
    int 0x80
    cmp rax, 1500
    jne .fail_write2

    ; list /saves and check length == 9 ("hero.dat\n")
    mov eax, 62
    lea rdi, [rel path_saves]
    mov rsi, path_saves_len
    lea rdx, [rel read_buf]
    mov r10, 64
    int 0x80
    cmp rax, 9
    jne .fail_list

    ; R17 Unified VFS: open read-only initramfs /etc/vfs-probe, read, reject write (-9)
    mov eax, 4
    lea rdi, [rel path_vfs_ro]
    mov rsi, path_vfs_ro_len
    xor edx, edx
    int 0x80
    test rax, rax
    js .fail_vfs
    mov r12, rax

    mov eax, 5
    mov rdi, r12
    lea rsi, [rel read_buf]
    mov rdx, 32
    int 0x80
    cmp rax, 13
    jne .fail_vfs

    mov eax, 10
    mov rdi, r12
    lea rsi, [rel data_v1]
    mov rdx, 4
    int 0x80
    cmp rax, -9
    jne .fail_vfs

    mov eax, 6
    mov rdi, r12
    int 0x80
    test rax, rax
    jnz .fail_vfs

    ; R17 Unified VFS + Single-Indirect Block: create 10 KiB /disk/saves/big.bin (20 sectors)
    xor ecx, ecx
    lea rdi, [rel huge_buf]
.fill_huge:
    mov eax, ecx
    imul eax, eax, 31
    add eax, 7
    mov [rdi + rcx], al
    inc ecx
    cmp ecx, 10240
    jne .fill_huge

    mov eax, 4
    lea rdi, [rel path_vfs_big]
    mov rsi, path_vfs_big_len
    mov edx, 7                      ; O_WRONLY | O_CREAT | O_TRUNC
    int 0x80
    test rax, rax
    js .fail_vfs
    mov r12, rax

    mov eax, 10
    mov rdi, r12
    lea rsi, [rel huge_buf]
    mov edx, 5120
    int 0x80
    cmp rax, 5120
    jne .fail_vfs

    mov eax, 10
    mov rdi, r12
    lea rsi, [rel huge_buf + 5120]
    mov edx, 5120
    int 0x80
    cmp rax, 5120
    jne .fail_vfs

    mov eax, 6
    mov rdi, r12
    int 0x80
    test rax, rax
    jnz .fail_vfs

    mov edi, 100
    jmp .ok
%endif

%ifdef PHASE_PERSIST
    ; Cold reboot mount (must NOT format, must return 0 = clean)
    mov eax, 57
    xor edi, edi
    int 0x80
    test rax, rax
    jnz .fail_mount

    ; Read /saves/hero.dat and verify "QIAN-HERO-V1"
    mov eax, 60
    lea rdi, [rel path_hero]
    mov rsi, path_hero_len
    lea rdx, [rel read_buf]
    mov r10, 64
    int 0x80
    cmp rax, 12
    jne .fail_read1
    xor ecx, ecx
    lea rsi, [rel read_buf]
    lea rdi, [rel data_v1]
.cmp_v1:
    mov al, [rsi + rcx]
    cmp al, [rdi + rcx]
    jne .fail_read1
    inc ecx
    cmp ecx, 12
    jne .cmp_v1

    ; Read /notes.txt (1500 bytes across 3 blocks) and verify every byte
    mov eax, 60
    lea rdi, [rel path_notes]
    mov rsi, path_notes_len
    lea rdx, [rel big_buf]
    mov r10, 2048
    int 0x80
    cmp rax, 1500
    jne .fail_read2
    xor ecx, ecx
    lea rsi, [rel big_buf]
.cmp_big:
    movzx eax, byte [rsi + rcx]
    mov edx, ecx
    add edx, 19
    and edx, 0xff
    cmp eax, edx
    jne .fail_read2
    inc ecx
    cmp ecx, 1500
    jne .cmp_big

    ; R17: Cold-reboot readback of 10 KiB single-indirect file via unified VFS open/read/close
    mov eax, 4
    lea rdi, [rel path_vfs_big]
    mov rsi, path_vfs_big_len
    xor edx, edx
    int 0x80
    test rax, rax
    js .fail_vfs
    mov r12, rax

    xor r13d, r13d                  ; total bytes read
.read_huge_loop:
    mov eax, 5
    mov rdi, r12
    lea rsi, [rel huge_buf]
    add rsi, r13
    mov edx, 4096
    int 0x80
    test rax, rax
    js .fail_vfs
    jz .read_huge_done
    add r13, rax
    cmp r13, 10240
    jbe .read_huge_loop
    jmp .fail_vfs
.read_huge_done:
    cmp r13, 10240
    jne .fail_vfs

    mov eax, 6
    mov rdi, r12
    int 0x80
    test rax, rax
    jnz .fail_vfs

    xor ecx, ecx
    lea rsi, [rel huge_buf]
.cmp_huge:
    movzx eax, byte [rsi + rcx]
    mov edx, ecx
    imul edx, edx, 31
    add edx, 7
    and edx, 0xff
    cmp eax, edx
    jne .fail_vfs
    inc ecx
    cmp ecx, 10240
    jne .cmp_huge

    ; Unlink 10 KiB file to verify indirect block + 20 data blocks are all freed
    mov eax, 61
    lea rdi, [rel path_big_qfs]
    mov rsi, path_big_qfs_len
    int 0x80
    test rax, rax
    jnz .fail_unlink

    ; Overwrite /saves/hero.dat with "QIAN-HERO-V2"
    mov eax, 59
    lea rdi, [rel path_hero]
    mov rsi, path_hero_len
    lea rdx, [rel data_v2]
    mov r10, 12
    int 0x80
    cmp rax, 12
    jne .fail_write1

    ; unlink non-empty /saves must fail with -39 (ENOTEMPTY)
    mov eax, 61
    lea rdi, [rel path_saves]
    mov rsi, path_saves_len
    int 0x80
    cmp rax, -39
    jne .fail_unlink

    ; unlink /notes.txt must succeed
    mov eax, 61
    lea rdi, [rel path_notes]
    mov rsi, path_notes_len
    int 0x80
    test rax, rax
    jnz .fail_unlink

    ; reading unlinked /notes.txt must return -2 (ENOENT)
    mov eax, 60
    lea rdi, [rel path_notes]
    mov rsi, path_notes_len
    lea rdx, [rel read_buf]
    mov r10, 64
    int 0x80
    cmp rax, -2
    jne .fail_unlink

    mov edi, 200
    jmp .ok
%endif

%ifdef PHASE_REPLAY
    ; Mount must replay committed journal and return 1
    mov eax, 57
    xor edi, edi
    int 0x80
    cmp rax, 1
    jne .fail_mount

    ; Read /saves/hero.dat -> must now contain "QIAN-REPLAY!" (12 bytes)
    mov eax, 60
    lea rdi, [rel path_hero]
    mov rsi, path_hero_len
    lea rdx, [rel read_buf]
    mov r10, 64
    int 0x80
    cmp rax, 12
    jne .fail_read1
    xor ecx, ecx
    lea rsi, [rel read_buf]
    lea rdi, [rel data_replayed]
.cmp_rep:
    mov al, [rsi + rcx]
    cmp al, [rdi + rcx]
    jne .fail_read1
    inc ecx
    cmp ecx, 12
    jne .cmp_rep

    mov edi, 300
    jmp .ok
%endif

%ifdef PHASE_TORN
    ; Mount must discard uncommitted torn journal and return 2
    mov eax, 57
    xor edi, edi
    int 0x80
    cmp rax, 2
    jne .fail_mount

    ; /saves/hero.dat must still safely contain "QIAN-REPLAY!"
    mov eax, 60
    lea rdi, [rel path_hero]
    mov rsi, path_hero_len
    lea rdx, [rel read_buf]
    mov r10, 64
    int 0x80
    cmp rax, 12
    jne .fail_read1
    xor ecx, ecx
    lea rsi, [rel read_buf]
    lea rdi, [rel data_replayed]
.cmp_torn:
    mov al, [rsi + rcx]
    cmp al, [rdi + rcx]
    jne .fail_read1
    inc ecx
    cmp ecx, 12
    jne .cmp_torn

    mov edi, 400
    jmp .ok
%endif

.ok:
    mov eax, 2
    int 0x80
    xor edi, edi
    mov eax, 1
    int 0x80
    ud2

.fail_mount:  mov edi, 10
              jmp .exit
.fail_mkdir:  mov edi, 11
              jmp .exit
.fail_write1: mov edi, 12
              jmp .exit
.fail_write2: mov edi, 13
              jmp .exit
.fail_list:   mov edi, 14
              jmp .exit
.fail_read1:  mov edi, 15
              jmp .exit
.fail_read2:  mov edi, 16
              jmp .exit
.fail_unlink: mov edi, 17
              jmp .exit
.fail_vfs:    mov edi, 18
.exit:
    mov eax, 1
    int 0x80
    ud2

section .data
path_saves:     db "/saves"
path_saves_len: equ $ - path_saves
path_hero:      db "/saves/hero.dat"
path_hero_len:  equ $ - path_hero
path_notes:     db "/notes.txt"
path_notes_len: equ $ - path_notes
path_vfs_ro:     db "/etc/vfs-probe"
path_vfs_ro_len: equ $ - path_vfs_ro
path_vfs_big:     db "/disk/saves/big.bin"
path_vfs_big_len: equ $ - path_vfs_big
path_big_qfs:     db "/saves/big.bin"
path_big_qfs_len: equ $ - path_big_qfs
data_v1:        db "QIAN-HERO-V1"
data_v2:        db "QIAN-HERO-V2"
data_replayed:  db "QIAN-REPLAY!"

section .bss
alignb 4096
read_buf: resb 256
big_buf:  resb 2048
alignb 4096
huge_buf: resb 12288
"""


def find_hero_data_lba(disk_bytes):
    """Locate the first direct block LBA of `hero.dat` from the on-disk inode table."""
    for slot in range(1, 32):
        off = INODE_START_LBA * SECTOR + slot * INODE_BYTES
        raw = disk_bytes[off:off + INODE_BYTES]
        kind, _parent, name_len = raw[0], raw[1], raw[2]
        name = raw[8:8 + name_len]
        if kind == 1 and name == b"hero.dat":
            return struct.unpack_from("<H", raw, 40)[0]
    raise RuntimeError("Could not find hero.dat inode in QianFS disk image")


def inject_committed_journal(disk_path, target_lba, payload_bytes):
    disk = bytearray(disk_path.read_bytes())
    sec = bytearray(SECTOR)
    sec[:len(payload_bytes)] = payload_bytes
    disk[JOURNAL_DATA_LBA * SECTOR:(JOURNAL_DATA_LBA + 1) * SECTOR] = sec

    hdr = bytearray(SECTOR)
    hdr[0:8] = b"QFSJRNL1"
    struct.pack_into("<Q", hdr, 8, 99)  # seq = 99
    struct.pack_into("<I", hdr, 16, 1)  # entry_count = 1
    struct.pack_into("<I", hdr, 20, zlib.crc32(sec) & 0xffffffff)
    struct.pack_into("<I", hdr, 24, target_lba)
    hdr_crc = zlib.crc32(hdr[0:88]) & 0xffffffff
    struct.pack_into("<I", hdr, 88, hdr_crc)
    disk[JOURNAL_HDR_LBA * SECTOR:(JOURNAL_HDR_LBA + 1) * SECTOR] = hdr
    disk_path.write_bytes(disk)


def inject_torn_journal(disk_path):
    disk = bytearray(disk_path.read_bytes())
    hdr = bytearray(SECTOR)
    hdr[0:8] = b"QFSJRNL1"
    struct.pack_into("<Q", hdr, 8, 100)
    struct.pack_into("<I", hdr, 16, 1)
    # Intentionally leave header_crc = 0 (torn write before commit completes)
    disk[JOURNAL_HDR_LBA * SECTOR:(JOURNAL_HDR_LBA + 1) * SECTOR] = hdr
    disk_path.write_bytes(disk)


def run_phase(image, linker, folder, src, vdisk, name, define, expected_out, qemu_monitor, wait_for):
    elf = fs_test.link_program(linker, folder, name, src, (define,))
    archive = fs_test.write_entries(folder / f"{name}.cpio", [
        ("bin", stat.S_IFDIR | 0o755, b""),
        ("bin/init", stat.S_IFREG | 0o755, elf),
        ("etc", stat.S_IFDIR | 0o755, b""),
        ("etc/vfs-probe", stat.S_IFREG | 0o644, b"VFS-INITRAMFS"),
    ])
    boot = folder / f"{name}.img"
    boot.write_bytes(image(archive).read_bytes())
    with qemu_monitor(
        boot,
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

        lines = wait_for(completed, process, f"waiting for QianFS {name}")

    fs_lines = [line for line in lines if line.startswith("fs: ")]
    boot_m = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done_m = re.fullmatch(rf"fs: complete status=0 output={expected_out} pages=(\d+)", fs_lines[1])
    if not boot_m or not done_m or boot_m[1] != done_m[1]:
        raise RuntimeError(f"QianFS {name} failed or leaked pages:\n" + "\n".join(fs_lines))
    return lines


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "qfs" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    src = folder / "qfs_probe.asm"
    src.write_text(QFS_ASM, encoding="utf-8")

    vdisk = folder / "qfs.img"
    vdisk.write_bytes(bytes(SECTORS * SECTOR))

    lines1 = run_phase(image, linker, folder, src, vdisk, "create", "PHASE_CREATE=1", 100, qemu_monitor, wait_for)
    if "qfs: formatted sectors=256" not in lines1:
        raise RuntimeError("QianFS create phase did not format disk")
    (folder / "snap-1-create.img").write_bytes(vdisk.read_bytes())

    run_phase(image, linker, folder, src, vdisk, "persist", "PHASE_PERSIST=1", 200, qemu_monitor, wait_for)
    (folder / "snap-2-persist.img").write_bytes(vdisk.read_bytes())

    hero_lba = find_hero_data_lba(vdisk.read_bytes())
    inject_committed_journal(vdisk, hero_lba, b"QIAN-REPLAY!")
    (folder / "snap-3-crash-committed.img").write_bytes(vdisk.read_bytes())
    lines3 = run_phase(image, linker, folder, src, vdisk, "replay", "PHASE_REPLAY=1", 300, qemu_monitor, wait_for)
    if "qfs: journal replayed seq=99 entries=1" not in lines3:
        raise RuntimeError("QianFS replay phase did not replay committed redo journal")
    (folder / "snap-4-replayed.img").write_bytes(vdisk.read_bytes())

    inject_torn_journal(vdisk)
    (folder / "snap-5-crash-torn.img").write_bytes(vdisk.read_bytes())
    lines4 = run_phase(image, linker, folder, src, vdisk, "torn", "PHASE_TORN=1", 400, qemu_monitor, wait_for)
    if "qfs: journal discarded reason=uncommitted" not in lines4:
        raise RuntimeError("QianFS torn phase did not discard uncommitted journal")
    (folder / "snap-6-discarded.img").write_bytes(vdisk.read_bytes())

    print("QEMU QianFS: 4-boot format, nested dirs, multi-block persist, unlink, redo replay and torn-write discard verified")
