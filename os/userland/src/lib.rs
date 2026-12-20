#![no_std]

use core::arch::asm;

pub const SCREEN_WIDTH: usize = 32;
pub const SCREEN_HEIGHT: usize = 20;
pub const CONSOLE_PIXELS: usize = SCREEN_WIDTH * SCREEN_HEIGHT;
pub const RASTER64_PIXELS: usize = 64 * 64;
pub const SAVE_SLOTS: usize = 16;
pub const CARTRIDGE_SLOTS: usize = 4;
pub const SAVE_HOME_LBA: u64 = 16;
pub const SAVE_SECTORS: u64 = 2;
pub const SAVE_BLOCK_BYTES: usize = 1024;
const SAVE_MAGIC: &[u8; 8] = b"QIANSAV1";
const STACK_TOP: usize = 0x8000_0000;

#[inline(always)]
unsafe fn syscall0(num: u64) -> i64 {
    let ret: i64;
    asm!(
        "int 0x80",
        inlateout("rax") num as i64 => ret,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack)
    );
    ret
}

#[inline(always)]
unsafe fn syscall1(num: u64, a1: u64) -> i64 {
    let ret: i64;
    asm!(
        "int 0x80",
        inlateout("rax") num as i64 => ret,
        in("rdi") a1,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack)
    );
    ret
}

#[inline(always)]
unsafe fn syscall2(num: u64, a1: u64, a2: u64) -> i64 {
    let ret: i64;
    asm!(
        "int 0x80",
        inlateout("rax") num as i64 => ret,
        in("rdi") a1,
        in("rsi") a2,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack)
    );
    ret
}

#[inline(always)]
unsafe fn syscall3(num: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let ret: i64;
    asm!(
        "int 0x80",
        inlateout("rax") num as i64 => ret,
        in("rdi") a1,
        in("rsi") a2,
        in("rdx") a3,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack)
    );
    ret
}

#[inline(always)]
unsafe fn syscall4(num: u64, a1: u64, a2: u64, a3: u64, a4: u64) -> i64 {
    let ret: i64;
    asm!(
        "int 0x80",
        inlateout("rax") num as i64 => ret,
        in("rdi") a1,
        in("rsi") a2,
        in("rdx") a3,
        in("r10") a4,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack)
    );
    ret
}

#[inline(always)]
unsafe fn syscall5(num: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let ret: i64;
    asm!(
        "int 0x80",
        inlateout("rax") num as i64 => ret,
        in("rdi") a1,
        in("rsi") a2,
        in("rdx") a3,
        in("r10") a4,
        in("r8") a5,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack)
    );
    ret
}

pub fn exit(status: u64) -> ! {
    unsafe {
        let _ = syscall1(1, status);
        asm!("ud2", options(noreturn));
    }
}

pub fn set_output(value: i64) -> i64 {
    unsafe { syscall1(2, value as u64) }
}

pub const O_WRONLY: u64 = 1;
pub const O_CREAT: u64 = 2;
pub const O_TRUNC: u64 = 4;

pub fn open(path: &str) -> i64 {
    open_flags(path, 0)
}

pub fn open_flags(path: &str, flags: u64) -> i64 {
    unsafe { syscall3(4, path.as_ptr() as u64, path.len() as u64, flags) }
}

pub fn read(fd: u64, buf: &mut [u8]) -> i64 {
    unsafe { syscall3(5, fd, buf.as_mut_ptr() as u64, buf.len() as u64) }
}

pub fn write(fd: u64, buf: &[u8]) -> i64 {
    unsafe { syscall3(10, fd, buf.as_ptr() as u64, buf.len() as u64) }
}

pub fn close(fd: u64) -> i64 {
    unsafe { syscall1(6, fd) }
}

pub fn spawn(path: &str) -> i64 {
    unsafe { syscall2(7, path.as_ptr() as u64, path.len() as u64) }
}

pub fn wait(pid: u64) -> i64 {
    unsafe { syscall1(8, pid) }
}

pub fn fork() -> i64 {
    unsafe { syscall0(15) }
}

