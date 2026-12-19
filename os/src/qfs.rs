//! QianFS: crash-consistent persistent filesystem with CRC32 redo journaling.
//!
//! Layout (512-byte sectors, requires disk capacity >= 64 sectors):
//! - LBA 0:      Superblock (`QIANFS01` + CRC32)
//! - LBA 1..=4:  Inode table (32 inodes x 64 bytes; inode 0 is `/`)
//! - LBA 5:      Data block allocation bitmap (up to 4,096 data blocks)
//! - LBA 16:     Redo journal commit header (`QFSJRNL1` + payload & header CRC32)
//! - LBA 17..32: Redo journal payload sectors (up to 16 sectors per transaction)
//! - LBA 48..:   Data blocks

#![cfg_attr(not(test), allow(dead_code))]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

#[cfg(not(test))]
use crate::spin::SpinLock;
#[cfg(not(test))]
use crate::{virtio_blk, Serial};
#[cfg(not(test))]
use core::fmt::Write;

pub(crate) const SECTOR_SIZE: usize = 512;
const SUPER_LBA: u64 = 0;
const INODE_START_LBA: u64 = 1;
const INODE_SECTORS: usize = 4;
const BITMAP_LBA: u64 = 5;
const JOURNAL_HDR_LBA: u64 = 16;
const JOURNAL_DATA_LBA: u64 = 17;
const JOURNAL_MAX_ENTRIES: usize = 16;
const DATA_START_LBA: u64 = 48;

const SUPER_MAGIC: &[u8; 8] = b"QIANFS01";
const JOURNAL_MAGIC: &[u8; 8] = b"QFSJRNL1";
const INODE_COUNT: usize = 32;
const INODE_BYTES: usize = 64;
const MAX_NAME_LEN: usize = 32;
const MAX_DIRECT_BLOCKS: usize = 11;
const INDIRECT_POINTERS: usize = SECTOR_SIZE / 2;
const MAX_FILE_BLOCKS: usize = MAX_DIRECT_BLOCKS + INDIRECT_POINTERS;
pub(crate) const MAX_FILE_BYTES: usize = MAX_FILE_BLOCKS * SECTOR_SIZE;

const KIND_FREE: u8 = 0;
const KIND_FILE: u8 = 1;
const KIND_DIR: u8 = 2;

const ENOENT: i64 = -2;
const EIO: i64 = -5;
const EEXIST: i64 = -17;
const ENOTDIR: i64 = -20;
const EISDIR: i64 = -21;
const EINVAL: i64 = -22;
const ENOSPC: i64 = -28;
const ENOTEMPTY: i64 = -39;

pub(crate) trait BlockStore {
    fn capacity_sectors(&mut self) -> Result<u64, i64>;
    fn read_sector(&mut self, lba: u64, dst: &mut [u8; SECTOR_SIZE]) -> Result<(), i64>;
    fn write_sector(&mut self, lba: u64, src: &[u8; SECTOR_SIZE]) -> Result<(), i64>;
    fn flush(&mut self) -> Result<(), i64>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Inode {
    kind: u8,
    parent: u8,
    name_len: u8,
    size: u32,
    name: [u8; MAX_NAME_LEN],
    blocks: [u16; MAX_DIRECT_BLOCKS],
    indirect: u16,
}

impl Inode {
    const EMPTY: Self = Self {
        kind: KIND_FREE,
        parent: 0,
        name_len: 0,
        size: 0,
        name: [0; MAX_NAME_LEN],
        blocks: [0; MAX_DIRECT_BLOCKS],
        indirect: 0,
    };

    fn name_bytes(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len).min(MAX_NAME_LEN)]
    }

    fn encode(&self, out: &mut [u8; INODE_BYTES]) {
        out.fill(0);
        out[0] = self.kind;
        out[1] = self.parent;
        out[2] = self.name_len;
        out[4..8].copy_from_slice(&self.size.to_le_bytes());
        out[8..8 + MAX_NAME_LEN].copy_from_slice(&self.name);
        for (i, &blk) in self.blocks.iter().enumerate() {
            let off = 40 + i * 2;
            out[off..off + 2].copy_from_slice(&blk.to_le_bytes());
        }
        out[62..64].copy_from_slice(&self.indirect.to_le_bytes());
    }

    fn decode(raw: &[u8; INODE_BYTES]) -> Self {
        let mut name = [0u8; MAX_NAME_LEN];
        name.copy_from_slice(&raw[8..8 + MAX_NAME_LEN]);
        let mut blocks = [0u16; MAX_DIRECT_BLOCKS];
        for (i, dst) in blocks.iter_mut().enumerate() {
            let off = 40 + i * 2;
            *dst = u16::from_le_bytes([raw[off], raw[off + 1]]);
        }
        let indirect = u16::from_le_bytes([raw[62], raw[63]]);
        Self {
            kind: raw[0],
            parent: raw[1],
            name_len: raw[2].min(MAX_NAME_LEN as u8),
            size: u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
            name,
            blocks,
            indirect,
        }
    }
}

