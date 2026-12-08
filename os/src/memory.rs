use alloc::sync::Arc;
use core::arch::{asm, x86_64::__cpuid};
use core::fmt::Write;
use core::mem::{self, MaybeUninit};
use core::ptr::{read_volatile, write_volatile};
#[cfg(smp_lab)]
use core::sync::atomic::AtomicBool;
#[cfg(smp_scheduler_lab)]
use core::sync::atomic::AtomicU32;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::{ata::Disk, process, spin::SpinLock, user::Task, vmem, Serial};

mod backings;
mod regions;
mod shared;
pub(crate) use backings::{BackingId, PAGES_PER_BACKING};
use backings::{Backings, ResidentPage};
pub(crate) use regions::PAGE_SIZE;
use regions::{Cursor, Region, Regions, FIRST_FREE, HANDOFF_SIZE};
use shared::SharedFrames;

const HANDOFF_ADDRESS: usize = 0x5000;
const BOOT_ROOT: u64 = 0x1000;
const DIRECT_BASE: u64 = 0xffff_8000_0000_0000;
const DIRECT_LIMIT: u64 = 1 << 47;
const LARGE_SIZE: u64 = 0x20_0000;
const PAGE_ADDRESS: u64 = 0x000f_ffff_ffff_f000;
const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
#[cfg(smp_lab)]
const UNCACHED: u64 = (1 << 4) | (1 << 3);
const HUGE: u64 = 1 << 7;
const COW: u64 = 1 << 9; // Available to software in a present 4 KiB PTE.
const SHARED: u64 = 1 << 10; // Preserve shared mapping permissions across fork.
const NX: u64 = 1 << 63;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;
const TABLE_COUNT: usize = 16;
const ALIAS_A: u64 = 0x4000_0000;
pub const FAULT_ADDRESS: u64 = ALIAS_A + PAGE_SIZE;
const USER_END: u64 = 0x8000_0000;
const SAMPLE: u64 = 0x5149_414e_4d45_4d31;
pub(crate) const OUT_OF_FRAMES: &str = "physical pages exhausted";

#[derive(Clone, Copy, Default)]
pub(crate) enum ReclaimPolicy {
    #[default]
    Fixed,
    Fifo,
    Clock,
}

#[repr(C, align(4096))]
#[derive(Clone, Copy)]
struct Table([u64; 512]);

static mut BOOTSTRAP_TABLES: [Table; TABLE_COUNT] = [Table([0; 512]); TABLE_COUNT];

pub(crate) struct Frame(u64);

impl Frame {
    fn copy_page_data(&mut self, data: &[u8]) {
        assert!(data.len() <= PAGE_SIZE as usize);
        // The new frame has no cache or user alias until publication.
        unsafe {
            let pointer = direct_pointer(self.0);
            core::ptr::copy_nonoverlapping(data.as_ptr(), pointer, data.len());
            pointer
                .add(data.len())
                .write_bytes(0, PAGE_SIZE as usize - data.len());
        }
    }
}

