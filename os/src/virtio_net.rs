//! Legacy PCI VirtIO-Net (`0x1af4:0x1000`) dual split-virtqueue DMA driver.
//!
//! Protected by an independent `VNET_DEVICE` spinlock (decoupled from global `RUNTIME`).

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
const VIRTIO_NET_LEGACY: u16 = 0x1000;

const REG_DEVICE_FEATURES: u16 = 0x00;
const REG_GUEST_FEATURES: u16 = 0x04;
const REG_QUEUE_ADDRESS: u16 = 0x08;
const REG_QUEUE_SIZE: u16 = 0x0c;
const REG_QUEUE_SELECT: u16 = 0x0e;
const REG_QUEUE_NOTIFY: u16 = 0x10;
const REG_DEVICE_STATUS: u16 = 0x12;
const REG_ISR_STATUS: u16 = 0x13;
const REG_CONFIG_MAC: u16 = 0x14;

const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;

const VIRTIO_NET_F_MAC: u32 = 1 << 5;
const DESC_F_WRITE: u16 = 2;

const RX_QUEUE: u16 = 0;
const TX_QUEUE: u16 = 1;
const RX_BUFS: usize = 8;
const NET_HDR_LEN: usize = 10;
pub(crate) const MAX_FRAME_LEN: usize = 1518;
const SLOT_BYTES: usize = 2048;
const TX_TIMEOUT_TICKS: u64 = 200;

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

#[repr(C, align(4096))]
struct NetDmaArena {
    rx: [[u8; SLOT_BYTES]; RX_BUFS],
    tx: [u8; SLOT_BYTES],
}

struct VirtQueue {
    index: u16,
    size: usize,
    mem: NonNull<u8>,
    layout: Layout,
    avail_offset: usize,
    used_offset: usize,
    avail_idx: u16,
    last_used_idx: u16,
}

impl VirtQueue {
    fn init(io_base: u16, index: u16) -> Result<Self, i64> {
        outw(io_base + REG_QUEUE_SELECT, index);
        let size = usize::from(inw(io_base + REG_QUEUE_SIZE));
        if !(8..=256).contains(&size) || !size.is_power_of_two() {
            return Err(EIO);
        }
        let desc_bytes = size * 16;
        let avail_offset = desc_bytes;
        let avail_bytes = 6 + size * 2;
        let used_offset = (avail_offset + avail_bytes).next_multiple_of(4096);
        let used_bytes = 6 + size * 8;
        let total_bytes = (used_offset + used_bytes).next_multiple_of(4096);
        let layout = Layout::from_size_align(total_bytes, 4096).map_err(|_| EIO)?;
        let mem = NonNull::new(unsafe { alloc_zeroed(layout) }).ok_or(ENOMEM)?;
        let pfn = (mem.as_ptr() as usize) >> 12;
        outl(io_base + REG_QUEUE_ADDRESS, pfn as u32);
        Ok(Self {
            index,
            size,
            mem,
            layout,
            avail_offset,
            used_offset,
            avail_idx: 0,
            last_used_idx: 0,
        })
    }

    fn desc_ptr(&self, idx: usize) -> *mut VirtqDesc {
        unsafe { self.mem.as_ptr().cast::<VirtqDesc>().add(idx) }
    }

    fn avail_ring_ptr(&self, slot: usize) -> *mut u16 {
        unsafe {
            self.mem
                .as_ptr()
                .add(self.avail_offset + 4)
                .cast::<u16>()
                .add(slot)
        }
    }

    fn avail_idx_ptr(&self) -> *mut u16 {
        unsafe { self.mem.as_ptr().add(self.avail_offset + 2).cast::<u16>() }
    }

    fn used_idx_ptr(&self) -> *const u16 {
        unsafe { self.mem.as_ptr().add(self.used_offset + 2).cast::<u16>() }
    }

    fn used_elem_ptr(&self, slot: usize) -> *const VirtqUsedElem {
        unsafe {
            self.mem
                .as_ptr()
                .add(self.used_offset + 4)
                .cast::<VirtqUsedElem>()
                .add(slot)
        }
    }

    fn push_avail(&mut self, io_base: u16, head: u16) {
        let slot = usize::from(self.avail_idx) % self.size;
        unsafe {
            write_volatile(self.avail_ring_ptr(slot), head);
            compiler_fence(Ordering::SeqCst);
            self.avail_idx = self.avail_idx.wrapping_add(1);
            write_volatile(self.avail_idx_ptr(), self.avail_idx);
            compiler_fence(Ordering::SeqCst);
        }
        outw(io_base + REG_QUEUE_NOTIFY, self.index);
    }
}

