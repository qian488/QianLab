use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::smp::{self, RangeBatch, RangeRequest, MAX_CPUS};
use crate::vmem::LiveRange;
use crate::{interrupts, Serial};

use super::{fatal, RUNTIME};

pub(super) static RANGE_OBSERVER_FRAME: AtomicU64 = AtomicU64::new(0);
pub(super) const RANGE_TEST_GATE: u64 = 0x60400000;
pub(super) const RANGE_OBSERVER_PAGE: u64 = 0x60010000;

pub(super) struct PendingRange {
    pub(super) root: u64,
    pub(super) transaction: smp::address_space::Transaction,
    pub(super) range: LiveRange,
    pub(super) request: PendingRequest,
    pub(super) operation: &'static str,
}

pub(super) enum PendingRequest {
    Peer(RangeRequest),
    Targets(RangeBatch, u8, Option<DeferredRangeTest>),
}

pub(super) enum DeferredRangeTest {
    Legacy { release: bool },
    IndependentRoot { gate: *const AtomicU64 },
}

impl PendingRange {
    pub(super) fn finish(self, cpu: usize, index: usize, pid: u64) {
        let Self {
            root,
            transaction,
            range,
            request,
            operation,
        } = self;
        // Keep interrupts enabled and release the runtime lock during the wait.
        let (targets, generation, invalidated, legacy) = match request {
            PendingRequest::Peer(request) => {
                let targets = 1 << request.target;
                let generation = request.generation;
                request.send().unwrap_or_else(|error| fatal(error));
                let invalidated = request.finish().unwrap_or_else(|error| fatal(error));
                (
                    targets,
                    generation,
                    if invalidated { targets } else { 0 },
                    true,
                )
            }
            PendingRequest::Targets(request, targets, test) => {
                let generation = request.generation;
                request.send().unwrap_or_else(|error| fatal(error));
                if let Some(DeferredRangeTest::Legacy { release }) = test {
                    let previous = request
                        .test_deferred(3)
                        .unwrap_or_else(|error| fatal(error));
                    {
                        let mut guard = RUNTIME.lock();
                        let memory = &mut guard.as_mut().expect("active process scheduler").memory;
                        let probe = memory
                            .smp_allocate_page()
                            .unwrap_or_else(|error| fatal(error));
                        if range.retired_frames().any(|frame| frame == probe) {
                            fatal("allocator returned a frame before all confirmations");
                        }
                        writeln!(
                            Serial,
                            "smp-scale: vmem held generation={generation} target=3 frame={probe:#x} retired={} previous={previous} deliveries=2",
                            range.retired_frames().count()
                        )
                        .ok();
                        memory.smp_release_frame(probe);
                    }
                    if release {
                        let deadline = interrupts::ticks() + 100;
                        while RUNTIME
                            .lock()
                            .as_ref()
                            .expect("active process scheduler")
                            .cpus()
                            .roots[3]
                            == Some(root)
                        {
                            if interrupts::ticks() >= deadline {
                                fatal("test target did not leave the user root");
                            }
                            core::hint::spin_loop();
                        }
                        request
                            .release_deferred(3)
                            .unwrap_or_else(|error| fatal(error));
                    }
                }
                if let Some(DeferredRangeTest::IndependentRoot { gate }) = test {
                    request
                        .test_deferred(2)
                        .unwrap_or_else(|error| fatal(error));
                    // The initiator's root and its shared gate remain pinned.
                    unsafe { (*gate).store(1, Ordering::Release) };
                    let deadline = interrupts::ticks() + 100;
                    let frame = loop {
                        let frame = RANGE_OBSERVER_FRAME.load(Ordering::Acquire);
                        if frame != 0 {
                            break frame;
                        }
                        if interrupts::ticks() >= deadline {
                            fatal("independent root did not allocate during range shootdown");
                        }
                        core::hint::spin_loop();
                    };
                    if range.retired_frames().any(|retired| retired == frame) {
                        fatal("independent root reused a frame before all confirmations");
                    }
                    {
                        let _guard = RUNTIME.lock();
                        writeln!(
                            Serial,
                            "smp-locality: range retained generation={generation} frame={frame:#x} retired={}",
                            range.retired_frames().count()
                        )
                        .ok();
                    }
                    request
                        .release_deferred(2)
                        .unwrap_or_else(|error| fatal(error));
                }
                (
                    targets,
                    generation,
                    request.finish().unwrap_or_else(|error| fatal(error)),
                    false,
                )
            }
        };

        let mut guard = RUNTIME.lock();
        let runtime = guard.as_mut().expect("active process scheduler");
        assert_eq!(runtime.cpus().live_change, Some(root));
        let retired = range.retired_frames().count();
        let address = range.first();
        let pages = range.pages();
        for target in 0..MAX_CPUS {
            if targets & (1 << target) != 0 {
                let ack = if invalidated & (1 << target) != 0 {
                    "invlpg"
                } else {
                    "cr3"
                };
                writeln!(
                    Serial,
                    "smp-concurrent: vmem ack cpu={cpu} target={target} pid={pid} root={root:#x} address={address:#x} pages={pages} generation={generation} op={operation} ack={ack}"
                )
                .ok();
            }
        }
        unsafe { range.finish(&mut runtime.memory, pid) };
        smp::address_space::complete(transaction, targets);
        if legacy {
            let target = targets.trailing_zeros();
            writeln!(
                Serial,
                "smp-concurrent: vmem complete cpu={cpu} target={target} pid={pid} root={root:#x} address={address:#x} pages={pages} generation={generation} op={operation} retired={retired}"
            )
            .ok();
        } else {
            writeln!(
                Serial,
                "smp-scale: vmem complete cpu={cpu} targets={targets:#x} pid={pid} root={root:#x} address={address:#x} pages={pages} generation={generation} op={operation} retired={retired}"
            )
            .ok();
        }
        runtime.processes.slots[index]
            .as_mut()
            .expect("mapping caller")
            .reply(0);
        runtime.cpus_mut().release_root(cpu);
        runtime.cpus_mut().live_change = None;
    }
}
