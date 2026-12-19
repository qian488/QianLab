"""Build and verify the QianOS 1.0 Microcomputer full-stack integration in QEMU."""

import os
from pathlib import Path
import re
import stat
import subprocess

import fs_test


HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
USERLAND = HERE / "userland"
TARGET = "x86_64-unknown-none"
SECTOR = 512
DISK_SECTORS = 64

NATIVE_DEMO_SOURCE = """\
fn gcd(a, b) {
  if b == 0 { return a; }
  let q = a / b;
  return gcd(b, a - q * b);
}
fn fib(n) {
  if n <= 1 { return n; }
  return fib(n - 1) + fib(n - 2);
}
let total = gcd(1071, 462) + fib(10);
if total != 76 {
  total = 1 / 0;
}
print(total);
"""

LANTERN_MASKS = [0, 16] + [8] * 7 + [2] * 7 + [8] * 12 + [2] * 6 + [8] * 6
STARFALL_PART1 = [0] + [8] * 6 + [1] * 2 + [16]
STARFALL_PART2 = [0] + [1] * 3 + [8] * 4


def host_binaries():
    host_target = ROOT / "target"
    subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "--manifest-path",
            str(ROOT / "Cargo.toml"),
            "--target-dir",
            str(host_target),
            "-p",
            "qian-cli",
            "-p",
            "qian-raster",
        ],
        cwd=ROOT,
        check=True,
    )
    suffix = ".exe" if os.name == "nt" else ""
    cli = host_target / "debug" / f"qian{suffix}"
    raster = host_target / "debug" / f"qian-raster{suffix}"
    return cli, raster


def build_userland(target_dir):
    user_target = target_dir / "userland"
    env = os.environ.copy()
    env["RUSTFLAGS"] = f"-C link-arg=-T{USERLAND / 'user.ld'} -C relocation-model=static"
    subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "--manifest-path",
            str(USERLAND / "Cargo.toml"),
            "--target",
            TARGET,
            "--target-dir",
            str(user_target),
            "--release",
            "--bins",
        ],
        cwd=USERLAND,
        env=env,
        check=True,
    )
    bins = user_target / TARGET / "release"
    return (bins / "init").read_bytes(), (bins / "vm").read_bytes()


def build_assets(folder, linker, target_dir):
    folder.mkdir(parents=True, exist_ok=True)
    cli, raster = host_binaries()
    init_elf, vm_elf = build_userland(target_dir)

    lantern_qbc = folder / "lantern.qbc"
    starfall_qbc = folder / "starfall.qbc"
    subprocess.run(
        [str(cli), "compile", str(ROOT / "examples" / "lantern.qian"), "-o", str(lantern_qbc)],
        cwd=ROOT,
        check=True,
    )
    subprocess.run(
        [str(cli), "compile", str(ROOT / "examples" / "starfall.qian"), "-o", str(starfall_qbc)],
        cwd=ROOT,
        check=True,
    )

    native_src = folder / "native-demo.qian"
    native_asm = folder / "native-demo.asm"
    native_src.write_text(NATIVE_DEMO_SOURCE, encoding="utf-8")
    vm_out = subprocess.check_output([str(cli), "run", str(native_src)], cwd=ROOT, text=True).strip()
    if vm_out != "76":
        raise RuntimeError(f"native-demo VM output expected 76, got {vm_out!r}")
    subprocess.run(
        [str(cli), "native", str(native_src), "-o", str(native_asm), "--target", "qian-os-elf"],
        cwd=ROOT,
        check=True,
    )
    native_elf = fs_test.link_program(linker, folder, "native-demo", native_asm)

    orbit_vga = folder / "orbit.vga"
    orbit_out = subprocess.check_output(
        [
            str(raster),
            "console-anim",
            str(ROOT / "web" / "playground" / "pixel-orbit.qian"),
            "16",
            str(orbit_vga),
        ],
        cwd=ROOT,
        text=True,
    )
    orbit_hashes = [
        match.group(1)
        for match in re.finditer(r"^console-anim: frame=\d+ hash=([0-9a-f]{8})$", orbit_out, re.MULTILINE)
    ]
    if len(orbit_hashes) != 16:
        raise RuntimeError(f"Expected 16 orbit raster hashes, got {len(orbit_hashes)}")

    cube64_vga = folder / "cube64.vga"
    cube_out = subprocess.check_output(
        [str(raster), "vga64-cube", str(cube64_vga)],
        cwd=ROOT,
        text=True,
    )
    cube_match = re.search(r"^vga64-cube: bytes=4096 hash=([0-9a-f]{8})$", cube_out, re.MULTILINE)
    if not cube_match:
        raise RuntimeError(f"Unexpected vga64-cube output: {cube_out}")

    return {
        "cli": cli,
        "init_elf": init_elf,
        "vm_elf": vm_elf,
        "native_elf": native_elf,
        "lantern_qbc": lantern_qbc,
        "starfall_qbc": starfall_qbc,
        "orbit_vga": orbit_vga,
        "orbit_hashes": orbit_hashes,
        "cube64_vga": cube64_vga,
        "cube64_hash": cube_match.group(1),
    }


