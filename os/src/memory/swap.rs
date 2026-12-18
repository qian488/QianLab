use core::fmt::Write;
#[cfg(smp_scheduler_lab)]
use core::mem::MaybeUninit;
#[cfg(smp_scheduler_lab)]
use core::sync::atomic::Ordering;

use crate::{ata::Disk, user::Task, Serial};

#[cfg(smp_scheduler_lab)]
use super::backings::ResidentPage;
use super::frames::Frame;
#[cfg(smp_scheduler_lab)]
use super::frames::FrameAllocator;
use super::regions::PAGE_SIZE;
use super::{
    direct_pointer, invalidate, read_cr3, Memory, UserRoot, ALIAS_A, NX, OUT_OF_FRAMES,
    PAGE_ADDRESS, USER, USER_END, WRITABLE,
};
#[cfg(smp_scheduler_lab)]
use super::{leaf_in_table, walk_user_leaf_table, UnmappedUserPage, DIRTY, LARGE_SIZE, PRESENT};

pub(super) const SWAP_SLOTS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Swapped {
    root: u64,
    address: u64,
    generation: u64,
}

const SWAP_LBA: u64 = 32;
const SWAP_SECTORS: u64 = PAGE_SIZE / 512;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SwapKey {
    pub(crate) root: u64,
    pub(crate) address: u64,
    pub(crate) slot: usize,
    generation: u64,
}

impl SwapKey {
    pub(crate) fn lba(self) -> u64 {
        SWAP_LBA + self.slot as u64 * SWAP_SECTORS
    }
}

#[cfg(smp_scheduler_lab)]
pub(crate) struct SwapReclaimProbe {
    key: SwapKey,
    donor: ResidentPage,
}

#[cfg(smp_scheduler_lab)]
pub(crate) struct ProbedSwapReclaim {
    probe: SwapReclaimProbe,
    table: u64,
    donor_entry: u64,
    target_entry: u64,
}

#[cfg(smp_scheduler_lab)]
impl SwapReclaimProbe {
    /// Inspect the shared leaf table without changing mappings or cache state.
    ///
    /// # Safety
    /// The scheduler must keep the root quiesced and retain all of its page
    /// tables until the probe is committed or discarded.
    pub(crate) unsafe fn walk(self) -> Option<ProbedSwapReclaim> {
        let table = unsafe { walk_user_leaf_table(self.key.root, self.key.address, false)? };
        let donor_slot = unsafe { leaf_in_table(table, self.donor.mapped_address) };
        let target_slot = unsafe { leaf_in_table(table, self.key.address) };
        let donor_entry = donor_slot.load(Ordering::Relaxed);
        let target_entry = target_slot.load(Ordering::Relaxed);
        if donor_entry & (PAGE_ADDRESS | PRESENT | USER | DIRTY)
            != self.donor.frame | PRESENT | USER
            || target_entry & PRESENT != 0
        {
            return None;
        }
        Some(ProbedSwapReclaim {
            probe: self,
            table,
            donor_entry,
            target_entry,
        })
    }
}

#[cfg(smp_scheduler_lab)]
#[must_use = "complete or abort the off-lock swap-out transaction"]
pub(crate) struct PreparedSwapOut {
    root: u64,
    address: u64,
    slot: usize,
    frame: u64,
}

#[cfg(smp_scheduler_lab)]
impl PreparedSwapOut {
    /// Write all eight sectors of the pinned user page to ATA and flush.
    ///
    /// # Safety
    /// The caller must keep the source root quiesced and retained (preventing
    /// dispatch, unmap, and reclaim) until `Memory::finish_swap_out` commits
    /// or aborts this request.
    pub(crate) unsafe fn write_and_flush(&self, disk: &mut Disk) -> Result<(), i64> {
        let data = unsafe { &*direct_pointer(self.frame).cast::<[[u8; 512]; 8]>() };
        for (sector, bytes) in data.iter().enumerate() {
            if let Err(error) = disk.write_block(
                SWAP_LBA + self.slot as u64 * SWAP_SECTORS + sector as u64,
                bytes,
            ) {
                writeln!(
                    Serial,
                    "swap: write-failed address={:#x} result={error}",
                    self.address
                )
                .ok();
                return Err(error);
            }
        }
        let flush = disk.flush();
        if flush != 0 {
            return Err(flush);
        }
        Ok(())
    }
}

#[cfg(smp_scheduler_lab)]
#[must_use = "initialize a frame and finish its swap transaction"]
pub(crate) struct PreparedSwapPage {
    key: SwapKey,
}

