"""Check the QianOS AP, store buffering, and TLB shootdown experiments."""

import re


def store_buffering_model(ordered):
    """Explore two CPUs' store/load steps and independent store-buffer drains."""
    pending = [(0, 0, False, False, -1, -1)]
    seen = set()
    outcomes = set()
    while pending:
        state = pending.pop()
        if state in seen:
            continue
        seen.add(state)
        left, right, x, y, r0, r1 = state
        if left == 0:
            pending.append((1, right, x, y, r0, r1))
        elif left == 1 and (x or not ordered):
            pending.append((2, right, x, y, int(y), r1))
        if right == 0:
            pending.append((left, 1, x, y, r0, r1))
        elif right == 1 and (y or not ordered):
            pending.append((left, 2, x, y, r0, int(x)))
        if left and not x:
            pending.append((left, right, True, y, r0, r1))
        if right and not y:
            pending.append((left, right, x, True, r0, r1))
        if left == right == 2:
            outcomes.add(f"{r0}{r1}")
    return outcomes


def verify(image, release, target_dir, qemu_monitor, wait_for, *, qmp_command):
    folder = target_dir / "smp" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    for cpus in (1, 2):
        with qemu_monitor(image, folder / f"{cpus}cpu.log", folder / f"{cpus}cpu.stderr.log",
                          cpus=cpus) as (qmp, process, logs):
            def checked():
                lines = logs().split("\n")[:-1]
                for line in lines:
                    if line.startswith(("exception:", "memory: error", "kernel panic:")):
                        raise RuntimeError(line)
                return [line for line in lines if line.startswith("smp: ")]

            if cpus == 2:
                wait_for(lambda: any("smp: tlb held " in line for line in checked()),
                         process, "waiting for the delayed shootdown's allocator check")
                qmp_command(qmp, "input-send-event", {"events": [
                    {"type": "key", "data": {"key": {"type": "qcode", "data": "a"}, "down": down}}
                    for down in (True, False)
                ]})

            def completed():
                lines = checked()
                return lines if f"smp: complete cpus={cpus}" in lines else None

            verify_trace(wait_for(completed, process, f"waiting for the {cpus}-vCPU SMP lab"), cpus)
    print("QEMU SMP verified AP startup, IPI/timeout, x86 ordering and TLB frame reclamation")


def verify_trace(lines, cpus):
    def take(pattern):
        line = next(events, "")
        match = re.fullmatch(r"smp: " + pattern, line)
        if not match:
            raise RuntimeError(f"Expected SMP event {pattern!r}, got {line!r}")
        return match

    events = iter(lines)
    _, bsp_stack = take(r"bsp apic=(0) stack=(0x[0-9a-f]+) cpus=" + str(cpus)).groups()
    if cpus == 2:
        ap_stack = take(r"ap online apic=1 stack=(0x[0-9a-f]+) cr3=0x[0-9a-f]+")[1]
        seq = take(r"ipi send apic=1 seq=(\d+) kind=1")[1]
        irq_stack = take(r"ipi ack apic=1 seq=" + seq + r" stack=(0x[0-9a-f]+)")[1]
        if len({bsp_stack, ap_stack, irq_stack}) != 3:
            raise RuntimeError("BSP, AP, and AP interrupt frames should have distinct addresses")
        seq = take(r"ipi send apic=1 seq=(\d+) kind=8")[1]
        deadline, tick = map(int, take(r"ipi timeout seq=" + seq + r" deadline=(\d+) tick=(\d+)").groups())
        if tick < deadline:
            raise RuntimeError("IPI timeout occurred before the deadline")

        for mode in ("plain", "mfence", "locked"):
            ordered = mode != "plain"
            allowed = store_buffering_model(ordered)
            expected = {"01", "10", "11"} if ordered else {"00", "01", "10", "11"}
            if allowed != expected:
                raise RuntimeError(f"Unexpected model outcomes for {mode}: {sorted(allowed)}")
            rounds, *counts = map(int, take(
                r"litmus mode=" + mode + r" rounds=(\d+) 00=(\d+) 01=(\d+) 10=(\d+) 11=(\d+)"
            ).groups())
            observed = {f"{index:02b}" for index, count in enumerate(counts) if count}
            if rounds != 10_000 or sum(counts) != rounds or not observed <= allowed:
                raise RuntimeError(f"Unexpected litmus outcomes for {mode}: {counts}")
            print(f"  {mode}: observed {dict(zip(('00', '01', '10', '11'), counts))}, "
                  f"model allows {sorted(allowed)}")

        for mode in ("normal", "delayed"):
            frame = take(
                r"tlb warm mode=" + mode + r" va=0x40006000 frame=(0x[0-9a-f]+) value=0x544c425f54455354"
            )[1]
            take(r"tlb revoke mode=" + mode + " frame=" + frame)
            seq = take(r"ipi send apic=1 seq=(\d+) kind=" + ("2" if mode == "normal" else "6"))[1]
            if mode == "delayed":
                held = take(
                    r"tlb held seq=" + seq + r" frame=" + frame
                    + r" allocated=(0x[0-9a-f]+) batch=(\d+)"
                )
                candidate, batch = held.groups()
                if batch != "4":
                    raise RuntimeError(f"Expected four-frame TLB probe batch, got {batch}")
                if candidate == frame:
                    raise RuntimeError("The pending frame was allocatable before remote acknowledgement")
                take(r"tlb gate seq=" + seq + " key=0x1e")
            take(r"tlb ack mode=" + mode + " seq=" + seq + " apic=1")
            take(r"tlb reclaimed mode=" + mode + " frame=" + frame)
            take(r"tlb fault mode=" + mode + " apic=1 vector=14 cr2=0x40006000 error=0x0")
            before, after = take(r"tlb pages mode=" + mode + r" before=([1-9]\d*) after=([1-9]\d*)").groups()
            if before != after:
                raise RuntimeError("The frame allocator did not recover its initial page count")
        cache = take(
            r"memory: frame-cache hits=(\d+) refills=(\d+) drains=(\d+) cached=(\d+) global=(\d+)"
        )
        if int(cache[1]) == 0 or int(cache[2]) == 0 or int(cache[5]) == 0:
            raise RuntimeError("The SMP frame cache did not report cache use and refill")
        take(r"stack sentinels bsp=0x5149414e5354414b ap=0x5149414e5354414b")
    take(r"complete cpus=" + str(cpus))
    if next(events, None) is not None:
        raise RuntimeError("Unexpected extra SMP event")
