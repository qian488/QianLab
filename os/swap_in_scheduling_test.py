"""Check timer progress, data integrity, and error handling during swap-in."""

from pathlib import Path
import json
import re
import stat

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "paging"
ADDRESS = "0x60001000"
PRESSURE_ADDRESS = "0x40010000"
DONOR_ADDRESS = "0x40012000"
SECTOR = 512
SWAP_SECTORS = list(range(32, 40))
CASES = (
    ("sync", "schedule", (), "sync"),
    ("irq", "schedule", (), "irq"),
    ("irq-deferred", "schedule", (), "irq-deferred"),
    ("nx", "schedule", ("CHECK_NX=1",), "irq"),
    ("readonly-sync", "schedule", ("CHECK_READONLY=1",), "sync"),
    ("readonly-irq", "schedule", ("CHECK_READONLY=1",), "irq"),
    ("timeout", "schedule", ("HOLD_GATE=1",), "irq-deferred"),
    ("read-retry", "schedule", (), "irq-deferred"),
    ("permanent-read-error", "schedule", ("PERMANENT_ERROR=1",), "irq-deferred"),
    ("joined", "threads", (), "irq-deferred"),
    ("mprotect", "threads", ("CHANGE=1",), "irq-deferred"),
    ("remap", "threads", ("CHANGE=2",), "irq-deferred"),
    ("pressure-reclaim", "pressure", (), "irq"),
    ("pressure-exhausted", "pressure", ("RECLAIM=0",), "irq"),
    ("pressure-anonymous", "pressure", ("RECLAIM=0", "DONOR=1"), "irq"),
)


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "swap-in-scheduling" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    executables = {}
    summaries = {}
    for name, fixture, defines, mode in CASES:
        key = (fixture, defines)
        if key not in executables:
            executables[key] = fs_test.link_program(
                linker, folder, name, FIXTURES / f"swap_in_{fixture}.asm", defines
            )
        archive = fs_test.write_entries(folder / f"{name}.cpio", [
            ("bin", stat.S_IFDIR | 0o755, b""),
            ("bin/init", stat.S_IFREG | 0o755, executables[key]),
            ("etc", stat.S_IFDIR | 0o755, b""),
            ("etc/swap-in-mode", stat.S_IFREG | 0o644, mode.encode("ascii")),
            ("etc/clean-page", stat.S_IFREG | 0o644, bytes([0x79]) * 4096),
        ])
        raw = folder / f"{name}.img"
        raw.write_bytes(bytes(64 * SECTOR))
        # The fixtures check ATA flush commands and slot contents. Skip host
        # fsync so its latency cannot exhaust a deterministic guest PIT deadline.
        drive = {"driver": "file", "filename": str(raw), "cache": {"no-flush": True}}
        if name in ("read-retry", "permanent-read-error"):
            config = folder / f"{name}.conf"
            once = 'once = "on"\n' if name == "read-retry" else ""
            config.write_text('[inject-error]\nevent = "read_aio"\nerrno = "5"\n'
                              f'sector = "35"\nimmediately = "on"\n{once}state = "2"\n\n'
                              '[set-state]\nevent = "flush_to_disk"\nnew_state = "2"\n',
                              encoding="ascii")
            drive = {"driver": "blkdebug", "config": str(config), "image": drive}
        memory = 3 if fixture == "pressure" else 4
        with qemu_monitor(image(archive), folder / f"{name}.log",
                          folder / f"{name}.stderr.log", memory_mib=memory,
                          deterministic=True, data_drive=drive, persistent_data=True) as (_, process, logs):
            def completed():
                report = logs()
                if name == "pressure-exhausted" and re.search(
                    r"^fs: error initramfs process faulted\n", report, re.MULTILINE
                ):
                    return report
                if re.search(r"^(kernel panic:|memory: error|fs: error)", report, re.MULTILINE):
                    raise RuntimeError(f"{name}\n{report[-8000:]}")
                return report if re.search(r"^fs: complete .*\n", report, re.MULTILINE) else None

            report = wait_for(completed, process, f"checking swap-in scheduling case {name}")

        trace = Trace(name, report)
        pages = trace.one(r"fs: boot path=/bin/init pages=(\d+)")[1]
        if name != "pressure-exhausted":
            trace.one(rf"fs: complete status=0 output=(?:none|\d+) pages={pages}")
        writes = trace.values(r"ata: write lba=(\d+) status=0x[0-9a-f]+")
        expected_writes = SWAP_SECTORS
        if name == "pressure-anonymous":
            expected_writes = expected_writes + list(range(40, 48))
        trace.require(list(map(int, writes)) == expected_writes, "wrong swap-out sector sequence")
        trace.require(len(trace.events(r"ata: flush status=0x[0-9a-f]+")) == len(expected_writes) // 8,
                      "wrong ATA flush count")
        slots = set()
        peak_slots = 0
        for event in re.finditer(
            r"^swap: (out|in|discard) (?:address=0x[0-9a-f]+ )?slot=(\d+)\b", report, re.MULTILINE
        ):
            action, slot = event[1], int(event[2])
            if action == "out":
                trace.require(slot not in slots, "reused a live swap slot")
                slots.add(slot)
                peak_slots = max(peak_slots, len(slots))
            else:
                trace.require(slot in slots, "released a slot without a matching swap-out")
                slots.remove(slot)
        trace.require(not slots, "guest exited with occupied swap slots")

        if name in ("readonly-sync", "readonly-irq"):
            summary = verify_readonly_swap(trace)
        elif fixture == "schedule":
            summary = verify_schedule(trace, mode)
        elif fixture == "threads":
            summary = verify_threads(trace)
        else:
            summary = verify_pressure(trace)
        summaries[name] = {**summary, "free_pages_after": int(pages), "peak_swap_slots": peak_slots,
                           "occupied_swap_slots_after": len(slots)}
        disk = raw.read_bytes()
        off = SWAP_SECTORS[0] * SECTOR
        expected = expected_disk_page(fixture)
        if name == "pressure-anonymous":
            expected += bytes([0x82]) * 4096
        trace.require(disk == bytes(off) + expected + bytes(len(disk) - off - len(expected)),
                      "unexpected persisted swap contents")
    (folder / "summary.json").write_text(json.dumps(summaries, indent=2) + "\n", encoding="utf-8")
    print("QEMU swap-in scheduling: synchronous and interrupt timing, shared faults, pressure, and disk errors verified")


