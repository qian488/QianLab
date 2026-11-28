pub(crate) const PAGE_SIZE: u64 = 4096;
pub(crate) const FIRST_FREE: u64 = 0x20_0000;
const ENTRY_LIMIT: usize = 64;
pub(crate) const HANDOFF_SIZE: usize = 16 + ENTRY_LIMIT * 24;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Region {
    pub start: u64,
    pub end: u64,
}

#[derive(Clone, Copy, Default)]
struct Entry {
    range: Region,
    usable: bool,
}

pub(crate) struct Regions {
    entries: [Region; ENTRY_LIMIT],
    len: usize,
}

pub(crate) struct Cursor {
    index: usize,
    next: u64,
}

impl Cursor {
    pub fn take(&mut self, regions: &Regions) -> Option<u64> {
        let region = regions.as_slice().get(self.index)?;
        let address = self.next;
        self.next += PAGE_SIZE;
        if self.next == region.end {
            self.index += 1;
            if let Some(next) = regions.as_slice().get(self.index) {
                self.next = next.start;
            }
        }
        Some(address)
    }
}

impl Regions {
    pub fn parse(handoff: &[u8], physical_limit: u64) -> Result<Self, &'static str> {
        if handoff.len() < 16 || &handoff[..6] != b"QMMP\x01\x00" {
            return Err("invalid E820 handoff header");
        }
        let status = u16::from_le_bytes([handoff[6], handoff[7]]);
        if status != 0 {
            return Err("E820 enumeration did not complete");
        }
        let count = u16::from_le_bytes([handoff[8], handoff[9]]) as usize;
        if count == 0 || count > ENTRY_LIMIT || handoff.len() < 16 + count * 24 {
            return Err("invalid E820 entry count");
        }

        let mut entries = [Entry::default(); ENTRY_LIMIT];
        let mut points = [0; ENTRY_LIMIT * 2];
        let mut len = 0;
        let (records, _) = handoff[16..16 + count * 24].as_chunks::<24>();
        for bytes in records {
            let start = u64::from_le_bytes(bytes[..8].try_into().unwrap());
            let size = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
            let kind = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
            let flags = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
            if size == 0 || flags & 1 == 0 {
                continue;
            }
            let end = start.checked_add(size).ok_or("E820 region overflows")?;
            if kind == 1 && end > physical_limit {
                return Err("usable E820 RAM exceeds the direct-map address limit");
            }
            let start = start.max(FIRST_FREE);
            if start >= end {
                continue;
            }
            entries[len] = Entry {
                range: Region { start, end },
                usable: kind == 1,
            };
            points[len * 2] = start;
            points[len * 2 + 1] = end;
            len += 1;
        }

        let points = &mut points[..len * 2];
        points.sort_unstable();
        let mut regions = Self {
            entries: [Region::default(); ENTRY_LIMIT],
            len: 0,
        };
        let mut pending: Option<Region> = None;
        for pair in points.windows(2) {
            let [start, end] = [pair[0], pair[1]];
            if start == end {
                continue;
            }
            let mut usable = false;
            for entry in &entries[..len] {
                if entry.range.start <= start && end <= entry.range.end {
                    usable = entry.usable;
                    if !usable {
                        break;
                    }
                }
            }
            if usable {
                pending.get_or_insert(Region { start, end }).end = end;
            } else if let Some(region) = pending.take() {
                regions.push_aligned(region)?;
            }
        }
        if let Some(region) = pending {
            regions.push_aligned(region)?;
        }
        if regions.len == 0 {
            return Err("no complete usable E820 pages above 2 MiB");
        }
        Ok(regions)
    }

    fn push_aligned(&mut self, region: Region) -> Result<(), &'static str> {
        let start = (region.start + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let end = region.end & !(PAGE_SIZE - 1);
        if start < end {
            let entry = self
                .entries
                .get_mut(self.len)
                .ok_or("too many usable E820 ranges")?;
            *entry = Region { start, end };
            self.len += 1;
        }
        Ok(())
    }

    pub fn as_slice(&self) -> &[Region] {
        &self.entries[..self.len]
    }

    pub fn cursor(&self) -> Cursor {
        Cursor {
            index: 0,
            next: self.entries[0].start,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handoff(entries: &[(u64, u64, u32, u32)]) -> [u8; HANDOFF_SIZE] {
        let mut bytes = [0; HANDOFF_SIZE];
        bytes[..6].copy_from_slice(b"QMMP\x01\x00");
        bytes[8..10].copy_from_slice(&(entries.len() as u16).to_le_bytes());
        for (index, &(start, len, kind, flags)) in entries.iter().enumerate() {
            let offset = 16 + index * 24;
            bytes[offset..offset + 8].copy_from_slice(&start.to_le_bytes());
            bytes[offset + 8..offset + 16].copy_from_slice(&len.to_le_bytes());
            bytes[offset + 16..offset + 20].copy_from_slice(&kind.to_le_bytes());
            bytes[offset + 20..offset + 24].copy_from_slice(&flags.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn merges_usable_intervals_and_reserves_every_overlapping_page() {
        let bytes = handoff(&[
            (FIRST_FREE + 0x2001, 0x0ffe, 2, 1),
            (FIRST_FREE + 0x3800, 0x1800, 1, 1),
            (FIRST_FREE + 0x1000, 0, 2, 1),
            (FIRST_FREE + 0x0100, 0x0300, 2, 0),
            (FIRST_FREE - 0x1000, 0x4800, 1, 1),
        ]);
        let regions = Regions::parse(&bytes, 1 << 40).unwrap();
        assert_eq!(
            regions.as_slice(),
            &[
                Region {
                    start: FIRST_FREE,
                    end: FIRST_FREE + 0x2000
                },
                Region {
                    start: FIRST_FREE + 0x3000,
                    end: FIRST_FREE + 0x5000
                },
            ]
        );
    }

    #[test]
    fn rejects_overflows_and_partial_maps() {
        let bytes = handoff(&[(u64::MAX - 1, 3, 1, 1)]);
        assert_eq!(
            Regions::parse(&bytes, 1 << 40).err(),
            Some("E820 region overflows")
        );
        let mut bytes = handoff(&[(FIRST_FREE, PAGE_SIZE, 1, 1)]);
        bytes[6] = 2;
        assert_eq!(
            Regions::parse(&bytes, 1 << 40).err(),
            Some("E820 enumeration did not complete")
        );
        bytes[6] = 0;
        assert!(Regions::parse(&bytes[..30], 1 << 40).is_err());
        assert!(Regions::parse(&bytes, FIRST_FREE).is_err());
    }

    #[test]
    fn consumes_each_usable_page_once_until_exhaustion() {
        let bytes = handoff(&[
            (FIRST_FREE, PAGE_SIZE * 4, 1, 1),
            (FIRST_FREE + PAGE_SIZE * 2, PAGE_SIZE, 2, 1),
        ]);
        let regions = Regions::parse(&bytes, 1 << 40).unwrap();
        let mut cursor = regions.cursor();
        assert_eq!(cursor.take(&regions), Some(FIRST_FREE));
        assert_eq!(cursor.take(&regions), Some(FIRST_FREE + PAGE_SIZE));
        assert_eq!(cursor.take(&regions), Some(FIRST_FREE + PAGE_SIZE * 3));
        assert_eq!(cursor.take(&regions), None);
        assert_eq!(cursor.take(&regions), None);
    }
}
