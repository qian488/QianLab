use core::arch::asm;
use core::fmt::Write;
#[cfg(smp_scheduler_lab)]
use core::sync::atomic::{AtomicU64, Ordering};

use crate::Serial;

use super::frames::{Frame, FrameAllocator};
use super::regions::PAGE_SIZE;
use super::{
    direct_pointer, invalidate, read_cr3, walk_user_leaf_slot, Memory, UserRoot, ALIAS_A, COW,
    OUT_OF_FRAMES, PAGE_ADDRESS, PRESENT, SHARED, USER, USER_END, WRITABLE,
};

#[cfg(smp_scheduler_lab)]
#[must_use = "finish or cancel the pinned COW request"]
pub(crate) struct PreparedCowCopy {
    root: u64,
    address: u64,
    entry: u64,
    pages_before: usize,
}

#[cfg(smp_scheduler_lab)]
#[must_use = "finish or discard the copied page"]
pub(crate) struct CopiedCowPage(PreparedCowCopy, Frame);

#[cfg(smp_scheduler_lab)]
impl PreparedCowCopy {
    /// # Safety
    /// Keep the source root quiesced until the copy finishes. The extra frame
    /// reference prevents private mappings in other roots from promoting the
    /// source frame to writable, and the replacement has no mappings yet.
    pub(crate) unsafe fn copy(self, replacement: Frame) -> CopiedCowPage {
        unsafe {
            core::ptr::copy_nonoverlapping(
                direct_pointer(self.entry & PAGE_ADDRESS),
                direct_pointer(replacement.0),
                PAGE_SIZE as usize,
            );
        }
        CopiedCowPage(self, replacement)
    }
}

