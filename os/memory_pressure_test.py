"""Exercise automatic file-cache reclamation and anonymous swap in QEMU."""

from pathlib import Path
import json
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "paging"
SECTOR = 512
FIRST_SWAP_LBA = 32
INJECT_LBA = 35
VICTIM = "0x50000000"
PRESSURE = "0x50615000"
OUT = re.compile(r"swap: out address=(0x[0-9a-f]+) slot=(\d+) frame=0x[0-9a-f]+ pages=(\d+)->(\d+)")
IN = re.compile(r"swap: in address=(0x[0-9a-f]+) slot=(\d+) writable=(true|false)")
WRITE = re.compile(r"ata: write lba=(\d+) status=0x[0-9a-f]+")
READ = re.compile(r"ata: sector lba=(\d+) status=0x[0-9a-f]+ checksum=\d+")
PAGE = 4096
FILE = b"".join(
    bytes((offset * 3 + (offset >> 8) + seed) & 255 for offset in range(PAGE))
    for seed in (5, 97)
)


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "memory-pressure" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644

    def boot_image(name, fixture, *extra_entries, defines=()):
        executable = fs_test.link_program(linker, folder, name, FIXTURES / fixture, defines)
        archive = fs_test.write_entries(folder / f"{name}.cpio", [
            ("bin", directory, b""),
            ("bin/init", regular | 0o111, executable),
            *extra_entries,
        ])
        return image(archive)

    def run(name, boot, drive=None, *, expect_fault=False):
        with qemu_monitor(boot, folder / f"{name}.log", folder / f"{name}.stderr.log",
                          memory_mib=3, deterministic=True, data_drive=drive,
                          persistent_data=drive is not None) as (_, process, logs):
            def complete():
                lines = logs().split("\n")[:-1]
                for line in lines:
                    if line == "fs: error initramfs process faulted" and expect_fault:
                        return lines
                    if line.startswith(("kernel panic:", "fs: error", "memory: error")):
                        raise RuntimeError("\n".join(lines))
                return lines if any(line.startswith("fs: complete ") for line in lines) else None

            return wait_for(complete, process, f"checking memory-pressure case {name}")

    def data_drive(path):
        # Keep the guest ATA flush while avoiding host fsync delays under icount.
        return {"driver": "file", "filename": str(path), "cache": {"no-flush": True}}

    clean = boot_image("clean", "memory_pressure.asm",
                       ("etc", directory, b""), ("etc/cache-data", regular, FILE))
    results = {"clean": verify_trace(run("serial", clean))}
    no_candidate = boot_image("no-candidate", "memory_pressure_swap.asm", defines=("SWAP_DISABLED=1",))
    results["no_candidate"] = verify_no_candidate(run("no-candidate", no_candidate, expect_fault=True))
    swap = boot_image("anonymous", "memory_pressure_swap.asm")
    for name, event, once in (
        ("swap", None, False),
        ("swap-write-once", "write_aio", True),
        ("swap-read-once", "read_aio", True),
        ("swap-write-permanent", "write_aio", False),
        ("swap-read-permanent", "read_aio", False),
    ):
        disk = folder / f"{name}.img"
        disk.write_bytes(bytes(64 * SECTOR))
        drive = data_drive(disk)
        if event:
            drive = inject(folder / f"{name}.conf", drive, event, once)
        permanent_error = name.endswith("-permanent")
        lines = run(name, swap, drive, expect_fault=permanent_error)
        results[name] = verify_swap(lines, disk.read_bytes(), name)
    lifecycle = boot_image("swap-slot-lifecycle", "swap_slot_lifecycle.asm")
    drive = folder / "swap-slot-lifecycle.img"
    drive.write_bytes(bytes(64 * SECTOR))
    results["slot_lifecycle"] = verify_slot_lifecycle(run("swap-slot-lifecycle", lifecycle, data_drive(drive)))
    (folder / "summary.json").write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    print("QEMU memory pressure: clean file eviction, anonymous swap and ATA error recovery verified")


def inject(config, disk, event, once):
    # Partial writes may read the destination through the same QEMU backend.
    # Arm read errors only after an ATA flush has made the first slot durable.
    arm_read = event == "read_aio"
    rules = [
        "[inject-error]", f'event = "{event}"', 'errno = "5"',
        f'sector = "{INJECT_LBA}"', 'immediately = "on"',
    ]
    if once:
        rules.append('once = "on"')
    if arm_read:
        rules.extend(('state = "2"', "", "[set-state]",
                      'event = "flush_to_disk"', 'new_state = "2"'))
    config.write_text("\n".join(rules) + "\n", encoding="ascii")
    return {"driver": "blkdebug", "config": str(config), "image": disk}


