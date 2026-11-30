"""Verify lock cmpxchg plus futex mutual exclusion against a racy control."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "atomic_lock"
BLOCK = re.compile(r"futex: block pid=(\d+) object=(\d+) offset=(0x[0-9a-f]+) value=(\d+)")
WAKE = re.compile(r"futex: wake pid=(\d+) object=(\d+) offset=(0x[0-9a-f]+) limit=(\d+) woken=(\d+)")
FIRST_TOUCH = re.compile(r"exception: vector=14 error=0x6 rip=0x[0-9a-f]+ cr2=(0x60300000|0x60300004)")
STACK_WRITE = re.compile(r"exception: vector=14 error=0x7 rip=0x[0-9a-f]+ cr2=0x7ffffff8")


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = target_dir / "atomic-lock" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    cases = (("lock", "lock.asm"), ("race", "race.asm"))
    results = {}
    for name, source in cases:
        binary = fs_test.link_program(linker, folder, name, FIXTURES / source)
        archive = fs_test.write_entries(
            folder / f"{name}.cpio",
            [("bin", stat.S_IFDIR | 0o755, b""), ("bin/init", stat.S_IFREG | 0o755, binary)],
        )
        with qemu_monitor(
            image_for_archive(archive),
            folder / f"{name}.serial.log",
            folder / f"{name}.qemu.stderr.log",
            deterministic=True,
        ) as (qmp, process, logs):
            def checked_logs():
                lines = logs().split("\n")[:-1]
                for line in lines:
                    if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault")):
                        raise RuntimeError(line)
                    if line.startswith("exception:"):
                        if not FIRST_TOUCH.fullmatch(line) and not (name == "lock" and STACK_WRITE.fullmatch(line)):
                            raise RuntimeError(line)
                return lines

            def completed():
                lines = checked_logs()
                return lines if any(line.startswith("fs: complete ") for line in lines) else None

            if name == "lock":
                def both_blocked():
                    lines = checked_logs()
                    if any(line.startswith("fs: complete ") for line in lines):
                        raise RuntimeError(f"Atomic lock exited before contention: {lines[-1]}")
                    return ("process: block pid=2 on=keyboard" in lines
                            and any((match := BLOCK.fullmatch(line)) and match[1] == "3"
                                    for line in lines))

                wait_for(both_blocked, process, "waiting for the lock holder and contender to block")
                qmp_command(qmp, "input-send-event", {"events": [
                    {"type": "key", "data": {"key": {"type": "qcode", "data": "a"}, "down": down}}
                    for down in (True, False)
                ]})

            lines = wait_for(completed, process, f"waiting for {name} atomic experiment")
        results[name] = lines

    for name, count, exits in (("lock", 16, (41, 42)), ("race", 8, (51, 52))):
        lines = results[name]
        boot = re.fullmatch(r"fs: boot path=/bin/init pages=([1-9]\d*)",
                            next((line for line in lines if line.startswith("fs: boot ")), ""))
        done = re.fullmatch(rf"fs: complete status=0 output={count} pages=([1-9]\d*)", lines[-1])
        if not boot or not done or boot[1] != done[1]:
            raise RuntimeError(f"{name} returned an unexpected result: {lines[-1]}")
        for pid, status in enumerate(exits, 2):
            if lines.count(f"process: exit pid={pid} status={status}") != 1:
                raise RuntimeError(f"{name} did not collect the expected result from PID {pid}")

    lock_lines = results["lock"]
    fork = next(index for index, line in enumerate(lock_lines) if line.startswith("process: fork "))
    if (any(line.startswith("futex:") for line in lock_lines[:fork])
            or any(line.startswith("futex:") for line in results["race"])):
        raise RuntimeError("Uncontended lock cycle or racy control entered the futex slow path")
    first_block = next((index for index, line in enumerate(lock_lines) if BLOCK.fullmatch(line)), None)
    if first_block is None:
        raise RuntimeError("Lock contender did not sleep")
    block = BLOCK.fullmatch(lock_lines[first_block])
    if block.group(1, 3, 4) != ("3", "0x0", "2"):
        raise RuntimeError(f"Unexpected lock contention: {block[0]}")
    handoff = [
        "process: block pid=2 on=keyboard",
        block[0],
        "process: wake pid=2 key=0x1e",
        f"futex: ready pid=3 object={block[2]} offset=0x0",
        f"futex: wake pid=2 object={block[2]} offset=0x0 limit=1 woken=1",
    ]
    positions = [lock_lines.index(event) if event in lock_lines else -1 for event in handoff]
    if -1 in positions or positions != sorted(positions):
        raise RuntimeError("Lock holder did not release the sleeping contender after the key")
    print("QEMU atomic lock verified no-syscall fast path, futex handoff, and counts 16 versus 8")