impl Memory {
    pub(crate) fn resolve_cow_fault(
        &mut self,
        root: &UserRoot,
        pid: u64,
        address: u64,
        error: u64,
    ) -> Result<bool, &'static str> {
        if error != 0x7 {
            return Ok(false);
        }
        let Some(slot) = self.user_leaf(root.physical_address(), address, true) else {
            return Ok(false);
        };
        let entry = unsafe { slot.read() };
        if entry & COW == 0 {
            return Ok(false);
        }
        self.make_cow_writable(root, pid, address, slot, "write", FrameAllocator::allocate)?;
        Ok(true)
    }

    /// Pin the source while the runtime owns the quiesced root.
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn prepare_cow_copy(
        &mut self,
        root: &UserRoot,
        address: u64,
    ) -> Option<PreparedCowCopy> {
        let root = root.physical_address();
        let address = address & !(PAGE_SIZE - 1);
        let slot = self.user_leaf_slot(root, address, true)?;
        let entry = unsafe { AtomicU64::from_ptr(slot) }.load(Ordering::Relaxed);
        let physical = entry & PAGE_ADDRESS;
        if entry & (PRESENT | USER | COW | WRITABLE | SHARED) != PRESENT | USER | COW
            || !self.shared_frames.contains(physical)
        {
            return None;
        }
        let pages_before = self.available_pages();
        self.shared_frames.retain(physical).ok()?;
        Some(PreparedCowCopy {
            root,
            address,
            entry,
            pages_before,
        })
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn cancel_cow_copy(&mut self, prepared: PreparedCowCopy) {
        self.release_user_frame(Frame(prepared.entry & PAGE_ADDRESS));
    }

    /// Revalidate the leaf while the runtime still owns the quiesced root.
    /// The caller may discard the copy after a root-version or task change.
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn finish_cow_copy(
        &mut self,
        root: &UserRoot,
        pid: u64,
        copied: CopiedCowPage,
        publish: bool,
    ) -> bool {
        let CopiedCowPage(
            PreparedCowCopy {
                root: prepared_root,
                address,
                entry,
                pages_before,
            },
            replacement,
        ) = copied;
        let source = entry & PAGE_ADDRESS;
        // Another root may have dropped its mapping during the copy. When
        // the only references are this mapping and our pin, keep the source.
        let reuse = self.shared_frames.references(source) == 2;
        let target = if reuse { source } else { replacement.0 };
        let installed = publish
            && root.physical_address() == prepared_root
            && self
                .user_leaf_slot(prepared_root, address, true)
                .is_some_and(|slot| {
                    let new_entry = target | (entry & !(PAGE_ADDRESS | COW)) | WRITABLE;
                    unsafe { AtomicU64::from_ptr(slot) }
                        .compare_exchange(entry, new_entry, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                });
        if installed && read_cr3() == prepared_root {
            invalidate(address);
        }
        if installed && !reuse {
            // The mapping gave up its source reference for the replacement.
            self.release_user_frame(Frame(source));
        } else {
            self.frames.release_cached(replacement);
        }
        self.release_user_frame(Frame(source));
        if installed {
            let mode = if reuse { "reuse" } else { "copy" };
            let pages_after = self.available_pages();
            writeln!(Serial, "cow: write pid={pid} address={address:#x} mode={mode} pages-before={pages_before} pages-after={pages_after}").ok();
        }
        installed
    }

    fn make_cow_writable(
        &mut self,
        root: &UserRoot,
        pid: u64,
        address: u64,
        slot: *mut u64,
        event: &str,
        replacement: impl FnOnce(&FrameAllocator) -> Result<Frame, &'static str>,
    ) -> Result<(), &'static str> {
        let entry = unsafe { slot.read() };
        let physical = entry & PAGE_ADDRESS;
        let before = self.available_pages();
        let (replacement, mode) = if self.shared_frames.contains(physical) {
            let frame = replacement(&self.frames)?;
            unsafe {
                core::ptr::copy_nonoverlapping(
                    direct_pointer(physical),
                    direct_pointer(frame.0),
                    PAGE_SIZE as usize,
                );
            }
            (frame.0, "copy")
        } else {
            (physical, "reuse")
        };
        unsafe { slot.write(replacement | (entry & !(PAGE_ADDRESS | COW)) | WRITABLE) };
        if read_cr3() == root.physical_address() {
            invalidate(address);
        }
        if replacement != physical {
            self.release_user_frame(Frame(physical));
        }
        let address = address & !(PAGE_SIZE - 1);
        writeln!(
            Serial,
            "cow: {event} pid={pid} address={address:#x} mode={mode} pages-before={before} pages-after={}",
            self.available_pages()
        )
        .ok();
        Ok(())
    }

    pub(crate) fn copy_from_user(
        &self,
        root: u64,
        address: u64,
        destination: &mut [u8],
    ) -> Result<(), ()> {
        if read_cr3() != root {
            return Err(());
        }
        self.copy_from_root(root, address, destination)
    }

    pub(crate) fn copy_from_task(
        &self,
        root: &UserRoot,
        address: u64,
        destination: &mut [u8],
    ) -> Result<(), ()> {
        self.copy_from_root(root.physical_address(), address, destination)
    }

    fn copy_from_root(&self, root: u64, address: u64, destination: &mut [u8]) -> Result<(), ()> {
        unsafe { Self::copy_from_pinned_root(self.root, root, address, destination) }
    }

    /// Copy bytes out of a pinned user address space without needing `&Memory` or `RUNTIME`.
    ///
    /// # Safety
    /// Caller must ensure `root` stays quiesced and pinned (no concurrent page-table mutations
    /// or frame reclamation on `root`) for the duration of the copy.
    pub(crate) unsafe fn copy_from_pinned_root(
        kernel_root: u64,
        root: u64,
        address: u64,
        destination: &mut [u8],
    ) -> Result<(), ()> {
        let mut copied = 0;
        for (address, count) in
            Self::user_chunks_for(kernel_root, root, address, destination.len())?
        {
            let slot = Self::user_leaf_for(kernel_root, root, address, false).ok_or(())?;
            // The walker checks each present user mapping and the in-page bounds.
            let entry = unsafe { slot.read() };
            unsafe {
                Self::copy_user_chunk(
                    direct_pointer((entry & PAGE_ADDRESS) + address % PAGE_SIZE),
                    destination.as_mut_ptr().add(copied),
                    count,
                    entry,
                );
            }
            copied += count;
        }
        Ok(())
    }

    pub(crate) fn copy_to_task(
        &mut self,
        root: &UserRoot,
        address: u64,
        source: &[u8],
        pid: u64,
    ) -> Result<(), ()> {
        let copies = self.cow_copies_needed(root, address, source.len())?;
        let physical_root = root.physical_address();
        let chunks = self.user_chunks(physical_root, address, source.len())?;
        // The caller serializes page-table changes. Reserve all replacement
        // frames before changing any PTE or copying bytes to userspace.
        let mut reserved = self.frames.reserve(copies)?;
        let mut copied = 0;
        for (address, count) in chunks {
            let slot = self
                .user_leaf(physical_root, address, true)
                .expect("validated user page");
            if unsafe { slot.read() } & COW != 0 {
                self.make_cow_writable(root, pid, address, slot, "copyout", |_| {
                    reserved.pop().ok_or(OUT_OF_FRAMES)
                })
                .expect("reserved COW frames");
            }
            unsafe {
                let entry = slot.read();
                Self::copy_user_chunk(
                    source.as_ptr().add(copied),
                    direct_pointer((entry & PAGE_ADDRESS) + address % PAGE_SIZE),
                    count,
                    entry,
                );
            }
            copied += count;
        }
        while let Some(unused) = reserved.pop() {
            self.frames.release(unused);
        }
        Ok(())
    }

    unsafe fn copy_user_chunk(source: *const u8, destination: *mut u8, count: usize, entry: u64) {
        if cfg!(smp_scheduler_lab) && entry & SHARED != 0 {
            // A different root can run on the peer while the shared backing
            // stays pinned. Keep the user accesses outside Rust's copy
            // intrinsic. The caller sees ordinary racy byte-copy semantics.
            unsafe {
                asm!(
                    "cld", "rep movsb",
                    inout("rsi") source => _,
                    inout("rdi") destination => _,
                    inout("rcx") count => _,
                    options(nostack),
                )
            };
        } else {
            unsafe { core::ptr::copy_nonoverlapping(source, destination, count) };
        }
    }

    /// Copy bytes into already-present writable non-COW user pages of a pinned root without `&Memory`.
    ///
    /// # Safety
    /// Caller must ensure `root` stays quiesced and pinned for the duration of the copy.
    pub(crate) unsafe fn copy_to_pinned_root_writable(
        kernel_root: u64,
        root: u64,
        address: u64,
        source: &[u8],
    ) -> Result<(), ()> {
        let chunks = Self::user_chunks_for(kernel_root, root, address, source.len())?;
        for (addr, _) in chunks.clone() {
            let slot = Self::user_leaf_for(kernel_root, root, addr, true).ok_or(())?;
            let entry = unsafe { slot.read() };
            if entry & WRITABLE == 0 || entry & COW != 0 {
                return Err(());
            }
        }
        let mut copied = 0;
        for (addr, count) in chunks {
            let slot =
                Self::user_leaf_for(kernel_root, root, addr, true).expect("validated user page");
            let entry = unsafe { slot.read() };
            unsafe {
                Self::copy_user_chunk(
                    source.as_ptr().add(copied),
                    direct_pointer((entry & PAGE_ADDRESS) + addr % PAGE_SIZE),
                    count,
                    entry,
                );
            }
            copied += count;
        }
        Ok(())
    }

    fn user_leaf_for(
        kernel_root: u64,
        root: u64,
        address: u64,
        writable: bool,
    ) -> Option<*mut u64> {
        if root == kernel_root {
            return None;
        }
        let slot = unsafe { walk_user_leaf_slot(root, address, writable) }?;
        let entry = unsafe { slot.read() };
        (entry & (PRESENT | USER) == (PRESENT | USER)).then_some(slot)
    }

    pub(crate) fn check_task_write(
        &self,
        root: &UserRoot,
        address: u64,
        length: usize,
    ) -> Result<(), ()> {
        let copies = self.cow_copies_needed(root, address, length)?;
        if copies > self.available_pages() {
            return Err(());
        }
        Ok(())
    }

    fn cow_copies_needed(&self, root: &UserRoot, address: u64, length: usize) -> Result<usize, ()> {
        let physical_root = root.physical_address();
        let mut copies = 0;
        for (address, _) in self.user_chunks(physical_root, address, length)? {
            let slot = self.user_leaf(physical_root, address, true).ok_or(())?;
            let entry = unsafe { slot.read() };
            if entry & (WRITABLE | COW) == 0 {
                return Err(());
            }
            if entry & COW != 0 && self.shared_frames.contains(entry & PAGE_ADDRESS) {
                copies += 1;
            }
        }
        Ok(copies)
    }

    fn user_chunks(
        &self,
        root: u64,
        address: u64,
        length: usize,
    ) -> Result<impl Iterator<Item = (u64, usize)> + Clone + use<>, ()> {
        Self::user_chunks_for(self.root, root, address, length)
    }

    fn user_chunks_for(
        kernel_root: u64,
        root: u64,
        address: u64,
        length: usize,
    ) -> Result<impl Iterator<Item = (u64, usize)> + Clone + use<>, ()> {
        let end = address.checked_add(length as u64).ok_or(())?;
        if address < ALIAS_A || end > USER_END || root == kernel_root {
            return Err(());
        }
        let mut address = address;
        Ok(core::iter::from_fn(move || {
            if address == end {
                return None;
            }
            let count = (PAGE_SIZE - address % PAGE_SIZE).min(end - address);
            let start = address;
            address += count;
            Some((start, count as usize))
        }))
    }
}