def expected_disk_page(fixture):
    if fixture == "schedule":
        return bytes((13 * index + (index >> 9) + 37) & 255 for index in range(4096))
    if fixture == "threads":
        return bytes([0xa6]) * 4096
    return bytes([0xc3]) * 4096


class Trace:
    def __init__(self, name, report):
        self.name = name
        self.report = report

    def require(self, condition, message):
        if not condition:
            raise RuntimeError(f"{self.name}: {message}\n{self.report[-10000:]}")

    def events(self, pattern):
        return list(re.finditer(rf"^{pattern}$", self.report, re.MULTILINE))

    def values(self, pattern):
        return [event[1] for event in self.events(pattern)]

    def one(self, pattern):
        events = self.events(pattern)
        self.require(len(events) == 1, f"expected one event matching {pattern}")
        return events[0]

    def ordered(self, *patterns):
        positions = [self.one(pattern).start() for pattern in patterns]
        self.require(positions == sorted(set(positions)), f"wrong event order {patterns}")

    def sectors(self, ticket, expected):
        sectors = self.values(rf"ata-async: transfer ticket={ticket} lba=(\d+) words=256")
        self.require(list(map(int, sectors)) == expected, f"wrong sectors for ticket {ticket}")


def verify_schedule(trace, mode):
    name = trace.name
    worker = trace.one(r"process: exit pid=3 status=(\d+)")
    ticks = int(worker[1])
    trace.require(4 <= ticks <= 5, "worker did not reach its PIT tick target")
    trace.one(rf"fs: complete status=0 output={ticks} pages=\d+")
    reader = r"user: write_byte=0x52"
    returned = r"user: write_byte=0x44"
    worker_start = r"user: write_byte=0x42"
    worker_done = r"user: write_byte=0x57"
    swap_in = rf"swap: in address={ADDRESS} slot=0 writable=true"
    block = rf"swap-in: block ticket=1 pid=2 address={ADDRESS} slot=0(?: root-version=\d+)? joined=false"
    trace.ordered(r"user: write_byte=0x47", reader, worker_start, worker_done)
    expected_errors = {"read-retry": ["35"], "permanent-read-error": ["35", "35"]}
    errors = trace.values(r"ata: error lba=(\d+) status=0x[0-9a-f]+ error=0x[0-9a-f]+")
    trace.require(errors == expected_errors.get(name, []), "wrong ATA error LBA or count")
    if mode == "sync":
        trace.ordered(reader, swap_in, returned, worker_start)
        trace.require(not trace.events(r"swap-in: block .*"), "a synchronous swap-in blocked")
        reads = trace.values(r"ata: sector lba=(\d+) status=0x[0-9a-f]+ checksum=\d+")
        trace.require(list(map(int, reads)) == SWAP_SECTORS, "wrong PIO sector sequence")
        return {"worker_ticks_during_request": 0, "worker_ticks_total": ticks}

    kind = "pio" if mode == "irq" else "deferred"
    issue = rf"ata-async: issue ticket=1 lba=32 mode={kind}"
    trace.ordered(reader, block, issue)
    if mode == "irq-deferred":
        trace.ordered(issue, worker_start, worker_done)
        if name != "timeout":
            trace.ordered(worker_done, r"ata-async: release ticket=1")
    failed_first = name in ("timeout", "read-retry", "permanent-read-error")
    ticket = 2 if failed_first else 1
    if failed_first:
        retry = rf"swap-in: retry ticket=1 next=2 address={ADDRESS} slot=0 result=-5"
        trace.ordered(worker_done, retry, r"ata-async: issue ticket=2 lba=32 mode=pio")
        if name == "timeout":
            trace.ordered(worker_done, r"ata-async: timeout ticket=1",
                          r"ata-async: reset ticket=1 status=0x[0-9a-f]+", retry)
            trace.sectors(1, [])
        else:
            trace.sectors(1, [32, 33, 34])
    else:
        trace.require(not trace.events(r"swap-in: retry .*"), "unexpected retry")

    terminal_error = name == "permanent-read-error"
    if terminal_error:
        trace.sectors(2, [32, 33, 34])
        trace.ordered(rf"swap-in: failed ticket=2 pid=2 address={ADDRESS} slot=0 result=-5",
                      r"process: fault pid=2 vector=14", r"swap: discard slot=0",
                      r"process: reap parent=1 pid=2 result=-5")
        trace.require(not trace.events(swap_in) and not trace.events(returned),
                      "failed swap-in published data")
    else:
        trace.sectors(ticket, SWAP_SECTORS)
        installed = rf"swap-in: complete ticket={ticket} pid=2 address={ADDRESS} slot=0 writable=true"
        if name == "nx":
            trace.ordered(swap_in, installed, returned,
                          rf"exception: vector=14 error=0x15 rip={ADDRESS} cr2={ADDRESS}",
                          r"process: fault pid=2 vector=14",
                          r"process: reap parent=1 pid=2 result=-5")
        else:
            trace.ordered(swap_in, installed, returned, r"process: reap parent=1 pid=2 result=0")
        if mode == "irq-deferred":
            trace.ordered(worker_done, swap_in)
    return {"worker_ticks_during_request": ticks if mode == "irq-deferred" else None,
            "worker_ticks_total": ticks, "tickets": ticket, "permanent_error": terminal_error}


