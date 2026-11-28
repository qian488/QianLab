use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::fmt::Write;

use qian_vm::{Bytecode, Vm};

use crate::Serial;

const HEAP_SIZE: usize = 64 * 1024;
const DEMO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/demo.qbc"));

#[repr(align(4096))]
struct Heap([u8; HEAP_SIZE]);

static mut HEAP: Heap = Heap([0; HEAP_SIZE]);

// The demo is run once at boot. Memory stays reserved until the machine resets.
struct BootAllocator {
    next: UnsafeCell<usize>,
}

// Only the single boot CPU allocates, and interrupt handlers never allocate.
unsafe impl Sync for BootAllocator {}

unsafe impl GlobalAlloc for BootAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let base = unsafe { (&raw mut HEAP.0).cast::<u8>() };
        let next = unsafe { &mut *self.next.get() };
        let padding = (base as usize + *next).wrapping_neg() & (layout.align() - 1);
        let start = *next + padding;
        let Some(end) = start
            .checked_add(layout.size())
            .filter(|end| *end <= HEAP_SIZE)
        else {
            return core::ptr::null_mut();
        };
        *next = end;
        unsafe { base.add(start) }
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOCATOR: BootAllocator = BootAllocator {
    next: UnsafeCell::new(0),
};

pub fn run() {
    let bytecode = Bytecode::decode_bytes(DEMO).expect("decode embedded Qian bytecode");
    let mut vm = Vm {
        max_instructions: 2048,
        max_call_depth: 32,
        ..Vm::default()
    };
    vm.run(&bytecode).expect("run embedded Qian bytecode");
    for line in &vm.output {
        writeln!(Serial, "qian-vm: result {line}").ok();
    }
}
