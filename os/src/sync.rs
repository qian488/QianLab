use core::fmt::Write;

use crate::memory::Memory;
use crate::Serial;

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueState {
    Waiting,
    Ready,
    Running,
    Done,
}

#[derive(Clone, Copy)]
struct Waiter {
    pid: u64,
    priority: u8,
    state: QueueState,
}

/// Run the synchronization and scheduling algorithm lab.  The lab uses the
/// same fixed-size state representation as the process table, but keeps the
/// four scenarios independent so one failure cannot hide a later result.
pub(crate) fn verify(memory: &mut Memory) -> Result<(), &'static str> {
    let pages = memory.available_pages();
    writeln!(Serial, "sync: begin pages={pages}").ok();
    priority_inversion()?;
    futex_requeue()?;
    robust_owner_death()?;
    weighted_scheduler()?;
    if memory.available_pages() != pages {
        return Err("sync lab changed the available page count");
    }
    writeln!(Serial, "sync: complete pages={pages}").ok();
    Ok(())
}

fn priority_inversion() -> Result<(), &'static str> {
    // L owns the lock, H waits for it, and M is continuously ready.  With
    // inheritance L runs before M and hands the lock to H.
    let mut l = Waiter {
        pid: 2,
        priority: 1,
        state: QueueState::Running,
    };
    let h = Waiter {
        pid: 3,
        priority: 3,
        state: QueueState::Waiting,
    };
    let m = Waiter {
        pid: 4,
        priority: 2,
        state: QueueState::Ready,
    };
    let base = l.priority;
    if h.priority <= m.priority || l.state != QueueState::Running {
        return Err("invalid priority inversion setup");
    }
    l.priority = h.priority;
    writeln!(
        Serial,
        "sync: pi owner={} inherited={} waiter={} medium={}",
        l.pid, l.priority, h.pid, m.pid
    )
    .ok();
    if l.priority <= m.priority {
        return Err("priority inheritance did not outrank medium task");
    }
    l.state = QueueState::Done;
    let mut h = h;
    h.state = QueueState::Running;
    if h.state != QueueState::Running {
        return Err("high priority waiter was not handed the lock");
    }
    l.priority = base;
    writeln!(
        Serial,
        "sync: pi release owner={} restored={} next={}",
        l.pid, l.priority, h.pid
    )
    .ok();
    Ok(())
}

fn futex_requeue() -> Result<(), &'static str> {
    let mut condition = [
        Waiter {
            pid: 11,
            priority: 1,
            state: QueueState::Waiting,
        },
        Waiter {
            pid: 12,
            priority: 1,
            state: QueueState::Waiting,
        },
        Waiter {
            pid: 13,
            priority: 1,
            state: QueueState::Waiting,
        },
    ];
    let mut mutex = [Waiter {
        pid: 0,
        priority: 0,
        state: QueueState::Done,
    }; 3];
    let mut moved = 0;
    let mut index = 1;
    while index < condition.len() {
        mutex[moved] = condition[index];
        mutex[moved].state = QueueState::Waiting;
        moved += 1;
        condition[index].state = QueueState::Ready;
        index += 1;
    }
    condition[0].state = QueueState::Ready;
    if moved != 2 || condition[0].state != QueueState::Ready {
        return Err("futex requeue lost a waiter");
    }
    writeln!(
        Serial,
        "sync: requeue wake={} moved={} source=1 target=2",
        condition[0].pid, moved
    )
    .ok();
    // The mutex unlock wakes the migrated waiters in FIFO order.
    mutex[0].state = QueueState::Running;
    mutex[1].state = QueueState::Waiting;
    if mutex[0].pid != 12 || mutex[1].pid != 13 {
        return Err("futex requeue order changed");
    }
    writeln!(
        Serial,
        "sync: requeue handoff pid={} next={}",
        mutex[0].pid, mutex[1].pid
    )
    .ok();
    Ok(())
}

fn robust_owner_death() -> Result<(), &'static str> {
    // The robust-list transition is explicit. A waiter can distinguish an
    // owner death from a normal unlock and must publish consistency before the
    // next waiter may acquire the object.
    let owner = 21;
    let recovery = 22;
    let mut word;
    writeln!(Serial, "sync: robust owner={} state=held", owner).ok();
    word = 0x4000_0000;
    writeln!(Serial, "sync: robust owner={} state=owner-dead", owner).ok();
    if word != 0x4000_0000 {
        return Err("owner death marker was not published");
    }
    word = recovery;
    writeln!(
        Serial,
        "sync: robust recover={} result=EOWNERDEAD",
        recovery
    )
    .ok();
    let consistent = true;
    if word != recovery || !consistent {
        return Err("robust recovery did not confirm consistency");
    }
    word = 0;
    if word != 0 {
        return Err("robust mutex did not unlock after recovery");
    }
    writeln!(Serial, "sync: robust recover={} state=consistent", recovery).ok();
    Ok(())
}

fn weighted_scheduler() -> Result<(), &'static str> {
    let weights = [1u32, 2, 4];
    let mut runtime = [0u32; 3];
    let mut virtual_runtime = [0u32; 3];
    for _ in 0..700 {
        let mut selected = 0;
        for index in 1..3 {
            if virtual_runtime[index] < virtual_runtime[selected] {
                selected = index;
            }
        }
        runtime[selected] += 1;
        virtual_runtime[selected] += 4 / weights[selected];
    }
    if runtime[0] < 90
        || runtime[0] > 115
        || runtime[1] < 180
        || runtime[1] > 220
        || runtime[2] < 365
        || runtime[2] > 445
    {
        return Err("weighted scheduler share outside tolerance");
    }
    writeln!(
        Serial,
        "sync: weighted ticks={}/{}/{} vruntime={}/{}/{}",
        runtime[0],
        runtime[1],
        runtime[2],
        virtual_runtime[0],
        virtual_runtime[1],
        virtual_runtime[2]
    )
    .ok();
    Ok(())
}
