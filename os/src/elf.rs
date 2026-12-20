//! The static ELF64 executable format accepted by QianOS.

pub(crate) const USER_START: u64 = 0x4000_0000;
pub(crate) const STACK_TOP: u64 = 0x8000_0000;
pub(crate) const STACK_SIZE: u64 = 4096;
pub(crate) const STACK_GUARD_SIZE: u64 = 4096;

const PAGE_SIZE: u64 = 4096;
const SEGMENT_END: u64 = STACK_TOP - STACK_SIZE - STACK_GUARD_SIZE;
const MAX_FILE_SIZE: usize = 256 * 1024;
const MAX_PROGRAM_HEADERS: usize = 16;
const MAX_IMAGE_PAGES: u64 = 256;
const HEADER_SIZE: usize = 64;
const PROGRAM_HEADER_SIZE: usize = 56;

const PT_NULL: u32 = 0;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_NOTE: u32 = 4;
const PT_PHDR: u32 = 6;
const PT_GNU_STACK: u32 = 0x6474_e551;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

pub(crate) struct Elf<'a> {
    entry: u64,
    segments: [Option<Segment<'a>>; MAX_PROGRAM_HEADERS],
}

#[derive(Clone, Copy)]
pub(crate) struct Segment<'a> {
    pub(crate) address: u64,
    pub(crate) bytes: &'a [u8],
    pub(crate) memory_size: u64,
    pub(crate) writable: bool,
    pub(crate) executable: bool,
}

impl Segment<'_> {
    // Called after validating that the entire segment fits below the stack guard.
    fn pages(self) -> core::ops::Range<u64> {
        let first = self.address & !(PAGE_SIZE - 1);
        let end = (self.address + self.memory_size).next_multiple_of(PAGE_SIZE);
        first..end
    }
}

impl<'a> Elf<'a> {
    pub(crate) fn parse(bytes: &'a [u8]) -> Result<Self, &'static str> {
        if bytes.len() > MAX_FILE_SIZE {
            return Err("ELF file exceeds the size limit");
        }
        let header = bytes.get(..HEADER_SIZE).ok_or("invalid ELF64 header")?;
        // ELF magic followed by 64-bit class, little-endian encoding and version 1.
        if &header[..7] != b"\x7fELF\x02\x01\x01" || read_u16(header, 52) as usize != HEADER_SIZE {
            return Err("invalid ELF64 header");
        }
        // ET_EXEC, EM_X86_64, EV_CURRENT.
        if read_u16(header, 16) != 2 || read_u16(header, 18) != 62 || read_u32(header, 20) != 1 {
            return Err("unsupported ELF64 executable");
        }
        let entry = read_u64(header, 24);
        let program_headers = program_headers(bytes, header)?;
        let mut elf = Self {
            entry,
            segments: [None; MAX_PROGRAM_HEADERS],
        };
        let mut total_pages = 0;

        for (index, header) in program_headers
            .as_chunks::<PROGRAM_HEADER_SIZE>()
            .0
            .iter()
            .enumerate()
        {
            match read_u32(header, 0) {
                PT_NULL | PT_NOTE | PT_PHDR => {}
                PT_GNU_STACK if read_u32(header, 4) & PF_X == 0 => {}
                PT_GNU_STACK => return Err("ELF requests an executable stack"),
                PT_DYNAMIC | PT_INTERP => return Err("ELF dynamic loading is unsupported"),
                PT_LOAD => {
                    let Some(segment) = load_segment(bytes, header)? else {
                        continue;
                    };
                    let pages = segment.pages();
                    for other in elf.segments() {
                        let occupied = other.pages();
                        if pages.start < occupied.end && occupied.start < pages.end {
                            return Err("ELF load segments overlap a page");
                        }
                    }
                    total_pages += (pages.end - pages.start) / PAGE_SIZE;
                    if total_pages > MAX_IMAGE_PAGES {
                        return Err("ELF image exceeds the page limit");
                    }
                    elf.segments[index] = Some(segment);
                }
                _ => return Err("unsupported ELF program header type"),
            }
        }

        if !elf.segments().any(|segment| {
            segment.executable
                && (segment.address..segment.address + segment.bytes.len() as u64).contains(&entry)
        }) {
            return Err("ELF entry is outside file-backed executable code");
        }
        Ok(elf)
    }

    pub(crate) fn entry(&self) -> u64 {
        self.entry
    }

    pub(crate) fn segments(&self) -> impl Iterator<Item = Segment<'a>> + '_ {
        self.segments.iter().flatten().copied()
    }
}

fn program_headers<'a>(bytes: &'a [u8], header: &[u8]) -> Result<&'a [u8], &'static str> {
    let error = "invalid ELF program header table";
    let offset = usize::try_from(read_u64(header, 32)).map_err(|_| error)?;
    let count = read_u16(header, 56) as usize;
    if read_u16(header, 54) as usize != PROGRAM_HEADER_SIZE
        || !(1..=MAX_PROGRAM_HEADERS).contains(&count)
        || offset < HEADER_SIZE
    {
        return Err(error);
    }
    let end = offset
        .checked_add(count * PROGRAM_HEADER_SIZE)
        .ok_or(error)?;
    bytes.get(offset..end).ok_or(error)
}