def verify_readonly_swap(trace, *, concurrent=False):
    denied_address = "0x60001fff"
    fault = (rf"smp-concurrent: process page-fault cpu=1 pid=2 address={denied_address} error=0x6"
             if concurrent else rf"exception: vector=14 error=0x6 rip=0x[0-9a-f]+ cr2={denied_address}")
    trace.ordered(
        rf"swap: out address={ADDRESS} slot=0 .*",
        rf"vmem: protect root=0x[0-9a-f]+ address={ADDRESS} length=0x1000 prot=1",
        r"user: write_byte=0x52", fault, r"process: fault pid=2 vector=14", r"swap: discard slot=0",
        r"process: reap parent=1 pid=2 result=-5",
    )
    trace.require(not trace.events(
        r"swap-in: .*|swap: (?:in|read-failed|pin-read|unpin-read) .*|ata-async: .*|ata: (?:sector|error) .*"
    ), "the denied first write reached swap-in or attempted an ATA read")
    trace.require(not trace.events(r"user: write_byte=0x44"), "the denied first write returned to user code")
    return {"fault_error": "0x6", "fault_address": denied_address, "swap_in_requests": 0}


def verify_threads(trace):
    name = trace.name
    start = rf"swap-in: block ticket=1 pid=2 address={ADDRESS} slot=0(?: root-version=\d+)? joined=false"
    release = r"ata-async: release ticket=1"
    trace.sectors(1, SWAP_SECTORS)
    if name == "remap":
        pin = rf"swap: pin-read slot=0 address={ADDRESS} generation=(\d+)"
        generation = trace.one(pin)[1]
        trace.ordered(start, pin, r"swap: discard slot=0", r"user: write_byte=0x4d", release,
                      rf"swap-in: stale ticket=1 pid=2 address={ADDRESS} slot=0",
                      rf"swap: unpin-read slot=0 address={ADDRESS} generation={generation}",
                      r"user: write_byte=0x44")
        trace.require(not trace.events(r"swap: in .*") and not trace.events(r"swap-in: complete .*"),
                      "stale completion was installed after remapping")
    else:
        writable = "false" if name == "mprotect" else "true"
        if name == "mprotect":
            trace.ordered(start, r"user: write_byte=0x50", release)
        else:
            trace.ordered(start, rf"swap-in: block ticket=1 pid=3 address={ADDRESS} slot=0(?: root-version=\d+)? joined=true",
                          release)
        install = rf"swap: in address={ADDRESS} slot=0 writable={writable}"
        trace.ordered(release, install,
                      rf"swap-in: complete ticket=1 pid=2 address={ADDRESS} slot=0 writable={writable}",
                      r"user: write_byte=0x44")
        if name == "mprotect":
            trace.ordered(r"user: write_byte=0x44",
                          rf"exception: vector=14 error=0x7 rip=0x[0-9a-f]+ cr2={ADDRESS}",
                          r"process: fault pid=2 vector=14",
                          r"process: reap parent=1 pid=2 result=-5")
        else:
            trace.one(rf"swap-in: complete ticket=1 pid=3 address={ADDRESS} slot=0 writable=true")
    trace.one(r"process: reap parent=1 pid=3 result=22")
    if name == "joined":
        trace.one(r"process: reap parent=1 pid=4 result=23")
    trace.one(r"user: write_byte=0x54")
    trace.require(len(trace.events(r"ata-async: issue ticket=\d+ lba=32 mode=.*")) == 1,
                  "shared-address fixture started duplicate page loads")
    return {"hardware_reads": 1, "joined_waiters": 2 if name == "joined" else 1}


