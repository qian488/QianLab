"""Verify that exec preserves a different thread's outstanding swap-in."""

from hashlib import sha256
import shutil
import stat

import fs_test
import swap_in_scheduling_test as swap_test


def verify(image, folder, qemu_monitor, wait_for, linker, *, run_case):
    name = "concurrent-swap-exec-2cpu"
    source = swap_test.FIXTURES / "swap_in_exec.asm"
    original = fs_test.link_program(linker, folder, name, source)
    replacement = fs_test.link_program(linker, folder, f"{name}-replacement", source, ("REPLACEMENT",))
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    archive = fs_test.write_entries(folder / f"{name}.cpio", [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, original),
        ("bin/replacement", regular | 0o111, replacement),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
        ("etc/swap-in-mode", regular, b"irq-deferred"),
        ("etc/observe-disk-gate", regular, b""),
    ])
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    disk = folder / f"{name}-data.img"
    disk.write_bytes(bytes(64 * swap_test.SECTOR))
    drive = {"driver": "file", "filename": str(disk), "cache": {"no-flush": True}}
    lines = run_case(boot, folder, name, 2, qemu_monitor, wait_for, memory_mib=4,
                     data_drive=drive, persistent_data=True)
    trace = swap_test.Trace(name, "\n".join(lines))
    return {"boot_sha256": sha256(boot.read_bytes()).hexdigest(), "serial": str(folder / f"{name}.log"),
            **verify_trace(trace)}


def verify_trace(trace):
    target = swap_test.ADDRESS
    exec_call = (r"process: exec pid=1 path=/bin/replacement argc=0 old-root=(0x[0-9a-f]+) "
                 r"new-root=(0x[0-9a-f]+) pages-before=\d+ pages-after=\d+")
    exec_event = trace.one(exec_call)
    old_root, new_root = exec_event.groups()
    trace.require(old_root != new_root, "exec did not replace the address-space root")
    old_register = rf"smp-root: register root={old_root} incarnation=(\d+)"
    new_register = rf"smp-root: register root={new_root} incarnation=(\d+)"
    old_incarnation = int(trace.one(old_register)[1])
    new_incarnation = int(trace.one(new_register)[1])
    trace.require(0 < old_incarnation < new_incarnation, "exec did not create a fresh root identity")

    request = rf"swap-in: block ticket=1 pid=2 address={target} slot=0 root-version=(\d+) joined=false"
    version = int(trace.one(request)[1])
    install = rf"smp-transaction: local-update root={old_root} version={version + 1} op=swap-in"
    old_retire = rf"smp-root: retire root={old_root} incarnation={old_incarnation} version={version + 1}"
    new_retire = rf"smp-root: retire root={new_root} incarnation={new_incarnation} version=\d+"
    complete = r"smp-concurrent: complete cpus=2 pages-before=(\d+) pages-after=(\d+)"
    issue = r"ata-async: issue ticket=1 lba=32 mode=deferred"
    irqs = trace.events(r"ata-async: irq ticket=1 status=0x[0-9a-f]+")
    trace.require(irqs and trace.one(issue).start() < irqs[0].start() < exec_event.start(),
                  "exec did not run after the first IRQ while the read was gated")
    trace.one(r"smp-disk: service mode=split")
    trace.ordered(
        old_register,
        rf"swap: out address={target} slot=0 .*",
        rf"thread: create parent=1 pid=2 root={old_root} stack=0x60202000 tls=0x0",
        rf"smp-concurrent: process page-fault cpu=1 pid=2 address={target} error=0x4",
        request,
        rf"swap-in: request id=1 root-version={version} incarnation={old_incarnation} joined=false",
        rf"swap: pin-read slot=0 address={target} generation=1",
        issue,
        exec_call,
        new_register,
        r"user: write_byte=0x4e",
        r"ata-async: release ticket=1",
        r"swap-in: staged ticket=1",
        rf"swap: in address={target} slot=0 writable=true",
        install,
        rf"swap-in: complete ticket=1 pid=2 address={target} slot=0 writable=true",
        rf"swap: unpin-read slot=0 address={target} generation=1",
        r"smp-concurrent: process wake cpu=1 pid=2 reason=swap-in ticket=1",
        r"user: write_byte=0x44",
        r"process: exit pid=2 status=43",
        old_retire,
        r"process: reap parent=1 pid=2 result=43",
        r"user: write_byte=0x56",
        r"process: exit pid=1 status=0",
        new_retire,
        complete,
    )
    trace.sectors(1, swap_test.SWAP_SECTORS)
    trace.require(not trace.events(r"swap-in: (?:cancel|stale|retry|failed) .*|process: (?:exec-reject|fault) .*"),
                  "exec invalidated the retained root's swap-in or a guest check failed")
    trace.require(not trace.events(rf"smp-transaction: local-update root={new_root} version=\d+ op=swap-in"),
                  "the old request modified the replacement root")

    dispatch = r"smp-concurrent: process dispatch cpu=([01]) pid=([12]) seq=\d+ root=(0x[0-9a-f]+)"
    before_exec = {event.groups() for event in trace.events(dispatch) if event.start() < exec_event.start()}
    after_exec = {event.groups() for event in trace.events(dispatch) if event.start() > exec_event.start()}
    trace.require(before_exec == {("0", "1", old_root), ("1", "2", old_root)},
                  "the workload did not start with a shared root on two CPUs")
    trace.require(after_exec == {("0", "1", new_root), ("1", "2", old_root)},
                  "exec or swap completion dispatched a task under the wrong root")
    pages_before, pages_after = map(int, trace.one(complete).groups())
    trace.require(pages_before > 0 and pages_after == pages_before, "physical page baseline changed")
    return {"old_root": old_root, "old_incarnation": old_incarnation, "new_root": new_root,
            "new_incarnation": new_incarnation, "swap_ticket": 1, "swap_installed_pid": 2,
            "free_pages": pages_after}
