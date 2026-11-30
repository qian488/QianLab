use core::fmt::Write;

use crate::ata::Disk;
use crate::memory::{Memory, UserRoot};
use crate::Serial;

const SECTOR: usize = 512;
const HOME: [u64; 2] = [16, 17];
const LOG: [u64; 2] = [24, 25];
const COMMIT: u64 = 26;
const MAGIC: &[u8; 8] = b"QIANREDO";
const EIO: i64 = -5;
const EFAULT: i64 = -14;
const EINVAL: i64 = -22;

pub(crate) fn commit(disk: &mut Disk, memory: &Memory, root: &UserRoot, address: u64) -> i64 {
    let mut bytes = [0; 2 * SECTOR];
    if memory.copy_from_task(root, address, &mut bytes).is_err() {
        return EFAULT;
    }
    let (sectors, _) = bytes.as_chunks::<SECTOR>();
    let generation = sequence(&sectors[0]);
    if generation == 0 || sequence(&sectors[1]) != generation {
        return EINVAL;
    }
    let result = (|| {
        replay(disk)?;
        for (lba, data) in LOG.into_iter().zip(sectors) {
            disk.write_block(lba, data)?;
        }
        flush(disk)?;
        writeln!(Serial, "ata-redo: payload durable generation={generation}").ok();

        let mut header = [0; SECTOR];
        header[..8].copy_from_slice(MAGIC);
        header[8..16].copy_from_slice(&generation.to_le_bytes());
        header[16..20].copy_from_slice(&crc32(&sectors[0]).to_le_bytes());
        header[20..24].copy_from_slice(&crc32(&sectors[1]).to_le_bytes());
        let header_crc = crc32(&header[..24]);
        header[24..28].copy_from_slice(&header_crc.to_le_bytes());
        disk.write_block(COMMIT, &header)?;
        flush(disk)?;
        writeln!(Serial, "ata-redo: commit durable generation={generation}").ok();

        replay(disk)?;
        Ok(0)
    })();
    result.unwrap_or_else(|error| error)
}

pub(crate) fn recover(disk: &mut Disk) -> i64 {
    replay(disk).map_or_else(|error| error, i64::from)
}

fn replay(disk: &mut Disk) -> Result<bool, i64> {
    let mut header = [0; SECTOR];
    disk.read_block(COMMIT, &mut header)?;
    if header == [0; SECTOR] {
        writeln!(Serial, "ata-redo: empty").ok();
        return Ok(false);
    }
    let generation = u64::from_le_bytes(header[8..16].try_into().unwrap());
    if &header[..8] != MAGIC || generation == 0 || field(&header, 24) != crc32(&header[..24]) {
        writeln!(Serial, "ata-redo: invalid header").ok();
        return Err(EIO);
    }

    let mut data = [[0; SECTOR]; 2];
    for (lba, sector) in LOG.into_iter().zip(&mut data) {
        disk.read_block(lba, sector)?;
    }
    for (index, sector) in data.iter().enumerate() {
        if sequence(sector) != generation || crc32(sector) != field(&header, 16 + index * 4) {
            writeln!(Serial, "ata-redo: invalid payload index={index}").ok();
            return Err(EIO);
        }
    }
    for (lba, sector) in HOME.into_iter().zip(&data) {
        disk.write_block(lba, sector)?;
    }
    flush(disk)?;
    disk.write_block(COMMIT, &[0; SECTOR])?;
    flush(disk)?;
    writeln!(Serial, "ata-redo: replayed generation={generation}").ok();
    Ok(true)
}

fn flush(disk: &mut Disk) -> Result<(), i64> {
    match disk.flush() {
        0 => Ok(()),
        error => Err(error),
    }
}

fn field(header: &[u8; SECTOR], offset: usize) -> u32 {
    u32::from_le_bytes(header[offset..offset + 4].try_into().unwrap())
}

fn sequence(sector: &[u8; SECTOR]) -> u64 {
    u64::from_le_bytes(sector[..8].try_into().unwrap())
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}