impl Drop for VirtQueue {
    fn drop(&mut self) {
        unsafe { dealloc(self.mem.as_ptr(), self.layout) };
    }
}

struct VirtioNet {
    io_base: u16,
    mac: [u8; 6],
    rx_q: VirtQueue,
    tx_q: VirtQueue,
    arena: NonNull<NetDmaArena>,
}

unsafe impl Send for VirtioNet {}

static VNET_DEVICE: SpinLock<Option<VirtioNet>> = SpinLock::new(None);
static VNET_IO_BASE: AtomicU16 = AtomicU16::new(0);
static VNET_IRQ_PENDING: AtomicBool = AtomicBool::new(false);
static VNET_IRQ_COUNT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn on_irq() {
    let io_base = VNET_IO_BASE.load(Ordering::Acquire);
    if io_base != 0 && inb(io_base + REG_ISR_STATUS) != 0 {
        VNET_IRQ_PENDING.store(true, Ordering::Release);
        VNET_IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn irq_pending() -> bool {
    VNET_IRQ_PENDING.load(Ordering::Acquire)
}

pub(crate) fn irq_count() -> u64 {
    VNET_IRQ_COUNT.load(Ordering::Relaxed)
}

impl Drop for VirtioNet {
    fn drop(&mut self) {
        outb(self.io_base + REG_DEVICE_STATUS, 0);
        unsafe {
            dealloc(self.arena.as_ptr().cast(), Layout::new::<NetDmaArena>());
        }
    }
}

impl VirtioNet {
    fn probe() -> Result<Self, i64> {
        for slot in 0..32u32 {
            for function in 0..8u32 {
                let device = 0x8000_0000 | (slot << 11) | (function << 8);
                let id = pci_read32(device, 0);
                let vendor = (id & 0xffff) as u16;
                let dev_id = (id >> 16) as u16;
                if vendor != VIRTIO_VENDOR || dev_id != VIRTIO_NET_LEGACY {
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
                pci_write16(device, 4, (pci_read32(device, 4) as u16) | 0x5);

                outb(io_base + REG_DEVICE_STATUS, 0);
                outb(
                    io_base + REG_DEVICE_STATUS,
                    STATUS_ACKNOWLEDGE | STATUS_DRIVER,
                );
                let device_features = inl(io_base + REG_DEVICE_FEATURES);
                let guest_features = device_features & VIRTIO_NET_F_MAC;
                outl(io_base + REG_GUEST_FEATURES, guest_features);

                let mut rx_q = VirtQueue::init(io_base, RX_QUEUE).inspect_err(|_| {
                    outb(io_base + REG_DEVICE_STATUS, 0);
                })?;
                let tx_q = VirtQueue::init(io_base, TX_QUEUE).inspect_err(|_| {
                    outb(io_base + REG_DEVICE_STATUS, 0);
                })?;

                let arena_raw = unsafe { alloc_zeroed(Layout::new::<NetDmaArena>()) };
                let Some(arena) = NonNull::new(arena_raw.cast::<NetDmaArena>()) else {
                    outb(io_base + REG_DEVICE_STATUS, 0);
                    return Err(ENOMEM);
                };

                let mut mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
                if guest_features & VIRTIO_NET_F_MAC != 0 {
                    for (i, byte) in mac.iter_mut().enumerate() {
                        *byte = inb(io_base + REG_CONFIG_MAC + i as u16);
                    }
                }

                // Pre-populate RX ring with DMA-writable receive buffers.
                for i in 0..RX_BUFS {
                    let buf_phys = unsafe { (&raw mut (*arena.as_ptr()).rx[i]) as u64 };
                    unsafe {
                        write_volatile(
                            rx_q.desc_ptr(i),
                            VirtqDesc {
                                addr: buf_phys,
                                len: SLOT_BYTES as u32,
                                flags: DESC_F_WRITE,
                                next: 0,
                            },
                        );
                    }
                    let slot = usize::from(rx_q.avail_idx) % rx_q.size;
                    unsafe { write_volatile(rx_q.avail_ring_ptr(slot), i as u16) };
                    rx_q.avail_idx = rx_q.avail_idx.wrapping_add(1);
                }
                unsafe {
                    compiler_fence(Ordering::SeqCst);
                    write_volatile(rx_q.avail_idx_ptr(), rx_q.avail_idx);
                    compiler_fence(Ordering::SeqCst);
                }

                outb(
                    io_base + REG_DEVICE_STATUS,
                    STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK,
                );
                let irq_line = (pci_read32(device, 0x3c) & 0xff) as u8;
                VNET_IO_BASE.store(io_base, Ordering::Release);
                if (9..=11).contains(&irq_line) {
                    interrupts::unmask_irq(irq_line);
                }
                outw(io_base + REG_QUEUE_NOTIFY, RX_QUEUE);

                writeln!(
                    Serial,
                    "virtio-net: pci slot={slot} fn={function} io={io_base:#06x} rxq={} txq={} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    rx_q.size, tx_q.size, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
                )
                .ok();

                return Ok(Self {
                    io_base,
                    mac,
                    rx_q,
                    tx_q,
                    arena,
                });
            }
        }
        Err(ENODEV)
    }

    fn send_frame(&mut self, frame: &[u8]) -> Result<(), i64> {
        if frame.is_empty() || frame.len() > MAX_FRAME_LEN {
            return Err(EINVAL);
        }
        let tx_ptr = unsafe { (&raw mut (*self.arena.as_ptr()).tx) as *mut u8 };
        unsafe {
            core::ptr::write_bytes(tx_ptr, 0, NET_HDR_LEN);
            core::ptr::copy_nonoverlapping(frame.as_ptr(), tx_ptr.add(NET_HDR_LEN), frame.len());
            write_volatile(
                self.tx_q.desc_ptr(0),
                VirtqDesc {
                    addr: tx_ptr as u64,
                    len: (NET_HDR_LEN + frame.len()) as u32,
                    flags: 0,
                    next: 0,
                },
            );
        }
        self.tx_q.push_avail(self.io_base, 0);

        let deadline = interrupts::ticks() + TX_TIMEOUT_TICKS;
        loop {
            compiler_fence(Ordering::SeqCst);
            let used = unsafe { read_volatile(self.tx_q.used_idx_ptr()) };
            if used != self.tx_q.last_used_idx {
                self.tx_q.last_used_idx = used;
                let _ = inb(self.io_base + REG_ISR_STATUS);
                return Ok(());
            }
            if interrupts::ticks() >= deadline {
                return Err(EIO);
            }
            core::hint::spin_loop();
        }
    }

    fn poll_rx_frame(&mut self, out: &mut [u8]) -> Option<usize> {
        VNET_IRQ_PENDING.store(false, Ordering::Release);
        compiler_fence(Ordering::SeqCst);
        let used = unsafe { read_volatile(self.rx_q.used_idx_ptr()) };
        if used == self.rx_q.last_used_idx {
            return None;
        }
        let slot = usize::from(self.rx_q.last_used_idx) % self.rx_q.size;
        let elem = unsafe { read_volatile(self.rx_q.used_elem_ptr(slot)) };
        self.rx_q.last_used_idx = self.rx_q.last_used_idx.wrapping_add(1);

        let desc_id = elem.id as usize;
        let total = elem.len as usize;
        let mut copied = 0usize;
        if desc_id < RX_BUFS && total > NET_HDR_LEN {
            let payload_len = (total - NET_HDR_LEN).min(out.len()).min(MAX_FRAME_LEN);
            unsafe {
                let src = (&raw const (*self.arena.as_ptr()).rx[desc_id]).cast::<u8>();
                core::ptr::copy_nonoverlapping(src.add(NET_HDR_LEN), out.as_mut_ptr(), payload_len);
            }
            copied = payload_len;
        }
        if desc_id < RX_BUFS {
            self.rx_q.push_avail(self.io_base, desc_id as u16);
        }
        (copied > 0).then_some(copied)
    }
}

fn with_device<T>(f: impl FnOnce(&mut VirtioNet) -> Result<T, i64>) -> Result<T, i64> {
    let mut slot = VNET_DEVICE.lock();
    if slot.is_none() {
        *slot = Some(VirtioNet::probe()?);
    }
    f(slot.as_mut().expect("initialized VirtioNet"))
}

pub(crate) fn mac_address() -> Result<[u8; 6], i64> {
    with_device(|dev| Ok(dev.mac))
}

pub(crate) fn send_frame(frame: &[u8]) -> Result<(), i64> {
    with_device(|dev| dev.send_frame(frame))
}

pub(crate) fn poll_rx_frame(out: &mut [u8]) -> Result<Option<usize>, i64> {
    with_device(|dev| Ok(dev.poll_rx_frame(out)))
}

fn pci_read32(device: u32, offset: u8) -> u32 {
    outl(PCI_ADDRESS, device | u32::from(offset & 0xfc));
    inl(PCI_VALUE)
}

fn pci_write16(device: u32, offset: u8, value: u16) {
    outl(PCI_ADDRESS, device | u32::from(offset & 0xfc));
    let mut current = inl(PCI_VALUE);
    let shift = u32::from(offset & 2) * 8;
    current &= !(0xffff << shift);
    current |= u32::from(value) << shift;
    outl(PCI_VALUE, current);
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
