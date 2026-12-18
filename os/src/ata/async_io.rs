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
    started: bool,
    resetting: bool,
    reset_deadline: u64,
    deadline: u64,
    mode: ReadMode,
    gated: bool,
    status: Option<u8>,
    dma: Option<dma::Engine>,
}

pub(super) const READ_BUFFER: usize = MAX_REQUEST * SECTOR_SIZE;

pub(super) struct ReadBuffer([u8; READ_BUFFER]);

#[cfg(smp_scheduler_lab)]
pub(super) struct DirectSwapRead {
    ticket: u64,
    frame: SwapReadFrame,
    completed: bool,
}

#[cfg(smp_scheduler_lab)]
pub(super) struct Service {
    ticket: Option<u64>,
    gate_ready: bool,
    release_gate: bool,
}

impl Default for ReadBuffer {
    fn default() -> Self {
        Self([0; READ_BUFFER])
    }
}

impl Disk {
    pub(crate) fn busy(&self) -> bool {
        #[cfg(smp_scheduler_lab)]
        if self.service.is_some() {
            return true;
        }
        self.active.is_some()
    }

    pub(crate) fn read_result(&self, count: usize) -> &[u8] {
        &self.read_data.as_ref().expect("disk read buffer").0[..count]
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn reserve_swap_read(&mut self, ticket: u64, frame: SwapReadFrame) {
        assert!(!self.busy() && self.swap_read_frame.is_none());
        self.swap_read_frame = Some(DirectSwapRead {
            ticket,
            frame,
            completed: false,
        });
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn swap_read_is_direct(&self, ticket: u64) -> bool {
        self.swap_read_frame
            .as_ref()
            .is_some_and(|read| read.ticket == ticket)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn take_swap_read_frame(&mut self, ticket: u64) -> Option<SwapReadFrame> {
        if !self.swap_read_is_direct(ticket) {
            return None;
        }
        assert!(!self.busy());
        let read = self.swap_read_frame.take().expect("direct swap read");
        assert!(read.completed);
        Some(read.frame)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn service_ticket(&self) -> Option<u64> {
        self.service.as_ref()?.ticket
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn service_gate_release_pending(&self) -> bool {
        self.service
            .as_ref()
            .is_some_and(|service| service.release_gate)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn update_service_gate(&mut self, gate_ready: bool) -> bool {
        let service = self.service.as_mut().expect("disk out for service");
        let release = core::mem::take(&mut service.release_gate);
        service.gate_ready = gate_ready && !release;
        release
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn take_for_service(&mut self, starting: Option<u64>) -> Self {
        assert!(self.service.is_none());
        let service = Service {
            ticket: self.active.as_ref().map(|read| read.ticket).or(starting),
            gate_ready: self.gated_read_ready(),
            release_gate: false,
        };
        core::mem::replace(
            self,
            Self {
                service: Some(service),
                ..Self::default()
            },
        )
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn restore_after_service(&mut self, mut disk: Self) {
        let service = self.service.take().expect("disk out for service");
        if service.release_gate {
            disk.release_gate();
        }
        *self = disk;
    }

    pub(crate) fn begin_read(
        &mut self,
        ticket: u64,
        lba: u64,
        sectors: u64,
        mode: ReadMode,
    ) -> Result<(), i64> {
        let result = self.start_read(ticket, lba, sectors, mode);
        #[cfg(smp_scheduler_lab)]
        if result.is_err() && !self.busy() && self.swap_read_is_direct(ticket) {
            self.swap_read_frame = None;
        }
        result
    }

    fn start_read(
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
        #[cfg(smp_scheduler_lab)]
        if self.swap_read_is_direct(ticket)
            && (sectors != MAX_REQUEST || !matches!(mode, ReadMode::Pio | ReadMode::Deferred))
        {
            self.swap_read_frame = None;
        }
        #[cfg(smp_scheduler_lab)]
        let direct = self.swap_read_is_direct(ticket);
        #[cfg(not(smp_scheduler_lab))]
        let direct = false;
        let mut request = ActiveRead {
            ticket,
            lba: lba as u32,
            sectors,
            done: 0,
            started: false,
            resetting: false,
            reset_deadline: 0,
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
        request.deadline = interrupts::ticks().saturating_add(IRQ_WAIT_TICKS);
        if let Err(error) = request.issue() {
            error.log(lba);
            return Err(error.errno());
        }
        if let Some(old) = self.withheld.take() {
            request.notify(old, 0);
        }
        // Early and Suppress deliberately exercise IRQ arrival before the
        // request is published. The concurrent scheduler normally runs this
        // device work outside its runtime lock.
        if request.started && matches!(mode, ReadMode::Early | ReadMode::Suppress) {
            while !irq_pending() && interrupts::ticks() < request.deadline {
                interrupts::idle_until_io(false, Some(interrupts::ticks()), true);
            }
            if request.capture_irq() && mode == ReadMode::Suppress {
                self.withheld = Some(ticket);
            }
        }
        if !direct {
            self.read_data.get_or_insert_with(Box::default);
        }
        self.active = Some(request);
        Ok(())
    }

    pub(crate) fn release_gate(&mut self) {
        #[cfg(smp_scheduler_lab)]
        if let Some(service) = self.service.as_mut() {
            service.release_gate = true;
            service.gate_ready = false;
            return;
        }
        if let Some(request) = self.active.as_mut().filter(|request| request.gated) {
            request.capture_irq();
            request.gated = false;
            writeln!(Serial, "ata-async: release ticket={}", request.ticket).ok();
        }
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn gated_read_ready(&self) -> bool {
        if let Some(service) = self.service.as_ref() {
            return service.gate_ready;
        }
        self.active
            .as_ref()
            .is_some_and(|request| request.gated && request.status.is_some())
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn needs_poll(&self) -> bool {
        self.active.as_ref().is_some_and(|request| {
            request.resetting
                || !request.started
                || (!request.gated && request.status.is_some())
                || irq_pending()
                || interrupts::ticks() >= request.deadline
        })
    }

    pub(crate) fn release_gate_for(&mut self, ticket: u64) {
        #[cfg(smp_scheduler_lab)]
        if self
            .service
            .as_ref()
            .is_some_and(|service| service.ticket == Some(ticket))
        {
            self.release_gate();
            return;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|request| request.ticket == ticket)
        {
            self.release_gate();
        }
    }

    pub(crate) fn poll_read(&mut self) -> Option<(u64, Result<usize, i64>)> {
        self.poll_read_at(None)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn has_gated_read(&self) -> bool {
        self.active.as_ref().is_some_and(|request| request.gated)
    }

    pub(crate) fn poll_read_at(
        &mut self,
        gated_tick: Option<u64>,
    ) -> Option<(u64, Result<usize, i64>)> {
        let request = self.active.as_mut()?;
        if request.resetting {
            match request.poll_reset() {
                Ok(true) => return Some(self.complete_read(Err(EIO))),
                Ok(false) => return None,
                Err(error) => {
                    error.log(u64::from(request.lba));
                    self.capacity = None;
                    return Some(self.complete_read(Err(EIO)));
                }
            }
        }
        if !request.started {
            if let Err(error) = request.issue() {
                error.log(u64::from(request.lba));
                return Some(self.complete_read(Err(error.errno())));
            }
            if !request.started {
                if interrupts::ticks() >= request.deadline {
                    writeln!(Serial, "ata-async: timeout ticket={}", request.ticket).ok();
                    request.start_reset();
                }
                return None;
            }
        }
        if request.capture_irq() && request.mode == ReadMode::Suppress {
            self.withheld = Some(request.ticket);
        }
        if !request.gated {
            if let Some(status) = request.status.take() {
                let buffer = self.read_data.as_deref_mut().map(|buffer| &mut buffer.0);
                #[cfg(smp_scheduler_lab)]
                let frame = self.swap_read_frame.as_mut().map(|read| {
                    assert_eq!(read.ticket, request.ticket);
                    assert!(!read.completed);
                    &mut read.frame
                });
                match request.advance(
                    status,
                    buffer,
                    #[cfg(smp_scheduler_lab)]
                    frame,
                ) {
                    Ok(false) => {
                        // Each PIO sector uses a separate ATA command and IRQ.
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
        // Use the tick sampled with the scheduler's gate override. A release
        // queued before that sample takes precedence over the deadline.
        let tick = gated_tick
            .filter(|_| request.gated)
            .unwrap_or_else(interrupts::ticks);
        if tick >= request.deadline {
            writeln!(Serial, "ata-async: timeout ticket={}", request.ticket).ok();
            request.start_reset();
            return None;
        }
        None
    }

    /// Drain ready sectors for the current swap command, keeping its original
    /// first poll and returning control as soon as the next IRQ is needed.
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn poll_swap_read_batch(&mut self) -> Option<(u64, Result<usize, i64>)> {
        for _ in 0..MAX_REQUEST {
            let done = self.active.as_ref()?.done;
            if let Some(completion) = self.poll_read() {
                return Some(completion);
            }
            let request = self.active.as_ref()?;
            if request.done == done
                || !matches!(request.mode, ReadMode::Pio | ReadMode::Deferred)
                || request.gated
                || request.resetting
                || !request.started
                || !(request.status.is_some() || irq_pending())
            {
                break;
            }
        }
        None
    }

    pub(crate) fn abort_read(&mut self) {
        if let Some(request) = self.active.take() {
            request.reset_blocking().ok();
        }
        #[cfg(smp_scheduler_lab)]
        {
            self.swap_read_frame = None;
        }
    }

    fn complete_read(&mut self, result: Result<usize, i64>) -> (u64, Result<usize, i64>) {
        let request = self.active.take().expect("active disk request");
        outb(CONTROL, DISABLE_IRQ);
        #[cfg(smp_scheduler_lab)]
        if result != Ok(READ_BUFFER) {
            self.swap_read_frame = None;
        } else if let Some(read) = self.swap_read_frame.as_mut() {
            assert_eq!(read.ticket, request.ticket);
            read.completed = true;
        }
        (request.ticket, result)
    }
}

impl ActiveRead {
    fn issue(&mut self) -> Result<(), Failure> {
        if self.started {
            return Ok(());
        }
        let lba = self.lba + self.done as u32;
        let count = if self.dma.is_some() {
            self.sectors as u8
        } else {
            1
        };
        if !select_sector_ready(lba, count)? {
            return Ok(());
        }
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
        self.started = true;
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

    fn start_reset(&mut self) {
        if let Some(engine) = &self.dma {
            engine.stop();
        }
        outb(CONTROL, DISABLE_IRQ | SRST);
        // A short status-read delay provides the minimum reset assertion without
        // waiting for the device to become ready under the runtime lock.
        for _ in 0..32 {
            inb(CONTROL);
        }
        outb(CONTROL, DISABLE_IRQ);
        delay();
        self.resetting = true;
        self.reset_deadline = interrupts::ticks().saturating_add(STATUS_TIMEOUT_TICKS);
    }

    fn poll_reset(&mut self) -> Result<bool, Failure> {
        let status = inb(CONTROL);
        if matches!(status, 0 | 0xff) {
            return Err(Failure::NoDevice);
        }
        if status & BSY == 0 && status & DRQ == 0 {
            let status = inb(STATUS);
            take_irq();
            self.resetting = false;
            writeln!(
                Serial,
                "ata-async: reset ticket={} status={status:#04x}",
                self.ticket
            )
            .ok();
            return Ok(true);
        }
        if interrupts::ticks() >= self.reset_deadline {
            return Err(Failure::Timeout(status));
        }
        Ok(false)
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

    fn advance(
        &mut self,
        status: u8,
        buffer: Option<&mut [u8; READ_BUFFER]>,
        #[cfg(smp_scheduler_lab)] frame: Option<&mut SwapReadFrame>,
    ) -> Result<bool, Failure> {
        if let Some(engine) = &self.dma {
            let buffer = buffer.expect("DMA read buffer");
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
        #[cfg(smp_scheduler_lab)]
        let buffered = if let Some(frame) = frame {
            for bytes in frame.bytes_mut()[start..start + SECTOR_SIZE]
                .as_chunks_mut::<2>()
                .0
            {
                let [low, high] = data_word().to_le_bytes();
                bytes[0].write(low);
                bytes[1].write(high);
            }
            false
        } else {
            true
        };
        #[cfg(not(smp_scheduler_lab))]
        let buffered = true;
        if buffered {
            let buffer = buffer.expect("PIO read buffer");
            for bytes in buffer[start..start + SECTOR_SIZE].as_chunks_mut::<2>().0 {
                *bytes = data_word().to_le_bytes();
            }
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
        self.started = false;
        self.deadline = interrupts::ticks().saturating_add(IRQ_WAIT_TICKS);
        self.issue()?;
        Ok(false)
    }

    fn reset_blocking(&self) -> Result<(), Failure> {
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