pub fn exec(path: &str, args: &[&str]) -> i64 {
    let mut records = [[0u64; 2]; 8];
    let count = args.len().min(8);
    for (rec, arg) in records[..count].iter_mut().zip(args) {
        rec[0] = arg.as_ptr() as u64;
        rec[1] = arg.len() as u64;
    }
    unsafe {
        syscall4(
            12,
            path.as_ptr() as u64,
            path.len() as u64,
            records.as_ptr() as u64,
            count as u64,
        )
    }
}

pub fn read_disk(lba: u64, buf: &mut [u8], sectors: u64) -> i64 {
    unsafe { syscall3(23, lba, buf.as_mut_ptr() as u64, sectors) }
}

pub fn commit_disk(buf: &[u8; SAVE_BLOCK_BYTES]) -> i64 {
    unsafe { syscall1(46, buf.as_ptr() as u64) }
}

pub fn recover_disk() -> i64 {
    unsafe { syscall0(47) }
}

pub fn ticks() -> u64 {
    unsafe { syscall0(39) as u64 }
}

pub fn vga_blit(pixels: &[u8]) -> i64 {
    unsafe { syscall2(48, pixels.as_ptr() as u64, pixels.len() as u64) }
}

pub fn buttons() -> u8 {
    (unsafe { syscall0(49) } & 0x1f) as u8
}

pub fn speaker(freq: u16, duration_ms: u16) -> i64 {
    unsafe { syscall2(50, u64::from(freq), u64::from(duration_ms)) }
}

pub fn mouse_state() -> (u16, u16, u8, u16) {
    let raw = unsafe { syscall0(88) } as u64;
    let x = (raw & 0xffff) as u16;
    let y = ((raw >> 16) & 0xffff) as u16;
    let buttons = ((raw >> 32) & 0xff) as u8;
    let packets = ((raw >> 48) & 0x7fff) as u16;
    (x, y, buttons, packets)
}

pub fn gfx_desktop(scene_ptr: *const u8) -> i64 {
    unsafe { syscall1(89, scene_ptr as u64) }
}

pub fn serial_write(text: &str) {
    let bytes = text.as_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        let chunk = (bytes.len() - offset).min(256);
        let _ = unsafe { syscall2(51, bytes[offset..].as_ptr() as u64, chunk as u64) };
        offset += chunk;
    }
}

pub fn poll_key() -> Option<u8> {
    let code = unsafe { syscall0(52) };
    if code >= 0 {
        Some(code as u8)
    } else {
        None
    }
}

pub fn qfs_mount(format_if_empty: bool) -> i64 {
    unsafe { syscall1(57, u64::from(format_if_empty)) }
}

pub fn qfs_mkdir(path: &str) -> i64 {
    unsafe { syscall2(58, path.as_ptr() as u64, path.len() as u64) }
}

pub fn qfs_write(path: &str, data: &[u8]) -> i64 {
    unsafe {
        syscall4(
            59,
            path.as_ptr() as u64,
            path.len() as u64,
            data.as_ptr() as u64,
            data.len() as u64,
        )
    }
}

pub fn qfs_read(path: &str, out: &mut [u8]) -> i64 {
    unsafe {
        syscall4(
            60,
            path.as_ptr() as u64,
            path.len() as u64,
            out.as_mut_ptr() as u64,
            out.len() as u64,
        )
    }
}

pub fn qfs_unlink(path: &str) -> i64 {
    unsafe { syscall2(61, path.as_ptr() as u64, path.len() as u64) }
}

pub fn qfs_list(path: &str, out: &mut [u8]) -> i64 {
    unsafe {
        syscall4(
            62,
            path.as_ptr() as u64,
            path.len() as u64,
            out.as_mut_ptr() as u64,
            out.len() as u64,
        )
    }
}

pub fn net_info() -> i64 {
    unsafe { syscall0(64) }
}

pub fn net_ping(dst_ip_be: u32, seq: u16) -> i64 {
    unsafe { syscall2(65, u64::from(dst_ip_be), u64::from(seq)) }
}

