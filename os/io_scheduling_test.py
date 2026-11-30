"""Compare task progress during synchronous PIO and a deferred IRQ file fault."""

from pathlib import Path
import json
import re
import stat

import fs_test


FIXTURE = Path(__file__).resolve().parent / "tests" / "paging" / "io_scheduling.asm"
PAGE_ADDRESS = "0x60001000"
SECTOR = 512
PAGE = 8 * SECTOR
CASES = (
    ("sync", ("SYNC_READ=1",), None),
    ("irq", (), None),
    ("irq-timeout", ("HOLD_GATE=1",), None),
    ("irq-retry", (), True),
    ("irq-permanent-error", ("PERMANENT_ERROR=1",), False),
)


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "io-scheduling" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    disk = bytearray(64 * SECTOR)
    disk[8 * SECTOR:16 * SECTOR] = bytes(
        (index * 13 + (index >> 9) + 5) & 255 for index in range(PAGE)
    )
    summaries = {}
    for name, defines, error_once in CASES:
        executable = fs_test.link_program(linker, folder, name, FIXTURE, defines)
        archive = fs_test.write_entries(folder / f"{name}.cpio", [
            ("bin", stat.S_IFDIR | 0o755, b""),
            ("bin/init", stat.S_IFREG | 0o755, executable),
        ])
        raw = folder / f"{name}.img"
        raw.write_bytes(disk)
        drive = raw
        if error_once is not None:
            config = folder / f"{name}.conf"
            once = 'once = "on"\n' if error_once else ""
            config.write_text('[inject-error]\nevent = "read_aio"\nerrno = "5"\n'
                              f'sector = "8"\nimmediately = "on"\n{once}', encoding="ascii")
            drive = {"driver": "blkdebug", "config": str(config),
                     "image": {"driver": "file", "filename": str(raw)}}
        with qemu_monitor(image(archive), folder / f"{name}.log", folder / f"{name}.stderr.log",
                          memory_mib=4, deterministic=True, data_drive=drive,
                          persistent_data=True) as (_, process, logs):
            def completed():
                report = logs()
                if re.search(r"^(kernel panic:|memory: error|fs: error)", report, re.MULTILINE):
                    raise RuntimeError(report)
                return report if re.search(r"^fs: complete .*\n", report, re.MULTILINE) else None

            report = wait_for(completed, process, f"checking I/O scheduling case {name}")
        summaries[name] = verify_trace(name, report)
    (folder / "summary.json").write_text(json.dumps(summaries, indent=2) + "\n", encoding="utf-8")
    print("QEMU I/O scheduling: IRQ wait permits worker ticks, synchronous PIO completes first")
    print("QEMU file faults: gated timeout, single-error retry and persistent-error termination verified")


def verify_trace(name, report):
    def require(condition):
        if not condition:
            raise RuntimeError(f"Unexpected I/O scheduling trace for {name}\n{report}")

    def line(pattern):
        matches = list(re.finditer(f"^{pattern}$", report, re.MULTILINE))
        require(len(matches) == 1)
        return matches[0]

    boot = line(r"fs: boot path=/bin/init pages=(\d+)")
    done = line(r"fs: complete status=0 output=(\d+) pages=(\d+)")
    worker = line(r"process: exit pid=3 status=(\d+)")
    ticks = int(worker[1])
    require(4 <= ticks <= 5 and int(done[1]) == ticks and boot[1] == done[2])
    reader_start = line("user: write_byte=0x52").start()
    worker_start = line("user: write_byte=0x42").start()
    worker_done = line("user: write_byte=0x57").start()
    require(reader_start < worker_start < worker_done < worker.start())
    if name == "sync":
        read = line("ata: read lba=8 requested=8 result=4096")
        require(reader_start < read.start() < line("user: write_byte=0x44").start() < worker_start)
        require("disk-file: block" not in report and "ata-async: issue" not in report)
        return {"worker_ticks_during_request": 0, "worker_ticks_total": ticks}

    fault_pattern = rf"^exception: vector=14 error=0x4 rip=(0x[0-9a-f]+) cr2={PAGE_ADDRESS}$"
    faults = list(re.finditer(fault_pattern, report, re.MULTILINE))
    attempts = 1 if name == "irq" else 2
    require(len(faults) == attempts and len({fault[1] for fault in faults}) == 1)
    for ticket, fault in enumerate(faults, 1):
        blocked = line(rf"disk-file: block ticket={ticket} pid=2 joined=false")
        mode = "deferred" if ticket == 1 else "pio"
        issue = line(rf"ata-async: issue ticket={ticket} lba=8 mode={mode}")
        require(reader_start < fault.start() < blocked.start() < issue.start())
        if ticket == 1:
            require(issue.start() < worker_start)

    failed = list(re.finditer(r"^disk-file: failed ticket=(\d+) pid=(\d+) result=(-?\d+)$",
                              report, re.MULTILINE))
    expected_failures = attempts if name == "irq-permanent-error" else attempts - 1
    require([(int(event[1]), event[2], event[3]) for event in failed] ==
            [(ticket, "2", "-5") for ticket in range(1, expected_failures + 1)])
    for index, event in enumerate(failed):
        require(worker_done < event.start())
        if index + 1 < len(faults):
            require(event.start() < faults[index + 1].start())
    if name == "irq-timeout":
        require(worker_done < line("ata-async: timeout ticket=1").start() < failed[0].start())
    else:
        require(worker_done < line("ata-async: release ticket=1").start())

    maps = list(re.finditer(r"^disk-file: map ticket=(\d+) pid=(\d+) address=(\S+) frame=0x[0-9a-f]+$",
                           report, re.MULTILINE))
    permanent = name == "irq-permanent-error"
    require([(event[1], event[2], event[3]) for event in maps] ==
            ([] if permanent else [(str(attempts), "2", PAGE_ADDRESS)]))
    if permanent:
        require(failed[-1].start() < line("process: fault pid=2 vector=14").start() <
                line("process: reap parent=1 pid=2 result=-5").start())
        require("user: write_byte=0x44" not in report)
    else:
        require(worker_done < maps[0].start() < line("user: write_byte=0x44").start())
        sectors = re.findall(rf"^ata-async: transfer ticket={attempts} lba=(\d+) words=256$",
                             report, re.MULTILINE)
        require(list(map(int, sectors)) == list(range(8, 16)))
        require(line("process: reap parent=1 pid=2 result=0").start() < done.start())
    return {"worker_ticks_during_request": ticks, "fault_address": PAGE_ADDRESS,
            "fault_tickets": list(range(1, attempts + 1)),
            "failed_tickets": [int(event[1]) for event in failed]}
