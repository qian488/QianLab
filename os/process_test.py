"""Verify process creation, blocking wait and cleanup in a single QEMU boot."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "process"
CHILDREN = {
    2: (1, "/bin/child", 42),
    3: (1, "/bin/child-two", 43),
    4: (1, "/bin/fault", -5),
    5: (1, "/bin/branch", 44),
    6: (5, "/bin/child", 42),
    7: (5, "/bin/child-key", 47),
    8: (1, "/bin/child-two", None),
}
ABANDONED = 8
ADOPTED = {6, 7}
REAP_ORDER = [3, 2, 4, 5, 6, 7]
KEY_WAKE = {3: ("a", "0x1e"), 7: ("b", "0x30")}
REQUIRED_WAIT = {2: "ready", 3: "blocked", 6: "ready", 7: "blocked"}
EXCEPTION = re.compile(r"exception: vector=6 error=0x0 rip=(0x[0-9a-f]+)")
EVENTS = {
    "spawn": re.compile(r"process: spawn parent=(\d+) pid=(\d+) path=(\S+)"),
    "wait": re.compile(r"process: wait parent=1 pid=(\d+) (blocked|ready)"),
    "exit": re.compile(r"process: exit pid=(\d+) status=(\d+)"),
    "fault": re.compile(r"process: fault pid=(\d+) vector=(\d+)"),
    "reap": re.compile(r"process: reap parent=1 pid=(\d+) result=(-?\d+)"),
    "block": re.compile(r"process: block pid=(\d+) on=keyboard"),
    "wake": re.compile(r"process: wake pid=(\d+) key=(0x[0-9a-f]+)"),
    "cleanup": re.compile(r"process: cleanup pid=(\d+)"),
    "adopt": re.compile(r"process: adopt pid=(\d+) previous-parent=5 parent=1"),
}
PARENT_CHECKS = {
    31: "the missing executable returns ENOENT",
    32: "the invalid path pointer returns EFAULT",
    33: "the malformed executable returns ENOEXEC",
    34: "the parent file opens and reads its first byte",
    35: "both children spawn with distinct process IDs",
    36: "waiting for the second child returns its exit status",
    37: "waiting for the first child returns its exit status",
    38: "waiting for reaped or unknown process IDs returns ECHILD",
    39: "parent registers, stack and private memory survive the wait",
    40: "the parent keeps its file descriptor and offset",
    41: "a faulted child returns EIO and can only be reaped once",
    42: "the parent syscall writes the success value",
    43: "the parent spawns an additional child before exiting",
    44: "the parent spawns and reaps the branch process",
    45: "the parent reaps both adopted children with their original exit statuses",
}
CHILD_CHECKS = {
    61: "the child starts with zeroed private memory",
    62: "the child starts with a fresh descriptor table",
    63: "the child independently opens and reads the message",
    64: "child registers, stack and private memory survive execution",
    65: "the child cannot wait for a sibling process",
    66: "the branch process spawns both of its children",
}


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = target_dir / "process" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    parent = fs_test.link_program(linker, folder, "parent", FIXTURES / "parent.asm")
    child = fs_test.link_program(linker, folder, "child", FIXTURES / "child.asm")
    second = fs_test.link_program(linker, folder, "child-two", FIXTURES / "child.asm",
                                  defines=("CHILD_EXIT=43",))
    fault = fs_test.link_program(linker, folder, "fault", FIXTURES / "child.asm", defines=("FAULT",))
    branch = fs_test.link_program(linker, folder, "branch", FIXTURES / "child.asm", defines=("BRANCH",))
    adopted = fs_test.link_program(linker, folder, "child-key", FIXTURES / "child.asm",
                                   defines=("ADOPTED", "CHILD_EXIT=47"))
    directory = stat.S_IFDIR | 0o755
    executable = stat.S_IFREG | 0o755
    archive = folder / "initramfs.cpio"
    fs_test.write_entries(archive, [
        ("bin", directory, b""),
        ("bin/init", executable, parent),
        ("bin/child", executable, child),
        ("bin/child-two", executable, second),
        ("bin/fault", executable, fault),
        ("bin/branch", executable, branch),
        ("bin/child-key", executable, adopted),
        ("bin/malformed", executable, b"not an ELF"),
        ("etc", directory, b""),
        ("etc/message", stat.S_IFREG | 0o644, b"AB"),
    ])
    with qemu_monitor(image_for_archive(archive), folder / "serial.log",
                      folder / "qemu.stderr.log", deterministic=True) as (qmp, process, logs):
        def checked_logs():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: error")):
                    raise RuntimeError(line)
                if line.startswith("exception:") and not EXCEPTION.fullmatch(line):
                    raise RuntimeError(line)
            return lines

        def input_gate(pid):
            lines = checked_logs()
            if any(line.startswith("fs: complete ") for line in lines):
                verify_trace(lines)
            if any(line.startswith((f"process: wake pid={pid} ", f"process: exit pid={pid} ",
                                    "fs: complete ")) for line in lines):
                raise RuntimeError(f"Process {pid} resumed before the host sent a key")
            return (f"process: block pid={pid} on=keyboard" in lines
                    and f"process: wait parent=1 pid={pid} blocked" in lines)

        for pid, (key, _) in KEY_WAKE.items():
            wait_for(lambda: input_gate(pid), process, f"waiting for /bin/init and process {pid} to block")
            qmp_command(qmp, "input-send-event", {"events": [
                {"type": "key", "data": {"key": {"type": "qcode", "data": key}, "down": down}}
                for down in (True, False)
            ]})

        def completed():
            lines = checked_logs()
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for the QEMU process experiment")
        verify_trace(lines)
    print("QEMU processes: child wait and reap, orphan adoption, fault recovery and page reclamation")


def verify_trace(lines):
    events = [line for line in lines if line.startswith(("fs:", "process:", "exception:"))]
    if len(events) < 2:
        raise RuntimeError("Process experiment did not report its start and completion")
    boot = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", events[0])
    done = re.fullmatch(r"fs: complete status=(\d+) output=(\S+) pages=(\d+)", events[-1])
    if not boot or not done:
        raise RuntimeError("Unexpected process experiment start or completion:\n" + "\n".join(events))
    status, output, pages = done.groups()
    if status != "0":
        raise RuntimeError(f"/bin/init failed check {status}: {PARENT_CHECKS.get(int(status), 'unknown check')}")
    if output != "4242" or pages != boot[1] or int(pages) == 0:
        raise RuntimeError(f"Wrong parent output or unreclaimed physical pages: {events[-1]}")

    spawned = []
    waited = set()
    exited = {}
    reaped = []
    blocked = set()
    woke = set()
    adopted = set()
    exception = None
    parent_exited = False
    cleaned_up = False
    for event in events[1:-1]:
        if parent_exited and event != f"process: cleanup pid={ABANDONED}":
            raise RuntimeError(f"Unexpected event after /bin/init exited: {event}")
        if match := EXCEPTION.fullmatch(event):
            rip = int(match[1], 16)
            if exception is not None or 4 not in spawned or not 0x4000_5000 <= rip < 0x4000_6000:
                raise RuntimeError(f"Unexpected user fault: {event}")
            exception = rip
            continue
        for kind, pattern in EVENTS.items():
            if match := pattern.fullmatch(event):
                break
        else:
            raise RuntimeError(f"Unexpected process event: {event}")
        if kind == "spawn":
            parent, pid = int(match[1]), int(match[2])
            fixture = CHILDREN.get(pid)
            if (pid != len(spawned) + 2 or not fixture or (parent, match[3]) != fixture[:2]
                    or (parent != 1 and (parent not in spawned or parent in exited))
                    or (pid == 4 and reaped != REAP_ORDER[:2])
                    or (pid == 5 and reaped != REAP_ORDER[:3])
                    or (pid == ABANDONED and reaped != REAP_ORDER)):
                raise RuntimeError(f"Unexpected child process creation: {event}")
            spawned.append(pid)
            continue

        pid = int(match[1])
        if kind == "wait":
            mode = "ready" if pid in exited else "blocked"
            if (pid not in CHILDREN or pid not in spawned or pid in waited or match[2] != mode
                    or pid == ABANDONED or REQUIRED_WAIT.get(pid, mode) != mode
                    or (pid in ADOPTED and pid not in adopted)):
                raise RuntimeError(f"Unexpected child wait state: {event}")
            waited.add(pid)
        elif kind == "block":
            if ((pid not in KEY_WAKE and pid != ABANDONED) or pid not in spawned
                    or pid in blocked or pid in woke or pid in exited):
                raise RuntimeError(f"Unexpected process blocked on the keyboard: {event}")
            blocked.add(pid)
        elif kind == "wake":
            if pid not in KEY_WAKE or pid not in blocked or pid not in waited or match[2] != KEY_WAKE[pid][1]:
                raise RuntimeError(f"Unexpected process keyboard wake: {event}")
            blocked.remove(pid)
            woke.add(pid)
        elif kind == "adopt":
            if (pid not in ADOPTED or pid in adopted or pid not in spawned or 5 not in exited
                    or 5 in reaped or (pid == 6 and pid not in exited) or (pid == 7 and pid in exited)):
                raise RuntimeError(f"Expected init to adopt a live child and an exited child: {event}")
            adopted.add(pid)
        elif kind == "exit" and pid == 1:
            if match[2] != "0" or reaped != REAP_ORDER or blocked != {ABANDONED}:
                raise RuntimeError(f"/bin/init exited without reaping its children and leaving a live waiter: {event}")
            parent_exited = True
        elif kind == "exit":
            code = int(match[2])
            if (pid not in spawned or pid in (4, ABANDONED) or pid in exited or code != CHILDREN[pid][2]
                    or (pid in KEY_WAKE and pid not in woke) or (pid == 5 and (6 not in exited or 7 not in spawned))):
                detail = CHILD_CHECKS.get(code, "unexpected exit status")
                raise RuntimeError(f"Child {pid} failed: {detail}: {event}")
            exited[pid] = code
        elif kind == "fault":
            if pid != 4 or pid in exited or exception is None or match[2] != "6":
                raise RuntimeError(f"Expected one recoverable invalid-opcode child fault: {event}")
            exited[pid] = CHILDREN[pid][2]
        elif kind == "reap":
            if (len(reaped) == len(REAP_ORDER) or pid != REAP_ORDER[len(reaped)] or pid not in waited
                    or exited.get(pid) != int(match[2]) or (pid == 5 and adopted != ADOPTED)):
                raise RuntimeError(f"Unexpected child reaping result: {event}")
            reaped.append(pid)
        elif kind == "cleanup":
            if pid != ABANDONED or not parent_exited or pid not in blocked:
                raise RuntimeError(f"Scheduler cleanup did not match the live child: {event}")
            blocked.remove(pid)
            cleaned_up = True

    if not parent_exited or not cleaned_up:
        raise RuntimeError("Process experiment did not observe /bin/init exiting and the live child being cleaned up")
