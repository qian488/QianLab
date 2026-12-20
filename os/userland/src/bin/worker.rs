#![no_std]
#![no_main]

use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::panic::PanicInfo;

use qian_os_userland::{
    exit, qfs_read, qfs_write, read_exec_args, serial_write, serial_write_i64, sleep_ticks,
};

const STACK_SIZE: usize = 32 * 1024;

#[repr(align(16))]
#[allow(dead_code)]
struct UserStack([u8; STACK_SIZE]);

#[no_mangle]
static mut WORKER_STACK: UserStack = UserStack([0; STACK_SIZE]);

struct StaticBuf<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for StaticBuf<N> {}

static READ_BUF: StaticBuf<128> = StaticBuf(UnsafeCell::new([0; 128]));

global_asm!(
    ".section .text.entry,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "    mov rdi, rsp",
    "    lea rsp, [rip + WORKER_STACK + 32768]",
    "    and rsp, -16",
    "    call worker_main",
    "    ud2",
);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    serial_write("worker: panic\n");
    exit(103)
}

fn parse_u64(s: &str) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    let mut val = 0u64;
    for &b in s.as_bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    Some(val)
}

fn append_bytes(buf: &mut [u8], pos: &mut usize, src: &[u8]) {
    let take = src.len().min(buf.len() - *pos);
    buf[*pos..*pos + take].copy_from_slice(&src[..take]);
    *pos += take;
}

fn append_u64(buf: &mut [u8], pos: &mut usize, mut value: u64) {
    let mut num = [0u8; 20];
    let mut len = 0usize;
    if value == 0 {
        num[0] = b'0';
        len = 1;
    } else {
        while value > 0 {
            num[len] = b'0' + (value % 10) as u8;
            value /= 10;
            len += 1;
        }
        num[..len].reverse();
    }
    append_bytes(buf, pos, &num[..len]);
}

#[no_mangle]
extern "C" fn worker_main(initial_rsp: usize) -> ! {
    let mut args = [""; 8];
    let argc = unsafe { read_exec_args(initial_rsp, &mut args) };
    let rounds = if argc >= 1 {
        parse_u64(args[0]).unwrap_or(16).clamp(1, 99) as usize
    } else {
        16
    };

    let read_buf = unsafe { &mut *READ_BUF.0.get() };
    read_buf[0] = 0;

    let mut payload = *b"SMP-CPU0-ROUND-00\n";
    let mut checksum = 0u64;

    for round in 1..=rounds {
        payload[15] = b'0' + (round / 10) as u8;
        payload[16] = b'0' + (round % 10) as u8;

        // Short CPU compute work interspersed with off-RUNTIME QianFS writes/reads.
        for i in 0..1024u64 {
            checksum = checksum.wrapping_add(i ^ (round as u64));
        }

        let wrote = qfs_write("/www/live.txt", &payload);
        if wrote != payload.len() as i64 {
            serial_write("worker: qfs_write error=");
            serial_write_i64(wrote);
            serial_write("\n");
            exit(10);
        }

        let got = qfs_read("/www/live.txt", read_buf);
        if got != payload.len() as i64 || read_buf[..payload.len()] != payload {
            serial_write("worker: qfs_read mismatch=");
            serial_write_i64(got);
            serial_write("\n");
            exit(11);
        }

        if round == 1 {
            serial_write("worker: live.txt seeded\n");
        }
        sleep_ticks(2);
    }

    let mut line = [0u8; 96];
    let mut pos = 0usize;
    append_bytes(&mut line, &mut pos, b"worker: complete rounds=");
    append_u64(&mut line, &mut pos, rounds as u64);
    append_bytes(&mut line, &mut pos, b" checksum=");
    append_u64(&mut line, &mut pos, checksum);
    append_bytes(&mut line, &mut pos, b"\n");
    if let Ok(text) = core::str::from_utf8(&line[..pos]) {
        serial_write(text);
    }
    exit(0)
}