struct FileAliases<'a> {
    pages: [MaybeUninit<(&'a UserRoot, u64)>; process::CAPACITY * vmem::RANGE_LIMIT],
    count: usize,
    flags: u64,
}

impl<'a> FileAliases<'a> {
    fn new() -> Self {
        Self {
            pages: [MaybeUninit::uninit(); process::CAPACITY * vmem::RANGE_LIMIT],
            count: 0,
            flags: 0,
        }
    }

    fn reset(&mut self) {
        self.count = 0;
        self.flags = 0;
    }

    fn push(&mut self, root: &'a UserRoot, address: u64, entry: u64) {
        self.pages[self.count].write((root, address));
        self.count += 1;
        self.flags |= entry;
    }

    fn iter(&self) -> impl ExactSizeIterator<Item = (&'a UserRoot, u64)> + '_ {
        self.pages[..self.count].iter().map(|page| {
            // Only push advances count, after initializing the new alias.
            unsafe { *page.assume_init_ref() }
        })
    }
}

#[cfg(smp_lab)]
const FRAME_BATCH_CAPACITY: usize = 16;
#[cfg(smp_lab)]
const FRAME_CACHE_CAPACITY: usize = 8;
#[cfg(smp_lab)]
const FRAME_CACHE_REFILL: usize = 4;
#[cfg(smp_lab)]
const FRAME_CACHE_COUNT: usize = 4;
#[cfg(smp_lab)]
static FRAME_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
#[cfg(smp_lab)]
static FRAME_CACHE_REFILLS: AtomicU64 = AtomicU64::new(0);
#[cfg(smp_lab)]
static FRAME_CACHE_DRAINS: AtomicU64 = AtomicU64::new(0);
#[cfg(smp_lab)]
static FRAME_CACHE_ENABLED: AtomicBool = AtomicBool::new(true);

#[cfg(smp_lab)]
struct FrameCache {
    frames: [Option<Frame>; FRAME_CACHE_CAPACITY],
    len: usize,
}

#[cfg(smp_lab)]
impl FrameCache {
    const fn empty() -> Self {
        Self {
            frames: [const { None }; FRAME_CACHE_CAPACITY],
            len: 0,
        }
    }

    fn take(&mut self) -> Option<Frame> {
        let index = self.len.checked_sub(1)?;
        self.len = index;
        self.frames[index].take()
    }

    fn put(&mut self, frame: Frame) -> Option<Frame> {
        if self.len == FRAME_CACHE_CAPACITY {
            return Some(frame);
        }
        self.frames[self.len] = Some(frame);
        self.len += 1;
        None
    }
}

/// A bounded group of physical frames reserved by one allocator operation.
///
/// The batch owns every frame stored in it. Callers must either pass it to
/// `smp_release_batch` or consume all entries through a mapping operation.
#[cfg(smp_lab)]
pub(crate) struct FrameBatch {
    frames: [Option<Frame>; FRAME_BATCH_CAPACITY],
    len: usize,
}

#[cfg(smp_lab)]
impl FrameBatch {
    fn empty() -> Self {
        Self {
            frames: [const { None }; FRAME_BATCH_CAPACITY],
            len: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn addresses(&self) -> impl Iterator<Item = u64> + '_ {
        self.frames[..self.len]
            .iter()
            .flatten()
            .map(|frame| frame.0)
    }
}

const SWAP_SLOTS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Swapped {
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
}

#[cfg(smp_scheduler_lab)]
#[must_use = "initialize a frame for the file page"]
pub(crate) struct PreparedDiskFilePage {
    backing: BackingId,
    offset: usize,
}

#[cfg(smp_scheduler_lab)]
#[must_use = "map or release the initialized file frame"]
pub(crate) struct CopiedDiskFilePage {
    backing: BackingId,
    offset: usize,
    frame: Frame,
}

#[cfg(smp_scheduler_lab)]
impl PreparedDiskFilePage {
    pub(crate) fn copy(self, mut frame: Frame, data: &[u8]) -> CopiedDiskFilePage {
        frame.copy_page_data(data);
        CopiedDiskFilePage {
            backing: self.backing,
            offset: self.offset,
            frame,
        }
    }
}

enum BackingPageSource<'a> {
    CachedOrInMemory,
    Disk(&'a [u8]),
    #[cfg(smp_scheduler_lab)]
    Prepared(&'a mut Option<Frame>),
}

#[derive(Default)]
struct FrameList(u64);

impl FrameList {
    fn pop(&mut self) -> Option<Frame> {
        let physical = self.0;
        if physical == 0 {
            return None;
        }
        // An unused frame stores the address of the next unused frame.
        self.0 = unsafe { direct_pointer(physical).cast::<u64>().read() };
        Some(Frame(physical))
    }

    fn push(&mut self, frame: Frame) {
        unsafe { direct_pointer(frame.0).cast::<u64>().write(self.0) };
        self.0 = frame.0;
    }
}

struct Frames {
    regions: Regions,
    cursor: Cursor,
    free: FrameList,
    available: usize,
}

impl Frames {
    fn new(regions: Regions) -> Self {
        let cursor = regions.cursor();
        let available = regions
            .as_slice()
            .iter()
            .map(|region| ((region.end - region.start) / PAGE_SIZE) as usize)
            .sum();
        Self {
            regions,
            cursor,
            free: FrameList::default(),
            available,
        }
    }

    fn allocate(&mut self) -> Result<Frame, &'static str> {
        let frame = self
            .free
            .pop()
            .or_else(|| self.cursor.take(&self.regions).map(Frame))
            .ok_or(OUT_OF_FRAMES)?;
        self.available -= 1;
        Ok(frame)
    }

    fn release(&mut self, frame: Frame) {
        self.free.push(frame);
        self.available += 1;
    }
}

#[derive(Clone)]
pub(crate) struct FrameAllocator(Arc<SpinLock<Frames>>);

impl FrameAllocator {
    #[cfg(smp_scheduler_lab)]
    pub(crate) const LOCKED_MAPPING_RESERVE: usize = 3;

    fn new(regions: Regions) -> Self {
        Self(Arc::new(SpinLock::new(Frames::new(regions))))
    }

    fn region(&self, index: usize) -> Option<Region> {
        self.0.lock().regions.as_slice().get(index).copied()
    }

    fn available(&self) -> usize {
        self.0.lock().available
    }

    fn allocate(&self) -> Result<Frame, &'static str> {
        self.0.lock().allocate()
    }

    /// Reserve a data frame without entering RUNTIME. Preserve enough frames
    /// for one guarded user mapping to allocate its data and two levels.
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn try_allocate_data(&self) -> Option<Frame> {
        let mut frames = self.0.try_lock()?;
        if frames.available <= Self::LOCKED_MAPPING_RESERVE {
            return None;
        }
        frames.allocate().ok()
    }

    pub(crate) fn release(&self, frame: Frame) {
        self.0.lock().release(frame);
    }

    fn reserve(&self, count: usize) -> Result<FrameList, ()> {
        let mut reserved = FrameList::default();
        if count == 0 {
            return Ok(reserved);
        }
        let mut frames = self.0.lock();
        if count > frames.available {
            return Err(());
        }
        for _ in 0..count {
            reserved.push(
                frames
                    .allocate()
                    .expect("available frames counted under lock"),
            );
        }
        Ok(reserved)
    }
}

pub struct Memory {
    frames: FrameAllocator,
    #[cfg(smp_lab)]
    frame_caches: [FrameCache; FRAME_CACHE_COUNT],
    shared_frames: SharedFrames,
    backings: Backings,
    root: u64,
    tables_used: usize,
    direct_active: bool,
    nx_enabled: bool,
    swap: [Option<Swapped>; SWAP_SLOTS],
    swap_generation: u64,
    swap_read_pin: Option<SwapKey>,
}

#[derive(Clone, Copy)]
pub(crate) struct CleanupInventory {
    pub(crate) swap_slots: usize,
    pub(crate) swap_pins: usize,
    pub(crate) resident_cache: usize,
}

pub struct UserRoot {
    pml4: Frame,
}

struct UnmappedUserPage {
    data: Frame,
    table: Option<Frame>,
    directory: Option<Frame>,
}

#[cfg(smp_scheduler_lab)]
#[must_use = "retain unmapped user frames until the TLB acknowledgement"]
pub(crate) struct RetiredUserFrames {
    data: [Option<Frame>; PAGES_PER_BACKING],
    tables: [Option<Frame>; 3],
    resident: usize,
}

#[cfg(smp_scheduler_lab)]
impl RetiredUserFrames {
    pub(crate) fn addresses(&self) -> impl Iterator<Item = u64> + '_ {
        self.data
            .iter()
            .chain(&self.tables)
            .flatten()
            .map(|frame| frame.0)
    }

    pub(crate) fn resident(&self) -> usize {
        self.resident
    }
}

#[cfg(smp_scheduler_lab)]
#[must_use = "keep the detached frame reserved until remote TLB acknowledgement"]
pub(crate) struct DetachedUserPage {
    frame: Frame,
    address: u64,
}

#[cfg(smp_scheduler_lab)]
impl DetachedUserPage {
    pub(crate) fn physical_address(&self) -> u64 {
        self.frame.0
    }

    pub(crate) fn address(&self) -> u64 {
        self.address
    }
}

#[cfg(smp_scheduler_lab)]
#[must_use = "install or return the replacement frame"]
pub(crate) struct UserPageReplacement {
    slot: *mut u64,
    old: u64,
    new: Frame,
    address: u64,
}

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

#[cfg(smp_scheduler_lab)]
impl UserPageReplacement {
    /// # Safety
    /// The caller must retain the root and page tables, and must be the sole
    /// writer to the mapping. The returned frame requires remote invalidation
    /// before it can be released.
    pub(crate) unsafe fn install(self) -> DetachedUserPage {
        let entry = unsafe { AtomicU64::from_ptr(self.slot) };
        let flags = self.old & !(PAGE_ADDRESS | ACCESSED | DIRTY);
        let old = entry.swap(flags | self.new.0, Ordering::AcqRel);
        assert_eq!(old & !(ACCESSED | DIRTY), self.old & !(ACCESSED | DIRTY));
        DetachedUserPage {
            frame: Frame(old & PAGE_ADDRESS),
            address: self.address,
        }
    }
}

impl UserRoot {
    pub fn physical_address(&self) -> u64 {
        self.pml4.0
    }
}

#[cfg(smp_scheduler_lab)]
#[must_use = "publish or release the initialized page"]
pub(crate) struct ZeroedAnonymousPage(Frame);

#[cfg(smp_scheduler_lab)]
impl ZeroedAnonymousPage {
    pub(crate) fn zero(frame: Frame) -> Self {
        // The reserved frame is owned by this request and has no user alias.
        unsafe { direct_pointer(frame.0).write_bytes(0, PAGE_SIZE as usize) };
        Self(frame)
    }
}

pub fn init() -> Result<Memory, &'static str> {
    if read_cr3() != BOOT_ROOT {
        return Err("memory manager already initialized");
    }
    let (physical_limit, nx) = cpu_memory_features()?;
    let handoff =
        unsafe { core::slice::from_raw_parts(HANDOFF_ADDRESS as *const u8, HANDOFF_SIZE) };
    let regions = Regions::parse(handoff, physical_limit)?;
    let mut memory = Memory {
        frames: FrameAllocator::new(regions),
        #[cfg(smp_lab)]
        frame_caches: [const { FrameCache::empty() }; FRAME_CACHE_COUNT],
        shared_frames: SharedFrames::default(),
        backings: Backings::default(),
        root: 0,
        tables_used: 0,
        direct_active: false,
        nx_enabled: nx,
        swap: [None; SWAP_SLOTS],
        swap_generation: 0,
        swap_read_pin: None,
    };
    memory.root = memory.allocate_table()?.0;
    memory.map(memory.root, 0, 0, WRITABLE | HUGE)?;
    // Each complete 2 MiB block can use a directory entry. Fragments retain their exact 4 KiB bounds.
    for index in 0.. {
        let Some(region) = memory.frames.region(index) else {
            break;
        };
        let mut physical = region.start;
        while physical < region.end {
            let large = physical.is_multiple_of(LARGE_SIZE) && region.end - physical >= LARGE_SIZE;
            let flags = WRITABLE | if large { HUGE } else { 0 };
            memory.map(memory.root, DIRECT_BASE + physical, physical, flags)?;
            physical += if large { LARGE_SIZE } else { PAGE_SIZE };
        }
    }
    // Reserve the two alias slots without mapping a data frame into either.
    memory.walk_to_leaf(memory.root, ALIAS_A, false, false)?;
    let interrupt_flags: u64;
    unsafe {
        asm!("pushfq", "pop {}", "cli", out(reg) interrupt_flags);
        if nx {
            // EFER.NXE allows the process-loader to map data and stacks as non-executable.
            let low: u32;
            let high: u32;
            asm!("rdmsr", in("ecx") 0xc0000080_u32, out("eax") low, out("edx") high);
            asm!("wrmsr", in("ecx") 0xc0000080_u32, in("eax") low | (1 << 11), in("edx") high);
        }
        let cr0: u64;
        asm!("mov {}, cr0", out(reg) cr0);
        asm!("mov cr0, {}", in(reg) cr0 | (1 << 16)); // Supervisor writes respect read-only PTEs.
        write_cr3(memory.root);
        if interrupt_flags & (1 << 9) != 0 {
            asm!("sti");
        }
    }
    memory.direct_active = true;
    if read_cr3() != memory.root {
        return Err("CR3 did not select the kernel page tables");
    }
    Ok(memory)
}

impl Memory {
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn frame_allocator(&self) -> FrameAllocator {
        self.frames.clone()
    }

