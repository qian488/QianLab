"""Audit every cross-root IRQ swap-in and futex handoff from a QEMU serial log."""

from collections import deque
from hashlib import sha256
import re
import shutil
import stat
from time import monotonic

import fs_test
from swap_in_scheduling_test import ADDRESS, FIXTURES, SECTOR, SWAP_SECTORS


FULL_ROUNDS = 100_000
SMOKE_ROUNDS = 16
WORKER_PAGE = "0x60008000"
READER_EXIT = "process: exit pid=2 status=71"
INIT_EXIT = "process: exit pid=1 status=0"
TRAILER = re.compile(r"smp-concurrent: complete cpus=2 pages-before=(\d+) pages-after=(\d+)")
FATAL = ("exception:", "kernel panic:", "memory: error", "smp-concurrent: error", "smp-sched: error",
         "process: fault", "swap: discard", "swap-in: cancel", "swap-in: retry", "swap-in: failed",
         "swap-in: stale", "ata-async: timeout", "ata: error")
ROUND_RECORDS = (
    "swap: out ", "swap: in ", "swap-in: block ", "swap-in: request ", "swap-in: staged ", "swap-in: complete ",
    "swap: pin-read ", "swap: unpin-read ", "smp-concurrent: process wake cpu=1 pid=2 reason=swap-in ",
    "ata-async: issue ", "ata-async: irq ", "ata-async: release ", "ata-async: transfer ",
    f"smp-concurrent: process page-fault cpu=1 pid=2 address={ADDRESS} error=0x4",
    f"smp-concurrent: process page-fault cpu=0 pid=1 address={WORKER_PAGE} ",
    f"vmem: commit pid=1 address={WORKER_PAGE} ", "futex: block pid=2 ", "futex: ready pid=2 ",
)
DISPATCH = re.compile(r"smp-concurrent: process dispatch cpu=(\d+) pid=(\d+) seq=\d+ root=(0x[0-9a-f]+)")
REGISTER = re.compile(r"smp-root: register root=(0x[0-9a-f]+) incarnation=([1-9]\d*)")
RETIRE = re.compile(r"smp-root: retire root=(0x[0-9a-f]+) incarnation=([1-9]\d*) version=(\d+)")
WAKE = re.compile(r"futex: wake pid=1 object=(?P<object>\d+) offset=0x0 limit=1 woken=[01]")


def round_steps():
    yield rf"swap: out address={ADDRESS} slot=0 frame=0x[0-9a-f]+ pages=\d+->\d+"
    yield rf"smp-concurrent: process page-fault cpu=1 pid=2 address={ADDRESS} error=0x4"
    yield rf"swap-in: block ticket=(?P<ticket>\d+) pid=2 address={ADDRESS} slot=0 root-version=(?P<version>\d+) joined=false"
    yield r"swap-in: request id=(?P<ticket>\d+) root-version=(?P<version>\d+) incarnation=(?P<incarnation>[1-9]\d*) joined=false"
    yield rf"swap: pin-read slot=0 address={ADDRESS} generation=(?P<generation>[1-9]\d*)"
    for lba in SWAP_SECTORS:
        yield rf"ata-async: issue ticket=(?P<ticket>\d+) lba={lba} mode=deferred"
        yield r"ata-async: irq ticket=(?P<ticket>\d+) status=0x[0-9a-f]+"
        if lba == SWAP_SECTORS[0]:
            yield rf"smp-concurrent: process page-fault cpu=0 pid=1 address={WORKER_PAGE} error=0x4"
            anon = r"seq=(?P<anon_sequence>\d+) cpu=0 pid=1 root=(?P<anon_root>0x[0-9a-f]+)"
            yield rf"smp-anon: prepare {anon} incarnation=[1-9]\d* version=\d+ address={WORKER_PAGE}"
            yield rf"smp-anon: zeroed {anon} address={WORKER_PAGE}"
            yield rf"vmem: commit pid=1 address={WORKER_PAGE} error=0x4 pages-before=\d+ pages-after=\d+"
            yield rf"smp-anon: publish {anon} address={WORKER_PAGE} version=[1-9]\d*"
            yield r"ata-async: release ticket=(?P<ticket>\d+)"
        yield rf"ata-async: transfer ticket=(?P<ticket>\d+) lba={lba} words=256"
    yield r"swap-in: staged ticket=(?P<ticket>\d+)"
    yield rf"swap: in address={ADDRESS} slot=0 writable=true"
    yield r"smp-transaction: local-update root=(?P<reader_root>0x[0-9a-f]+) version=(?P<installed_version>[1-9]\d*) op=swap-in"
    yield rf"swap-in: complete ticket=(?P<ticket>\d+) pid=2 address={ADDRESS} slot=0 writable=true"
    yield rf"swap: unpin-read slot=0 address={ADDRESS} generation=(?P<generation>[1-9]\d*)"
    yield r"smp-concurrent: process wake cpu=1 pid=2 reason=swap-in ticket=(?P<ticket>\d+)"
    yield r"futex: block pid=2 object=(?P<object>\d+) offset=0x0 value=0"
    yield r"futex: ready pid=2 object=(?P<object>\d+) offset=0x0"
    yield r"futex: wake pid=1 object=(?P<object>\d+) offset=0x0 limit=1 woken=1"