fn load_segment<'a>(bytes: &'a [u8], header: &[u8]) -> Result<Option<Segment<'a>>, &'static str> {
    let flags = read_u32(header, 4);
    let offset = read_u64(header, 8);
    let address = read_u64(header, 16);
    let file_size = read_u64(header, 32);
    let memory_size = read_u64(header, 40);
    let alignment = read_u64(header, 48);
    let writable = flags & PF_W != 0;
    let executable = flags & PF_X != 0;
    if writable && executable {
        return Err("ELF segment is writable and executable");
    }
    if flags & PF_R == 0 || flags & !(PF_R | PF_W | PF_X) != 0 {
        return Err("unsupported ELF segment flags");
    }
    if file_size > memory_size {
        return Err("ELF segment file size exceeds memory size");
    }
    if memory_size == 0 {
        return Ok(None);
    }
    if address % PAGE_SIZE != offset % PAGE_SIZE
        || (alignment > 1
            && (!alignment.is_power_of_two() || address % alignment != offset % alignment))
    {
        return Err("ELF segment has invalid alignment");
    }

    let address_error = "ELF segment is outside the user address range";
    let end = address.checked_add(memory_size).ok_or(address_error)?;
    if address < USER_START || end > SEGMENT_END {
        return Err(address_error);
    }

    let file = if file_size == 0 {
        // A zero-fill segment may have a nominal offset beyond the end of the file.
        &[]
    } else {
        let error = "ELF segment is outside the file";
        let end = offset.checked_add(file_size).ok_or(error)?;
        let start = usize::try_from(offset).map_err(|_| error)?;
        let end = usize::try_from(end).map_err(|_| error)?;
        bytes.get(start..end).ok_or(error)?
    };
    Ok(Some(Segment {
        address,
        bytes: file,
        memory_size,
        writable,
        executable,
    }))
}

// Callers establish the sizes of ELF and program headers before reading fields.
fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

const DT_NULL: i64 = 0;
const DT_STRTAB: i64 = 5;
const DT_SYMTAB: i64 = 6;
const DT_RELA: i64 = 7;
const DT_RELASZ: i64 = 8;
const DT_RELAENT: i64 = 9;
const DT_STRSZ: i64 = 10;
const DT_SYMENT: i64 = 11;

pub(crate) const R_X86_64_GLOB_DAT: u32 = 6;
pub(crate) const R_X86_64_JUMP_SLOT: u32 = 7;
pub(crate) const R_X86_64_RELATIVE: u32 = 8;

#[derive(Clone, Copy)]
pub(crate) struct DynSegment<'a> {
    pub(crate) file_offset: usize,
    pub(crate) vaddr: u64,
    pub(crate) bytes: &'a [u8],
    pub(crate) memory_size: u64,
    pub(crate) writable: bool,
    pub(crate) executable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RelaEntry {
    pub(crate) offset: u64,
    pub(crate) r_type: u32,
    pub(crate) sym_index: u32,
    pub(crate) addend: i64,
}

