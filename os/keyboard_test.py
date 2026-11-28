"""Drive and check keyboard read experiments on separate QEMU boots."""

import re


EVENTS = {
    "begin": r"begin case=(?P<case>\w+) pages=(?P<pages>\d+)",
    "awaiting": r"awaiting input tick=(?P<tick>\d+)",
    "queued": r"queued tick=(?P<tick>\d+)",
    "dispatch": r"dispatch task=(?P<task>\w+) tick=(?P<tick>\d+) cr3=(?P<root>0x[0-9a-f]+)",
    "preempt": r"preempt task=(?P<task>\w+) tick=(?P<tick>\d+)",
    "block": r"block task=(?P<task>\w+) tick=(?P<tick>\d+) syscalls=1",
    "idle": r"idle tick=(?P<tick>\d+)",
    "wake": r"wake task=(?P<task>\w+) code=(?P<code>0x[0-9a-f]+) tick=(?P<tick>\d+)",
    "exit": r"exit task=(?P<task>\w+) status=(?P<status>\d+) output=(?P<output>-?\d+|none)",
    "complete": r"complete case=(?P<case>\w+) pages=(?P<pages>\d+)",
}

CASES = {
    "fast": (("awaiting", None), ("queued", None), ("exit", "reader"), ("complete", None)),
    "block": (("block", "reader"), ("exit", "worker"), ("idle", None), ("wake", "reader"),
              ("exit", "reader"), ("complete", None)),
    "fifo": (("block", "first"), ("block", "second"), ("idle", None), ("wake", "first"),
             ("exit", "first"), ("idle", None), ("wake", "second"), ("exit", "second"),
             ("complete", None)),
}

KEY_INPUTS = {
    "fast": ((1, "a"),),
    "block": ((3, "a"),),
    "fifo": ((3, "a"), (6, "b")),
}

OUTPUT = {"reader": 0x1E, "worker": 77, "first": 0x1E, "second": 0x30}


def verify(image_for_case, release, target_dir, qemu_monitor, wait_for, *, qmp_command):
    folder = target_dir / "keyboard" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    for case, milestones in CASES.items():
        with qemu_monitor(image_for_case(case), folder / f"{case}.log",
                          folder / f"{case}.stderr.log", deterministic=True) as (qmp, process, logs):
            def wait_for_events(count):
                def ready():
                    # Ignore a line until QEMU writes its newline.
                    events = verify_trace(case, logs().split("\n")[:-1])
                    return events if len(events) >= count else None

                return wait_for(ready, process, f"waiting for keyboard {case} step {count}")

            for count, key in KEY_INPUTS[case]:
                if len(wait_for_events(count)) != count:
                    raise RuntimeError(f"Keyboard {case} advanced before pressing {key}")
                qmp_command(qmp, "input-send-event", {"events": [
                    {"type": "key", "data": {"key": {"type": "qcode", "data": key}, "down": down}}
                    for down in (True, False)
                ]})
            wait_for_events(len(milestones))
        print(f"QEMU keyboard {case}: verified input delivery, task state and page reclamation")


def parse_event(line):
    message = line.removeprefix("keyboard: ")
    for kind, pattern in EVENTS.items():
        if match := re.fullmatch(pattern, message):
            return kind, match.groupdict()
    raise RuntimeError(f"Unexpected keyboard trace event: {line}")


def verify_trace(case, lines):
    expected = CASES[case]
    tasks = {task for kind, task in expected if kind == "exit"}
    milestones = []
    roots = {}
    blocked = []
    finished = set()
    active = None
    pages = None
    tick = 0

    for line in lines:
        if line.startswith(("memory: error", "kernel panic:", "exception:", "keyboard: error")):
            raise RuntimeError(line)
        if not line.startswith("keyboard:"):
            continue
        kind, fields = parse_event(line)
        previous_tick = tick
        tick = int(fields.get("tick", tick))
        if tick < previous_tick:
            raise RuntimeError(f"Keyboard trace tick moved backward: {line}")

        if pages is None:
            if kind != "begin" or fields["case"] != case or int(fields["pages"]) == 0:
                raise RuntimeError(f"Invalid keyboard test start: {line}")
            pages = int(fields["pages"])
            continue

        task = fields.get("task")
        if kind == "dispatch":
            root = int(fields["root"], 16)
            if (active is not None or task not in tasks or task in blocked or task in finished
                    or (case == "fast" and ("queued", None) not in milestones)):
                raise RuntimeError(f"Dispatched a task before it was ready: {line}")
            if root == 0 or root % 4096 or (task not in roots and root in roots.values()):
                raise RuntimeError(f"Invalid task page-table root: {line}")
            if roots.setdefault(task, root) != root:
                raise RuntimeError(f"Task resumed under a different CR3: {line}")
            active = task
            continue
        if kind in ("preempt", "block", "exit"):
            if task != active:
                raise RuntimeError(f"Keyboard trace stopped a task that was not running: {line}")
            active = None
            if kind == "preempt":
                continue
            if kind == "block":
                blocked.append(task)
            elif fields["status"] == "0" and fields["output"] == str(OUTPUT[task]):
                finished.add(task)
            else:
                raise RuntimeError(f"Unexpected keyboard task return or failed context check: {line}")
        elif kind == "idle":
            if active is not None or set(blocked) != tasks - finished or tick - previous_tick < 3:
                raise RuntimeError(f"Keyboard wait did not reach three idle PIT ticks: {line}")
        elif kind == "wake":
            if (active is not None or not blocked or blocked[0] != task
                    or int(fields["code"], 16) != OUTPUT[task]):
                raise RuntimeError(f"Unexpected waiter or scan code: {line}")
            blocked.pop(0)
        elif kind == "complete":
            if fields["case"] != case or int(fields["pages"]) != pages or finished != tasks:
                raise RuntimeError(f"Keyboard test did not reclaim all task pages: {line}")

        if len(milestones) == len(expected) or expected[len(milestones)] != (kind, task):
            raise RuntimeError(f"Unexpected keyboard event order in {case}: {line}")
        milestones.append((kind, task))
    return milestones
