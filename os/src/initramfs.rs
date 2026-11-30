//! A small, read-only cpio `newc` archive reader for the QianOS boot image.

extern crate alloc;

use alloc::vec::Vec;

const HEADER_SIZE: usize = 110;
const ALIGNMENT: usize = 4;
const MAX_ENTRIES: usize = 128;
pub(crate) const MAX_ARCHIVE_SIZE: usize = 512 * 1024;
const MAX_PATH: usize = 256;

const S_IFMT: u32 = 0o170000;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;

#[derive(Debug)]
struct Entry<'a> {
    path: CanonicalPath,
    data: Option<&'a [u8]>,
}

#[derive(Debug)]
pub(crate) struct Archive<'a> {
    entries: Vec<Entry<'a>>,
}

#[derive(Debug)]
pub(crate) struct File<'path, 'data> {
    pub(crate) path: &'path str,
    pub(crate) data: &'data [u8],
}

impl<'a> Archive<'a> {
    pub(crate) fn parse(bytes: &'a [u8]) -> Result<Self, &'static str> {
        if bytes.len() > MAX_ARCHIVE_SIZE {
            return Err("initramfs archive exceeds the size limit");
        }
        let mut archive = Self {
            entries: Vec::new(),
        };
        let mut offset = 0;
        let mut trailer = false;
        while offset < bytes.len() {
            let header_end = offset
                .checked_add(HEADER_SIZE)
                .ok_or("initramfs header offset overflows")?;
            let header = bytes
                .get(offset..header_end)
                .ok_or("initramfs header is truncated")?;
            if &header[..6] != b"070701" {
                return Err("invalid initramfs newc header");
            }
            let fields = fields(header)?;
            let mode = fields[1];
            let file_size =
                usize::try_from(fields[6]).map_err(|_| "initramfs file size overflows")?;
            let name_size =
                usize::try_from(fields[11]).map_err(|_| "initramfs name size overflows")?;
            if name_size <= 1 {
                return Err("initramfs entry has an empty name");
            }
            let name_end = header_end
                .checked_add(name_size)
                .ok_or("initramfs name bounds overflow")?;
            let name_with_nul = bytes
                .get(header_end..name_end)
                .ok_or("initramfs name is truncated")?;
            if name_with_nul.last() != Some(&0) {
                return Err("initramfs name is not NUL terminated");
            }
            let name = &name_with_nul[..name_size - 1];
            let data_start = align(name_end)?;
            let data_end = data_start
                .checked_add(file_size)
                .ok_or("initramfs file bounds overflow")?;
            let data = bytes
                .get(data_start..data_end)
                .ok_or("initramfs file data is truncated")?;
            let next = align(data_end)?;

            if name == b"TRAILER!!!" {
                if file_size != 0 {
                    return Err("initramfs trailer contains file data");
                }
                trailer = true;
                offset = next;
                break;
            }

            let canonical = normalize(name)?;
            if archive.entries.len() == MAX_ENTRIES {
                return Err("initramfs archive has too many entries");
            }
            for entry in &archive.entries {
                if entry.path.as_slice() == canonical.as_slice() {
                    return Err("initramfs archive contains a duplicate path");
                }
            }
            let data = match mode & S_IFMT {
                S_IFDIR => None,
                S_IFREG if canonical.as_slice() != b"/" => Some(data),
                S_IFREG => return Err("initramfs root must be a directory"),
                _ => return Err("unsupported initramfs entry type"),
            };
            archive
                .entries
                .try_reserve(1)
                .map_err(|_| "initramfs index allocation failed")?;
            archive.entries.push(Entry {
                path: canonical,
                data,
            });
            offset = next;
        }
        if !trailer {
            return Err("initramfs archive has no trailer");
        }
        if bytes
            .get(offset..)
            .ok_or("initramfs trailer padding is truncated")?
            .iter()
            .any(|&byte| byte != 0)
        {
            return Err("initramfs archive has trailing data");
        }
        Ok(archive)
    }

    pub(crate) fn find(&self, path: &str) -> Result<File<'_, 'a>, &'static str> {
        if !path.starts_with('/') {
            return Err("invalid initramfs path");
        }
        let canonical = normalize(path.as_bytes()).map_err(|_| "invalid initramfs path")?;
        for entry in &self.entries {
            if let Some(data) = entry.data {
                if entry.path.as_slice() == canonical.as_slice() {
                    let path = core::str::from_utf8(entry.path.as_slice())
                        .map_err(|_| "initramfs path is not UTF-8")?;
                    return Ok(File { path, data });
                }
            }
        }
        Err("initramfs file not found")
    }
}

