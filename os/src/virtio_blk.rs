use alloc::alloc::{alloc_zeroed, dealloc};
use core::alloc::Layout;
use core::arch::asm;
use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile, NonNull};
use core::sync::atomic::{compiler_fence, AtomicBool, AtomicU16, AtomicU64, Ordering};

use crate::spin::SpinLock;
use crate::{inb, interrupts, outb, Serial};

const PCI_ADDRESS: u16 = 0xcf8;
const PCI_VALUE: u16 = 0xcfc;
const VIRTIO_VENDOR: u16 = 0x1af4;
const VIRTIO_BLK_LEGACY: u16 = 0x1001;

const REG_DEVICE_FEATURES: u16 = 0x00;
const REG_GUEST_FEATURES: u16 = 0x04;
const REG_QUEUE_ADDRESS: u16 = 0x08;
const REG_QUEUE_SIZE: u16 = 0x0c;
const REG_QUEUE_SELECT: u16 = 0x0e;
const REG_QUEUE_NOTIFY: u16 = 0x10;
const REG_DEVICE_STATUS: u16 = 0x12;
const REG_ISR_STATUS: u16 = 0x13;
const REG_CONFIG_CAPACITY: u16 = 0x14;

const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;

const FEATURE_FLUSH: u32 = 1 << 9;

const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;

const REQ_T_IN: u32 = 0;
const REQ_T_OUT: u32 = 1;
const REQ_T_FLUSH: u32 = 4;

const VIRTIO_BLK_S_OK: u8 = 0;
const TIMEOUT_TICKS: u64 = 300;
pub(crate) const SECTOR_SIZE: usize = 512;
pub(crate) const MAX_SECTORS: usize = 8;