struct JournalTx {
    lbas: Vec<u32>,
    sectors: Vec<[u8; SECTOR_SIZE]>,
}

impl JournalTx {
    fn new() -> Self {
        Self {
            lbas: Vec::new(),
            sectors: Vec::new(),
        }
    }

    fn stage(&mut self, lba: u64, sector: [u8; SECTOR_SIZE]) -> Result<(), i64> {
        let lba32 = u32::try_from(lba).map_err(|_| EINVAL)?;
        if let Some(pos) = self.lbas.iter().position(|&existing| existing == lba32) {
            self.sectors[pos] = sector;
            return Ok(());
        }
        if self.lbas.len() >= JOURNAL_MAX_ENTRIES {
            return Err(ENOSPC);
        }
        self.lbas.push(lba32);
        self.sectors.push(sector);
        Ok(())
    }

    fn commit(&self, disk: &mut impl BlockStore, seq: u64) -> Result<(), i64> {
        if self.lbas.is_empty() {
            return Ok(());
        }
        // 1. Write all staged payload sectors into the journal area and flush.
        let mut payload_crc = u32::MAX;
        for (i, sector) in self.sectors.iter().enumerate() {
            disk.write_sector(JOURNAL_DATA_LBA + i as u64, sector)?;
            payload_crc = crc32_update(payload_crc, sector);
        }
        payload_crc = !payload_crc;
        disk.flush()?;

        // 2. Write CRC32-protected commit header and flush.
        let mut hdr = [0u8; SECTOR_SIZE];
        hdr[0..8].copy_from_slice(JOURNAL_MAGIC);
        hdr[8..16].copy_from_slice(&seq.to_le_bytes());
        hdr[16..20].copy_from_slice(&(self.lbas.len() as u32).to_le_bytes());
        hdr[20..24].copy_from_slice(&payload_crc.to_le_bytes());
        for (i, &lba) in self.lbas.iter().enumerate() {
            let off = 24 + i * 4;
            hdr[off..off + 4].copy_from_slice(&lba.to_le_bytes());
        }
        let header_crc = crc32(&hdr[0..24 + JOURNAL_MAX_ENTRIES * 4]);
        hdr[88..92].copy_from_slice(&header_crc.to_le_bytes());
        disk.write_sector(JOURNAL_HDR_LBA, &hdr)?;
        disk.flush()?;

        // 3. Checkpoint payload sectors to their home LBAs and flush.
        for (&lba, sector) in self.lbas.iter().zip(&self.sectors) {
            disk.write_sector(u64::from(lba), sector)?;
        }
        disk.flush()?;

        // 4. Clear commit header and flush.
        disk.write_sector(JOURNAL_HDR_LBA, &[0u8; SECTOR_SIZE])?;
        disk.flush()?;
        Ok(())
    }
}

pub(crate) struct QianFs {
    mounted: bool,
    total_sectors: u64,
    journal_seq: u64,
    inodes: [Inode; INODE_COUNT],
    bitmap: [u8; SECTOR_SIZE],
}

impl QianFs {
    pub(crate) const fn new() -> Self {
        Self {
            mounted: false,
            total_sectors: 0,
            journal_seq: 0,
            inodes: [Inode::EMPTY; INODE_COUNT],
            bitmap: [0u8; SECTOR_SIZE],
        }
    }

    pub(crate) fn mount(
        &mut self,
        disk: &mut impl BlockStore,
        format_if_empty: bool,
    ) -> Result<i64, i64> {
        let total = disk.capacity_sectors()?;
        if total < DATA_START_LBA + 16 {
            return Err(ENOSPC);
        }

        let recovery = recover_journal(disk, total)?;

        let mut sb = [0u8; SECTOR_SIZE];
        disk.read_sector(SUPER_LBA, &mut sb)?;

        if sb.iter().all(|&b| b == 0) {
            if !format_if_empty {
                return Err(EIO);
            }
            self.format(disk, total)?;
            return Ok(0);
        }

        if &sb[0..8] != SUPER_MAGIC {
            return Err(EIO);
        }
        let version = u32::from_le_bytes([sb[8], sb[9], sb[10], sb[11]]);
        let sb_total = u64::from_le_bytes(sb[16..24].try_into().unwrap());
        let sb_seq = u64::from_le_bytes(sb[24..32].try_into().unwrap());
        let stored_crc = u32::from_le_bytes([sb[32], sb[33], sb[34], sb[35]]);
        if version != 1 || sb_total > total || stored_crc != crc32(&sb[0..32]) {
            return Err(EIO);
        }

        for s in 0..INODE_SECTORS {
            let mut raw = [0u8; SECTOR_SIZE];
            disk.read_sector(INODE_START_LBA + s as u64, &mut raw)?;
            for (slot, chunk) in raw.as_chunks::<INODE_BYTES>().0.iter().enumerate() {
                self.inodes[s * 8 + slot] = Inode::decode(chunk);
            }
        }
        disk.read_sector(BITMAP_LBA, &mut self.bitmap)?;
        self.total_sectors = sb_total;
        self.journal_seq = sb_seq;
        self.mounted = true;
        Ok(recovery)
    }

