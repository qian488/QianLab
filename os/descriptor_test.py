"""Verify descriptor redirection and a two-stage pipeline in QEMU."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "descriptor"
KEY_BLOCK = "process: block pid=1 on=keyboard"
KEY_WAKE = "process: wake pid=1 key=0x1e"
PRODUCER_EXIT = "process: exit pid=2 status=31"
INPUT_DRAINED = "pipe: transfer pid=3 id=0 op=read count=5 queued=0"
READ_BLOCK = "pipe: block pid=3 op=read"
READ_EOF = "pipe: wake pid=3 op=read result=0"
WRITER_CLOSED = "pipe: ends id=0 readers=1 writers=0"
UPPER_WRITE = "pipe: transfer pid=3 id=1 op=write count=5 queued=5"


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = target_dir / "descriptor" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    entries = [("bin", stat.S_IFDIR | 0o755, b""), ("etc", stat.S_IFDIR | 0o755, b""),
               ("etc/message", stat.S_IFREG | 0o644, b"ABC"),
               ("etc/other", stat.S_IFREG | 0o644, b"XYZ")]
    for name, source, defines in (("producer", "stage.asm", ("PRODUCER",)),
                                  ("upper", "stage.asm", ("UPPER",))):
        program = fs_test.link_program(linker, folder, name, FIXTURES / source, defines)
        entries.append((f"bin/{name}", stat.S_IFREG | 0o755, program))
    for case, defines in (("close-early", ()), ("retain-writer", ("RETAIN_WRITER",))):
        run_folder = folder / case
        run_folder.mkdir(exist_ok=True)
        init = fs_test.link_program(linker, run_folder, "init", FIXTURES / "parent.asm", defines)
        archive = fs_test.write_entries(run_folder / "initramfs.cpio", [
            *entries, ("bin/init", stat.S_IFREG | 0o755, init)
        ])
        verify_run(image_for_archive(archive), run_folder, bool(defines), qemu_monitor, wait_for, qmp_command)
    print("QEMU dup2 verified shared offsets, pipeline bytes, and EOF after the last writer closed")


def verify_run(image, folder, retain_writer, qemu_monitor, wait_for, qmp_command):
    with qemu_monitor(image, folder / "serial.log", folder / "qemu.stderr.log",
                      deterministic=True) as (qmp, process, logs):
        def checked_logs():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault ")):
                    raise RuntimeError(line)
            return lines

        if retain_writer:
            def gate():
                lines = checked_logs()
                if any(line.startswith("fs: complete ") for line in lines):
                    verify_trace(lines, retain_writer)
                    raise RuntimeError("Descriptor experiment completed before QMP sent a key")
                if any(line in lines for line in (KEY_WAKE, WRITER_CLOSED, READ_EOF, UPPER_WRITE)):
                    raise RuntimeError("Pipeline advanced while init still held fd 3")
                if not all(line in lines for line in (KEY_BLOCK, PRODUCER_EXIT, INPUT_DRAINED)):
                    return False
                if READ_BLOCK not in lines[lines.index(INPUT_DRAINED) + 1:]:
                    return False
                last_ends = next(line for line in reversed(lines) if line.startswith("pipe: ends id=0 "))
                if last_ends != "pipe: ends id=0 readers=1 writers=1":
                    raise RuntimeError(f"Expected one retained writer at the EOF gate: {last_ends}")
                return True

            wait_for(gate, process, "waiting for the empty pipeline read and the last writer")
            qmp_command(qmp, "input-send-event", {"events": [
                {"type": "key", "data": {"key": {"type": "qcode", "data": "a"}, "down": down}}
                for down in (True, False)
            ]})

        def completed():
            lines = checked_logs()
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        verify_trace(wait_for(completed, process, "waiting for descriptor pipeline"), retain_writer)


def verify_trace(lines, retain_writer):
    boots = [match[1] for line in lines
             if (match := re.fullmatch(r"fs: boot path=/bin/init pages=([1-9]\d*)", line))]
    if len(boots) != 1 or lines[-1] != f"fs: complete status=0 output=2132 pages={boots[0]}":
        raise RuntimeError("Unexpected descriptor result or unreclaimed pages:\n" + "\n".join(lines))
    duplicates = [line for line in lines if line.startswith("fd: dup2 ")]
    if sorted(duplicates) != sorted([
        "fd: dup2 pid=1 old=0 new=1", "fd: dup2 pid=1 old=0 new=1",
        "fd: dup2 pid=2 old=3 new=5", "fd: dup2 pid=2 old=5 new=1",
        "fd: dup2 pid=3 old=2 new=0", "fd: dup2 pid=3 old=5 new=1",
    ]):
        raise RuntimeError(f"Unexpected descriptor replacements: {duplicates}")
    execs = {}
    for line in lines:
        if match := re.fullmatch(
            r"process: exec pid=(\d+) path=(/bin/\w+) argc=0 old-root=(0x[0-9a-f]+) "
            r"new-root=(0x[0-9a-f]+) pages-before=\d+ pages-after=\d+", line
        ):
            pid, path, old_root, new_root = match.groups()
            if pid in execs or old_root == new_root:
                raise RuntimeError(f"Image replacement did not change the page-table root: {line}")
            execs[pid] = (path, lines.index(line))
    if {pid: path for pid, (path, _) in execs.items()} != {"2": "/bin/producer", "3": "/bin/upper"}:
        raise RuntimeError(f"Unexpected replacement programs: {execs}")

    transfers = [(index, line) for index, line in enumerate(lines) if line.startswith("pipe: transfer ")]
    if [line for _, line in transfers] != [
        "pipe: transfer pid=2 id=0 op=write count=5 queued=5",
        INPUT_DRAINED,
        UPPER_WRITE,
        "pipe: transfer pid=1 id=1 op=read count=5 queued=0",
    ] or (
        execs["2"][1] >= transfers[0][0] or execs["3"][1] >= transfers[1][0]
    ):
        raise RuntimeError(f"Pipeline did not transfer five bytes through both redirected programs: {transfers}")

    for pid, status, pipe in ((2, 31, 0), (3, 32, 1)):
        exit_line = f"process: exit pid={pid} status={status}"
        reap_line = f"process: reap parent=1 pid={pid} result={status}"
        if (exit_line not in lines or reap_line not in lines or lines.index(exit_line) >= lines.index(reap_line)
                or f"pipe: ends id={pipe} readers=0 writers=0" not in lines):
            raise RuntimeError(f"PID {pid} or pipe {pipe} was not reclaimed")

    eof_events = (KEY_BLOCK, KEY_WAKE, WRITER_CLOSED, READ_EOF)
    for event in eof_events:
        if lines.count(event) > 1:
            raise RuntimeError(f"Duplicate event in the descriptor trace: {event}")

    drained = transfers[1][0]
    upper_write = transfers[2][0]
    if WRITER_CLOSED not in lines or lines.index(WRITER_CLOSED) >= upper_write:
        raise RuntimeError("The transformer wrote before the input pipe lost its last writer")
    eof_reads = [index for index in range(drained + 1, upper_write) if lines[index] == READ_BLOCK]
    if eof_reads:
        if len(eof_reads) != 1 or READ_EOF not in lines:
            raise RuntimeError("An empty read did not complete exactly once with EOF")
        if not eof_reads[0] < lines.index(WRITER_CLOSED) < lines.index(READ_EOF) < upper_write:
            raise RuntimeError("The empty read resumed before its last writer closed")
    elif READ_EOF in lines:
        raise RuntimeError("The trace recorded an EOF wake without a blocked empty read")

    if retain_writer:
        if not eof_reads or not all(event in lines for event in (KEY_BLOCK, KEY_WAKE)):
            raise RuntimeError("The retained writer did not hold the transformer in an empty read")
        if not max(eof_reads[0], lines.index(KEY_BLOCK), lines.index(PRODUCER_EXIT)) < (
            lines.index(KEY_WAKE)
        ) < lines.index(WRITER_CLOSED):
            raise RuntimeError("QMP did not release the last writer after the producer and empty read")
    elif any(event in lines for event in (KEY_BLOCK, KEY_WAKE)):
        raise RuntimeError("The early-close pipeline unexpectedly depended on keyboard input")
