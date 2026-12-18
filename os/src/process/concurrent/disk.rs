use core::fmt::Write;

use crate::ata;
use crate::memory::{
    CopiedDiskFilePage, CopiedSwapPage, Frame, FrameAllocator, PreparedDiskFilePage,
    PreparedSwapPage, ReclaimPolicy, PAGE_SIZE,
};
#[cfg(smp_performance_lab)]
use crate::smp::performance;
use crate::Serial;

use super::swap_replay_test::SwapReplayTest;
use super::{MeasuredGuard, Runtime, State, CAPACITY};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DiskService {
    Locked,
    Split,
    SplitBatch,
    SplitCommand,
    SplitCommandReclaim,
    SplitCommandProbe,
    SplitCommandFrame,
}

impl DiskService {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Locked => "locked",
            Self::Split => "split",
            Self::SplitBatch => "split-batch",
            Self::SplitCommand => "split-command",
            Self::SplitCommandReclaim => "split-command-reclaim",
            Self::SplitCommandProbe => "split-command-probe",
            Self::SplitCommandFrame => "split-command-frame",
        }
    }
}

enum DiskPage<Swap, File> {
    Swap(Swap),
    File(File),
}

type PreparedDiskPage = DiskPage<PreparedSwapPage, PreparedDiskFilePage>;
type CopiedDiskPage = DiskPage<CopiedSwapPage, CopiedDiskFilePage>;

pub(super) type DiskCompletion = (u64, Result<usize, i64>);
pub(super) type WaitSnapshot = [Option<(u64, State)>; CAPACITY];

pub(super) struct ActiveDiskCommand {
    pub(super) disk: ata::Disk,
    pub(super) swap: Option<crate::process::swap::Wait>,
    pub(super) mode: DiskService,
}