/// Relocatable ELF64 shared library (`ET_DYN`, `PT_LOAD` + `PT_DYNAMIC`).
pub(crate) struct SharedObject<'a> {
    bytes: &'a [u8],
    segments: [Option<DynSegment<'a>>; MAX_PROGRAM_HEADERS],
    symtab_off: usize,
    sym_count: usize,
    syment: usize,
    strtab_off: usize,
    strsz: usize,
    rela_off: usize,
    relasz: usize,
    relaent: usize,
}

impl<'a> SharedObject<'a> {
    pub(crate) fn parse(bytes: &'a [u8]) -> Result<Self, &'static str> {
        if bytes.len() > MAX_FILE_SIZE {
            return Err("ELF shared object exceeds the size limit");
        }
        let header = bytes.get(..HEADER_SIZE).ok_or("invalid ELF64 header")?;
        if &header[..7] != b"\x7fELF\x02\x01\x01" || read_u16(header, 52) as usize != HEADER_SIZE {
            return Err("invalid ELF64 header");
        }
        // ET_DYN (3), EM_X86_64 (62), EV_CURRENT (1).
        if read_u16(header, 16) != 3 || read_u16(header, 18) != 62 || read_u32(header, 20) != 1 {
            return Err("unsupported ELF64 shared object");
        }
        let pheaders = program_headers(bytes, header)?;
        let mut segments = [None; MAX_PROGRAM_HEADERS];
        let mut dyn_slice: Option<&'a [u8]> = None;

        for (index, ph) in pheaders
            .as_chunks::<PROGRAM_HEADER_SIZE>()
            .0
            .iter()
            .enumerate()
        {
            match read_u32(ph, 0) {
                PT_LOAD => {
                    let flags = read_u32(ph, 4);
                    let file_offset = usize::try_from(read_u64(ph, 8))
                        .map_err(|_| "ELF segment offset exceeds host size")?;
                    let vaddr = read_u64(ph, 16);
                    let file_size = usize::try_from(read_u64(ph, 32))
                        .map_err(|_| "ELF segment size exceeds host size")?;
                    let memory_size = read_u64(ph, 40);
                    if memory_size == 0 {
                        continue;
                    }
                    if flags & PF_W != 0 && flags & PF_X != 0 {
                        return Err("ELF segment is both writable and executable");
                    }
                    let end = file_offset
                        .checked_add(file_size)
                        .ok_or("ELF segment out of bounds")?;
                    let seg_bytes = bytes
                        .get(file_offset..end)
                        .ok_or("ELF segment out of bounds")?;
                    segments[index] = Some(DynSegment {
                        file_offset,
                        vaddr,
                        bytes: seg_bytes,
                        memory_size,
                        writable: flags & PF_W != 0,
                        executable: flags & PF_X != 0,
                    });
                }
                PT_DYNAMIC => {
                    let off = usize::try_from(read_u64(ph, 8)).map_err(|_| "invalid PT_DYNAMIC")?;
                    let sz = usize::try_from(read_u64(ph, 32)).map_err(|_| "invalid PT_DYNAMIC")?;
                    let end = off.checked_add(sz).ok_or("invalid PT_DYNAMIC")?;
                    dyn_slice = Some(bytes.get(off..end).ok_or("invalid PT_DYNAMIC")?);
                }
                _ => {}
            }
        }

        let vaddr_to_off = |va: u64| -> Option<usize> {
            for seg in segments.iter().flatten() {
                if va >= seg.vaddr && va < seg.vaddr + seg.bytes.len() as u64 {
                    return Some(seg.file_offset + (va - seg.vaddr) as usize);
                }
            }
            None
        };

        let mut symtab_va = 0u64;
        let mut strtab_va = 0u64;
        let mut strsz = 0usize;
        let mut syment = 24usize;
        let mut rela_va = 0u64;
        let mut relasz = 0usize;
        let mut relaent = 24usize;

        if let Some(dyn_bytes) = dyn_slice {
            for entry in dyn_bytes.as_chunks::<16>().0 {
                let tag = i64::from_le_bytes(entry[0..8].try_into().unwrap());
                let val = u64::from_le_bytes(entry[8..16].try_into().unwrap());
                match tag {
                    DT_NULL => break,
                    DT_SYMTAB => symtab_va = val,
                    DT_STRTAB => strtab_va = val,
                    DT_STRSZ => strsz = val as usize,
                    DT_SYMENT => syment = val as usize,
                    DT_RELA => rela_va = val,
                    DT_RELASZ => relasz = val as usize,
                    DT_RELAENT => relaent = val as usize,
                    _ => {}
                }
            }
        }

        let symtab_off = if symtab_va != 0 {
            vaddr_to_off(symtab_va).unwrap_or(0)
        } else {
            0
        };
        let strtab_off = if strtab_va != 0 {
            vaddr_to_off(strtab_va).unwrap_or(0)
        } else {
            0
        };
        let rela_off = if rela_va != 0 {
            vaddr_to_off(rela_va).unwrap_or(0)
        } else {
            0
        };
        // Bound symbol table scan cleanly via strtab offset or remaining file bytes.
        let sym_bytes_len = if symtab_off != 0 && strtab_off > symtab_off {
            strtab_off - symtab_off
        } else if symtab_off != 0 {
            bytes.len().saturating_sub(symtab_off).min(24 * 64)
        } else {
            0
        };
        let sym_count = if syment >= 24 {
            sym_bytes_len / syment
        } else {
            0
        };

        Ok(Self {
            bytes,
            segments,
            symtab_off,
            sym_count,
            syment,
            strtab_off,
            strsz,
            rela_off,
            relasz,
            relaent,
        })
    }

    pub(crate) fn segments(&self) -> impl Iterator<Item = DynSegment<'a>> + '_ {
        self.segments.iter().flatten().copied()
    }

    pub(crate) fn sym_value(&self, index: u32) -> Option<u64> {
        let idx = index as usize;
        if idx == 0 || idx >= self.sym_count {
            return None;
        }
        let off = self.symtab_off + idx * self.syment;
        let entry = self.bytes.get(off..off + 24)?;
        let st_shndx = read_u16(entry, 6);
        if st_shndx == 0 {
            return None;
        }
        Some(read_u64(entry, 8))
    }

    pub(crate) fn lookup_symbol(&self, name: &str) -> Option<u64> {
        if self.symtab_off == 0 || self.strtab_off == 0 || self.strsz == 0 {
            return None;
        }
        let strtab = self
            .bytes
            .get(self.strtab_off..self.strtab_off + self.strsz)?;
        for idx in 1..self.sym_count {
            let off = self.symtab_off + idx * self.syment;
            let Some(entry) = self.bytes.get(off..off + 24) else {
                break;
            };
            let st_name = read_u32(entry, 0) as usize;
            let st_shndx = read_u16(entry, 6);
            let st_value = read_u64(entry, 8);
            if st_shndx == 0 || st_name >= strtab.len() {
                continue;
            }
            let tail = &strtab[st_name..];
            let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
            if tail[..end] == *name.as_bytes() {
                return Some(st_value);
            }
        }
        None
    }

    pub(crate) fn relocations(&self) -> impl Iterator<Item = RelaEntry> + '_ {
        let count = if self.rela_off != 0 && self.relaent >= 24 {
            self.relasz / self.relaent
        } else {
            0
        };
        (0..count).filter_map(move |i| {
            let off = self.rela_off + i * self.relaent;
            let e = self.bytes.get(off..off + 24)?;
            let offset = read_u64(e, 0);
            let info = read_u64(e, 8);
            let addend = i64::from_le_bytes(e[16..24].try_into().unwrap());
            Some(RelaEntry {
                offset,
                r_type: (info & 0xffff_ffff) as u32,
                sym_index: (info >> 32) as u32,
                addend,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: u64 = USER_START + 0x2140;
    const DATA: u64 = USER_START + 0x5001;
    const DATA_HEADER: usize = HEADER_SIZE + PROGRAM_HEADER_SIZE;

    fn put(bytes: &mut [u8], offset: usize, value: impl AsRef<[u8]>) {
        let value = value.as_ref();
        bytes[offset..offset + value.len()].copy_from_slice(value);
    }

    fn fixture() -> Vec<u8> {
        let mut bytes = vec![0; 0x3002];
        put(&mut bytes, 0, b"\x7fELF\x02\x01\x01");
        put(&mut bytes, 16, 2u16.to_le_bytes());
        put(&mut bytes, 18, 62u16.to_le_bytes());
        put(&mut bytes, 20, 1u32.to_le_bytes());
        put(&mut bytes, 24, (TEXT + 1).to_le_bytes());
        put(&mut bytes, 32, (HEADER_SIZE as u64).to_le_bytes());
        put(&mut bytes, 52, (HEADER_SIZE as u16).to_le_bytes());
        put(&mut bytes, 54, (PROGRAM_HEADER_SIZE as u16).to_le_bytes());
        put(&mut bytes, 56, 2u16.to_le_bytes());

        for (header, flags, offset, address, file_size, memory_size) in [
            (HEADER_SIZE, PF_R | PF_X, 0x140u64, TEXT, 4u64, 4u64),
            (DATA_HEADER, PF_R | PF_W, 0x2001, DATA, 0x1001, 0x3100),
        ] {
            put(&mut bytes, header, PT_LOAD.to_le_bytes());
            put(&mut bytes, header + 4, flags.to_le_bytes());
            put(&mut bytes, header + 8, offset.to_le_bytes());
            put(&mut bytes, header + 16, address.to_le_bytes());
            put(&mut bytes, header + 32, file_size.to_le_bytes());
            put(&mut bytes, header + 40, memory_size.to_le_bytes());
            put(&mut bytes, header + 48, PAGE_SIZE.to_le_bytes());
        }
        bytes[0x140..0x144].copy_from_slice(&[0x90, 0x90, 0x90, 0xf4]);
        bytes[0x2001] = 42;
        bytes[0x3001] = 55;
        bytes
    }

    fn assert_error(bytes: &[u8], expected: &'static str) {
        assert_eq!(Elf::parse(bytes).err(), Some(expected));
    }

    #[test]
    fn reads_unaligned_entry_segments_and_bss_extent() {
        let bytes = fixture();
        let elf = Elf::parse(&bytes).unwrap();
        assert_eq!(elf.entry(), TEXT + 1);
        let segments = elf.segments().collect::<Vec<_>>();
        let [text, data] = segments.as_slice() else {
            panic!("expected two load segments");
        };
        assert_eq!(text.address, TEXT);
        assert_eq!(text.bytes, [0x90, 0x90, 0x90, 0xf4]);
        assert!(text.executable && !text.writable);
        assert_eq!(data.address, DATA);
        assert_eq!(data.bytes.len(), 0x1001);
        assert_eq!(data.bytes.first(), Some(&42));
        assert_eq!(data.bytes.last(), Some(&55));
        assert_eq!(data.memory_size, 0x3100);
        assert!(data.writable && !data.executable);
    }

    #[test]
    fn parses_et_dyn_shared_object_symbols_and_relocations() {
        let mut bytes = vec![0u8; 0x3000];
        put(&mut bytes, 0, b"\x7fELF\x02\x01\x01");
        put(&mut bytes, 16, 3u16.to_le_bytes()); // ET_DYN
        put(&mut bytes, 18, 62u16.to_le_bytes());
        put(&mut bytes, 20, 1u32.to_le_bytes());
        put(&mut bytes, 32, (HEADER_SIZE as u64).to_le_bytes());
        put(&mut bytes, 52, (HEADER_SIZE as u16).to_le_bytes());
        put(&mut bytes, 54, (PROGRAM_HEADER_SIZE as u16).to_le_bytes());
        put(&mut bytes, 56, 3u16.to_le_bytes());

        // PHDR 0: PT_LOAD RX at 0x0..0x2000 (holds dynsym, dynstr, rela, text)
        let ph0 = HEADER_SIZE;
        put(&mut bytes, ph0, PT_LOAD.to_le_bytes());
        put(&mut bytes, ph0 + 4, (PF_R | PF_X).to_le_bytes());
        put(&mut bytes, ph0 + 8, 0u64.to_le_bytes());
        put(&mut bytes, ph0 + 16, 0u64.to_le_bytes());
        put(&mut bytes, ph0 + 32, 0x2000u64.to_le_bytes());
        put(&mut bytes, ph0 + 40, 0x2000u64.to_le_bytes());

        // PHDR 1: PT_LOAD RW at 0x2000..0x3000 (GOT / data)
        let ph1 = HEADER_SIZE + PROGRAM_HEADER_SIZE;
        put(&mut bytes, ph1, PT_LOAD.to_le_bytes());
        put(&mut bytes, ph1 + 4, (PF_R | PF_W).to_le_bytes());
        put(&mut bytes, ph1 + 8, 0x2000u64.to_le_bytes());
        put(&mut bytes, ph1 + 16, 0x2000u64.to_le_bytes());
        put(&mut bytes, ph1 + 32, 0x1000u64.to_le_bytes());
        put(&mut bytes, ph1 + 40, 0x1000u64.to_le_bytes());

        // PHDR 2: PT_DYNAMIC at 0x1800
        let ph2 = HEADER_SIZE + PROGRAM_HEADER_SIZE * 2;
        put(&mut bytes, ph2, PT_DYNAMIC.to_le_bytes());
        put(&mut bytes, ph2 + 8, 0x1800u64.to_le_bytes());
        put(&mut bytes, ph2 + 16, 0x1800u64.to_le_bytes());
        put(&mut bytes, ph2 + 32, 0x100u64.to_le_bytes());

        // .dynsym at 0x1000 (2 entries: null + qian_calc at 0x1500)
        put(&mut bytes, 0x1000 + 24, 1u32.to_le_bytes()); // st_name = 1
        put(&mut bytes, 0x1000 + 24 + 6, 1u16.to_le_bytes()); // st_shndx = 1
        put(&mut bytes, 0x1000 + 24 + 8, 0x1500u64.to_le_bytes()); // st_value

        // .dynstr at 0x1030
        put(&mut bytes, 0x1030, b"\0qian_calc\0");

        // .rela.dyn at 0x1100 (1 R_X86_64_RELATIVE entry)
        put(&mut bytes, 0x1100, 0x2008u64.to_le_bytes());
        put(
            &mut bytes,
            0x1108,
            u64::from(R_X86_64_RELATIVE).to_le_bytes(),
        );
        put(&mut bytes, 0x1110, 0x2010i64.to_le_bytes());

        // .dynamic at 0x1800
        let entries = [
            (DT_SYMTAB, 0x1000u64),
            (DT_STRTAB, 0x1030),
            (DT_STRSZ, 12),
            (DT_SYMENT, 24),
            (DT_RELA, 0x1100),
            (DT_RELASZ, 24),
            (DT_RELAENT, 24),
            (DT_NULL, 0),
        ];
        for (i, (tag, val)) in entries.into_iter().enumerate() {
            put(&mut bytes, 0x1800 + i * 16, tag.to_le_bytes());
            put(&mut bytes, 0x1800 + i * 16 + 8, val.to_le_bytes());
        }

        let so = SharedObject::parse(&bytes).unwrap();
        let segs: Vec<_> = so.segments().collect();
        assert_eq!(segs.len(), 2);
        assert!(segs[0].executable && !segs[0].writable && segs[0].memory_size == 0x2000);
        assert!(segs[1].writable && !segs[1].executable && segs[1].memory_size == 0x1000);
        assert_eq!(so.sym_value(1), Some(0x1500));
        assert_eq!(so.lookup_symbol("qian_calc"), Some(0x1500));
        assert_eq!(so.lookup_symbol("missing"), None);
        let relas: Vec<_> = so.relocations().collect();
        assert_ne!(R_X86_64_GLOB_DAT, R_X86_64_JUMP_SLOT);
        assert_eq!(
            relas,
            vec![RelaEntry {
                offset: 0x2008,
                r_type: R_X86_64_RELATIVE,
                sym_index: 0,
                addend: 0x2010,
            }]
        );
    }

    #[test]
    fn permits_load_segments_with_only_zero_fill() {
        let mut bytes = fixture();
        put(&mut bytes, DATA_HEADER + 8, 0x8001u64.to_le_bytes());
        put(&mut bytes, DATA_HEADER + 32, 0u64.to_le_bytes());
        let elf = Elf::parse(&bytes).unwrap();
        let segment = elf.segments().nth(1).unwrap();
        assert!(segment.bytes.is_empty());
        assert_eq!(segment.memory_size, 0x3100);
    }

    #[test]
    fn rejects_incomplete_headers_tables_and_file_ranges() {
        let mut bytes = fixture();
        assert_error(&bytes[..63], "invalid ELF64 header");
        assert_error(&bytes[..DATA_HEADER], "invalid ELF program header table");
        assert_error(&bytes[..bytes.len() - 1], "ELF segment is outside the file");
        put(&mut bytes, 32, u64::MAX.to_le_bytes());
        assert_error(&bytes, "invalid ELF program header table");
    }

    #[test]
    fn rejects_nonstatic_executables_and_unenforceable_permissions() {
        let mut bytes = fixture();
        put(&mut bytes, 16, 3u16.to_le_bytes());
        assert_error(&bytes, "unsupported ELF64 executable");
        put(&mut bytes, 16, 2u16.to_le_bytes());
        for header in [PT_DYNAMIC, PT_INTERP] {
            put(&mut bytes, DATA_HEADER, header.to_le_bytes());
            assert_error(&bytes, "ELF dynamic loading is unsupported");
        }
        put(&mut bytes, DATA_HEADER, PT_GNU_STACK.to_le_bytes());
        put(
            &mut bytes,
            DATA_HEADER + 4,
            (PF_R | PF_W | PF_X).to_le_bytes(),
        );
        assert_error(&bytes, "ELF requests an executable stack");
        put(&mut bytes, DATA_HEADER, PT_LOAD.to_le_bytes());
        assert_error(&bytes, "ELF segment is writable and executable");
    }

    #[test]
    fn rejects_segment_bounds_alignment_and_overlap() {
        let mut bytes = fixture();
        put(&mut bytes, DATA_HEADER + 40, 1u64.to_le_bytes());
        assert_error(&bytes, "ELF segment file size exceeds memory size");
        put(&mut bytes, DATA_HEADER + 40, 0x3100u64.to_le_bytes());
        put(
            &mut bytes,
            DATA_HEADER + 16,
            (SEGMENT_END - PAGE_SIZE + 1).to_le_bytes(),
        );
        assert_error(&bytes, "ELF segment is outside the user address range");
        put(
            &mut bytes,
            DATA_HEADER + 16,
            (u64::MAX - PAGE_SIZE + 2).to_le_bytes(),
        );
        assert_error(&bytes, "ELF segment is outside the user address range");
        put(&mut bytes, DATA_HEADER + 16, (DATA + 1).to_le_bytes());
        assert_error(&bytes, "ELF segment has invalid alignment");
        put(&mut bytes, DATA_HEADER + 16, (TEXT + 0x10).to_le_bytes());
        put(&mut bytes, DATA_HEADER + 8, 0x150u64.to_le_bytes());
        assert_error(&bytes, "ELF load segments overlap a page");
    }

    #[test]
    fn rejects_entries_in_data_and_in_executable_zero_fill() {
        let mut bytes = fixture();
        put(&mut bytes, 24, DATA.to_le_bytes());
        assert_error(&bytes, "ELF entry is outside file-backed executable code");
        put(&mut bytes, 24, (TEXT + 4).to_le_bytes());
        put(&mut bytes, HEADER_SIZE + 40, 8u64.to_le_bytes());
        assert_error(&bytes, "ELF entry is outside file-backed executable code");
    }

    #[test]
    fn rejects_files_header_counts_and_mapped_images_above_limits() {
        assert_error(
            &vec![0; MAX_FILE_SIZE + 1],
            "ELF file exceeds the size limit",
        );
        let mut bytes = fixture();
        put(
            &mut bytes,
            56,
            ((MAX_PROGRAM_HEADERS + 1) as u16).to_le_bytes(),
        );
        assert_error(&bytes, "invalid ELF program header table");
        put(&mut bytes, 56, 2u16.to_le_bytes());
        put(
            &mut bytes,
            DATA_HEADER + 40,
            (MAX_IMAGE_PAGES * PAGE_SIZE).to_le_bytes(),
        );
        assert_error(&bytes, "ELF image exceeds the page limit");
    }
}
