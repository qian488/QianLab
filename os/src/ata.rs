use core::arch::asm;
use core::fmt::Write;

use crate::memory::{Memory, UserRoot};
use crate::{inb, outb, Serial};

const DATA: u16 = 0x170;
const ERROR: u16 = DATA + 1;
const SECTOR_COUNT: u16 = DATA + 2;
const LBA_LOW: u16 = DATA + 3;
const LBA_MID: u16 = DATA + 4;
const LBA_HIGH: u16 = DATA + 5;
const DEVICE: u16 = DATA + 6;
const STATUS: u16 = DATA + 7;
const CONTROL: u16 = 0x376;
const MASTER: u8 = 0xa0;
const LBA: u8 = 0x40;
const DISABLE_IRQ: u8 = 0x02;
const IDENTIFY: u8 = 0xec;
const READ_SECTORS: u8 = 0x20;
const BSY: u8 = 0x80;
const DF: u8 = 0x20;
const DRQ: u8 = 0x08;
const ERR: u8 = 0x01;
const POLL_LIMIT: usize = 1_000_000;
const SECTOR_SIZE: usize = 512;
const MAX_REQUEST: usize = 8;
const EIO: i64 = -5;
const ENODEV: i64 = -19;
const EINVAL: i64 = -22;
const EFAULT: i64 = -14;

pub(crate) struct Read {
    pub(crate) lba: u64,
    pub(crate) address: u64,
    pub(crate) sectors: u64,
}

#[derive(Default)]
pub(crate) struct Disk {
    capacity: Option<u32>,
}

#[derive(Debug)]
enum Failure {
    NoDevice,
    Unsupported,
    Timeout(u8),
    Device { status: u8, error: u8 },
}

impl Failure {
    fn errno(&self) -> i64 {
        match self {
            Self::NoDevice | Self::Unsupported => ENODEV,
            Self::Timeout(_) | Self::Device { .. } => EIO,
        }
    }

    fn log(&self, lba: u64) {
        match self {
            Self::NoDevice => writeln!(Serial, "ata: unavailable lba={lba}"),
            Self::Unsupported => writeln!(Serial, "ata: unsupported lba={lba}"),
            Self::Timeout(status) => {
                writeln!(Serial, "ata: timeout lba={lba} status={status:#04x}")
            }
            Self::Device { status, error } => {
                writeln!(
                    Serial,
                    "ata: error lba={lba} status={status:#04x} error={error:#04x}"
                )
            }
        }
        .ok();
    }
}

impl Disk {
    pub(crate) fn read(
        &mut self,
        memory: &mut Memory,
        root: &UserRoot,
        pid: u64,
        request: Read,
    ) -> i64 {
        let Read {
            lba,
            address,
            sectors,
        } = request;
        if !(1..=MAX_REQUEST as u64).contains(&sectors) {
            return EINVAL;
        }
        let capacity = match self.capacity {
            Some(capacity) => u64::from(capacity),
            None => match identify() {
                Ok(capacity) => {
                    self.capacity = Some(capacity);
                    writeln!(
                        Serial,
                        "ata: identify channel=secondary drive=master sectors={capacity}"
                    )
                    .ok();
                    u64::from(capacity)
                }
                Err(error) => {
                    error.log(lba);
                    return error.errno();
                }
            },
        };
        if lba >= capacity {
            writeln!(
                Serial,
                "ata: range lba={lba} sectors={sectors} capacity={capacity}"
            )
            .ok();
            return EINVAL;
        }
        let count = sectors.min(capacity - lba) as usize;
        let mut buffer = [0; MAX_REQUEST * SECTOR_SIZE];
        let bytes = &mut buffer[..count * SECTOR_SIZE];
        for (index, sector) in bytes
            .as_chunks_mut::<SECTOR_SIZE>()
            .0
            .iter_mut()
            .enumerate()
        {
            let sector_lba = (lba + index as u64) as u32;
            match read_sector(sector_lba, sector) {
                Ok(status) => {
                    let checksum: u32 = sector.iter().map(|byte| u32::from(*byte)).sum();
                    writeln!(
                        Serial,
                        "ata: sector lba={sector_lba} status={status:#04x} checksum={checksum}"
                    )
                    .ok();
                }
                Err(error) => {
                    error.log(u64::from(sector_lba));
                    return error.errno();
                }
            }
        }
        if memory.copy_to_task(root, address, bytes, pid).is_err() {
            writeln!(
                Serial,
                "ata: copyout lba={lba} sectors={count} result={EFAULT}"
            )
            .ok();
            return EFAULT;
        }
        let result = bytes.len();
        writeln!(
            Serial,
            "ata: read lba={lba} requested={sectors} result={result}"
        )
        .ok();
        result as i64
    }
}

fn identify() -> Result<u32, Failure> {
    outb(CONTROL, DISABLE_IRQ);
    outb(DEVICE, MASTER);
    delay();
    wait_status(false, false)?;
    for port in SECTOR_COUNT..=LBA_HIGH {
        outb(port, 0);
    }
    outb(STATUS, IDENTIFY);
    delay();
    if let Err(error) = wait_status(true, true) {
        let signature = (inb(LBA_MID), inb(LBA_HIGH));
        if matches!(signature, (0x14, 0xeb) | (0x69, 0x96)) {
            return Err(Failure::Unsupported);
        }
        return Err(error);
    }
    let mut words = [0; SECTOR_SIZE / 2];
    for word in &mut words {
        *word = data_word();
    }
    delay();
    wait_status(false, true)?;
    let capacity = u32::from(words[60]) | (u32::from(words[61]) << 16);
    if words[49] & (1 << 9) == 0 || !(1..=1 << 28).contains(&capacity) {
        return Err(Failure::Unsupported);
    }
    Ok(capacity)
}

fn read_sector(lba: u32, buffer: &mut [u8; SECTOR_SIZE]) -> Result<u8, Failure> {
    let [low, mid, high, head] = lba.to_le_bytes();
    outb(DEVICE, MASTER | LBA | head);
    delay();
    wait_status(false, false)?;
    outb(SECTOR_COUNT, 1);
    outb(LBA_LOW, low);
    outb(LBA_MID, mid);
    outb(LBA_HIGH, high);
    outb(STATUS, READ_SECTORS);
    delay();
    wait_status(true, true)?;
    for bytes in buffer.as_chunks_mut::<2>().0 {
        *bytes = data_word().to_le_bytes();
    }
    delay();
    wait_status(false, true)
}

fn wait_status(drq: bool, check_error: bool) -> Result<u8, Failure> {
    let mut status = 0;
    for _ in 0..POLL_LIMIT {
        status = inb(CONTROL);
        if matches!(status, 0 | 0xff) {
            return Err(Failure::NoDevice);
        }
        if status & BSY == 0 {
            if check_error && status & (ERR | DF) != 0 {
                return Err(Failure::Device {
                    status,
                    error: inb(ERROR),
                });
            }
            if (status & DRQ != 0) == drq {
                return Ok(inb(STATUS));
            }
        }
        core::hint::spin_loop();
    }
    Err(Failure::Timeout(status))
}

fn delay() {
    // Four alternate status reads allow the selected device to settle.
    for _ in 0..4 {
        inb(CONTROL);
    }
}

fn data_word() -> u16 {
    let word;
    unsafe {
        asm!("in ax, dx", in("dx") DATA, out("ax") word, options(nomem, nostack, preserves_flags))
    };
    word
}
