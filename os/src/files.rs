use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::initramfs::Archive;
use crate::memory::{Memory, UserRoot};
use crate::pipe::End;
use crate::process::CAPACITY;
use crate::{net, qfs};

pub(crate) const MAX_OPEN: usize = 8;
const ENOENT: i64 = -2;
pub(crate) const EBADF: i64 = -9;
const ENFILE: i64 = -23;
pub(crate) const EMFILE: i64 = -24;
const EFAULT: i64 = -14;
const EINVAL: i64 = -22;
const ENOSPC: i64 = -28;

const O_WRONLY: u64 = 1;
const O_CREAT: u64 = 2;
const O_TRUNC: u64 = 4;

enum OpenBacking {
    Initramfs(&'static [u8]),
    QianFs {
        path: String,
        data: Vec<u8>,
        writable: bool,
        dirty: bool,
    },
    TcpSocket(usize),
    Epoll(Vec<(u32, u16)>),
}

struct OpenFile {
    backing: OpenBacking,
    offset: usize,
    refs: usize,
}

pub(crate) struct FileRead {
    pub(crate) fd: u64,
    pub(crate) address: u64,
    pub(crate) length: u64,
}

pub(crate) struct OpenFiles([Option<OpenFile>; MAX_OPEN * CAPACITY]);

impl Default for OpenFiles {
    fn default() -> Self {
        Self([const { None }; MAX_OPEN * CAPACITY])
    }
}

impl OpenFiles {
    pub(crate) fn open(
        &mut self,
        files: &mut Files,
        archive: &Archive<'static>,
        path: &str,
        flags: u64,
    ) -> i64 {
        let backing = if let Some(sub) = path.strip_prefix("/disk") {
            let sub = if sub.is_empty() { "/" } else { sub };
            if !sub.starts_with('/') {
                return ENOENT;
            }
            let writable = flags & O_WRONLY != 0;
            let creat = flags & O_CREAT != 0;
            let trunc = flags & O_TRUNC != 0;
            let (data, dirty) = if writable && creat && trunc {
                (Vec::new(), true)
            } else {
                match qfs::read_file_vec(sub) {
                    Ok(existing) => {
                        if writable && trunc {
                            (Vec::new(), true)
                        } else {
                            (existing, false)
                        }
                    }
                    Err(-2) if writable && creat => (Vec::new(), true),
                    Err(err) => return err,
                }
            };
            OpenBacking::QianFs {
                path: String::from(sub),
                data,
                writable,
                dirty,
            }
        } else {
            let file = match archive.find(path) {
                Ok(file) => file,
                Err("invalid initramfs path") => return EINVAL,
                Err(_) => return ENOENT,
            };
            OpenBacking::Initramfs(file.data)
        };

        let Some(fd) = files.descriptors.iter().position(Option::is_none) else {
            return EMFILE;
        };
        let Some(id) = self.0.iter().position(Option::is_none) else {
            return ENFILE;
        };
        self.0[id] = Some(OpenFile {
            backing,
            offset: 0,
            refs: 1,
        });
        files.descriptors[fd] = Some(Descriptor::File(id));
        fd as i64
    }

    pub(crate) fn open_tcp_listen(&mut self, files: &mut Files, port: u16) -> i64 {
        let Some(fd) = files.descriptors.iter().position(Option::is_none) else {
            return EMFILE;
        };
        let Some(id) = self.0.iter().position(Option::is_none) else {
            return ENFILE;
        };
        let sock_id = match net::tcp_sock_listen(port) {
            Ok(s) => s,
            Err(err) => return err,
        };
        self.0[id] = Some(OpenFile {
            backing: OpenBacking::TcpSocket(sock_id),
            offset: 0,
            refs: 1,
        });
        files.descriptors[fd] = Some(Descriptor::File(id));
        fd as i64
    }

    pub(crate) fn open_tcp_accept(&mut self, files: &mut Files, listen_fd: u64) -> i64 {
        let Some(Descriptor::File(listen_file_id)) = files.descriptor(listen_fd) else {
            return EBADF;
        };
        let OpenBacking::TcpSocket(listen_sock_id) = self.0[listen_file_id]
            .as_ref()
            .expect("open socket")
            .backing
        else {
            return EBADF;
        };
        let Some(fd) = files.descriptors.iter().position(Option::is_none) else {
            return EMFILE;
        };
        let Some(id) = self.0.iter().position(Option::is_none) else {
            return ENFILE;
        };
        let child_sock_id = match net::tcp_sock_accept(listen_sock_id) {
            Ok(Some(s)) => s,
            Ok(None) => return -11, // EAGAIN
            Err(err) => return err,
        };
        self.0[id] = Some(OpenFile {
            backing: OpenBacking::TcpSocket(child_sock_id),
            offset: 0,
            refs: 1,
        });
        files.descriptors[fd] = Some(Descriptor::File(id));
        fd as i64
    }