fn fields(header: &[u8]) -> Result<[u32; 13], &'static str> {
    let mut values = [0; 13];
    for (value, field) in values.iter_mut().zip(header[6..].as_chunks::<8>().0) {
        for &byte in field {
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err("invalid initramfs hexadecimal field"),
            };
            *value = (*value << 4) | u32::from(digit);
        }
    }
    if values[12] != 0 {
        return Err("initramfs newc checksum field is nonzero");
    }
    Ok(values)
}

fn align(value: usize) -> Result<usize, &'static str> {
    value
        .checked_add(ALIGNMENT - 1)
        .map(|value| value & !(ALIGNMENT - 1))
        .ok_or("initramfs alignment overflows")
}

#[derive(Debug)]
struct CanonicalPath {
    bytes: [u8; MAX_PATH],
    len: usize,
}

impl CanonicalPath {
    fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

fn normalize(name: &[u8]) -> Result<CanonicalPath, &'static str> {
    if name.contains(&0) {
        return Err("initramfs path contains an embedded NUL");
    }
    let text = core::str::from_utf8(name).map_err(|_| "initramfs path is not UTF-8")?;
    let mut output = CanonicalPath {
        bytes: [0; MAX_PATH],
        len: 1,
    };
    output.bytes[0] = b'/';
    for component in text.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        if component == ".." {
            return Err("initramfs path contains `..`");
        }
        if output.len > 1 {
            if output.len == MAX_PATH {
                return Err("initramfs path exceeds the size limit");
            }
            output.bytes[output.len] = b'/';
            output.len += 1;
        }
        let component = component.as_bytes();
        let end = output
            .len
            .checked_add(component.len())
            .ok_or("initramfs path exceeds the size limit")?;
        if end > MAX_PATH {
            return Err("initramfs path exceeds the size limit");
        }
        output.bytes[output.len..end].copy_from_slice(component);
        output.len = end;
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(mut value: u32) -> [u8; 8] {
        let mut output = [b'0'; 8];
        for index in (0..8).rev() {
            output[index] = b"0123456789abcdef"[(value & 0xf) as usize];
            value >>= 4;
        }
        output
    }

    fn entry(mode: u32, name: &[u8], data: &[u8]) -> Vec<u8> {
        let mut output = vec![b'0'; HEADER_SIZE];
        output[..6].copy_from_slice(b"070701");
        output[14..22].copy_from_slice(&hex(mode));
        output[54..62].copy_from_slice(&hex(data.len() as u32));
        output[94..102].copy_from_slice(&hex((name.len() + 1) as u32));
        output.extend_from_slice(name);
        output.push(0);
        output.resize(output.len().next_multiple_of(ALIGNMENT), 0);
        output.extend_from_slice(data);
        output.resize(output.len().next_multiple_of(ALIGNMENT), 0);
        output
    }

    fn archive(entries: &[(&[u8], u32, &[u8])]) -> Vec<u8> {
        let mut output = Vec::new();
        for &(name, mode, data) in entries {
            output.extend(entry(mode, name, data));
        }
        output.extend(entry(S_IFREG, b"TRAILER!!!", &[]));
        output
    }