def victim_bytes(seed):
    return bytes((index * 9 + (index >> 9) + seed) & 255 for index in range(PAGE))


def verify_swap(lines, disk, name):
    def check(condition, reason):
        if not condition:
            raise RuntimeError(f"{name}: {reason}\n" + "\n".join(lines[-100:]))

    check(not any(line.startswith("page-cache: reclaim ") for line in lines),
          "anonymous-only fixture reclaimed a file page")
    outs = [match.groups() for line in lines if (match := OUT.fullmatch(line))]
    ins = [match.groups() for line in lines if (match := IN.fullmatch(line))]
    writes = [int(match[1]) for line in lines if (match := WRITE.fullmatch(line))]
    reads = [int(match[1]) for line in lines if (match := READ.fullmatch(line))]
    write_errors = lines.count(f"swap: write-failed address={VICTIM} result=-5")
    read_errors = lines.count(f"swap: read-failed address={VICTIM} slot=0 result=-5")
    complete = [line for line in lines if line.startswith("fs: complete ")]
    errors = [int(match[1]) for line in lines if
              (match := re.fullmatch(r"ata: error lba=(\d+) status=0x[0-9a-f]+ error=0x[0-9a-f]+", line))]
    write_retries = lines.count(f"memory: pressure swap-out retry pid=1 address={VICTIM}")
    discarded = [int(line.rsplit("=", 1)[1]) for line in lines if line.startswith("swap: discard ")]
    baseline = boot_pages(lines)
    page_sectors = list(range(FIRST_SWAP_LBA, FIRST_SWAP_LBA + PAGE // SECTOR))
    partial = list(range(FIRST_SWAP_LBA, INJECT_LBA))
    first = FIRST_SWAP_LBA * SECTOR
    last = first + PAGE
    check(len(disk) == 64 * SECTOR and disk[:first] == bytes(first)
          and disk[last:] == bytes(len(disk) - last),
          "swap writes changed another disk slot")

    if name.endswith("-permanent"):
        check(lines.count("process: fault pid=1 vector=14") == 1
              and f"fs: fault cleanup pages={baseline}" in lines
              and lines[-1] == "fs: error initramfs process faulted" and not complete,
              "permanent error did not terminate init and restore its free-page baseline")
    if name == "swap-write-permanent":
        fault = re.compile(rf"exception: vector=14 error=0x6 rip=0x[0-9a-f]+ cr2={PRESSURE}")
        check(sum(bool(fault.fullmatch(line)) for line in lines) == 1,
              "permanent write error happened at an unexpected fault")
        check(not outs and not ins and not reads and not discarded
              and write_errors == 2 and write_retries == 1
              and read_errors == 0,
              "permanent failure committed a slot or used an unexpected number of attempts")
        check(errors == [INJECT_LBA] * 2 and writes == partial * 2,
              "repeated write attempt failed at the wrong sector")
        cut = len(partial) * SECTOR
        check(disk[first:last] == victim_bytes(19)[:cut] + bytes(PAGE - cut),
              "the failed swap-out modified sectors beyond the injected error")
    elif name == "swap-read-permanent":
        check(outs == [(VICTIM, "0", "0", "1")] and not ins and discarded == [0],
              "failed swap-in lost its slot before process cleanup")
        check(writes == page_sectors and reads == partial * 2 and read_errors == 2
              and not write_errors and not write_retries and errors == [INJECT_LBA] * 2,
              "persistent read error did not retry the original slot exactly once")
        check(disk[first:last] == victim_bytes(19), "read failure changed the persisted page")
    else:
        check_success(lines)
        check(outs == [(VICTIM, "0", "0", "1")] * 2, "unexpected victim, slot, or freed frame count")
        check(ins == [(VICTIM, "0", "true")] * 2 and not discarded,
              "slot zero was not restored with write permission twice")
        check(lines.count(f"memory: pressure swap-out pid=1 address={VICTIM} pages=1") == 2,
              "swap-outs were not attributed to allocation pressure")
        check(lines.count(f"memory: pressure reclaim retry pid=1 address={PRESSURE} pages=1") == 2,
              "pressure faults did not retry with the released frame")
        out_positions = [index for index, line in enumerate(lines) if OUT.fullmatch(line)]
        in_positions = [index for index, line in enumerate(lines) if IN.fullmatch(line)]
        check(out_positions[0] < in_positions[0] < out_positions[1] < in_positions[1],
              "slot zero was reused before the first swap-in completed")
        expected_writes = partial + page_sectors * 2 if name == "swap-write-once" else page_sectors * 2
        expected_reads = partial + page_sectors * 2 if name == "swap-read-once" else page_sectors * 2
        check(writes == expected_writes and reads == expected_reads, "unexpected ATA sector sequence")
        check(write_errors == write_retries == (name == "swap-write-once")
              and read_errors == (name == "swap-read-once")
              and errors == [INJECT_LBA] * (write_errors + read_errors),
              "injected error did not occur exactly once")
        check(disk[first:last] == victim_bytes(73), "second swap-out did not persist the new payload")
    return {"swap_out": len(outs), "swap_in": len(ins), "slot_discards": discarded,
            "sectors_written": len(writes), "sectors_read": len(reads),
            "write_errors": write_errors, "read_errors": read_errors, "free_pages": baseline}


def boot_pages(lines):
    start = next((match for line in lines if
                  (match := re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", line))), None)
    if start is None:
        raise RuntimeError("missing free-page baseline\n" + "\n".join(lines[-100:]))
    return int(start[1])


def check_success(lines):
    baseline = boot_pages(lines)
    if (lines.count(f"fs: complete status=0 output=none pages={baseline}") != 1
            or any(line.startswith("process: fault ") for line in lines)):
        raise RuntimeError("pressure guest failed or leaked pages\n" + "\n".join(lines[-100:]))
    return baseline


def verify_slot_lifecycle(lines):
    baseline = check_success(lines)
    transitions = []
    for line in lines:
        if match := OUT.fullmatch(line):
            transitions.append(("out", match[1], int(match[2])))
        elif line.startswith("swap: discard slot="):
            transitions.append(("discard", int(line.rsplit("=", 1)[1])))
        elif IN.fullmatch(line):
            raise RuntimeError("remapping a discarded slot loaded stale data")
    expected = [("out", "0x601ff000", 0), ("discard", 0)] * 2
    if transitions != expected or "process: reap parent=1 pid=2 result=23" not in lines:
        raise RuntimeError("swap slot was not reclaimed by unmap and exit\n" + "\n".join(lines[-100:]))
    return {"slot_transitions": transitions, "free_pages": baseline}


def verify_no_candidate(lines):
    baseline = boot_pages(lines)
    unresolved = f"memory: pressure unresolved pid=1 address={PRESSURE} result=-12"
    if (unresolved not in lines or f"fs: fault cleanup pages={baseline}" not in lines
            or any(line.startswith(("swap: ", "page-cache: reclaim ", "memory: pressure reclaim retry "))
                   for line in lines)):
        raise RuntimeError("no-candidate fault did not preserve the reclaim baseline\n" + "\n".join(lines[-100:]))
    return {"error": -12, "address": PRESSURE, "free_pages": baseline}


def verify_trace(lines):
    baseline = check_success(lines)
    faults = [line for line in lines if line.startswith("filemap: fault pid=1 address=")]
    reclaim = [line for line in lines if line.startswith("page-cache: reclaim ")]
    retries = [line for line in lines if line.startswith("memory: pressure reclaim retry pid=1")]
    if len(retries) != 2 or any(line.startswith("swap: out ") for line in lines):
        raise RuntimeError("clean-page control did not reclaim twice without swap\n" + "\n".join(lines))
    addresses = [match.group(1) for line in faults
                 if (match := re.search(r"address=(0x[0-9a-f]+)", line))]
    if (addresses != ["0x601ff000", "0x60200000", "0x601ff000"]
            or any("mode=new" not in line for line in faults)):
        raise RuntimeError("archive page was not loaded before and after reclaim\n" + "\n".join(lines))
    offsets = [match.group(1) for line in reclaim if (match := re.search(r"offset=(\d+)", line))]
    if offsets != ["0", "1"]:
        raise RuntimeError("automatic clean-page reclaim was not observed\n" + "\n".join(lines))
    return {"archive_fills": len(faults), "reclaims": len(reclaim), "free_pages": baseline}