pub fn net_udp_send(dst_ip_be: u32, src_port: u16, dst_port: u16, payload: &[u8]) -> i64 {
    let ports = (u64::from(src_port) << 16) | u64::from(dst_port);
    unsafe {
        syscall4(
            66,
            u64::from(dst_ip_be),
            ports,
            payload.as_ptr() as u64,
            payload.len() as u64,
        )
    }
}

pub fn net_udp_recv(local_port: u16, out: &mut [u8], timeout_ticks: u64) -> i64 {
    unsafe {
        syscall4(
            67,
            u64::from(local_port),
            out.as_mut_ptr() as u64,
            out.len() as u64,
            timeout_ticks,
        )
    }
}

pub fn net_http_get(dst_ip_be: u32, dst_port: u16, path: &str, out: &mut [u8]) -> i64 {
    let target = (u64::from(dst_ip_be) << 16) | u64::from(dst_port);
    unsafe {
        syscall5(
            68,
            target,
            path.as_ptr() as u64,
            path.len() as u64,
            out.as_mut_ptr() as u64,
            out.len() as u64,
        )
    }
}

pub fn net_tcp_accept(listen_port: u16, out: &mut [u8], timeout_ticks: u64) -> i64 {
    unsafe {
        syscall4(
            69,
            u64::from(listen_port),
            out.as_mut_ptr() as u64,
            out.len() as u64,
            timeout_ticks,
        )
    }
}

pub fn net_tcp_respond(resp: &[u8]) -> i64 {
    unsafe { syscall2(70, resp.as_ptr() as u64, resp.len() as u64) }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PollFd {
    pub fd: i32,
    pub events: u16,
    pub revents: u16,
}

pub const POLLIN: u16 = 1;
pub const POLLHUP: u16 = 0x10;

pub fn poll(fds: &mut [PollFd], timeout_ticks: i64) -> i64 {
    unsafe {
        syscall3(
            20,
            fds.as_mut_ptr() as u64,
            fds.len() as u64,
            timeout_ticks as u64,
        )
    }
}

pub fn sock_listen(port: u16) -> i64 {
    unsafe { syscall1(75, u64::from(port)) }
}

pub fn sock_accept(listen_fd: u64) -> i64 {
    unsafe { syscall1(76, listen_fd) }
}

pub fn net_irq_count() -> u64 {
    unsafe { syscall0(77) as u64 }
}

pub fn sleep_ticks(delta: u64) {
    let start = ticks();
    while ticks().wrapping_sub(start) < delta {
        core::hint::spin_loop();
    }
}

pub fn read_all(path: &str, out: &mut [u8]) -> Option<usize> {
    let fd = open(path);
    if fd < 0 {
        return None;
    }
    let mut total = 0usize;
    while total < out.len() {
        let got = read(fd as u64, &mut out[total..]);
        if got < 0 {
            let _ = close(fd as u64);
            return None;
        }
        if got == 0 {
            break;
        }
        total += got as usize;
    }
    let _ = close(fd as u64);
    Some(total)
}

pub fn fnv1a(bytes: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5_u32;
    for &byte in bytes {
        hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
    }
    hash
}

pub fn serial_write_u64(mut value: u64) {
    let mut buf = [0u8; 20];
    let mut len = 0;
    if value == 0 {
        serial_write("0");
        return;
    }
    while value > 0 {
        buf[len] = b'0' + (value % 10) as u8;
        value /= 10;
        len += 1;
    }
    buf[..len].reverse();
    if let Ok(text) = core::str::from_utf8(&buf[..len]) {
        serial_write(text);
    }
}

pub fn serial_write_i64(value: i64) {
    if value < 0 {
        serial_write("-");
        serial_write_u64(value.unsigned_abs());
    } else {
        serial_write_u64(value as u64);
    }
}

pub fn serial_write_hex32(value: u32) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = [0u8; 8];
    for (index, slot) in buf.iter_mut().enumerate() {
        let shift = (7 - index) * 4;
        *slot = HEX[((value >> shift) & 0xf) as usize];
    }
    if let Ok(text) = core::str::from_utf8(&buf) {
        serial_write(text);
    }
}

