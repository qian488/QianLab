"""Compare deterministic clean-page reclaim policies on one fixed workload."""

from pathlib import Path
import json
import re
import stat

import file_mapping_test
import fs_test


FIXTURE = Path(__file__).resolve().parent / "tests" / "paging" / "page_reclaim_policy.asm"
PAGE = 4096
BASE = 0x6000_0000
ACCESS_ORDER = "ABCDEBFB"
POLICIES = ("fixed", "fifo", "clock")
EXPECTED = {
    # Archive fills and evicted file offsets, both expressed as page names.
    1: (("ABCDEBFB", "ABCDEBF"),) * 3,
    2: (("ABCDEBFB", "ABCDBE"), ("ABCDEBF", "ABCDE"), ("ABCDEBF", "ABCDE")),
    4: (("ABCDEFB", "ABC"), ("ABCDEFB", "ABC"), ("ABCDEF", "AC")),
}
PAYLOAD = b"".join(
    bytes((3 * offset + (offset >> 8) + 29 * index + 5) & 255 for offset in range(PAGE))
    for index in range(6)
)
RECLAIM = re.compile(r"page-cache: reclaim frame=(0x[0-9a-f]+) offset=(\d+)")
FAULT = re.compile(r"exception: vector=14 error=0x4 rip=0x[0-9a-f]+ cr2=(0x[0-9a-f]+)")


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "page-reclaim-policy" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    executable = fs_test.link_program(linker, folder, "init", FIXTURE)
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    results = []
    for budget, expectations in EXPECTED.items():
        for policy_id, (policy, expected) in enumerate(zip(POLICIES, expectations)):
            case = f"{policy}-{budget}"
            archive = fs_test.write_entries(folder / f"{case}.cpio", [
                ("bin", directory, b""),
                ("bin/init", regular | 0o111, executable),
                ("etc", directory, b""),
                ("etc/pressure-pages", regular, PAYLOAD),
                ("etc/pressure-policy", regular, bytes((policy_id, budget))),
            ])
            with qemu_monitor(image(archive), folder / f"{case}.log",
                              folder / f"{case}.stderr.log", memory_mib=3,
                              deterministic=True) as (_, process, logs):
                def complete():
                    lines = logs().split("\n")[:-1]
                    for line in lines:
                        if line.startswith(("kernel panic:", "fs: error", "memory: error")):
                            raise RuntimeError("\n".join(lines[-80:]))
                    return lines if any(line.startswith("fs: complete ") for line in lines) else None

                lines = wait_for(complete, process, f"checking {case} reclaim policy")
            results.append(verify_trace(lines, policy, budget, expected))

    (folder / "summary.json").write_text(json.dumps({
        "memory_mib": 3,
        "access_order": ACCESS_ORDER,
        "results": results,
    }, indent=2) + "\n", encoding="utf-8")
    print("QEMU page reclaim: fixed order, FIFO and Clock verified under 1/2/4-page budgets")


def verify_trace(lines, policy, budget, expected):
    def check(condition, reason):
        if not condition:
            raise RuntimeError(f"{policy}-{budget}: {reason}\n" + "\n".join(lines[-120:]))

    boot = [line for line in lines if line.startswith("fs: boot ")]
    complete = [line for line in lines if line.startswith("fs: complete ")]
    start = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", boot[0]) if len(boot) == 1 else None
    check(start and complete == [f"fs: complete status=0 output=none pages={start[1]}"]
          and not any(line.startswith("process: fault ") for line in lines),
          "guest did not exit successfully with all physical pages returned")

    fills = []
    evicted = []
    resident = {}
    peak = 0
    for line in lines:
        if match := file_mapping_test.MAP.fullmatch(line):
            pid, address, offset, _, mode, frame, before, after = match.groups()
            index = int(offset, 16) // PAGE
            name = chr(ord("A") + index)
            check(pid == "1" and address == hex(BASE + index * PAGE) and mode == "new"
                  and name not in resident and frame not in resident.values(),
                  "unexpected file mapping or physical frame alias")
            check(int(before) - int(after) == 1 + (not resident),
                  "unexpected data frame or page table allocation")
            resident[name] = frame
            fills.append(name)
            peak = max(peak, len(resident))
        if match := RECLAIM.fullmatch(line):
            frame, offset = match.groups()
            name = chr(ord("A") + int(offset))
            check(resident.pop(name, None) == frame, "reclaim did not free the expected file frame")
            evicted.append(name)
    fills = "".join(fills)
    evicted = "".join(evicted)
    check((fills, evicted) == expected and peak == budget,
          f"expected fills and evictions {expected}, observed {(fills, evicted)} with peak {peak}")

    faults = [int(match[1], 16) for line in lines if (match := FAULT.fullmatch(line))]
    file_faults = [address for address in faults if BASE <= address < BASE + 6 * PAGE]
    check(file_faults == [BASE + (ord(page) - ord("A")) * PAGE for page in fills],
          "hardware file faults did not match the archive reads")

    swaps = sum(line.startswith(("swap: in ", "swap: out ")) for line in lines)
    io_events = sum(line.startswith(("ata: ", "ata-async: ")) for line in lines)
    check(swaps == 0 and io_events == 0, "archive-only fixture issued unexpected disk traffic")
    return {
        "policy": policy,
        "budget": budget,
        "faults": len(file_faults),
        "file_reads": len(fills),
        "reloads": len(fills) - len(set(fills)),
        "file_read_order": fills,
        "evictions": evicted,
        "peak_file_frames": peak,
        "resident_before_unmap": len(resident),
        "swap_transfers": swaps,
        "ata_events": io_events,
        "free_pages_after_exit": int(start[1]),
    }
