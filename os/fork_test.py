"""Verify fork, copy-on-write and shared open-file offsets on a QEMU boot."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "fork"
BASE = 0x601FF000
PAGE = 0x1000
FORK = re.compile(r"process: fork parent=1 pid=2 shared=(\d+) pages-before=(\d+) pages-after=(\d+)")
RESERVE = re.compile(r"vmem: reserve pid=1 address=0x601ff000 length=0x3000 prot=3 "
                     r"pages-before=(\d+) pages-after=(\d+)")
COMMIT = re.compile(r"vmem: commit pid=(\d+) address=(0x[0-9a-f]+) error=(0x[0-9a-f]+) "
                     r"pages-before=(\d+) pages-after=(\d+)")
COW = re.compile(r"cow: (write|copyout) pid=(\d+) address=(0x[0-9a-f]+) mode=(copy|reuse) "
                 r"pages-before=(\d+) pages-after=(\d+)")
FAULT = re.compile(r"exception: vector=14 error=(0x[0-9a-f]+) rip=0x[0-9a-f]+ cr2=(0x[0-9a-f]+)")
ROLLBACK_REJECT = "process: fork-reject parent=1 result=-12 pages-before=5 pages-after=5"
ROLLBACK_UNMAP = ("vmem: unmap pid=1 address=0x50600000 length=0x10000 resident=16 "
                  "pages-before=5 pages-after=22")
ROLLBACK_FORK = "process: fork parent=1 pid=2 shared=194 pages-before=22 pages-after=14"
KEY_BLOCK = "process: block pid=2 on=keyboard"
PARENT_WAIT = "process: wait parent=1 pid=2 blocked"
KEY_WAKE = "process: wake pid=2 key=0x1e"
CHILD_EXIT = "process: exit pid=2 status=23"
CHILD_REAP = "process: reap parent=1 pid=2 result=23"
PARENT_EXIT = "process: exit pid=1 status=0"
GUEST_CHECKS = {
    140: "reserving and touching anonymous pages",
    141: "opening the file and reading A",
    142: "returning from fork",
    143: "waiting for the child's exit status",
    144: "preserving the parent's context and data",
    145: "reusing the parent's page, reading C and committing a zero page",
    146: "publishing the result",
    147: "preserving the inherited child context and data",
    148: "resuming the child after keyboard input",
    149: "splitting pages on CPU write and kernel copyout",
    150: "committing the child's lazy zero page",
}


def verify(image_for_archive, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    folder = target_dir / "fork" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    program = fs_test.link_program(linker, folder, "init", FIXTURES / "program.asm")
    directory = stat.S_IFDIR | 0o755
    archive = fs_test.write_entries(folder / "initramfs.cpio", [
        ("bin", directory, b""),
        ("bin/init", stat.S_IFREG | 0o755, program),
        ("etc", directory, b""),
        ("etc/message", stat.S_IFREG | 0o644, b"ABCD"),
    ])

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
                raise RuntimeError("The fork experiment completed before the host sent a key")
            if any(line.startswith(("process: wake pid=2 ", "process: exit pid=2 ")) for line in lines):
                raise RuntimeError("The forked child advanced before the host sent a key")
            return KEY_BLOCK in lines and PARENT_WAIT in lines

        wait_for(input_gate, process, "waiting for the forked child and its parent to block")
        qmp_command(qmp, "input-send-event", {"events": [
            {"type": "key", "data": {"key": {"type": "qcode", "data": "a"}, "down": down}}
            for down in (True, False)
        ]})

        def completed():
            lines = checked_logs()
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        verify_trace(wait_for(completed, process, "waiting for fork and copy-on-write checks"))
    print("QEMU fork verified shared frames, private writes, shared file offsets and page reclamation")
    verify_rollback(image_for_archive, folder / "rollback", qemu_monitor, wait_for, linker)


def verify_rollback(image_for_archive, folder, qemu_monitor, wait_for, linker):
    folder.mkdir(exist_ok=True)
    program = fs_test.link_program(linker, folder, "init", FIXTURES / "rollback.asm")
    archive = fs_test.write_entries(folder / "initramfs.cpio", [
        ("bin", stat.S_IFDIR | 0o755, b""),
        ("bin/init", stat.S_IFREG | 0o755, program),
    ])
    with qemu_monitor(image_for_archive(archive), folder / "serial.log", folder / "qemu.stderr.log",
                      memory_mib=3, deterministic=True) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault", "cow:")):
                    raise RuntimeError(line)
                if line.startswith("exception:") and not FAULT.fullmatch(line):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for the low-memory fork rollback")
        verify_rollback_trace(lines)
    print("QEMU 3 MiB fork verified repeatable ENOMEM, preserved parent writes and successful retry")


def verify_rollback_trace(lines):
    events = [line for line in lines if line.startswith(("fs:", "process:", "vmem:", "cow:", "exception:"))]
    if not events or events[0] != "fs: boot path=/bin/init pages=224":
        raise RuntimeError("Expected the low-memory fork boot to have 224 free physical pages")
    if events[-1] != "fs: complete status=0 output=5177 pages=224":
        raise RuntimeError(f"Low-memory fork did not return all pages or complete the guest checks: {events[-1]}")

    expected = [ROLLBACK_REJECT, ROLLBACK_REJECT, ROLLBACK_UNMAP, ROLLBACK_FORK]
    first_reject = next((index for index, line in enumerate(events) if line.startswith("process: fork-reject")), None)
    if first_reject is None or events[first_reject:first_reject + len(expected)] != expected:
        raise RuntimeError("Expected two clean ENOMEM returns followed by unmap and a successful retry")
    if any(line.startswith(("process:", "cow:")) for line in events[1:first_reject]):
        raise RuntimeError("Unexpected process or copy-on-write activity during the low-memory setup")
    tail = events[first_reject + len(expected):-1]
    child_exit = "process: exit pid=2 status=77"
    valid_completion = ([child_exit, "process: wait parent=1 pid=2 ready"], [PARENT_WAIT, child_exit])
    if tail[:2] not in valid_completion or tail[2:] != ["process: reap parent=1 pid=2 result=77", PARENT_EXIT]:
        raise RuntimeError("The retried fork did not return the correct child status:\n" + "\n".join(tail))


def verify_trace(lines):
    events = [line for line in lines if line.startswith(("fs:", "process:", "vmem:", "cow:", "exception:"))]
    if len(events) < 2:
        raise RuntimeError("Fork experiment did not report its start and completion")
    boot = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", events[0])
    done = re.fullmatch(r"fs: complete status=(\d+) output=(\S+) pages=(\d+)", events[-1])
    if not boot or not done:
        raise RuntimeError("Unexpected start or completion in the fork trace:\n" + "\n".join(events))
    if done[1] != "0":
        check = GUEST_CHECKS.get(int(done[1]), "unknown parent check")
        child = next((match for line in events
                      if (match := re.fullmatch(r"process: exit pid=2 status=(\d+)", line))), None)
        detail = ""
        if child and child[1] != "23":
            child_check = GUEST_CHECKS.get(int(child[1]), "unknown child check")
            detail = f". Child status {child[1]} while {child_check}"
        raise RuntimeError(f"Guest /bin/init failed while {check} (status {done[1]}){detail}")
    if done[2] != "1500" or done[3] != boot[1] or int(done[3]) == 0:
        raise RuntimeError(f"Unexpected fork output or unreclaimed physical pages: {events[-1]}")

    records = []
    pending_fault = None
    total = int(boot[1])
    for line in events[1:-1]:
        if match := FAULT.fullmatch(line):
            if pending_fault is not None:
                raise RuntimeError(f"Unexpected page fault before the last one was resolved: {line}")
            pending_fault = (int(match[1], 16), int(match[2], 16))
            continue
        if match := COMMIT.fullmatch(line):
            pid, address, error = int(match[1]), int(match[2], 16), int(match[3], 16)
            fault = checked_fault(pending_fault, error, address, line)
            records.append(("commit", pid, address, *fault, page_delta(match, total)))
            pending_fault = None
        elif match := COW.fullmatch(line):
            source, pid, address, mode = match[1], int(match[2]), int(match[3], 16), match[4]
            fault = None
            if source == "write":
                fault = checked_fault(pending_fault, 7, address, line)
            elif pending_fault is not None:
                raise RuntimeError(f"Kernel copyout unexpectedly produced a user page fault: {line}")
            records.append(("cow", source, pid, address, mode, fault, page_delta(match, total)))
            pending_fault = None
        elif match := RESERVE.fullmatch(line):
            if page_delta(match, total) != 0:
                raise RuntimeError(f"Anonymous reservation allocated physical pages: {line}")
            records.append("reserve")
        elif match := FORK.fullmatch(line):
            records.append(("fork", int(match[1]), page_delta(match, total)))
        elif line in (KEY_BLOCK, PARENT_WAIT, KEY_WAKE, CHILD_EXIT, CHILD_REAP, PARENT_EXIT):
            records.append(line)
        else:
            raise RuntimeError(f"Unexpected event in the fork experiment: {line}")
    if pending_fault is not None:
        raise RuntimeError(f"Unresolved fault at the end of the fork experiment: {pending_fault}")

    # Whichever guest runs first after fork can reach its block before the other.
    blocked = [event for event in records if event in (KEY_BLOCK, PARENT_WAIT)]
    if blocked == [PARENT_WAIT, KEY_BLOCK]:
        first, second = records.index(PARENT_WAIT), records.index(KEY_BLOCK)
        records[first], records[second] = KEY_BLOCK, PARENT_WAIT
    verify_records(records)


def page_delta(match, total):
    before, after = map(int, match.groups()[-2:])
    if not 0 <= before <= total or not 0 <= after <= total:
        raise RuntimeError(f"Page counts are outside the physical allocator: {match[0]}")
    return before - after


def checked_fault(fault, error, address, line):
    if fault is None or fault[0] != error or fault[1] & ~(PAGE - 1) != address:
        raise RuntimeError(f"Page resolution does not match the CPU exception: {line}")
    return fault


def verify_records(records):
    # The fixture has one code page, one writable ELF page, one stack page and two touched anonymous pages.
    # Fork allocates the PML4, PDPT, page directory and four leaf tables: ELF, stack and both
    # sides of the 2 MiB boundary covered by the two resident anonymous pages.
    expected = [
        "reserve",
        ("commit", 1, BASE, 6, BASE + 8, 2),
        ("commit", 1, BASE + PAGE, 6, BASE + PAGE + 16, 2),
        ("fork", 5, 7),
        KEY_BLOCK,
        PARENT_WAIT,
        KEY_WAKE,
        ("cow", "write", 2, BASE, "copy", (7, BASE + 8), 1),
        # copy_to_task reserves replacement frames before publishing the COW
        # copy, so the allocator count no longer drops inside this event.
        ("cow", "copyout", 2, BASE + PAGE, "copy", None, 0),
        ("commit", 2, BASE + 2 * PAGE, 4, BASE + 2 * PAGE + 8, 1),
        CHILD_EXIT,
        CHILD_REAP,
        ("cow", "write", 1, BASE, "reuse", (7, BASE + 8), 0),
        ("commit", 1, BASE + 2 * PAGE, 4, BASE + 2 * PAGE + 8, 1),
        PARENT_EXIT,
    ]
    if records != expected:
        raise RuntimeError(f"Unexpected fork operations:\nobserved {records}\nexpected {expected}")