    pub(crate) fn poll_events(&self, id: usize) -> u16 {
        match &self.0[id].as_ref().expect("open file description").backing {
            OpenBacking::Initramfs(_) | OpenBacking::QianFs { .. } => 1, // POLLIN
            OpenBacking::TcpSocket(sock_id) => net::tcp_sock_poll_events(*sock_id),
            OpenBacking::Epoll(_) => 0,
        }
    }

    pub(crate) fn open_epoll(&mut self, files: &mut Files) -> i64 {
        let Some(fd) = files.descriptors.iter().position(Option::is_none) else {
            return EMFILE;
        };
        let Some(id) = self.0.iter().position(Option::is_none) else {
            return ENFILE;
        };
        self.0[id] = Some(OpenFile {
            backing: OpenBacking::Epoll(Vec::new()),
            offset: 0,
            refs: 1,
        });
        files.descriptors[fd] = Some(Descriptor::File(id));
        fd as i64
    }

    pub(crate) fn epoll_ctl(
        &mut self,
        files: &Files,
        epfd: u64,
        op: u64,
        target_fd: u32,
        events: u16,
    ) -> i64 {
        const EPOLL_CTL_ADD: u64 = 1;
        const EPOLL_CTL_DEL: u64 = 2;
        const EPOLL_CTL_MOD: u64 = 3;
        let Some(Descriptor::File(id)) = files.descriptor(epfd) else {
            return EBADF;
        };
        if files.descriptor(u64::from(target_fd)).is_none() && op != EPOLL_CTL_DEL {
            return EBADF;
        }
        let OpenBacking::Epoll(list) =
            &mut self.0[id].as_mut().expect("open file description").backing
        else {
            return EINVAL;
        };
        match op {
            EPOLL_CTL_ADD => {
                if list.iter().any(|(f, _)| *f == target_fd) {
                    return -17; // EEXIST
                }
                if list.len() >= crate::user::MAX_POLL_FDS {
                    return ENOSPC;
                }
                list.push((target_fd, events));
                0
            }
            EPOLL_CTL_DEL => {
                let Some(pos) = list.iter().position(|(f, _)| *f == target_fd) else {
                    return ENOENT;
                };
                list.remove(pos);
                0
            }
            EPOLL_CTL_MOD => {
                let Some((_, ev)) = list.iter_mut().find(|(f, _)| *f == target_fd) else {
                    return ENOENT;
                };
                *ev = events;
                0
            }
            _ => EINVAL,
        }
    }

    pub(crate) fn epoll_interests(&self, files: &Files, epfd: u64) -> Result<&[(u32, u16)], i64> {
        let Some(Descriptor::File(id)) = files.descriptor(epfd) else {
            return Err(EBADF);
        };
        match &self.0[id].as_ref().expect("open file description").backing {
            OpenBacking::Epoll(list) => Ok(list.as_slice()),
            _ => Err(EINVAL),
        }
    }

    pub(crate) fn has_any_socket(&self) -> bool {
        self.0
            .iter()
            .flatten()
            .any(|f| matches!(f.backing, OpenBacking::TcpSocket(_)))
    }

    pub(crate) fn read(
        &mut self,
        memory: &mut Memory,
        root: &UserRoot,
        pid: u64,
        files: &Files,
        request: FileRead,
    ) -> i64 {
        let FileRead {
            fd,
            address,
            length,
        } = request;
        let Some(Descriptor::File(id)) = files.descriptor(fd) else {
            return EBADF;
        };
        let file = self.0[id].as_mut().expect("open file description");
        if let OpenBacking::TcpSocket(sock_id) = file.backing {
            let cap = (length as usize).min(4096);
            if cap == 0 {
                return 0;
            }
            let mut buf = vec![0u8; cap];
            return match net::tcp_sock_read(sock_id, &mut buf) {
                Ok(0) => 0,
                Ok(n) => {
                    if memory.copy_to_task(root, address, &buf[..n], pid).is_err() {
                        EFAULT
                    } else {
                        n as i64
                    }
                }
                Err(err) => err,
            };
        }
        let bytes: &[u8] = match &file.backing {
            OpenBacking::Initramfs(data) => data,
            OpenBacking::QianFs { data, .. } => data.as_slice(),
            OpenBacking::Epoll(_) => return EINVAL,
            OpenBacking::TcpSocket(_) => unreachable!(),
        };
        let remaining = &bytes[file.offset.min(bytes.len())..];
        let count = length.min(remaining.len() as u64) as usize;
        if count == 0 {
            return 0;
        }
        if memory
            .copy_to_task(root, address, &remaining[..count], pid)
            .is_err()
        {
            return EFAULT;
        }
        file.offset += count;
        count as i64
    }

