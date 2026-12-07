use core::fmt::Write;
use core::sync::atomic::Ordering;

use super::{fatal, DiskService, Processes, Runtime, State};
use crate::{ata, Serial};

const RELEASE_HOLDER: u64 = 0x60500008;
const FIRST_TICKET: u64 = 1;
const SUCCESSOR_TICKET: u64 = 2;

#[derive(PartialEq, Eq)]
pub(super) enum HeldDiskTest {
    Disabled,
    AwaitingGate,
    AwaitingHold,
    Released,
}

fn waiting_read(processes: &Processes, pid: u64, ticket: u64) -> Option<&crate::user::Task> {
    processes.slots.iter().flatten().find_map(|process| {
        let State::WaitingDisk {
            ticket: pending, ..
        } = process.state
        else {
            return None;
        };
        (process.pid == pid && pending == ticket).then_some(process.task.as_ref()?)
    })
}

impl Runtime {
    pub(super) fn update_command_gate(&mut self, disk: &ata::Disk) -> bool {
        let gate_ready = disk.gated_read_ready();
        if self.held_disk_test == HeldDiskTest::AwaitingGate && gate_ready {
            let first = waiting_read(&self.processes, 1, FIRST_TICKET);
            let successor = waiting_read(&self.processes, 2, SUCCESSOR_TICKET);
            if let (Some(first), Some(successor)) = (first, successor) {
                let root = first.root();
                if root == successor.root() && self.cpus().roots[1] == Some(root) {
                    assert!(self.disk_service == DiskService::SplitCommand);
                    assert_eq!(self.processes.disk.service_ticket(), Some(FIRST_TICKET));
                    self.processes.disk.release_gate_for(FIRST_TICKET);
                    self.held_disk_test = HeldDiskTest::AwaitingHold;
                    writeln!(Serial, "smp-disk: hold-test gate ticket={FIRST_TICKET} queued={SUCCESSOR_TICKET} root={root:#x}").ok();
                }
            }
        }
        self.processes.disk.update_service_gate(gate_ready)
    }

    pub(super) fn release_held_disk_test_root(&mut self) {
        if self.held_disk_test != HeldDiskTest::AwaitingHold {
            return;
        }
        assert_eq!(
            self.processes.disk_completion,
            Some((FIRST_TICKET, Ok(512)))
        );
        let task = waiting_read(&self.processes, 1, FIRST_TICKET)
            .unwrap_or_else(|| fatal("held-disk fixture lost the first reader"));
        let successor = waiting_read(&self.processes, 2, SUCCESSOR_TICKET)
            .unwrap_or_else(|| fatal("held-disk fixture lost the queued reader"));
        let root = task.root();
        assert_eq!(successor.root(), root);
        assert_eq!(self.cpus().roots[1], Some(root));
        // CPU 1 keeps the target root active while the BSP rechecks the held
        // result, so that root and its control mapping both stay alive.
        let gate = unsafe {
            self.memory
                .smp_control_word(task.user_root(), RELEASE_HOLDER)
        }
        .unwrap_or_else(|error| fatal(error));
        self.held_disk_test = HeldDiskTest::Released;
        writeln!(Serial, "smp-disk: hold-test release ticket={FIRST_TICKET} queued={SUCCESSOR_TICKET} root={root:#x}").ok();
        unsafe { (*gate).store(1, Ordering::Release) };
    }
}
