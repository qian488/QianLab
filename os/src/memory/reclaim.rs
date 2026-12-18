use core::fmt::Write;
use core::mem::{self, MaybeUninit};
use core::sync::atomic::{AtomicU64, Ordering};

use crate::{process, user::Task, vmem, Serial};

use super::backings::{BackingId, Backings, ResidentPage};
use super::frames::Frame;
use super::{invalidate, read_cr3, Memory, UserRoot, ACCESSED, DIRTY, PAGE_ADDRESS, PRESENT, USER};

#[derive(Clone, Copy, Default)]
pub(crate) enum ReclaimPolicy {
    #[default]
    Fixed,
    Fifo,
    Clock,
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

impl Memory {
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

    pub(super) fn take_unmapped_file_page(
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
}