    fn format(&mut self, disk: &mut impl BlockStore, total: u64) -> Result<(), i64> {
        self.inodes = [Inode::EMPTY; INODE_COUNT];
        self.bitmap = [0u8; SECTOR_SIZE];
        self.total_sectors = total;
        self.journal_seq = 1;

        let mut root = Inode::EMPTY;
        root.kind = KIND_DIR;
        root.parent = 0;
        root.name_len = 1;
        root.name[0] = b'/';
        self.inodes[0] = root;

        let mut tx = JournalTx::new();
        tx.stage(SUPER_LBA, self.encode_superblock())?;
        for s in 0..INODE_SECTORS {
            tx.stage(INODE_START_LBA + s as u64, self.encode_inode_sector(s))?;
        }
        tx.stage(BITMAP_LBA, self.bitmap)?;
        tx.commit(disk, self.journal_seq)?;
        self.mounted = true;
        #[cfg(not(test))]
        writeln!(Serial, "qfs: formatted sectors={total}").ok();
        Ok(())
    }

    fn encode_superblock(&self) -> [u8; SECTOR_SIZE] {
        let mut sb = [0u8; SECTOR_SIZE];
        sb[0..8].copy_from_slice(SUPER_MAGIC);
        sb[8..12].copy_from_slice(&1u32.to_le_bytes());
        sb[16..24].copy_from_slice(&self.total_sectors.to_le_bytes());
        sb[24..32].copy_from_slice(&self.journal_seq.to_le_bytes());
        let crc = crc32(&sb[0..32]);
        sb[32..36].copy_from_slice(&crc.to_le_bytes());
        sb
    }

    fn encode_inode_sector(&self, sector_idx: usize) -> [u8; SECTOR_SIZE] {
        let mut raw = [0u8; SECTOR_SIZE];
        for (slot, chunk) in raw.as_chunks_mut::<INODE_BYTES>().0.iter_mut().enumerate() {
            self.inodes[sector_idx * 8 + slot].encode(chunk);
        }
        raw
    }

    fn max_data_blocks(&self) -> usize {
        let avail = self.total_sectors.saturating_sub(DATA_START_LBA) as usize;
        avail.min(SECTOR_SIZE * 8)
    }

    fn alloc_block(&mut self) -> Result<u16, i64> {
        let limit = self.max_data_blocks();
        for idx in 0..limit {
            let byte = idx / 8;
            let bit = 1u8 << (idx % 8);
            if self.bitmap[byte] & bit == 0 {
                self.bitmap[byte] |= bit;
                return Ok((DATA_START_LBA as usize + idx) as u16);
            }
        }
        Err(ENOSPC)
    }

    fn free_block(&mut self, lba: u16) {
        let lba = u64::from(lba);
        if lba < DATA_START_LBA {
            return;
        }
        let idx = (lba - DATA_START_LBA) as usize;
        if idx < SECTOR_SIZE * 8 {
            self.bitmap[idx / 8] &= !(1u8 << (idx % 8));
        }
    }