    pub(crate) fn write(
        &mut self,
        memory: &Memory,
        root: &UserRoot,
        files: &Files,
        request: FileRead,
    ) -> i64 {
        let FileRead {
            fd,
            address,
            length,
        } = request;
        let Some(Descriptor::File(id)) = files.descriptor(fd) else {
            return EBADF;
        };
        let file = self.0[id].as_mut().expect("open file description");
        if let OpenBacking::TcpSocket(sock_id) = file.backing {
            let Ok(count) = usize::try_from(length) else {
                return EINVAL;
            };
            if count == 0 {
                return 0;
            }
            if count > net::MAX_HTTP_RESPONSE {
                return EINVAL;
            }
            let mut chunk = vec![0u8; count];
            if memory.copy_from_task(root, address, &mut chunk).is_err() {
                return EFAULT;
            }
            return match net::tcp_sock_write(sock_id, &chunk) {
                Ok(n) => n as i64,
                Err(err) => err,
            };
        }
        let OpenBacking::QianFs {
            data,
            writable: true,
            dirty,
            ..
        } = &mut file.backing
        else {
            return EBADF;
        };
        let Ok(count) = usize::try_from(length) else {
            return ENOSPC;
        };
        if count == 0 {
            return 0;
        }
        let Some(end) = file.offset.checked_add(count) else {
            return ENOSPC;
        };
        if end > qfs::MAX_FILE_BYTES {
            return ENOSPC;
        }
        let mut chunk = vec![0u8; count];
        if memory.copy_from_task(root, address, &mut chunk).is_err() {
            return EFAULT;
        }
        if end > data.len() {
            data.resize(end, 0);
        }
        data[file.offset..end].copy_from_slice(&chunk);
        file.offset = end;
        *dirty = true;
        count as i64
    }

    pub(crate) fn close(&mut self, files: &mut Files, fd: u64) -> i64 {
        let Some(Descriptor::File(id)) = files.descriptor(fd) else {
            return EBADF;
        };
        files.descriptors[fd as usize] = None;
        self.release(id)
    }

    pub(crate) fn mapping_source(&self, files: &Files, fd: u64) -> Option<&'static [u8]> {
        let Descriptor::File(id) = files.descriptor(fd)? else {
            return None;
        };
        match &self.0[id].as_ref().expect("open file description").backing {
            OpenBacking::Initramfs(bytes) => Some(bytes),
            OpenBacking::QianFs { .. } | OpenBacking::TcpSocket(_) | OpenBacking::Epoll(_) => None,
        }
    }

    pub(crate) fn duplicate(&mut self, files: &Files) {
        for id in files.file_ids() {
            self.retain(id);
        }
    }

    pub(crate) fn retain(&mut self, id: usize) {
        self.0[id].as_mut().expect("open file description").refs += 1;
    }

    pub(crate) fn release_all(&mut self, files: &Files) {
        for id in files.file_ids() {
            let _ = self.release(id);
        }
    }

    pub(crate) fn release(&mut self, id: usize) -> i64 {
        let file = self.0[id].as_mut().expect("open file description");
        file.refs -= 1;
        if file.refs == 0 {
            if let Some(open_file) = self.0[id].take() {
                match open_file.backing {
                    OpenBacking::QianFs {
                        path,
                        data,
                        dirty: true,
                        ..
                    } => {
                        return match qfs::write_file(&path, &data) {
                            Ok(_) => 0,
                            Err(err) => err,
                        };
                    }
                    OpenBacking::TcpSocket(sock_id) => {
                        let _ = net::tcp_sock_close(sock_id);
                    }
                    _ => {}
                }
            }
        }
        0
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Descriptor {
    File(usize),
    Pipe(End),
}

#[derive(Clone, Default)]
pub(crate) struct Files {
    descriptors: [Option<Descriptor>; MAX_OPEN],
}

impl Files {
    fn file_ids(&self) -> impl Iterator<Item = usize> + '_ {
        self.descriptors.iter().filter_map(|slot| match slot {
            Some(Descriptor::File(id)) => Some(*id),
            _ => None,
        })
    }

    pub(crate) fn descriptor(&self, fd: u64) -> Option<Descriptor> {
        self.descriptors
            .get(usize::try_from(fd).ok()?)
            .copied()
            .flatten()
    }

    pub(crate) fn replace(&mut self, fd: usize, descriptor: Descriptor) -> Option<Descriptor> {
        self.descriptors[fd].replace(descriptor)
    }

    pub(crate) fn pipe_end(&self, descriptor: u64) -> Option<End> {
        match self.descriptor(descriptor)? {
            Descriptor::Pipe(end) => Some(end),
            Descriptor::File(_) => None,
        }
    }

    pub(crate) fn free_pair(&self) -> Option<[usize; 2]> {
        let mut free = (0..MAX_OPEN).filter(|&index| self.descriptors[index].is_none());
        Some([free.next()?, free.next()?])
    }

    pub(crate) fn put_pipe(&mut self, index: usize, end: End) {
        debug_assert!(self.descriptors[index].is_none());
        self.descriptors[index] = Some(Descriptor::Pipe(end));
    }

    pub(crate) fn take_pipe(&mut self, descriptor: usize) -> End {
        let Some(Descriptor::Pipe(end)) = self.descriptors[descriptor].take() else {
            unreachable!("pipe descriptor validated before scheduling")
        };
        end
    }

    pub(crate) fn pipe_ends(&self) -> impl Iterator<Item = End> + '_ {
        self.descriptors.iter().filter_map(|slot| match slot {
            Some(Descriptor::Pipe(end)) => Some(*end),
            _ => None,
        })
    }
}
