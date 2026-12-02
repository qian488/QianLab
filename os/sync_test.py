"""Exercise QianOS scheduling and synchronization from ring 3."""

from pathlib import Path
import re
import stat

import fs_test


PROGRAM = Path(__file__).resolve().parent / "tests" / "sync" / "program.asm"
CASES = {
    "no-medium": ("PRIORITY=0", None),
    "inversion": ("PRIORITY=1", None),
    "inheritance": ("PRIORITY=2", None),
    "inheritance-timeout": ("PRIORITY=3", None),
    "wake-all": ("REQUEUE=0", 320),
    "requeue": ("REQUEUE=1", 320),
    "requeue-timeout": ("REQUEUE=2", 320),
    "ordinary-lock": ("ROBUST=0", 330),
    "robust-repaired": ("ROBUST=1", 330),
    "robust-poisoned": ("ROBUST=2", 330),
    "mutex-unmap": ("UNMAP_MUTEX=1", 340),
    "round-robin": ("WEIGHTED=0", 370),
    "weighted": ("WEIGHTED=3", 370),
    "round-robin-sleeper": ("WEIGHTED=0", "PERIODIC=1", 370),
    "weighted-sleeper": ("WEIGHTED=3", "PERIODIC=1", 370),
}


def events(lines, pattern):
    return [tuple(map(int, match.groups())) for line in lines if (match := re.fullmatch(pattern, line))]