    #[test]
    fn parses_files_directories_and_normalizes_paths() {
        let bytes = archive(&[
            (b"etc/./message", S_IFREG, b"hello"),
            (b"etc", S_IFDIR, b""),
            (b"etc/empty", S_IFREG, b""),
            (b".", S_IFDIR, b""),
        ]);
        let data = {
            let archive = Archive::parse(&bytes).unwrap();
            let file = archive.find("/etc//./message").unwrap();
            assert_eq!(file.path, "/etc/message");
            assert_eq!(archive.find("/etc/empty").unwrap().data, b"");
            for directory_or_missing in ["/", "/etc", "/missing"] {
                assert_eq!(
                    archive.find(directory_or_missing).unwrap_err(),
                    "initramfs file not found"
                );
            }
            for invalid in ["etc/message", "/etc/../etc/message", "/etc/\0message"] {
                assert_eq!(archive.find(invalid).unwrap_err(), "invalid initramfs path");
            }
            file.data
        };
        assert_eq!(data, b"hello");
    }

    #[test]
    fn rejects_malformed_headers_names_and_data_bounds() {
        let mut bytes = archive(&[(b"a", S_IFREG, b"x")]);
        bytes[0] = b'X';
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "invalid initramfs newc header"
        );
        let mut bytes = archive(&[(b"a", S_IFREG, b"x")]);
        bytes[HEADER_SIZE + 1] = b'x';
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "initramfs name is not NUL terminated"
        );
        let mut bytes = archive(&[(b"a", S_IFREG, b"x")]);
        bytes[54..62].copy_from_slice(&hex(u32::MAX));
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "initramfs file data is truncated"
        );
        let mut bytes = archive(&[(b"a", S_IFREG, b"x")]);
        bytes[94..102].copy_from_slice(&hex(u32::MAX));
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "initramfs name is truncated"
        );
        let bytes = archive(&[(b"../a", S_IFREG, b"x")]);
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "initramfs path contains `..`"
        );
        let bytes = archive(&[(b"a", 0o120000, b"x")]);
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "unsupported initramfs entry type"
        );
        let bytes = archive(&[(b"\xff", S_IFREG, b"x")]);
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "initramfs path is not UTF-8"
        );
        let bytes = archive(&[(b"a\0b", S_IFREG, b"x")]);
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "initramfs path contains an embedded NUL"
        );
    }

    #[test]
    fn rejects_duplicate_paths_missing_trailer_and_trailing_bytes() {
        let bytes = archive(&[(b"a", S_IFREG, b"x"), (b"/a", S_IFREG, b"y")]);
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "initramfs archive contains a duplicate path"
        );
        let mut bytes = archive(&[(b"a", S_IFREG, b"x")]);
        bytes.truncate(entry(S_IFREG, b"a", b"x").len());
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "initramfs archive has no trailer"
        );
        let mut bytes = archive(&[(b"a", S_IFREG, b"x")]);
        bytes.push(1);
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "initramfs archive has trailing data"
        );
    }

    #[test]
    fn rejects_archive_and_path_limits() {
        assert_eq!(
            Archive::parse(&vec![0; MAX_ARCHIVE_SIZE + 1]).unwrap_err(),
            "initramfs archive exceeds the size limit"
        );
        let long_name = vec![b'a'; MAX_PATH];
        let bytes = archive(&[(&long_name, S_IFREG, b"")]);
        assert_eq!(
            Archive::parse(&bytes).unwrap_err(),
            "initramfs path exceeds the size limit"
        );
        let mut raw = Vec::new();
        for index in 0..=MAX_ENTRIES {
            raw.extend(entry(S_IFREG, format!("file{index}").as_bytes(), b""));
        }
        raw.extend(entry(S_IFREG, b"TRAILER!!!", &[]));
        assert_eq!(
            Archive::parse(&raw).unwrap_err(),
            "initramfs archive has too many entries"
        );
    }
}
