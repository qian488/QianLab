"""Exercise clean-page eviction with one- and two-page guest cache budgets."""

from pathlib import Path
import re
import stat

import file_mapping_test
import fs_test


FIXTURE = Path(__file__).resolve().parent / "tests" / "paging" / "file_cache_budget.asm"
PAGE = 4096
FILE = b"".join(
    bytes((offset * 3 + (offset >> 8) + seed) & 255 for offset in range(PAGE))
    for seed in (5, 97)
)
A, B, PRIVATE = "0x601ff000", "0x60200000", "0x61000000"
UNMAP = re.compile(r"page-cache: unmap root=(0x\w+) address=(0x\w+) frame=(0x\w+)")
RECLAIM = re.compile(r"page-cache: reclaim frame=(0x\w+) offset=(\d+)")
COW = re.compile(r"cow: write pid=1 address=0x61000000 mode=copy pages-before=(\d+) pages-after=(\d+)")


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    folder = target_dir / "file-cache-budget" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    for budget in (1, 2):
        case = f"budget-{budget}"
        executable = fs_test.link_program(linker, folder, case, FIXTURE, (f"BUDGET={budget}",))
        archive = fs_test.write_entries(folder / f"{case}.cpio", [
            ("bin", directory, b""),
            ("bin/init", regular | 0o111, executable),
            ("etc", directory, b""),
            ("etc/cache-data", regular, FILE),
        ])
        with qemu_monitor(image(archive), folder / f"{case}.log", folder / f"{case}.stderr.log",
                          memory_mib=4, deterministic=True) as (_, process, logs):
            def complete():
                lines = logs().split("\n")[:-1]
                for line in lines:
                    if line.startswith(("kernel panic:", "fs: error", "memory: error")):
                        raise RuntimeError(line)
                return lines if any(line.startswith("fs: complete ") for line in lines) else None

            lines = wait_for(complete, process, f"checking {case} file-cache experiment")
        verify_trace(lines, budget)
    print("QEMU page cache: one-page budget reloads A, two-page budget retains it, private COW survives")


def verify_trace(lines, budget):
    boot = next((line.rpartition("pages=")[2] for line in lines if line.startswith("fs: boot ")), "")
    if not boot or f"fs: complete status=0 output=none pages={boot}" not in lines:
        raise RuntimeError("guest failed or leaked pages\n" + "\n".join(lines))

    maps = [match.groups() for line in lines if (match := file_mapping_test.MAP.fullmatch(line))]
    observed = [(pid, address, offset, mode) for pid, address, offset, _, mode, *_ in maps]
    expected = [("1", A, "0x0", "new"), ("1", PRIVATE, "0x0", "reuse"), ("1", B, "0x1000", "new")]
    if budget == 1:
        expected += [("1", A, "0x0", "new"), ("2", A, "0x0", "reuse")]
    expected.append(("2", PRIVATE, "0x0", "reuse"))
    if observed != expected or len({entry[3] for entry in maps}) != 1:
        raise RuntimeError(f"budget {budget} loaded the wrong file pages: {maps}")

    frames = [entry[5] for entry in maps]
    if frames[0] != frames[1] or len(set(frames[-3:] if budget == 1 else [frames[0], frames[-1]])) != 1:
        raise RuntimeError(f"budget {budget} failed to reuse file frames: {maps}")

    copies = [match.groups() for line in lines if (match := COW.fullmatch(line))]
    if len(copies) != 1 or int(copies[0][0]) - int(copies[0][1]) != 1:
        raise RuntimeError(f"private view did not copy one page: {copies}")

    unmaps = [match.groups() for line in lines if (match := UNMAP.fullmatch(line))]
    reclaims = [match.groups() for line in lines if (match := RECLAIM.fullmatch(line))]
    if budget == 1:
        observed_unmaps = [(address, frame) for _, address, frame in unmaps]
        if (observed_unmaps != [(A, frames[0]), (A, frames[0]), (B, frames[2])]
                or len({root for root, _, _ in unmaps[:2]}) != 2
                or reclaims != [(frames[0], "0"), (frames[2], "1")]):
            raise RuntimeError(f"wrong eviction aliases or frames: {unmaps}, {reclaims}")
        check_order(lines, [UNMAP, UNMAP, RECLAIM,
                            re.compile(r"filemap: fault pid=1 address=0x60200000 .*"),
                            UNMAP, RECLAIM,
                            re.compile(r"filemap: fault pid=1 address=0x601ff000 .*")])
    elif unmaps or reclaims or frames[0] == frames[2]:
        raise RuntimeError(f"two-page budget failed to keep distinct resident pages: {maps}, {reclaims}")


def check_order(lines, patterns):
    remaining = iter(lines)
    for pattern in patterns:
        if not any(pattern.fullmatch(line) for line in remaining):
            raise RuntimeError(f"missing or out-of-order log event {pattern.pattern}\n" + "\n".join(lines))
