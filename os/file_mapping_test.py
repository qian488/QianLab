"""Verify lazy file-backed views, shared clean frames and private writes in QEMU."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURE = Path(__file__).resolve().parent / "tests" / "file_mapping" / "program.asm"
FILE = b"A" * 4096 + b"WXYZT"
RESERVE = re.compile(r"filemap: reserve pid=(\d+) address=(0x\w+) length=(0x\w+) "
                     r"offset=(0x\w+) prot=(\d+) shared=(\d+) id=(\d+) "
                     r"pages-before=(\d+) pages-after=(\d+)")
MAP = re.compile(r"filemap: fault pid=(\d+) address=(0x\w+) offset=(0x\w+) id=(\d+) "
                 r"mode=(new|reuse) frame=(0x\w+) pages-before=(\d+) pages-after=(\d+)")
DETACH = re.compile(r"filemap: detach pid=(\d+) id=(\d+) refs=(\d+) "
                    r"pages-before=(\d+) pages-after=(\d+)")
FAULT = re.compile(r"exception: vector=14 error=(0x\w+) rip=0x\w+ cr2=(0x\w+)")
COW = re.compile(r"cow: write pid=2 address=0x70400000 mode=copy pages-before=(\d+) pages-after=(\d+)")
CHECKS = {101: "open", 102: "mapping parameters or independent file offset", 103: "close",
          104: "closed descriptor, original file bytes or zero tail", 105: "private child and isolation",
          106: "protection or EOF fault", 107: "unmap", 108: "private bytes or unmap"}


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "file-mapping" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    directory = stat.S_IFDIR | 0o755
    entries = [("bin", directory, b""), ("etc", directory, b""),
               ("etc/mapped", stat.S_IFREG | 0o644, FILE)]
    for name, defines in (("init", ("PARENT",)), ("private", ()),
                          ("readonly", ("READONLY",)), ("eof", ("EOF_PAGE",))):
        elf = fs_test.link_program(linker, folder, name, FIXTURE, defines=defines)
        entries.append((f"bin/{name}", stat.S_IFREG | 0o755, elf))
    archive = fs_test.write_entries(folder / "initramfs.cpio", entries)
    with qemu_monitor(image(archive), folder / "serial.log",
                      folder / "qemu.stderr.log", deterministic=True) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for the file mapping experiment")
        verify_trace(lines)
    print("QEMU file mappings verified lazy frames, private COW, EOF, protection and reclamation")


def verify_trace(lines):
    boot = next((m for line in lines if (m := re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", line))), None)
    done = next((m for line in lines if (m := re.fullmatch(r"fs: complete status=(\d+) output=(\S+) pages=(\d+)", line))), None)
    if not boot or not done:
        raise RuntimeError("File mappings did not report start and completion")
    if done[1] != "0":
        raise RuntimeError(f"Guest failed {CHECKS.get(int(done[1]), 'unknown check')} ({done[1]})")
    if done[2] != str(len(FILE)) or done[3] != boot[1] or int(boot[1]) == 0:
        raise RuntimeError("Unexpected file mapping output or unreclaimed pages")

    reserves = [m.groups() for line in lines if (m := RESERVE.fullmatch(line))]
    wanted = [("1", "0x601ff000", "0x2000", "0x0", "1", "1"),
              ("2", "0x70400000", "0x1000", "0x1000", "3", "0"),
              ("3", "0x70400000", "0x1000", "0x1000", "1", "0"),
              ("4", "0x70400000", "0x1000", "0x2000", "1", "0")]
    if ([entry[:6] for entry in reserves] != wanted
            or any(before != after for *_, before, after in reserves)
            or len({entry[6] for entry in reserves}) != 1):
        raise RuntimeError(f"Mappings must lazily reserve the same file backing: {reserves}")
    object_id = reserves[0][6]

    maps = [m.groups() for line in lines if (m := MAP.fullmatch(line))]
    if [entry[:5] for entry in maps] != [
        ("1", "0x601ff000", "0x0", object_id, "new"),
        ("1", "0x60200000", "0x1000", object_id, "new"),
        ("2", "0x70400000", "0x1000", object_id, "reuse"),
        ("3", "0x70400000", "0x1000", object_id, "reuse"),
    ]:
        raise RuntimeError(f"Unexpected file backing page sequence: {maps}")
    frames = [int(entry[5], 16) for entry in maps]
    if (any(frame < 0x200000 or frame % 4096 for frame in frames) or frames[0] == frames[1]
            or len(set(frames[1:])) != 1
            or [int(before) - int(after) for *_, before, after in maps] != [2, 2, 1, 1]):
        raise RuntimeError(f"File offset did not identify the expected physical frames: {maps}")

    faults = [m.groups() for line in lines if (m := FAULT.fullmatch(line))]
    if faults != [("0x4", "0x601ff000"), ("0x4", "0x60200000"),
                  ("0x4", "0x70400000"), ("0x7", "0x70400000"),
                  ("0x4", "0x70400000"), ("0x7", "0x70400000"),
                  ("0x4", "0x70400000")]:
        raise RuntimeError(f"Unexpected first-touch, protection or EOF faults: {faults}")
    cow_events = [line for line in lines if line.startswith("cow: ")]
    cow = COW.fullmatch(cow_events[0]) if len(cow_events) == 1 else None
    if not cow or int(cow[1]) - int(cow[2]) != 1:
        raise RuntimeError(f"Private write must copy exactly one clean file page: {cow_events}")
    outcomes = [line for line in lines if line.startswith(("process: reap ", "process: fault "))]
    if outcomes != ["process: reap parent=1 pid=2 result=21", "process: fault pid=3 vector=14",
                    "process: reap parent=1 pid=3 result=-5", "process: fault pid=4 vector=14",
                    "process: reap parent=1 pid=4 result=-5"]:
        raise RuntimeError(f"Unexpected file mapping child results: {outcomes}")
    drops = [m.groups() for line in lines if (m := DETACH.fullmatch(line))]
    if ([entry[:3] for entry in drops] != [(pid, object_id, refs) for pid, refs in
                                           (("2", "1"), ("3", "1"), ("4", "1"), ("1", "0"))]
            or [int(after) - int(before) for *_, before, after in drops] != [0, 0, 0, 2]):
        raise RuntimeError(f"File backing released frames at the wrong time: {drops}")
