"""Verify QianOS futex wait and wake semantics through one QEMU boot."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "futex"
BASE = 0x601FF000
KEY_BLOCK = "process: block pid=1 on=keyboard"
KEY_WAKE = "process: wake pid=1 key=0x1e"
CHILD_KEY_BLOCK = "process: block pid=2 on=keyboard"
CHILD_KEY_WAKE = "process: wake pid=2 key=0x30"
FAULT = re.compile(r"exception: vector=14 error=0x6 rip=0x[0-9a-f]+ cr2=(0x[0-9a-f]+)")
BLOCK = re.compile(r"futex: block pid=(\d+) object=(\d+) offset=(0x[0-9a-f]+) value=(\d+)")
COUNTS = r" pages-before=(\d+) pages-after=(\d+)"
RESERVE = re.compile(r"shmem: reserve pid=(\d+) address=(0x[0-9a-f]+) length=(0x[0-9a-f]+) id=(\d+)" + COUNTS)
COMMIT = re.compile(r"shmem: fault pid=(\d+) address=(0x[0-9a-f]+) id=(\d+) mode=new frame=(0x[0-9a-f]+)" + COUNTS)
DETACH = re.compile(r"shmem: detach pid=(\d+) id=(\d+) refs=(\d+)" + COUNTS)
FORK = re.compile(r"process: fork parent=1 pid=(\d+) shared=(\d+)" + COUNTS)
GUEST_CHECKS = {
    180: "reserving shared memory",
    181: "waking and waiting on an untouched page",
    182: "rejecting unaligned, private or over-width futex arguments",
    183: "checking a wake with no waiters and a mismatched wait",
    184: "forking both waiters",
    185: "receiving input and testing the zero wake limit with queued waiters",
    186: "isolating wakes by shared object and word offset",
    187: "waking one child at a time and waiting for both results",
    188: "publishing the result",
    189: "reading the payload and preserving registers after a futex wake",
    190: "creating the isolated child's independent shared object",
    191: "isolating a wake at the same virtual address",
    192: "receiving the key before joining the futex queue",
}


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = target_dir / "futex" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    entries = [("bin", stat.S_IFDIR | 0o755, b"")]
    for name, source in (("init", "parent.asm"), ("isolated", "isolated.asm")):
        binary = fs_test.link_program(linker, folder, name, FIXTURES / source)
        entries.append((f"bin/{name}", stat.S_IFREG | 0o755, binary))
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

        def input_gate(key):
            lines = checked_logs()
            if any(line.startswith("fs: complete ") for line in lines):
                verify_trace(lines)
                raise RuntimeError(f"Futex experiment completed before key {key}")
            if any(line.startswith(("futex: ready ", "process: wake pid=1 ",
                                    "process: exit pid=2 ", "process: exit pid=3 ")) for line in lines):
                raise RuntimeError(f"A futex waiter advanced before key {key}")
            blocked = {match[1] for line in lines if (match := BLOCK.fullmatch(line))}
            if key == "b":
                if "2" in blocked or any(line.startswith("process: wake pid=2 ") for line in lines):
                    raise RuntimeError("PID 2 advanced before key b")
                return "3" in blocked and CHILD_KEY_BLOCK in lines and KEY_BLOCK in lines
            return {"2", "3"} <= blocked and CHILD_KEY_WAKE in lines

        for key, detail in (("b", "waiting for PID 3 to enter the futex queue and both keyboard readers"),
                            ("a", "waiting for PID 2 to enter the futex queue")):
            wait_for(lambda: input_gate(key), process, detail)
            qmp_command(qmp, "input-send-event", {"events": [
                {"type": "key", "data": {"key": {"type": "qcode", "data": key}, "down": down}}
                for down in (True, False)
            ]})

        def completed():
            lines = checked_logs()
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        verify_trace(wait_for(completed, process, "waiting for the QEMU futex experiment"))
    print("QEMU futex verified mismatch, FIFO wake, key isolation and page reclamation")


def verify_trace(lines):
    events = [line for line in lines if line.startswith(("fs:", "process:", "shmem:", "futex:", "exception:", "cow:"))]
    if len(events) < 2:
        raise RuntimeError("Futex experiment did not report its start and completion")
    boot = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", events[0])
    done = re.fullmatch(r"fs: complete status=(\d+) output=(\S+) pages=(\d+)", events[-1])
    if not boot or not done:
        raise RuntimeError("Unexpected start or completion in the futex trace")
    if done[1] != "0":
        check = GUEST_CHECKS.get(int(done[1]), "unknown parent check")
        failures = [f"PID {match[1]} failed {GUEST_CHECKS[int(match[2])]}" for line in events
                    if (match := re.fullmatch(r"process: exit pid=([234]) status=(\d+)", line))
                    and int(match[2]) in GUEST_CHECKS]
        detail = f". {'; '.join(failures)}" if failures else ""
        raise RuntimeError(f"Guest /bin/init failed while {check} (status {done[1]}){detail}")
    if done[2] != "1718" or done[3] != boot[1] or int(done[3]) == 0:
        raise RuntimeError(f"Unexpected futex result or unreclaimed physical pages: {events[-1]}")

    def selected(prefix, pattern):
        matches = [(index, pattern.fullmatch(line)) for index, line in enumerate(events) if line.startswith(prefix)]
        if any(not match for _, match in matches):
            raise RuntimeError(f"Malformed {prefix.rstrip()} event")
        return matches

    def position(line):
        if events.count(line) != 1:
            raise RuntimeError(f"Expected exactly one event: {line}")
        return events.index(line)

    reservations = selected("shmem: reserve ", RESERVE)
    if len(reservations) != 2:
        raise RuntimeError("Expected one reservation for the parent and one for the isolation probe")
    (parent_reserve, parent), (isolated_reserve, isolated) = reservations
    for match, pid, length in ((parent, "1", "0x2000"), (isolated, "4", "0x1000")):
        if match.group(1, 2, 3) != (pid, f"{BASE:#x}", length) or match[5] != match[6]:
            raise RuntimeError(f"Unexpected shared reservation: {match[0]}")
    obj, other = parent[4], isolated[4]
    if obj == other or "0" in (obj, other):
        raise RuntimeError("Same virtual addresses must denote distinct shared objects")

    faults = selected("exception:", FAULT)
    commits = selected("shmem: fault ", COMMIT)
    if len(faults) != 2 or len(commits) != 2:
        raise RuntimeError("Expected only the two intentional CPU first touches")
    for (fault_index, fault), (commit_index, commit), pid, object_id, address in zip(
            faults, commits, ("1", "4"), (obj, other), (BASE, BASE + 8)):
        if (fault_index + 1 != commit_index or int(fault[1], 16) != address
                or commit.group(1, 2, 3) != (pid, f"{BASE:#x}", object_id)
                or int(commit[5]) - int(commit[6]) != 2):
            raise RuntimeError(f"Unexpected futex-related page fault or materialization: {commit[0]}")
    first_touch, isolated_touch = (index for index, _ in commits)
    frames = [int(match[4], 16) for _, match in commits]
    if any(not frame or frame % 4096 for frame in frames) or frames[0] == frames[1]:
        raise RuntimeError(f"Expected distinct resident frames for the two live shared objects: {frames}")

    expected_futex = [
        f"futex: wake pid=1 object={obj} offset=0x1000 limit=1 woken=0",
        f"futex: wake pid=1 object={obj} offset=0x0 limit=1 woken=0",
        f"futex: mismatch pid=1 object={obj} offset=0x0 expected=0 actual=17",
        f"futex: block pid=3 object={obj} offset=0x0 value=0",
        f"futex: block pid=2 object={obj} offset=0x0 value=0",
        f"futex: wake pid=1 object={obj} offset=0x0 limit=0 woken=0",
        f"futex: wake pid=4 object={other} offset=0x0 limit=1 woken=0",
        f"futex: wake pid=1 object={obj} offset=0x4 limit=1 woken=0",
        f"futex: ready pid=3 object={obj} offset=0x0",
        f"futex: wake pid=1 object={obj} offset=0x0 limit=1 woken=1",
        f"futex: ready pid=2 object={obj} offset=0x0",
        f"futex: wake pid=1 object={obj} offset=0x0 limit=1 woken=1",
    ]
    futex = [(index, line) for index, line in enumerate(events) if line.startswith("futex:")]
    if [line for _, line in futex] != expected_futex:
        raise RuntimeError("Unexpected futex wait or wake sequence:\n" + "\n".join(line for _, line in futex))
    early, zero, mismatch, block3, block2, held_zero, isolated_wake, adjacent, ready3, wake3, ready2, wake2 = (
        index for index, _ in futex
    )

    forks = selected("process: fork ", FORK)
    if [match[1] for _, match in forks] != ["2", "3"]:
        raise RuntimeError("Expected exactly two forked waiters")
    fork2, fork3 = (index for index, _ in forks)
    spawn = position("process: spawn parent=1 pid=4 path=/bin/isolated")
    key_block, key_wake = position(KEY_BLOCK), position(KEY_WAKE)
    child_key_block, child_key_wake = position(CHILD_KEY_BLOCK), position(CHILD_KEY_WAKE)
    exits = {pid: position(f"process: exit pid={pid} status={status}")
             for pid, status in ((1, 0), (2, 22), (3, 23), (4, 25))}
    reaps = {pid: position(f"process: reap parent=1 pid={pid} result={status}")
             for pid, status in ((2, 22), (3, 23), (4, 25))}
    if not (parent_reserve < early < first_touch < zero < mismatch < fork2 < child_key_block
            and fork2 < fork3 < min(block3, key_block)
            and max(child_key_block, block3, key_block) < child_key_wake < block2 < key_wake
            < held_zero < spawn < isolated_reserve
            < isolated_touch < isolated_wake < exits[4] < reaps[4] < adjacent
            < ready3 < wake3 < exits[3] < reaps[3] < ready2 < wake2 < exits[2] < reaps[2] < exits[1]):
        raise RuntimeError("Futex controls did not run before waking the FIFO waiters")

    detaches = selected("shmem: detach ", DETACH)
    expected_detaches = {4: (other, 0, 1, reaps[4]), 3: (obj, 2, 0, reaps[3]),
                         2: (obj, 1, 0, reaps[2]), 1: (obj, 0, 1, len(events) - 1)}
    if len(detaches) != len(expected_detaches):
        raise RuntimeError("Shared memory owners did not all detach")
    for index, match in detaches:
        pid = int(match[1])
        expected = expected_detaches.pop(pid, None)
        if expected is None:
            raise RuntimeError(f"Unexpected shared memory detach: {match[0]}")
        object_id, refs, released, deadline = expected
        if (match[2] != object_id or int(match[3]) != refs or int(match[5]) - int(match[4]) != released
                or not exits[pid] < index < deadline):
            raise RuntimeError(f"Shared memory reference count or frame accounting is wrong: {match[0]}")

    waits = selected("process: wait ", re.compile(r"process: wait parent=1 pid=(\d+) (ready|blocked)"))
    if [int(match[1]) for _, match in waits] != [4, 3, 2]:
        raise RuntimeError("Expected init to wait for the isolation probe and both FIFO waiters")
    for index, match in waits:
        pid = int(match[1])
        if index >= reaps[pid] or (index > exits[pid]) != (match[2] == "ready"):
            raise RuntimeError(f"Process wait state is wrong: {match[0]}")

    expected_prefixes = {
        "process: fork ": 2, "process: spawn ": 1, "process: block ": 2, "process: wake ": 2,
        "process: wait ": 3, "process: exit ": 4, "process: reap ": 3,
    }
    counts = dict.fromkeys(expected_prefixes, 0)
    for line in events:
        if not line.startswith(("process:", "cow:")):
            continue
        prefix = next((prefix for prefix in counts if line.startswith(prefix)), None)
        if prefix is None:
            raise RuntimeError(f"Unexpected process or COW activity: {line}")
        counts[prefix] += 1
    if counts != expected_prefixes:
        raise RuntimeError(f"Unexpected process event counts: {counts}")
