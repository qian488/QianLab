#![no_std]
#![no_main]

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::mem::{align_of, size_of};
use core::panic::PanicInfo;
use core::ptr::null_mut;

use qian_os_userland::{
    close, exit, open_flags, read_all, read_exec_args, serial_write, serial_write_i64,
    serial_write_u64, write, O_CREAT, O_TRUNC, O_WRONLY,
};

const HEAP_SIZE: usize = 512 * 1024;
const STACK_SIZE: usize = 64 * 1024;

#[repr(align(16))]
struct UserHeap([u8; HEAP_SIZE]);

#[repr(align(16))]
#[allow(dead_code)]
struct UserStack([u8; STACK_SIZE]);

static mut HEAP_MEMORY: UserHeap = UserHeap([0; HEAP_SIZE]);

struct StaticBuf<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for StaticBuf<N> {}

#[no_mangle]
static mut QIANC_STACK: UserStack = UserStack([0; STACK_SIZE]);
static SRC_BUF: StaticBuf<{ 16 * 1024 }> = StaticBuf(UnsafeCell::new([0; 16 * 1024]));

#[repr(C, align(16))]
struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

struct UserAllocator(UnsafeCell<*mut FreeBlock>);
unsafe impl Sync for UserAllocator {}

#[global_allocator]
static ALLOCATOR: UserAllocator = UserAllocator(UnsafeCell::new(null_mut()));

fn init_heap() {
    unsafe {
        let base = (&raw mut HEAP_MEMORY.0).cast::<u8>() as usize;
        let block = base as *mut FreeBlock;
        block.write(FreeBlock {
            size: HEAP_SIZE,
            next: null_mut(),
        });
        *ALLOCATOR.0.get() = block;
    }
}

fn block_layout(layout: Layout) -> Option<Layout> {
    let size = layout.size().max(size_of::<FreeBlock>());
    let alignment = layout.align().max(align_of::<FreeBlock>());
    Some(
        Layout::from_size_align(size, alignment)
            .ok()?
            .pad_to_align(),
    )
}

unsafe impl GlobalAlloc for UserAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let Some(layout) = block_layout(layout) else {
            return null_mut();
        };
        let mut link = self.0.get();
        while !(*link).is_null() {
            let block = *link;
            let start = block as usize;
            let aligned = (start + layout.align() - 1) & !(layout.align() - 1);
            let end = aligned + layout.size();
            let block_end = start + (*block).size;
            if end <= block_end {
                let prefix = aligned - start;
                let suffix = block_end - end;
                let next = (*block).next;
                if prefix >= size_of::<FreeBlock>() {
                    (*block).size = prefix;
                    link = &raw mut (*block).next;
                } else {
                    *link = next;
                }
                if suffix >= size_of::<FreeBlock>() {
                    let rem = end as *mut FreeBlock;
                    rem.write(FreeBlock { size: suffix, next });
                    *link = rem;
                }
                return aligned as *mut u8;
            }
            link = &raw mut (*block).next;
        }
        null_mut()
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let Some(layout) = block_layout(layout) else {
            return;
        };
        let block = ptr as *mut FreeBlock;
        block.write(FreeBlock {
            size: layout.size(),
            next: *self.0.get(),
        });
        *self.0.get() = block;
    }
}

global_asm!(
    ".section .text.entry,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "    mov rdi, rsp",
    "    lea rsp, [rip + QIANC_STACK + 65536]",
    "    and rsp, -16",
    "    call qianc_main",
    "    ud2",
);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    serial_write("qianc: panic\n");
    exit(105)
}

#[no_mangle]
extern "C" fn qianc_main(initial_rsp: usize) -> ! {
    init_heap();
    let mut args = [""; 8];
    let argc = unsafe { read_exec_args(initial_rsp, &mut args) };
    if argc < 2 {
        serial_write("qianc: usage: qianc <src.qian> <out.qbc>\n");
        exit(2);
    }
    let src_path = args[0];
    let out_path = args[1];

    let src_buf = unsafe { &mut *SRC_BUF.0.get() };
    let Some(src_len) = read_all(src_path, src_buf) else {
        serial_write("qianc: unable to read source\n");
        exit(3);
    };
    let Ok(source) = core::str::from_utf8(&src_buf[..src_len]) else {
        serial_write("qianc: invalid utf-8 source\n");
        exit(3);
    };

    let bytecode = match qian_frontend::compile(source) {
        Ok(bc) => bc,
        Err(err) => {
            serial_write("qianc: compile error: ");
            serial_write(&err.message);
            serial_write("\n");
            exit(4);
        }
    };
    let encoded = bytecode.encode_bytes();

    let fd = open_flags(out_path, O_WRONLY | O_CREAT | O_TRUNC);
    if fd < 0 {
        serial_write("qianc: open out failed=");
        serial_write_i64(fd);
        serial_write("\n");
        exit(6);
    }
    let mut off = 0usize;
    while off < encoded.len() {
        let chunk = (encoded.len() - off).min(2048);
        let wrote = write(fd as u64, &encoded[off..off + chunk]);
        if wrote != chunk as i64 {
            let _ = close(fd as u64);
            serial_write("qianc: write out failed=");
            serial_write_i64(wrote);
            serial_write("\n");
            exit(7);
        }
        off += chunk;
    }
    let closed = close(fd as u64);
    if closed < 0 {
        serial_write("qianc: close out failed=");
        serial_write_i64(closed);
        serial_write("\n");
        exit(8);
    }

    serial_write("qianc: compiled src=");
    serial_write(src_path);
    serial_write(" dst=");
    serial_write(out_path);
    serial_write(" src_bytes=");
    serial_write_u64(src_len as u64);
    serial_write(" qbc_bytes=");
    serial_write_u64(encoded.len() as u64);
    serial_write(" funcs=");
    serial_write_u64(bytecode.functions.len() as u64);
    serial_write("\n");
    exit(0)
}
