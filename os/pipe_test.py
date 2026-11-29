"""Verify anonymous pipes and their blocking semantics on a QEMU boot."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "pipe"
CAPACITY = 16
BLOCK = re.compile(r"pipe: block pid=(\d+) op=(read|write)")
WAKE = re.compile(r"pipe: wake pid=(\d+) op=(read|write) result=(-?\d+)")
TRANSFER = re.compile(r"pipe: transfer pid=(\d+) id=(\d+) op=(read|write) count=(\d+) queued=(\d+)")
ENDS = re.compile(r"pipe: ends id=(\d+) readers=(\d+) writers=(\d+)")
FAULT = re.compile(r"exception: vector=6 error=0x0 rip=(0x[0-9a-f]+)")
PHASES = (
    (2, "/bin/writer", "a", "0x1e", "read", 1, 0),
    (3, "/bin/reader", "b", "0x30", "write", 8, 0),
    (4, "/bin/fault", "c", "0x2e", "write", -32, -5),
    (5, "/bin/closer", "d", "0x20", "read", 0, 0),
)
PARENT_CHECKS = {
    70: "rejecting an inaccessible pipe descriptor destination",
    71: "rejecting I/O on the wrong endpoint",
    72: "rejecting invalid descriptor inheritance without retaining endpoints",
    73: "reading the first byte after an empty-pipe block",
    74: "preserving bytes after EFAULT and draining the remaining bytes before EOF",
    75: "filling the pipe and preserving queue contents after a bad write buffer",
    76: "completing a short write after a full-pipe block",
    77: "returning EPIPE when the reader faults",
    78: "returning EOF when the last writer closes",
    79: "rejecting a fifth simultaneous pipe",
    80: "reusing released pipe slots and descriptors",
    81: "publishing the success value",
    87: "completing zero-length I/O without accessing its pointer",
    88: "rejecting another pipe when the system pipe table is full",
}


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = target_dir / "pipe" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    programs = (
        ("init", "parent.asm", ()),
        ("writer", "child.asm", ("WRITER",)),
        ("reader", "child.asm", ("READER",)),
        ("fault", "child.asm", ("FAULT",)),
        ("closer", "child.asm", ("CLOSER",)),
    )
    entries = [("bin", stat.S_IFDIR | 0o755, b"")]
    for name, source, defines in programs:
        binary = fs_test.link_program(linker, folder, name, FIXTURES / source, defines=defines)
        entries.append((f"bin/{name}", stat.S_IFREG | 0o755, binary))
    archive = fs_test.write_entries(folder / "initramfs.cpio", entries)

    with qemu_monitor(image_for_archive(archive), folder / "serial.log",
                      folder / "qemu.stderr.log", deterministic=True) as (qmp, process, logs):
        def checked_logs():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "pipe: error")):
                    raise RuntimeError(line)
                if line.startswith("exception:") and not FAULT.fullmatch(line):
                    raise RuntimeError(line)
            return lines

        def input_gate(pid, operation):
            lines = checked_logs()
            if any(line.startswith("fs: complete ") for line in lines):
                verify_trace(lines)
                raise RuntimeError(f"Pipe experiment completed before the key for child {pid}")
            child = f"process: block pid={pid} on=keyboard"
            parent = f"pipe: block pid=1 op={operation}"
            # The two write phases share a parent-block marker. Scope the gate to the
            # current child so an earlier write block cannot release the next phase.
            spawn = next((i for i, line in enumerate(lines)
                          if line.startswith(f"process: spawn parent=1 pid={pid} ")), None)
            if spawn is None:
                return False
            phase = lines[spawn:]
            if any(line.startswith((f"process: wake pid={pid} ", f"process: exit pid={pid} ",
                                    f"process: fault pid={pid} ", "pipe: wake pid=1 "))
                   for line in phase):
                raise RuntimeError(f"Pipe phase for child {pid} advanced before host input")
            return child in phase and parent in phase

        for pid, _, key, _, operation, _, _ in PHASES:
            wait_for(lambda: input_gate(pid, operation), process,
                     f"waiting for child {pid} and the blocked pipe {operation}")
            qmp_command(qmp, "input-send-event", {"events": [
                {"type": "key", "data": {"key": {"type": "qcode", "data": key}, "down": down}}
                for down in (True, False)
            ]})

        def completed():
            lines = checked_logs()
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for the QEMU pipe experiment")
        verify_trace(lines)
    print("QEMU pipes: blocked reads and writes, FIFO data, EOF, EPIPE and resource reclamation")


def verify_trace(lines):
    events = [line for line in lines if line.startswith(("fs:", "process:", "pipe:", "exception:"))]
    if len(events) < 2:
        raise RuntimeError("Pipe experiment did not report a start and completion")
    boot = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", events[0])
    done = re.fullmatch(r"fs: complete status=(\d+) output=(\S+) pages=(\d+)", events[-1])
    if not boot or not done:
        raise RuntimeError("Unexpected pipe experiment start or completion:\n" + "\n".join(events))
    if done[1] != "0":
        check = PARENT_CHECKS.get(int(done[1]), "unknown pipe check")
        raise RuntimeError(f"Guest /bin/init failed {check}: {events[-1]}")
    if done[2] != "1616" or done[3] != boot[1] or int(done[3]) == 0:
        raise RuntimeError(f"Unexpected pipe output or unreclaimed pages: {events[-1]}")

    phase_start = 1
    for pid, path, _, keycode, operation, result, status in PHASES:
        reaped = f"process: reap parent=1 pid={pid} result={status}"
        phase_end = position(events, reaped, phase_start)
        verify_phase(events[phase_start:phase_end], pid, path, keycode, operation, result, status)
        phase_start = phase_end + 1

    tail = events[phase_start:-1]
    if not tail or tail[-1] != "process: exit pid=1 status=0":
        raise RuntimeError("Unexpected events after the final child was reaped:\n"
                           + "\n".join(tail))
    verify_reuse(tail[:-1])


def position(events, expected, start=0):
    try:
        return events.index(expected, start)
    except ValueError as error:
        raise RuntimeError(f"Pipe trace is missing {expected}") from error


def verify_phase(events, pid, path, keycode, operation, result, status):
    spawn = position(events, f"process: spawn parent=1 pid={pid} path={path}")
    keyboard_block = position(events, f"process: block pid={pid} on=keyboard", spawn + 1)
    key_wake = position(events, f"process: wake pid={pid} key={keycode}", keyboard_block + 1)
    parent_block = position(events, f"pipe: block pid=1 op={operation}", spawn + 1)
    pipe_wake = position(events, f"pipe: wake pid=1 op={operation} result={result}", key_wake + 1)
    if parent_block >= key_wake:
        raise RuntimeError(f"Child {pid} received a key before the parent blocked on the pipe")

    waited = [line for line in events if re.fullmatch(rf"process: wait parent=1 pid={pid} (ready|blocked)", line)]
    if len(waited) != 1:
        raise RuntimeError(f"Expected one wait on child {pid}, found {waited}")
    if status == 0:
        finished = position(events, f"process: exit pid={pid} status=0", key_wake + 1)
    else:
        exception = [(i, FAULT.fullmatch(line)) for i, line in enumerate(events) if line.startswith("exception:")]
        if (len(exception) != 1 or not exception[0][1] or exception[0][0] <= key_wake
                or not 0x40005000 <= int(exception[0][1][1], 16) < 0x40006000):
            raise RuntimeError(f"Expected a recoverable invalid opcode in child {pid}")
        finished = position(events, f"process: fault pid={pid} vector=6", exception[0][0] + 1)
        if finished >= pipe_wake:
            raise RuntimeError(f"Parent resumed writing before child {pid} faulted")
    wait_index = position(events, waited[0], pipe_wake + 1)
    if (wait_index > finished) != waited[0].endswith("ready"):
        raise RuntimeError(f"Wait state disagrees with child {pid} completion order: {waited[0]}")

    blocks = [BLOCK.fullmatch(line) for line in events if line.startswith("pipe: block")]
    wakes = [WAKE.fullmatch(line) for line in events if line.startswith("pipe: wake")]
    if any(match is None for match in blocks + wakes):
        raise RuntimeError(f"Malformed pipe block or wake for child {pid}")
    if [match.groups() for match in blocks] != [("1", operation)]:
        raise RuntimeError(f"Unexpected pipe waiters for child {pid}")
    if [match.groups() for match in wakes] != [("1", operation, str(result))]:
        raise RuntimeError(f"Unexpected pipe wake results for child {pid}")

    verify_buffer(events, pid, operation, result, parent_block, pipe_wake)


def verify_buffer(events, child, operation, result, block_index, wake_index):
    reader = 1 if operation == "read" else child
    writer = child if operation == "read" else 1
    queue = {}
    endpoints = {}
    transferred = []
    for index, event in enumerate(events):
        if match := ENDS.fullmatch(event):
            pipe, readers, writers = map(int, match.groups())
            endpoints[pipe] = (readers, writers)
            if (readers, writers) == (0, 0):
                queue[pipe] = 0
        elif match := TRANSFER.fullmatch(event):
            pid, pipe, direction, count, depth = match.groups()
            pid, pipe, count, depth = map(int, (pid, pipe, count, depth))
            if pid != (reader if direction == "read" else writer) or not count:
                raise RuntimeError(f"Invalid pipe transfer: {event}")
            readers, writers = endpoints.get(pipe, (0, 0))
            if not readers or (direction == "write" and not writers):
                raise RuntimeError(f"Transfer occurred without the necessary pipe ends: {event}")
            expected_depth = queue.get(pipe, 0) + (count if direction == "write" else -count)
            if depth != expected_depth or not 0 <= depth <= CAPACITY:
                raise RuntimeError(f"Pipe queue did not account for the transfer: {event}")
            queue[pipe] = depth
            transferred.append((index, pid, direction, count, depth))
        elif event.startswith("pipe:") and not (BLOCK.fullmatch(event) or WAKE.fullmatch(event)):
            raise RuntimeError(f"Unexpected pipe event: {event}")
    if not endpoints or any(counts != (0, 0) for counts in endpoints.values()):
        raise RuntimeError(f"Pipe ends leaked after child {child} exited: {endpoints}")
    before = [event for event in transferred if event[0] < block_index]
    after = [event for event in transferred if block_index < event[0] < wake_index]
    if result <= 0:
        exhausted = any(
            match and match[2 if operation == "write" else 3] == "0"
            for match in map(ENDS.fullmatch, events[block_index + 1:wake_index])
        )
        if not exhausted:
            raise RuntimeError(f"Pipe for child {child} woke before its peer end was closed")
    read_counts = [count for _, _, direction, count, _ in transferred if direction == "read"]
    write_counts = [count for _, _, direction, count, _ in transferred if direction == "write"]
    if child == 2:
        if read_counts != [1, 2] or write_counts != [3]:
            raise RuntimeError(f"Incorrect transfer, pointer rollback or drain before EOF: {transferred}")
    elif child == 3:
        if write_counts != [CAPACITY, 8] or not read_counts or read_counts[0] != 8 or sum(read_counts) != 24:
            raise RuntimeError(f"Incorrect pipe capacity, partial write or wrapped read: {transferred}")
    elif child == 4 and (write_counts != [CAPACITY] or read_counts):
        raise RuntimeError(f"Broken pipe accepted data after its reader faulted: {transferred}")
    elif child == 5 and transferred:
        raise RuntimeError(f"The empty pipe transferred data before EOF: {transferred}")

    if operation == "write" and (not before or before[-1][4] != CAPACITY):
        raise RuntimeError(f"Parent blocked writing before filling a pipe for child {child}")
    if result > 0 and not any(pid == 1 and direction == operation and count == result
                              for _, pid, direction, count, _ in after):
        raise RuntimeError(f"Parent's wake for child {child} has no matching resumed transfer")


def verify_reuse(events):
    endpoints = {}
    created = set()
    closed = set()
    reused = set()
    peak = 0
    for event in events:
        match = ENDS.fullmatch(event)
        if not match:
            raise RuntimeError(f"Unexpected event during pipe capacity checks: {event}")
        pipe, readers, writers = map(int, match.groups())
        before = endpoints.get(pipe, (0, 0))
        after = (readers, writers)
        if after == (1, 1) and before == (0, 0):
            if pipe in closed:
                reused.add(pipe)
            created.add(pipe)
        elif after == (0, 0) and sum(before) == 1:
            closed.add(pipe)
        elif sum(before) != 2 or sum(after) != 1:
            raise RuntimeError(f"Unexpected endpoint count during pipe capacity checks: {event}")
        endpoints[pipe] = after
        peak = max(peak, sum(any(counts) for counts in endpoints.values()))
    if (peak != 4 or created != closed or reused != {2, 3}
            or any(any(counts) for counts in endpoints.values())):
        raise RuntimeError("Expected four simultaneous pipes with full cleanup and reuse of slots 2 and 3")