STEPS = tuple(map(re.compile, round_steps()))


class Audit:
    def __init__(self, rounds, disk_service="split"):
        self.rounds = rounds
        self.disk_service = disk_service
        self.completed = 0
        self.step = 0
        self.roots = {}
        self.incarnations = {}
        self.retired = []
        self.values = {}
        self.exits = []
        self.reader_reaped = False
        self.awaiting_resume = False
        self.reader_version = None
        self.tail = deque(maxlen=24)
        self.service_mode_seen = False
        self.last_progress = monotonic()

    def require(self, condition, detail):
        if not condition:
            raise RuntimeError(f"swap handoff round {self.completed + 1}: {detail}\n" + "\n".join(self.tail))

    def record(self, line):
        self.tail.append(line)
        self.require(not line.startswith(FATAL), "unexpected error or swap cancellation")
        if line.startswith("smp-disk: service mode="):
            self.require(line == f"smp-disk: service mode={self.disk_service}" and not self.service_mode_seen,
                         f"expected one {self.disk_service} ATA service marker")
            self.service_mode_seen = True
        if line.startswith("smp-root: "):
            self.record_root(line)
        if match := DISPATCH.fullmatch(line):
            cpu, pid, root = match.groups()
            self.require((cpu, pid) in (("0", "1"), ("1", "2")), "task ran on the wrong CPU")
            self.require(root in self.incarnations and root not in self.retired, "task ran without a live root")
            self.require(self.roots.setdefault(pid, root) == root, "task changed its page-table root")
            if pid == "2":
                self.awaiting_resume = False
        if line.startswith("process: exit "):
            self.require(self.completed == self.rounds and line in (READER_EXIT, INIT_EXIT), "early or wrong exit")
            if line == INIT_EXIT:
                self.require(self.reader_reaped, "init exited before reaping the reader")
            self.exits.append(line)
        if line == "process: reap parent=1 pid=2 result=71":
            self.require(self.retired == [self.roots.get("2")] and not self.reader_reaped,
                         "the reader was reaped without retiring its root once")
            self.reader_reaped = True
        if line.startswith("smp-concurrent: complete "):
            return self.finish(line)
        wake = WAKE.fullmatch(line) if line.startswith("futex: wake ") else None
        anonymous = line.startswith("smp-anon: ") and f"address={WORKER_PAGE}" in line
        installed = line.startswith("smp-transaction: local-update ") and line.endswith(" op=swap-in")
        if line.startswith(ROUND_RECORDS) or anonymous or installed or (wake and line.endswith("woken=1")):
            self.record_step(line)
        return None

    def record_root(self, line):
        if registered := REGISTER.fullmatch(line):
            root, incarnation = registered.groups()
            self.require(root not in self.incarnations and incarnation not in self.incarnations.values(),
                         "a page-table root or incarnation was registered twice")
            self.incarnations[root] = incarnation
        elif retirement := RETIRE.fullmatch(line):
            root, incarnation, version = retirement.groups()
            pid = "2" if len(self.retired) == 0 else "1"
            self.require(root == self.roots.get(pid) and incarnation == self.incarnations.get(root)
                         and len(self.exits) == len(self.retired) + 1 and root not in self.retired,
                         "root retirement does not match the preceding task exit")
            if pid == "2":
                self.require(int(version) == self.reader_version, "reader retired at the wrong root version")
            self.retired.append(root)

    def record_step(self, line):
        self.require(self.completed < self.rounds, "received another round after the final handoff")
        pattern = STEPS[self.step]
        match = pattern.fullmatch(line)
        self.require(match is not None, f"expected {pattern.pattern}, got {line}")
        fields = match.groupdict()
        if "ticket" in fields:
            self.require(int(fields.pop("ticket")) == self.completed + 1, "out-of-order or duplicated swap ticket")
        if "generation" in fields:
            self.require(int(fields.pop("generation")) == self.completed + 1,
                         "the slot reservation does not match the swap ticket")
        for key, value in fields.items():
            self.require(self.values.setdefault(key, value) == value, f"inconsistent {key}")
        if "anon_root" in fields:
            self.require(fields["anon_root"] == self.roots.get("1"), "anonymous page used the wrong root")
        if "incarnation" in fields:
            self.require(fields["incarnation"] == self.incarnations.get(self.roots.get("2")),
                         "the swap request used the wrong root incarnation")
        if "version" in fields and self.reader_version is not None:
            self.require(int(fields["version"]) == self.reader_version, "the reader reused a stale root version")
        if "installed_version" in fields:
            self.reader_version = int(fields["installed_version"])
            self.require(fields["reader_root"] == self.roots.get("2")
                         and self.reader_version == int(self.values["version"]) + 1,
                         "swap publication used the wrong root or version")
        if line.startswith("smp-concurrent: process wake cpu=1 pid=2 reason=swap-in "):
            self.awaiting_resume = True
        if line.startswith("futex: block pid=2 "):
            self.require(not self.awaiting_resume, "reader blocked on the futex before dispatch resumed")
        self.step += 1
        self.last_progress = monotonic()
        if self.step == len(STEPS):
            self.completed += 1
            self.step = 0
            self.values.pop("version")
            self.values.pop("installed_version")
            self.values.pop("anon_sequence")

    def finish(self, line):
        match = TRAILER.fullmatch(line)
        self.require(match is not None, "malformed SMP completion")
        before, after = map(int, match.groups())
        self.require(self.service_mode_seen and self.roots.keys() == {"1", "2"}
                     and len(set(self.roots.values())) == 2, "expected two independent roots and ATA service marker")
        self.require(self.completed == self.rounds and self.step == 0, "incomplete request lifecycle")
        self.require(self.exits == [READER_EXIT, INIT_EXIT], "reader and worker did not complete in order")
        self.require(set(self.incarnations) == set(self.roots.values())
                     and self.retired == [self.roots["2"], self.roots["1"]], "unretired or unexpected root")
        self.require(before == after and before > 0, "physical page baseline changed")
        return {"rounds": self.completed, "swap_commits": self.completed, "swap_completions": self.completed,
                "independent_faults_during_ata_wait": self.completed, "futex_handoffs": self.completed,
                "free_pages": after, "occupied_swap_slots_after": 0, "roots": self.roots,
                "retired_root_incarnations": len(self.retired), "slot_pin_pairs": self.completed,
                "disk_service": self.disk_service}


