use core::fmt::Write;

use crate::elf::{STACK_GUARD_SIZE, STACK_SIZE, STACK_TOP, USER_START};
use crate::memory::{BackingId, Memory, UserRoot, PAGES_PER_BACKING, PAGE_SIZE};
use crate::Serial;

const RANGE_LIMIT: usize = 8;
const MAX_LENGTH: u64 = PAGES_PER_BACKING as u64 * PAGE_SIZE;
const PRIVATE_END: u64 = STACK_TOP - STACK_SIZE - STACK_GUARD_SIZE;
const ENOMEM: i64 = -12;
const EACCES: i64 = -13;
const EEXIST: i64 = -17;
const EINVAL: i64 = -22;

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

pub(crate) enum Call {
    Map(Mapping),
    MapFile(FileMapping),
    Unmap { address: u64, length: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FutexKey {
    pub(crate) object: BackingId,
    pub(crate) offset: u64,
}

#[derive(Clone)]
struct Region {
    start: u64,
    end: u64,
    writable: bool,
    backing: Option<BackingId>,
    file_offset: Option<u64>,
}

#[derive(Clone, Default)]
pub(crate) struct Regions {
    slots: [Option<Region>; RANGE_LIMIT],
}

impl Regions {
    pub(crate) fn futex_key(&self, address: u64) -> Option<FutexKey> {
        // The region boundaries are page-aligned. A naturally aligned u32
        // starting in the region fits entirely inside it and inside one page.
        if !address.is_multiple_of(4) {
            return None;
        }
        let region = self.find(address)?;
        if region.file_offset.is_some() {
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
            Call::Map(mapping) => self.reserve(memory, root, pid, mapping, None),
            Call::MapFile(file) => self.reserve(
                memory,
                root,
                pid,
                file.mapping,
                Some((file.data, file.offset)),
            ),
            Call::Unmap { address, length } => self.unmap(memory, root, pid, address, length),
        }
    }

    fn reserve(
        &mut self,
        memory: &mut Memory,
        root: &UserRoot,
        pid: u64,
        mapping: Mapping,
        file: Option<(&'static [u8], u64)>,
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
        if let Some((_, offset)) = file {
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
        let before = memory.available_pages();
        let backing = match file {
            Some((bytes, _)) => memory.reserve_file_backing(bytes),
            None if shared => memory.reserve_backing(),
            None => None,
        };
        if (file.is_some() || shared) && backing.is_none() {
            return ENOMEM;
        }
        let file_offset = file.map(|(_, offset)| offset);
        *slot = Some(Region {
            start: address,
            end,
            writable,
            backing,
            file_offset,
        });
        let after = memory.available_pages();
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
        let Some(slot) = self.slots.iter_mut().find(|slot| {
            slot.as_ref().is_some_and(|region| {
                region.start == address && region.end - region.start == length
            })
        }) else {
            return EINVAL;
        };
        let region = slot.take().expect("matching memory region");
        let before = memory.available_pages();
        let resident = (region.start..region.end)
            .step_by(PAGE_SIZE as usize)
            .filter(|&page| memory.unmap_user_page(root, page))
            .count();
        if let Some(id) = region.backing {
            detach(memory, pid, id, region.file_offset.is_some());
        } else {
            writeln!(Serial, "vmem: unmap pid={pid} address={address:#x} length={length:#x} resident={resident} pages-before={before} pages-after={}", memory.available_pages()).ok();
        }
        0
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
                detach(memory, pid, id, region.file_offset.is_some());
            }
        }
    }

    pub(crate) fn commit(
        &self,
        memory: &mut Memory,
        root: &UserRoot,
        pid: u64,
        address: u64,
        error: u64,
    ) -> bool {
        if !matches!(error, 0x4 | 0x6) {
            return false;
        }
        let Some(region) = self.find(address) else {
            return false;
        };
        if error == 0x6 && !region.writable {
            return false;
        }
        let address = address & !(PAGE_SIZE - 1);
        let before = memory.available_pages();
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
            let Ok((frame, fresh)) = mapped else {
                return false;
            };
            let mode = if fresh { "new" } else { "reuse" };
            let after = memory.available_pages();
            if let Some(base) = region.file_offset {
                let offset = base + offset;
                writeln!(Serial, "filemap: fault pid={pid} address={address:#x} offset={offset:#x} id={id} mode={mode} frame={frame:#x} pages-before={before} pages-after={after}").ok();
            } else {
                writeln!(Serial, "shmem: fault pid={pid} address={address:#x} id={id} mode={mode} frame={frame:#x} pages-before={before} pages-after={after}").ok();
            }
            return true;
        }
        if memory
            .map_user_page(root, address, region.writable, false)
            .is_err()
        {
            return false;
        }
        writeln!(
            Serial,
            "vmem: commit pid={pid} address={address:#x} error={error:#x} pages-before={before} pages-after={}",
            memory.available_pages()
        ).ok();
        true
    }

    fn find(&self, address: u64) -> Option<&Region> {
        self.slots
            .iter()
            .flatten()
            .find(|region| (region.start..region.end).contains(&address))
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
