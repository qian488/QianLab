//! Order 0..=8 Binary Buddy Physical Page Allocator and Fixed-Size Slab Object Cache.
//!
//! Designed both as a standalone host-testable allocator (`rustc --edition=2021 --test os/src/buddy.rs`)
//! and as an in-kernel multi-order allocator exercised over real physical frames in `buddy-slab-test`.

#![cfg_attr(not(test), allow(dead_code))]

#[cfg(not(test))]
use crate::Serial;
#[cfg(not(test))]
use core::fmt::Write;

pub(crate) const PAGE_SIZE: usize = 4096;
pub(crate) const MAX_ORDER: usize = 8; // 2^8 = 256 pages = 1 MiB
pub(crate) const TOTAL_PAGES: usize = 1 << MAX_ORDER;

/// Binary buddy allocator managing `2^MAX_ORDER` (256) contiguous 4 KiB pages.
///
/// Tracks free blocks per order via intrusive index arrays (no dynamic heap needed),
/// supporting O(MAX_ORDER) split on allocation and exact XOR-buddy coalescing on free.
pub(crate) struct BuddyAllocator {
    base_phys: u64,
    /// Per-order free list stored as compact page-index stacks (indices in `0..TOTAL_PAGES`).
    free_lists: [[u16; TOTAL_PAGES]; MAX_ORDER + 1],
    free_lens: [usize; MAX_ORDER + 1],
    /// Allocation state of each base page index: `0xff` = free/part of higher block,
    /// otherwise the allocated order (`0..=MAX_ORDER`).
    allocated_order: [u8; TOTAL_PAGES],
    pub(crate) splits: usize,
    pub(crate) coalesces: usize,
    pub(crate) free_pages: usize,
}

impl BuddyAllocator {
    pub(crate) fn new(base_phys: u64) -> Self {
        let mut alloc = Self {
            base_phys,
            free_lists: [[0; TOTAL_PAGES]; MAX_ORDER + 1],
            free_lens: [0; MAX_ORDER + 1],
            allocated_order: [0xff; TOTAL_PAGES],
            splits: 0,
            coalesces: 0,
            free_pages: TOTAL_PAGES,
        };
        alloc.push(MAX_ORDER, 0);
        alloc
    }

    fn push(&mut self, order: usize, idx: u16) {
        let len = self.free_lens[order];
        self.free_lists[order][len] = idx;
        self.free_lens[order] = len + 1;
    }

    fn pop(&mut self, order: usize) -> Option<u16> {
        let len = self.free_lens[order];
        if len == 0 {
            return None;
        }
        self.free_lens[order] = len - 1;
        Some(self.free_lists[order][len - 1])
    }

    fn remove(&mut self, order: usize, target: u16) -> bool {
        let len = self.free_lens[order];
        for i in 0..len {
            if self.free_lists[order][i] == target {
                self.free_lists[order][i] = self.free_lists[order][len - 1];
                self.free_lens[order] = len - 1;
                return true;
            }
        }
        false
    }

    pub(crate) fn free_counts(&self) -> [usize; MAX_ORDER + 1] {
        self.free_lens
    }

    /// Allocate `2^order` contiguous 4 KiB pages, splitting larger blocks as needed.
    /// Allocate `2^order` contiguous physical pages aligned to `2^order * 4096` for DMA / kernel buffers.
    pub(crate) fn alloc_contiguous(&mut self, order: usize) -> Option<(u64, usize)> {
        let phys = self.alloc(order)?;
        Some((phys, (1usize << order) * PAGE_SIZE))
    }

