use alloc::sync::Arc;
#[cfg(smp_lab)]
use core::fmt::Write;
#[cfg(smp_lab)]
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(not(smp_lab))]
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::spin::SpinLock;
#[cfg(smp_lab)]
use crate::Serial;

use super::regions::{Cursor, Region, Regions, PAGE_SIZE};
use super::{direct_pointer, OUT_OF_FRAMES};
#[cfg(smp_lab)]
use super::{invalidate, Memory, PAGE_ADDRESS, PRESENT, UNCACHED, WRITABLE};

pub(crate) struct Frame(pub(super) u64);

impl Frame {
    pub(super) fn copy_page_data(&mut self, data: &[u8]) {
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

#[derive(Default)]
pub(super) struct FrameList(u64);

impl FrameList {
    pub(super) fn pop(&mut self) -> Option<Frame> {
        let physical = self.0;
        if physical == 0 {
            return None;
        }
        // An unused frame stores the address of the next unused frame.
        self.0 = unsafe { direct_pointer(physical).cast::<u64>().read() };
        Some(Frame(physical))
    }

    pub(super) fn push(&mut self, frame: Frame) {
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

struct FrameAllocatorInner {
    global: SpinLock<Frames>,
    total_available: AtomicUsize,
    #[cfg(smp_lab)]
    caches: [SpinLock<FrameCache>; FRAME_CACHE_COUNT],
    #[cfg(smp_lab)]
    cached_total: AtomicUsize,
}

#[derive(Clone)]
pub(crate) struct FrameAllocator(Arc<FrameAllocatorInner>);

impl FrameAllocator {
    #[cfg(smp_scheduler_lab)]
    pub(crate) const LOCKED_MAPPING_RESERVE: usize = 3;

    pub(super) fn new(regions: Regions) -> Self {
        let frames = Frames::new(regions);
        let total = frames.available;
        Self(Arc::new(FrameAllocatorInner {
            global: SpinLock::new(frames),
            total_available: AtomicUsize::new(total),
            #[cfg(smp_lab)]
            caches: [const { SpinLock::new(FrameCache::empty()) }; FRAME_CACHE_COUNT],
            #[cfg(smp_lab)]
            cached_total: AtomicUsize::new(0),
        }))
    }

    pub(super) fn region(&self, index: usize) -> Option<Region> {
        self.0.global.lock().regions.as_slice().get(index).copied()
    }

    #[cfg(smp_lab)]
    pub(super) fn cached_count(&self) -> usize {
        self.0.cached_total.load(Ordering::Acquire)
    }

    #[cfg(smp_lab)]
    pub(super) fn global_available(&self) -> usize {
        self.0.global.lock().available
    }

    pub(super) fn available(&self) -> usize {
        self.0.total_available.load(Ordering::Acquire)
    }

    /// Allocate directly from the global pool so exact-frame probes remain
    /// deterministic. If the global pool is empty, drain any per-CPU cache
    /// frames before reporting OUT_OF_FRAMES.
    pub(super) fn allocate(&self) -> Result<Frame, &'static str> {
        if let Ok(frame) = self.0.global.lock().allocate() {
            self.0.total_available.fetch_sub(1, Ordering::AcqRel);
            return Ok(frame);
        }
        #[cfg(smp_lab)]
        if let Some(frame) = self.take_any_cached() {
            self.0.total_available.fetch_sub(1, Ordering::AcqRel);
            return Ok(frame);
        }
        Err(OUT_OF_FRAMES)
    }

    /// Reserve a data frame without entering RUNTIME. Uses the local per-CPU
    /// cache first when enabled, refilling in a single bounded global lock
    /// acquisition while preserving `LOCKED_MAPPING_RESERVE` in the global
    /// pool for guarded page-table allocations.
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn try_allocate_data(&self) -> Option<Frame> {
        if !FRAME_CACHE_ENABLED.load(Ordering::Acquire) {
            let mut frames = self.0.global.try_lock()?;
            if frames.available <= Self::LOCKED_MAPPING_RESERVE {
                return None;
            }
            let frame = frames.allocate().ok()?;
            self.0.total_available.fetch_sub(1, Ordering::AcqRel);
            return Some(frame);
        }
        let cpu = local_cache_index();
        if let Some(mut cache) = self.0.caches[cpu].try_lock() {
            if let Some(frame) = cache.take() {
                self.0.cached_total.fetch_sub(1, Ordering::AcqRel);
                self.0.total_available.fetch_sub(1, Ordering::AcqRel);
                FRAME_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
                return Some(frame);
            }
        }
        let mut refill = [const { None }; FRAME_CACHE_REFILL];
        let mut count = 0;
        {
            let mut frames = self.0.global.try_lock()?;
            let surplus = frames.available.checked_sub(Self::LOCKED_MAPPING_RESERVE)?;
            if surplus == 0 {
                return None;
            }
            let target = surplus.min(FRAME_CACHE_REFILL);
            while count < target {
                match frames.allocate() {
                    Ok(frame) => {
                        refill[count] = Some(frame);
                        count += 1;
                    }
                    Err(_) => break,
                }
            }
        }
        if count == 0 {
            return None;
        }
        self.0.total_available.fetch_sub(1, Ordering::AcqRel);
        FRAME_CACHE_REFILLS.fetch_add(1, Ordering::Relaxed);
        let first = refill[0].take().expect("nonempty refill");
        let mut spilled = [const { None }; FRAME_CACHE_REFILL];
        let mut spill_count = 0;
        {
            let mut cache = self.0.caches[cpu].lock();
            for frame in refill.into_iter().flatten() {
                if let Some(excess) = cache.put(frame) {
                    spilled[spill_count] = Some(excess);
                    spill_count += 1;
                } else {
                    self.0.cached_total.fetch_add(1, Ordering::AcqRel);
                }
            }
        }
        if spill_count != 0 {
            let mut frames = self.0.global.lock();
            for frame in spilled.into_iter().flatten() {
                frames.release(frame);
                FRAME_CACHE_DRAINS.fetch_add(1, Ordering::Relaxed);
            }
        }
        Some(first)
    }

    #[cfg(smp_lab)]
    pub(super) fn allocate_cached(&self) -> Result<Frame, &'static str> {
        if !FRAME_CACHE_ENABLED.load(Ordering::Acquire) {
            return self.allocate();
        }
        let cpu = local_cache_index();
        {
            let mut cache = self.0.caches[cpu].lock();
            if let Some(frame) = cache.take() {
                self.0.cached_total.fetch_sub(1, Ordering::AcqRel);
                self.0.total_available.fetch_sub(1, Ordering::AcqRel);
                FRAME_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
                return Ok(frame);
            }
        }
        FRAME_CACHE_REFILLS.fetch_add(1, Ordering::Relaxed);
        let mut refill = [const { None }; FRAME_CACHE_REFILL];
        let mut count = 0;
        {
            let mut frames = self.0.global.lock();
            while count < FRAME_CACHE_REFILL {
                match frames.allocate() {
                    Ok(frame) => {
                        refill[count] = Some(frame);
                        count += 1;
                    }
                    Err(error) => {
                        if count == 0 {
                            drop(frames);
                            if let Some(frame) = self.take_any_cached() {
                                self.0.total_available.fetch_sub(1, Ordering::AcqRel);
                                return Ok(frame);
                            }
                            return Err(error);
                        }
                        break;
                    }
                }
            }
        }
        self.0.total_available.fetch_sub(1, Ordering::AcqRel);
        let first = refill[0].take().expect("frame cache refill");
        let mut spilled = [const { None }; FRAME_CACHE_REFILL];
        let mut spill_count = 0;
        {
            let mut cache = self.0.caches[cpu].lock();
            for frame in refill.into_iter().flatten() {
                if let Some(excess) = cache.put(frame) {
                    spilled[spill_count] = Some(excess);
                    spill_count += 1;
                } else {
                    self.0.cached_total.fetch_add(1, Ordering::AcqRel);
                }
            }
        }
        if spill_count != 0 {
            let mut frames = self.0.global.lock();
            for frame in spilled.into_iter().flatten() {
                frames.release(frame);
                FRAME_CACHE_DRAINS.fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(first)
    }

    #[cfg(smp_lab)]
    pub(super) fn release_cached(&self, frame: Frame) {
        if !FRAME_CACHE_ENABLED.load(Ordering::Acquire) {
            self.release(frame);
            return;
        }
        let cpu = local_cache_index();
        let spill = {
            let mut cache = self.0.caches[cpu].lock();
            let spill = cache.put(frame);
            if spill.is_none() {
                self.0.cached_total.fetch_add(1, Ordering::AcqRel);
                self.0.total_available.fetch_add(1, Ordering::AcqRel);
            }
            spill
        };
        if let Some(frame) = spill {
            self.release(frame);
            FRAME_CACHE_DRAINS.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[cfg(smp_lab)]
    fn take_any_cached(&self) -> Option<Frame> {
        if self.cached_count() == 0 {
            return None;
        }
        let start = local_cache_index();
        for offset in 0..FRAME_CACHE_COUNT {
            let cpu = (start + offset) % FRAME_CACHE_COUNT;
            let mut cache = self.0.caches[cpu].lock();
            if let Some(frame) = cache.take() {
                self.0.cached_total.fetch_sub(1, Ordering::AcqRel);
                FRAME_CACHE_DRAINS.fetch_add(1, Ordering::Relaxed);
                return Some(frame);
            }
        }
        None
    }

    #[cfg(smp_lab)]
    fn drain_caches(&self) {
        if self.cached_count() == 0 {
            return;
        }
        for cache_lock in &self.0.caches {
            let mut drained = [const { None }; FRAME_CACHE_CAPACITY];
            let mut count = 0;
            {
                let mut cache = cache_lock.lock();
                while let Some(frame) = cache.take() {
                    drained[count] = Some(frame);
                    count += 1;
                }
                if count != 0 {
                    self.0.cached_total.fetch_sub(count, Ordering::AcqRel);
                }
            }
            if count != 0 {
                let mut frames = self.0.global.lock();
                for frame in drained.into_iter().flatten() {
                    frames.release(frame);
                    FRAME_CACHE_DRAINS.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    pub(crate) fn release(&self, frame: Frame) {
        self.0.global.lock().release(frame);
        self.0.total_available.fetch_add(1, Ordering::AcqRel);
    }

    pub(super) fn reserve(&self, count: usize) -> Result<FrameList, ()> {
        let mut reserved = FrameList::default();
        if count == 0 {
            return Ok(reserved);
        }
        #[cfg(smp_lab)]
        {
            if self.0.global.lock().available < count {
                self.drain_caches();
            }
        }
        let mut frames = self.0.global.lock();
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
        self.0.total_available.fetch_sub(count, Ordering::AcqRel);
        Ok(reserved)
    }
}

#[cfg(smp_lab)]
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
    pub(crate) fn smp_release_frame(&mut self, physical: u64) {
        self.frames.release(Frame(physical));
    }

    #[cfg(smp_performance_lab)]
    pub(crate) fn smp_set_frame_cache_enabled(&self, enabled: bool) {
        FRAME_CACHE_ENABLED.store(enabled, Ordering::Release);
        if !enabled {
            self.frames.drain_caches();
        }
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
            match self.frames.allocate_cached() {
                Ok(frame) => {
                    batch.frames[batch.len] = Some(frame);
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
            self.frames.release_cached(frame);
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
            self.frames.cached_count(),
            self.frames.global_available(),
        )
        .ok();
    }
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
