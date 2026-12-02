use core::fmt::Write;
use core::sync::atomic::{AtomicU16, Ordering};

use super::*;

const IRQ_WAIT_TICKS: u64 = 12;
const SRST: u8 = 0x04;
static IRQ_STATUS: AtomicU16 = AtomicU16::new(0);

pub(crate) fn on_irq() {
    // Reading regular ATA status acknowledges the drive's interrupt.
    IRQ_STATUS.store(u16::from(inb(STATUS)) | 0x100, Ordering::Release);
}

pub(crate) fn irq_pending() -> bool {
    IRQ_STATUS.load(Ordering::Acquire) != 0
}

fn take_irq() -> Option<u8> {
    let entry = IRQ_STATUS.swap(0, Ordering::AcqRel);
    (entry != 0).then_some(entry as u8)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadMode {
    Pio,
    Early,
    Deferred,
    Suppress,
    Dma,
}

impl ReadMode {
    fn name(self) -> &'static str {
        match self {
            Self::Pio => "pio",
            Self::Early => "early",
            Self::Deferred => "deferred",
            Self::Suppress => "suppress",
            Self::Dma => "dma",
        }
    }
}

pub(super) struct ActiveRead {
    ticket: u64,
    lba: u32,
    sectors: usize,
    done: usize,
    deadline: u64,
    mode: ReadMode,
    gated: bool,
    status: Option<u8>,
    dma: Option<dma::Engine>,
}

pub(super) const READ_BUFFER: usize = MAX_REQUEST * SECTOR_SIZE;

pub(super) struct ReadBuffer([u8; READ_BUFFER]);

impl Default for ReadBuffer {
    fn default() -> Self {
        Self([0; READ_BUFFER])
    }
}

impl Disk {
    pub(crate) fn busy(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn read_result(&self, count: usize) -> &[u8] {
        &self.read_data.0[..count]
    }

    pub(crate) fn begin_read(
        &mut self,
        ticket: u64,
        lba: u64,
        sectors: u64,
        mode: ReadMode,
    ) -> Result<(), i64> {
        if self.busy() {
            return Err(EBUSY);
        }
        if !(1..=MAX_REQUEST as u64).contains(&sectors) {
            return Err(EINVAL);
        }
        let sectors = self.readable_count(lba, sectors)?;
        let mut request = ActiveRead {
            ticket,
            lba: lba as u32,
            sectors,
            done: 0,
            deadline: 0,
            mode,
            gated: mode == ReadMode::Deferred,
            status: None,
            dma: if mode == ReadMode::Dma {
                Some(dma::Engine::find().ok_or(ENODEV)?)
            } else {
                None
            },
        };
        if let Err(error) = request.issue() {
            error.log(lba);
            return Err(error.errno());
        }
        request.deadline = interrupts::ticks().saturating_add(IRQ_WAIT_TICKS);
        if let Some(old) = self.withheld.take() {
            request.notify(old, 0);
        }
        if matches!(mode, ReadMode::Early | ReadMode::Suppress) {
            while !irq_pending() && interrupts::ticks() < request.deadline {
                interrupts::idle_until_io(false, Some(interrupts::ticks()), true);
            }
            if request.capture_irq() && mode == ReadMode::Suppress {
                self.withheld = Some(request.ticket);
            }
        }
        self.active = Some(request);
        Ok(())
    }

    pub(crate) fn release_gate(&mut self) {
        if let Some(request) = self.active.as_mut().filter(|request| request.gated) {
            request.capture_irq();
            request.gated = false;
            writeln!(Serial, "ata-async: release ticket={}", request.ticket).ok();
        }
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn gated_read_ready(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|request| request.gated && request.status.is_some())
    }

    pub(crate) fn release_gate_for(&mut self, ticket: u64) {
        if self
            .active
            .as_ref()
            .is_some_and(|request| request.ticket == ticket)
        {
            self.release_gate();
        }
    }

    pub(crate) fn poll_read(&mut self) -> Option<(u64, Result<usize, i64>)> {
        let request = self.active.as_mut()?;
        if request.capture_irq() && request.mode == ReadMode::Suppress {
            self.withheld = Some(request.ticket);
        }
        if !request.gated {
            if let Some(status) = request.status.take() {
                match request.advance(status, &mut self.read_data.0) {
                    Ok(false) => {
                        // Each PIO sector uses a separate ATA command and IRQ.
                        request.deadline = interrupts::ticks().saturating_add(IRQ_WAIT_TICKS);
                        return None;
                    }
                    Ok(true) => {
                        let count = request.sectors * SECTOR_SIZE;
                        return Some(self.complete_read(Ok(count)));
                    }
                    Err(error) => {
                        error.log(u64::from(request.lba) + request.done as u64);
                        return Some(self.complete_read(Err(error.errno())));
                    }
                }
            }
        }
        if interrupts::ticks() >= request.deadline {
            writeln!(Serial, "ata-async: timeout ticket={}", request.ticket).ok();
            if let Err(error) = request.reset() {
                error.log(u64::from(request.lba));
                self.capacity = None;
            }
            return Some(self.complete_read(Err(EIO)));
        }
        None
    }

    pub(crate) fn abort_read(&mut self) {
        if let Some(request) = self.active.take() {
            request.reset().ok();
        }
    }

    fn complete_read(&mut self, result: Result<usize, i64>) -> (u64, Result<usize, i64>) {
        let request = self.active.take().expect("active disk request");
        outb(CONTROL, DISABLE_IRQ);
        (request.ticket, result)
    }
}

impl ActiveRead {
    fn issue(&self) -> Result<(), Failure> {
        let lba = self.lba + self.done as u32;
        let count = if self.dma.is_some() {
            self.sectors as u8
        } else {
            1
        };
        select_sector(lba, count)?;
        take_irq();
        if let Some(engine) = &self.dma {
            engine.prepare(self.sectors * SECTOR_SIZE);
        }
        writeln!(
            Serial,
            "ata-async: issue ticket={} lba={lba} mode={}",
            self.ticket,
            self.mode.name()
        )
        .ok();
        outb(CONTROL, 0);
        if let Some(engine) = &self.dma {
            outb(STATUS, 0xc8); // ATA READ DMA (LBA28).
            engine.start();
        } else {
            outb(STATUS, READ_SECTORS);
        }
        Ok(())
    }