def verify(image, folder, qemu_monitor, wait_for, linker, *, smoke, disk_service=None):
    name = "cross-root-handoff"
    rounds = SMOKE_ROUNDS if smoke else FULL_ROUNDS
    folder.mkdir(parents=True, exist_ok=True)
    guest = fs_test.link_program(linker, folder, name, FIXTURES / "swap_in_handoff.asm", (f"ROUNDS={rounds}",))
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    entries = [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, guest),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
        ("etc/swap-in-mode", regular, b"irq-deferred"),
        ("etc/observe-disk-gate", regular, b""),
    ]
    if disk_service is not None:
        entries.append(("etc/smp-disk-service", regular, disk_service.encode("ascii")))
    archive = fs_test.write_entries(folder / f"{name}.cpio", entries)
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    disk = folder / f"{name}-data.img"
    disk.write_bytes(bytes(64 * SECTOR))
    drive = {"driver": "file", "filename": str(disk), "cache": {"no-flush": True}}
    serial = folder / f"{name}.log"
    audit = Audit(rounds, disk_service or "split")
    with qemu_monitor(boot, serial, folder / f"{name}.stderr.log", cpus=2, threaded_tcg=True,
                      memory_mib=32, data_drive=drive, persistent_data=True) as (_, process, _):
        with serial.open("rb") as stream:
            def poll():
                # Read complete lines once and yield periodically even if the guest keeps writing.
                for _ in range(16_384):
                    position = stream.tell()
                    line = stream.readline()
                    if not line.endswith(b"\n"):
                        stream.seek(position)
                        break
                    if result := audit.record(line.decode("utf-8", errors="replace").rstrip("\r\n")):
                        return result
                audit.require(monotonic() - audit.last_progress < 60, "no handoff progress for 60 seconds")
                return None

            result = wait_for(poll, process, f"auditing {rounds:,} cross-root handoffs", timeout=60 if smoke else 14_400)
    page = rounds.to_bytes(8, "little") * (len(SWAP_SECTORS) * SECTOR // 8)
    expected_disk = bytes(SWAP_SECTORS[0] * SECTOR) + page + bytes((63 - SWAP_SECTORS[-1]) * SECTOR)
    audit.require(disk.read_bytes() == expected_disk, "final persisted swap data differs from the last guest round")
    return {"boot_sha256": sha256(boot.read_bytes()).hexdigest(), "serial": str(serial), **result}
