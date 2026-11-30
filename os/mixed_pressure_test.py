"""Compare explicit and automatic reclaim with the same mixed-page workload."""

from pathlib import Path
import json
import re
import stat

import fs_test


FIXTURE = Path(__file__).resolve().parent / "tests" / "paging" / "mixed_pressure.asm"
PAGE = 4096
SECTOR = 512
SWAP_SECTORS = list(range(32, 40))
WORKLOAD = "AXBAXCAXB"
PHASES = (
    "read A", "write X", "read B", "reread A", "modify X", "read C",
    "verify A", "verify X", "verify B",
)
ADDRESSES = {page: f"{0x40010000 + index * PAGE:#x}" for index, page in enumerate("ABCX")}
FILE = b"".join(bytes((3 * i + (i >> 8) + 29 * page + 5) & 255 for i in range(PAGE))
                for page in range(3))
EMPTY_DISK = bytes(64 * SECTOR)
PHASE = re.compile(r"user: write_byte=0x3([1-9])")
TRACE = (
    ("fault", re.compile(r"exception: vector=14 error=(0x[46]) rip=0x[0-9a-f]+ cr2=(0x[0-9a-f]+)")),
    ("file_read", re.compile(r"filemap: fault pid=1 address=(0x[0-9a-f]+) offset=(0x[0-9a-f]+) "
                            r"id=\d+ mode=new frame=0x[0-9a-f]+ pages-before=(\d+) pages-after=(\d+)")),
    ("anonymous_commit", re.compile(r"vmem: commit pid=1 address=(0x[0-9a-f]+) error=0x6 "
                                     r"pages-before=(\d+) pages-after=(\d+)")),
    ("unmap_alias", re.compile(r"page-cache: unmap root=0x[0-9a-f]+ address=(0x[0-9a-f]+) "
                               r"frame=(0x[0-9a-f]+)")),
    ("reclaim", re.compile(r"page-cache: reclaim frame=(0x[0-9a-f]+) offset=(\d+)")),
    ("swap_out", re.compile(r"swap: out address=(0x[0-9a-f]+) slot=(\d+) frame=0x[0-9a-f]+ pages=(\d+)->(\d+)")),
    ("swap_in", re.compile(r"swap: in address=(0x[0-9a-f]+) slot=(\d+) writable=(true|false)")),
    ("retry", re.compile(r"memory: pressure reclaim retry pid=1 address=(0x[0-9a-f]+) pages=(\d+)")),
    ("ata_read", re.compile(r"ata: sector lba=(\d+) status=0x[0-9a-f]+ checksum=\d+")),
    ("ata_write", re.compile(r"ata: write lba=(\d+) status=0x[0-9a-f]+")),
    ("ata_flush", re.compile(r"ata: flush status=0x[0-9a-f]+")),
    ("swap_discard", re.compile(r"swap: discard slot=(\d+)")),
)


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "mixed-pressure" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    executable = fs_test.link_program(linker, folder, "init", FIXTURE)
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    summaries = []
    for budget in (1, 2, 4):
        results = []
        for automatic in (False, True):
            mode = "automatic" if automatic else "explicit"
            name = f"{budget}-{mode}"
            archive = fs_test.write_entries(folder / f"{name}.cpio", [
                ("bin", directory, b""),
                ("bin/init", regular | 0o111, executable),
                ("etc", directory, b""),
                ("etc/pressure-config", regular, bytes((budget, automatic))),
                ("etc/pressure-pages", regular, FILE),
            ])
            disk = folder / f"{name}.img"
            disk.write_bytes(EMPTY_DISK)
            # Host flush latency can race QEMU's virtual PIT in fixed icount
            # mode. Keep ATA flush commands in the guest, with no host fsync.
            drive = {"driver": "file", "filename": str(disk), "cache": {"no-flush": True}}
            with qemu_monitor(image(archive), folder / f"{name}.log", folder / f"{name}.stderr.log",
                              memory_mib=3, deterministic=True, data_drive=drive,
                              persistent_data=True) as (_, process, logs):
                def complete():
                    lines = logs().split("\n")[:-1]
                    errors = ("kernel panic:", "fs: error", "memory: error", "process: fault ")
                    if any(line.startswith(errors) for line in lines):
                        raise RuntimeError("\n".join(lines[-100:]))
                    return lines if any(line.startswith("fs: complete ") for line in lines) else None

                lines = wait_for(complete, process, f"checking mixed memory pressure {name}")
            result = verify_trace(lines, disk.read_bytes(), budget, automatic)
            results.append(result)
            summaries.append({"budget": budget, "mode": mode, **result})
        explicit, automatic = results
        if explicit["uses"] != automatic["uses"]:
            raise RuntimeError(f"Budget {budget} explicit and automatic runs disagree on page use")
    (folder / "summary.json").write_text(json.dumps(summaries, indent=2) + "\n", encoding="utf-8")
    print("QEMU mixed memory pressure: explicit and automatic reclaim agree at 1, 2 and 4 data frames")


