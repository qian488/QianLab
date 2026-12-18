use alloc::alloc::{alloc, Layout};
use alloc::boxed::Box;
use core::arch::asm;
use core::fmt::Write;
use core::ptr::NonNull;

#[cfg(smp_scheduler_lab)]
use crate::memory::SwapReadFrame;
use crate::memory::{Memory, UserRoot};
use crate::{inb, interrupts, outb, Serial};

mod async_io;
mod dma;

pub(crate) use async_io::{irq_pending, on_irq, ReadMode};
use async_io::{ActiveRead, ReadBuffer};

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
const WRITE_SECTORS: u8 = 0x30;
const FLUSH_CACHE: u8 = 0xe7;
const BSY: u8 = 0x80;
const DF: u8 = 0x20;
const DRQ: u8 = 0x08;
const ERR: u8 = 0x01;
const STATUS_TIMEOUT_TICKS: u64 = 200; // Two seconds on the 100 Hz PIT.
const SECTOR_SIZE: usize = 512;
const MAX_REQUEST: usize = 8;
const EIO: i64 = -5;
const ENODEV: i64 = -19;
const EINVAL: i64 = -22;
const EBUSY: i64 = -16;
const EFAULT: i64 = -14;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Read {
    pub(crate) lba: u64,
    pub(crate) address: u64,
    pub(crate) sectors: u64,
}

#[derive(Default)]
pub(crate) struct Disk {
    capacity: Option<u32>,
    active: Option<ActiveRead>,
    read_data: Option<Box<ReadBuffer>>,
    #[cfg(smp_scheduler_lab)]
    swap_read_frame: Option<async_io::DirectSwapRead>,
    withheld: Option<u64>,
    #[cfg(smp_scheduler_lab)]
    service: Option<async_io::Service>,
    cache: Option<Box<SectorCache>>,
}

// Oldest to newest. The second slot is most recently used.
type SectorCache = [Option<CacheEntry>; 2];

struct CacheEntry {
    lba: u32,
    data: [u8; SECTOR_SIZE],
}

