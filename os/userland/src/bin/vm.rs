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
    buttons, exit, fnv1a, poll_key, read_all, read_exec_args, serial_write, serial_write_hex32,
    serial_write_i64, serial_write_u64, speaker, ticks, vga_blit, SaveStore, CARTRIDGE_SLOTS,
    CONSOLE_PIXELS, SAVE_SLOTS, SCREEN_WIDTH,
};
use qian_vm::{
    Bytecode, DisplayCommand, Execution, Vm, CONSOLE_INSTRUCTIONS_PER_FRAME, CONSOLE_MAX_CALL_DEPTH,
};

const HEAP_SIZE: usize = 512 * 1024;
const STACK_SIZE: usize = 64 * 1024;
const TICKS_PER_FRAME: u64 = 10;

#[repr(align(16))]
struct UserHeap([u8; HEAP_SIZE]);

#[repr(align(16))]
#[allow(dead_code)]
struct UserStack([u8; STACK_SIZE]);

static mut HEAP_MEMORY: UserHeap = UserHeap([0; HEAP_SIZE]);

struct StaticBuf<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for StaticBuf<N> {}

#[no_mangle]
static mut VM_STACK: UserStack = UserStack([0; STACK_SIZE]);
static QBC_BUF: StaticBuf<{ 32 * 1024 }> = StaticBuf(UnsafeCell::new([0; 32 * 1024]));

#[repr(C, align(16))]
struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

struct UserAllocator(UnsafeCell<*mut FreeBlock>);

// Single-threaded ring-3 process.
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
                let mut next = (*block).next;
                if end < block_end {
                    let suffix = end as *mut FreeBlock;
                    suffix.write(FreeBlock {
                        size: block_end - end,
                        next,
                    });
                    next = suffix;
                }
                if start < aligned {
                    (*block).size = aligned - start;
                    (*block).next = next;
                } else {
                    *link = next;
                }
                return aligned as *mut u8;
            }
            link = &raw mut (*block).next;
        }
        null_mut()
    }

    unsafe fn dealloc(&self, address: *mut u8, layout: Layout) {
        let size = block_layout(layout).expect("allocated layout").size();
        let head = self.0.get();
        let mut previous: *mut FreeBlock = null_mut();
        let mut next = *head;
        while !next.is_null() && (next as usize) < address as usize {
            previous = next;
            next = (*next).next;
        }
        let block = address.cast::<FreeBlock>();
        let mut free = FreeBlock { size, next };
        if !next.is_null() && address as usize + size == next as usize {
            free.size += (*next).size;
            free.next = (*next).next;
        }
        if previous.is_null() {
            block.write(free);
            *head = block;
        } else if previous as usize + (*previous).size == address as usize {
            (*previous).size += free.size;
            (*previous).next = free.next;
        } else {
            block.write(free);
            (*previous).next = block;
        }
    }
}

global_asm!(
    ".section .text.entry,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "    mov rdi, rsp",
    "    lea rsp, [rip + VM_STACK + 65536]",
    "    and rsp, -16",
    "    call vm_main",
    "    ud2",
);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    serial_write("vm: panic\n");
    exit(101);
}

fn parse_slot(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.len() == 1 && bytes[0].is_ascii_digit() {
        let value = (bytes[0] - b'0') as usize;
        (value < CARTRIDGE_SLOTS).then_some(value)
    } else {
        None
    }
}

fn parse_replay_masks(text: &str, out: &mut [u8; 128]) -> Option<usize> {
    let mut count = 0usize;
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() || count >= out.len() {
            return None;
        }
        let mut val: u16 = 0;
        for &b in part.as_bytes() {
            if !b.is_ascii_digit() {
                return None;
            }
            val = val * 10 + u16::from(b - b'0');
        }
        if val > 31 {
            return None;
        }
        out[count] = val as u8;
        count += 1;
    }
    (count > 0).then_some(count)
}

fn log_save_slots(slots: &[i64; SAVE_SLOTS]) {
    serial_write("console: save=");
    for (index, &value) in slots.iter().enumerate() {
        if index != 0 {
            serial_write(",");
        }
        serial_write_i64(value);
    }
    serial_write("\n");
}

