"""Link ELF loader fixtures and verify the results on one QEMU boot."""

from pathlib import Path
import re
import struct
import subprocess
import tempfile
from typing import NamedTuple


FIXTURES = Path(__file__).resolve().parent / "tests" / "elf"
PAGE = 4096
GUARD = 0x7FFF_E000
PROGRAM_HEADER = struct.Struct("<II6Q")
REJECTIONS = (
    "ELF segment is outside the file",
    "ELF entry is outside file-backed executable code",
    "ELF segment is writable and executable",
    "ELF load segments overlap a page",
    "ELF segment is outside the user address range",
)


class Segment(NamedTuple):
    header: int
    flags: int
    offset: int
    address: int
    file_size: int
    memory_size: int


def segments(binary):
    start = struct.unpack_from("<Q", binary, 32)[0]
    size, count = struct.unpack_from("<HH", binary, 54)
    if size != PROGRAM_HEADER.size:
        raise RuntimeError(f"Fixture linker emitted an unexpected ELF header size: {size}")
    loads = []
    for header in range(start, start + count * size, size):
        kind, flags, offset, address, _, file_size, memory_size, _ = PROGRAM_HEADER.unpack_from(binary, header)
        if kind == 1:
            loads.append(Segment(header, flags, offset, address, file_size, memory_size))
    if [segment.flags for segment in loads] != [5, 6]:
        raise RuntimeError("Fixture linker must emit one RX and one RW load segment")
    return loads


def link_fixture(linker, directory, name, define=None):
    obj = directory / f"{name}.o"
    output = directory / f"{name}.elf"
    command = ["nasm", "-f", "elf64", "-o", str(obj)]
    if define:
        command.append(f"-D{define}")
    subprocess.run([*command, str(FIXTURES / "program.asm")], check=True)
    subprocess.run([str(linker), "-flavor", "gnu", "-m", "elf_x86_64", "-T",
                    str(FIXTURES / "program.ld"), "-o", str(output), str(obj)], check=True)
    return output.read_bytes()


def build_cases(linker, directory):
    valid = link_fixture(linker, directory, "valid")
    write_rx = link_fixture(linker, directory, "write-rx", "WRITE_RX")
    execute_rw = link_fixture(linker, directory, "execute-rw", "EXECUTE_RW")
    rx, rw = segments(valid)
    entry = struct.unpack_from("<Q", valid, 24)[0]
    if not (rx.address < entry < rx.address + PAGE < rx.address + rx.file_size
            and PAGE < rw.file_size < rw.memory_size):
        raise RuntimeError("Fixture linker did not preserve the intended entry and segment layout")

    truncated = valid[:rw.offset + rw.file_size - 1]

    entry_in_bss = bytearray(valid)
    struct.pack_into("<Q", entry_in_bss, rx.header + 40, rx.file_size + 1)
    struct.pack_into("<Q", entry_in_bss, 24, rx.address + rx.file_size)

    writable_code = bytearray(valid)
    struct.pack_into("<I", writable_code, rx.header + 4, 7)

    # Make the segments disjoint at byte granularity while sharing the last RX page.
    overlapping = bytearray(valid)
    overlap_address = (rx.address + rx.memory_size + 15) & ~15
    overlap_offset = overlap_address % PAGE
    if overlap_offset == 0 or overlap_offset >= rw.file_size:
        raise RuntimeError("Fixture no longer has space for a same-page segment")
    struct.pack_into("<4Q", overlapping, rw.header + 8, rw.offset + overlap_offset,
                     overlap_address, overlap_address, rw.file_size - overlap_offset)

    guard = bytearray(valid)
    struct.pack_into("<QQ", guard, rw.header + 16, GUARD, GUARD)
    # Restrict the RW segment to the guard page so this only tests that reservation.
    struct.pack_into("<QQ", guard, rw.header + 32, 1, 1)

    cases = (valid, truncated, entry_in_bss, writable_code, overlapping, guard,
             write_rx, execute_rw, valid)
    path = directory / "cases.bin"
    with path.open("wb") as bundle:
        for case in cases:
            bundle.write(struct.pack("<I", len(case)))
            bundle.write(case)

    write_entry = struct.unpack_from("<Q", write_rx, 24)[0]
    _, execute_data = segments(execute_rw)
    return path, write_entry, execute_data.address


def verify(image_for_cases, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "elf" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="fixtures-", dir=folder) as temporary:
        bundle, write_address, execute_address = build_cases(linker, Path(temporary))
        image = image_for_cases(bundle)
        with qemu_monitor(image, folder / "serial.log", folder / "qemu.stderr.log") as (_, process, logs):
            def completed():
                lines = logs().split("\n")[:-1]
                for line in lines:
                    if line.startswith(("elf: error", "memory: error", "kernel panic:")):
                        raise RuntimeError(line)
                    if line.startswith("exception:") and not line.startswith("exception: vector=14 "):
                        raise RuntimeError(line)
                return lines if any(line.startswith("elf: complete ") for line in lines) else None

            lines = wait_for(completed, process, "waiting for the QEMU ELF loader experiment")
            verify_trace(lines, write_address, execute_address)
    print("QEMU ELF loader: segment contents, rejected headers, page protections and frame reclamation")


def verify_trace(lines, write_address, execute_address):
    events = [line for line in lines if line.startswith(("elf:", "exception:"))]
    if len(events) != 13:
        raise RuntimeError(f"Unexpected ELF trace:\n" + "\n".join(events))

    allocation = re.fullmatch(r"elf: allocation-failure before=(\d+) after=(\d+) restored=(\d+)", events[0])
    if not allocation or int(allocation[1]) != int(allocation[2]) or int(allocation[1]) >= int(allocation[3]):
        raise RuntimeError(f"Missing allocation failure cleanup: {events[0]}")
    pages = int(allocation[3])

    expected = [f"elf: case=0 exit status=0 output=55 pages={pages}"]
    for index, reason in enumerate(REJECTIONS, 1):
        expected.append(f"elf: case={index} reject reason={reason} pages={pages}")
    if events[1:7] != expected:
        raise RuntimeError("Unexpected ELF success or rejection:\n" + "\n".join(events[1:7]))

    for index, offset, error, address in ((6, 7, 7, write_address), (7, 9, 0x15, execute_address)):
        exception = re.fullmatch(
            rf"exception: vector=14 error={error:#x} rip=(0x[0-9a-f]+) cr2={address:#x}", events[offset])
        if not exception:
            raise RuntimeError(f"Incorrect ELF protection fault: {events[offset]}")
        rip = int(exception[1], 16)
        if (index == 6 and not address <= rip < address + 16) or (index == 7 and rip != address):
            raise RuntimeError(f"ELF protection fault occurred at the wrong instruction: {events[offset]}")
        expected_fault = f"elf: case={index} fault vector=14 error={error:#x} rip={rip:#x} cr2={address:#x} pages={pages}"
        if events[offset + 1] != expected_fault:
            raise RuntimeError(f"ELF protection fault did not recover cleanly: {events[offset + 1]}")

    if events[11:] != [f"elf: case=8 exit status=0 output=55 pages={pages}",
                       f"elf: complete cases=9 pages={pages}"]:
        raise RuntimeError("The ELF loader did not finish a clean run after recovering")