#[cfg(smp_scheduler_lab)]
#[must_use = "install or release the initialized frame"]
pub(crate) struct CopiedSwapPage {
    key: SwapKey,
    frame: Frame,
}

#[cfg(smp_scheduler_lab)]
pub(crate) struct SwapReadFrame {
    frame: Option<Frame>,
    allocator: FrameAllocator,
}

#[cfg(smp_scheduler_lab)]
impl SwapReadFrame {
    pub(crate) fn bytes_mut(&mut self) -> &mut [MaybeUninit<u8>; PAGE_SIZE as usize] {
        let frame = self.frame.as_ref().expect("owned swap read frame");
        // The token owns a direct-mapped frame with no cache or user alias.
        unsafe { &mut *direct_pointer(frame.0).cast() }
    }
}

#[cfg(smp_scheduler_lab)]
impl Drop for SwapReadFrame {
    fn drop(&mut self) {
        if let Some(frame) = self.frame.take() {
            self.allocator.release(frame);
        }
    }
}

#[cfg(smp_scheduler_lab)]
impl PreparedSwapPage {
    pub(crate) fn from_read(key: SwapKey) -> Self {
        Self { key }
    }

    pub(crate) fn copy(self, mut frame: Frame, data: &[u8; PAGE_SIZE as usize]) -> CopiedSwapPage {
        frame.copy_page_data(data);
        CopiedSwapPage {
            key: self.key,
            frame,
        }
    }

    pub(crate) fn adopt_read(self, mut read: SwapReadFrame) -> CopiedSwapPage {
        CopiedSwapPage {
            key: self.key,
            frame: read.frame.take().expect("completed swap read frame"),
        }
    }
}

impl Memory {
    #[cfg(smp_scheduler_lab)]
    fn fixed_swap_reclaim_candidate(&self, key: SwapKey) -> Option<ResidentPage> {
        if !self.direct_active
            || self.swap_read_pin != Some(key)
            || self.backings.resident.len() != 1
            || self.frames.available() != 0
        {
            return None;
        }
        Some(self.backings.resident[0])
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn reserve_swap_read_frame(
        &mut self,
        task: &Task,
        key: SwapKey,
        reclaim: bool,
    ) -> Option<(SwapReadFrame, bool)> {
        let (frame, reclaimed) = if let Some(frame) = self.frames.try_allocate_data() {
            (frame, false)
        } else if reclaim {
            (self.take_fixed_swap_reclaim(task, key)?, true)
        } else {
            return None;
        };
        Some((
            SwapReadFrame {
                frame: Some(frame),
                allocator: self.frames.clone(),
            },
            reclaimed,
        ))
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn prepare_swap_reclaim_probe(
        &self,
        task: &Task,
        key: SwapKey,
    ) -> Option<SwapReclaimProbe> {
        let donor = self.fixed_swap_reclaim_candidate(key)?;
        self.validate_swap_slot(task.user_root(), key).ok()?;
        if donor.mapped_root != key.root
            || donor.mapped_address == key.address
            || donor.mapped_address / LARGE_SIZE != key.address / LARGE_SIZE
            || self.shared_frames.references(donor.frame) != 2
        {
            return None;
        }
        Some(SwapReclaimProbe { key, donor })
    }

    /// Replace a clean cache alias with a swap-in mapping in the same table.
    /// An eligibility mismatch leaves the mappings, slot and cache untouched.
    ///
    /// # Safety
    /// From the probe through this call, the caller must keep the root stopped
    /// and retain its page tables. The caller holds RUNTIME during this call.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn install_probed_swap_page(
        &mut self,
        root: &UserRoot,
        key: SwapKey,
        writable: bool,
        data: &[u8; PAGE_SIZE as usize],
        probed: ProbedSwapReclaim,
    ) -> Result<bool, &'static str> {
        let donor = probed.probe.donor;
        if probed.probe.key != key
            || self.validate_swap_slot(root, key).is_err()
            || self.fixed_swap_reclaim_candidate(key) != Some(donor)
            || self.shared_frames.references(donor.frame) != 2
        {
            return Ok(false);
        }
        let donor_slot = unsafe { leaf_in_table(probed.table, donor.mapped_address) };
        let target_slot = unsafe { leaf_in_table(probed.table, key.address) };
        if donor_slot.load(Ordering::Relaxed) != probed.donor_entry
            || target_slot.load(Ordering::Relaxed) != probed.target_entry
        {
            return Ok(false);
        }

        #[cfg(smp_performance_lab)]
        use crate::smp::performance;
        #[cfg(smp_performance_lab)]
        let start = performance::trace_timestamp();
        let Some(physical) = self.backings.take_only_resident_frame(donor) else {
            return Ok(false);
        };
        #[cfg(smp_performance_lab)]
        let backing_elapsed = start.map(|start| performance::timestamp().saturating_sub(start));
        #[cfg(smp_performance_lab)]
        performance::event("file-reclaim-selected", 0, physical, 1);

        // Leave the table linked. The target and donor are distinct entries
        // beneath it and the scheduler keeps the root private to this commit.
        donor_slot.store(0, Ordering::Release);
        self.release_unmapped_user_page(
            root,
            donor.mapped_address,
            UnmappedUserPage {
                data: Frame(physical),
                table: None,
                directory: None,
            },
        );
        writeln!(
            Serial,
            "page-cache: unmap root={:#x} address={:#x} frame={physical:#x}",
            key.root, donor.mapped_address,
        )
        .ok();
        #[cfg(smp_performance_lab)]
        {
            performance::event("file-reclaim-unmapped", 0, physical, 1);
            if let Some(duration) = backing_elapsed {
                performance::event("file-reclaim-backing", 0, physical, duration);
            }
            performance::reclaimed();
        }
        writeln!(
            Serial,
            "page-cache: reclaim frame={physical:#x} offset={}",
            donor.offset
        )
        .ok();

        Frame(physical).copy_page_data(data);
        let flags = USER | NX | if writable { WRITABLE } else { 0 };
        target_slot.store(physical | PRESENT | flags, Ordering::Release);
        if read_cr3() == key.root {
            invalidate(key.address);
        }
        self.record_swap_in(key, writable);
        Ok(true)
    }

