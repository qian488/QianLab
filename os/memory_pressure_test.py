"""Verify automatic clean file-cache reclaim under deterministic pressure."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURE = Path(__file__).resolve().parent / "tests" / "paging" / "memory_pressure.asm"
PAGE = 4096
FILE = b"".join(
    bytes((offset * 3 + (offset >> 8) + seed) & 255 for offset in range(PAGE))
    for seed in (5, 97)
)


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "memory-pressure" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    executable = fs_test.link_program(linker, folder, "init", FIXTURE)
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    archive = fs_test.write_entries(folder / "pressure.cpio", [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, executable),
        ("etc", directory, b""),
        ("etc/cache-data", regular, FILE),
    ])
    disk = folder / "swap.img"
    disk.write_bytes(bytes(64 * 512))
    with qemu_monitor(image(archive), folder / "serial.log", folder / "qemu.stderr.log",
                      memory_mib=3, deterministic=True, data_drive=disk,
                      persistent_data=True) as (_, process, logs):
        def complete():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("kernel panic:", "fs: error", "memory: error", "process: fault")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(complete, process, "checking automatic memory-pressure reclaim")
    verify_trace(lines)
    print("QEMU memory pressure: clean archive page reclaimed and fault retried")


def verify_trace(lines):
    boot = next((line for line in lines if line.startswith("fs: boot ")), None)
    done = next((line for line in lines if line.startswith("fs: complete ")), None)
    if not boot or not done:
        raise RuntimeError("guest did not complete\n" + "\n".join(lines))
    start = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", boot)
    finish = re.fullmatch(r"fs: complete status=0 output=none pages=(\d+)", done)
    if not start or not finish or start[1] != finish[1]:
        raise RuntimeError("pressure guest leaked pages\n" + "\n".join(lines))

    faults = [line for line in lines if line.startswith("filemap: fault pid=1 address=")]
    reclaim = [line for line in lines if line.startswith("page-cache: reclaim ")]
    retries = [line for line in lines if line.startswith("memory: pressure reclaim retry pid=1")]
    swaps = [line for line in lines if line.startswith("memory: pressure swap-out pid=1")]
    addresses = [match.group(1) for line in faults
                 if (match := re.search(r"address=(0x[0-9a-f]+)", line))]
    if (len(faults) < 2 or addresses[:2] != ["0x601ff000", "0x60200000"]
            or any("mode=new" not in line for line in faults)):
        raise RuntimeError("archive page was not loaded before and after reclaim\n" + "\n".join(lines))
    offsets = {match.group(1) for line in reclaim if (match := re.search(r"offset=(\d+)", line))}
    if len(reclaim) != 2 or offsets != {"0", "1"}:
        raise RuntimeError("automatic clean-page reclaim was not observed\n" + "\n".join(lines))
