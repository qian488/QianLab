"""Verify transactional exec and descriptor preservation in QEMU."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "exec"
SPAWN = "process: spawn parent=1 pid=2 path=/bin/launcher"
KEY_BLOCK = "process: block pid=2 on=keyboard"
PIPE_BLOCK = "pipe: block pid=1 op=read"
PIPE_BYTE_WAKE = "pipe: wake pid=1 op=read result=1"
PIPE_EOF_WAKE = "pipe: wake pid=1 op=read result=0"
KEY_WAKE = "process: wake pid=2 key=0x1e"
EXEC = re.compile(
    r"process: exec pid=2 path=(/bin/\S+) argc=3 old-root=(0x[0-9a-f]+) "
    r"new-root=(0x[0-9a-f]+) pages-before=(\d+) pages-after=(\d+)"
)
REJECT = re.compile(r"process: exec-reject pid=2 path=(\S+) result=(-?\d+) pages-before=(\d+) pages-after=(\d+)")
ENDS = re.compile(r"pipe: ends id=(\d+) readers=(\d+) writers=(\d+)")
TRANSFER = re.compile(r"pipe: transfer pid=(\d+) id=(\d+) op=(read|write) count=(\d+) queued=(\d+)")
EXEC_REJECTIONS = {"/bin/missing": -2, "/bin/malformed": -8}
MIN_LARGE_IMAGE_PAGES = 230
GUEST_CHECKS = {
    90: "creating the pipe",
    91: "spawning the launcher and closing the parent's writer",
    92: "reading C and EOF and closing the parent reader",
    93: "waiting for exit status 37",
    94: "publishing the parent result",
    95: "reading A from the original descriptor",
    96: "rejecting the missing executable and accepting argc 0",
    97: "rejecting the malformed executable",
    98: "rejecting cross-page invalid exec pointers",
    99: "rejecting too many arguments",
    100: "rejecting too many argument bytes",
    101: "rejecting an embedded NUL",
    102: "preserving the original CPU, stack and memory state",
    103: "reading B at the original descriptor offset",
    104: "receiving the keyboard input",
    105: "replacing the launcher with the smaller executable",
    106: "starting with fresh registers and BSS",
    107: "setting up the replacement stack",
    108: "starting with the expected argument strings and terminators",
    109: "reading C and EOF from the inherited file descriptor",
    110: "writing one byte through the inherited pipe descriptor",
    111: "handling ENOMEM if the larger executable cannot replace the launcher",
    112: "preserving the launcher state after ENOMEM",
}


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = target_dir / "exec" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    directory = stat.S_IFDIR | 0o755
    executable = stat.S_IFREG | 0o755
    entries = [("bin", directory, b""), ("etc", directory, b"")]
    for name, source in (("init", "parent"), ("launcher", "launcher"), ("replacement", "replacement")):
        binary = fs_test.link_program(linker, folder, name, FIXTURES / f"{source}.asm")
        entries.append((f"bin/{name}", executable, binary))
    large = fs_test.link_program(linker, folder, "large", FIXTURES / "replacement.asm", defines=("LARGE",))
    entries.extend([
        ("bin/large", executable, large),
        ("bin/malformed", executable, b"not an ELF"),
        ("etc/message", stat.S_IFREG | 0o644, b"ABC"),
    ])
    archive = fs_test.write_entries(folder / "initramfs.cpio", entries)
    image = image_for_archive(archive)
    low, small_delta = verify_boot(image, folder, 3, "/bin/replacement", qemu_monitor, wait_for, qmp_command)
    high, large_delta = verify_boot(image, folder, 4, "/bin/large", qemu_monitor, wait_for, qmp_command)
    if not 0 < low < MIN_LARGE_IMAGE_PAGES <= high:
        raise RuntimeError(f"The exec experiment needs different allocator budgets, got {low} and {high} pages")
    if large_delta - small_delta != MIN_LARGE_IMAGE_PAGES:
        raise RuntimeError(f"Expected the large image to use {MIN_LARGE_IMAGE_PAGES} more pages than the small image, "
                           f"got deltas {large_delta} and {small_delta}")
    print("QEMU exec verified address-space replacement, descriptor preservation and low-memory rollback")


def verify_boot(image, folder, memory, replacement, qemu_monitor, wait_for, qmp_command):
    folder = folder / f"{memory}mib"
    folder.mkdir(exist_ok=True)
    with qemu_monitor(image, folder / "serial.log", folder / "qemu.stderr.log", memory_mib=memory,
                      deterministic=True) as (qmp, process, logs):
        def checked_logs():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "exception:")):
                    raise RuntimeError(line)
            return lines

        def input_gate():
            lines = checked_logs()
            if any(line.startswith("fs: complete ") for line in lines):
                verify_trace(lines, replacement)
                raise RuntimeError("Exec experiment completed before the host sent a key")
            if any(line.startswith(("process: wake pid=2 ", "process: exec pid=2 ",
                                    "process: exit pid=2 ", "pipe: wake pid=1 ")) for line in lines):
                raise RuntimeError("A task resumed before the host sent a key")
            return KEY_BLOCK in lines and PIPE_BLOCK in lines

        wait_for(input_gate, process, "waiting for the launcher and pipe reader to block")
        qmp_command(qmp, "input-send-event", {"events": [
            {"type": "key", "data": {"key": {"type": "qcode", "data": "a"}, "down": down}}
            for down in (True, False)
        ]})

        def completed():
            lines = checked_logs()
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for the QEMU exec experiment")
        return verify_trace(lines, replacement)


def position(events, text):
    hits = [index for index, line in enumerate(events) if line == text]
    if len(hits) != 1:
        raise RuntimeError(f"Expected a single event in the exec trace: {text}")
    return hits[0]


def verify_trace(lines, replacement):
    events = [line for line in lines if line.startswith(("fs:", "process:", "pipe:", "exception:"))]
    if len(events) < 2:
        raise RuntimeError("Exec experiment did not report a start and completion")
    boot = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", events[0])
    done = re.fullmatch(r"fs: complete status=(\d+) output=(\S+) pages=(\d+)", events[-1])
    if not boot or not done:
        raise RuntimeError("Unexpected start or completion in the exec trace:\n" + "\n".join(events))
    if done[1] != "0":
        check = GUEST_CHECKS.get(int(done[1]), "unknown parent check")
        child = next((match for line in events
                      if (match := re.fullmatch(r"process: exit pid=2 status=(\d+)", line))), None)
        child_detail = ""
        if child and child[1] != "37":
            child_check = GUEST_CHECKS.get(int(child[1]), "unknown child check")
            child_detail = f". Child {child[1]} failed {child_check}"
        raise RuntimeError(f"Guest /bin/init failed {check} (status {done[1]}){child_detail}")
    if done[2] != "1237" or done[3] != boot[1] or int(done[3]) == 0:
        raise RuntimeError(f"Unexpected exec output or unreclaimed pages: {events[-1]}")

    spawns = [line for line in events if line.startswith("process: spawn ")]
    if spawns != [SPAWN]:
        raise RuntimeError(f"Expected one spawn and one replacement of PID 2. Spawns: {spawns}")
    execs = [(index, EXEC.fullmatch(line)) for index, line in enumerate(events)
             if line.startswith("process: exec ")]
    if len(execs) != 1 or not execs[0][1] or execs[0][1][1] != replacement:
        raise RuntimeError(f"Expected one successful exec of {replacement} with three arguments")
    exec_index, match = execs[0]
    old_root, new_root = (int(root, 16) for root in match.group(2, 3))
    before, after = map(int, match.group(4, 5))
    if old_root == new_root or any(root == 0 or root % 4096 for root in (old_root, new_root)):
        raise RuntimeError(f"Exec did not switch to a new aligned page-table root: {events[exec_index]}")
    if not 0 < before <= int(boot[1]) or not 0 < after <= int(boot[1]):
        raise RuntimeError(f"Invalid available-page counts for exec: {events[exec_index]}")
    net_pages = before - after

    spawn = position(events, SPAWN)
    key_block = position(events, KEY_BLOCK)
    pipe_blocks = [index for index, line in enumerate(events) if line.startswith("pipe: block ")]
    pipe_wakes = [index for index, line in enumerate(events) if line.startswith("pipe: wake ")]
    if (len(pipe_blocks) not in (1, 2) or any(events[index] != PIPE_BLOCK for index in pipe_blocks)
            or len(pipe_wakes) != len(pipe_blocks) or events[pipe_wakes[0]] != PIPE_BYTE_WAKE):
        raise RuntimeError("Unexpected pipe blocks or wakes during exec")
    pipe_block = pipe_blocks[0]
    key_wake = position(events, KEY_WAKE)
    pipe_wake = pipe_wakes[0]
    child_exit = position(events, "process: exit pid=2 status=37")
    reap = position(events, "process: reap parent=1 pid=2 result=37")
    init_exit = position(events, "process: exit pid=1 status=0")
    if not (spawn < min(key_block, pipe_block) <= max(key_block, pipe_block) < key_wake
            < exec_index < min(pipe_wake, child_exit) <= max(pipe_wake, child_exit) < reap < init_exit):
        raise RuntimeError("Exec trace missed the blocked read, address-space replacement or child completion order")

    seen_rejections = {}
    expected_rejections = dict(EXEC_REJECTIONS)
    if replacement == "/bin/replacement":
        expected_rejections["/bin/large"] = -12
    for index, line in enumerate(events):
        if not line.startswith("process: exec-reject "):
            continue
        match = REJECT.fullmatch(line)
        if not match:
            raise RuntimeError(f"Malformed exec rejection: {line}")
        path, result, before, after = match.groups()
        in_phase = key_wake < index < exec_index if path == "/bin/large" else spawn < index < key_block
        if (not in_phase or path in seen_rejections or before != after
                or not 0 < int(before) < int(boot[1])):
            raise RuntimeError(f"Failed exec did not preserve the process allocation: {line}")
        seen_rejections[path] = int(result)
    if seen_rejections != expected_rejections:
        raise RuntimeError(f"Unexpected exec rollback results: {seen_rejections}")

    wait_lines = [line for line in events if line.startswith("process: wait ")]
    if len(wait_lines) != 1 or not re.fullmatch(r"process: wait parent=1 pid=2 (ready|blocked)", wait_lines[0]):
        raise RuntimeError(f"Expected one wait on the replaced process: {wait_lines}")
    wait = position(events, wait_lines[0])
    if not pipe_wake < wait < reap or (wait > child_exit) != wait_lines[0].endswith("ready"):
        raise RuntimeError(f"Wait state disagrees with the replacement exit: {wait_lines[0]}")

    transfers = [(index, TRANSFER.fullmatch(line)) for index, line in enumerate(events)
                 if line.startswith("pipe: transfer ")]
    if len(transfers) != 2 or any(not match for _, match in transfers):
        raise RuntimeError("Expected exactly two transfers of the replacement's byte")
    (write, writer), (read, reader) = transfers
    if (writer.groups() != ("2", writer[2], "write", "1", "1")
            or reader.groups() != ("1", writer[2], "read", "1", "0")
            or not exec_index < write < read < pipe_wake):
        raise RuntimeError("The replacement did not write its byte through the original pipe")

    ends = [(index, ENDS.fullmatch(line)) for index, line in enumerate(events) if line.startswith("pipe: ends ")]
    if any(not match or match[1] != writer[2] for _, match in ends):
        raise RuntimeError("Unexpected pipe slot during exec experiment")
    sequence = [match.group(2, 3) for _, match in ends]
    if sequence != [("1", "1"), ("1", "2"), ("1", "1"), ("1", "0"), ("0", "0")]:
        raise RuntimeError(f"Exec changed descriptor references or left a pipe end open: {sequence}")
    if not (ends[2][0] < write < ends[3][0] < ends[4][0] < init_exit):
        raise RuntimeError("Pipe ends closed before the replacement wrote and the reader reached EOF")
    if len(pipe_blocks) == 2:
        eof_block, eof_wake = pipe_blocks[1], pipe_wakes[1]
        if events[eof_wake] != PIPE_EOF_WAKE or not pipe_wake < eof_block < ends[3][0] < eof_wake < wait:
            raise RuntimeError("Blocked EOF did not complete after the last writer closed")

    if (any(line.startswith(("exception:", "process: fault", "process: cleanup")) for line in events)
            or events[init_exit + 1:] != [events[-1]]):
        raise RuntimeError("Unexpected fault or cleanup after exec")
    return int(boot[1]), net_pages
