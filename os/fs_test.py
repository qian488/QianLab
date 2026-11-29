"""Boot an initramfs ELF and verify its file-descriptor checks through QEMU."""

from pathlib import Path
import re
import stat
import subprocess


FIXTURES = Path(__file__).resolve().parent / "tests" / "fs"
MESSAGE = b"1" * 4096 + b"QRSTUVW"
FAILURES = {
    10: "missing file (ENOENT)",
    11: "invalid path pointer (EFAULT)",
    12: "two distinct opens of the same file",
    13: "invalid destination rollback (EFAULT)",
    14: "cross-page read",
    15: "short read",
    16: "EOF",
    17: "closed descriptor (EBADF)",
    18: "independent offsets and close",
    19: "checksum output",
    20: "read-only destination (EFAULT)",
    21: "descriptor table limit (EMFILE)",
    22: "descriptor reuse",
    23: "pathname across two mapped pages",
    24: "pathname crosses into an unmapped page (EFAULT)",
}


def link_program(linker, directory, name, source, defines=()):
    obj = directory / f"{name}.o"
    elf = directory / f"{name}.elf"
    flags = [f"-D{define}" for define in defines]
    subprocess.run(["nasm", "-f", "elf64", *flags, "-o", str(obj), str(source)], check=True)
    subprocess.run([str(linker), "-flavor", "gnu", "-m", "elf_x86_64", "-T",
                    str(FIXTURES / "program.ld"), "-o", str(elf), str(obj)], check=True)
    return elf.read_bytes()


def write_archive(path, executable, message):
    directory_mode = stat.S_IFDIR | 0o755
    entries = [
        ("bin", directory_mode, b""),
        ("bin/init", stat.S_IFREG | 0o755, executable),
        ("etc", directory_mode, b""),
        ("etc/message", stat.S_IFREG | 0o644, message),
    ]
    return write_entries(path, entries)


def write_entries(path, entries):
    archive = bytearray()
    for inode, (entry_path, mode, data) in enumerate([*entries, ("TRAILER!!!", 0, b"")], 1):
        name = entry_path.encode("ascii") + b"\0"
        fields = (inode, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(name), 0)
        archive.extend(("070701" + "".join(f"{field:08x}" for field in fields)).encode("ascii"))
        archive.extend(name)
        archive.extend(b"\0" * (-len(archive) % 4))
        archive.extend(data)
        archive.extend(b"\0" * (-len(archive) % 4))
    path.write_bytes(archive)
    return path


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "fs" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    executable = link_program(linker, folder, "init", FIXTURES / "program.asm")
    for stem, message in (("initramfs", MESSAGE), ("changed", MESSAGE[:-1] + b"X")):
        archive = write_archive(folder / f"{stem}.cpio", executable, message)
        log_name = "serial" if stem == "initramfs" else stem
        verify_archive(image(archive), folder, log_name, sum(message), qemu_monitor, wait_for)


def verify_archive(boot_image, folder, name, checksum, qemu_monitor, wait_for):
    with qemu_monitor(boot_image, folder / f"{name}.log", folder / f"{name}.stderr.log") as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "exception:")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, "waiting for the QEMU initramfs ELF")
    events = [line for line in lines if line.startswith("fs: ")]
    if len(events) != 2:
        raise RuntimeError("Unexpected initramfs trace:\n" + "\n".join(events))
    boot = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", events[0])
    result = re.fullmatch(r"fs: complete status=(\d+) output=(\S+) pages=(\d+)", events[1])
    if not boot or not result:
        raise RuntimeError("Unexpected initramfs trace:\n" + "\n".join(events))
    status, output, pages = result.groups()
    if status != "0":
        detail = FAILURES.get(int(status), "unknown check")
        raise RuntimeError(f"/bin/init failed {detail}: {events[1]}")
    if output != str(checksum) or pages != boot[1] or int(pages) == 0:
        raise RuntimeError("Wrong checksum or unreleased pages:\n" + "\n".join(events))
    print(f"QEMU initramfs: /bin/init verified descriptor I/O and exited with checksum {checksum}")
