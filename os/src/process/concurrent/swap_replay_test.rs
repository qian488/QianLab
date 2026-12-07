use core::fmt::Write;

use crate::initramfs::Archive;
use crate::memory::PAGE_SIZE;
use crate::{smp, Serial};

use super::super::swap::Wait;
use super::{fatal, DiskCompletion, Runtime, State};

const FIRST_TICKET: u64 = 1;
const SUCCESSOR_TICKET: u64 = 2;

pub(super) enum SwapReplayTest {
    Disabled,
    AwaitingCapture,
    Captured(Wait, DiskCompletion),
    Verified,
}

impl SwapReplayTest {
    pub(super) fn from_archive(archive: &Archive<'_>, supported: bool) -> Self {
        match archive.find("/etc/smp-test-swap-replay") {
            Ok(file) if file.data == b"1" && supported => Self::AwaitingCapture,
            Err("initramfs file not found") => Self::Disabled,
            _ => fatal("invalid swap replay fixture configuration"),
        }
    }
}

impl Runtime {
    #[cold]
    pub(super) fn publish_device_read(&mut self, swap: Option<Wait>, completion: DiskCompletion) {
        let (ticket, result) = completion;
        if let SwapReplayTest::Captured(old_wait, old_completion) = self.swap_replay_test {
            self.replay_swap_completion(old_wait, old_completion, swap, completion);
        }
        let published = self
            .processes
            .publish_disk_read(&mut self.memory, ticket, result);
        if matches!(self.swap_replay_test, SwapReplayTest::AwaitingCapture) {
            let wait = swap.expect("swap replay fixture must start with a swap-in");
            assert_eq!(ticket, FIRST_TICKET);
            assert_eq!(ticket, wait.ticket);
            assert_eq!(result, Ok(PAGE_SIZE as usize));
            assert!(published && self.processes.swap_read.is_none());
            assert!(!self.memory.swap_key_is_live(wait.key));
            let key = wait.key;
            writeln!(Serial, "swap-replay: capture ticket={ticket} root={:#x} address={:#x} slot={} incarnation={} version={}",
                     key.root, key.address, key.slot, wait.root_incarnation, wait.root_version).ok();
            self.swap_replay_test = SwapReplayTest::Captured(wait, completion);
        }
    }

    fn replay_swap_completion(
        &mut self,
        old_wait: Wait,
        old_completion: DiskCompletion,
        swap: Option<Wait>,
        completion: DiskCompletion,
    ) {
        let (successor, result) = completion;
        let (ticket, old_result) = old_completion;
        let wait = swap.expect("swap replay fixture requires an in-flight successor");
        let entry = self
            .processes
            .swap_read
            .expect("successor lost its request");
        let (old_key, key) = (old_wait.key, wait.key);
        assert_eq!(successor, SUCCESSOR_TICKET);
        assert_eq!(successor, wait.ticket);
        assert_eq!(result, old_result);
        assert!(wait == entry.wait && old_key != key);
        assert_eq!(
            (key.root, key.address, key.slot),
            (old_key.root, old_key.address, old_key.slot)
        );
        assert_eq!(wait.root_incarnation, old_wait.root_incarnation);
        assert!(wait.root_version > old_wait.root_version);

        let stamp = smp::address_space::stamp(key.root);
        let available = self.memory.available_pages();
        let assert_pending = |runtime: &Runtime| {
            let entry = runtime
                .processes
                .swap_read
                .expect("successor lost its request");
            assert!(entry.wait == wait);
            let process = runtime.processes.slots[entry.first_waiter]
                .as_ref()
                .expect("successor lost its waiter");
            assert!(process.state == State::WaitingSwapIn(wait));
            let task = process
                .task
                .as_ref()
                .expect("successor lost its address space");
            assert_eq!(task.root(), key.root);
            assert!(runtime.memory.swap_key(task.user_root(), key.address) == Some(key));
            assert_eq!(
                runtime.memory.pte_flags(task.user_root(), key.address),
                None
            );
            assert_eq!(runtime.memory.available_pages(), available);
            assert_eq!(smp::address_space::stamp(key.root), stamp);
        };
        assert_pending(self);
        writeln!(Serial, "swap-replay: inject ticket={ticket} successor={successor} root={:#x} address={:#x} slot={} incarnation={} version={}",
                 key.root, key.address, key.slot, wait.root_incarnation, wait.root_version).ok();
        assert!(self
            .processes
            .publish_disk_read(&mut self.memory, ticket, old_result));
        assert_pending(self);
        self.swap_replay_test = SwapReplayTest::Verified;
        writeln!(
            Serial,
            "swap-replay: verified ticket={ticket} successor={successor}"
        )
        .ok();
    }
}