    #[cfg(smp_lab)]
    pub(crate) fn smp_map_page(&mut self, address: u64) -> Result<u64, &'static str> {
        let frame = self.frames.allocate()?;
        if let Err(error) = self.map(self.root, address, frame.0, WRITABLE) {
            self.frames.release(frame);
            return Err(error);
        }
        invalidate(address);
        Ok(frame.0)
    }

    #[cfg(smp_lab)]
    pub(crate) fn smp_map_mmio(&mut self, address: u64, physical: u64) -> Result<(), &'static str> {
        self.map(self.root, address, physical, WRITABLE | UNCACHED)?;
        invalidate(address);
        Ok(())
    }

    #[cfg(smp_lab)]
    pub(crate) fn smp_unmap_page(&mut self, address: u64, frame: u64) -> Result<(), &'static str> {
        let entry = self.walk_to_leaf(self.root, address, false, false)?;
        if unsafe { entry.read_volatile() } & (PRESENT | PAGE_ADDRESS) != PRESENT | frame {
            return Err("unexpected SMP test PTE");
        }
        unsafe { entry.write_volatile(0) };
        invalidate(address);
        Ok(())
    }

    #[cfg(smp_lab)]
    pub(crate) fn smp_allocate_page(&mut self) -> Result<u64, &'static str> {
        Ok(self.frames.allocate()?.0)
    }

    #[cfg(smp_lab)]
    fn smp_allocate_page_cached(&mut self) -> Result<u64, &'static str> {
        if !FRAME_CACHE_ENABLED.load(Ordering::Acquire) {
            return Ok(self.frames.allocate()?.0);
        }
        let cache = &mut self.frame_caches[local_cache_index()];
        if let Some(frame) = cache.take() {
            FRAME_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            return Ok(frame.0);
        }
        FRAME_CACHE_REFILLS.fetch_add(1, Ordering::Relaxed);
        // Keep a short local reserve so a burst of faults does not repeatedly
        // traverse the global free-list metadata.
        let mut refill = [const { None }; FRAME_CACHE_REFILL];
        let mut count = 0;
        while count < FRAME_CACHE_REFILL {
            match self.frames.allocate() {
                Ok(frame) => {
                    refill[count] = Some(frame);
                    count += 1;
                }
                Err(error) => {
                    for frame in refill.into_iter().flatten() {
                        self.frames.release(frame);
                    }
                    return Err(error);
                }
            }
        }
        let first = refill[0].take().expect("frame cache refill");
        for frame in refill.into_iter().flatten() {
            if let Some(spill) = cache.put(frame) {
                self.frames.release(spill);
                FRAME_CACHE_DRAINS.fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(first.0)
    }

    #[cfg(smp_lab)]
    pub(crate) fn smp_release_frame(&mut self, physical: u64) {
        self.frames.release(Frame(physical));
    }

    #[cfg(smp_lab)]
    fn smp_release_frame_cached(&mut self, physical: u64) {
        if !FRAME_CACHE_ENABLED.load(Ordering::Acquire) {
            self.frames.release(Frame(physical));
            return;
        }
        let cache = &mut self.frame_caches[local_cache_index()];
        if let Some(frame) = cache.put(Frame(physical)) {
            // Keep half the cache hot and return the excess to the global
            // allocator so other CPUs can acquire it.
            self.frames.release(frame);
            FRAME_CACHE_DRAINS.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[cfg(smp_performance_lab)]
    pub(crate) fn smp_set_frame_cache_enabled(&self, enabled: bool) {
        FRAME_CACHE_ENABLED.store(enabled, Ordering::Release);
    }

    /// Reserve several frames while holding the allocator metadata once.
    ///
    /// The operation is all-or-nothing. If the allocator cannot provide the
    /// requested count, every frame already taken for this batch is returned
    /// before the error is reported.
    #[cfg(smp_lab)]
    pub(crate) fn smp_allocate_batch(&mut self, count: usize) -> Result<FrameBatch, &'static str> {
        if count > FRAME_BATCH_CAPACITY {
            return Err("physical frame batch is too large");
        }
        let mut batch = FrameBatch::empty();
        while batch.len < count {
            match self.smp_allocate_page_cached() {
                Ok(physical) => {
                    batch.frames[batch.len] = Some(Frame(physical));
                    batch.len += 1;
                }
                Err(error) => {
                    self.smp_release_batch(batch);
                    return Err(error);
                }
            }
        }
        Ok(batch)
    }

    #[cfg(smp_lab)]
    pub(crate) fn smp_release_batch(&mut self, batch: FrameBatch) {
        for frame in batch.frames.into_iter().flatten() {
            self.smp_release_frame_cached(frame.0);
        }
    }

    #[cfg(smp_lab)]
    pub(crate) fn smp_release_batch_global(&mut self, batch: FrameBatch) {
        for frame in batch.frames.into_iter().flatten() {
            self.frames.release(frame);
        }
    }

    #[cfg(smp_lab)]
    pub(crate) fn smp_frame_cache_report(&self) {
        writeln!(
            Serial,
            "smp: memory: frame-cache hits={} refills={} drains={} cached={} global={}",
            FRAME_CACHE_HITS.load(Ordering::Relaxed),
            FRAME_CACHE_REFILLS.load(Ordering::Relaxed),
            FRAME_CACHE_DRAINS.load(Ordering::Relaxed),
            self.frame_caches
                .iter()
                .map(|cache| cache.len)
                .sum::<usize>(),
            self.frames.available(),
        )
        .ok();
    }

    /// Clear one user leaf without freeing its data frame or any page tables.
    /// Two tasks may use this root, while the physical frame has one PTE.
    ///
    /// # Safety
    /// The caller must be the sole page-table writer, keep `root` and its page
    /// tables alive, and prevent new dispatches of the root while coordinating
    /// remote invalidation. User mappings use ordinary non-global entries and
    /// CR3 switches must flush them when the root is no longer active.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn smp_detach_user_page(
        &mut self,
        root: &UserRoot,
        address: u64,
    ) -> Result<DetachedUserPage, &'static str> {
        if !address.is_multiple_of(PAGE_SIZE) {
            return Err("SMP detach address is not page-aligned");
        }
        let physical_root = root.physical_address();
        let slot = self
            .user_leaf_slot(physical_root, address, false)
            .ok_or("SMP detach has no user page table")?;
        let entry = unsafe { AtomicU64::from_ptr(slot) };
        let mapped = entry.load(Ordering::Relaxed);
        if mapped & (PRESENT | USER) != PRESENT | USER {
            return Err("SMP detach requires a present user page");
        }
        let frame = mapped & PAGE_ADDRESS;
        if mapped & (COW | SHARED) != 0 || self.shared_frames.contains(frame) {
            return Err("SMP detach requires an exclusively mapped frame");
        }
        // A remote page walk can still update A/D. An atomic exchange clears
        // the whole entry before the runtime publishes the shootdown request.
        entry.swap(0, Ordering::AcqRel);
        if read_cr3() == physical_root {
            invalidate(address);
        }
        Ok(DetachedUserPage {
            frame: Frame(frame),
            address,
        })
    }

    /// # Safety
    /// Every core that could retain the detached translation must already
    /// have acknowledged its invalidation or a flushing switch away from the
    /// root. No kernel alias may still access the frame after this call.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn smp_release_detached_page(&mut self, page: DetachedUserPage) {
        self.smp_release_frame(page.frame.0);
    }

    /// Reserve a new data frame for one existing private page and fill its
    /// first byte before publishing the replacement PTE.
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn smp_prepare_user_replacement(
        &mut self,
        root: &UserRoot,
        address: u64,
        first_byte: u8,
    ) -> Result<UserPageReplacement, &'static str> {
        if !address.is_multiple_of(PAGE_SIZE) {
            return Err("SMP replacement address is not page-aligned");
        }
        let slot = self
            .user_leaf_slot(root.physical_address(), address, false)
            .ok_or("SMP replacement has no user page table")?;
        let old = unsafe { AtomicU64::from_ptr(slot) }.load(Ordering::Relaxed);
        if old & (PRESENT | USER | COW | SHARED) != PRESENT | USER
            || self.shared_frames.contains(old & PAGE_ADDRESS)
        {
            return Err("SMP replacement requires an exclusively mapped frame");
        }
        let new = self.frames.allocate()?;
        unsafe {
            let pointer = direct_pointer(new.0);
            pointer.write_bytes(0, PAGE_SIZE as usize);
            pointer.write(first_byte);
        }
        Ok(UserPageReplacement {
            slot,
            old,
            new,
            address,
        })
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn smp_cancel_user_replacement(&mut self, replacement: UserPageReplacement) {
        self.frames.release(replacement.new);
    }

    /// Map a zeroed control page in both roots and return its physical alias
    /// as a page-aligned pointer. Identical roots use one PTE.
    ///
    /// # Safety
    /// The caller must have exclusive access to both address spaces during
    /// setup. Keep the control page alive for any use of the returned pointer.
    /// While the page is published, use aligned atomic Rust and x86 accesses
    /// of matching sizes for each control word. Distinct words may differ in
    /// width when their byte ranges do not overlap.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn smp_map_shared_control_page(
        &mut self,
        first: &UserRoot,
        second: &UserRoot,
        address: u64,
    ) -> Result<*mut u8, &'static str> {
        if !(ALIAS_A..USER_END).contains(&address) || !address.is_multiple_of(PAGE_SIZE) {
            return Err("SMP control page address outside the private mapping range");
        }
        if !self.nx_enabled {
            return Err("CPU does not support non-executable pages");
        }
        let flags = USER | WRITABLE | NX | SHARED;
        let frame = self.frames.allocate()?;
        let pointer = direct_pointer(frame.0);
        unsafe { pointer.write_bytes(0, PAGE_SIZE as usize) };
        if let Err(error) = self.map(first.physical_address(), address, frame.0, flags) {
            self.frames.release(frame);
            return Err(error);
        }
        if first.physical_address() != second.physical_address() {
            if let Err(error) = self.shared_frames.retain(frame.0) {
                self.unmap_user_page(first, address);
                return Err(error);
            }
            if let Err(error) = self.map(second.physical_address(), address, frame.0, flags) {
                self.release_user_frame(frame);
                self.unmap_user_page(first, address);
                return Err(error);
            }
        }
        if [first.physical_address(), second.physical_address()].contains(&read_cr3()) {
            invalidate(address);
        }
        Ok(pointer)
    }

    /// Return the physical alias of an aligned 64-bit user control word.
    ///
    /// # Safety
    /// Keep the mapping and its frame alive while using the pointer. Once
    /// another core can access the control word, both sides must use aligned
    /// atomic accesses to it of the same width.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn smp_control_word(
        &self,
        root: &UserRoot,
        address: u64,
    ) -> Result<*const AtomicU64, &'static str> {
        if !address.is_multiple_of(core::mem::align_of::<AtomicU64>() as u64) {
            return Err("SMP control word address is not aligned");
        }
        let slot = self
            .user_leaf_slot(root.physical_address(), address, true)
            .ok_or("SMP control word has no user page table")?;
        let entry = unsafe { AtomicU64::from_ptr(slot) }.load(Ordering::Relaxed);
        if entry & (PRESENT | USER | WRITABLE) != PRESENT | USER | WRITABLE {
            return Err("SMP control word requires a writable user page");
        }
        Ok(direct_pointer((entry & PAGE_ADDRESS) + address % PAGE_SIZE).cast())
    }

    pub fn available_pages(&self) -> usize {
        #[cfg(smp_lab)]
        {
            self.frames.available()
                + self
                    .frame_caches
                    .iter()
                    .map(|cache| cache.len)
                    .sum::<usize>()
        }
        #[cfg(not(smp_lab))]
        {
            self.frames.available()
        }
    }

    pub(crate) fn cleanup_inventory(&self) -> CleanupInventory {
        CleanupInventory {
            swap_slots: self.swap.iter().flatten().count(),
            swap_pins: usize::from(self.swap_read_pin.is_some()),
            resident_cache: self.backings.resident.len(),
        }
    }

    pub fn root(&self) -> u64 {
        self.root
    }

    pub fn verify_aliases(&mut self) -> Result<(), &'static str> {
        let frame = self.install_aliases()?;
        let result = self.read_aliases_and_unmap_second(&frame);
        self.unmap_kernel_alias(ALIAS_A);
        self.unmap_kernel_alias(FAULT_ADDRESS);
        let physical = frame.0;
        self.frames.release(frame);
        result?;
        let recycled = self.frames.allocate()?;
        let reused = recycled.0 == physical;
        self.frames.release(recycled);
        if !reused {
            return Err("allocator did not reuse the released test frame");
        }
        writeln!(Serial, "memory: recycled frame={physical:#x}").ok();
        Ok(())
    }

    pub fn fault_alias(&mut self) -> Result<(), &'static str> {
        let frame = self.install_aliases()?;
        if let Err(error) = self.read_aliases_and_unmap_second(&frame) {
            self.unmap_kernel_alias(ALIAS_A);
            self.unmap_kernel_alias(FAULT_ADDRESS);
            self.frames.release(frame);
            return Err(error);
        }
        // The exception handler checks CR2 and terminates this dedicated experiment.
        unsafe { asm!("mov rax, [{}]", in(reg) FAULT_ADDRESS, out("rax") _, options(nostack)) };
        self.unmap_kernel_alias(ALIAS_A);
        self.frames.release(frame);
        Err("unmapped alias unexpectedly remained readable")
    }

    pub fn create_user_root(&mut self) -> Result<UserRoot, &'static str> {
        let root = self.allocate_table()?;
        let low = match self.allocate_table() {
            Ok(low) => low,
            Err(error) => {
                self.frames.release(root);
                return Err(error);
            }
        };
        unsafe {
            let kernel_root = self.table(self.root);
            let user_root = self.table(root.0);
            let kernel_low = self.table(kernel_root.read() & PAGE_ADDRESS);
            // User roots share the supervisor identity mapping and RAM direct map.
            self.table(low.0).write(kernel_low.read());
            user_root.write(low.0 | PRESENT | WRITABLE | USER);
            core::ptr::copy_nonoverlapping(kernel_root.add(256), user_root.add(256), 256);
        }
        Ok(UserRoot { pml4: root })
    }

    pub fn map_user_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        writable: bool,
        executable: bool,
    ) -> Result<*mut u8, &'static str> {
        if !(ALIAS_A..USER_END).contains(&address) || !address.is_multiple_of(PAGE_SIZE) {
            return Err("user page address outside the private mapping range");
        }
        if !executable && !self.nx_enabled {
            return Err("CPU does not support non-executable pages");
        }
        let mut flags = USER;
        if writable {
            flags |= WRITABLE;
        }
        if !executable {
            flags |= NX;
        }
        let frame = self.frames.allocate()?;
        let pointer = direct_pointer(frame.0);
        unsafe { pointer.write_bytes(0, PAGE_SIZE as usize) };
        if let Err(error) = self.map(root.physical_address(), address, frame.0, flags) {
            self.frames.release(frame);
            return Err(error);
        }
        if read_cr3() == root.physical_address() {
            invalidate(address);
        }
        Ok(pointer)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn finish_anonymous_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        writable: Option<bool>,
        ZeroedAnonymousPage(frame): ZeroedAnonymousPage,
    ) -> bool {
        if let Some(writable) = writable.filter(|_| self.nx_enabled) {
            let flags = USER | NX | if writable { WRITABLE } else { 0 };
            if self
                .map(root.physical_address(), address, frame.0, flags)
                .is_ok()
            {
                if read_cr3() == root.physical_address() {
                    invalidate(address);
                }
                return true;
            }
        }
        self.frames.release(frame);
        false
    }

    pub(crate) fn fork_user_root(
        &mut self,
        parent: &UserRoot,
    ) -> Result<(UserRoot, usize), &'static str> {
        let child = self.create_user_root()?;
        let mut shared = 0;
        // Fully build the child tree before changing the parent's permissions.
        // Its private entries are also the rollback log for frame references.
        for (address, parent_slot) in self.private_page_slots(parent) {
            let entry = unsafe { parent_slot.read() };
            let mapped = self
                .walk_to_leaf(child.physical_address(), address, false, true)
                .and_then(|child_slot| {
                    self.shared_frames.retain(entry & PAGE_ADDRESS)?;
                    unsafe { child_slot.write(fork_entry(entry)) };
                    Ok(())
                });
            if let Err(error) = mapped {
                self.release_user_root(child);
                return Err(error);
            }
            shared += 1;
        }
        for (_, slot) in self.private_page_slots(parent) {
            let entry = unsafe { slot.read() };
            let updated = fork_entry(entry);
            if updated != entry {
                unsafe { slot.write(updated) };
            }
        }
        if read_cr3() == parent.physical_address() {
            unsafe { write_cr3(parent.physical_address()) };
        }
        Ok((child, shared))
    }

    fn private_page_slots(&self, root: &UserRoot) -> impl Iterator<Item = (u64, *mut u64)> + use<> {
        let entry = unsafe { self.private_directory_slot(root).read() };
        let directory = (entry & PRESENT != 0).then(|| self.table(entry & PAGE_ADDRESS));
        (0..512)
            .filter_map(move |index| {
                let entry = unsafe { directory?.add(index).read() };
                let table = (entry & PRESENT != 0)
                    .then(|| direct_pointer(entry & PAGE_ADDRESS).cast::<u64>())?;
                Some((index, table))
            })
            .flat_map(|(index, table)| {
                (0..512).filter_map(move |page| {
                    let slot = unsafe { table.add(page) };
                    let entry = unsafe { slot.read() };
                    let address = ALIAS_A + index as u64 * LARGE_SIZE + page as u64 * PAGE_SIZE;
                    (entry & PRESENT != 0).then_some((address, slot))
                })
            })
    }

    unsafe fn private_directory_slot(&self, root: &UserRoot) -> *mut u64 {
        let entry = AtomicU64::from_ptr(self.table(root.physical_address()));
        let low = self.table(entry.load(Ordering::Relaxed) & PAGE_ADDRESS);
        // PDPT slot 0 is shared with the kernel, while slot 1 owns user mappings.
        low.add(1)
    }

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
            self.frames.release(replacement);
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
        writeln!(Serial, "cow: {event} pid={pid} address={address:#x} mode={mode} pages-before={before} pages-after={}", self.available_pages()).ok();
        Ok(())
    }

    pub(crate) fn user_page_present(&self, root: &UserRoot, address: u64) -> bool {
        self.user_leaf(root.physical_address(), address, false)
            .is_some()
    }

    /// Read a naturally aligned futex word through the direct map. The
    /// caller must keep the backing and mapping stable for the atomic read.
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn read_futex_word(&self, root: &UserRoot, address: u64) -> Result<u32, ()> {
        if !address.is_multiple_of(core::mem::align_of::<AtomicU32>() as u64) {
            return Err(());
        }
        let physical = self.user_frame(root, address).ok_or(())?;
        let word = direct_pointer(physical + address % PAGE_SIZE).cast::<u32>();
        Ok(unsafe { AtomicU32::from_ptr(word) }.load(Ordering::Acquire))
    }

    pub(crate) fn user_frame(&self, root: &UserRoot, address: u64) -> Option<u64> {
        let slot = self.user_leaf(root.physical_address(), address, false)?;
        Some(unsafe { slot.read() } & PAGE_ADDRESS)
    }

    pub(crate) fn anonymous_swap_candidate(
        &self,
        root: &UserRoot,
        allowed: impl Fn(u64) -> bool,
    ) -> Option<u64> {
        self.private_page_slots(root).find_map(|(address, slot)| {
            let entry = unsafe { slot.read() };
            (entry & (USER | COW | SHARED) == USER
                && !self.shared_frames.contains(entry & PAGE_ADDRESS)
                && allowed(address))
            .then_some(address)
        })
    }

    pub(crate) fn user_executable(&self, root: &UserRoot, address: u64) -> bool {
        self.pte_flags(root, address)
            .is_some_and(|flags| flags & NX == 0)
    }

    pub(crate) fn pte_flags(&self, root: &UserRoot, address: u64) -> Option<u64> {
        let slot = self.user_leaf(root.physical_address(), address, false)?;
        Some(unsafe { slot.read() } & !PAGE_ADDRESS)
    }

    pub(crate) fn clear_accessed_dirty(&mut self, root: &UserRoot, address: u64) -> bool {
        let Some(slot) = self.user_leaf(root.physical_address(), address, false) else {
            return false;
        };
        unsafe { slot.write(slot.read() & !(ACCESSED | DIRTY)) };
        if read_cr3() == root.physical_address() {
            invalidate(address);
        }
        true
    }

    pub(crate) fn set_user_writable(
        &mut self,
        root: &UserRoot,
        address: u64,
        writable: bool,
    ) -> bool {
        let Some(slot) = self.user_leaf_slot(root.physical_address(), address, false) else {
            return false;
        };
        let entry = unsafe { AtomicU64::from_ptr(slot) };
        // A page walk can set A/D while the syscall updates protection.
        // Retry with the current entry so those bits survive the update.
        let updated = entry.try_update(Ordering::AcqRel, Ordering::Relaxed, |old| {
            if old & (PRESENT | USER) != PRESENT | USER {
                return None;
            }
            let permissions = if !writable {
                0
            } else if old & SHARED == 0 && self.shared_frames.contains(old & PAGE_ADDRESS) {
                COW
            } else {
                WRITABLE
            };
            Some((old & !(WRITABLE | COW)) | permissions)
        });
        if updated.is_err() {
            return false;
        }
        if read_cr3() == root.physical_address() {
            invalidate(address);
        }
        true
    }

    pub(crate) fn reclaim_file_page<'a>(
        &mut self,
        id: BackingId,
        offset: usize,
        spaces: impl Iterator<Item = &'a Task>,
    ) -> bool {
        let Some(frame) = self
            .backings
            .get_mut(id)
            .frames
            .get(offset)
            .copied()
            .flatten()
            .map(|frame| frame.get())
        else {
            return false;
        };
        let mut aliases = FileAliases::new();
        self.collect_file_aliases(id, offset, frame, spaces, &mut aliases);
        if aliases.flags & DIRTY != 0 {
            writeln!(Serial, "page-cache: skip-dirty id={id} offset={offset}").ok();
            return false;
        }
        if !self.complete_file_aliases(frame, &aliases) {
            return false;
        }
        let frame = self.take_clean_file_page(id, offset, frame, aliases.iter());
        self.frames.release(frame);
        true
    }

    fn take_clean_file_page<'a>(
        &mut self,
        id: BackingId,
        offset: usize,
        frame: u64,
        aliases: impl ExactSizeIterator<Item = (&'a UserRoot, u64)>,
    ) -> Frame {
        #[cfg(smp_performance_lab)]
        let count = aliases.len() as u64;
        #[cfg(smp_performance_lab)]
        crate::smp::performance::event("file-reclaim-selected", 0, frame, count);
        for (root, address) in aliases {
            assert!(self.unmap_user_page(root, address));
            writeln!(
                Serial,
                "page-cache: unmap root={:#x} address={address:#x} frame={frame:#x}",
                root.physical_address()
            )
            .ok();
        }
        self.take_unmapped_file_page(
            offset,
            frame,
            #[cfg(smp_performance_lab)]
            count,
            |backings| backings.take_frame(id, offset),
        )
    }

    fn take_unmapped_file_page(
        &mut self,
        offset: usize,
        frame: u64,
        #[cfg(smp_performance_lab)] count: u64,
        take_frame: impl FnOnce(&mut Backings) -> Option<u64>,
    ) -> Frame {
        #[cfg(smp_performance_lab)]
        crate::smp::performance::event("file-reclaim-unmapped", 0, frame, count);
        assert!(!self.shared_frames.contains(frame));
        #[cfg(smp_performance_lab)]
        let start = crate::smp::performance::trace_timestamp();
        let backing_frame = take_frame(&mut self.backings);
        #[cfg(smp_performance_lab)]
        crate::smp::performance::trace_elapsed("file-reclaim-backing", 0, frame, start);
        assert_eq!(backing_frame, Some(frame));
        writeln!(
            Serial,
            "page-cache: reclaim frame={frame:#x} offset={offset}"
        )
        .ok();
        Frame(frame)
    }

    fn collect_file_aliases<'a>(
        &self,
        id: BackingId,
        offset: usize,
        frame: u64,
        spaces: impl Iterator<Item = &'a Task>,
        aliases: &mut FileAliases<'a>,
    ) {
        aliases.reset();
        for task in spaces {
            let root = task.user_root();
            task.for_each_file_page_address(id, offset, |address| {
                let Some(pte) = self.user_leaf_slot(root.physical_address(), address, false) else {
                    return;
                };
                let entry = unsafe { pte.read() };
                if entry & (PAGE_ADDRESS | PRESENT | USER) == frame | PRESENT | USER {
                    aliases.push(root, address, entry);
                }
            });
        }
    }

    fn collect_resident_aliases<'a>(
        &self,
        page: ResidentPage,
        spaces: impl Iterator<Item = &'a Task> + Clone,
        aliases: &mut FileAliases<'a>,
    ) {
        if let Some((root, entry)) = self.hinted_file_alias(page, spaces.clone()) {
            aliases.reset();
            aliases.push(root, page.mapped_address, entry);
            return;
        }
        self.collect_file_aliases(page.id, page.offset, page.frame, spaces, aliases);
    }

    fn hinted_file_alias<'a>(
        &self,
        page: ResidentPage,
        spaces: impl Iterator<Item = &'a Task>,
    ) -> Option<(&'a UserRoot, u64)> {
        // At two references the cache owns one and there can be one live
        // alias. Recover the root only from the scheduler's quiesced set.
        if self.shared_frames.references(page.frame) != 2 {
            return None;
        }
        let root = spaces
            .map(Task::user_root)
            .find(|root| root.physical_address() == page.mapped_root)?;
        let pte = self.user_leaf_slot(root.physical_address(), page.mapped_address, false)?;
        let entry = unsafe { AtomicU64::from_ptr(pte) }.load(Ordering::Relaxed);
        (entry & (PAGE_ADDRESS | PRESENT | USER) == page.frame | PRESENT | USER)
            .then_some((root, entry))
    }

    fn complete_file_aliases(&self, frame: u64, aliases: &FileAliases<'_>) -> bool {
        // The cache owns one reference. Extra references can belong to active
        // roots or pending retirements that the caller has excluded.
        self.shared_frames.references(frame) == aliases.count + 1
    }

    fn clear_file_accessed(&self, aliases: &FileAliases<'_>) {
        let active = read_cr3();
        for (root, address) in aliases.iter() {
            let root = root.physical_address();
            let pte = self
                .user_leaf_slot(root, address, false)
                .expect("validated file alias");
            let entry = unsafe { pte.read() };
            if entry & ACCESSED != 0 {
                unsafe { pte.write(entry & !ACCESSED) };
                if root == active {
                    invalidate(address);
                }
            }
        }
    }

    pub(crate) fn reclaim_one_file_page<'a>(
        &mut self,
        spaces: impl Iterator<Item = &'a Task> + Clone,
        policy: ReclaimPolicy,
        protected_frame: Option<u64>,
    ) -> bool {
        let mut first = FileAliases::new();
        let mut second = FileAliases::new();
        let mut selected = &mut first;
        let candidate = match policy {
            ReclaimPolicy::Fixed | ReclaimPolicy::Fifo => {
                let mut probe = &mut second;
                let mut candidate = None;
                let mut best_key = None;
                for page in self.backings.resident.iter().copied() {
                    let key = match policy {
                        ReclaimPolicy::Fixed => (page.id.get(), page.offset),
                        _ => (page.admission, 0),
                    };
                    if Some(page.frame) == protected_frame
                        || best_key.is_some_and(|best| key >= best)
                    {
                        continue;
                    }
                    self.collect_resident_aliases(page, spaces.clone(), probe);
                    if probe.flags & DIRTY == 0 && self.complete_file_aliases(page.frame, probe) {
                        candidate = Some(page);
                        best_key = Some(key);
                        mem::swap(&mut selected, &mut probe);
                    }
                }
                candidate
            }
            ReclaimPolicy::Clock => {
                let mut candidate = None;
                // The second pass can select pages that received a second chance.
                for _ in 0..2 * self.backings.resident.len() {
                    let page = self.backings.resident[0];
                    if Some(page.frame) != protected_frame {
                        self.collect_resident_aliases(page, spaces.clone(), selected);
                        if selected.flags & DIRTY == 0
                            && self.complete_file_aliases(page.frame, selected)
                        {
                            if selected.flags & ACCESSED == 0 {
                                candidate = Some(page);
                                break;
                            }
                            self.clear_file_accessed(selected);
                        }
                    }
                    self.backings.resident.rotate_left(1);
                }
                candidate
            }
        };
        let Some(page) = candidate else {
            return false;
        };
        let frame = self.take_clean_file_page(page.id, page.offset, page.frame, selected.iter());
        self.frames.release(frame);
        true
    }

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
        self.swap[slot].is_some() || self.swap_read_pin.is_some_and(|key| key.slot == slot)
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
            self.frames.release(frame);
            return Ok(());
        };
        if let Err(error) = self.validate_swap_slot(root, key) {
            self.frames.release(frame);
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

    pub(crate) fn unmap_user_page(&mut self, root: &UserRoot, address: u64) -> bool {
        let Some(page) = self.detach_user_page(root, address, None) else {
            return false;
        };
        self.release_unmapped_user_page(root, address, page);
        true
    }

    fn release_unmapped_user_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        page: UnmappedUserPage,
    ) {
        if read_cr3() == root.physical_address() {
            invalidate(address);
        }
        self.release_user_frame(page.data);
        for frame in [page.table, page.directory].into_iter().flatten() {
            self.frames.release(frame);
        }
    }

    /// # Safety
    /// The caller must serialize page-table writers, retain the root and
    /// prevent redispatch while coordinating remote invalidation.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn detach_user_range(
        &mut self,
        root: &UserRoot,
        start: u64,
        end: u64,
    ) -> RetiredUserFrames {
        // At most 64 consecutive leaves can span two tables. Both tables
        // are beneath the one private page directory of this user root.
        const { assert!(PAGES_PER_BACKING <= 512) };
        assert!(end - start <= PAGES_PER_BACKING as u64 * PAGE_SIZE);
        let mut retired = RetiredUserFrames {
            data: [const { None }; PAGES_PER_BACKING],
            tables: [const { None }; 3],
            resident: 0,
        };
        let mut table_count = 0;
        for address in (start..end).step_by(PAGE_SIZE as usize) {
            if let Some(page) = self.detach_user_page(root, address, None) {
                retired.data[retired.resident] = Some(page.data);
                retired.resident += 1;
                for frame in [page.table, page.directory].into_iter().flatten() {
                    retired.tables[table_count] = Some(frame);
                    table_count += 1;
                }
            }
        }
        retired
    }

    /// # Safety
    /// Every CPU must have invalidated this range or flushed the user root.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn release_retired_user_frames(&mut self, retired: RetiredUserFrames) {
        for frame in retired.data.into_iter().flatten() {
            self.release_user_frame(frame);
        }
        for frame in retired.tables.into_iter().flatten() {
            self.frames.release(frame);
        }
    }

    fn detach_user_page(
        &self,
        root: &UserRoot,
        address: u64,
        clean_cache_frame: Option<u64>,
    ) -> Option<UnmappedUserPage> {
        assert!((ALIAS_A..USER_END).contains(&address) && address.is_multiple_of(PAGE_SIZE));
        let (mask, required) = if clean_cache_frame.is_some() {
            (PRESENT | USER | HUGE, PRESENT | USER)
        } else {
            (PRESENT, PRESENT)
        };
        unsafe {
            // The root and its low PDPT keep the shared supervisor mapping. Only
            // detach page tables owned by the PDPT's private user slot.
            let directory_slot = AtomicU64::from_ptr(self.private_directory_slot(root));
            let directory_entry = directory_slot.load(Ordering::Relaxed);
            if directory_entry & mask != required {
                return None;
            }
            let directory_frame = directory_entry & PAGE_ADDRESS;
            let directory = self.table(directory_frame);
            let table_slot = AtomicU64::from_ptr(directory.add(page_index(address, 21)));
            let table_entry = table_slot.load(Ordering::Relaxed);
            if table_entry & mask != required {
                return None;
            }
            let table_frame = table_entry & PAGE_ADDRESS;
            let table = self.table(table_frame);
            let leaf = AtomicU64::from_ptr(table.add(page_index(address, 12)));
            if let Some(frame) = clean_cache_frame {
                // The caller holds a quiesced root, so the validated leaf
                // remains stable until the following detach.
                let entry = leaf.load(Ordering::Relaxed);
                if entry & (PAGE_ADDRESS | PRESENT | USER | DIRTY) != frame | PRESENT | USER {
                    return None;
                }
                #[cfg(smp_performance_lab)]
                crate::smp::performance::event("file-reclaim-selected", 0, frame, 1);
            }
            let entry = leaf.swap(0, Ordering::AcqRel);
            if entry & PRESENT == 0 {
                return None;
            }
            let mut removed = UnmappedUserPage {
                data: Frame(entry & PAGE_ADDRESS),
                table: None,
                directory: None,
            };
            if table_empty(table) {
                // Remove parent links before invalidation so a post-ACK
                // page walk cannot recache a link about to be reclaimed.
                table_slot.swap(0, Ordering::AcqRel);
                removed.table = Some(Frame(table_frame));
                if table_empty(directory) {
                    directory_slot.swap(0, Ordering::AcqRel);
                    removed.directory = Some(Frame(directory_frame));
                }
            }
            Some(removed)
        }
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
        let mut copied = 0;
        for (address, count) in self.user_chunks(root, address, destination.len())? {
            let slot = self.user_leaf(root, address, false).ok_or(())?;
            // The walker checks each present user mapping and the in-page bounds.
            unsafe {
                let entry = slot.read();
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
        let end = address.checked_add(length as u64).ok_or(())?;
        if address < ALIAS_A || end > USER_END || root == self.root {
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

    fn user_leaf(&self, root: u64, address: u64, writable: bool) -> Option<*mut u64> {
        let slot = self.user_leaf_slot(root, address, writable)?;
        let entry = unsafe { slot.read() };
        (entry & (PRESENT | USER) == (PRESENT | USER)).then_some(slot)
    }

    fn user_leaf_slot(&self, root: u64, address: u64, writable: bool) -> Option<*mut u64> {
        if root == self.root {
            return None;
        }
        // The caller uses the active root or serializes page-table writers.
        unsafe { walk_user_leaf_slot(root, address, writable) }
    }

    pub fn activate_kernel_root(&self) {
        unsafe { write_cr3(self.root) };
    }

    pub fn release_user_root(&mut self, root: UserRoot) {
        self.release_swap_range(root.physical_address(), ALIAS_A, USER_END);
        if read_cr3() == root.physical_address() {
            self.activate_kernel_root();
        }
        unsafe {
            let low = self.table(root.physical_address()).read() & PAGE_ADDRESS;
            // Only PDPT slot 1 owns private mappings. Slot 0 is shared with the kernel.
            let private = self.private_directory_slot(&root).read();
            if private & PRESENT != 0 {
                self.release_subtree(private & PAGE_ADDRESS, 2);
            }
            self.frames.release(Frame(low));
        }
        self.frames.release(root.pml4);
    }

    unsafe fn release_subtree(&mut self, physical: u64, levels: usize) {
        let table = self.table(physical);
        for index in 0..512 {
            let entry = table.add(index).read();
            if entry & PRESENT != 0 {
                let child = entry & PAGE_ADDRESS;
                if levels == 1 {
                    self.release_user_frame(Frame(child));
                } else {
                    self.release_subtree(child, levels - 1);
                }
            }
        }
        self.frames.release(Frame(physical));
    }

    fn release_user_frame(&mut self, frame: Frame) {
        if self.shared_frames.release(frame.0) {
            self.frames.release(frame);
        }
    }

    pub(crate) fn reserve_backing(&mut self) -> Option<BackingId> {
        self.backings.reserve()
    }

    pub(crate) fn has_backing(&self, id: BackingId) -> bool {
        self.backings.contains(id)
    }

    pub(crate) fn reserve_file_backing(&mut self, data: &'static [u8]) -> Option<BackingId> {
        self.backings.reserve_file(data)
    }

    pub(crate) fn reserve_disk_backing(&mut self) -> Option<BackingId> {
        self.backings.reserve_disk()
    }

    pub(crate) fn disk_page_cached(&mut self, id: BackingId) -> bool {
        self.backings.get_mut(id).frames[0].is_some()
    }

    pub(crate) fn map_disk_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        id: BackingId,
        bytes: Option<&[u8]>,
    ) -> Result<u64, &'static str> {
        let source = match bytes {
            Some(bytes) => BackingPageSource::Disk(bytes),
            None if self.disk_page_cached(id) => BackingPageSource::CachedOrInMemory,
            None => return Err("disk page has not completed"),
        };
        self.map_backing_page(root, address, id, 0, 0, source)
            .map(|(frame, _)| frame)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn prepare_disk_file_page(&mut self, id: BackingId) -> Option<PreparedDiskFilePage> {
        if !self.backings.contains(id) || self.disk_page_cached(id) {
            return None;
        }
        Some(PreparedDiskFilePage {
            backing: id,
            offset: 0,
        })
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn prepare_fault_backing(
        &mut self,
        id: BackingId,
        offset: usize,
        shared: bool,
    ) -> Option<(PreparedDiskFilePage, &'static [u8])> {
        if !self.backings.contains(id) {
            return None;
        }
        let backing = self.backings.get_mut(id);
        if backing.frames.get(offset)?.is_some() {
            return None;
        }
        let page = match backing.source {
            None if shared => &[],
            Some(source) if !shared => {
                let start = offset * PAGE_SIZE as usize;
                let end = (start + PAGE_SIZE as usize).min(source.len());
                if start >= end {
                    return None;
                }
                &source[start..end]
            }
            _ => return None,
        };
        Some((
            PreparedDiskFilePage {
                backing: id,
                offset,
            },
            page,
        ))
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn release_copied_disk_file_page(&mut self, page: CopiedDiskFilePage) {
        self.frames.release(page.frame);
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn map_copied_disk_file_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        id: BackingId,
        copied: CopiedDiskFilePage,
    ) -> Result<u64, &'static str> {
        if copied.backing != id || copied.offset != 0 || !self.backings.contains(id) {
            self.release_copied_disk_file_page(copied);
            return Err("staged disk page backing changed");
        }
        self.map_copied_file_page(root, address, 0, copied)
            .map(|(frame, _)| frame)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn map_copied_fault_backing(
        &mut self,
        root: &UserRoot,
        address: u64,
        writable: bool,
        shared: bool,
        copied: CopiedDiskFilePage,
    ) -> Result<(u64, bool), &'static str> {
        if !self.backings.contains(copied.backing)
            || self.backings.get_mut(copied.backing).source.is_none() != shared
        {
            self.release_copied_disk_file_page(copied);
            return Err("staged fault backing changed");
        }
        let flags = if shared {
            SHARED | if writable { WRITABLE } else { 0 }
        } else if writable {
            COW
        } else {
            0
        };
        self.map_copied_file_page(root, address, flags, copied)
    }

    #[cfg(smp_scheduler_lab)]
    fn map_copied_file_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        flags: u64,
        copied: CopiedDiskFilePage,
    ) -> Result<(u64, bool), &'static str> {
        let mut frame = Some(copied.frame);
        let mapped = self.map_backing_page(
            root,
            address,
            copied.backing,
            copied.offset,
            flags,
            BackingPageSource::Prepared(&mut frame),
        );
        // A cache hit or preflight error leaves the staging frame untouched.
        if let Some(unused) = frame {
            self.frames.release(unused);
        }
        mapped
    }

    pub(crate) fn retain_backing(&mut self, id: BackingId) {
        self.backings.get_mut(id).regions += 1;
    }

    pub(crate) fn release_backing(&mut self, id: BackingId) -> usize {
        let (remaining, dropped) = self.backings.release(id);
        if let Some(backing) = dropped {
            for frame in backing.frames.into_iter().flatten() {
                self.release_user_frame(Frame(frame.get()));
            }
        }
        remaining
    }

    pub(crate) fn map_shared_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        writable: bool,
        id: BackingId,
        offset: usize,
    ) -> Result<(u64, bool), &'static str> {
        self.map_backing_page(
            root,
            address,
            id,
            offset,
            SHARED | if writable { WRITABLE } else { 0 },
            BackingPageSource::CachedOrInMemory,
        )
    }

    pub(crate) fn map_file_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        id: BackingId,
        offset: usize,
        writable: bool,
    ) -> Result<(u64, bool), &'static str> {
        self.map_backing_page(
            root,
            address,
            id,
            offset,
            if writable { COW } else { 0 },
            BackingPageSource::CachedOrInMemory,
        )
    }

    fn map_backing_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        id: BackingId,
        offset: usize,
        flags: u64,
        input: BackingPageSource<'_>,
    ) -> Result<(u64, bool), &'static str> {
        assert!((ALIAS_A..USER_END).contains(&address) && address.is_multiple_of(PAGE_SIZE));
        if !self.nx_enabled {
            return Err("CPU does not support non-executable pages");
        }
        let (existing, source, archive) = {
            let backing = self.backings.get_mut(id);
            let frame = *backing
                .frames
                .get(offset)
                .ok_or("backing page offset outside the object")?;
            let source: &[u8] = match backing.source {
                Some(bytes) => {
                    let start = offset * PAGE_SIZE as usize;
                    if start >= bytes.len() {
                        return Err("file mapping page begins at or beyond EOF");
                    }
                    let end = (start + PAGE_SIZE as usize).min(bytes.len());
                    &bytes[start..end]
                }
                None => match &input {
                    BackingPageSource::Disk(bytes) => bytes,
                    _ => &[],
                },
            };
            (frame, source, backing.source.is_some())
        };
        if existing.is_none() && archive {
            self.backings
                .resident
                .try_reserve(1)
                .map_err(|_| "file-cache admission allocation failed")?;
        }
        let physical = match existing {
            Some(frame) => frame.get(),
            #[cfg(smp_scheduler_lab)]
            None if matches!(&input, BackingPageSource::Prepared(_)) => {
                let BackingPageSource::Prepared(frame) = input else {
                    unreachable!()
                };
                frame.take().expect("prepared disk-file frame").0
            }
            None => {
                let mut frame = self.frames.allocate()?;
                frame.copy_page_data(source);
                frame.0
            }
        };
        if let Err(error) = self.shared_frames.retain(physical) {
            if existing.is_none() {
                self.frames.release(Frame(physical));
            }
            return Err(error);
        }
        if let Err(error) = self.map(
            root.physical_address(),
            address,
            physical,
            USER | NX | flags,
        ) {
            self.release_user_frame(Frame(physical));
            if existing.is_none() {
                self.frames.release(Frame(physical));
            }
            return Err(error);
        }
        if existing.is_none() {
            if archive {
                self.backings.admit_file_page(
                    id,
                    offset,
                    physical,
                    root.physical_address(),
                    address,
                );
            } else {
                self.backings.get_mut(id).frames[offset] =
                    Some(core::num::NonZeroU64::new(physical).expect("allocated nonzero frame"));
            }
        }
        if read_cr3() == root.physical_address() {
            invalidate(address);
        }
        Ok((physical, existing.is_none()))
    }

    fn install_aliases(&mut self) -> Result<Frame, &'static str> {
        if read_cr3() != self.root {
            return Err("kernel aliases require the kernel page tables");
        }
        let first = self.walk_to_leaf(self.root, ALIAS_A, false, false)?;
        let second = self.walk_to_leaf(self.root, FAULT_ADDRESS, false, false)?;
        if unsafe { first.read() | second.read() } & PRESENT != 0 {
            return Err("kernel alias already mapped");
        }
        let frame = self.frames.allocate()?;
        unsafe {
            first.write(frame.0 | PRESENT | WRITABLE);
            second.write(frame.0 | PRESENT | WRITABLE);
        }
        invalidate(ALIAS_A);
        invalidate(FAULT_ADDRESS);
        Ok(frame)
    }

    fn read_aliases_and_unmap_second(&mut self, frame: &Frame) -> Result<(), &'static str> {
        let first = ALIAS_A as *mut u64;
        let second = FAULT_ADDRESS as *const u64;
        let direct = direct_pointer(frame.0) as *const u64;
        unsafe { write_volatile(first, SAMPLE) };
        if unsafe { read_volatile(second) != SAMPLE || read_volatile(direct) != SAMPLE } {
            return Err("aliases and direct map disagree");
        }
        self.unmap_kernel_alias(FAULT_ADDRESS);
        if unsafe { read_volatile(first) } != SAMPLE {
            return Err("first alias failed after unmapping the second");
        }
        writeln!(
            Serial,
            "memory: alias frame={:#x} a={ALIAS_A:#x} b={FAULT_ADDRESS:#x} value={SAMPLE:#x}",
            frame.0
        )
        .ok();
        Ok(())
    }

    fn unmap_kernel_alias(&mut self, address: u64) {
        let entry = self
            .walk_to_leaf(self.root, address, false, false)
            .expect("kernel alias tables were allocated at startup");
        unsafe { entry.write(0) };
        invalidate(address);
    }

    fn allocate_table(&mut self) -> Result<Frame, &'static str> {
        let frame = if self.direct_active {
            self.frames.allocate()?
        } else {
            if self.tables_used == TABLE_COUNT {
                return Err("bootstrap page-table pool exhausted");
            }
            let address = unsafe {
                (&raw mut BOOTSTRAP_TABLES)
                    .cast::<Table>()
                    .add(self.tables_used)
            };
            self.tables_used += 1;
            Frame(address as u64)
        };
        unsafe { self.table(frame.0).write_bytes(0, 512) };
        Ok(frame)
    }

    fn table(&self, physical: u64) -> *mut u64 {
        table_pointer(physical)
    }

    fn map(
        &mut self,
        root: u64,
        address: u64,
        physical: u64,
        flags: u64,
    ) -> Result<(), &'static str> {
        let entry = self.walk_to_leaf(root, address, flags & HUGE != 0, flags & USER != 0)?;
        unsafe {
            if entry.read() & PRESENT != 0 {
                return Err("virtual address already mapped");
            }
            entry.write(physical | PRESENT | flags);
        }
        Ok(())
    }

    fn walk_to_leaf(
        &mut self,
        root: u64,
        address: u64,
        huge: bool,
        user: bool,
    ) -> Result<*mut u64, &'static str> {
        let shifts = [39, 30, 21];
        let count = if huge { 2 } else { 3 };
        let mut table = self.table(root);
        let mut allocated = [(core::ptr::null_mut::<u64>(), 0); 3];
        let mut created = 0;
        let mut permissions = PRESENT | WRITABLE;
        if user {
            permissions |= USER;
        }
        for shift in &shifts[..count] {
            let slot = unsafe { table.add(page_index(address, *shift)) };
            let mut entry = unsafe { slot.read() };
            if entry & PRESENT == 0 {
                let frame = match self.allocate_table() {
                    Ok(frame) => frame,
                    Err(error) => {
                        if self.direct_active {
                            for &(parent, _) in allocated[..created].iter().rev() {
                                unsafe { parent.write(0) };
                            }
                            if created != 0 && read_cr3() == root {
                                invalidate(address);
                            }
                            for &(_, page) in allocated[..created].iter().rev() {
                                self.frames.release(Frame(page));
                            }
                        }
                        return Err(error);
                    }
                };
                allocated[created] = (slot, frame.0);
                created += 1;
                entry = frame.0 | permissions;
                unsafe { slot.write(entry) };
            } else if entry & HUGE != 0 || (user && entry & USER == 0) {
                return Err("virtual address conflicts with an existing mapping");
            }
            table = self.table(entry & PAGE_ADDRESS);
        }
        let shift = if huge { 21 } else { 12 };
        Ok(unsafe { table.add(page_index(address, shift)) })
    }
}

