use core::fmt::Write;

use crate::ata::Disk;
use crate::elf::{STACK_GUARD_SIZE, STACK_SIZE, STACK_TOP, USER_START};
#[cfg(smp_scheduler_lab)]
use crate::memory::RetiredUserFrames;
use crate::memory::{BackingId, Memory, SwapKey, UserRoot, PAGES_PER_BACKING, PAGE_SIZE};
use crate::Serial;

pub(crate) const RANGE_LIMIT: usize = 8;
const MAX_LENGTH: u64 = PAGES_PER_BACKING as u64 * PAGE_SIZE;
const PRIVATE_END: u64 = STACK_TOP - STACK_SIZE - STACK_GUARD_SIZE;
const ENOMEM: i64 = -12;
const EACCES: i64 = -13;
const EEXIST: i64 = -17;
const EINVAL: i64 = -22;
pub(crate) const DISK_FILE_LBA: u64 = 8;

pub(crate) struct Mapping {
    pub(crate) address: u64,
    pub(crate) length: u64,
    pub(crate) prot: u64,
    pub(crate) shared: bool,
}

pub(crate) struct FileMapping {
    pub(crate) mapping: Mapping,
    pub(crate) data: &'static [u8],
    pub(crate) offset: u64,
}

enum Source {
    Anonymous,
    Archive(&'static [u8], u64),
    Disk(bool),
}

pub(crate) enum Call {
    Map(Mapping),
    MapFile(FileMapping),
    Unmap {
        address: u64,
        length: u64,
    },
    Protect {
        address: u64,
        length: u64,
        prot: u64,
    },
    MapDisk {
        address: u64,
        deferred: bool,
    },
}

#[cfg(smp_scheduler_lab)]
#[derive(Clone, Copy)]
pub(crate) enum RangeChange {
    Protect {
        address: u64,
        length: u64,
        prot: u64,
    },
    Unmap {
        address: u64,
        length: u64,
    },
}

#[cfg(smp_scheduler_lab)]
struct LiveUnmap {
    root: u64,
    region: Region,
    frames: RetiredUserFrames,
    before: usize,
}

#[cfg(smp_scheduler_lab)]
#[must_use = "finish the range change after acknowledging the shootdown"]
pub(crate) struct LiveRange {
    first: u64,
    pages: u32,
    unmap: Option<LiveUnmap>,
}

#[cfg(smp_scheduler_lab)]
impl LiveRange {
    pub(crate) fn first(&self) -> u64 {
        self.first
    }

    pub(crate) fn pages(&self) -> u32 {
        self.pages
    }

    pub(crate) fn retired_frames(&self) -> impl Iterator<Item = u64> + '_ {
        self.unmap.iter().flat_map(|unmap| unmap.frames.addresses())
    }