/// Decodes `argc` and `argv` slices placed on the bootstrap stack by QianOS `SYS_EXEC`.
///
/// # Safety
/// `initial_rsp` must be the exact `rsp` received at `_start`.
pub unsafe fn read_exec_args(initial_rsp: usize, out: &mut [&str; 8]) -> usize {
    if initial_rsp == 0 || initial_rsp >= STACK_TOP {
        return 0;
    }
    let words = initial_rsp as *const u64;
    let argc = (*words as usize).min(8);
    for (index, slot) in out[..argc].iter_mut().enumerate() {
        let ptr = *words.add(1 + index) as *const u8;
        if ptr.is_null() {
            return index;
        }
        let mut len = 0usize;
        while len < 256 && *ptr.add(len) != 0 {
            len += 1;
        }
        let bytes = core::slice::from_raw_parts(ptr, len);
        *slot = core::str::from_utf8(bytes).unwrap_or("");
    }
    argc
}

/// Crash-safe persistent save store backed by QianOS redo-journaled ATA sectors 16..17.
#[derive(Clone)]
pub struct SaveStore {
    pub generation: u64,
    pub slot_mask: u64,
    pub cartridges: [[i64; SAVE_SLOTS]; CARTRIDGE_SLOTS],
}

impl SaveStore {
    pub const fn empty() -> Self {
        Self {
            generation: 0,
            slot_mask: 0,
            cartridges: [[0; SAVE_SLOTS]; CARTRIDGE_SLOTS],
        }
    }

    pub fn load() -> (Self, bool) {
        let _ = recover_disk();
        let mut raw = [0u8; SAVE_BLOCK_BYTES];
        if read_disk(SAVE_HOME_LBA, &mut raw, SAVE_SECTORS) < 0 {
            return (Self::empty(), false);
        }
        let gen0 = u64::from_le_bytes(raw[0..8].try_into().unwrap());
        let gen1 = u64::from_le_bytes(raw[512..520].try_into().unwrap());
        if gen0 == 0 || gen0 != gen1 || &raw[8..16] != SAVE_MAGIC || &raw[520..528] != SAVE_MAGIC {
            return (Self::empty(), true);
        }
        let mut store = Self::empty();
        store.generation = gen0;
        store.slot_mask = u64::from_le_bytes(raw[16..24].try_into().unwrap());
        for (cart, slots) in store.cartridges.iter_mut().enumerate() {
            let base = if cart < 3 { 32 + cart * 128 } else { 528 };
            for (slot, dst) in slots.iter_mut().enumerate() {
                let off = base + slot * 8;
                *dst = i64::from_le_bytes(raw[off..off + 8].try_into().unwrap());
            }
        }
        (store, true)
    }

    pub fn has_slot(&self, cart: usize) -> bool {
        cart < CARTRIDGE_SLOTS && (self.slot_mask & (1u64 << cart)) != 0
    }

    pub fn commit_slot(&mut self, cart: usize, values: &[i64; SAVE_SLOTS]) -> Result<u64, i64> {
        if cart >= CARTRIDGE_SLOTS {
            return Err(-22);
        }
        self.cartridges[cart] = *values;
        self.slot_mask |= 1u64 << cart;
        self.generation = self.generation.wrapping_add(1).max(1);

        let mut raw = [0u8; SAVE_BLOCK_BYTES];
        raw[0..8].copy_from_slice(&self.generation.to_le_bytes());
        raw[8..16].copy_from_slice(SAVE_MAGIC);
        raw[16..24].copy_from_slice(&self.slot_mask.to_le_bytes());
        raw[512..520].copy_from_slice(&self.generation.to_le_bytes());
        raw[520..528].copy_from_slice(SAVE_MAGIC);
        for (c, slots) in self.cartridges.iter().enumerate() {
            let base = if c < 3 { 32 + c * 128 } else { 528 };
            for (s, value) in slots.iter().enumerate() {
                let off = base + s * 8;
                raw[off..off + 8].copy_from_slice(&value.to_le_bytes());
            }
        }
        let res = commit_disk(&raw);
        if res < 0 {
            Err(res)
        } else {
            Ok(self.generation)
        }
    }
}