def package_archive(path, assets, script_text=None):
    dir_mode = stat.S_IFDIR | 0o755
    exec_mode = stat.S_IFREG | 0o755
    file_mode = stat.S_IFREG | 0o644
    entries = [
        ("bin", dir_mode, b""),
        ("bin/init", exec_mode, assets["init_elf"]),
        ("bin/vm", exec_mode, assets["vm_elf"]),
        ("bin/native-demo", exec_mode, assets["native_elf"]),
        ("games", dir_mode, b""),
        ("games/lantern.qbc", file_mode, assets["lantern_qbc"].read_bytes()),
        ("games/starfall.qbc", file_mode, assets["starfall_qbc"].read_bytes()),
        ("demos", dir_mode, b""),
        ("demos/orbit.vga", file_mode, assets["orbit_vga"].read_bytes()),
        ("demos/cube64.vga", file_mode, assets["cube64_vga"].read_bytes()),
    ]
    if script_text is not None:
        entries.extend([
            ("etc", dir_mode, b""),
            ("etc/computer-script", file_mode, script_text.encode("utf-8")),
        ])
    return fs_test.write_entries(path, entries)


def cli_replay(cli, qbc_path, masks, save_csv=None):
    cmd = [str(cli), "replay", str(qbc_path), ",".join(map(str, masks))]
    if save_csv is not None:
        cmd.extend(["--save", save_csv])
    output = subprocess.check_output(cmd, cwd=ROOT, text=True, encoding="utf-8")
    frames = [line for line in output.splitlines() if line.startswith("console: frame=")]
    saves = [line for line in output.splitlines() if line.startswith("console: save=")]
    return frames, (saves[-1] if saves else None)


def run_boot(boot_image, data_disk, folder, name, qemu_monitor, wait_for, qmp_command=None, screenshot=None):
    with qemu_monitor(
        boot_image,
        folder / f"{name}.log",
        folder / f"{name}.stderr.log",
        data_drive=data_disk,
        persistent_data=True,
    ) as (qmp, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "process: fault ",
                                    "computer: panic", "vm: panic")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, f"waiting for QianOS microcomputer {name}", timeout=45)
        if screenshot is not None and qmp_command is not None:
            qmp_command(qmp, "screendump", {"filename": str(screenshot)})
    return lines


def check_clean_exit(lines, name):
    fs_lines = [line for line in lines if line.startswith("fs: ")]
    if len(fs_lines) != 2:
        raise RuntimeError(f"{name}: unexpected fs trace:\n" + "\n".join(fs_lines))
    boot = re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", fs_lines[0])
    done = re.fullmatch(r"fs: complete status=0 output=none pages=(\d+)", fs_lines[1])
    if not boot or not done or boot[1] != done[1] or int(boot[1]) == 0:
        raise RuntimeError(f"{name}: non-zero exit or page leak:\n" + "\n".join(fs_lines))
    return int(boot[1])