    /// Try the sole Fixed-policy candidate after validating the live swap
    /// key and absent target PTE in this lock hold with the root quiescent.
    /// The returned frame has no user or cache owner.
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn take_fixed_swap_reclaim(&mut self, task: &Task, key: SwapKey) -> Option<Frame> {
        let page = self.fixed_swap_reclaim_candidate(key)?;
        let root = task.user_root();
        if page.mapped_root != root.physical_address()
            || self.shared_frames.references(page.frame) != 2
        {
            return None;
        }
        debug_assert!(!self.user_page_present(root, key.address));
        let address = page.mapped_address;
        let detached = self.detach_user_page(root, address, Some(page.frame))?;
        self.release_unmapped_user_page(root, address, detached);
        writeln!(
            Serial,
            "page-cache: unmap root={:#x} address={address:#x} frame={:#x}",
            root.physical_address(),
            page.frame
        )
        .ok();
        Some(self.take_unmapped_file_page(
            page.offset,
            page.frame,
            #[cfg(smp_performance_lab)]
            1,
            |backings| backings.take_only_resident_frame(page),
        ))
    }

    fn swap_slot(&self, root: &UserRoot, address: u64) -> Option<usize> {
        self.swap.iter().position(|entry| {
            entry.is_some_and(|entry| {
                entry.root == root.physical_address() && entry.address == address
            })
        })
    }

    pub(crate) fn swap_key(&self, root: &UserRoot, address: u64) -> Option<SwapKey> {
        let slot = self.swap_slot(root, address)?;
        let entry = self.swap[slot]?;
        Some(SwapKey {
            root: entry.root,
            address,
            slot,
            generation: entry.generation,
        })
    }

    pub(crate) fn swap_key_is_live(&self, key: SwapKey) -> bool {
        self.swap.get(key.slot).copied().flatten()
            == Some(Swapped {
                root: key.root,
                address: key.address,
                generation: key.generation,
            })
    }

    pub(crate) fn pin_swap_read(&mut self, key: SwapKey) {
        // A mapping may disappear before its ATA completion. Keep the slot
        // unavailable to new writes while the device still owns the read.
        assert!(self.swap_read_pin.is_none() && self.swap_key_is_live(key));
        self.swap_read_pin = Some(key);
        writeln!(
            Serial,
            "swap: pin-read slot={} address={:#x} generation={}",
            key.slot, key.address, key.generation
        )
        .ok();
    }

    pub(crate) fn unpin_swap_read(&mut self, key: SwapKey) {
        assert!(self.swap_read_pin == Some(key));
        self.swap_read_pin = None;
        writeln!(
            Serial,
            "swap: unpin-read slot={} address={:#x} generation={}",
            key.slot, key.address, key.generation
        )
        .ok();
    }