    fn capture_irq(&mut self) -> bool {
        let Some(mut status) = take_irq() else {
            return false;
        };
        if self.dma.is_none() && !pio_ready(status) {
            // A PIO sector is actionable only once the device offers data or
            // reports an error. Alternate status leaves any new IRQ pending.
            status = inb(CONTROL);
            if !pio_ready(status) {
                return false;
            }
        }
        writeln!(
            Serial,
            "ata-async: irq ticket={} status={status:#04x}",
            self.ticket
        )
        .ok();
        self.notify(self.ticket, status);
        true
    }

    fn notify(&mut self, ticket: u64, status: u8) {
        if self.ticket != ticket {
            writeln!(
                Serial,
                "ata-async: stale ticket={ticket} active={}",
                self.ticket
            )
            .ok();
        } else if self.mode == ReadMode::Suppress {
            writeln!(Serial, "ata-async: suppressed ticket={ticket}").ok();
        } else {
            self.status = Some(status);
        }
    }

    fn advance(&mut self, status: u8, buffer: &mut [u8; READ_BUFFER]) -> Result<bool, Failure> {
        if let Some(engine) = &self.dma {
            engine.finish(status, &mut buffer[..self.sectors * SECTOR_SIZE])?;
            return Ok(true);
        }
        if status & (ERR | DF | BSY) != 0 || status & DRQ == 0 {
            return Err(Failure::Device {
                status,
                error: inb(ERROR),
            });
        }
        let start = self.done * SECTOR_SIZE;
        for bytes in buffer[start..start + SECTOR_SIZE].as_chunks_mut::<2>().0 {
            *bytes = data_word().to_le_bytes();
        }
        writeln!(
            Serial,
            "ata-async: transfer ticket={} lba={} words=256",
            self.ticket,
            self.lba + self.done as u32
        )
        .ok();
        self.done += 1;
        if self.done == self.sectors {
            return Ok(true);
        }
        self.issue()?;
        Ok(false)
    }

    fn reset(&self) -> Result<(), Failure> {
        if let Some(engine) = &self.dma {
            engine.stop();
        }
        outb(CONTROL, DISABLE_IRQ | SRST);
        // The ATA software reset must remain asserted for at least 5 ?s.
        for _ in 0..32 {
            inb(CONTROL);
        }
        outb(CONTROL, DISABLE_IRQ);
        delay();
        let status = wait_status(false, false)?;
        take_irq();
        writeln!(
            Serial,
            "ata-async: reset ticket={} status={status:#04x}",
            self.ticket
        )
        .ok();
        Ok(())
    }
}

fn pio_ready(status: u8) -> bool {
    status & BSY == 0 && status & (DRQ | ERR | DF) != 0
}