    /// Free a previously allocated contiguous DMA block back into the buddy allocator.
    pub(crate) fn free_contiguous(&mut self, phys: u64, order: usize) -> Result<(), &'static str> {
        self.free(phys, order)
    }

    pub(crate) fn alloc(&mut self, order: usize) -> Option<u64> {
        if order > MAX_ORDER {
            return None;
        }
        let found = self
            .free_lens
            .iter()
            .enumerate()
            .skip(order)
            .find_map(|(o, &len)| (len > 0).then_some(o));
        let mut cur_order = found?;
        let idx = self.pop(cur_order)?;
        while cur_order > order {
            cur_order -= 1;
            let right = idx + (1u16 << cur_order);
            self.push(cur_order, right);
            self.splits += 1;
            #[cfg(not(test))]
            writeln!(
                Serial,
                "buddy: split order={}->{} left={:#x} right={:#x}",
                cur_order + 1,
                cur_order,
                self.base_phys + u64::from(idx) * PAGE_SIZE as u64,
                self.base_phys + u64::from(right) * PAGE_SIZE as u64,
            )
            .ok();
        }
        self.allocated_order[idx as usize] = order as u8;
        self.free_pages -= 1 << order;
        let phys = self.base_phys + u64::from(idx) * PAGE_SIZE as u64;
        #[cfg(not(test))]
        writeln!(
            Serial,
            "buddy: alloc order={order} pages={} addr={phys:#x} free_pages={}",
            1usize << order,
            self.free_pages
        )
        .ok();
        Some(phys)
    }

    /// Free a previously allocated block and recursively coalesce with its XOR buddy.
    pub(crate) fn free(&mut self, phys: u64, order: usize) -> Result<(), &'static str> {
        if order > MAX_ORDER || phys < self.base_phys {
            return Err("invalid buddy free address or order");
        }
        let offset = phys - self.base_phys;
        if !offset.is_multiple_of(PAGE_SIZE as u64) {
            return Err("unaligned buddy free address");
        }
        let mut idx = (offset / PAGE_SIZE as u64) as usize;
        if idx >= TOTAL_PAGES || !idx.is_multiple_of(1 << order) {
            return Err("buddy free index out of bounds or misaligned");
        }
        if self.allocated_order[idx] != order as u8 {
            return Err("double free or order mismatch");
        }
        self.allocated_order[idx] = 0xff;
        self.free_pages += 1 << order;
        #[cfg(not(test))]
        writeln!(
            Serial,
            "buddy: free order={order} pages={} addr={phys:#x} free_pages={}",
            1usize << order,
            self.free_pages
        )
        .ok();

        let mut cur_order = order;
        let mut cur_idx = idx as u16;
        while cur_order < MAX_ORDER {
            let buddy = cur_idx ^ (1u16 << cur_order);
            if !self.remove(cur_order, buddy) {
                break;
            }
            cur_idx = cur_idx.min(buddy);
            cur_order += 1;
            self.coalesces += 1;
            #[cfg(not(test))]
            writeln!(
                Serial,
                "buddy: coalesce order={}->{} base={:#x}",
                cur_order - 1,
                cur_order,
                self.base_phys + u64::from(cur_idx) * PAGE_SIZE as u64,
            )
            .ok();
        }
        idx = cur_idx as usize;
        self.push(cur_order, idx as u16);
        Ok(())
    }
}

const MAX_SLABS: usize = 8;

#[derive(Clone, Copy)]
struct SlabPage {
    phys: u64,
    used_mask: u64,
}

/// Fixed-size object slab cache backed by order-0 pages from `BuddyAllocator`.
///
/// Supports object sizes `>= 64` bytes (up to 64 objects per 4 KiB slab page tracked
/// in an O(1) 64-bit bitmap) and automatically returns completely empty slabs to Buddy.
pub(crate) struct SlabCache {
    obj_size: usize,
    objs_per_slab: usize,
    slabs: [Option<SlabPage>; MAX_SLABS],
    pub(crate) active_objects: usize,
    pub(crate) slabs_allocated: usize,
    pub(crate) slabs_reclaimed: usize,
}

impl SlabCache {
    pub(crate) const fn new(obj_size: usize) -> Self {
        let clamped = if obj_size < 64 { 64 } else { obj_size };
        let cap = PAGE_SIZE / clamped;
        let objs_per_slab = if cap > 64 { 64 } else { cap };
        Self {
            obj_size: clamped,
            objs_per_slab,
            slabs: [None; MAX_SLABS],
            active_objects: 0,
            slabs_allocated: 0,
            slabs_reclaimed: 0,
        }
    }