    fn alloc_inode(&self) -> Result<usize, i64> {
        self.inodes
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(i, inode)| (inode.kind == KIND_FREE).then_some(i))
            .ok_or(ENOSPC)
    }

    fn find_child(&self, parent: usize, name: &[u8]) -> Option<usize> {
        self.inodes
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(i, inode)| {
                (inode.kind != KIND_FREE
                    && usize::from(inode.parent) == parent
                    && inode.name_bytes() == name)
                    .then_some(i)
            })
    }

    fn resolve_parent<'a>(&self, path: &'a str) -> Result<(usize, &'a [u8]), i64> {
        let trimmed = path.trim_start_matches('/').trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(EINVAL);
        }
        let mut parts = trimmed.split('/').peekable();
        let mut cur = 0usize;
        while let Some(part) = parts.next() {
            if part.is_empty() || part == "." || part == ".." || part.len() > MAX_NAME_LEN {
                return Err(EINVAL);
            }
            if parts.peek().is_none() {
                if self.inodes[cur].kind != KIND_DIR {
                    return Err(ENOTDIR);
                }
                return Ok((cur, part.as_bytes()));
            }
            let next = self.find_child(cur, part.as_bytes()).ok_or(ENOENT)?;
            if self.inodes[next].kind != KIND_DIR {
                return Err(ENOTDIR);
            }
            cur = next;
        }
        Err(EINVAL)
    }

    fn resolve(&self, path: &str) -> Result<usize, i64> {
        let trimmed = path.trim_start_matches('/').trim_end_matches('/');
        if trimmed.is_empty() {
            return Ok(0);
        }
        let (parent, name) = self.resolve_parent(path)?;
        self.find_child(parent, name).ok_or(ENOENT)
    }

    pub(crate) fn mkdir(&mut self, disk: &mut impl BlockStore, path: &str) -> Result<(), i64> {
        if !self.mounted {
            return Err(EIO);
        }
        let (parent, name) = self.resolve_parent(path)?;
        if self.find_child(parent, name).is_some() {
            return Err(EEXIST);
        }
        let idx = self.alloc_inode()?;
        let mut inode = Inode::EMPTY;
        inode.kind = KIND_DIR;
        inode.parent = parent as u8;
        inode.name_len = name.len() as u8;
        inode.name[..name.len()].copy_from_slice(name);

        let old_seq = self.journal_seq;
        self.inodes[idx] = inode;
        self.journal_seq += 1;

        let mut tx = JournalTx::new();
        tx.stage(SUPER_LBA, self.encode_superblock())?;
        tx.stage(
            INODE_START_LBA + (idx / 8) as u64,
            self.encode_inode_sector(idx / 8),
        )?;
        if let Err(err) = tx.commit(disk, self.journal_seq) {
            self.inodes[idx] = Inode::EMPTY;
            self.journal_seq = old_seq;
            return Err(err);
        }
        Ok(())
    }

    fn free_inode_blocks(&mut self, disk: &mut impl BlockStore, inode: &Inode) -> Result<(), i64> {
        for &old_blk in &inode.blocks {
            if old_blk != 0 {
                self.free_block(old_blk);
            }
        }
        if inode.indirect != 0 {
            let mut ind = [0u8; SECTOR_SIZE];
            disk.read_sector(u64::from(inode.indirect), &mut ind)?;
            for pair in ind.as_chunks::<2>().0 {
                let lba = u16::from_le_bytes(*pair);
                if lba != 0 {
                    self.free_block(lba);
                }
            }
            self.free_block(inode.indirect);
        }
        Ok(())
    }

    pub(crate) fn write_file(
        &mut self,
        disk: &mut impl BlockStore,
        path: &str,
        data: &[u8],
    ) -> Result<usize, i64> {
        if !self.mounted {
            return Err(EIO);
        }
        if data.len() > MAX_FILE_BYTES {
            return Err(ENOSPC);
        }
        let (parent, name) = self.resolve_parent(path)?;
        let (idx, existing) = match self.find_child(parent, name) {
            Some(i) => {
                if self.inodes[i].kind != KIND_FILE {
                    return Err(EISDIR);
                }
                (i, true)
            }
            None => (self.alloc_inode()?, false),
        };

        let old_inode = self.inodes[idx];
        let old_bitmap = self.bitmap;
        let old_seq = self.journal_seq;

        let needed = data.len().div_ceil(SECTOR_SIZE);
        let direct_count = needed.min(MAX_DIRECT_BLOCKS);
        let indirect_count = needed.saturating_sub(MAX_DIRECT_BLOCKS);

        let mut new_blocks = [0u16; MAX_DIRECT_BLOCKS];
        let mut indirect_lba = 0u16;
        let mut indirect_ptrs = Vec::with_capacity(indirect_count);

        // Allocate all new blocks first (copy-on-write) so old blocks remain intact on failure.
        for blk in new_blocks.iter_mut().take(direct_count) {
            match self.alloc_block() {
                Ok(lba) => *blk = lba,
                Err(err) => {
                    self.bitmap = old_bitmap;
                    return Err(err);
                }
            }
        }
        if indirect_count > 0 {
            match self.alloc_block() {
                Ok(lba) => indirect_lba = lba,
                Err(err) => {
                    self.bitmap = old_bitmap;
                    return Err(err);
                }
            }
            for _ in 0..indirect_count {
                match self.alloc_block() {
                    Ok(lba) => indirect_ptrs.push(lba),
                    Err(err) => {
                        self.bitmap = old_bitmap;
                        return Err(err);
                    }
                }
            }
        }

        // Release old blocks (including any previous single-indirect block) in updated bitmap.
        if existing {
            if let Err(err) = self.free_inode_blocks(disk, &old_inode) {
                self.bitmap = old_bitmap;
                return Err(err);
            }
        }

        let mut inode = Inode::EMPTY;
        inode.kind = KIND_FILE;
        inode.parent = parent as u8;
        inode.name_len = name.len() as u8;
        inode.name[..name.len()].copy_from_slice(name);
        inode.size = data.len() as u32;
        inode.blocks = new_blocks;
        inode.indirect = indirect_lba;
        self.inodes[idx] = inode;
        self.journal_seq += 1;

        let mut tx = JournalTx::new();
        if indirect_count == 0 {
            // Small file (<= 11 blocks): full data + metadata redo journal commit.
            for (i, &lba) in new_blocks.iter().take(direct_count).enumerate() {
                let mut sec = [0u8; SECTOR_SIZE];
                let start = i * SECTOR_SIZE;
                let end = (start + SECTOR_SIZE).min(data.len());
                sec[..end - start].copy_from_slice(&data[start..end]);
                tx.stage(u64::from(lba), sec)?;
            }
        } else {
            // Large file (> 11 blocks, single-indirect): ordered-data write to unreferenced
            // COW blocks + flush barrier before atomic metadata redo journal commit.
            let mut write_ordered = || -> Result<(), i64> {
                for (i, &lba) in new_blocks.iter().take(direct_count).enumerate() {
                    let mut sec = [0u8; SECTOR_SIZE];
                    let start = i * SECTOR_SIZE;
                    let end = (start + SECTOR_SIZE).min(data.len());
                    sec[..end - start].copy_from_slice(&data[start..end]);
                    disk.write_sector(u64::from(lba), &sec)?;
                }
                let mut ind_sec = [0u8; SECTOR_SIZE];
                for (j, &lba) in indirect_ptrs.iter().enumerate() {
                    ind_sec[j * 2..j * 2 + 2].copy_from_slice(&lba.to_le_bytes());
                    let mut sec = [0u8; SECTOR_SIZE];
                    let start = (MAX_DIRECT_BLOCKS + j) * SECTOR_SIZE;
                    let end = (start + SECTOR_SIZE).min(data.len());
                    sec[..end - start].copy_from_slice(&data[start..end]);
                    disk.write_sector(u64::from(lba), &sec)?;
                }
                disk.write_sector(u64::from(indirect_lba), &ind_sec)?;
                disk.flush()
            };
            if let Err(err) = write_ordered() {
                self.inodes[idx] = old_inode;
                self.bitmap = old_bitmap;
                self.journal_seq = old_seq;
                return Err(err);
            }
        }

        tx.stage(SUPER_LBA, self.encode_superblock())?;
        tx.stage(
            INODE_START_LBA + (idx / 8) as u64,
            self.encode_inode_sector(idx / 8),
        )?;
        tx.stage(BITMAP_LBA, self.bitmap)?;

        if let Err(err) = tx.commit(disk, self.journal_seq) {
            self.inodes[idx] = old_inode;
            self.bitmap = old_bitmap;
            self.journal_seq = old_seq;
            return Err(err);
        }
        Ok(data.len())
    }

    pub(crate) fn file_size(&self, path: &str) -> Result<usize, i64> {
        if !self.mounted {
            return Err(EIO);
        }
        let idx = self.resolve(path)?;
        let inode = &self.inodes[idx];
        if inode.kind != KIND_FILE {
            return Err(EISDIR);
        }
        Ok(inode.size as usize)
    }

    pub(crate) fn read_file(
        &self,
        disk: &mut impl BlockStore,
        path: &str,
        out: &mut [u8],
    ) -> Result<usize, i64> {
        if !self.mounted {
            return Err(EIO);
        }
        let idx = self.resolve(path)?;
        let inode = &self.inodes[idx];
        if inode.kind != KIND_FILE {
            return Err(EISDIR);
        }
        let total = (inode.size as usize).min(out.len());
        let mut copied = 0usize;
        let mut block_idx = 0usize;
        while copied < total && block_idx < MAX_DIRECT_BLOCKS {
            let lba = inode.blocks[block_idx];
            if lba == 0 {
                return Err(EIO);
            }
            let mut sec = [0u8; SECTOR_SIZE];
            disk.read_sector(u64::from(lba), &mut sec)?;
            let take = (total - copied).min(SECTOR_SIZE);
            out[copied..copied + take].copy_from_slice(&sec[..take]);
            copied += take;
            block_idx += 1;
        }
        if copied < total {
            if inode.indirect == 0 {
                return Err(EIO);
            }
            let mut ind = [0u8; SECTOR_SIZE];
            disk.read_sector(u64::from(inode.indirect), &mut ind)?;
            let mut ind_idx = 0usize;
            while copied < total && ind_idx < INDIRECT_POINTERS {
                let lba = u16::from_le_bytes([ind[ind_idx * 2], ind[ind_idx * 2 + 1]]);
                if lba == 0 {
                    return Err(EIO);
                }
                let mut sec = [0u8; SECTOR_SIZE];
                disk.read_sector(u64::from(lba), &mut sec)?;
                let take = (total - copied).min(SECTOR_SIZE);
                out[copied..copied + take].copy_from_slice(&sec[..take]);
                copied += take;
                ind_idx += 1;
            }
        }
        Ok(copied)
    }

    pub(crate) fn unlink(&mut self, disk: &mut impl BlockStore, path: &str) -> Result<(), i64> {
        if !self.mounted {
            return Err(EIO);
        }
        let idx = self.resolve(path)?;
        if idx == 0 {
            return Err(EINVAL);
        }
        if self.inodes[idx].kind == KIND_DIR
            && self
                .inodes
                .iter()
                .skip(1)
                .any(|child| child.kind != KIND_FREE && usize::from(child.parent) == idx)
        {
            return Err(ENOTEMPTY);
        }

        let old_inode = self.inodes[idx];
        let old_bitmap = self.bitmap;
        let old_seq = self.journal_seq;

        if let Err(err) = self.free_inode_blocks(disk, &old_inode) {
            self.bitmap = old_bitmap;
            return Err(err);
        }
        self.inodes[idx] = Inode::EMPTY;
        self.journal_seq += 1;

        let mut tx = JournalTx::new();
        tx.stage(SUPER_LBA, self.encode_superblock())?;
        tx.stage(
            INODE_START_LBA + (idx / 8) as u64,
            self.encode_inode_sector(idx / 8),
        )?;
        tx.stage(BITMAP_LBA, self.bitmap)?;
        if let Err(err) = tx.commit(disk, self.journal_seq) {
            self.inodes[idx] = old_inode;
            self.bitmap = old_bitmap;
            self.journal_seq = old_seq;
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn list_dir(&self, path: &str, out: &mut [u8]) -> Result<usize, i64> {
        if !self.mounted {
            return Err(EIO);
        }
        let idx = self.resolve(path)?;
        if self.inodes[idx].kind != KIND_DIR {
            return Err(ENOTDIR);
        }
        let mut pos = 0usize;
        for inode in self.inodes.iter().skip(1) {
            if inode.kind == KIND_FREE || usize::from(inode.parent) != idx {
                continue;
            }
            let name = inode.name_bytes();
            let suffix: &[u8] = if inode.kind == KIND_DIR {
                b"/\n"
            } else {
                b"\n"
            };
            let need = name.len() + suffix.len();
            if pos + need > out.len() {
                break;
            }
            out[pos..pos + name.len()].copy_from_slice(name);
            pos += name.len();
            out[pos..pos + suffix.len()].copy_from_slice(suffix);
            pos += suffix.len();
        }
        Ok(pos)
    }
}

fn recover_journal(disk: &mut impl BlockStore, total_sectors: u64) -> Result<i64, i64> {
    let mut hdr = [0u8; SECTOR_SIZE];
    disk.read_sector(JOURNAL_HDR_LBA, &mut hdr)?;
    if hdr.iter().all(|&b| b == 0) {
        return Ok(0);
    }

    let valid_hdr = &hdr[0..8] == JOURNAL_MAGIC
        && u32::from_le_bytes([hdr[88], hdr[89], hdr[90], hdr[91]])
            == crc32(&hdr[0..24 + JOURNAL_MAX_ENTRIES * 4]);
    let seq = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
    let count = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]) as usize;
    let expected_payload_crc = u32::from_le_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);

    if !valid_hdr || seq == 0 || count == 0 || count > JOURNAL_MAX_ENTRIES {
        disk.write_sector(JOURNAL_HDR_LBA, &[0u8; SECTOR_SIZE])?;
        disk.flush()?;
        #[cfg(not(test))]
        writeln!(Serial, "qfs: journal discarded reason=uncommitted").ok();
        return Ok(2);
    }

    let mut targets = [0u64; JOURNAL_MAX_ENTRIES];
    for (i, dst) in targets.iter_mut().take(count).enumerate() {
        let off = 24 + i * 4;
        let lba = u64::from(u32::from_le_bytes([
            hdr[off],
            hdr[off + 1],
            hdr[off + 2],
            hdr[off + 3],
        ]));
        if lba >= total_sectors {
            disk.write_sector(JOURNAL_HDR_LBA, &[0u8; SECTOR_SIZE])?;
            disk.flush()?;
            #[cfg(not(test))]
            writeln!(Serial, "qfs: journal discarded reason=invalid-lba").ok();
            return Ok(2);
        }
        *dst = lba;
    }

    let mut payloads = vec![[0u8; SECTOR_SIZE]; count];
    let mut actual_crc = u32::MAX;
    for (i, sec) in payloads.iter_mut().enumerate() {
        disk.read_sector(JOURNAL_DATA_LBA + i as u64, sec)?;
        actual_crc = crc32_update(actual_crc, sec);
    }
    actual_crc = !actual_crc;

    if actual_crc != expected_payload_crc {
        disk.write_sector(JOURNAL_HDR_LBA, &[0u8; SECTOR_SIZE])?;
        disk.flush()?;
        #[cfg(not(test))]
        writeln!(Serial, "qfs: journal discarded reason=payload-crc").ok();
        return Ok(2);
    }

    for (&lba, sec) in targets.iter().take(count).zip(&payloads) {
        disk.write_sector(lba, sec)?;
    }
    disk.flush()?;
    disk.write_sector(JOURNAL_HDR_LBA, &[0u8; SECTOR_SIZE])?;
    disk.flush()?;
    #[cfg(not(test))]
    writeln!(Serial, "qfs: journal replayed seq={seq} entries={count}").ok();
    Ok(1)
}

