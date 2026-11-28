"""Verify the round-robin scheduler from the kernel's QEMU serial trace."""

import re


USER_CODE = range(0x40002000, 0x40003000)
DISPATCH = re.compile(r"scheduler: dispatch task=(\w+) tick=(\d+) cr3=(0x[0-9a-f]+)")
PREEMPT = re.compile(r"scheduler: preempt task=(\w+) tick=(\d+) rip=(0x[0-9a-f]+) syscalls=(\d+)")
EXIT = re.compile(r"scheduler: exit task=(\w+) status=(\d+) output=(\d+)")
FAULT = re.compile(r"scheduler: fault task=fault vector=14 error=0x5 rip=(0x[0-9a-f]+) cr2=0x10000")
EXCEPTION = re.compile(r"exception: vector=14 error=0x5 rip=(0x[0-9a-f]+) cr2=0x10000")


def verify(image, release, target_dir, qemu_monitor, wait_for):
    folder = target_dir / "scheduler" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    with qemu_monitor(image, folder / "serial.log", folder / "qemu.stderr.log",
                      deterministic=True) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("scheduler: error", "memory: error", "kernel panic:")):
                    raise RuntimeError(line)
                if line.startswith("exception:") and not EXCEPTION.fullmatch(line):
                    raise RuntimeError(line)
            return lines if "scheduler: done" in lines else None

        lines = wait_for(completed, process, "waiting for the QEMU scheduler experiment")
        verify_trace(lines)
    print("QEMU scheduler: PIT preemption, context restore, fault isolation and page reclamation")


def verify_trace(lines):
    events = [line for line in lines if line.startswith(("scheduler:", "exception:"))]
    if not events or events[-1] != "scheduler: done":
        raise RuntimeError("Scheduler log has no final completion marker")

    offset = 0
    page_count = None
    for name in ("normal", "fault"):
        begin = re.fullmatch(rf"scheduler: begin suite={name} pages=(\d+)", events[offset])
        if not begin:
            raise RuntimeError(f"Missing scheduler suite start for {name}: {events[offset]}")
        pages = int(begin[1])
        if pages == 0 or (page_count is not None and pages != page_count):
            raise RuntimeError(f"Unexpected number of free pages before {name}: {pages}")
        page_count = pages

        closing = next((index for index in range(offset + 1, len(events))
                        if events[index].startswith("scheduler: complete")), None)
        if closing is None:
            raise RuntimeError(f"Missing scheduler suite completion for {name}")
        if events[closing] != f"scheduler: complete suite={name} pages={pages}":
            raise RuntimeError(f"Unexpected suite completion or unreclaimed pages: {events[closing]}")

        verify_suite(name, events[offset + 1:closing])
        offset = closing + 1
    if offset != len(events) - 1:
        raise RuntimeError("Unexpected scheduler events after both suites completed")


def verify_suite(name, events):
    tasks = ("A", "B") if name == "normal" else ("survivor", "fault")
    output = {"A": 65, "B": 66, "survivor": 67}
    roots = {}
    finished = []
    active = None
    last_dispatched = None
    dispatch_tick = 0
    last_tick = 0
    fault_rip = None

    for event in events:
        if fault_rip is not None and not event.startswith("scheduler: fault"):
            raise RuntimeError(f"Expected the scheduler to recover from the user fault: {event}")

        if match := DISPATCH.fullmatch(event):
            task, tick, root = match[1], int(match[2]), int(match[3], 16)
            if active is not None or task not in tasks or task in finished or tick < last_tick:
                raise RuntimeError(f"Unexpected task dispatched: {event}")
            if task == last_dispatched and not finished:
                raise RuntimeError(f"The other ready task did not take the next time slice: {event}")
            if task in roots:
                if roots[task] != root:
                    raise RuntimeError(f"Restored task has the wrong CR3: {event}")
            else:
                if task != tasks[len(roots)] or root == 0 or root % 4096 or root in roots.values():
                    raise RuntimeError(f"Unexpected initial task or invalid task CR3: {event}")
                roots[task] = root
            active = last_dispatched = task
            dispatch_tick = last_tick = tick
        elif match := PREEMPT.fullmatch(event):
            task, tick, rip = match[1], int(match[2]), int(match[3], 16)
            if task != active or tick <= dispatch_tick or rip not in USER_CODE:
                raise RuntimeError(f"Expected a PIT preemption of the running user task: {event}")
            if name == "normal" and task == "A" and "B" not in roots and match[4] != "0":
                raise RuntimeError(f"Task A issued a syscall before its first preemption: {event}")
            active = None
            last_tick = tick
        elif match := EXIT.fullmatch(event):
            task = match[1]
            # Each program emits this token only after checking registers, stack and private data.
            if (task != active or task != tasks[-1 - len(finished)] or match[2] != "0"
                    or output.get(task) != int(match[3])):
                raise RuntimeError(f"Unexpected task exit or failed context check: {event}")
            finished.append(task)
            active = None
        elif match := EXCEPTION.fullmatch(event):
            if name != "fault" or active != "fault" or int(match[1], 16) not in USER_CODE:
                raise RuntimeError(f"Unexpected page fault: {event}")
            fault_rip = match[1]
        elif match := FAULT.fullmatch(event):
            if active != "fault" or fault_rip != match[1] or finished:
                raise RuntimeError(f"Scheduler recovered from an unexpected fault: {event}")
            finished.append("fault")
            fault_rip = None
            active = None
        else:
            raise RuntimeError(f"Unexpected scheduler trace event: {event}")

    if finished != list(reversed(tasks)) or active is not None or fault_rip is not None:
        raise RuntimeError(f"Scheduler suite {name} did not finish both user tasks in order")
