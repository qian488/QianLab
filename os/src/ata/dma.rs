use alloc::alloc::{alloc, dealloc};
use core::alloc::Layout;
use core::arch::asm;
use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile, NonNull};
use core::sync::atomic::{compiler_fence, Ordering};

use super::{inb, outb, Failure, Serial, BSY, DF, DRQ, ERR};

const COMMAND: u16 = 0;
const STATUS: u16 = 2;
const PRDT: u16 = 4;
const START: u8 = 1;
const READ_FROM_DISK: u8 = 8;
const DMA_ACTIVE: u8 = 1;
const DMA_ERROR: u8 = 2;
const DMA_INTERRUPT: u8 = 4;
const PCI_ADDRESS: u16 = 0xcf8;
const PCI_VALUE: u16 = 0xcfc;
const BOUNDARY: usize = 65536;
const FIRST: usize = 256;
const BUFFER_OFFSET: usize = BOUNDARY - FIRST;
const MAX_BYTES: usize = 4096;
const SENTINEL: u8 = 0x5a;

const DMA_LAYOUT: Layout = match Layout::from_size_align(BOUNDARY + 8192, BOUNDARY) {
    Ok(layout) => layout,
    Err(_) => panic!("invalid DMA layout"),
};

#[repr(C)]
struct Entry {
    address: u32,
    length: u16,
    flags: u16,
}

// The kernel heap is in the identity-mapped boot RAM, below 4 GiB. The
// PRDT occupies the first 16 bytes and the transfer straddles the next 64 KiB.
pub(super) struct Engine {
    channel: u16,
    region: NonNull<u8>,
}

// The Engine uniquely owns the DMA allocation. Moving it through the process
// lock keeps port access and transfer completion serialized across CPU cores.
#[cfg(smp_scheduler_lab)]
unsafe impl Send for Engine {}

impl Engine {
    pub(super) fn find() -> Option<Self> {
        for slot in 0..32 {
            for function in 0..8 {
                let device = 0x8000_0000 | (slot << 11) | (function << 8);
                if config(device, 0) as u16 == u16::MAX {
                    continue;
                }
                let class = config(device, 8);
                // Bus 0 PIIX compatibility IDE, with bus mastering advertised.
                if class >> 16 != 0x0101 || (class >> 8) & 0x84 != 0x80 {
                    continue;
                }
                let bar = config(device, 0x20);
                let base = bar & !0xf;
                if bar & 1 == 0 || base == 0 || base > u32::from(u16::MAX) - 15 {
                    continue;
                }
                write32(PCI_ADDRESS, device | 4);
                let command = read32(PCI_VALUE) as u16 | 0x5;
                unsafe {
                    asm!("out dx, ax", in("dx") PCI_VALUE, in("ax") command,
                         options(nomem, nostack, preserves_flags));
                }
                let channel = base as u16 + 8;
                writeln!(
                    Serial,
                    "ata-dma: pci slot={slot} function={function} io={channel:#06x}"
                )
                .ok();
                let region = NonNull::new(unsafe { alloc(DMA_LAYOUT) })?;
                return Some(Self { channel, region });
            }
        }
        None
    }

    pub(super) fn prepare(&self, count: usize) {
        assert!(count > FIRST && count <= MAX_BYTES);
        let start = self.region.as_ptr();
        let table = start.cast::<Entry>();
        self.stop();
        unsafe {
            let data = start.add(BUFFER_OFFSET);
            for index in 0..count {
                write_volatile(data.add(index), SENTINEL);
            }
            write_volatile(data.sub(1), SENTINEL);
            write_volatile(data.add(count), SENTINEL);
            for (index, (offset, length, flags)) in [(0, FIRST, 0), (FIRST, count - FIRST, 0x8000)]
                .into_iter()
                .enumerate()
            {
                let address = data.add(offset) as u32;
                write_volatile(
                    table.add(index),
                    Entry {
                        address,
                        length: length as u16,
                        flags,
                    },
                );
                writeln!(Serial, "ata-dma: prdt index={index} address={address:#010x} length={length} flags={flags:#06x}").ok();
            }
        }
        compiler_fence(Ordering::Release);
        write32(self.channel + PRDT, table as u32);
        outb(self.channel + STATUS, DMA_ERROR | DMA_INTERRUPT);
        outb(self.channel + COMMAND, READ_FROM_DISK);
    }

    pub(super) fn start(&self) {
        outb(self.channel + COMMAND, READ_FROM_DISK | START);
    }

    pub(super) fn stop(&self) {
        outb(self.channel + COMMAND, READ_FROM_DISK);
    }

    pub(super) fn finish(&self, status: u8, data: &mut [u8]) -> Result<(), Failure> {
        let bus_status = inb(self.channel + STATUS);
        self.stop();
        outb(self.channel + STATUS, DMA_ERROR | DMA_INTERRUPT);
        compiler_fence(Ordering::Acquire);
        let buffer = unsafe { self.region.as_ptr().add(BUFFER_OFFSET) };
        let guards = unsafe {
            (
                read_volatile(buffer.sub(1)),
                read_volatile(buffer.add(data.len())),
            )
        };
        writeln!(Serial, "ata-dma: complete ata={status:#04x} bus={bus_status:#04x} words=0 guards={:02x}/{:02x}", guards.0, guards.1).ok();
        if status & (ERR | DF | BSY | DRQ) != 0
            || bus_status & (DMA_ACTIVE | DMA_ERROR | DMA_INTERRUPT) != DMA_INTERRUPT
            || guards != (SENTINEL, SENTINEL)
        {
            return Err(Failure::Device {
                status,
                error: bus_status,
            });
        }
        for (index, byte) in data.iter_mut().enumerate() {
            *byte = unsafe { read_volatile(buffer.add(index)) };
        }
        Ok(())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
        unsafe { dealloc(self.region.as_ptr(), DMA_LAYOUT) };
    }
}

fn config(device: u32, offset: u32) -> u32 {
    write32(PCI_ADDRESS, device | offset);
    read32(PCI_VALUE)
}

fn read32(port: u16) -> u32 {
    let value;
    unsafe {
        asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack, preserves_flags));
    }
    value
}

fn write32(port: u16, value: u32) {
    unsafe {
        asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack, preserves_flags));
    }
}