const EIO: i64 = -5;
const ENOMEM: i64 = -12;
const ENODEV: i64 = -19;
const EINVAL: i64 = -22;

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtqDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtqUsedElem {
    id: u32,
    len: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BlkReqHeader {
    req_type: u32,
    reserved: u32,
    sector: u64,
}

#[repr(C, align(4096))]
struct DmaBounce {
    header: BlkReqHeader,
    status: u8,
    _pad: [u8; 4096 - 17],
    data: [u8; MAX_SECTORS * SECTOR_SIZE],
}

struct VirtioBlk {
    io_base: u16,
    capacity: u64,
    supports_flush: bool,
    queue_size: usize,
    queue_mem: NonNull<u8>,
    queue_layout: Layout,
    avail_offset: usize,
    used_offset: usize,
    avail_idx: u16,
    last_used_idx: u16,
    bounce: NonNull<DmaBounce>,
}

// Serialized by the dedicated VBLK_DEVICE spinlock (independent of RUNTIME).
unsafe impl Send for VirtioBlk {}

static VBLK_DEVICE: SpinLock<Option<VirtioBlk>> = SpinLock::new(None);
static VBLK_IO_BASE: AtomicU16 = AtomicU16::new(0);
static VBLK_IRQ_PENDING: AtomicBool = AtomicBool::new(false);
static VBLK_IRQ_COUNT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn on_irq() {
    let io_base = VBLK_IO_BASE.load(Ordering::Acquire);
    if io_base != 0 && inb(io_base + REG_ISR_STATUS) != 0 {
        VBLK_IRQ_PENDING.store(true, Ordering::Release);
        VBLK_IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

#[allow(dead_code)]
pub(crate) fn irq_count() -> u64 {
    VBLK_IRQ_COUNT.load(Ordering::Relaxed)
}

impl Drop for VirtioBlk {
    fn drop(&mut self) {
        outb(self.io_base + REG_DEVICE_STATUS, 0);
        unsafe {
            dealloc(self.queue_mem.as_ptr(), self.queue_layout);
            dealloc(self.bounce.as_ptr().cast(), Layout::new::<DmaBounce>());
        }
    }
}

impl VirtioBlk {
    fn probe() -> Result<Self, i64> {
        for slot in 0..32u32 {
            for function in 0..8u32 {
                let device = 0x8000_0000 | (slot << 11) | (function << 8);
                let id = pci_read32(device, 0);
                let vendor = (id & 0xffff) as u16;
                let dev_id = (id >> 16) as u16;
                if vendor != VIRTIO_VENDOR || dev_id != VIRTIO_BLK_LEGACY {
                    continue;
                }
                let bar0 = pci_read32(device, 0x10);
                if bar0 & 1 == 0 {
                    continue;
                }
                let io_base = (bar0 & !0x3) as u16;
                if io_base == 0 {
                    continue;
                }
                // Enable PCI I/O space and bus mastering.
                pci_write16(device, 4, (pci_read32(device, 4) as u16) | 0x5);

                // Legacy VirtIO initialization sequence.
                outb(io_base + REG_DEVICE_STATUS, 0);
                outb(
                    io_base + REG_DEVICE_STATUS,
                    STATUS_ACKNOWLEDGE | STATUS_DRIVER,
                );
                let device_features = inl(io_base + REG_DEVICE_FEATURES);
                let guest_features = device_features & FEATURE_FLUSH;
                outl(io_base + REG_GUEST_FEATURES, guest_features);

                outw(io_base + REG_QUEUE_SELECT, 0);
                let queue_size = usize::from(inw(io_base + REG_QUEUE_SIZE));
                if !(8..=256).contains(&queue_size) || !queue_size.is_power_of_two() {
                    outb(io_base + REG_DEVICE_STATUS, 0);
                    return Err(EIO);
                }

                let desc_bytes = queue_size * 16;
                let avail_offset = desc_bytes;
                let avail_bytes = 6 + queue_size * 2;
                let used_offset = (avail_offset + avail_bytes).next_multiple_of(4096);
                let used_bytes = 6 + queue_size * 8;
                let total_bytes = (used_offset + used_bytes).next_multiple_of(4096);
                let queue_layout = Layout::from_size_align(total_bytes, 4096).map_err(|_| EIO)?;
                let queue_mem =
                    NonNull::new(unsafe { alloc_zeroed(queue_layout) }).ok_or(ENOMEM)?;
                let bounce_raw = unsafe { alloc_zeroed(Layout::new::<DmaBounce>()) };
                let Some(bounce) = NonNull::new(bounce_raw.cast::<DmaBounce>()) else {
                    unsafe { dealloc(queue_mem.as_ptr(), queue_layout) };
                    return Err(ENOMEM);
                };

                let pfn = (queue_mem.as_ptr() as usize) >> 12;
                outl(io_base + REG_QUEUE_ADDRESS, pfn as u32);
                outb(
                    io_base + REG_DEVICE_STATUS,
                    STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK,
                );
                let irq_line = (pci_read32(device, 0x3c) & 0xff) as u8;
                VBLK_IO_BASE.store(io_base, Ordering::Release);
                if (9..=11).contains(&irq_line) {
                    interrupts::unmask_irq(irq_line);
                }

                let cap_lo = u64::from(inl(io_base + REG_CONFIG_CAPACITY));
                let cap_hi = u64::from(inl(io_base + REG_CONFIG_CAPACITY + 4));
                let capacity = cap_lo | (cap_hi << 32);
                let supports_flush = guest_features & FEATURE_FLUSH != 0;

                writeln!(
                    Serial,
                    "virtio-blk: pci slot={slot} fn={function} io={io_base:#06x} qsz={queue_size} sectors={capacity} flush={}",
                    u8::from(supports_flush)
                )
                .ok();

                return Ok(Self {
                    io_base,
                    capacity,
                    supports_flush,
                    queue_size,
                    queue_mem,
                    queue_layout,
                    avail_offset,
                    used_offset,
                    avail_idx: 0,
                    last_used_idx: 0,
                    bounce,
                });
            }
        }
        Err(ENODEV)
    }

    fn desc_ptr(&self, index: usize) -> *mut VirtqDesc {
        unsafe { self.queue_mem.as_ptr().cast::<VirtqDesc>().add(index) }
    }

    fn avail_ring_ptr(&self, slot: usize) -> *mut u16 {
        unsafe {
            self.queue_mem
                .as_ptr()
                .add(self.avail_offset + 4)
                .cast::<u16>()
                .add(slot)
        }
    }

    fn avail_idx_ptr(&self) -> *mut u16 {
        unsafe {
            self.queue_mem
                .as_ptr()
                .add(self.avail_offset + 2)
                .cast::<u16>()
        }
    }

    fn used_idx_ptr(&self) -> *const u16 {
        unsafe {
            self.queue_mem
                .as_ptr()
                .add(self.used_offset + 2)
                .cast::<u16>()
        }
    }

    fn used_elem_ptr(&self, slot: usize) -> *const VirtqUsedElem {
        unsafe {
            self.queue_mem
                .as_ptr()
                .add(self.used_offset + 4)
                .cast::<VirtqUsedElem>()
                .add(slot)
        }
    }

    fn submit(&mut self, req_type: u32, sector: u64, byte_len: usize) -> Result<(), i64> {
        let bounce = self.bounce.as_ptr();
        unsafe {
            write_volatile(
                &raw mut (*bounce).header,
                BlkReqHeader {
                    req_type,
                    reserved: 0,
                    sector,
                },
            );
            write_volatile(&raw mut (*bounce).status, 0xff);

            let header_phys = (&raw const (*bounce).header) as u64;
            let status_phys = (&raw const (*bounce).status) as u64;
            let data_phys = (&raw const (*bounce).data) as u64;

            if req_type == REQ_T_FLUSH {
                write_volatile(
                    self.desc_ptr(0),
                    VirtqDesc {
                        addr: header_phys,
                        len: 16,
                        flags: DESC_F_NEXT,
                        next: 1,
                    },
                );
                write_volatile(
                    self.desc_ptr(1),
                    VirtqDesc {
                        addr: status_phys,
                        len: 1,
                        flags: DESC_F_WRITE,
                        next: 0,
                    },
                );
            } else {
                let data_flags = if req_type == REQ_T_IN {
                    DESC_F_NEXT | DESC_F_WRITE
                } else {
                    DESC_F_NEXT
                };
                write_volatile(
                    self.desc_ptr(0),
                    VirtqDesc {
                        addr: header_phys,
                        len: 16,
                        flags: DESC_F_NEXT,
                        next: 1,
                    },
                );
                write_volatile(
                    self.desc_ptr(1),
                    VirtqDesc {
                        addr: data_phys,
                        len: byte_len as u32,
                        flags: data_flags,
                        next: 2,
                    },
                );
                write_volatile(
                    self.desc_ptr(2),
                    VirtqDesc {
                        addr: status_phys,
                        len: 1,
                        flags: DESC_F_WRITE,
                        next: 0,
                    },
                );
            }

            let ring_slot = usize::from(self.avail_idx) % self.queue_size;
            write_volatile(self.avail_ring_ptr(ring_slot), 0);
            compiler_fence(Ordering::Release);
            self.avail_idx = self.avail_idx.wrapping_add(1);
            write_volatile(self.avail_idx_ptr(), self.avail_idx);
            compiler_fence(Ordering::SeqCst);
        }

        outw(self.io_base + REG_QUEUE_NOTIFY, 0);

        let deadline = interrupts::ticks().saturating_add(TIMEOUT_TICKS);
        loop {
            compiler_fence(Ordering::Acquire);
            let used_idx = unsafe { read_volatile(self.used_idx_ptr()) };
            if used_idx != self.last_used_idx {
                let used_slot = usize::from(self.last_used_idx) % self.queue_size;
                let _elem = unsafe { read_volatile(self.used_elem_ptr(used_slot)) };
                self.last_used_idx = self.last_used_idx.wrapping_add(1);
                let _ = inb(self.io_base + REG_ISR_STATUS);
                let status = unsafe { read_volatile(&raw const (*bounce).status) };
                return if status == VIRTIO_BLK_S_OK {
                    Ok(())
                } else {
                    Err(EIO)
                };
            }
            if interrupts::ticks() >= deadline {
                writeln!(
                    Serial,
                    "virtio-blk: timeout sector={sector} type={req_type}"
                )
                .ok();
                return Err(EIO);
            }
            core::hint::spin_loop();
        }
    }

    fn read_chunk(&mut self, lba: u64, dst: &mut [u8]) -> Result<(), i64> {
        let sectors = dst.len() / SECTOR_SIZE;
        if sectors == 0
            || sectors > MAX_SECTORS
            || !dst.len().is_multiple_of(SECTOR_SIZE)
            || lba
                .checked_add(sectors as u64)
                .is_none_or(|end| end > self.capacity)
        {
            return Err(EINVAL);
        }
        self.submit(REQ_T_IN, lba, dst.len())?;
        compiler_fence(Ordering::Acquire);
        unsafe {
            let data_ptr = (&raw const (*self.bounce.as_ptr()).data).cast::<u8>();
            core::ptr::copy_nonoverlapping(data_ptr, dst.as_mut_ptr(), dst.len());
        }
        Ok(())
    }

    fn write_chunk(&mut self, lba: u64, src: &[u8]) -> Result<(), i64> {
        let sectors = src.len() / SECTOR_SIZE;
        if sectors == 0
            || sectors > MAX_SECTORS
            || !src.len().is_multiple_of(SECTOR_SIZE)
            || lba
                .checked_add(sectors as u64)
                .is_none_or(|end| end > self.capacity)
        {
            return Err(EINVAL);
        }
        unsafe {
            let data_ptr = (&raw mut (*self.bounce.as_ptr()).data).cast::<u8>();
            core::ptr::copy_nonoverlapping(src.as_ptr(), data_ptr, src.len());
        }
        compiler_fence(Ordering::Release);
        self.submit(REQ_T_OUT, lba, src.len())
    }

    fn flush_device(&mut self) -> Result<(), i64> {
        if !self.supports_flush {
            return Ok(());
        }
        self.submit(REQ_T_FLUSH, 0, 0)
    }
}

fn with_device<T>(f: impl FnOnce(&mut VirtioBlk) -> Result<T, i64>) -> Result<T, i64> {
    let mut guard = VBLK_DEVICE.lock();
    if guard.is_none() {
        *guard = Some(VirtioBlk::probe()?);
    }
    f(guard.as_mut().expect("probed virtio-blk"))
}

pub(crate) fn capacity_sectors() -> Result<u64, i64> {
    with_device(|dev| Ok(dev.capacity))
}

pub(crate) fn read_sectors(lba: u64, dst: &mut [u8]) -> Result<(), i64> {
    if dst.is_empty() || !dst.len().is_multiple_of(SECTOR_SIZE) {
        return Err(EINVAL);
    }
    with_device(|dev| {
        let mut offset = 0usize;
        let mut cur_lba = lba;
        while offset < dst.len() {
            let chunk = (dst.len() - offset).min(MAX_SECTORS * SECTOR_SIZE);
            dev.read_chunk(cur_lba, &mut dst[offset..offset + chunk])?;
            offset += chunk;
            cur_lba += (chunk / SECTOR_SIZE) as u64;
        }
        Ok(())
    })
}

pub(crate) fn write_sectors(lba: u64, src: &[u8]) -> Result<(), i64> {
    if src.is_empty() || !src.len().is_multiple_of(SECTOR_SIZE) {
        return Err(EINVAL);
    }
    with_device(|dev| {
        let mut offset = 0usize;
        let mut cur_lba = lba;
        while offset < src.len() {
            let chunk = (src.len() - offset).min(MAX_SECTORS * SECTOR_SIZE);
            dev.write_chunk(cur_lba, &src[offset..offset + chunk])?;
            offset += chunk;
            cur_lba += (chunk / SECTOR_SIZE) as u64;
        }
        Ok(())
    })
}

pub(crate) fn flush() -> Result<(), i64> {
    with_device(VirtioBlk::flush_device)
}

fn pci_read32(device: u32, offset: u32) -> u32 {
    outl(PCI_ADDRESS, device | (offset & 0xfc));
    inl(PCI_VALUE)
}

fn pci_write16(device: u32, offset: u32, value: u16) {
    outl(PCI_ADDRESS, device | (offset & 0xfc));
    outw(PCI_VALUE, value);
}

fn inw(port: u16) -> u16 {
    let value: u16;
    unsafe { asm!("in ax, dx", in("dx") port, out("ax") value, options(nomem, nostack)) };
    value
}

fn outw(port: u16, value: u16) {
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack)) };
}

fn inl(port: u16) -> u32 {
    let value: u32;
    unsafe { asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack)) };
    value
}

fn outl(port: u16, value: u32) {
    unsafe { asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack)) };
}
