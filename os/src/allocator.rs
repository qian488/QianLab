use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::mem::{align_of, size_of};
use core::ptr::null_mut;

// QEMU's PC RAM above 1 MiB lies within the boot loader's identity mapping.
const HEAP_START: usize = 0x100000;
const HEAP_SIZE: usize = 0x100000;

#[repr(C, align(16))]
struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

struct KernelAllocator(UnsafeCell<*mut FreeBlock>);

// The boot CPU allocates outside interrupt handlers, which never allocate.
unsafe impl Sync for KernelAllocator {}

#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator(UnsafeCell::new(null_mut()));

pub fn init() {
    unsafe {
        let block = HEAP_START as *mut FreeBlock;
        block.write(FreeBlock {
            size: HEAP_SIZE,
            next: null_mut(),
        });
        ALLOCATOR.0.get().write(block);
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
        let mut previous: *mut FreeBlock = null_mut();
        let mut next = *self.0.get();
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
            *self.0.get() = block;
        } else if previous as usize + (*previous).size == address as usize {
            (*previous).size += free.size;
            (*previous).next = free.next;
        } else {
            block.write(free);
            (*previous).next = block;
        }
    }
}
