use super::backings::BackingId;
use super::frames::Frame;
use super::regions::PAGE_SIZE;
use super::{
    invalidate, read_cr3, Memory, UserRoot, ALIAS_A, COW, NX, SHARED, USER, USER_END, WRITABLE,
};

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

impl Memory {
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
        self.map_backing_page(root, address, id, 0, 0, false, source)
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
        self.frames.release_cached(page.frame);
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
            false,
            BackingPageSource::Prepared(&mut frame),
        );
        // A cache hit or preflight error leaves the staging frame untouched.
        if let Some(unused) = frame {
            self.frames.release_cached(unused);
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
            false,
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
            false,
            BackingPageSource::CachedOrInMemory,
        )
    }

    pub(crate) fn map_shared_code_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        id: BackingId,
        offset: usize,
        executable: bool,
    ) -> Result<(u64, bool), &'static str> {
        self.map_backing_page(
            root,
            address,
            id,
            offset,
            0,
            executable,
            BackingPageSource::CachedOrInMemory,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn map_backing_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        id: BackingId,
        offset: usize,
        flags: u64,
        executable: bool,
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
        let pte_flags = if executable {
            USER | flags
        } else {
            USER | NX | flags
        };
        if let Err(error) = self.map(root.physical_address(), address, physical, pte_flags) {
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
}