def index(lines, pattern):
    for position, line in enumerate(lines):
        if re.fullmatch(pattern, line):
            return position
    raise RuntimeError(f"Missing event matching {pattern}")


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker):
    directory = target_dir / "sync" / ("release" if release else "debug")
    directory.mkdir(parents=True, exist_ok=True)
    logs = {}
    outputs = {}
    for name, (*defines, expected) in CASES.items():
        binary = fs_test.link_program(linker, directory, name, PROGRAM, defines)
        archive = fs_test.write_entries(directory / f"{name}.cpio", [
            ("bin", stat.S_IFDIR | 0o755, b""),
            ("bin/init", stat.S_IFREG | 0o755, binary),
        ])
        with qemu_monitor(image_for_archive(archive), directory / f"{name}.serial.log",
                          directory / f"{name}.qemu.stderr.log", deterministic=True) as (_, qemu, read):
            def completed():
                lines = read().split("\n")[:-1]
                for line in lines:
                    if line.startswith(("fs: error ", "memory: error ", "kernel panic:")):
                        raise RuntimeError(line)
                return lines if any(line.startswith("fs: complete ") for line in lines) else None

            lines = wait_for(completed, qemu, f"running synchronization case {name}")
        boot = events(lines, r"fs: boot path=/bin/init pages=(\d+)")
        result = events(lines, r"fs: complete status=(\d+) output=(\d+) pages=(\d+)")
        if len(boot) != 1 or len(result) != 1:
            raise RuntimeError(f"{name}: unexpected guest result {lines[-1]}")
        status, value, free_pages = result[0]
        if status or free_pages != boot[0][0] or (expected is not None and value != expected):
            raise RuntimeError(f"{name}: unexpected guest result {lines[-1]}")
        faults = events(lines, r"process: fault pid=(\d+) vector=(\d+)")
        if faults != ([(2, 6)] if name.startswith(("ordinary-", "robust-")) else []):
            raise RuntimeError(f"{name}: unexpected task faults {faults}")
        outputs[name] = value
        logs[name] = lines

    acquired = r"mutex: acquire pid=3 offset=0x0 result=0 tick=\d+"
    medium_done = "process: exit pid=4 status=44"
    if not (index(logs["inversion"], medium_done) < index(logs["inversion"], acquired)
            and index(logs["inheritance"], acquired) < index(logs["inheritance"], medium_done)
            and outputs["inversion"] >= 12
            and outputs["inheritance"] < outputs["inversion"]):
        raise RuntimeError("Priority inversion did not respond to inheritance as expected")
    for name, release_event in (
        ("inheritance", r"mutex: unlock pid=2 offset=0x0 tick=\d+"),
        ("inheritance-timeout", r"mutex: timeout pid=3 deadline=\d+ tick=\d+"),
    ):
        order = [
            index(logs[name], r"scheduler: priority pid=2 base=1 effective=3 tick=\d+"),
            index(logs[name], release_event),
            index(logs[name], r"scheduler: priority pid=2 base=1 effective=1 tick=\d+"),
        ]
        if order != sorted(order) or (name == "inheritance-timeout" and outputs[name] != 4):
            raise RuntimeError(f"{name}: owner did not restore base priority after releasing donation")

    wait = r"futex: block pid=[234] object=\d+ offset=0x0 value=2"
    attempts = [sum(bool(re.fullmatch(wait, line)) for line in logs[case])
                for case in ("wake-all", "requeue")]
    if attempts != [3, 1]:
        raise RuntimeError(f"Expected three versus one unnecessary sleeps, observed {attempts}")
    for name in ("requeue", "requeue-timeout"):
        index(logs[name], r"futex: requeue pid=1 source=0x4 target=0x0 woken=1 moved=2 tick=\d+")
    for pid in (3, 4):
        deadline, = events(logs["requeue-timeout"],
                           rf"futex: block pid={pid} object=\d+ offset=0x4 value=0 deadline=(\d+)")
        timeout, = events(logs["requeue-timeout"],
                          rf"futex: timeout pid={pid} object=\d+ offset=0x0 deadline=(\d+) tick=(\d+)")
        if timeout != (deadline[0], deadline[0]):
            raise RuntimeError(f"Migrated PID {pid} lost its deadline")

    index(logs["ordinary-lock"], r"futex: timeout pid=3 object=\d+ offset=0x0 deadline=\d+ tick=\d+")
    for name in ("robust-repaired", "robust-poisoned"):
        death = index(logs[name], "mutex: owner-dead pid=2 offset=0x0")
        recovery = index(logs[name], r"mutex: acquire pid=3 offset=0x0 result=-130 tick=\d+")
        if death >= recovery:
            raise RuntimeError(f"{name}: recovery did not follow owner death")

    samples = {}
    for name, target in (("round-robin", (233, 233, 234)), ("weighted", (100, 200, 400))):
        tasks = dict(events(logs[name], r"scheduler: sample pid=(\d+) ticks=(\d+)"))
        if set(tasks) != {2, 3, 4} or sum(tasks.values()) != 700:
            raise RuntimeError(f"{name}: invalid CPU-time sample {tasks}")
        sample = tuple(tasks[pid] for pid in (2, 3, 4))
        if any(abs(actual - expected) > 8 for actual, expected in zip(sample, target)):
            raise RuntimeError(f"{name}: CPU-time sample outside tolerance {sample}")
        samples[name] = sample
    print(f"QEMU priority wait ticks no-medium={outputs['no-medium']} "
          f"inversion={outputs['inversion']} inheritance={outputs['inheritance']} "
          f"timeout={outputs['inheritance-timeout']}")
    print(f"QEMU requeue unnecessary sleeps={attempts}, migrated deadlines and robust recovery verified")
    print(f"QEMU ring 3 CPU ticks round-robin={samples['round-robin']} weighted={samples['weighted']}")
    for name in ("round-robin-sleeper", "weighted-sleeper"):
        lines = logs[name]
        blocked = events(lines, r"futex: block pid=5 object=\d+ offset=0x28 value=0 deadline=(\d+)")
        timed_out = events(lines, r"futex: timeout pid=5 object=\d+ offset=0x28 deadline=(\d+) tick=(\d+)")
        markers = [int(match[1], 16) for line in lines
                   if (match := re.fullmatch(r"user: write_byte=0x([0-9a-f]{2})", line))]
        tasks = dict(events(lines, r"scheduler: sample pid=(\d+) ticks=(\d+)"))
        if (len(blocked) != 8 or timed_out != [(deadline, deadline) for deadline, in blocked]
                or len(markers) != 9 or set(tasks) != {2, 3, 4, 5} or sum(tasks.values()) != 700):
            raise RuntimeError(f"{name}: invalid periodic wakeup evidence")
        resumed = markers[:-1]
        delays = [observed - deadline for observed, (deadline,) in zip(resumed, blocked)]
        cpu_ticks = markers[-1]
        interval = max(later - earlier for earlier, later in zip(resumed, resumed[1:]))
        if (min(delays) < 0 or max(delays) > 8 or not 0 < cpu_ticks < 8 * len(blocked)
                or cpu_ticks != tasks[5]):
            raise RuntimeError(f"{name}: unexpected wakeup delays {delays} or CPU ticks {cpu_ticks}")
        print(f"QEMU {name}: wakeup delays={delays}, longest resume interval={interval}, "
              f"sleeper CPU ticks={cpu_ticks}")