#[inline(never)]
pub(super) fn finish_disk_service(
    disk: ata::Disk,
    swap: Option<crate::process::swap::Wait>,
    stage_swap: bool,
    completion: Option<DiskCompletion>,
    frames: &FrameAllocator,
    mode: DiskService,
) -> (MeasuredGuard, WaitSnapshot) {
    let mut publish_guard = None;
    let staged = completion.and_then(|(ticket, result)| {
        if result != Ok(PAGE_SIZE as usize) {
            return None;
        }
        if let Some(wait) = swap {
            if disk.swap_read_is_direct(ticket) {
                return None;
            }
            // The issued request pins its slot through completion.
            // Publication revalidates the waiter and mapping.
            return (stage_swap && wait.ticket == ticket).then(|| {
                (
                    ticket,
                    PreparedDiskPage::Swap(PreparedSwapPage::from_read(wait.key)),
                )
            });
        }
        let mut guard = MeasuredGuard::lock(true);
        let page = guard
            .guard
            .as_mut()
            .expect("active process scheduler")
            .prepare_file_for_copy(ticket);
        publish_guard = Some(guard);
        page.map(|page| (ticket, PreparedDiskPage::File(page)))
    });
    let copied = if let Some((ticket, staged)) = staged {
        drop(publish_guard.take());
        let data = disk
            .read_result(PAGE_SIZE as usize)
            .try_into()
            .expect("whole swap page");
        let frame = frames
            .try_allocate_data()
            .map(|frame| (frame, false))
            .or_else(|| {
                let wait = swap.filter(|_| mode == DiskService::SplitCommandReclaim)?;
                let mut guard = MeasuredGuard::lock(true);
                let runtime = guard.guard.as_mut().expect("active process scheduler");
                let frame = reclaim_frame_for_swap(runtime, wait);
                if frame.is_none() {
                    publish_guard = Some(guard);
                }
                frame.map(|frame| (frame, true))
            });
        frame.map(|(frame, _reclaimed)| match staged {
            PreparedDiskPage::Swap(page) => {
                let page = page.copy(frame, data);
                #[cfg(smp_performance_lab)]
                if _reclaimed {
                    performance::reclaimed();
                    performance::event("swap-reclaim-staged", 0, ticket, 0);
                }
                writeln!(Serial, "swap-in: staged ticket={ticket}").ok();
                CopiedDiskPage::Swap(page)
            }
            PreparedDiskPage::File(page) => {
                let page = page.copy(frame, data);
                writeln!(Serial, "disk-file: staged ticket={ticket}").ok();
                CopiedDiskPage::File(page)
            }
        })
    } else {
        None
    };
    let mut guard = publish_guard.unwrap_or_else(|| MeasuredGuard::lock(true));
    let mut reserved_root = None;
    let probed = if mode == DiskService::SplitCommandProbe && copied.is_none() {
        let runtime = guard.guard.as_mut().expect("active process scheduler");
        let probe = swap
            .filter(|wait| completion == Some((wait.ticket, Ok(PAGE_SIZE as usize))))
            .and_then(|wait| runtime.reserve_swap_probe(wait).map(|probe| (wait, probe)));
        if let Some((wait, probe)) = probe {
            drop(guard);
            // The waiting task keeps the root alive. The scheduler reservation
            // excludes dispatch, range edits, reclaim and copyout to this root.
            let probed = unsafe { probe.walk() };
            #[cfg(smp_performance_lab)]
            performance::event(
                "swap-reclaim-probe",
                0,
                wait.ticket,
                u64::from(probed.is_some()),
            );
            guard = MeasuredGuard::lock(true);
            reserved_root = Some(wait.key.root);
            probed
        } else {
            None
        }
    } else {
        None
    };
    let runtime = guard.guard.as_mut().expect("active process scheduler");
    let waiting = runtime.waiting();
    #[cfg(smp_performance_lab)]
    let _hold = performance::RuntimeHold::disk();
    if let Some(root) = reserved_root {
        let cpus = runtime.cpus_mut();
        assert_eq!(cpus.swap_probe_root.take(), Some(root));
        cpus.release_root(0);
    }
    let service_ticket = runtime.processes.disk.service_ticket();
    #[cfg(smp_performance_lab)]
    let return_start = performance::trace_timestamp();
    runtime.processes.disk.restore_after_service(disk);
    if let Some((ticket, result)) = completion {
        #[cfg(smp_performance_lab)]
        if swap.is_some_and(|wait| wait.ticket == ticket) {
            performance::trace_elapsed("swap-ata-return", 0, ticket, return_start);
        }
        assert!(runtime.processes.staged_swap.is_none());
        assert!(runtime.processes.staged_file.is_none());
        match copied {
            Some(CopiedDiskPage::Swap(page)) => runtime.processes.staged_swap = Some(page),
            Some(CopiedDiskPage::File(page)) => runtime.processes.staged_file = Some(page),
            None => {}
        }
        if probed.is_some() {
            // Keep the root quiesced through the commit under this same guard.
            assert!(
                swap.is_some_and(|wait| !runtime.processes.has_address_space_owner(wait.key.root))
            );
            runtime
                .processes
                .finish_disk_read(&mut runtime.memory, ticket, result, probed);
        } else if matches!(runtime.swap_replay_test, SwapReplayTest::Disabled) {
            runtime
                .processes
                .publish_disk_read(&mut runtime.memory, ticket, result);
        } else {
            runtime.publish_device_read(swap, (ticket, result));
        }
    }
    if runtime.processes.pressure_swap {
        if let Some(ticket) = service_ticket {
            for process in runtime.processes.slots.iter_mut().flatten() {
                if process.state == State::WaitingPressure(ticket) {
                    process.state = State::Ready;
                }
            }
        }
    }
    #[cfg(smp_performance_lab)]
    drop(_hold);
    (guard, waiting)
}

fn reclaim_frame_for_swap(
    runtime: &mut Runtime,
    wait: crate::process::swap::Wait,
) -> Option<Frame> {
    #[cfg(smp_performance_lab)]
    let _hold = performance::RuntimeHold::disk();
    let root = wait.key.root;
    if runtime.outcome.is_some()
        || runtime.processes.pressure_swap
        || !matches!(runtime.processes.reclaim_policy, ReclaimPolicy::Fixed)
        || runtime.processes.swap_read.map(|read| read.wait) != Some(wait)
        || runtime.processes.has_address_space_owner(root)
    {
        return None;
    }
    let (index, _) = runtime.processes.swap_in_waiter(&runtime.memory, wait)?;
    let task = runtime.processes.ready_task(index);
    runtime.memory.take_fixed_swap_reclaim(task, wait.key)
}
