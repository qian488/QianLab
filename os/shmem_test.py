"""Verify shared anonymous frames, private COW and lifetime in QEMU."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "shmem"
SHARED = 0x601FF000
PRIVATE = 0x60400000
PAGE = 0x1000
KEY_BLOCK = "process: block pid=2 on=keyboard"
PARENT_WAIT = "process: wait parent=1 pid=2 blocked"
KEY_WAKE = "process: wake pid=2 key=0x1e"
FAULT = re.compile(r"exception: vector=14 error=(0x[0-9a-f]+) rip=0x[0-9a-f]+ cr2=(0x[0-9a-f]+)")
COUNTS = r" pages-before=(\d+) pages-after=(\d+)"
OPERATIONS = {
    "reserve": re.compile(r"shmem: reserve pid=(\d+) address=(\S+) length=(\S+) id=(\d+)" + COUNTS),
    "shmem fault": re.compile(r"shmem: fault pid=(\d+) address=(\S+) id=(\d+) mode=(new|reuse) frame=(\S+)" + COUNTS),
    "detach": re.compile(r"shmem: detach pid=(\d+) id=(\d+) refs=(\d+)" + COUNTS),
    "exec": re.compile(r"process: exec pid=3 path=/bin/replacement argc=0 old-root=(\S+) new-root=(\S+)" + COUNTS),
    "exec reject": re.compile(r"process: exec-reject pid=3 path=/bin/missing result=-2" + COUNTS),
    "fork": re.compile(r"process: fork parent=1 pid=(\d+) shared=(\d+)" + COUNTS),
    "private reserve": re.compile(r"vmem: reserve pid=1 address=0x60400000 length=0x1000 prot=3" + COUNTS),
    "private commit": re.compile(r"vmem: commit pid=1 address=0x60400000 error=0x6" + COUNTS),
    "cow": re.compile(r"cow: write pid=2 address=0x60400000 mode=copy" + COUNTS),
}
GUEST_CHECKS = {
    160: "rejecting invalid and overlapping mappings",
    161: "forking and waiting for exit status 23",
    162: "seeing shared writes while preserving private memory",
    163: "unmapping and recreating a zeroed shared object",
    164: "preserving the parent's shared sentinel across child exec",
    165: "publishing the result",
    166: "inheriting the initial memory and receiving keyboard input",
    167: "writing shared and private memory and unmapping the shared object",
    168: "replacing the executable",
    169: "reserving a fresh shared object after exec",
    170: "reading zeros from the replacement's new shared object",
    171: "preserving the inherited shared sentinel after a failed exec",
}


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = target_dir / "shmem" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    entries = [("bin", stat.S_IFDIR | 0o755, b"")]
    for name, source in (("init", "parent.asm"), ("replacement", "replacement.asm")):
        program = fs_test.link_program(linker, folder, name, FIXTURES / source)
        entries.append((f"bin/{name}", stat.S_IFREG | 0o755, program))
    archive = fs_test.write_entries(folder / "initramfs.cpio", entries)
    with qemu_monitor(image_for_archive(archive), folder / "serial.log",
                      folder / "qemu.stderr.log", deterministic=True) as (qmp, process, logs):
        def checked_logs():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault")):
                    raise RuntimeError(line)
                if line.startswith("exception:") and not FAULT.fullmatch(line):
                    raise RuntimeError(line)
            return lines

        def input_gate():
            lines = checked_logs()
            if any(line.startswith("fs: complete ") for line in lines):
                verify_trace(lines)
                raise RuntimeError("The shared memory experiment completed before keyboard input")
            if any(line.startswith(("process: wake pid=2 ", "process: exit pid=2 ")) for line in lines):
                raise RuntimeError("The shared memory child advanced before keyboard input")
            return KEY_BLOCK in lines and PARENT_WAIT in lines

        wait_for(input_gate, process, "waiting for the shared memory child and parent to block")
        qmp_command(qmp, "input-send-event", {"events": [
            {"type": "key", "data": {"key": {"type": "qcode", "data": "a"}, "down": down}}
            for down in (True, False)
        ]})

        def completed():
            lines = checked_logs()
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        verify_trace(wait_for(completed, process, "waiting for shared memory checks"))
    print("QEMU shared memory verified frame reuse, private COW, exec and page reclamation")


def verify_trace(lines):
    events = [line for line in lines if line.startswith(("fs:", "process:", "shmem:", "vmem:", "cow:", "exception:"))]
    if len(events) < 2:
        raise RuntimeError("Shared memory experiment did not report its start and completion")
    boot = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", events[0])
    done = re.fullmatch(r"fs: complete status=(\d+) output=(\S+) pages=(\d+)", events[-1])
    if not boot or not done:
        raise RuntimeError("Unexpected start or completion in the shared memory trace")
    if done[1] != "0":
        check = GUEST_CHECKS.get(int(done[1]), "unknown parent check")
        exits = [line for line in events if line.startswith("process: exit ")]
        raise RuntimeError(f"Guest /bin/init failed while {check} (status {done[1]}): {exits}")
    if done[2] != "1617" or done[3] != boot[1] or int(done[3]) == 0:
        raise RuntimeError(f"Unexpected shared memory output or unreclaimed pages: {events[-1]}")

    # Attach each CPU fault to the resolver that immediately follows it, before comparing the actions.
    actions = []
    pending_fault = None
    for line in events[1:-1]:
        if match := FAULT.fullmatch(line):
            if pending_fault is not None:
                raise RuntimeError(f"Previous page fault went unresolved: {line}")
            pending_fault = tuple(int(value, 16) for value in match.groups())
            continue
        for kind, pattern in OPERATIONS.items():
            if match := pattern.fullmatch(line):
                break
        else:
            actions.append(line)
            continue
        args = match.groups()[:-2]
        before, after = map(int, match.groups()[-2:])
        if max(before, after) > int(boot[1]):
            raise RuntimeError(f"Invalid allocator count: {line}")
        if kind in ("shmem fault", "private commit", "cow"):
            if pending_fault is None:
                raise RuntimeError(f"Memory resolution occurred before the CPU page fault: {line}")
            actions.append((kind, args, before - after, pending_fault))
            pending_fault = None
        else:
            if pending_fault is not None:
                raise RuntimeError(f"Unexpected event before the page fault was resolved: {line}")
            actions.append((kind, args, before - after))
    if pending_fault is not None:
        raise RuntimeError(f"Unresolved CPU page fault: {pending_fault}")

    verify_actions(actions)


def verify_actions(actions):
    def select(kind):
        return [(index, *action[1:]) for index, action in enumerate(actions)
                if isinstance(action, tuple) and action[0] == kind]

    def one(kind):
        matches = select(kind)
        if len(matches) != 1:
            raise RuntimeError(f"Expected one {kind} operation, got {matches}")
        return matches[0]

    def position(line):
        if actions.count(line) != 1:
            raise RuntimeError(f"Expected one event: {line}")
        return actions.index(line)

    reserves = select("reserve")
    if len(reserves) != 3 or [(args[:3], delta) for _, args, delta in reserves] != [
            ((str(pid), f"{SHARED:#x}", "0x2000"), 0) for pid in (1, 1, 3)]:
        raise RuntimeError(f"Reservations must be lazy and use the same virtual address: {reserves}")
    original, second_object, replacement = (args[3] for _, args, _ in reserves)
    if (original, second_object, replacement) != ("1", "2", "3"):
        raise RuntimeError(f"Unexpected shared object IDs: {reserves}")

    faults = select("shmem fault")
    expected = [
        (("1", f"{SHARED:#x}", original, "new"), (6, SHARED + 8)),
        (("2", f"{SHARED + PAGE:#x}", original, "new"), (6, SHARED + PAGE + 16)),
        (("1", f"{SHARED + PAGE:#x}", original, "reuse"), (4, SHARED + PAGE + 16)),
        (("1", f"{SHARED:#x}", second_object, "new"), (4, SHARED + 8)),
        (("3", f"{SHARED:#x}", replacement, "new"), (4, SHARED + 8)),
    ]
    if [(args[:4], fault) for _, args, _, fault in faults] != expected:
        raise RuntimeError(f"Unexpected first access to shared objects: {faults}")
    frames = [int(args[4], 16) for _, args, _, _ in faults]
    if any(frame == 0 or frame % PAGE for frame in frames) or frames[1] != frames[2] or frames[3] == frames[4]:
        raise RuntimeError(f"Shared frame identities contradict reuse or exec isolation: {frames}")
    if [delta for _, _, delta, _ in faults] != [2, 2, 1, 2, 2]:
        raise RuntimeError(f"Unexpected physical allocation during shared faults: {faults}")

    detach = select("detach")
    expected_detach = {("2", original, "1"), ("1", original, "0"), ("3", second_object, "1"),
                       ("3", replacement, "0"), ("1", second_object, "0")}
    if len(detach) != len(expected_detach) or {args for _, args, _ in detach} != expected_detach:
        raise RuntimeError(f"Shared reference lifetime differs from the guest operations: {detach}")
    indices = {}
    for index, args, delta in detach:
        indices[args] = index
        before_after = 0 if args[2] == "1" else (-2 if args == ("1", original, "0") else -1)
        if delta != before_after:
            raise RuntimeError(f"Shared reference released the wrong number of object frames: {args}")
    if not (faults[1][0] < indices["2", original, "1"] < faults[2][0]
            < indices["1", original, "0"] < reserves[1][0]):
        raise RuntimeError("The first shared object's lifetime did not preserve the child's frame")
    private_reserve, _, reserve_delta = one("private reserve")
    private_commit, _, commit_delta, private_fault = one("private commit")
    cow, _, cow_delta, cow_fault = one("cow")
    if (reserve_delta, commit_delta, private_fault, cow_delta, cow_fault) != (0, 2, (6, PRIVATE + 8), 1, (7, PRIVATE + 8)):
        raise RuntimeError("The private control page did not follow copy-on-write semantics")

    forks = select("fork")
    if [(args, delta) for _, args, delta in forks] != [(('2', '5'), 7), (('3', '5'), 7)]:
        raise RuntimeError(f"Both forks should share five frames while allocating seven page tables: {forks}")
    exec_index, roots, _ = one("exec")
    reject_index, _, reject_delta = one("exec reject")
    if reject_delta != 0:
        raise RuntimeError("Failed exec changed the number of available pages")
    old, new = (int(root, 16) for root in roots)
    if old == new or any(root == 0 or root % PAGE for root in (old, new)):
        raise RuntimeError(f"Exec did not switch page tables: {roots}")

    child_exit = position("process: exit pid=2 status=23")
    child_reap = position("process: reap parent=1 pid=2 result=23")
    replacement_exit = position("process: exit pid=3 status=29")
    replacement_reap = position("process: reap parent=1 pid=3 result=29")
    parent_exit = position("process: exit pid=1 status=0")
    wake = position(KEY_WAKE)
    if not (max(reserves[0][0], private_reserve) < faults[0][0] < private_commit < forks[0][0]
            < min(position(KEY_BLOCK), position(PARENT_WAIT)) <= max(position(KEY_BLOCK), position(PARENT_WAIT))
            < wake < faults[1][0] < cow < child_exit < child_reap < faults[2][0]
            < faults[3][0] < forks[1][0] < reject_index < indices["3", second_object, "1"] < exec_index < reserves[2][0]
            < faults[4][0] < replacement_exit < indices["3", replacement, "0"] < replacement_reap
            < parent_exit < indices["1", second_object, "0"]):
        raise RuntimeError("Shared first accesses occurred out of order across fork, detach and exec")

    text_actions = [action for action in actions if isinstance(action, str)]
    waits = [line for line in text_actions if re.fullmatch(r"process: wait parent=1 pid=3 (ready|blocked)", line)]
    if len(waits) != 1 or len(text_actions) != 9 or set(text_actions) != {
        KEY_BLOCK, PARENT_WAIT, KEY_WAKE, actions[child_exit], actions[child_reap],
        actions[replacement_exit], actions[replacement_reap], actions[parent_exit], *waits,
    }:
        raise RuntimeError(f"Unexpected process activity during shared memory checks: {text_actions}")
    wait = position(waits[0])
    if not forks[1][0] < wait < replacement_reap or (wait > replacement_exit) != waits[0].endswith("ready"):
        raise RuntimeError(f"Unexpected wait state for PID 3: {waits[0]}")