/// The root and all linked page tables must remain valid during the walk.
unsafe fn walk_user_leaf_slot(root: u64, address: u64, writable: bool) -> Option<*mut u64> {
    let table = unsafe { walk_user_leaf_table(root, address, writable)? };
    Some(unsafe { table_pointer(table).add(page_index(address, 12)) })
}

/// The root and all linked page tables must remain valid during the walk.
unsafe fn walk_user_leaf_table(root: u64, address: u64, writable: bool) -> Option<u64> {
    if !(ALIAS_A..USER_END).contains(&address) {
        return None;
    }
    let required = PRESENT | USER | if writable { WRITABLE } else { 0 };
    let mut physical = root;
    for shift in [39, 30, 21] {
        let entry =
            unsafe { AtomicU64::from_ptr(table_pointer(physical).add(page_index(address, shift))) }
                .load(Ordering::Relaxed);
        if entry & required != required || entry & HUGE != 0 {
            return None;
        }
        physical = entry & PAGE_ADDRESS;
    }
    Some(physical)
}

/// The physical table must belong to a quiesced root retained by the caller.
#[cfg(smp_scheduler_lab)]
unsafe fn leaf_in_table<'a>(table: u64, address: u64) -> &'a AtomicU64 {
    unsafe { AtomicU64::from_ptr(table_pointer(table).add(page_index(address, 12))) }
}