fn crc32(bytes: &[u8]) -> u32 {
    !crc32_update(u32::MAX, bytes)
}

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    crc
}

#[cfg(not(test))]
struct VirtioStore;

#[cfg(not(test))]
impl BlockStore for VirtioStore {
    fn capacity_sectors(&mut self) -> Result<u64, i64> {
        virtio_blk::capacity_sectors()
    }

    fn read_sector(&mut self, lba: u64, dst: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        virtio_blk::read_sectors(lba, dst)
    }

    fn write_sector(&mut self, lba: u64, src: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        virtio_blk::write_sectors(lba, src)
    }

    fn flush(&mut self) -> Result<(), i64> {
        virtio_blk::flush()
    }
}

/// Independent filesystem lock (decoupled from global RUNTIME lock for R15/R16).
#[cfg(not(test))]
static QFS_STATE: SpinLock<QianFs> = SpinLock::new(QianFs::new());

#[cfg(not(test))]
pub(crate) fn mount(format_if_empty: bool) -> Result<i64, i64> {
    let mut fs = QFS_STATE.lock();
    let mut store = VirtioStore;
    fs.mount(&mut store, format_if_empty)
}

#[cfg(not(test))]
pub(crate) fn mkdir(path: &str) -> Result<(), i64> {
    let mut fs = QFS_STATE.lock();
    let mut store = VirtioStore;
    fs.mkdir(&mut store, path)
}

