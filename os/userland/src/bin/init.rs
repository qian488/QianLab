#![no_std]
#![no_main]

use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::panic::PanicInfo;

use qian_os_userland::{
    exec, exit, fnv1a, fork, poll_key, read_all, serial_write, serial_write_hex32,
    serial_write_i64, serial_write_u64, sleep_ticks, spawn, speaker, vga_blit, wait, SaveStore,
    CONSOLE_PIXELS, RASTER64_PIXELS, SCREEN_WIDTH,
};

#[repr(align(16))]
#[allow(dead_code)]
struct AlignedStack([u8; 16 * 1024]);

struct StaticBuf<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for StaticBuf<N> {}

#[no_mangle]
static mut INIT_STACK: AlignedStack = AlignedStack([0; 16 * 1024]);
static SCRIPT_BUF: StaticBuf<4096> = StaticBuf(UnsafeCell::new([0; 4096]));
static DEMO_BUF: StaticBuf<{ 16 * 1024 }> = StaticBuf(UnsafeCell::new([0; 16 * 1024]));

global_asm!(
    ".section .text.entry,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "    lea rsp, [rip + INIT_STACK + 16384]",
    "    and rsp, -16",
    "    call init_main",
    "    ud2",
);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    serial_write("computer: panic in /bin/init\n");
    exit(101);
}

fn draw_box(pixels: &mut [u8; CONSOLE_PIXELS], x: usize, y: usize, w: usize, h: usize, color: u8) {
    for dy in 0..h {
        let py = y + dy;
        if py >= 20 {
            continue;
        }
        for dx in 0..w {
            let px = x + dx;
            if px < SCREEN_WIDTH {
                pixels[py * SCREEN_WIDTH + px] = color;
            }
        }
    }
}

fn draw_launcher(selected: usize, save_store: &SaveStore, disk_ok: bool) {
    let mut pixels = [0u8; CONSOLE_PIXELS];
    // Deep blue desktop background & top header bar.
    draw_box(&mut pixels, 0, 0, 32, 20, 1);
    draw_box(&mut pixels, 0, 0, 32, 3, 9);
    // "Q" emblem at top-left.
    draw_box(&mut pixels, 1, 0, 3, 3, 14);
    pixels[SCREEN_WIDTH + 2] = 1;
    pixels[2 * SCREEN_WIDTH + 3] = 15;
    // Disk indicator LED at top-right (green when ATA persistent disk is online).
    draw_box(&mut pixels, 29, 1, 2, 1, if disk_ok { 10 } else { 8 });

    // Four app tiles:
    // 0: Lantern (gold lantern)
    // 1: Star Vault (cyan starship + green saved badge when slot 1 has saved data)
    // 2: 3D Raster (magenta/cyan cube)
    // 3: Native ELF (lime CPU core)
    let tile_colors: [(u8, u8); 4] = [(6, 14), (3, 11), (5, 13), (2, 10)];
    for (index, &(body, accent)) in tile_colors.iter().enumerate() {
        let tx = 2 + index * 7;
        let ty = 6;
        let border = if index == selected { 15 } else { 8 };
        draw_box(&mut pixels, tx, ty, 6, 8, border);
        draw_box(&mut pixels, tx + 1, ty + 1, 4, 6, body);
        draw_box(&mut pixels, tx + 2, ty + 2, 2, 4, accent);
        if index == 1 && save_store.has_slot(1) {
            // Persistent save LED badge on Star Vault card.
            draw_box(&mut pixels, tx + 4, ty + 6, 2, 2, 10);
        }
    }

    // Bottom status bar.
    draw_box(&mut pixels, 0, 17, 32, 3, 0);
    draw_box(&mut pixels, 2 + selected * 7, 18, 6, 1, 14);
    let _ = vga_blit(&pixels);
}

fn run_vm(cart_path: &str, slot: &str, replay_masks: Option<&str>) -> i64 {
    let pid = fork();
    if pid < 0 {
        serial_write("computer: fork failed\n");
        return pid;
    }
    if pid == 0 {
        let res = match replay_masks {
            Some(masks) => exec("/bin/vm", &[cart_path, slot, masks]),
            None => exec("/bin/vm", &[cart_path, slot]),
        };
        serial_write("computer: exec /bin/vm failed status=");
        serial_write_i64(res);
        serial_write("\n");
        exit(127);
    }
    wait(pid as u64)
}

fn run_native(path: &str) -> i64 {
    let pid = spawn(path);
    if pid < 0 {
        serial_write("computer: spawn failed for ");
        serial_write(path);
        serial_write("\n");
        return pid;
    }
    let status = wait(pid as u64);
    serial_write("computer: native path=");
    serial_write(path);
    serial_write(" status=");
    serial_write_i64(status);
    serial_write("\n");
    status
}

fn run_raster32(path: &str, interactive: bool) -> i64 {
    let buf = unsafe { &mut *DEMO_BUF.0.get() };
    let Some(size) = read_all(path, buf) else {
        serial_write("computer: missing raster32 asset\n");
        return -2;
    };
    let frames = size / CONSOLE_PIXELS;
    if frames == 0 {
        return -22;
    }
    for i in 0..frames {
        let frame = &buf[i * CONSOLE_PIXELS..(i + 1) * CONSOLE_PIXELS];
        if vga_blit(frame) < 0 {
            return -5;
        }
        let hash = fnv1a(frame);
        serial_write("computer: raster32 frame=");
        serial_write_u64((i + 1) as u64);
        serial_write(" hash=");
        serial_write_hex32(hash);
        serial_write("\n");
        if interactive {
            let _ = speaker(330 + (i as u16) * 20, 20);
            sleep_ticks(8);
            if poll_key() == Some(0x01) {
                break;
            }
        }
    }
    0
}