def verify_pressure(trace, *, direct_reclaim=False):
    name = trace.name
    block = rf"swap-in: block ticket=1 pid=1 address={PRESSURE_ADDRESS} slot=0(?: root-version=\d+)? joined=false"
    trace.sectors(1, SWAP_SECTORS)
    committed = trace.events(r"shmem: fault pid=1 .* pages-before=1 pages-after=0")
    reclaim = name == "pressure-reclaim"
    if reclaim:
        trace.one(r"filemap: fault pid=1 address=0x40011000 .* pages-before=1 pages-after=0")
        reuse = (rf"swap-in: reclaim staged ticket=1 address={PRESSURE_ADDRESS}" if direct_reclaim
                 else rf"swap-in: reclaim retry ticket=1 pid=1 address={PRESSURE_ADDRESS} pages=1")
        pin = rf"swap: pin-read slot=0 address={PRESSURE_ADDRESS} generation=(\d+)"
        generation = trace.one(pin)[1]
        trace.ordered(block, pin, r"ata-async: transfer ticket=1 lba=39 words=256",
                      r"page-cache: reclaim frame=0x[0-9a-f]+ offset=0", reuse,
                      rf"swap: in address={PRESSURE_ADDRESS} slot=0 writable=true",
                      rf"swap: unpin-read slot=0 address={PRESSURE_ADDRESS} generation={generation}",
                      r"user: write_byte=0x44")
    elif name == "pressure-anonymous":
        trace.sectors(2, list(range(40, 48)))
        pin = rf"swap: pin-read slot=0 address={PRESSURE_ADDRESS} generation=(\d+)"
        generation = trace.one(pin)[1]
        trace.ordered(rf"vmem: commit pid=1 address={DONOR_ADDRESS} .* pages-before=1 pages-after=0",
                      block, pin, r"ata-async: transfer ticket=1 lba=39 words=256",
                      rf"swap: out address={DONOR_ADDRESS} slot=1 frame=0x[0-9a-f]+ pages=0->1",
                      rf"swap-in: reclaim retry ticket=1 pid=1 address={PRESSURE_ADDRESS} pages=1",
                      rf"swap: in address={PRESSURE_ADDRESS} slot=0 writable=true",
                      rf"swap: unpin-read slot=0 address={PRESSURE_ADDRESS} generation={generation}",
                      r"user: write_byte=0x44",
                      rf"swap-in: block ticket=2 pid=1 address={DONOR_ADDRESS} slot=1(?: root-version=\d+)? joined=false",
                      rf"swap: in address={DONOR_ADDRESS} slot=1 writable=true",
                      r"user: write_byte=0x4f")
        trace.require(not trace.events(r"page-cache: reclaim .*"), "anonymous donor reclaimed an archive page")
    else:
        trace.require(len(committed) == 1, "fixture did not exhaust all frames")
        trace.ordered(block,
                      rf"swap-in: failed ticket=1 pid=1 address={PRESSURE_ADDRESS} slot=0 result=-12",
                      r"process: fault pid=1 vector=14", r"swap: discard slot=0",
                      r"fs: fault cleanup pages=224", r"fs: error initramfs process faulted")
        trace.require(not trace.events(r"swap: in .*") and not trace.events(r"page-cache: reclaim .*"),
                      "failed allocation installed a swap page")
    donor = {"pressure-reclaim": "archive", "pressure-anonymous": "anonymous"}.get(name)
    return {"memory_mib": 3, "available_pages_during_fault": 0, "reclaimed": donor is not None,
            "donor": donor}
