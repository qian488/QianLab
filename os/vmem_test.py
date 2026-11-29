"""Verify lazy private user memory and page-fault recovery in QEMU."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "vmem"
BASE = 0x601FF000
PAGE = 0x1000
RESERVE = re.compile(r"vmem: reserve pid=(\d+) address=(0x[0-9a-f]+) length=(0x[0-9a-f]+) "
                     r"prot=(\d+) pages-before=(\d+) pages-after=(\d+)")
COMMIT = re.compile(r"vmem: commit pid=(\d+) address=(0x[0-9a-f]+) error=(0x[0-9a-f]+) "
                    r"pages-before=(\d+) pages-after=(\d+)")
UNMAP = re.compile(r"vmem: unmap pid=(\d+) address=(0x[0-9a-f]+) length=(0x[0-9a-f]+) "
                   r"resident=(\d+) pages-before=(\d+) pages-after=(\d+)")
FAULT = re.compile(r"exception: vector=14 error=(0x[0-9a-f]+) rip=(0x[0-9a-f]+) cr2=(0x[0-9a-f]+)")
SPAWN = re.compile(r"process: spawn parent=1 pid=(\d+) path=(\S+)")
WAIT = re.compile(r"process: wait parent=1 pid=(\d+) (ready|blocked)")
EXIT = re.compile(r"process: exit pid=(\d+) status=(\d+)")
PROCESS_FAULT = re.compile(r"process: fault pid=(\d+) vector=14")
REAP = re.compile(r"process: reap parent=1 pid=(\d+) result=(-?\d+)")
EVENTS = {
    "reserve": RESERVE,
    "commit": COMMIT,
    "unmap": UNMAP,
    "fault": FAULT,
    "spawn": SPAWN,
    "wait": WAIT,
    "exit": EXIT,
    "process fault": PROCESS_FAULT,
    "reap": REAP,
}
CHILDREN = {2: ("/bin/child", 21), 3: ("/bin/readonly", -5),
            4: ("/bin/unmapped", -5), 5: ("/bin/noexec", -5), 6: ("/bin/noexec-present", -5)}
GUEST_CHECKS = {
    120: "rejecting invalid mapping parameters",
    121: "rejecting overlap and partial unmaps",
    122: "rejecting a kernel copy to a reserved page",
    123: "reading a zero page, retrying the file read and reaching EOF",
    124: "preserving values without extra page faults",
    125: "isolating a child's mappings from its parent",
    126: "clearing pages after unmap and remap",
    127: "terminating the child that writes to a read-only page",
    128: "terminating the child that reads an unmapped page",
    129: "terminating the child that fetches instructions from an NX page",
    130: "publishing the result",
    131: "reserving the child memory",
    132: "reading the initial zero page",
    133: "faulting on a write to a read-only page",
    134: "releasing the page and faulting on the next access",
    135: "faulting on instruction fetch from the untouched NX page",
    136: "preserving the child's independent values",
    137: "terminating the child that fetches instructions from a committed NX page",
    138: "faulting on instruction fetch from the committed NX page",
}


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "vmem" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    programs = (
        ("init", "parent.asm", ()),
        ("child", "child.asm", ()),
        ("readonly", "child.asm", ("READONLY",)),
        ("unmapped", "child.asm", ("UNMAPPED",)),
        ("noexec", "child.asm", ("NOEXEC",)),
        ("noexec-present", "child.asm", ("NOEXEC_PRESENT",)),
    )
    directory = stat.S_IFDIR | 0o755
    entries = [("bin", directory, b""), ("etc", directory, b""),
               ("etc/message", stat.S_IFREG | 0o644, b"A")]
    for name, source, defines in programs:
        binary = fs_test.link_program(linker, folder, name, FIXTURES / source, defines=defines)
        entries.append((f"bin/{name}", stat.S_IFREG | 0o755, binary))
    archive = fs_test.write_entries(folder / "initramfs.cpio", entries)
    with qemu_monitor(image_for_archive(archive), folder / "serial.log",
                      folder / "qemu.stderr.log", deterministic=True) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "vmem: error")):
                    raise RuntimeError(line)
                if line.startswith("exception:") and not FAULT.fullmatch(line):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for the QEMU virtual memory experiment")
        verify_trace(lines)
    print("QEMU virtual memory verified sparse allocation, private pages, protection faults and reclamation")


def verify_trace(lines):
    events = [line for line in lines if line.startswith(("fs:", "process:", "vmem:", "exception:"))]
    if not events:
        raise RuntimeError("Virtual memory experiment has no serial trace")
    boot = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", events[0])
    done = re.fullmatch(r"fs: complete status=(\d+) output=(\S+) pages=(\d+)", events[-1])
    if not boot or not done:
        raise RuntimeError("Virtual memory experiment did not report its start and completion")
    if done[1] != "0":
        check = GUEST_CHECKS.get(int(done[1]), "unknown parent check")
        child_error = next((match for line in events if (match := EXIT.fullmatch(line))
                            and match[1] != "1" and int(match[2]) in GUEST_CHECKS), None)
        detail = f". Child {child_error[1]} failed {GUEST_CHECKS[int(child_error[2])]}" if child_error else ""
        raise RuntimeError(f"Guest /bin/init failed {check} (status {done[1]}){detail}")
    if done[2] != "4096" or done[3] != boot[1] or int(done[3]) == 0:
        raise RuntimeError(f"Unexpected virtual memory output or unreclaimed pages: {events[-1]}")

    operations = {pid: [] for pid in (1, *CHILDREN)}
    spawned = []
    waited = set()
    exited = {}
    reaped = []
    pending_fault = None
    for line in events[1:-1]:
        if 1 in exited:
            raise RuntimeError(f"Unexpected event after /bin/init exited: {line}")
        for kind, pattern in EVENTS.items():
            if match := pattern.fullmatch(line):
                break
        else:
            raise RuntimeError(f"Unexpected virtual memory event: {line}")

        if kind == "fault":
            if pending_fault is not None:
                raise RuntimeError(f"Page fault arrived before the previous fault was handled: {line}")
            pending_fault = (int(match[1], 16), int(match[3], 16))
            continue

        pid = int(match[1])
        if kind == "spawn":
            if pid not in CHILDREN or pid != len(spawned) + 2 or match[2] != CHILDREN[pid][0]:
                raise RuntimeError(f"Unexpected virtual memory child: {line}")
            if spawned != reaped:
                raise RuntimeError(f"Started a new virtual memory probe before reaping the last child: {line}")
            spawned.append(pid)
        elif kind == "wait":
            if pid not in spawned or pid in waited or (pid in exited) != (match[2] == "ready"):
                raise RuntimeError(f"Child wait disagrees with its execution state: {line}")
            waited.add(pid)
        elif kind == "reap":
            if pid not in waited or pid in reaped or exited.get(pid) != int(match[2]):
                raise RuntimeError(f"Unexpected child result: {line}")
            reaped.append(pid)
        elif kind == "exit":
            if pid == 1:
                if match[2] != "0" or reaped != list(CHILDREN):
                    raise RuntimeError(f"Init exited before all virtual memory probes completed: {line}")
            elif pid != 2 or pid not in spawned or pid in exited or int(match[2]) != CHILDREN[pid][1]:
                raise RuntimeError(f"Unexpected virtual memory child exit: {line}")
            exited[pid] = int(match[2])
        else:
            if pid not in operations or (pid != 1 and pid not in spawned) or pid in exited:
                raise RuntimeError(f"Event refers to a task that cannot be running: {line}")
            if kind == "process fault":
                if pid not in CHILDREN or CHILDREN[pid][1] != -5 or pending_fault is None:
                    raise RuntimeError(f"Unexpected fatal page fault: {line}")
                operations[pid].append(("fatal", *pending_fault))
                exited[pid] = -5
                pending_fault = None
            else:
                record_operation(operations[pid], kind, match, pending_fault, int(boot[1]))
                if kind == "commit":
                    pending_fault = None

    if 1 not in exited or pending_fault is not None:
        raise RuntimeError("Incomplete virtual memory task or page-fault sequence")
    verify_operations(operations)


def record_operation(events, kind, match, pending_fault, total_pages):
    address = int(match[2], 16)
    before, after = map(int, match.groups()[-2:])
    if not 0 <= before <= total_pages or not 0 <= after <= total_pages:
        raise RuntimeError(f"Page counts are outside the physical allocator: {match[0]}")
    if kind == "reserve":
        length, protection = int(match[3], 16), int(match[4])
        if before != after:
            raise RuntimeError(f"Reservation eagerly allocated physical pages: {match[0]}")
        events.append((kind, address, length, protection))
    elif kind == "commit":
        error = int(match[3], 16)
        if pending_fault is None or pending_fault[0] != error or pending_fault[1] & ~(PAGE - 1) != address:
            raise RuntimeError(f"Committed page does not match its user fault: {match[0]}")
        events.append((kind, address, error, pending_fault[1], before - after))
    elif kind == "unmap":
        events.append((kind, address, int(match[3], 16), int(match[4]), after - before))


def verify_operations(operations):
    # The selected pair crosses a 2 MiB boundary and needs two page tables as well as two frames.
    rw = ("reserve", BASE, PAGE * 8, 3)
    ro = ("reserve", BASE, PAGE, 1)
    first = ("commit", BASE, 4, BASE + 8, 2)
    second_write = ("commit", BASE + PAGE, 6, BASE + PAGE + 16, 2)
    second_read = ("commit", BASE + PAGE, 4, BASE + PAGE + 16, 2)
    release_pair = ("unmap", BASE, PAGE * 8, 2, 4)
    expected = {
        1: [rw, first, second_write, release_pair, rw, first, second_read, release_pair],
        2: [rw, first, second_write],
        3: [ro, first, ("fatal", 7, BASE + 8)],
        4: [("reserve", BASE, PAGE, 3), first, ("unmap", BASE, PAGE, 1, 2),
            ("fatal", 4, BASE + 8)],
        5: [ro, ("fatal", 0x14, BASE)],
        6: [ro, first, ("fatal", 0x15, BASE)],
    }
    for pid, wanted in expected.items():
        if operations[pid] != wanted:
            raise RuntimeError(f"Unexpected memory operations for PID {pid}:\n"
                               f"observed {operations[pid]}\nexpected {wanted}")
