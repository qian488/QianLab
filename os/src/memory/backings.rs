extern crate alloc;

use alloc::{collections::VecDeque, vec::Vec};
use core::num::NonZeroU64;

use super::PAGE_SIZE;
use crate::initramfs::MAX_ARCHIVE_SIZE;

pub(crate) const PAGES_PER_BACKING: usize = 64;
const MAX_FILE_PAGES: usize = MAX_ARCHIVE_SIZE.div_ceil(PAGE_SIZE as usize);
const MAX_BACKINGS: usize = 64;

pub(crate) type BackingId = NonZeroU64;

#[derive(Clone, Copy)]
pub(super) struct ResidentPage {
    pub(super) id: BackingId,
    pub(super) offset: usize,
    pub(super) frame: u64,
    pub(super) admission: u64,
}

pub(super) struct Backing {
    id: BackingId,
    pub(super) regions: usize,
    pub(super) frames: [Option<NonZeroU64>; MAX_FILE_PAGES],
    pub(super) source: Option<&'static [u8]>,
}

#[derive(Default)]
pub(super) struct Backings {
    slots: Vec<Option<Backing>>,
    last_id: u64,
    disk: Option<BackingId>,
    pub(super) resident: VecDeque<ResidentPage>,
    next_admission: u64,
}

impl Backings {
    pub(super) fn admit_file_page(&mut self, id: BackingId, offset: usize, frame: u64) {
        self.next_admission += 1;
        self.resident.push_back(ResidentPage {
            id,
            offset,
            frame,
            admission: self.next_admission,
        });
    }

    pub(super) fn reserve_disk(&mut self) -> Option<BackingId> {
        if let Some(id) = self.disk {
            self.get_mut(id).regions += 1;
            return Some(id);
        }
        let id = self.reserve()?;
        self.disk = Some(id);
        Some(id)
    }
    pub(super) fn contains(&self, id: BackingId) -> bool {
        self.slots.iter().flatten().any(|backing| backing.id == id)
    }

    pub(super) fn reserve(&mut self) -> Option<BackingId> {
        let id = NonZeroU64::new(self.last_id.checked_add(1)?)?;
        let index = match self.slots.iter().position(Option::is_none) {
            Some(index) => index,
            None if self.slots.len() == MAX_BACKINGS => return None,
            None => {
                self.slots.try_reserve(1).ok()?;
                self.slots.push(None);
                self.slots.len() - 1
            }
        };
        self.slots[index] = Some(Backing {
            id,
            regions: 1,
            frames: [None; MAX_FILE_PAGES],
            source: None,
        });
        self.last_id = id.get();
        Some(id)
    }

    pub(super) fn reserve_file(&mut self, data: &'static [u8]) -> Option<BackingId> {
        if let Some(backing) = self.slots.iter_mut().flatten().find(|backing| {
            backing
                .source
                .is_some_and(|source| core::ptr::eq(source, data))
        }) {
            backing.regions += 1;
            return Some(backing.id);
        }
        let id = self.reserve()?;
        self.get_mut(id).source = Some(data);
        Some(id)
    }

    pub(super) fn get_mut(&mut self, id: BackingId) -> &mut Backing {
        self.slot(id).as_mut().expect("live shared object")
    }

    pub(super) fn take_frame(&mut self, id: BackingId, offset: usize) -> Option<u64> {
        if let Some(index) = self
            .resident
            .iter()
            .position(|page| (page.id, page.offset) == (id, offset))
        {
            self.resident.remove(index);
        }
        self.get_mut(id)
            .frames
            .get_mut(offset)
            .and_then(Option::take)
            .map(|frame| frame.get())
    }

    pub(super) fn release(&mut self, id: BackingId) -> (usize, Option<Backing>) {
        let slot = self.slot(id);
        let backing = slot.as_mut().expect("live shared object");
        backing.regions -= 1;
        if backing.regions == 0 {
            let dropped = slot.take();
            self.resident.retain(|page| page.id != id);
            if self.disk == Some(id) {
                self.disk = None;
            }
            (0, dropped)
        } else {
            (backing.regions, None)
        }
    }

    fn slot(&mut self, id: BackingId) -> &mut Option<Backing> {
        self.slots
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|backing| backing.id == id))
            .expect("shared object ID identifies a live slot")
    }
}