fn try_allocate_cache() -> Option<Box<SectorCache>> {
    let cache = NonNull::new(unsafe { alloc(Layout::new::<SectorCache>()) }.cast::<SectorCache>())?;
    // A cache miss can still return its sector when the kernel heap is full.
    unsafe {
        cache.as_ptr().write([None, None]);
        Some(Box::from_raw(cache.as_ptr()))
    }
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
        if self.busy() {
            return EBUSY;
        }
        let Read {
            lba,
            address,
            sectors,
        } = request;
        if !(1..=MAX_REQUEST as u64).contains(&sectors) {
            return EINVAL;
        }
        let count = match self.readable_count(lba, sectors) {
            Ok(count) => count,
            Err(error) => return error,
        };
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
                    log_sector(sector_lba, status, sector);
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
    fn capacity(&mut self, lba: u64) -> Result<u64, i64> {
        match self.capacity {
            Some(capacity) => Ok(u64::from(capacity)),
            None => match identify() {
                Ok(capacity) => {
                    self.capacity = Some(capacity);
                    writeln!(
                        Serial,
                        "ata: identify channel=secondary drive=master sectors={capacity}"
                    )
                    .ok();
                    Ok(u64::from(capacity))
                }
                Err(error) => {
                    error.log(lba);
                    Err(error.errno())
                }
            },
        }
    }

    fn readable_count(&mut self, lba: u64, sectors: u64) -> Result<usize, i64> {
        let capacity = self.capacity(lba)?;
        if lba >= capacity {
            writeln!(
                Serial,
                "ata: range lba={lba} sectors={sectors} capacity={capacity}"
            )
            .ok();
            return Err(EINVAL);
        }
        Ok(sectors.min(capacity - lba) as usize)
    }

    pub(crate) fn read_cached(
        &mut self,
        memory: &mut Memory,
        root: &UserRoot,
        pid: u64,
        request: Read,
    ) -> i64 {
        if self.busy() {
            return EBUSY;
        }
        if request.sectors != 1 {
            return EINVAL;
        }
        if let Err(error) = self.readable_count(request.lba, 1) {
            return error;
        }
        let lba = request.lba as u32;
        let hit = self.cache.as_ref().and_then(|cache| {
            cache
                .iter()
                .position(|entry| entry.as_ref().is_some_and(|entry| entry.lba == lba))
        });
        let mut sector = [0; SECTOR_SIZE];
        let data = if let Some(index) = hit {
            let cache = self.cache.as_mut().expect("cache with matching sector");
            cache.swap(index, 1);
            writeln!(Serial, "ata-cache: hit lba={lba}").ok();
            &cache[1].as_ref().expect("cache hit").data
        } else {
            writeln!(Serial, "ata-cache: miss lba={lba}").ok();
            if let Err(error) = self.read_block(request.lba, &mut sector) {
                return error;
            }
            if self.cache.is_none() {
                self.cache = try_allocate_cache();
            }
            if let Some(cache) = self.cache.as_mut() {
                if let Some(evicted) = cache[0].take() {
                    writeln!(Serial, "ata-cache: evict lba={}", evicted.lba).ok();
                }
                cache[0] = cache[1].replace(CacheEntry { lba, data: sector });
                &cache[1].as_ref().expect("cached sector").data
            } else {
                &sector
            }
        };
        match memory.copy_to_task(root, request.address, data, pid) {
            Ok(()) => SECTOR_SIZE as i64,
            Err(()) => EFAULT,
        }
    }

    pub(crate) fn write(&mut self, memory: &Memory, root: &UserRoot, request: Read) -> i64 {
        if request.sectors != 1 {
            return EINVAL;
        }
        let mut data = [0; SECTOR_SIZE];
        if memory
            .copy_from_task(root, request.address, &mut data)
            .is_err()
        {
            return EFAULT;
        }
        match self.write_block(request.lba, &data) {
            Ok(()) => SECTOR_SIZE as i64,
            Err(error) => error,
        }
    }

    pub(crate) fn read_block(&mut self, lba: u64, data: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        if self.busy() {
            return Err(EBUSY);
        }
        self.readable_count(lba, 1)?;
        let sector = lba as u32;
        let status = read_sector(sector, data).map_err(|error| {
            error.log(lba);
            error.errno()
        })?;
        log_sector(sector, status, data);
        Ok(())
    }

    pub(crate) fn write_block(&mut self, lba: u64, data: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        if self.busy() {
            return Err(EBUSY);
        }
        self.readable_count(lba, 1)?;
        let sector = lba as u32;
        if let Some(cache) = self.cache.as_mut() {
            for entry in cache.iter_mut() {
                if entry.as_ref().is_some_and(|entry| entry.lba == sector) {
                    *entry = None;
                }
            }
            if cache[1].is_none() {
                cache.swap(0, 1);
            }
        }
        let status = write_sector(sector, data).map_err(|error| {
            error.log(lba);
            error.errno()
        })?;
        writeln!(Serial, "ata: write lba={lba} status={status:#04x}").ok();
        Ok(())
    }

    pub(crate) fn flush(&mut self) -> i64 {
        if self.busy() {
            return EBUSY;
        }
        if let Err(error) = self.capacity(0) {
            return error;
        }
        let result = (|| {
            wait_status(false, false)?;
            outb(STATUS, FLUSH_CACHE);
            delay();
            wait_status(false, true)
        })();
        match result {
            Ok(status) => {
                writeln!(Serial, "ata: flush status={status:#04x}").ok();
                0
            }
            Err(error) => {
                writeln!(Serial, "ata: flush failed").ok();
                error.log(0);
                error.errno()
            }
        }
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

fn log_sector(lba: u32, status: u8, sector: &[u8; SECTOR_SIZE]) {
    let checksum: u32 = sector.iter().map(|byte| u32::from(*byte)).sum();
    writeln!(
        Serial,
        "ata: sector lba={lba} status={status:#04x} checksum={checksum}"
    )
    .ok();
}

fn select_sector(lba: u32, count: u8) -> Result<(), Failure> {
    let [low, mid, high, head] = lba.to_le_bytes();
    outb(DEVICE, MASTER | LBA | head);
    delay();
    wait_status(false, false)?;
    outb(SECTOR_COUNT, count);
    outb(LBA_LOW, low);
    outb(LBA_MID, mid);
    outb(LBA_HIGH, high);
    Ok(())
}

fn select_sector_ready(lba: u32, count: u8) -> Result<bool, Failure> {
    let [low, mid, high, head] = lba.to_le_bytes();
    outb(DEVICE, MASTER | LBA | head);
    delay();
    let status = inb(CONTROL);
    if matches!(status, 0 | 0xff) {
        return Err(Failure::NoDevice);
    }
    if status & BSY != 0 || status & DRQ != 0 {
        return Ok(false);
    }
    outb(SECTOR_COUNT, count);
    outb(LBA_LOW, low);
    outb(LBA_MID, mid);
    outb(LBA_HIGH, high);
    Ok(true)
}

fn read_sector(lba: u32, buffer: &mut [u8; SECTOR_SIZE]) -> Result<u8, Failure> {
    select_sector(lba, 1)?;
    outb(STATUS, READ_SECTORS);
    delay();
    wait_status(true, true)?;
    for bytes in buffer.as_chunks_mut::<2>().0 {
        *bytes = data_word().to_le_bytes();
    }
    delay();
    wait_status(false, true)
}

fn write_sector(lba: u32, buffer: &[u8; SECTOR_SIZE]) -> Result<u8, Failure> {
    select_sector(lba, 1)?;
    outb(STATUS, WRITE_SECTORS);
    delay();
    wait_status(true, true)?;
    for bytes in buffer.as_chunks::<2>().0 {
        let word = u16::from_le_bytes(*bytes);
        unsafe {
            asm!("out dx, ax", in("dx") DATA, in("ax") word, options(nomem, nostack, preserves_flags))
        };
    }
    delay();
    wait_status(false, true)
}

fn wait_status(drq: bool, check_error: bool) -> Result<u8, Failure> {
    let started = interrupts::ticks();
    #[cfg(smp_scheduler_lab)]
    let runs_on_ap = (core::arch::x86_64::__cpuid(1).ebx >> 24) != 0;
    loop {
        let tick = interrupts::ticks();
        let status = inb(CONTROL);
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
        if tick.wrapping_sub(started) >= STATUS_TIMEOUT_TICKS {
            return Err(Failure::Timeout(status));
        }
        // The PIT advances the timeout for either CPU, but it only interrupts
        // the BSP. A synchronous command running on the AP must poll.
        #[cfg(smp_scheduler_lab)]
        if runs_on_ap {
            core::hint::spin_loop();
            continue;
        }
        interrupts::idle_until_event(false, Some(tick));
    }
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