    pub(crate) fn alloc(&mut self, buddy: &mut BuddyAllocator) -> Option<u64> {
        let full_mask = if self.objs_per_slab == 64 {
            u64::MAX
        } else {
            (1u64 << self.objs_per_slab) - 1
        };
        for (slot_idx, slot) in self.slabs.iter_mut().enumerate() {
            if let Some(slab) = slot.as_mut() {
                let free_bits = (!slab.used_mask) & full_mask;
                if free_bits != 0 {
                    let bit = free_bits.trailing_zeros() as usize;
                    slab.used_mask |= 1u64 << bit;
                    self.active_objects += 1;
                    let addr = slab.phys + (bit * self.obj_size) as u64;
                    let _ = slot_idx;
                    return Some(addr);
                }
            }
        }
        // No partial slab has free slots; request a fresh order-0 page from Buddy.
        let empty_slot = self.slabs.iter().position(Option::is_none)?;
        let phys = buddy.alloc(0)?;
        self.slabs[empty_slot] = Some(SlabPage {
            phys,
            used_mask: 1u64,
        });
        self.active_objects += 1;
        self.slabs_allocated += 1;
        #[cfg(not(test))]
        writeln!(
            Serial,
            "slab: grow size={} slab={} phys={phys:#x} objs_per_slab={}",
            self.obj_size, empty_slot, self.objs_per_slab
        )
        .ok();
        Some(phys)
    }

    pub(crate) fn free(
        &mut self,
        addr: u64,
        buddy: &mut BuddyAllocator,
    ) -> Result<(), &'static str> {
        for (_slot_idx, slot) in self.slabs.iter_mut().enumerate() {
            if let Some(slab) = slot.as_mut() {
                if addr >= slab.phys && addr < slab.phys + PAGE_SIZE as u64 {
                    let off = (addr - slab.phys) as usize;
                    if !off.is_multiple_of(self.obj_size) {
                        return Err("unaligned slab free");
                    }
                    let bit = off / self.obj_size;
                    if bit >= self.objs_per_slab || (slab.used_mask & (1u64 << bit)) == 0 {
                        return Err("slab double free");
                    }
                    slab.used_mask &= !(1u64 << bit);
                    self.active_objects -= 1;
                    if slab.used_mask == 0 {
                        let phys = slab.phys;
                        *slot = None;
                        self.slabs_reclaimed += 1;
                        #[cfg(not(test))]
                        writeln!(
                            Serial,
                            "slab: reclaim size={} slab={} phys={phys:#x}",
                            self.obj_size, _slot_idx
                        )
                        .ok();
                        buddy.free(phys, 0)?;
                    }
                    return Ok(());
                }
            }
        }
        Err("slab address not found")
    }
}

