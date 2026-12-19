use crate::spin::SpinLock;
use core::alloc::{GlobalAlloc, Layout};
use core::mem::{align_of, size_of};
use core::ptr::null_mut;

// Stage-2 loads the kernel at 0x100000..__bss_end (up to 896 KiB).
// Reserve 128 KiB below 0x9e000 for the BSP stack, and chain both
// low RAM (0x10000..0x7e000, 440 KiB) and extended RAM (__bss_end..0x200000)
// into the kernel heap (> 1 MiB total, all identity-mapped below 2 MiB).
pub(crate) const BSP_STACK_BASE: usize = 0x7e000;
pub(crate) const BSP_STACK_TOP: usize = BSP_STACK_BASE + 128 * 1024;
pub(crate) const STACK_SENTINEL: u64 = 0x5149_414e_5354_414b;
const LOW_HEAP_START: usize = 0x10000;
const LOW_HEAP_SIZE: usize = BSP_STACK_BASE - LOW_HEAP_START;
const HIGH_HEAP_END: usize = 0x200000;

extern "C" {
    static __bss_end: u8;
}

#[repr(C, align(16))]
struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

struct FreeList(*mut FreeBlock);

// The allocator lock guards the shared heap's free list.
unsafe impl Send for FreeList {}
struct KernelAllocator(SpinLock<FreeList>);

#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator(SpinLock::new(FreeList(null_mut())));

pub fn init() {
    unsafe {
        let high_start = ((&raw const __bss_end as usize) + 4095) & !4095;
        let high_block = if high_start + size_of::<FreeBlock>() <= HIGH_HEAP_END {
            let block = high_start as *mut FreeBlock;
            block.write(FreeBlock {
                size: HIGH_HEAP_END - high_start,
                next: null_mut(),
            });
            block
        } else {
            null_mut()
        };
        let low_block = LOW_HEAP_START as *mut FreeBlock;
        low_block.write(FreeBlock {
            size: LOW_HEAP_SIZE,
            next: high_block,
        });
        ALLOCATOR.0.lock().0 = low_block;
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

unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let Some(layout) = block_layout(layout) else {
            return null_mut();
        };
        let mut list = self.0.lock();
        let mut link = &raw mut list.0;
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
        let mut list = self.0.lock();
        let mut previous: *mut FreeBlock = null_mut();
        let mut next = list.0;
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
            list.0 = block;
        } else if previous as usize + (*previous).size == address as usize {
            (*previous).size += free.size;
            (*previous).next = free.next;
        } else {
            block.write(free);
            (*previous).next = block;
        }
    }
}