fn table_pointer(physical: u64) -> *mut u64 {
    if physical < FIRST_FREE {
        physical as *mut u64
    } else {
        direct_pointer(physical).cast()
    }
}

fn page_index(address: u64, shift: u64) -> usize {
    ((address >> shift) & 0x1ff) as usize
}

fn fork_entry(entry: u64) -> u64 {
    if entry & (WRITABLE | SHARED) == WRITABLE {
        (entry & !WRITABLE) | COW
    } else {
        entry
    }
}

unsafe fn table_empty(table: *mut u64) -> bool {
    (0..512)
        .all(|index| AtomicU64::from_ptr(table.add(index)).load(Ordering::Relaxed) & PRESENT == 0)
}

fn direct_pointer(physical: u64) -> *mut u8 {
    (DIRECT_BASE + physical) as *mut u8
}

#[cfg(smp_lab)]
fn local_cache_index() -> usize {
    #[cfg(smp_scheduler_lab)]
    {
        (crate::smp::lapic_id() as usize) % FRAME_CACHE_COUNT
    }
    #[cfg(not(smp_scheduler_lab))]
    {
        0
    }
}

fn cpu_memory_features() -> Result<(u64, bool), &'static str> {
    let extended = __cpuid(0x8000_0000).eax;
    if extended < 0x8000_0008 {
        return Err("CPU physical address width unavailable");
    }
    let physical_bits = __cpuid(0x8000_0008).eax & 0xff;
    if !(32..=52).contains(&physical_bits) {
        return Err("unsupported CPU physical address width");
    }
    let nx = __cpuid(0x8000_0001).edx & (1 << 20) != 0;
    Ok(((1_u64 << physical_bits).min(DIRECT_LIMIT), nx))
}

pub(crate) fn read_cr3() -> u64 {
    let root;
    unsafe { asm!("mov {}, cr3", out(reg) root, options(nostack, preserves_flags)) };
    root
}

/// Reload the current address-space root, flushing all non-global TLB entries.
/// QianOS does not enable PCID or global user mappings.
#[cfg(smp_scheduler_lab)]
pub(crate) fn reload_cr3() {
    let root = read_cr3();
    unsafe { write_cr3(root) };
}

unsafe fn write_cr3(root: u64) {
    asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
}

fn invalidate(address: u64) {
    unsafe { asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags)) };
}