    /// # Safety
    /// Every CPU must already have invalidated the range or flushed this root.
    pub(crate) unsafe fn finish(self, memory: &mut Memory, pid: u64) {
        if let Some(LiveUnmap {
            root,
            region,
            frames,
            before,
        }) = self.unmap
        {
            let resident = frames.resident();
            memory.release_swap_range(root, region.start, region.end);
            unsafe { memory.release_retired_user_frames(frames) };
            finish_unmap(memory, pid, region, resident, before);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FutexKey {
    pub(crate) object: BackingId,
    pub(crate) offset: u64,
}

#[derive(Clone)]
struct Region {
    id: u64,
    start: u64,
    end: u64,
    writable: bool,
    shared: bool,
    backing: Option<BackingId>,
    file_offset: Option<u64>,
    disk_file: Option<bool>,
}

#[derive(Clone, Default)]
pub(crate) struct Regions {
    slots: [Option<Region>; RANGE_LIMIT],
    next_id: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DiskPage {
    pub(crate) backing: BackingId,
    pub(crate) address: u64,
    pub(crate) region: u64,
    pub(crate) deferred: bool,
}

pub(crate) enum FaultResolution {
    Mapped,
    Swap(SwapKey, bool),
    Disk(DiskPage),
    Unhandled,
}

#[cfg(smp_scheduler_lab)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct BackingFault {
    pub(crate) backing: BackingId,
    pub(crate) offset: usize,
    pub(crate) writable: bool,
    pub(crate) shared: bool,
    region: u64,
}

#[cfg(smp_scheduler_lab)]
#[derive(PartialEq, Eq)]
pub(crate) enum FaultRegion {
    Anonymous { id: u64, writable: bool },
    Backing(BackingFault),
}

impl Regions {
    pub(crate) fn futex_key(&self, address: u64) -> Option<FutexKey> {
        // The region boundaries are page-aligned. A naturally aligned u32
        // starting in the region fits entirely inside it and inside one page.
        if !address.is_multiple_of(4) {
            return None;
        }
        let region = self.find(address)?;
        if region.file_offset.is_some() || region.disk_file.is_some() {
            return None;
        }
        Some(FutexKey {
            object: region.backing?,
            offset: address - region.start,
        })
    }

    pub(crate) fn syscall(
        &mut self,
        memory: &mut Memory,
        root: &UserRoot,
        pid: u64,
        call: Call,
    ) -> i64 {
        match call {
            Call::Map(mapping) => self.reserve(memory, root, pid, mapping, Source::Anonymous),
            Call::MapFile(file) => self.reserve(
                memory,
                root,
                pid,
                file.mapping,
                Source::Archive(file.data, file.offset),
            ),
            Call::Unmap { address, length } => self.unmap(memory, root, pid, address, length),
            Call::Protect {
                address,
                length,
                prot,
            } => self
                .protect(memory, root, address, length, prot)
                .err()
                .unwrap_or(0),
            Call::MapDisk { address, deferred } => self.reserve(
                memory,
                root,
                pid,
                Mapping {
                    address,
                    length: PAGE_SIZE,
                    prot: 1,
                    shared: true,
                },
                Source::Disk(deferred),
            ),
        }
    }

    /// Apply a range change before the request is published to the peer.
    ///
    /// # Safety
    /// The caller must serialize writers and region operations, retain the
    /// user root and prevent new dispatches while the shootdown is pending.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn begin_live_change(
        &mut self,
        memory: &mut Memory,
        root: &UserRoot,
        call: RangeChange,
    ) -> Result<LiveRange, i64> {
        let (first, length, unmap) = match call {
            RangeChange::Protect {
                address,
                length,
                prot,
            } => {
                self.protect(memory, root, address, length, prot)?;
                (address, length, None)
            }
            RangeChange::Unmap { address, length } => {
                let region = self.take_region(address, length)?;
                let before = memory.available_pages();
                let frames = unsafe { memory.detach_user_range(root, region.start, region.end) };
                let unmap = LiveUnmap {
                    root: root.physical_address(),
                    region,
                    frames,
                    before,
                };
                (address, length, Some(unmap))
            }
        };
        Ok(LiveRange {
            first,
            pages: (length / PAGE_SIZE) as u32,
            unmap,
        })
    }

    fn protect(
        &mut self,
        memory: &mut Memory,
        root: &UserRoot,
        address: u64,
        length: u64,
        prot: u64,
    ) -> Result<(), i64> {
        let region = self
            .range_slot(address, length)?
            .as_mut()
            .expect("matching memory region");
        if !matches!(prot, 1 | 3) {
            return Err(EINVAL);
        }
        if prot == 3
            && (region.disk_file.is_some() || (region.shared && region.file_offset.is_some()))
        {
            return Err(EACCES);
        }
        region.writable = prot == 3;
        for page in (region.start..region.end).step_by(PAGE_SIZE as usize) {
            memory.set_user_writable(root, page, region.writable);
        }
        writeln!(
            Serial,
            "vmem: protect root={:#x} address={address:#x} length={length:#x} prot={prot}",
            root.physical_address()
        )
        .ok();
        Ok(())
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn can_swap_out(&self, address: u64) -> bool {
        address.is_multiple_of(PAGE_SIZE)
            && self
                .find(address)
                .is_some_and(|region| region.backing.is_none())
    }

    pub(crate) fn swap_out(
        &self,
        memory: &mut Memory,
        disk: &mut Disk,
        root: &UserRoot,
        address: u64,
    ) -> i64 {
        if !address.is_multiple_of(PAGE_SIZE)
            || self
                .find(address)
                .is_none_or(|region| region.backing.is_some())
        {
            return EINVAL;
        }
        memory.swap_out_page(disk, root, address).err().unwrap_or(0)
    }

    pub(crate) fn swap_in(
        &self,
        memory: &mut Memory,
        disk: &mut Disk,
        root: &UserRoot,
        address: u64,
        error: u64,
    ) -> Option<Result<(), i64>> {
        let writable = self.swap_fault_permissions(address, error)?;
        memory.swap_in_page(disk, root, address & !(PAGE_SIZE - 1), writable)
    }

    pub(crate) fn swap_in_permissions(&self, address: u64) -> Option<bool> {
        let region = self.find(address)?;
        region.backing.is_none().then_some(region.writable)
    }

    fn swap_fault_permissions(&self, address: u64, error: u64) -> Option<bool> {
        let writable = self.swap_in_permissions(address)?;
        (error == 4 || error == 6 && writable).then_some(writable)
    }

    pub(crate) fn file_page(&self, address: u64) -> Option<(BackingId, usize)> {
        let region = self.find(address)?;
        Some((
            region.backing?,
            ((region.file_offset? + address - region.start) / PAGE_SIZE) as usize,
        ))
    }

    pub(crate) fn file_page_addresses(
        &self,
        backing: BackingId,
        page: usize,
    ) -> impl Iterator<Item = u64> + '_ {
        let offset = page as u64 * PAGE_SIZE;
        self.slots.iter().flatten().filter_map(move |region| {
            if region.backing != Some(backing) {
                return None;
            }
            let base = region.file_offset.or(region.disk_file.map(|_| 0))?;
            let within = offset.checked_sub(base)?;
            (within < region.end - region.start).then_some(region.start + within)
        })
    }

    pub(crate) fn is_private_anonymous(&self, address: u64) -> bool {
        self.find(address)
            .is_some_and(|region| region.backing.is_none())
    }

    pub(crate) fn disk_page(&self, address: u64, error: u64) -> Option<DiskPage> {
        self.find(address).filter(|_| error == 4)?.disk_page()
    }

    fn reserve(
        &mut self,
        memory: &mut Memory,
        root: &UserRoot,
        pid: u64,
        mapping: Mapping,
        source: Source,
    ) -> i64 {
        let Mapping {
            address,
            length,
            prot,
            shared,
        } = mapping;
        let writable = match prot {
            1 => false,
            3 => true,
            _ => return EINVAL,
        };
        let Some(end) = address.checked_add(length) else {
            return EINVAL;
        };
        if !(PAGE_SIZE..=MAX_LENGTH).contains(&length)
            || !address.is_multiple_of(PAGE_SIZE)
            || !length.is_multiple_of(PAGE_SIZE)
            || address < USER_START
            || end > PRIVATE_END
        {
            return EINVAL;
        }
        if let Source::Archive(_, offset) = source {
            if !offset.is_multiple_of(PAGE_SIZE) || offset.checked_add(length).is_none() {
                return EINVAL;
            }
            if shared && writable {
                return EACCES;
            }
        }
        if self
            .slots
            .iter()
            .flatten()
            .any(|region| address < region.end && region.start < end)
            || (address..end)
                .step_by(PAGE_SIZE as usize)
                .any(|page| memory.user_page_present(root, page))
        {
            return EEXIST;
        }
        let Some(slot) = self.slots.iter_mut().find(|slot| slot.is_none()) else {
            return ENOMEM;
        };
        let Some(id) = self.next_id.checked_add(1) else {
            return ENOMEM;
        };
        let before = memory.available_pages();
        let backing = match source {
            Source::Archive(bytes, _) => memory.reserve_file_backing(bytes),
            Source::Disk(_) => memory.reserve_disk_backing(),
            Source::Anonymous if shared => memory.reserve_backing(),
            Source::Anonymous => None,
        };
        if (shared || matches!(source, Source::Archive(..))) && backing.is_none() {
            return ENOMEM;
        }
        let file_offset = match source {
            Source::Archive(_, offset) => Some(offset),
            _ => None,
        };
        let disk_file = match source {
            Source::Disk(deferred) => Some(deferred),
            _ => None,
        };
        *slot = Some(Region {
            id,
            start: address,
            end,
            writable,
            backing,
            file_offset,
            disk_file,
            shared,
        });
        self.next_id = id;
        let after = memory.available_pages();
        if let Some(deferred) = disk_file {
            writeln!(
                Serial,
                "disk-file: reserve pid={pid} address={address:#x} deferred={deferred}"
            )
            .ok();
            return address as i64;
        }
        match (backing, file_offset) {
            (Some(id), Some(offset)) => writeln!(Serial, "filemap: reserve pid={pid} address={address:#x} length={length:#x} offset={offset:#x} prot={prot} shared={} id={id} pages-before={before} pages-after={after}", u8::from(shared)),
            (Some(id), None) => writeln!(Serial, "shmem: reserve pid={pid} address={address:#x} length={length:#x} id={id} pages-before={before} pages-after={after}"),
            (None, _) => writeln!(Serial, "vmem: reserve pid={pid} address={address:#x} length={length:#x} prot={prot} pages-before={before} pages-after={after}"),
        }
        .ok();
        address as i64
    }

    fn unmap(
        &mut self,
        memory: &mut Memory,
        root: &UserRoot,
        pid: u64,
        address: u64,
        length: u64,
    ) -> i64 {
        let region = match self.take_region(address, length) {
            Ok(region) => region,
            Err(error) => return error,
        };
        memory.release_swap_range(root.physical_address(), region.start, region.end);
        let before = memory.available_pages();
        let resident = (region.start..region.end)
            .step_by(PAGE_SIZE as usize)
            .filter(|&page| memory.unmap_user_page(root, page))
            .count();
        finish_unmap(memory, pid, region, resident, before);
        0
    }

    fn take_region(&mut self, address: u64, length: u64) -> Result<Region, i64> {
        Ok(self
            .range_slot(address, length)?
            .take()
            .expect("matching memory region"))
    }

    fn range_slot(&mut self, address: u64, length: u64) -> Result<&mut Option<Region>, i64> {
        self.slots
            .iter_mut()
            .find(|slot| {
                slot.as_ref().is_some_and(|region| {
                    region.start == address && region.end - region.start == length
                })
            })
            .ok_or(EINVAL)
    }

    pub(crate) fn fork(&self, memory: &mut Memory) -> Self {
        for id in self
            .slots
            .iter()
            .flatten()
            .filter_map(|region| region.backing)
        {
            memory.retain_backing(id);
        }
        self.clone()
    }

    pub(crate) fn release(self, memory: &mut Memory, pid: u64) {
        for region in self.slots.into_iter().flatten() {
            if let Some(id) = region.backing {
                detach(
                    memory,
                    pid,
                    id,
                    region.file_offset.is_some() || region.disk_file.is_some(),
                );
            }
        }
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn fault_region(&self, address: u64, error: u64) -> Option<FaultRegion> {
        if !matches!(error, 4 | 6) {
            return None;
        }
        let region = self.find(address)?;
        if error == 6 && !region.writable {
            return None;
        }
        let Some(backing) = region.backing else {
            return Some(FaultRegion::Anonymous {
                id: region.id,
                writable: region.writable,
            });
        };
        if region.disk_file.is_some() {
            return None;
        }
        let base = region.file_offset.unwrap_or(0);
        let offset = ((base + address - region.start) / PAGE_SIZE) as usize;
        Some(FaultRegion::Backing(BackingFault {
            backing,
            offset,
            writable: region.writable,
            shared: region.file_offset.is_none(),
            region: region.id,
        }))
    }

    pub(crate) fn commit(
        &self,
        memory: &mut Memory,
        root: &UserRoot,
        pid: u64,
        address: u64,
        error: u64,
        async_swap: bool,
    ) -> Result<FaultResolution, &'static str> {
        if !matches!(error, 0x4 | 0x6) {
            return Ok(FaultResolution::Unhandled);
        }
        let Some(region) = self.find(address) else {
            return Ok(FaultResolution::Unhandled);
        };
        if region.disk_file.is_some() {
            let page = (error == 4).then(|| region.disk_page()).flatten();
            return Ok(page.map_or(FaultResolution::Unhandled, FaultResolution::Disk));
        }
        if error == 0x6 && !region.writable {
            return Ok(FaultResolution::Unhandled);
        }
        let address = address & !(PAGE_SIZE - 1);
        if async_swap && region.backing.is_none() {
            if let Some(key) = memory.swap_key(root, address) {
                return Ok(FaultResolution::Swap(key, region.writable));
            }
        }
        let before = Serial::enabled().then(|| memory.available_pages());
        if let Some(id) = region.backing {
            let offset = address - region.start;
            let mapped = if let Some(base) = region.file_offset {
                memory.map_file_page(
                    root,
                    address,
                    id,
                    ((base + offset) / PAGE_SIZE) as usize,
                    region.writable,
                )
            } else {
                memory.map_shared_page(
                    root,
                    address,
                    region.writable,
                    id,
                    (offset / PAGE_SIZE) as usize,
                )
            };
            let (frame, fresh) = mapped?;
            if let Some(before) = before {
                let mode = if fresh { "new" } else { "reuse" };
                let after = memory.available_pages();
                if let Some(base) = region.file_offset {
                    let offset = base + offset;
                    writeln!(Serial, "filemap: fault pid={pid} address={address:#x} offset={offset:#x} id={id} mode={mode} frame={frame:#x} pages-before={before} pages-after={after}").ok();
                } else {
                    writeln!(Serial, "shmem: fault pid={pid} address={address:#x} id={id} mode={mode} frame={frame:#x} pages-before={before} pages-after={after}").ok();
                }
            }
            return Ok(FaultResolution::Mapped);
        }
        memory.map_user_page(root, address, region.writable, false)?;
        if let Some(before) = before {
            writeln!(
                Serial,
                "vmem: commit pid={pid} address={address:#x} error={error:#x} pages-before={before} pages-after={}",
                memory.available_pages()
            ).ok();
        }
        Ok(FaultResolution::Mapped)
    }

    fn find(&self, address: u64) -> Option<&Region> {
        self.slots
            .iter()
            .flatten()
            .find(|region| (region.start..region.end).contains(&address))
    }
}

impl Region {
    fn disk_page(&self) -> Option<DiskPage> {
        Some(DiskPage {
            backing: self.backing?,
            address: self.start,
            region: self.id,
            deferred: self.disk_file?,
        })
    }
}

fn finish_unmap(memory: &mut Memory, pid: u64, region: Region, resident: usize, before: usize) {
    if let Some(id) = region.backing {
        detach(
            memory,
            pid,
            id,
            region.file_offset.is_some() || region.disk_file.is_some(),
        );
    } else {
        let address = region.start;
        let length = region.end - region.start;
        writeln!(Serial, "vmem: unmap pid={pid} address={address:#x} length={length:#x} resident={resident} pages-before={before} pages-after={}", memory.available_pages()).ok();
    }
}

fn detach(memory: &mut Memory, pid: u64, id: BackingId, file: bool) {
    let before = memory.available_pages();
    let refs = memory.release_backing(id);
    writeln!(
        Serial,
        "{}: detach pid={pid} id={id} refs={refs} pages-before={before} pages-after={}",
        if file { "filemap" } else { "shmem" },
        memory.available_pages()
    )
    .ok();
}