def prepare_interactive(build_image, release, target_dir, linker):
    folder = target_dir / "computer" / ("release" if release else "debug")
    assets = build_assets(folder, linker, target_dir)
    archive = package_archive(folder / "computer.cpio", assets)
    boot_image = folder / "computer-boot.img"
    boot_image.write_bytes(build_image(archive).read_bytes())
    save_disk = target_dir / "computer" / "saves.img"
    save_disk.parent.mkdir(parents=True, exist_ok=True)
    if not save_disk.is_file():
        save_disk.write_bytes(bytes(DISK_SECTORS * SECTOR))
    return boot_image, save_disk


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command=None, console_pixels=None):
    folder = target_dir / "computer-test" / ("release" if release else "debug")
    assets = build_assets(folder, linker, target_dir)

    star1_frames, star1_save = cli_replay(assets["cli"], assets["starfall_qbc"], STARFALL_PART1)
    if not star1_save:
        raise RuntimeError("Star Vault part 1 CLI replay did not emit a save line")
    star1_csv = star1_save.split("=", 1)[1]
    star2_frames, star2_save = cli_replay(
        assets["cli"], assets["starfall_qbc"], STARFALL_PART2, star1_csv
    )
    lantern_frames, _ = cli_replay(assets["cli"], assets["lantern_qbc"], LANTERN_MASKS)

    save_disk = folder / "saves.img"
    save_disk.write_bytes(bytes(DISK_SECTORS * SECTOR))

    # Boot 1: native ELF + Star Vault Part 1 (persists to ATA redo journal) + 3D raster32 & raster64
    script1 = "\n".join([
        "native /bin/native-demo",
        f"vm /games/starfall.qbc 1 {','.join(map(str, STARFALL_PART1))}",
        "raster32 /demos/orbit.vga",
        "raster64 /demos/cube64.vga",
        "quit",
        "",
    ])
    archive1 = package_archive(folder / "boot1.cpio", assets, script1)
    boot1_img = folder / "boot1.img"
    boot1_img.write_bytes(image(archive1).read_bytes())
    lines1 = run_boot(boot1_img, save_disk, folder, "boot1", qemu_monitor, wait_for)
    pages1 = check_clean_exit(lines1, "boot1")

    if "computer: boot gen=0 saved_slots=0" not in lines1:
        raise RuntimeError("boot1 did not start with a clean ATA save store")
    if "computer: native path=/bin/native-demo status=0" not in lines1:
        raise RuntimeError("boot1 did not verify ring-3 qian native ELF execution")
    if "vm: start path=/games/starfall.qbc restored=0" not in lines1:
        raise RuntimeError("boot1 Star Vault did not start fresh")
    if not any(line.startswith("vm: persisted slot=1 gen=") for line in lines1):
        raise RuntimeError("boot1 Star Vault did not commit save to ATA redo journal")
    if not any(line.startswith("ata-redo: replayed generation=") for line in lines1):
        raise RuntimeError("boot1 did not exercise kernel ATA redo journal commit")

    q_star1_frames = [line for line in lines1 if line.startswith("console: frame=")]
    q_star1_saves = [line for line in lines1 if line.startswith("console: save=")]
    if q_star1_frames != star1_frames or q_star1_saves != [star1_save]:
        raise RuntimeError(
            f"boot1 Star Vault ring-3 replay differed from CLI\n"
            f"  CLI save:  {star1_save}\n  QEMU save: {q_star1_saves}"
        )

    q_orbit = [
        match.group(1)
        for line in lines1
        if (match := re.fullmatch(r"computer: raster32 frame=\d+ hash=([0-9a-f]{8})", line))
    ]
    if q_orbit != assets["orbit_hashes"]:
        raise RuntimeError("boot1 raster32 frame hashes differed from qian-raster")
    if f"computer: raster64 hash={assets['cube64_hash']}" not in lines1:
        raise RuntimeError("boot1 raster64 cube hash differed from qian-raster")

    # Boot 2 (cold reboot with same persistent ATA data disk):
    # Recovers redo-journaled save -> resumes Star Vault Part 2 -> plays full 40-frame Lantern -> VGA check
    script2 = "\n".join([
        f"vm /games/starfall.qbc 1 {','.join(map(str, STARFALL_PART2))}",
        f"vm /games/lantern.qbc 0 {','.join(map(str, LANTERN_MASKS))}",
        "quit",
        "",
    ])
    archive2 = package_archive(folder / "boot2.cpio", assets, script2)
    boot2_img = folder / "boot2.img"
    boot2_img.write_bytes(image(archive2).read_bytes())
    screenshot = folder / "lantern-final.ppm"
    lines2 = run_boot(
        boot2_img, save_disk, folder, "boot2", qemu_monitor, wait_for,
        qmp_command=qmp_command, screenshot=screenshot,
    )
    pages2 = check_clean_exit(lines2, "boot2")

    if not any(re.fullmatch(r"computer: boot gen=[1-9]\d* saved_slots=2", line) for line in lines2):
        raise RuntimeError("boot2 did not recover persisted Star Vault save slot across cold reboot")
    if "vm: start path=/games/starfall.qbc restored=1" not in lines2:
        raise RuntimeError("boot2 ring-3 VM did not restore Star Vault save from persistent disk")

    q_frames2 = [line for line in lines2 if line.startswith("console: frame=")]
    expected_frames2 = star2_frames + lantern_frames
    if q_frames2 != expected_frames2:
        raise RuntimeError(
            f"boot2 ring-3 VM frames differed from CLI (got {len(q_frames2)}, expected {len(expected_frames2)})"
        )
    q_saves2 = [line for line in lines2 if line.startswith("console: save=")]
    if q_saves2 != [star2_save]:
        raise RuntimeError(
            f"boot2 Star Vault final save differed from CLI\n  CLI:  {star2_save}\n  QEMU: {q_saves2}"
        )

    if console_pixels is not None and screenshot.is_file():
        digest = 0x811c9dc5
        for color in console_pixels(screenshot):
            digest = ((digest ^ color) * 0x01000193) & 0xffffffff
        expected_final_hash = lantern_frames[-1].rsplit("hash=", 1)[1]
        if f"{digest:08x}" != expected_final_hash:
            raise RuntimeError(
                f"boot2 final VGA screenshot hash {digest:08x} != Lantern frame 40 hash {expected_final_hash}"
            )

    # Boot 3: Interactive launcher mode via PS/2 QMP keys (verify saved badge, launch native ELF via '4', quit via 'q')
    if qmp_command is not None:
        archive3 = package_archive(folder / "boot3-interactive.cpio", assets)
        boot3_img = folder / "boot3-interactive.img"
        boot3_img.write_bytes(image(archive3).read_bytes())
        with qemu_monitor(
            boot3_img,
            folder / "boot3.log",
            folder / "boot3.stderr.log",
            data_drive=save_disk,
            persistent_data=True,
        ) as (qmp, process, logs):
            def fatal_check(data):
                for line in data.splitlines():
                    if line.startswith(("fs: error", "memory: error", "kernel panic:",
                                        "process: fault ", "computer: panic", "vm: panic")):
                        raise RuntimeError(line)
                return data

            wait_for(
                lambda: "=== QianOS 1.0 Microcomputer ===" in fatal_check(logs())
                and "[SAVED]" in logs(),
                process,
                "waiting for interactive QianOS 1.0 launcher menu with persisted save badge",
            )
            qmp_command(qmp, "send-key", {"keys": [{"type": "qcode", "data": "4"}]})
            wait_for(
                lambda: "computer: native path=/bin/native-demo status=0" in fatal_check(logs())
                and logs().count("=== QianOS 1.0 Microcomputer ===") >= 2,
                process,
                "waiting for interactive launch of /bin/native-demo and return to menu",
            )
            qmp_command(qmp, "send-key", {"keys": [{"type": "qcode", "data": "q"}]})
            lines3 = wait_for(
                lambda: fatal_check(logs()).splitlines()
                if "fs: complete " in fatal_check(logs())
                else None,
                process,
                "waiting for clean interactive shutdown",
            )
        pages3 = check_clean_exit(lines3, "boot3-interactive")
        if "computer: shutdown" not in lines3:
            raise RuntimeError("boot3 interactive launcher did not log clean shutdown")
    else:
        pages3 = pages2

    print(
        f"QEMU QianOS 1.0 computer: 3-boot full-stack verified "
        f"(ring-3 native ELF, 16+1 3D raster frames, ring-3 VM Star Vault persistent ATA save + 40-frame Lantern, "
        f"interactive PS/2 launcher, pages={pages1}/{pages2}/{pages3})"
    )
