//! Ring-3 In-OS Self-Bootstrapping Native x86-64 Compiler (`/bin/qiancc`).
//!
//! Compiles a `.qian` source file from QianFS directly into a standalone static
//! x86-64 ELF64 executable on QianFS — with ZERO host toolchain, ZERO NASM, and ZERO linker!

#![no_std]
#![no_main]

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicUsize, Ordering};

use qian_os_userland::{
    close, exit, open_flags, read_all, read_exec_args, serial_write, serial_write_i64,
    serial_write_u64, write, O_CREAT, O_TRUNC, O_WRONLY,
};

const STACK_SIZE: usize = 64 * 1024;
const HEAP_SIZE: usize = 512 * 1024;
const MAX_SOURCE_BYTES: usize = 16 * 1024;

#[repr(align(16))]
#[allow(dead_code)]
struct UserStack([u8; STACK_SIZE]);

#[no_mangle]
static mut QIANCC_STACK: UserStack = UserStack([0; STACK_SIZE]);

#[repr(align(16))]
struct BumpHeap {
    storage: UnsafeCell<[u8; HEAP_SIZE]>,
    next: AtomicUsize,
}
unsafe impl Sync for BumpHeap {}

#[global_allocator]
static ALLOCATOR: BumpHeap = BumpHeap {
    storage: UnsafeCell::new([0; HEAP_SIZE]),
    next: AtomicUsize::new(0),
};

unsafe impl GlobalAlloc for BumpHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let align = layout.align().max(8);
        let size = layout.size();
        let mut current = self.next.load(Ordering::Relaxed);
        loop {
            let aligned = (current + align - 1) & !(align - 1);
            let Some(end) = aligned.checked_add(size) else {
                return core::ptr::null_mut();
            };
            if end > HEAP_SIZE {
                return core::ptr::null_mut();
            }
            match self
                .next
                .compare_exchange_weak(current, end, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => return self.storage.get().cast::<u8>().add(aligned),
                Err(actual) => current = actual,
            }
        }
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

struct StaticBuf<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for StaticBuf<N> {}

static SRC_BUF: StaticBuf<MAX_SOURCE_BYTES> = StaticBuf(UnsafeCell::new([0; MAX_SOURCE_BYTES]));

global_asm!(
    ".section .text.entry,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "    mov rdi, rsp",
    "    lea rsp, [rip + QIANCC_STACK + 65536]",
    "    and rsp, -16",
    "    call qiancc_main",
    "    ud2",
);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    serial_write("qiancc: panic\n");
    exit(106)
}

#[no_mangle]
extern "C" fn qiancc_main(initial_rsp: usize) -> ! {
    let mut args = [""; 8];
    let argc = unsafe { read_exec_args(initial_rsp, &mut args) };
    if argc < 2 {
        serial_write("qiancc: usage: /bin/qiancc <src.qian> <out.elf>\n");
        exit(2);
    }
    let src_path = args[0];
    let dst_path = args[1];

    let src_buf = unsafe { &mut *SRC_BUF.0.get() };
    let Some(src_len) = read_all(src_path, src_buf) else {
        serial_write("qiancc: failed to read source\n");
        exit(3);
    };
    let Ok(source) = core::str::from_utf8(&src_buf[..src_len]) else {
        serial_write("qiancc: source is not valid UTF-8\n");
        exit(4);
    };

    let program = match qian_frontend::compile(source) {
        Ok(p) => p,
        Err(err) => {
            serial_write("qiancc: frontend error: ");
            serial_write(&err.message);
            serial_write("\n");
            exit(5);
        }
    };

    let (elf_bytes, stats) = match qian_codegen::compile_program_to_elf64(&program) {
        Ok(ok) => ok,
        Err(msg) => {
            serial_write("qiancc: codegen error: ");
            serial_write(&msg);
            serial_write("\n");
            exit(6);
        }
    };

    let fd = open_flags(dst_path, O_WRONLY | O_CREAT | O_TRUNC);
    if fd < 0 {
        serial_write("qiancc: open output failed=");
        serial_write_i64(fd);
        serial_write("\n");
        exit(7);
    }
    let mut off = 0usize;
    while off < elf_bytes.len() {
        let chunk = (elf_bytes.len() - off).min(2048);
        let wrote = write(fd as u64, &elf_bytes[off..off + chunk]);
        if wrote != chunk as i64 {
            let _ = close(fd as u64);
            serial_write("qiancc: write failed=");
            serial_write_i64(wrote);
            serial_write("\n");
            exit(8);
        }
        off += chunk;
    }
    let closed = close(fd as u64);
    if closed < 0 {
        serial_write("qiancc: close failed=");
        serial_write_i64(closed);
        serial_write("\n");
        exit(9);
    }

    serial_write("qiancc: native-elf src=");
    serial_write(src_path);
    serial_write(" dst=");
    serial_write(dst_path);
    serial_write(" folded=");
    serial_write_u64(stats.folded_ops as u64);
    serial_write(" regs=");
    serial_write_u64(stats.regs_allocated as u64);
    serial_write(" text=");
    serial_write_u64(stats.text_bytes as u64);
    serial_write(" elf=");
    serial_write_u64(stats.elf_bytes as u64);
    serial_write("\n");
    exit(0)
}
