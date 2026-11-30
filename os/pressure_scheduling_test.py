"""Verify IRQ page installation and anonymous swap in one 3 MiB guest."""

from pathlib import Path
import json
import re
import stat

import fs_test


FIXTURE = Path(__file__).resolve().parent / "tests" / "paging" / "pressure_scheduling.asm"
SECTOR = 512
PAGE = 8 * SECTOR
ARCHIVE = "0x40010000"
DISK_PAGE = "0x40011000"
X = "0x40012000"
Y = "0x40013000"
DATA_PAGE = bytes((13 * index + (index >> 9) + 5) & 255 for index in range(PAGE))
ARCHIVE_PAGE = bytes((13 * index + (index >> 9) + 97) & 255 for index in range(PAGE))


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "pressure-scheduling" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    executable = fs_test.link_program(linker, folder, "init", FIXTURE)
    archive = fs_test.write_entries(folder / "pressure.cpio", [
        ("bin", stat.S_IFDIR | 0o755, b""),
        ("bin/init", stat.S_IFREG | 0o755, executable),
        ("etc", stat.S_IFDIR | 0o755, b""),
        ("etc/archive-page", stat.S_IFREG | 0o644, ARCHIVE_PAGE),
    ])
    disk = folder / "data.img"
    initial = bytes(PAGE) + DATA_PAGE + bytes(48 * SECTOR)
    disk.write_bytes(initial)
    # The guest issues ATA flushes, while host fsync latency stays outside
    # the QEMU virtual PIT deadline.
    drive = {"driver": "file", "filename": str(disk), "cache": {"no-flush": True}}
    with qemu_monitor(image(archive), folder / "serial.log", folder / "qemu.stderr.log",
                      memory_mib=3, deterministic=True, data_drive=drive,
                      persistent_data=True) as (_, process, logs):
        def completed():
            report = logs()
            if re.search(r"^(kernel panic:|memory: error|fs: error|process: fault )", report, re.MULTILINE):
                raise RuntimeError("\n".join(report.splitlines()[-120:]))
            return report if re.search(r"^fs: complete .*\n", report, re.MULTILINE) else None

        report = wait_for(completed, process, "checking IRQ page installation under memory pressure")
    summary = verify_trace(report, disk.read_bytes(), initial)
    (folder / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print("QEMU pressure scheduling: worker ran during IRQ wait, disk install reclaimed a clean page, swap preserved data")


def verify_trace(report, disk, initial):
    def require(condition, reason):
        if not condition:
            raise RuntimeError(f"{reason}\n" + "\n".join(report.splitlines()[-120:]))

    def events(pattern):
        return list(re.finditer(rf"^{pattern}$", report, re.MULTILINE))

    def event(pattern):
        matches = events(pattern)
        require(len(matches) == 1, f"expected one event matching {pattern}")
        return matches[0]

    def in_order(*matches):
        require(all(first.end() < second.start() for first, second in zip(matches, matches[1:])),
                "events out of order: " + ", ".join(match[0] for match in matches))

    boot = event(r"fs: boot path=/bin/init pages=(\d+)")
    done = event(r"fs: complete status=0 output=(\d+) pages=(\d+)")
    worker = event(r"process: exit pid=2 status=(\d+)")
    require(boot[1] == done[2] == "224", "guest did not restore all 224 physical frames")
    require(worker[1] == done[1] and 4 <= int(worker[1]) <= 5, "incorrect worker CPU tick delta")
    event(r"process: fork parent=1 pid=2 shared=3 pages-before=216 pages-after=211")
    admitted = event(rf"filemap: fault pid=1 address={ARCHIVE} offset=0x0 id=\d+ "
                     r"mode=new frame=(0x[0-9a-f]+) pages-before=2 pages-after=1")
    full = event(rf"vmem: commit pid=1 address={X} error=0x6 pages-before=1 pages-after=0")
    reader_start = event("user: write_byte=0x52")
    disk_fault = event(rf"exception: vector=14 error=0x4 rip=0x[0-9a-f]+ cr2={DISK_PAGE}")
    block = event(r"disk-file: block ticket=(\d+) pid=1 joined=false")
    ticket = block[1]
    issue = event(rf"ata-async: issue ticket={ticket} lba=8 mode=deferred")
    compute_start = event("user: write_byte=0x42")
    compute_done = event("user: write_byte=0x57")
    release = event(rf"ata-async: release ticket={ticket}")
    transfers = events(rf"ata-async: transfer ticket={ticket} lba=(\d+) words=256")
    require([int(match[1]) for match in transfers] == list(range(8, 16)), "wrong disk page sectors")
    park = event(r"futex: block pid=2 object=(\d+) offset=0x0 value=0")
    require(release.end() < park.start() < transfers[-1].start(), "worker did not retain its root during I/O")
    frame = admitted[1]
    unmap = event(rf"page-cache: unmap root=0x[0-9a-f]+ address={ARCHIVE} frame={frame}")
    reclaim = event(rf"page-cache: reclaim frame={frame} offset=0")
    retry = event(rf"disk-file: reclaim retry ticket={ticket} pid=1 address={DISK_PAGE} pages=1")
    mapped = event(rf"disk-file: map ticket={ticket} pid=1 address={DISK_PAGE} frame={frame}")
    reader_resume = event("user: write_byte=0x44")
    in_order(admitted, full, reader_start, disk_fault, block, issue, compute_start, compute_done,
             release, *transfers, unmap, reclaim, retry, mapped, reader_resume)
    require(len(events(r"disk-file: map .*")) == 1 and len(events(r"page-cache: reclaim .*")) == 1,
            "expected one disk mapping and one clean archive reclaim")

    fault_y = event(rf"exception: vector=14 error=0x6 rip=0x[0-9a-f]+ cr2={Y}")
    out_x = event(rf"swap: out address={X} slot=0 frame=0x[0-9a-f]+ pages=0->1")
    retry_y = event(rf"memory: pressure reclaim retry pid=1 address={Y} pages=1")
    commit_y = event(rf"vmem: commit pid=1 address={Y} error=0x6 pages-before=1 pages-after=0")
    load_x = event(rf"exception: vector=14 error=0x4 rip=0x[0-9a-f]+ cr2={X}")
    out_y = event(rf"swap: out address={Y} slot=1 frame=0x[0-9a-f]+ pages=0->1")
    retry_x = event(rf"memory: pressure reclaim retry pid=1 address={X} pages=1")
    in_x = event(rf"swap: in address={X} slot=0 writable=true")
    verify_done = event("user: write_byte=0x53")
    discard_y = event("swap: discard slot=1")
    wake = event(rf"futex: ready pid=2 object={park[1]} offset=0x0")
    reap = event(rf"process: reap parent=1 pid=2 result={worker[1]}")
    in_order(reader_resume, fault_y, out_x, retry_y, commit_y, load_x, out_y, retry_x, in_x,
             verify_done, discard_y, wake, worker, reap, done)
    require(len(events(r"swap: out .*")) == 2 and len(events(r"swap: in .*")) == 1
            and len(events(r"swap: discard .*")) == 1, "unexpected swap slot activity")
    require([int(match[1]) for match in events(r"ata: write lba=(\d+) status=0x[0-9a-f]+")]
            == list(range(32, 48)), "wrong swap-out sector writes")
    require([int(match[1]) for match in events(r"ata: sector lba=(\d+) status=0x[0-9a-f]+ checksum=\d+")]
            == list(range(32, 40)), "wrong swap-in sector reads")
    require(len(events(r"ata: flush status=0x[0-9a-f]+")) == 2 and "disk-file: failed" not in report,
            "unexpected I/O failure or flush count")
    require(disk == initial[:32 * SECTOR] + bytes([0x58]) * PAGE + bytes([0x59]) * PAGE
            + initial[48 * SECTOR:], "persistent data differs outside the expected swap slots")
    return {"memory_mib": 3, "physical_frames_before": int(boot[1]), "physical_frames_after": int(done[2]),
            "worker_ticks_during_irq_wait": int(worker[1]), "disk_ticket": int(ticket),
            "archive_page": ARCHIVE, "disk_page": DISK_PAGE, "reused_frame": frame,
            "swap_out_slots": [0, 1], "swap_in_slots": [0], "discarded_slots": [1]}
