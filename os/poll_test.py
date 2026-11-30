"""Verify descriptor readiness, timeout and hangup in QEMU."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "poll"
BLOCK = "poll: block pid=1 nfds=2"
WAKE = re.compile(r"poll: wake pid=1 result=(-?\d+) tick=(\d+)")
PHASES = (
    (2, "a", "0x1e", "pipe: transfer pid=2 id=0 op=write count=1 queued=1"),
    (3, "b", "0x30", "pipe: transfer pid=3 id=1 op=write count=1 queued=1"),
    (2, "c", "0x2e", "pipe: ends id=0 readers=1 writers=0"),
    (3, "d", "0x20", "pipe: ends id=1 readers=1 writers=0"),
)


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = target_dir / "poll" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    entries = [("bin", stat.S_IFDIR | 0o755, b"")]
    for name, source, defines in (("init", "parent.asm", ()),
                                  ("poll-a", "child.asm", ("WRITER_A",)),
                                  ("poll-b", "child.asm", ("WRITER_B",))):
        program = fs_test.link_program(linker, folder, name, FIXTURES / source, defines)
        entries.append((f"bin/{name}", stat.S_IFREG | 0o755, program))
    archive = fs_test.write_entries(folder / "initramfs.cpio", entries)
    with qemu_monitor(image_for_archive(archive), folder / "serial.log", folder / "qemu.stderr.log",
                      deterministic=True) as (qmp, process, logs):
        def checked_logs():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "exception:")):
                    raise RuntimeError(line)
                if match := re.fullmatch(r"fs: complete status=([1-9]\d*) .*", line):
                    raise RuntimeError(f"Guest poll check failed with status {match[1]}")
            return lines

        for count, (pid, key, _, _) in enumerate(PHASES, 1):
            def gate():
                lines = checked_logs()
                if (lines.count(BLOCK) > count
                        or sum(bool(WAKE.fullmatch(line)) for line in lines) > count
                        or any(line.startswith("fs: complete ") for line in lines)):
                    raise RuntimeError(f"poll advanced before QMP key {key}")
                return lines.count(BLOCK) == count and lines.count(
                    f"process: block pid={pid} on=keyboard") >= (1 if count <= 2 else 2)

            wait_for(gate, process, f"waiting for poll block {count} and writer {pid}")
            qmp_command(qmp, "input-send-event", {"events": [
                {"type": "key", "data": {"key": {"type": "qcode", "data": key}, "down": down}}
                for down in (True, False)
            ]})

        def completed():
            lines = checked_logs()
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        verify_trace(wait_for(completed, process, "waiting for poll experiment"))
    print("QEMU poll verified timeout, readiness of either pipe, hangup and page reclamation")


def verify_trace(lines):
    boots = [match[1] for line in lines
             if (match := re.fullmatch(r"fs: boot path=/bin/init pages=([1-9]\d*)", line))]
    if len(boots) != 1 or lines[-1] != f"fs: complete status=0 output=321 pages={boots[0]}":
        raise RuntimeError("Unexpected poll result or unreclaimed pages")
    poll = [(idx, line) for idx, line in enumerate(lines) if line.startswith("poll: ")]
    if len(poll) != 10:
        raise RuntimeError(f"Expected a timeout and four blocked poll calls, got {poll}")
    (_, timed_block), (_, timed_wake) = poll[:2]
    deadline = re.fullmatch(r"poll: block pid=1 nfds=2 deadline=(\d+)", timed_block)
    timeout = WAKE.fullmatch(timed_wake)
    if not deadline or not timeout or timeout[1] != "0" or int(timeout[2]) < int(deadline[1]):
        raise RuntimeError(f"Invalid timer completion: {timed_block}, {timed_wake}")
    for phase, ((begin, block), (end, wake)) in enumerate(zip(poll[2::2], poll[3::2])):
        pid, _, code, cause = PHASES[phase]
        result = WAKE.fullmatch(wake)
        between = lines[begin + 1:end]
        key = f"process: wake pid={pid} key={code}"
        if (block != BLOCK or not result or result[1] != "1" or key not in between
                or cause not in between or between.index(key) >= between.index(cause)):
            raise RuntimeError(f"Poll phase {phase + 1} woke without the expected event: {between}")

    transfer_indices = [index for index, line in enumerate(lines) if line.startswith("pipe: transfer ")]
    transfers = [lines[index] for index in transfer_indices]
    if transfers != [
        PHASES[0][-1], "pipe: transfer pid=1 id=0 op=read count=1 queued=0",
        PHASES[1][-1], "pipe: transfer pid=1 id=1 op=read count=1 queued=0",
        "pipe: transfer pid=1 id=0 op=write count=16 queued=16",
        "pipe: transfer pid=1 id=0 op=read count=1 queued=15",
        "pipe: transfer pid=1 id=0 op=write count=1 queued=1",
        "pipe: transfer pid=1 id=0 op=read count=1 queued=0",
    ]:
        raise RuntimeError(f"poll consumed data or the wrong pipe was read: {transfers}")
    buffered, drained = transfer_indices[-2:]
    if "pipe: ends id=0 readers=1 writers=0" not in lines[buffered + 1:drained]:
        raise RuntimeError("The last writer did not close while a byte was buffered")
    for pid, pipe in ((2, 0), (3, 1)):
        if (f"process: reap parent=1 pid={pid} result=0" not in lines
                or f"pipe: ends id={pipe} readers=0 writers=0" not in lines):
            raise RuntimeError(f"Pipe {pipe} or writer {pid} was not reclaimed")
