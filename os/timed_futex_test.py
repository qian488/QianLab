"""Verify PIT-driven timed futex expiry and wake-versus-timeout ordering."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURE = Path(__file__).resolve().parent / "tests" / "timed_futex" / "program.asm"
TIMEOUT = re.compile(
    r"futex: timeout pid=(\d+) object=(\d+) offset=(0x[0-9a-f]+) "
    r"deadline=(\d+) tick=(\d+)"
)
BLOCK = re.compile(
    r"futex: block pid=(\d+) object=(\d+) offset=(0x[0-9a-f]+) "
    r"value=(\d+) deadline=(\d+)"
)
WAKE = re.compile(
    r"futex: wake pid=(\d+) object=(\d+) offset=(0x[0-9a-f]+) limit=(\d+) woken=(\d+)"
    r"(?: tick=(\d+))?"
)
FIRST_TOUCH = re.compile(r"exception: vector=14 error=0x6 rip=0x[0-9a-f]+ cr2=0x60200000")


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = target_dir / "timed-futex" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    binary = fs_test.link_program(linker, folder, "init", FIXTURE)
    archive = fs_test.write_entries(
        folder / "initramfs.cpio",
        [("bin", stat.S_IFDIR | 0o755, b""), ("bin/init", stat.S_IFREG | 0o755, binary)],
    )
    with qemu_monitor(
        image_for_archive(archive),
        folder / "serial.log",
        folder / "qemu.stderr.log",
        deterministic=True,
    ) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if (line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault"))
                        or line.startswith("exception:") and not FIRST_TOUCH.fullmatch(line)):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for timed futex experiment")

    boot = re.fullmatch(r"fs: boot path=/bin/init pages=([1-9]\d*)",
                        next((line for line in lines if line.startswith("fs: boot ")), ""))
    done = re.fullmatch(r"fs: complete status=0 output=1918 pages=([1-9]\d*)", lines[-1])
    if not boot or not done or boot[1] != done[1]:
        raise RuntimeError(f"Timed futex returned an unexpected result: {lines[-1]}")

    def records(prefix, pattern, count):
        matches = [(index, pattern.fullmatch(line)) for index, line in enumerate(lines)
                   if line.startswith(prefix)]
        if len(matches) != count or any(match is None for _, match in matches):
            raise RuntimeError(f"Expected {count} well-formed records beginning with {prefix}")
        return matches

    (short_index, short), (long_index, long), (guard_index, guard) = records("futex: block ", BLOCK, 3)
    (timeout_index, timeout), (guard_end, elapsed), (zero_index, zero) = records("futex: timeout ", TIMEOUT, 3)
    (wake_index, wake), (late_index, late) = records("futex: wake ", WAKE, 2)
    object_id = short[2]
    if short.group(1, 3, 4) != ("2", "0x0", "0") or (
            long.group(1, 2, 3, 4) != ("3", object_id, "0x0", "0")):
        raise RuntimeError("Expected PID 2 and PID 3 to queue on the same zero word")
    if (timeout.group(1, 2, 3, 4) != ("2", object_id, "0x0", short[5])
            or timeout[4] != timeout[5]
            or not int(short[5]) < int(long[5])):
        raise RuntimeError(f"PIT did not expire the short waiter at its deadline: {timeout[0]}")
    if zero.group(1, 2, 3) != ("1", object_id, "0x0") or zero[4] != zero[5]:
        raise RuntimeError(f"Zero timeout did not expire immediately: {zero[0]}")
    if (guard.group(1, 2, 3, 4) != ("1", object_id, "0x4", "0")
            or elapsed.group(1, 2, 3, 4, 5) != ("1", object_id, "0x4", guard[5], guard[5])
            or int(elapsed[5]) <= int(long[5])):
        raise RuntimeError("Guest did not run past the long waiter's original deadline")
    if wake.group(1, 2, 3, 4, 5) != ("1", object_id, "0x0", "1", "1") or (
            late.group(1, 2, 3, 4, 5) != ("1", object_id, "0x0", "1", "0")):
        raise RuntimeError(f"Unexpected wake results: {wake[0]} / {late[0]}")
    if wake[6] != short[5]:
        raise RuntimeError(f"Wake did not occur at the short waiter's deadline: {wake[0]}")

    def position(event):
        if lines.count(event) != 1:
            raise RuntimeError(f"Expected one {event} record")
        return lines.index(event)

    wait = position("process: wait parent=1 pid=2 blocked")
    short_exit = position("process: exit pid=2 status=101")
    long_exit = position("process: exit pid=3 status=102")
    ready = position(f"futex: ready pid=3 object={object_id} offset=0x0")
    if not (short_index < long_index < timeout_index and wait < timeout_index
            < short_exit < ready < wake_index < long_exit < guard_index < guard_end < late_index < zero_index):
        raise RuntimeError("Timeout and wake events did not follow the expected order")
    print(f"QEMU timed futex verified PIT expiry at tick {timeout[5]}, wake at tick {wake[6]} "
          f"before the long deadline {long[5]}, and wake count 0 after tick {elapsed[5]}")