#[no_mangle]
extern "C" fn vm_main(initial_rsp: usize) -> ! {
    init_heap();
    let mut args = [""; 8];
    let argc = unsafe { read_exec_args(initial_rsp, &mut args) };
    if argc < 1 {
        serial_write("vm: missing cartridge path\n");
        exit(2);
    }
    let path = args[0];
    let slot_id = if argc >= 2 { parse_slot(args[1]) } else { None };
    let mut replay_buf = [0u8; 128];
    let replay_len = if argc >= 3 && !args[2].is_empty() {
        match parse_replay_masks(args[2], &mut replay_buf) {
            Some(count) => Some(count),
            None => {
                serial_write("vm: invalid replay masks\n");
                exit(2);
            }
        }
    } else {
        None
    };

    let qbc_buf = unsafe { &mut *QBC_BUF.0.get() };
    let Some(qbc_len) = read_all(path, qbc_buf) else {
        serial_write("vm: unable to read cartridge\n");
        exit(3);
    };
    let Ok(bytecode) = Bytecode::decode_bytes(&qbc_buf[..qbc_len]) else {
        serial_write("vm: invalid bytecode\n");
        exit(3);
    };
    let Ok(mut execution) = Execution::start(&bytecode) else {
        serial_write("vm: failed to start execution\n");
        exit(3);
    };

    let (mut store, disk_ok) = SaveStore::load();
    let mut last_saved = [0i64; SAVE_SLOTS];
    let mut restored = false;
    if let Some(slot) = slot_id {
        if store.has_slot(slot) {
            last_saved = store.cartridges[slot];
            execution.set_save_slots(last_saved);
            restored = true;
        }
    }
    serial_write("vm: start path=");
    serial_write(path);
    serial_write(" restored=");
    serial_write(if restored { "1" } else { "0" });
    serial_write("\n");

    let mut vm = Vm {
        max_instructions: usize::MAX,
        max_instructions_per_frame: Some(CONSOLE_INSTRUCTIONS_PER_FRAME),
        max_call_depth: CONSOLE_MAX_CALL_DEPTH,
        capture_render_events: false,
        ..Vm::default()
    };
    vm.set_display_capture(true);
    let mut pixels = [0u8; CONSOLE_PIXELS];
    let mut last_tick: Option<u64> = None;
    let mut frame_idx = 0usize;

    loop {
        let mask = if let Some(total) = replay_len {
            if frame_idx >= total {
                break;
            }
            let m = replay_buf[frame_idx];
            frame_idx += 1;
            m
        } else {
            if let Some(start) = last_tick {
                while ticks().wrapping_sub(start) < TICKS_PER_FRAME {
                    if poll_key() == Some(0x01) {
                        let _ = speaker(0, 0);
                        exit(0);
                    }
                    core::hint::spin_loop();
                }
            }
            if poll_key() == Some(0x01) {
                let _ = speaker(0, 0);
                exit(0);
            }
            last_tick = Some(ticks());
            buttons()
        };
        execution.set_buttons(mask);

        loop {
            let result = match execution.step(&mut vm) {
                Ok(result) => result,
                Err(_) => {
                    let _ = speaker(0, 0);
                    serial_write("vm: runtime error\n");
                    exit(4);
                }
            };
            let mut presented = false;
            for command in vm.drain_display() {
                match command {
                    DisplayCommand::Screen(color) => pixels.fill(color),
                    DisplayCommand::Pixel { x, y, color } => {
                        pixels[usize::from(y) * SCREEN_WIDTH + usize::from(x)] = color;
                    }
                    DisplayCommand::Tone { freq, duration_ms } => {
                        if replay_len.is_none() {
                            let _ = speaker(freq, duration_ms);
                        }
                    }
                    DisplayCommand::Present => presented = true,
                }
            }
            vm.output.clear();
            vm.events.clear();
            if presented {
                if vga_blit(&pixels) < 0 {
                    serial_write("vm: vga_blit failed\n");
                    exit(5);
                }
                if let Some(slot) = slot_id {
                    let current = *execution.save_slots();
                    if current != last_saved {
                        last_saved = current;
                        if disk_ok {
                            if let Ok(gen) = store.commit_slot(slot, &current) {
                                serial_write("vm: persisted slot=");
                                serial_write_u64(slot as u64);
                                serial_write(" gen=");
                                serial_write_u64(gen);
                                serial_write("\n");
                            }
                        }
                    }
                }
                if replay_len.is_some() {
                    let hash = fnv1a(&pixels);
                    serial_write("console: frame=");
                    serial_write_u64(execution.frame() as u64);
                    serial_write(" buttons=");
                    serial_write_u64(u64::from(mask));
                    serial_write(" hash=");
                    serial_write_hex32(hash);
                    serial_write("\n");
                }
                break;
            }
            if result.is_some() {
                if replay_len.is_some() {
                    serial_write("vm: cartridge stopped before replay finished\n");
                    exit(4);
                }
                let _ = speaker(0, 0);
                exit(0);
            }
        }
    }

    let final_slots = execution.save_slots();
    if restored || final_slots.iter().any(|&v| v != 0) {
        log_save_slots(final_slots);
    }
    let _ = speaker(0, 0);
    exit(0);
}