    fn swap_slot_occupied(&self, slot: usize) -> bool {
        #[cfg(smp_scheduler_lab)]
        if self.swap_write_pin == Some(slot) {
            return true;
        }
        self.swap[slot].is_some() || self.swap_read_pin.is_some_and(|key| key.slot == slot)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn prepare_swap_out(
        &mut self,
        root: &UserRoot,
        address: u64,
    ) -> Option<PreparedSwapOut> {
        if self.swap_write_pin.is_some() {
            return None;
        }
        let pte = self.user_leaf(root.physical_address(), address, false)?;
        let frame = unsafe { pte.read() } & PAGE_ADDRESS;
        if self.shared_frames.contains(frame) {
            return None;
        }
        let slot = (0..SWAP_SLOTS).find(|&slot| !self.swap_slot_occupied(slot))?;
        self.swap_generation.checked_add(1)?;
        self.swap_write_pin = Some(slot);
        Some(PreparedSwapOut {
            root: root.physical_address(),
            address,
            slot,
            frame,
        })
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn finish_swap_out(
        &mut self,
        root: &UserRoot,
        prepared: PreparedSwapOut,
        result: Result<(), i64>,
    ) -> i64 {
        assert_eq!(self.swap_write_pin.take(), Some(prepared.slot));
        if let Err(error) = result {
            return error;
        }
        let Some(generation) = self.swap_generation.checked_add(1) else {
            return -75;
        };
        assert_eq!(root.physical_address(), prepared.root);
        let before = self.available_pages();
        self.swap_generation = generation;
        self.swap[prepared.slot] = Some(Swapped {
            root: prepared.root,
            address: prepared.address,
            generation,
        });
        assert!(self.unmap_user_page(root, prepared.address));
        writeln!(
            Serial,
            "swap: out address={:#x} slot={} frame={:#x} pages={before}->{}",
            prepared.address,
            prepared.slot,
            prepared.frame,
            self.available_pages()
        )
        .ok();
        0
    }

    pub(crate) fn swap_lba_occupied(&self, lba: u64) -> bool {
        let Some(offset) = lba.checked_sub(SWAP_LBA) else {
            return false;
        };
        let slot = offset / SWAP_SECTORS;
        slot < SWAP_SLOTS as u64 && self.swap_slot_occupied(slot as usize)
    }

    pub(crate) fn swap_out_page(
        &mut self,
        disk: &mut Disk,
        root: &UserRoot,
        address: u64,
    ) -> Result<(), i64> {
        let pte = self
            .user_leaf(root.physical_address(), address, false)
            .ok_or(-14)?;
        let frame = unsafe { pte.read() } & PAGE_ADDRESS;
        if self.shared_frames.contains(frame) {
            return Err(-16);
        }
        let slot = (0..SWAP_SLOTS)
            .find(|&slot| !self.swap_slot_occupied(slot))
            .ok_or(-28)?;
        let generation = self.swap_generation.checked_add(1).ok_or(-75)?;
        let data = unsafe { &*direct_pointer(frame).cast::<[[u8; 512]; 8]>() };
        for (sector, bytes) in data.iter().enumerate() {
            if let Err(error) =
                disk.write_block(SWAP_LBA + slot as u64 * SWAP_SECTORS + sector as u64, bytes)
            {
                writeln!(
                    Serial,
                    "swap: write-failed address={address:#x} result={error}"
                )
                .ok();
                return Err(error);
            }
        }
        let flush = disk.flush();
        if flush != 0 {
            return Err(flush);
        }
        let before = self.available_pages();
        self.swap_generation = generation;
        self.swap[slot] = Some(Swapped {
            root: root.physical_address(),
            address,
            generation,
        });
        assert!(self.unmap_user_page(root, address));
        writeln!(
            Serial,
            "swap: out address={address:#x} slot={slot} frame={frame:#x} pages={before}->{}",
            self.available_pages()
        )
        .ok();
        Ok(())
    }

    pub(crate) fn swap_in_page(
        &mut self,
        disk: &mut Disk,
        root: &UserRoot,
        address: u64,
        writable: bool,
    ) -> Option<Result<(), i64>> {
        let slot = self.swap_slot(root, address)?;
        if disk.busy() {
            return Some(Err(-16));
        }
        let pointer = match self.map_user_page(root, address, writable, false) {
            Ok(pointer) => pointer,
            Err(OUT_OF_FRAMES) => return Some(Err(-12)),
            Err(_) => return Some(Err(-14)),
        };
        // No user task runs until this synchronous read finishes. Roll the
        // mapping back on error so the original slot can be retried.
        let data = unsafe { &mut *pointer.cast::<[[u8; 512]; 8]>() };
        for (sector, bytes) in data.iter_mut().enumerate() {
            if let Err(error) = disk.read_block(SWAP_LBA + (slot * 8 + sector) as u64, bytes) {
                assert!(self.unmap_user_page(root, address));
                writeln!(
                    Serial,
                    "swap: read-failed address={address:#x} slot={slot} result={error}"
                )
                .ok();
                return Some(Err(error));
            }
        }
        self.swap[slot] = None;
        writeln!(
            Serial,
            "swap: in address={address:#x} slot={slot} writable={writable}"
        )
        .ok();
        Some(Ok(()))
    }

    pub(crate) fn install_swap_page(
        &mut self,
        task: &Task,
        key: SwapKey,
        writable: bool,
        data: &[u8; PAGE_SIZE as usize],
        #[cfg(smp_scheduler_lab)] on_direct_reclaim: Option<impl FnOnce()>,
    ) -> Result<(), &'static str> {
        let root = task.user_root();
        self.validate_swap_slot(root, key)?;
        #[cfg(smp_scheduler_lab)]
        let reclaimed = on_direct_reclaim
            .as_ref()
            .and_then(|_| self.take_fixed_swap_reclaim(task, key));
        #[cfg(not(smp_scheduler_lab))]
        let reclaimed: Option<Frame> = None;
        #[cfg(smp_scheduler_lab)]
        let record_reclaim = on_direct_reclaim.filter(|_| reclaimed.is_some());
        let mut frame = match reclaimed {
            Some(frame) => frame,
            None => self.frames.allocate()?,
        };
        frame.copy_page_data(data);
        #[cfg(smp_scheduler_lab)]
        if let Some(record_reclaim) = record_reclaim {
            record_reclaim();
        }
        self.publish_swap_frame(root, key, frame, writable)
    }

    /// Install the prepared page while the caller holds the quiesced root.
    /// Pass no root to cancel. A failed or cancelled mapping returns the frame.
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn finish_swap_page(
        &mut self,
        root: Option<&UserRoot>,
        copied: CopiedSwapPage,
        writable: bool,
    ) -> Result<(), &'static str> {
        let CopiedSwapPage { key, frame } = copied;
        let Some(root) = root else {
            self.frames.release_cached(frame);
            return Ok(());
        };
        if let Err(error) = self.validate_swap_slot(root, key) {
            self.frames.release_cached(frame);
            return Err(error);
        }
        self.publish_swap_frame(root, key, frame, writable)
    }

