use crate::initramfs::Archive;
use crate::memory::Memory;

const MAX_OPEN: usize = 8;
const MAX_PATH: usize = 256;
const ENOENT: i64 = -2;
const EBADF: i64 = -9;
const EFAULT: i64 = -14;
const EINVAL: i64 = -22;
const EMFILE: i64 = -24;
const ENAMETOOLONG: i64 = -36;

#[derive(Clone, Copy)]
struct OpenFile {
    bytes: &'static [u8],
    offset: usize,
}

#[derive(Default)]
pub(crate) struct Files {
    archive: Option<&'static Archive<'static>>,
    descriptors: [Option<OpenFile>; MAX_OPEN],
}

impl Files {
    pub(crate) fn set_archive(&mut self, archive: &'static Archive<'static>) {
        self.archive = Some(archive);
    }

    pub(crate) fn open(&mut self, memory: &Memory, root: u64, address: u64, length: u64) -> i64 {
        if length == 0 {
            return EINVAL;
        }
        if length > MAX_PATH as u64 {
            return ENAMETOOLONG;
        }
        let mut bytes = [0; MAX_PATH];
        let bytes = &mut bytes[..length as usize];
        if memory.copy_from_user(root, address, bytes).is_err() {
            return EFAULT;
        }
        let Ok(path) = core::str::from_utf8(bytes) else {
            return EINVAL;
        };
        let Some(archive) = self.archive else {
            return ENOENT;
        };
        let file = match archive.find(path) {
            Ok(file) => file,
            Err("invalid initramfs path") => return EINVAL,
            Err(_) => return ENOENT,
        };
        let Some(index) = self.descriptors.iter().position(Option::is_none) else {
            return EMFILE;
        };
        self.descriptors[index] = Some(OpenFile {
            bytes: file.data,
            offset: 0,
        });
        index as i64
    }

    pub(crate) fn read(
        &mut self,
        memory: &Memory,
        root: u64,
        descriptor: u64,
        address: u64,
        length: u64,
    ) -> i64 {
        let Some(file) = self.slot(descriptor).and_then(Option::as_mut) else {
            return EBADF;
        };
        let remaining = &file.bytes[file.offset..];
        let count = length.min(remaining.len() as u64) as usize;
        if count == 0 {
            return 0;
        }
        if memory
            .copy_to_user(root, address, &remaining[..count])
            .is_err()
        {
            return EFAULT;
        }
        file.offset += count;
        count as i64
    }

    pub(crate) fn close(&mut self, descriptor: u64) -> i64 {
        match self.slot(descriptor).and_then(Option::take) {
            Some(_) => 0,
            None => EBADF,
        }
    }

    fn slot(&mut self, descriptor: u64) -> Option<&mut Option<OpenFile>> {
        self.descriptors.get_mut(usize::try_from(descriptor).ok()?)
    }
}
