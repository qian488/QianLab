"""Validate ATA swap and joined faults against clean and fault-injected disks."""
from pathlib import Path
import re
import stat

import fs_test

FIXTURES = Path(__file__).resolve().parent / "tests" / "paging"
VARIANTS = (
    ("swap", "swap", (), (), None),
    ("swap-write-error", "swap", ("WRITE_FAILURE=1",), (), ("write_aio", 35, True)),
    ("swap-read-error", "swap", (), (), ("read_aio", 35, True)),
    ("file", "disk_file", (), ("CHILD=1",), None),
    ("file-read-error", "disk_file", (), ("CHILD=1",), ("read_aio", 8, True)),
    ("file-permanent-error", "disk_file", ("PERMANENT_FAILURE=1",),
     ("CHILD=1", "DEFERRED=0"), ("read_aio", 8, False)),
)


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "paging" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    backing = bytearray(64 * 512)
    backing[8 * 512:16 * 512] = bytes(
        (index * 13 + (index >> 9) + 5) & 255 for index in range(4096)
    )
    for name, fixture, init_defines, child_defines, fault in VARIANTS:
        binary = fs_test.link_program(linker, folder, name, FIXTURES / f"{fixture}.asm",
                                      defines=init_defines)
        entries = [("bin", stat.S_IFDIR | 0o755, b""),
                   ("bin/init", stat.S_IFREG | 0o755, binary)]
        if child_defines:
            child = fs_test.link_program(linker, folder, f"{name}-child",
                                         FIXTURES / f"{fixture}.asm", defines=child_defines)
            entries.append(("bin/child", stat.S_IFREG | 0o755, child))
        archive = fs_test.write_entries(folder / f"{name}.cpio", entries)
        raw = folder / f"{name}.img"
        raw.write_bytes(backing)
        drive = raw
        if fault:
            event, sector, once = fault
            config = folder / f"{name}.conf"
            once_setting = "once = \"on\"\n" if once else ""
            armed = ('[set-state]\nevent = "flush_to_disk"\nnew_state = "2"\n'
                     if name == "swap-read-error" else "")
            state = 'state = "2"\n' if armed else ""
            config.write_text(f'[inject-error]\nevent = "{event}"\nerrno = "5"\n'
                              f'sector = "{sector}"\n{once_setting}immediately = "on"\n'
                              f'{state}{armed}',
                              encoding="ascii")
            drive = {"driver": "blkdebug", "config": str(config),
                     "image": {"driver": "file", "filename": str(raw)}}
        with qemu_monitor(image(archive), folder / f"{name}.log",
                          folder / f"{name}.stderr.log", 4,
                          data_drive=drive, persistent_data=True) as (_, process, logs):
            def complete():
                report = logs()
                if any(line.startswith(("kernel panic:", "fs: error", "memory: error"))
                       for line in report.splitlines()):
                    raise RuntimeError(report)
                return report if re.search(r"^fs: complete .*\n", report, re.MULTILINE) else None
            report = wait_for(complete, process, f"running paging case {name}")
        verify_trace(name, report)
    print("QEMU paging verified ATA swap, sector errors, coalesced faults and bounded retries")


def verify_trace(name, report):
    boot = re.search(r"fs: boot path=/bin/init pages=(\d+)", report)
    done = re.search(r"fs: complete status=0 output=none pages=(\d+)", report)
    if not boot or not done or boot[1] != done[1]:
        raise RuntimeError(report)
    if name.startswith("swap"):
        outs = re.findall(r"swap: out address=0x601ff000 slot=0 frame=\S+ pages=(\d+)->(\d+)", report)
        if len(outs) != 2 or any(int(after) <= int(before) for before, after in outs):
            raise RuntimeError(report)
        checks = (report.count("swap: in address=0x601ff000 slot=0 writable=true") == 1,
                  "swap: discard slot=0" in report,
                  ("swap: write-failed " in report) == (name == "swap-write-error"),
                  ("swap: read-failed " in report) == (name == "swap-read-error"))
    else:
        joined = "joined=true" in report
        issues = re.findall(r"ata-async: issue ticket=(\d+) lba=8 mode=", report)
        maps = re.findall(r"disk-file: map ticket=(\d+) pid=(\d+) address=(\S+) frame=(\S+)", report)
        errors = re.findall(r"disk-file: failed ticket=(\d+) pid=(\d+) result=-5", report)
        if name == "file-permanent-error":
            checks = (not maps, len(set(issues)) == 2, len(errors) == 2,
                      "process: reap parent=1 pid=2 result=-5" in report)
        else:
            expected_issues = 2 if name == "file-read-error" else 1
            winner = maps[0][0] if maps else ""
            lbas = re.findall(rf"ata-async: issue ticket={winner} lba=(\d+) mode=", report)
            checks = (joined, len(set(issues)) == expected_issues, len(maps) == 2,
                      list(map(int, lbas)) == list(range(8, 16)),
                      {entry[2] for entry in maps} == {"0x60001000", "0x70002000"},
                      len({entry[3] for entry in maps}) == 1,
                      len(errors) == 2 * (name == "file-read-error"))
    if not all(checks):
        raise RuntimeError(report)