/// Run the kernel Buddy + Slab diagnostic suite on a real 1 MiB power-of-two base address
/// and verify complete coalescing back to Order 8 and slab reclamation.
#[cfg(not(test))]
pub(crate) fn run_kernel_lab() -> Result<i64, i64> {
    let mut buddy = alloc::boxed::Box::new(BuddyAllocator::new(0x0040_0000));
    // 1. Allocate Order 2 (16 KiB), Order 0 (4 KiB), Order 1 (8 KiB), Order 3 (32 KiB)
    let a = buddy.alloc(2).ok_or(-12i64)?;
    let b = buddy.alloc(0).ok_or(-12i64)?;
    let c = buddy.alloc(1).ok_or(-12i64)?;
    let d = buddy.alloc(3).ok_or(-12i64)?;

    // 2. Exercise 256-byte Slab cache (16 objects/page) across 2 slabs (20 objects), then reclaim
    let mut slab256 = SlabCache::new(256);
    let mut objs = [0u64; 20];
    for slot in &mut objs {
        *slot = slab256.alloc(&mut buddy).ok_or(-12i64)?;
    }
    writeln!(
        Serial,
        "slab: active size=256 objects={} slabs_alloc={} free_pages={}",
        slab256.active_objects, slab256.slabs_allocated, buddy.free_pages
    )
    .ok();
    for &addr in &objs {
        slab256.free(addr, &mut buddy).map_err(|_| -22i64)?;
    }

    // 3. Free all buddy blocks out of order and verify full coalescing back to Order 8 (256 pages)
    buddy.free(c, 1).map_err(|_| -22i64)?;
    buddy.free(a, 2).map_err(|_| -22i64)?;
    buddy.free(d, 3).map_err(|_| -22i64)?;
    buddy.free(b, 0).map_err(|_| -22i64)?;

    let counts = buddy.free_counts();
    if buddy.free_pages != TOTAL_PAGES || counts[MAX_ORDER] != 1 || slab256.active_objects != 0 {
        return Err(-5);
    }
    writeln!(
        Serial,
        "buddy: complete free_pages={} order8={} splits={} coalesces={} slabs_reclaimed={}",
        buddy.free_pages, counts[MAX_ORDER], buddy.splits, buddy.coalesces, slab256.slabs_reclaimed
    )
    .ok();
    Ok((buddy.splits * 100 + buddy.coalesces) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buddy_splits_and_coalesces_back_to_max_order() {
        let mut buddy = BuddyAllocator::new(0x0040_0000);
        assert_eq!(buddy.free_pages, 256);
        assert_eq!(buddy.free_counts()[MAX_ORDER], 1);

        let a = buddy.alloc(2).unwrap(); // 4 pages
        let b = buddy.alloc(0).unwrap(); // 1 page
        let c = buddy.alloc(0).unwrap(); // 1 page (buddy of b!)
        let d = buddy.alloc(3).unwrap(); // 8 pages
        assert_eq!(buddy.free_pages, 256 - 4 - 1 - 1 - 8);
        assert!(buddy.splits >= 6);

        // Double-free and order mismatch rejected
        assert!(buddy.free(b, 1).is_err());

        buddy.free(b, 0).unwrap();
        buddy.free(c, 0).unwrap();
        buddy.free(a, 2).unwrap();
        buddy.free(d, 3).unwrap();

        assert_eq!(buddy.free_pages, 256);
        assert_eq!(buddy.free_counts()[MAX_ORDER], 1);
        assert_eq!(buddy.splits, buddy.coalesces);
    }

    #[test]
    fn slab_allocates_across_multiple_slabs_and_reclaims_to_buddy() {
        let mut buddy = BuddyAllocator::new(0x0080_0000);
        let mut cache = SlabCache::new(256); // 16 objects per 4 KiB slab

        let mut addrs = [0u64; 20];
        for slot in &mut addrs {
            *slot = cache.alloc(&mut buddy).unwrap();
        }
        assert_eq!(cache.active_objects, 20);
        assert_eq!(cache.slabs_allocated, 2);
        assert_eq!(buddy.free_pages, 254);

        // Freeing first 16 objects reclaims slab 0 back to Buddy
        for &addr in &addrs[..16] {
            cache.free(addr, &mut buddy).unwrap();
        }
        assert_eq!(cache.slabs_reclaimed, 1);
        assert_eq!(buddy.free_pages, 255);

        // Double free rejected
        assert!(cache.free(addrs[0], &mut buddy).is_err());

        // Freeing remaining 4 objects reclaims slab 1 and coalesces all the way to Order 8
        for &addr in &addrs[16..] {
            cache.free(addr, &mut buddy).unwrap();
        }
        assert_eq!(cache.active_objects, 0);
        assert_eq!(cache.slabs_reclaimed, 2);
        assert_eq!(buddy.free_pages, 256);
        assert_eq!(buddy.free_counts()[MAX_ORDER], 1);
    }

    #[test]
    fn contiguous_dma_alloc_aligns_and_coalesces() {
        let mut buddy = BuddyAllocator::new(0x0040_0000);
        let (phys, bytes) = buddy.alloc_contiguous(3).expect("order 3 = 32 KiB DMA");
        assert_eq!(bytes, 32 * 1024);
        assert_eq!(phys % (32 * 1024), 0);
        assert_eq!(buddy.free_pages, 248);
        buddy.free_contiguous(phys, 3).unwrap();
        assert_eq!(buddy.free_pages, 256);
        assert_eq!(buddy.free_counts()[MAX_ORDER], 1);
    }
}