    fn publish_swap_frame(
        &mut self,
        root: &UserRoot,
        key: SwapKey,
        frame: Frame,
        writable: bool,
    ) -> Result<(), &'static str> {
        let flags = USER | NX | if writable { WRITABLE } else { 0 };
        if let Err(error) = self.map(root.physical_address(), key.address, frame.0, flags) {
            self.frames.release(frame);
            return Err(error);
        }
        if read_cr3() == root.physical_address() {
            invalidate(key.address);
        }
        self.record_swap_in(key, writable);
        Ok(())
    }

    fn validate_swap_slot(&self, root: &UserRoot, key: SwapKey) -> Result<(), &'static str> {
        if key.root != root.physical_address() || !self.swap_key_is_live(key) {
            return Err("swap slot no longer owns the page");
        }
        if !(ALIAS_A..USER_END).contains(&key.address) || !key.address.is_multiple_of(PAGE_SIZE) {
            return Err("user page address outside the private mapping range");
        }
        if !self.nx_enabled {
            return Err("CPU does not support non-executable pages");
        }
        Ok(())
    }

    fn record_swap_in(&mut self, key: SwapKey, writable: bool) {
        self.swap[key.slot] = None;
        writeln!(
            Serial,
            "swap: in address={:#x} slot={} writable={writable}",
            key.address, key.slot
        )
        .ok();
    }

    pub(crate) fn has_swapped_pages(&self, root: &UserRoot) -> bool {
        self.swap
            .iter()
            .flatten()
            .any(|entry| entry.root == root.physical_address())
    }

    pub(crate) fn release_swap_range(&mut self, root: u64, start: u64, end: u64) {
        for (slot, entry) in self.swap.iter_mut().enumerate() {
            if entry
                .is_some_and(|entry| entry.root == root && (start..end).contains(&entry.address))
            {
                *entry = None;
                writeln!(Serial, "swap: discard slot={slot}").ok();
            }
        }
    }
}