#[cfg(not(test))]
pub(crate) fn write_file(path: &str, data: &[u8]) -> Result<usize, i64> {
    let mut fs = QFS_STATE.lock();
    let mut store = VirtioStore;
    fs.write_file(&mut store, path, data)
}

#[cfg(not(test))]
pub(crate) fn read_file(path: &str, out: &mut [u8]) -> Result<usize, i64> {
    let fs = QFS_STATE.lock();
    let mut store = VirtioStore;
    fs.read_file(&mut store, path, out)
}

#[cfg(not(test))]
pub(crate) fn read_file_vec(path: &str) -> Result<Vec<u8>, i64> {
    let fs = QFS_STATE.lock();
    let size = fs.file_size(path)?;
    let mut buf = vec![0u8; size];
    if size > 0 {
        let mut store = VirtioStore;
        let n = fs.read_file(&mut store, path, &mut buf)?;
        buf.truncate(n);
    }
    Ok(buf)
}

#[cfg(not(test))]
pub(crate) fn unlink(path: &str) -> Result<(), i64> {
    let mut fs = QFS_STATE.lock();
    let mut store = VirtioStore;
    fs.unlink(&mut store, path)
}

#[cfg(not(test))]
pub(crate) fn list_dir(path: &str, out: &mut [u8]) -> Result<usize, i64> {
    let fs = QFS_STATE.lock();
    fs.list_dir(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockDisk {
        sectors: Vec<[u8; SECTOR_SIZE]>,
        fail_after_writes: Option<usize>,
        writes: usize,
    }

    impl MockDisk {
        fn new(count: usize) -> Self {
            Self {
                sectors: vec![[0u8; SECTOR_SIZE]; count],
                fail_after_writes: None,
                writes: 0,
            }
        }
    }

    impl BlockStore for MockDisk {
        fn capacity_sectors(&mut self) -> Result<u64, i64> {
            Ok(self.sectors.len() as u64)
        }

        fn read_sector(&mut self, lba: u64, dst: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
            *dst = *self.sectors.get(lba as usize).ok_or(EINVAL)?;
            Ok(())
        }

        fn write_sector(&mut self, lba: u64, src: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
            if let Some(limit) = self.fail_after_writes {
                if self.writes >= limit {
                    return Err(EIO);
                }
            }
            self.writes += 1;
            *self.sectors.get_mut(lba as usize).ok_or(EINVAL)? = *src;
            Ok(())
        }

        fn flush(&mut self) -> Result<(), i64> {
            Ok(())
        }
    }

    #[test]
    fn formats_creates_nested_files_persists_and_unlinks() {
        let mut disk = MockDisk::new(256);
        let mut fs = QianFs::new();
        assert_eq!(fs.mount(&mut disk, true), Ok(0));
        assert_eq!(fs.mkdir(&mut disk, "/saves"), Ok(()));
        assert_eq!(
            fs.write_file(&mut disk, "/saves/hero.dat", b"QIAN-V1"),
            Ok(7)
        );
        assert_eq!(
            fs.write_file(&mut disk, "/saves/hero.dat", b"QIAN-V2-UPDATED"),
            Ok(15)
        );

        // Cold remount from the same disk image.
        let mut fs2 = QianFs::new();
        assert_eq!(fs2.mount(&mut disk, false), Ok(0));
        let mut buf = [0u8; 64];
        let n = fs2
            .read_file(&mut disk, "/saves/hero.dat", &mut buf)
            .unwrap();
        assert_eq!(&buf[..n], b"QIAN-V2-UPDATED");

        let list_len = fs2.list_dir("/saves", &mut buf).unwrap();
        assert_eq!(&buf[..list_len], b"hero.dat\n");

        // Non-empty directory unlink must fail with ENOTEMPTY.
        assert_eq!(fs2.unlink(&mut disk, "/saves"), Err(ENOTEMPTY));
        assert_eq!(fs2.unlink(&mut disk, "/saves/hero.dat"), Ok(()));
        assert_eq!(fs2.unlink(&mut disk, "/saves"), Ok(()));
        assert_eq!(
            fs2.read_file(&mut disk, "/saves/hero.dat", &mut buf),
            Err(ENOENT)
        );
    }

    #[test]
    fn replays_committed_journal_and_discards_torn_uncommitted_journal() {
        let mut disk = MockDisk::new(256);
        let mut fs = QianFs::new();
        assert_eq!(fs.mount(&mut disk, true), Ok(0));
        assert_eq!(fs.write_file(&mut disk, "/note.txt", b"OLD"), Ok(3));

        // Simulate crash RIGHT AFTER commit header write (before checkpointing home sectors):
        // write_file writes: 4 payload sectors (data+super+inode+bitmap) + 1 header = 5 writes.
        disk.writes = 0;
        disk.fail_after_writes = Some(5);
        assert_eq!(
            fs.write_file(&mut disk, "/note.txt", b"NEW-COMMITTED"),
            Err(EIO)
        );

        // Reboot & mount: must replay committed journal and expose "NEW-COMMITTED".
        disk.fail_after_writes = None;
        let mut recovered = QianFs::new();
        assert_eq!(recovered.mount(&mut disk, false), Ok(1));
        let mut buf = [0u8; 64];
        let n = recovered
            .read_file(&mut disk, "/note.txt", &mut buf)
            .unwrap();
        assert_eq!(&buf[..n], b"NEW-COMMITTED");

        // Now simulate torn journal header (corrupted CRC) before commit: must discard and preserve "NEW-COMMITTED".
        disk.sectors[JOURNAL_HDR_LBA as usize][0..8].copy_from_slice(JOURNAL_MAGIC);
        disk.sectors[JOURNAL_HDR_LBA as usize][8] = 99;
        let mut after_torn = QianFs::new();
        assert_eq!(after_torn.mount(&mut disk, false), Ok(2));
        let n = after_torn
            .read_file(&mut disk, "/note.txt", &mut buf)
            .unwrap();
        assert_eq!(&buf[..n], b"NEW-COMMITTED");
    }

    #[test]
    fn supports_large_single_indirect_files_with_ordered_journaling_and_cleanup() {
        let mut disk = MockDisk::new(256);
        let mut fs = QianFs::new();
        assert_eq!(fs.mount(&mut disk, true), Ok(0));

        // 10 KiB = 20 sectors (11 direct + 9 via single-indirect block + 1 indirect block = 21 blocks).
        let payload: Vec<u8> = (0..10_240).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        assert_eq!(
            fs.write_file(&mut disk, "/big.bin", &payload),
            Ok(payload.len())
        );

        let mut fs2 = QianFs::new();
        assert_eq!(fs2.mount(&mut disk, false), Ok(0));
        assert_eq!(fs2.file_size("/big.bin"), Ok(payload.len()));
        let mut read_back = vec![0u8; payload.len() + 64];
        let n = fs2
            .read_file(&mut disk, "/big.bin", &mut read_back)
            .unwrap();
        assert_eq!(n, payload.len());
        assert_eq!(&read_back[..n], payload.as_slice());

        // Verify crash right after ordered data+indirect write + metadata journal commit replays cleanly.
        let payload2: Vec<u8> = (0..8_192).map(|i| ((i * 13 + 3) & 0xff) as u8).collect();
        // Ordered writes: 16 data + 1 indirect = 17; journal payload (super+inode+bitmap) = 3; header = 1 -> 21 writes.
        disk.writes = 0;
        disk.fail_after_writes = Some(21);
        assert_eq!(fs2.write_file(&mut disk, "/big.bin", &payload2), Err(EIO));

        disk.fail_after_writes = None;
        let mut fs3 = QianFs::new();
        assert_eq!(fs3.mount(&mut disk, false), Ok(1));
        let mut read_back2 = vec![0u8; payload2.len()];
        let n2 = fs3
            .read_file(&mut disk, "/big.bin", &mut read_back2)
            .unwrap();
        assert_eq!(n2, payload2.len());
        assert_eq!(read_back2, payload2);

        // Unlink must free all direct, indirect-referenced, and indirect blocks (bitmap returns to all-zero).
        assert_eq!(fs3.unlink(&mut disk, "/big.bin"), Ok(()));
        assert!(fs3.bitmap.iter().all(|&b| b == 0));
    }
}