def verify_trace(lines, disk, budget, automatic):
    def require(condition, reason):
        if not condition:
            raise RuntimeError(f"Mixed pressure budget={budget} automatic={automatic}: {reason}\n"
                               + "\n".join(lines[-100:]))

    report = "\n".join(lines)
    start = re.search(r"^fs: boot path=/bin/init pages=(\d+)$", report, re.MULTILINE)
    end = re.search(r"^fs: complete status=0 output=none pages=(\d+)$", report, re.MULTILINE)
    require(start and end and start[1] == end[1], "guest failed or leaked a physical frame")
    reserve = re.compile(r"filemap: reserve pid=1 address=0x40010000 length=0x3000 offset=0x0 "
                         rf"prot=1 shared=1 id=(\d+) pages-before={budget} pages-after={budget}")
    backing = next((match[1] for line in lines if (match := reserve.fullmatch(line))), None)
    require(backing, "filler did not leave the requested physical-frame budget")
    require(any(line.startswith(f"filemap: detach pid=1 id={backing} refs=0 ") for line in lines),
            "archive mapping retained a backing reference")

    phases = []
    journal = []
    for line_number, line in enumerate(lines, 1):
        if marker := PHASE.fullmatch(line):
            phases.append([])
            require(int(marker[1]) == len(phases), "stage marker out of order")
        elif phases:
            for name, pattern in TRACE:
                if match := pattern.fullmatch(line):
                    event = (name, *match.groups())
                    phases[-1].append(event)
                    journal.append({"event": len(journal) + 1, "serial_line": line_number, "phase": len(phases),
                                    "kind": name, "fields": match.groups()})
                    break
    require(len(phases) == len(WORKLOAD), "missing workload phase")

    resident = set()
    ever_loaded = set()
    uses = []
    swap_slot = False
    for index, (page, events) in enumerate(zip(WORKLOAD, phases)):
        by_kind = {kind: [fields for event, *fields in events if event == kind] for kind, _ in TRACE}
        fault = page not in resident
        victim = min(resident) if fault and len(resident) == budget else None
        reclaim = victim in ("A", "B", "C")
        swap_out = victim == "X"
        swap_in = page == "X" and fault and swap_slot
        file_read = page != "X" and fault
        require(by_kind["fault"] == ([["0x6" if index == 1 else "0x4", ADDRESSES[page]]]
                                      if fault else []), f"unexpected CPU fault in phase {index + 1}")
        aliases = by_kind["unmap_alias"]
        reclaimed = by_kind["reclaim"]
        if reclaim:
            require(len(reclaimed) == 1 and reclaimed[0][1] == str("ABC".index(victim))
                    and aliases == [[ADDRESSES[victim], reclaimed[0][0]]],
                    f"unexpected archive victim or stale alias in phase {index + 1}")
        else:
            require(not aliases and not reclaimed, f"unexpected archive reclaim in phase {index + 1}")
        require(by_kind["retry"] == ([[ADDRESSES[page], "1"]] if automatic and victim else []),
                f"unexpected automatic retry in phase {index + 1}")
        require(by_kind["swap_out"] == ([[ADDRESSES["X"], "0", "0", "1"]] if swap_out else []),
                f"unexpected anonymous swap-out in phase {index + 1}")
        require(by_kind["swap_in"] == ([[ADDRESSES["X"], "0", "true"]] if swap_in else []),
                f"unexpected anonymous swap-in or permission in phase {index + 1}")
        free = budget - len(resident) + int(victim is not None)
        page_delta = [str(free), str(free - 1)]
        file_details = [ADDRESSES[page], f"{'ABC'.index(page) * PAGE:#x}", *page_delta] if file_read else None
        require(by_kind["file_read"] == ([file_details] if file_read else []),
                f"unexpected file read or frame delta in phase {index + 1}")
        require(by_kind["anonymous_commit"] == ([[ADDRESSES["X"], *page_delta]] if index == 1 else []),
                f"unexpected anonymous commit in phase {index + 1}")
        require([int(fields[0]) for fields in by_kind["ata_read"]] == SWAP_SECTORS * swap_in
                and [int(fields[0]) for fields in by_kind["ata_write"]] == SWAP_SECTORS * swap_out
                and len(by_kind["ata_flush"]) == swap_out, f"unexpected disk I/O in phase {index + 1}")
        if victim:
            resident.remove(victim)
        resident.add(page)
        if swap_in:
            swap_slot = False
        if swap_out:
            require(not swap_slot, "occupied anonymous slot reused")
            swap_slot = True
        discard = index == len(WORKLOAD) - 1 and swap_slot
        require(by_kind["swap_discard"] == ([["0"]] if discard else []), "unexpected slot cleanup")
        if fault:
            order = ["fault"]
            if victim:
                eviction = ["unmap_alias", "reclaim"] if reclaim else ["swap_out"]
                order = order + eviction + ["retry"] if automatic else eviction + order
            if file_read:
                order.append("file_read")
            elif swap_in:
                order.append("swap_in")
            else:
                order.append("anonymous_commit")
            if discard:
                order.append("swap_discard")
            require([kind for kind, *_ in events if not kind.startswith("ata_")] == order,
                    f"unexpected reclaim and commit ordering in phase {index + 1}")
        uses.append({"phase": PHASES[index], "fault": fault, "victim": victim,
                     "file_read": file_read, "file_reread": file_read and page in ever_loaded,
                     "swap_out": swap_out, "swap_in": swap_in, "resident": sorted(resident),
                     "slots_in_use": int(swap_slot)})
        ever_loaded.add(page)

    require(disk == (EMPTY_DISK[:32 * SECTOR] + bytes([0x78]) * PAGE + EMPTY_DISK[40 * SECTOR:]
                     if swap_slot else EMPTY_DISK), "unexpected final swap disk payload")
    counts = {name: sum(event["kind"] == name for event in journal) for name, _ in TRACE}
    counts["file_reread"] = sum(use["file_reread"] for use in uses)
    return {"uses": uses, "counts": counts, "peak_swap_slots": max(use["slots_in_use"] for use in uses),
            "final_swap_slots": 0, "free_pages_before": int(start[1]), "free_pages_after": int(end[1]),
            "events": journal}