fn run_raster64(path: &str, interactive: bool) -> i64 {
    let buf = unsafe { &mut *DEMO_BUF.0.get() };
    let Some(size) = read_all(path, buf) else {
        serial_write("computer: missing raster64 asset\n");
        return -2;
    };
    if size < RASTER64_PIXELS {
        return -22;
    }
    let frame = &buf[..RASTER64_PIXELS];
    if vga_blit(frame) < 0 {
        return -5;
    }
    let hash = fnv1a(frame);
    serial_write("computer: raster64 hash=");
    serial_write_hex32(hash);
    serial_write("\n");
    if interactive {
        let _ = speaker(523, 60);
        for _ in 0..20 {
            sleep_ticks(10);
            if poll_key().is_some() {
                break;
            }
        }
    }
    0
}

fn split_whitespace_4(line: &str) -> (&str, &str, &str, &str) {
    let mut parts = [""; 4];
    let mut count = 0;
    for token in line.split(' ') {
        let token = token.trim();
        if !token.is_empty() && count < 4 {
            parts[count] = token;
            count += 1;
        }
    }
    (parts[0], parts[1], parts[2], parts[3])
}

fn run_script(script: &str) -> u64 {
    for raw_line in script.split('\n') {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (cmd, a1, a2, a3) = split_whitespace_4(line);
        let status = match cmd {
            "native" => run_native(a1),
            "vm" => {
                let masks = if a3.is_empty() { None } else { Some(a3) };
                run_vm(a1, a2, masks)
            }
            "raster32" => run_raster32(a1, false),
            "raster64" => run_raster64(a1, false),
            "quit" => {
                let _ = speaker(0, 0);
                serial_write("computer: script complete\n");
                return 0;
            }
            _ => {
                serial_write("computer: unknown script command\n");
                return 2;
            }
        };
        if status != 0 {
            serial_write("computer: step failed status=");
            serial_write_i64(status);
            serial_write("\n");
            return 1;
        }
    }
    let _ = speaker(0, 0);
    serial_write("computer: script complete\n");
    0
}

fn print_menu(store: &SaveStore, disk_ok: bool) {
    serial_write("\n=== QianOS 1.0 Microcomputer ===\n");
    serial_write("Disk: ");
    if disk_ok {
        serial_write("ATA redo-journal online (gen=");
        serial_write_u64(store.generation);
        serial_write(")\n");
    } else {
        serial_write("read-only (no data drive)\n");
    }
    serial_write("[1] Lantern (Qian VM Cartridge)\n");
    serial_write("[2] Star Vault (Qian VM + Persistent Save");
    if store.has_slot(1) {
        serial_write(" [SAVED]");
    }
    serial_write(")\n");
    serial_write("[3] 3D Software Rasterizer (qian-raster VGA16)\n");
    serial_write("[4] Native Recursion Demo (qian native ELF64)\n");
    serial_write("[Q] Shutdown  |  Arrows + Space to select, ESC returns to menu\n");
}

#[no_mangle]
extern "C" fn init_main() -> ! {
    let (mut store, disk_ok) = SaveStore::load();
    serial_write("computer: boot gen=");
    serial_write_u64(store.generation);
    serial_write(" saved_slots=");
    serial_write_u64(store.slot_mask);
    serial_write("\n");
    draw_launcher(0, &store, disk_ok);

    let script_buf = unsafe { &mut *SCRIPT_BUF.0.get() };
    if let Some(len) = read_all("/etc/computer-script", script_buf) {
        if let Ok(script) = core::str::from_utf8(&script_buf[..len]) {
            let code = run_script(script);
            exit(code);
        }
        exit(2);
    }

    // Interactive QianOS 1.0 Microcomputer Launcher
    let _ = speaker(523, 60);
    sleep_ticks(7);
    let _ = speaker(659, 80);
    print_menu(&store, disk_ok);
    let mut selected: usize = 0;

    loop {
        if let Some(code) = poll_key() {
            let mut launch: Option<usize> = None;
            match code {
                0x02 => {
                    selected = 0;
                    launch = Some(0);
                }
                0x03 => {
                    selected = 1;
                    launch = Some(1);
                }
                0x04 => {
                    selected = 2;
                    launch = Some(2);
                }
                0x05 => {
                    selected = 3;
                    launch = Some(3);
                }
                0x4b | 0x1e => {
                    selected = if selected == 0 { 3 } else { selected - 1 };
                    let _ = speaker(440, 25);
                    draw_launcher(selected, &store, disk_ok);
                }
                0x4d | 0x20 => {
                    selected = (selected + 1) % 4;
                    let _ = speaker(440, 25);
                    draw_launcher(selected, &store, disk_ok);
                }
                0x39 | 0x1c => {
                    launch = Some(selected);
                }
                0x10 => {
                    let _ = speaker(0, 0);
                    serial_write("computer: shutdown\n");
                    exit(0);
                }
                _ => {}
            }
            if let Some(choice) = launch {
                let _ = speaker(784, 50);
                match choice {
                    0 => {
                        let _ = run_vm("/games/lantern.qbc", "0", None);
                    }
                    1 => {
                        let _ = run_vm("/games/starfall.qbc", "1", None);
                    }
                    2 => {
                        let _ = run_raster32("/demos/orbit.vga", true);
                        let _ = run_raster64("/demos/cube64.vga", true);
                    }
                    3 => {
                        let _ = run_native("/bin/native-demo");
                        sleep_ticks(20);
                    }
                    _ => {}
                }
                let (reloaded, _) = SaveStore::load();
                store = reloaded;
                draw_launcher(selected, &store, disk_ok);
                print_menu(&store, disk_ok);
            }
        }
        sleep_ticks(2);
    }
}
