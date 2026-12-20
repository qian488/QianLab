use core::fmt::Write;
use core::ptr::copy_nonoverlapping;

use crate::ata;
use crate::exec_args::ExecArgs;
use crate::files::{FileRead, EBADF};
use crate::memory::Memory;
use crate::pipe::{self, End, Operation, Request};
use crate::vmem;
use crate::{buddy, interrupts, net, qfs, screen, speaker, virtio_blk, virtio_net, Serial};

use super::{
    hardware_random_u64, Context, Outcome, RunState, MAX_PROGRAM_PATH, SAVED_R10, SAVED_R8,
    SAVED_R9, SAVED_RAX, SAVED_RDI, SAVED_RDX, SAVED_RSI,
};

pub(crate) struct ProgramPath {
    bytes: [u8; MAX_PROGRAM_PATH],
    length: usize,
}

impl ProgramPath {
    fn read(memory: &Memory, root: u64, address: u64, length: u64) -> Result<Self, i64> {
        if length == 0 {
            return Err(-22);
        }
        if length > MAX_PROGRAM_PATH as u64 {
            return Err(-36);
        }
        let mut path = Self {
            bytes: [0; MAX_PROGRAM_PATH],
            length: length as usize,
        };
        let bytes = &mut path.bytes[..path.length];
        memory
            .copy_from_user(root, address, bytes)
            .map_err(|()| -14)?;
        core::str::from_utf8(bytes).map_err(|_| -22)?;
        Ok(path)
    }

    fn read_pinned(kernel_root: u64, root: u64, address: u64, length: u64) -> Result<Self, i64> {
        if length == 0 {
            return Err(-22);
        }
        if length > MAX_PROGRAM_PATH as u64 {
            return Err(-36);
        }
        let mut path = Self {
            bytes: [0; MAX_PROGRAM_PATH],
            length: length as usize,
        };
        let bytes = &mut path.bytes[..path.length];
        unsafe { Memory::copy_from_pinned_root(kernel_root, root, address, bytes) }
            .map_err(|()| -14)?;
        core::str::from_utf8(bytes).map_err(|_| -22)?;
        Ok(path)
    }

    pub(crate) fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.length]).expect("validated program path")
    }
}

// Keep process requests inline so trapping into the kernel needs no heap allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Slice {
    Preempted {
        tick: u64,
        rip: u64,
        syscalls: u64,
    },
    Blocked {
        tick: u64,
        syscalls: u64,
    },
    Spawn(ProgramPath, Option<(usize, End)>),
    Exec(ProgramPath, ExecArgs),
    Fork,
    Thread {
        entry: u64,
        stack: u64,
        tls: u64,
    },
    SetTls(u64),
    SwapOut(u64),
    EnablePressureSwap,
    SetReclaimPolicy(u64),
    ReclaimFile(u64),
    Wait(u64),
    File(FileCall, u8),
    Pipe(pipe::Call),
    Vmem(vmem::Call),
    FileMap {
        mapping: vmem::Mapping,
        fd: u64,
        offset: u64,
    },
    FutexWait {
        address: u64,
        expected: u32,
        timeout: Option<u64>,
    },
    FutexWake {
        address: u64,
        limit: u32,
    },
    Sync(SyncCall),
    Signal(SignalCall),
    Poll(PollRequest),
    EpollWait {
        epfd: u64,
        address: u64,
        max_events: usize,
        deadline: Option<u64>,
    },
    Dup2 {
        old: u64,
        new: u64,
    },
    ReadDiskAsync(ata::Read, ata::ReadMode),
    ReleaseDiskGate,
    #[cfg(smp_scheduler_lab)]
    ObserveDiskGate,
    #[cfg(smp_performance_lab)]
    PerformanceMarker {
        phase: u64,
        units: u64,
        checksum: u64,
    },
    Stopped(Outcome),
}

pub(crate) struct SyncCall {
    pub(crate) number: u64,
    pub(crate) arguments: [u64; 5],
}

pub(crate) enum SignalCall {
    Kill {
        pid: u64,
        signo: u64,
    },
    SigAction {
        signo: u64,
        handler: u64,
        trampoline: u64,
    },
    SigReturn,
}

// Keep path staging inline across the interrupt and scheduler boundary.
#[allow(clippy::large_enum_variant)]
pub(crate) enum FileCall {
    Open(ProgramPath, u64),
    Read(FileRead),
    Write(FileRead),
    Close(u64),
    ReadDisk(ata::Read),
    ReadCachedDisk(ata::Read),
    WriteDisk(ata::Read),
    FlushDisk,
    CommitDisk(u64),
    RecoverDisk,
    SockListen(u16),
    SockAccept(u64),
    DlOpen {
        path: ProgramPath,
        base: u64,
    },
    DlSym {
        base: u64,
        name: ProgramPath,
    },
    EpollCreate,
    EpollCtl {
        epfd: u64,
        op: u64,
        target_fd: u32,
        events: u16,
    },
    HwIoapicLab,
    SetRlimit {
        resource: u64,
        limit: u64,
    },
    NetDns {
        server_ip: u32,
        server_port: u16,
        name: ProgramPath,
    },
    GfxComposite {
        address: u64,
        count: usize,
    },
    GfxDesktop {
        address: u64,
    },
}

pub(crate) const MAX_POLL_FDS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PollFd {
    pub(crate) fd: i32,
    pub(crate) events: u16,
}

impl PollFd {
    const EMPTY: Self = Self { fd: 0, events: 0 };
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PollRequest {
    pub(crate) address: u64,
    pub(crate) count: usize,
    pub(crate) max_out: usize,
    pub(crate) is_epoll: bool,
    pub(crate) deadline: Option<u64>,
    pub(crate) fds: [PollFd; MAX_POLL_FDS],
}

impl PollRequest {
    fn read(
        memory: &Memory,
        root: u64,
        address: u64,
        count: u64,
        timeout: u64,
    ) -> Result<Self, i64> {
        let count = usize::try_from(count).map_err(|_| -22)?;
        if count > MAX_POLL_FDS {
            return Err(-22);
        }
        let deadline = match timeout as i64 {
            -1 => None,
            ticks if ticks >= 0 => Some(interrupts::ticks().checked_add(ticks as u64).ok_or(-22)?),
            _ => return Err(-22),
        };
        let mut request = Self {
            address,
            count,
            max_out: count,
            is_epoll: false,
            deadline,
            fds: [PollFd::EMPTY; MAX_POLL_FDS],
        };
        let mut bytes = [0; MAX_POLL_FDS * 8];
        if count != 0 {
            memory
                .copy_from_user(root, address, &mut bytes[..count * 8])
                .map_err(|_| -14)?;
        }
        for (fd, bytes) in request.fds[..count]
            .iter_mut()
            .zip(bytes.as_chunks::<8>().0)
        {
            fd.fd = i32::from_le_bytes(bytes[..4].try_into().expect("poll fd"));
            fd.events = u16::from_le_bytes(bytes[4..6].try_into().expect("poll events"));
        }
        Ok(request)
    }
}

pub(super) fn dispatch_syscall(frame: &mut Context, state: &mut RunState) -> bool {
    state.syscalls += 1;
    let number = frame.registers[SAVED_RAX];
    let argument = frame.registers[SAVED_RDI];
    let result: i64 = match number {
        0 if argument <= u8::MAX.into() => {
            writeln!(Serial, "user: write_byte={argument:#04x}").ok();
            0
        }
        0 => -22,
        1 => {
            state.stop = Some(Slice::Stopped(Outcome::Exit {
                status: argument,
                output: state.output,
            }));
            return true;
        }
        2 => {
            state.output = Some(argument as i64);
            0
        }
        3 => {
            let queued = if state.older_key_waiter {
                None
            } else {
                interrupts::key()
            };
            if let Some(code) = queued {
                i64::from(code)
            } else if state.scheduled {
                // The CPU saved the instruction after INT 0x80. Delivery fills its RAX.
                unsafe { copy_nonoverlapping(frame, state.context, 1) };
                state.stop = Some(Slice::Blocked {
                    tick: interrupts::ticks(),
                    syscalls: state.syscalls,
                });
                return true;
            } else {
                -11
            }
        }
        4 => {
            // These pointers borrow from execute until this user slice ends.
            let memory = unsafe { &*state.memory };
            let flags = frame.registers[SAVED_RDX];
            match ProgramPath::read(memory, state.root, argument, frame.registers[SAVED_RSI]) {
                Ok(path) if state.process_calls => {
                    return state.stop_at_syscall(
                        frame,
                        Slice::File(FileCall::Open(path, flags), state.ticks_left),
                    );
                }
                Ok(_) => -2,
                Err(error) => error,
            }
        }
        5 | 10 if state.process_calls => {
            let files = unsafe { &*state.files };
            let address = frame.registers[SAVED_RSI];
            let length = frame.registers[SAVED_RDX];
            let operation = if number == 5 {
                Operation::Read
            } else {
                Operation::Write
            };
            match files.pipe_end(argument) {
                Some(end) if end.operation == operation => {
                    return state.stop_at_syscall(
                        frame,
                        Slice::Pipe(pipe::Call::Transfer(Request {
                            end,
                            address,
                            length,
                        })),
                    );
                }
                None if number == 5 => {
                    let read = FileRead {
                        fd: argument,
                        address,
                        length,
                    };
                    return state.stop_at_syscall(
                        frame,
                        Slice::File(FileCall::Read(read), state.ticks_left),
                    );
                }
                None if number == 10 => {
                    let write = FileRead {
                        fd: argument,
                        address,
                        length,
                    };
                    return state.stop_at_syscall(
                        frame,
                        Slice::File(FileCall::Write(write), state.ticks_left),
                    );
                }
                _ => EBADF,
            }
        }
        6 if state.process_calls => {
            let files = unsafe { &*state.files };
            if files.pipe_end(argument).is_some() {
                return state
                    .stop_at_syscall(frame, Slice::Pipe(pipe::Call::Close(argument as usize)));
            }
            return state.stop_at_syscall(
                frame,
                Slice::File(FileCall::Close(argument), state.ticks_left),
            );
        }
        5 | 6 => EBADF,
        7 | 11 if state.process_calls => {
            let memory = unsafe { &*state.memory };
            let length = frame.registers[SAVED_RSI];
            let inherited = if number == 11 {
                let fd = frame.registers[SAVED_RDX];
                let files = unsafe { &*state.files };
                files
                    .pipe_end(fd)
                    .map(|end| Some((fd as usize, end)))
                    .ok_or(EBADF)
            } else {
                Ok(None)
            };
            match (
                ProgramPath::read(memory, state.root, argument, length),
                inherited,
            ) {
                (Ok(path), Ok(inherited)) => {
                    return state.stop_at_syscall(frame, Slice::Spawn(path, inherited));
                }
                (Err(error), _) | (_, Err(error)) => error,
            }
        }
        8 if state.process_calls => {
            return state.stop_at_syscall(frame, Slice::Wait(argument));
        }
        9 if state.process_calls => {
            return state.stop_at_syscall(frame, Slice::Pipe(pipe::Call::Create(argument)));
        }
        12 if state.process_calls => {
            let memory = unsafe { &*state.memory };
            let request =
                ProgramPath::read(memory, state.root, argument, frame.registers[SAVED_RSI])
                    .and_then(|path| {
                        ExecArgs::read(
                            memory,
                            state.root,
                            frame.registers[SAVED_RDX],
                            frame.registers[SAVED_R10],
                        )
                        .map(|args| (path, args))
                    });
            match request {
                Ok((path, args)) => return state.stop_at_syscall(frame, Slice::Exec(path, args)),
                Err(error) => error,
            }
        }
        13 | 16 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::Vmem(vmem::Call::Map(vmem::Mapping {
                    address: argument,
                    length: frame.registers[SAVED_RSI],
                    prot: frame.registers[SAVED_RDX],
                    shared: number == 16,
                })),
            );
        }
        14 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::Vmem(vmem::Call::Unmap {
                    address: argument,
                    length: frame.registers[SAVED_RSI],
                }),
            );
        }
        15 if state.process_calls => return state.stop_at_syscall(frame, Slice::Fork),
        24 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::Thread {
                    entry: argument,
                    stack: frame.registers[SAVED_RSI],
                    tls: frame.registers[SAVED_RDX],
                },
            )
        }
        25 if state.process_calls => return state.stop_at_syscall(frame, Slice::SetTls(argument)),
        26 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::Vmem(vmem::Call::Protect {
                    address: argument,
                    length: frame.registers[SAVED_RSI],
                    prot: frame.registers[SAVED_RDX],
                }),
            )
        }
        27 if state.process_calls => {
            return state.stop_at_syscall(frame, Slice::ReclaimFile(argument))
        }
        28 if state.process_calls => return state.stop_at_syscall(frame, Slice::SwapOut(argument)),
        30 if state.process_calls => {
            return state.stop_at_syscall(frame, Slice::EnablePressureSwap)
        }
        31 if state.process_calls => {
            return state.stop_at_syscall(frame, Slice::SetReclaimPolicy(argument))
        }
        29 if state.process_calls && frame.registers[SAVED_RSI] <= 1 => {
            return state.stop_at_syscall(
                frame,
                Slice::Vmem(vmem::Call::MapDisk {
                    address: argument,
                    deferred: frame.registers[SAVED_RSI] != 0,
                }),
            )
        }
        22 if state.process_calls => {
            let flags = frame.registers[SAVED_R9];
            if flags > 1 {
                -22
            } else {
                return state.stop_at_syscall(
                    frame,
                    Slice::FileMap {
                        mapping: vmem::Mapping {
                            address: argument,
                            length: frame.registers[SAVED_RSI],
                            prot: frame.registers[SAVED_RDX],
                            shared: flags == 1,
                        },
                        fd: frame.registers[SAVED_R10],
                        offset: frame.registers[SAVED_R8],
                    },
                );
            }
        }
        17..=19 if state.process_calls => {
            if let Ok(value) = u32::try_from(frame.registers[SAVED_RSI]) {
                let request = if number == 17 || number == 19 {
                    Slice::FutexWait {
                        address: argument,
                        expected: value,
                        timeout: (number == 19).then_some(frame.registers[SAVED_RDX]),
                    }
                } else {
                    Slice::FutexWake {
                        address: argument,
                        limit: value,
                    }
                };
                return state.stop_at_syscall(frame, request);
            }
            -22
        }
        20 if state.process_calls => {
            let memory = unsafe { &*state.memory };
            match PollRequest::read(
                memory,
                state.root,
                argument,
                frame.registers[SAVED_RSI],
                frame.registers[SAVED_RDX],
            ) {
                Ok(request) => {
                    return state.stop_at_syscall(frame, Slice::Poll(request));
                }
                Err(error) => error,
            }
        }
        21 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::Dup2 {
                    old: argument,
                    new: frame.registers[SAVED_RSI],
                },
            );
        }
        40..=41 if state.process_calls => {
            let mode = if number == 41 {
                ata::ReadMode::Dma
            } else {
                match frame.registers[SAVED_R10] {
                    0 => ata::ReadMode::Pio,
                    1 => ata::ReadMode::Early,
                    2 => ata::ReadMode::Deferred,
                    3 => ata::ReadMode::Suppress,
                    _ => {
                        frame.registers[SAVED_RAX] = (-22i64) as u64;
                        return false;
                    }
                }
            };
            return state.stop_at_syscall(
                frame,
                Slice::ReadDiskAsync(
                    ata::Read {
                        lba: argument,
                        address: frame.registers[SAVED_RSI],
                        sectors: frame.registers[SAVED_RDX],
                    },
                    mode,
                ),
            );
        }
        #[cfg(smp_scheduler_lab)]
        42 if state.process_calls && argument == 1 => {
            return state.stop_at_syscall(frame, Slice::ObserveDiskGate);
        }
        42 if state.process_calls => return state.stop_at_syscall(frame, Slice::ReleaseDiskGate),
        23 | 43..=47 if state.process_calls => {
            let request = ata::Read {
                lba: argument,
                address: frame.registers[SAVED_RSI],
                sectors: frame.registers[SAVED_RDX],
            };
            let call = match number {
                23 => FileCall::ReadDisk(request),
                43 => FileCall::ReadCachedDisk(request),
                44 => FileCall::WriteDisk(request),
                45 => FileCall::FlushDisk,
                46 => FileCall::CommitDisk(argument),
                47 => FileCall::RecoverDisk,
                _ => unreachable!(),
            };
            return state.stop_at_syscall(frame, Slice::File(call, state.ticks_left));
        }
        32..=38 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::Sync(SyncCall {
                    number,
                    arguments: [
                        argument,
                        frame.registers[SAVED_RSI],
                        frame.registers[SAVED_RDX],
                        frame.registers[SAVED_R10],
                        frame.registers[SAVED_R8],
                    ],
                }),
            );
        }
        39 => interrupts::ticks() as i64,
        48 if state.process_calls => {
            let memory = unsafe { &*state.memory };
            let length = frame.registers[SAVED_RSI];
            match length {
                640 => {
                    let mut pixels = [0u8; 640];
                    if memory
                        .copy_from_user(state.root, argument, &mut pixels)
                        .is_err()
                    {
                        -14
                    } else if pixels.iter().any(|&color| color >= 16) {
                        -22
                    } else {
                        screen::ensure_console_palette();
                        screen::show_console(&pixels);
                        0
                    }
                }
                4096 => {
                    let mut pixels = alloc::vec![0u8; 4096];
                    if memory
                        .copy_from_user(state.root, argument, &mut pixels)
                        .is_err()
                    {
                        -14
                    } else if pixels.iter().any(|&color| color >= 16) {
                        -22
                    } else {
                        screen::ensure_console_palette();
                        let array: &[u8; 4096] = pixels.as_slice().try_into().unwrap();
                        screen::show_raster64(array);
                        0
                    }
                }
                _ => -22,
            }
        }
        49 => i64::from(interrupts::buttons()),
        50 if state.process_calls => {
            let duration = frame.registers[SAVED_RSI];
            if argument == 0 {
                speaker::stop();
                0
            } else if (20..=4000).contains(&argument) && (1..=1000).contains(&duration) {
                speaker::play_timed(argument as u16, duration as u16);
                0
            } else {
                -22
            }
        }
        51 if state.process_calls => {
            let length = frame.registers[SAVED_RSI];
            if length == 0 {
                0
            } else if length > 256 {
                -22
            } else {
                let memory = unsafe { &*state.memory };
                let mut buffer = [0u8; 256];
                let slice = &mut buffer[..length as usize];
                if memory.copy_from_user(state.root, argument, slice).is_err() {
                    -14
                } else if let Ok(text) = core::str::from_utf8(slice) {
                    Serial.write_str(text).ok();
                    length as i64
                } else {
                    -22
                }
            }
        }
        52 if state.process_calls => interrupts::key().map_or(-11, i64::from),
        53..=62 | 64..=70 if state.process_calls => {
            let memory = unsafe { &*state.memory };
            dispatch_storage_syscall(
                number,
                [
                    argument,
                    frame.registers[SAVED_RSI],
                    frame.registers[SAVED_RDX],
                    frame.registers[SAVED_R10],
                    frame.registers[SAVED_R8],
                ],
                memory.root(),
                state.root,
            )
        }
        #[cfg(smp_performance_lab)]
        63 if state.process_calls && crate::smp::performance::enabled() => {
            return state.stop_at_syscall(
                frame,
                Slice::PerformanceMarker {
                    phase: argument,
                    units: frame.registers[SAVED_RSI],
                    checksum: frame.registers[SAVED_RDX],
                },
            );
        }
        71 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::Signal(SignalCall::Kill {
                    pid: argument,
                    signo: frame.registers[SAVED_RSI],
                }),
            );
        }
        72 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::Signal(SignalCall::SigAction {
                    signo: argument,
                    handler: frame.registers[SAVED_RSI],
                    trampoline: frame.registers[SAVED_RDX],
                }),
            );
        }
        73 if state.process_calls => {
            return state.stop_at_syscall(frame, Slice::Signal(SignalCall::SigReturn));
        }
        74 if state.process_calls => buddy::run_kernel_lab().unwrap_or_else(|error| error),
        75 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::File(FileCall::SockListen(argument as u16), state.ticks_left),
            );
        }
        76 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::File(FileCall::SockAccept(argument), state.ticks_left),
            );
        }
        77 if state.process_calls => virtio_net::irq_count() as i64,
        78 if state.process_calls => {
            let memory = unsafe { &*state.memory };
            match ProgramPath::read(memory, state.root, argument, frame.registers[SAVED_RSI]) {
                Ok(path) => {
                    return state.stop_at_syscall(
                        frame,
                        Slice::File(
                            FileCall::DlOpen {
                                path,
                                base: frame.registers[SAVED_RDX],
                            },
                            state.ticks_left,
                        ),
                    );
                }
                Err(error) => error,
            }
        }
        79 if state.process_calls => {
            let memory = unsafe { &*state.memory };
            match ProgramPath::read(
                memory,
                state.root,
                frame.registers[SAVED_RSI],
                frame.registers[SAVED_RDX],
            ) {
                Ok(name) => {
                    return state.stop_at_syscall(
                        frame,
                        Slice::File(
                            FileCall::DlSym {
                                base: argument,
                                name,
                            },
                            state.ticks_left,
                        ),
                    );
                }
                Err(error) => error,
            }
        }
        80 if state.process_calls => {
            return state
                .stop_at_syscall(frame, Slice::File(FileCall::EpollCreate, state.ticks_left));
        }
        81 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::File(
                    FileCall::EpollCtl {
                        epfd: argument,
                        op: frame.registers[SAVED_RSI],
                        target_fd: frame.registers[SAVED_RDX] as u32,
                        events: frame.registers[SAVED_R10] as u16,
                    },
                    state.ticks_left,
                ),
            );
        }
        82 if state.process_calls => {
            let max_events = usize::try_from(frame.registers[SAVED_RDX]).unwrap_or(0);
            let timeout = frame.registers[SAVED_R10] as i64;
            if max_events == 0 || max_events > MAX_POLL_FDS || timeout < -1 {
                -22
            } else {
                let deadline = if timeout == -1 {
                    None
                } else {
                    match interrupts::ticks().checked_add(timeout as u64) {
                        Some(d) => Some(d),
                        None => return false,
                    }
                };
                return state.stop_at_syscall(
                    frame,
                    Slice::EpollWait {
                        epfd: argument,
                        address: frame.registers[SAVED_RSI],
                        max_events,
                        deadline,
                    },
                );
            }
        }
        83 if state.process_calls => {
            return state
                .stop_at_syscall(frame, Slice::File(FileCall::HwIoapicLab, state.ticks_left));
        }
        84 if state.process_calls => {
            let count = usize::try_from(frame.registers[SAVED_RSI]).unwrap_or(0);
            if count == 0 || count > 8 {
                -22
            } else {
                return state.stop_at_syscall(
                    frame,
                    Slice::File(
                        FileCall::GfxComposite {
                            address: argument,
                            count,
                        },
                        state.ticks_left,
                    ),
                );
            }
        }
        85 if state.process_calls => hardware_random_u64(argument) as i64,
        86 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::File(
                    FileCall::SetRlimit {
                        resource: argument,
                        limit: frame.registers[SAVED_RSI],
                    },
                    state.ticks_left,
                ),
            );
        }
        87 if state.process_calls => {
            let memory = unsafe { &*state.memory };
            match ProgramPath::read(
                memory,
                state.root,
                frame.registers[SAVED_RDX],
                frame.registers[SAVED_R10],
            ) {
                Ok(name) => {
                    return state.stop_at_syscall(
                        frame,
                        Slice::File(
                            FileCall::NetDns {
                                server_ip: argument as u32,
                                server_port: frame.registers[SAVED_RSI] as u16,
                                name,
                            },
                            state.ticks_left,
                        ),
                    );
                }
                Err(error) => error,
            }
        }
        88 if state.process_calls => crate::mouse::packed_state(),
        89 if state.process_calls => {
            return state.stop_at_syscall(
                frame,
                Slice::File(FileCall::GfxDesktop { address: argument }, state.ticks_left),
            );
        }
        _ => -38,
    };
    frame.registers[SAVED_RAX] = result as u64;
    false
}

/// Execute VirtIO-Blk (53..=56), QianFS (57..=62), and VirtIO-Net/TCP/HTTP (64..=70)
/// syscalls without needing `&Memory` or the global `RUNTIME` lock. Caller must keep
/// `user_root` pinned and quiesced.
pub(super) fn dispatch_storage_syscall(
    number: u64,
    args: [u64; 5],
    kernel_root: u64,
    user_root: u64,
) -> i64 {
    let [arg0, arg1, arg2, arg3, arg4] = args;
    match number {
        53 => virtio_blk::capacity_sectors()
            .map(|sectors| sectors as i64)
            .unwrap_or_else(|error| error),
        54 => {
            if !(1..=virtio_blk::MAX_SECTORS as u64).contains(&arg2) {
                -22
            } else {
                let bytes = arg2 as usize * virtio_blk::SECTOR_SIZE;
                let mut buf = alloc::vec![0u8; bytes];
                match virtio_blk::read_sectors(arg0, &mut buf) {
                    Ok(()) => match unsafe {
                        Memory::copy_to_pinned_root_writable(kernel_root, user_root, arg1, &buf)
                    } {
                        Ok(()) => bytes as i64,
                        Err(()) => -14,
                    },
                    Err(error) => error,
                }
            }
        }
        55 => {
            if !(1..=virtio_blk::MAX_SECTORS as u64).contains(&arg2) {
                -22
            } else {
                let bytes = arg2 as usize * virtio_blk::SECTOR_SIZE;
                let mut buf = alloc::vec![0u8; bytes];
                if unsafe { Memory::copy_from_pinned_root(kernel_root, user_root, arg1, &mut buf) }
                    .is_err()
                {
                    -14
                } else {
                    match virtio_blk::write_sectors(arg0, &buf) {
                        Ok(()) => bytes as i64,
                        Err(error) => error,
                    }
                }
            }
        }
        56 => virtio_blk::flush().map_or_else(|error| error, |()| 0),
        57 => qfs::mount(arg0 != 0).unwrap_or_else(|error| error),
        58 => match ProgramPath::read_pinned(kernel_root, user_root, arg0, arg1) {
            Ok(path) => qfs::mkdir(path.as_str()).map_or_else(|error| error, |()| 0),
            Err(error) => error,
        },
        59 => {
            if arg3 > qfs::MAX_FILE_BYTES as u64 {
                -28
            } else {
                match ProgramPath::read_pinned(kernel_root, user_root, arg0, arg1) {
                    Ok(path) => {
                        let mut data = alloc::vec![0u8; arg3 as usize];
                        if !data.is_empty()
                            && unsafe {
                                Memory::copy_from_pinned_root(
                                    kernel_root,
                                    user_root,
                                    arg2,
                                    &mut data,
                                )
                            }
                            .is_err()
                        {
                            -14
                        } else {
                            qfs::write_file(path.as_str(), &data)
                                .map(|n| n as i64)
                                .unwrap_or_else(|error| error)
                        }
                    }
                    Err(error) => error,
                }
            }
        }
        60 => {
            let buf_len = (arg3 as usize).min(qfs::MAX_FILE_BYTES);
            match ProgramPath::read_pinned(kernel_root, user_root, arg0, arg1) {
                Ok(path) => {
                    let mut data = alloc::vec![0u8; buf_len];
                    match qfs::read_file(path.as_str(), &mut data) {
                        Ok(n) => {
                            if n == 0
                                || unsafe {
                                    Memory::copy_to_pinned_root_writable(
                                        kernel_root,
                                        user_root,
                                        arg2,
                                        &data[..n],
                                    )
                                }
                                .is_ok()
                            {
                                n as i64
                            } else {
                                -14
                            }
                        }
                        Err(error) => error,
                    }
                }
                Err(error) => error,
            }
        }
        61 => match ProgramPath::read_pinned(kernel_root, user_root, arg0, arg1) {
            Ok(path) => qfs::unlink(path.as_str()).map_or_else(|error| error, |()| 0),
            Err(error) => error,
        },
        62 => {
            let buf_len = (arg3 as usize).min(2048);
            match ProgramPath::read_pinned(kernel_root, user_root, arg0, arg1) {
                Ok(path) => {
                    let mut data = alloc::vec![0u8; buf_len];
                    match qfs::list_dir(path.as_str(), &mut data) {
                        Ok(n) => {
                            if n == 0
                                || unsafe {
                                    Memory::copy_to_pinned_root_writable(
                                        kernel_root,
                                        user_root,
                                        arg2,
                                        &data[..n],
                                    )
                                }
                                .is_ok()
                            {
                                n as i64
                            } else {
                                -14
                            }
                        }
                        Err(error) => error,
                    }
                }
                Err(error) => error,
            }
        }
        64 => net::info().unwrap_or_else(|error| error),
        65 => net::ping(arg0 as u32, arg1 as u16).unwrap_or_else(|error| error),
        66 => {
            let dst_ip = arg0 as u32;
            let src_port = ((arg1 >> 16) & 0xffff) as u16;
            let dst_port = (arg1 & 0xffff) as u16;
            let len = arg3 as usize;
            if len > net::MAX_UDP_PAYLOAD {
                -22
            } else {
                let mut data = alloc::vec![0u8; len];
                if !data.is_empty()
                    && unsafe {
                        Memory::copy_from_pinned_root(kernel_root, user_root, arg2, &mut data)
                    }
                    .is_err()
                {
                    -14
                } else {
                    net::udp_send(dst_ip, src_port, dst_port, &data)
                        .map(|n| n as i64)
                        .unwrap_or_else(|error| error)
                }
            }
        }
        67 => {
            let local_port = arg0 as u16;
            let buf_ptr = arg1;
            let buf_len = (arg2 as usize).min(net::MAX_UDP_PAYLOAD);
            let timeout = arg3;
            let mut data = alloc::vec![0u8; buf_len];
            match net::udp_recv(local_port, &mut data, timeout) {
                Ok(n) => {
                    if n == 0
                        || unsafe {
                            Memory::copy_to_pinned_root_writable(
                                kernel_root,
                                user_root,
                                buf_ptr,
                                &data[..n],
                            )
                        }
                        .is_ok()
                    {
                        n as i64
                    } else {
                        -14
                    }
                }
                Err(error) => error,
            }
        }
        68 => {
            let dst_ip = ((arg0 >> 16) & 0xffff_ffff) as u32;
            let dst_port = (arg0 & 0xffff) as u16;
            let out_ptr = arg3;
            let out_len = (arg4 as usize).min(net::MAX_HTTP_BODY);
            match ProgramPath::read_pinned(kernel_root, user_root, arg1, arg2) {
                Ok(path) => {
                    let mut data = alloc::vec![0u8; out_len];
                    match net::http_get(dst_ip, dst_port, path.as_str(), &mut data) {
                        Ok(n) => {
                            if n == 0
                                || unsafe {
                                    Memory::copy_to_pinned_root_writable(
                                        kernel_root,
                                        user_root,
                                        out_ptr,
                                        &data[..n],
                                    )
                                }
                                .is_ok()
                            {
                                n as i64
                            } else {
                                -14
                            }
                        }
                        Err(error) => error,
                    }
                }
                Err(error) => error,
            }
        }
        69 => {
            let listen_port = arg0 as u16;
            let out_ptr = arg1;
            let out_len = (arg2 as usize).min(net::MAX_HTTP_REQUEST);
            let timeout = arg3;
            let mut data = alloc::vec![0u8; out_len];
            match net::tcp_accept_request(listen_port, &mut data, timeout) {
                Ok(n) => {
                    if n == 0
                        || unsafe {
                            Memory::copy_to_pinned_root_writable(
                                kernel_root,
                                user_root,
                                out_ptr,
                                &data[..n],
                            )
                        }
                        .is_ok()
                    {
                        n as i64
                    } else {
                        -14
                    }
                }
                Err(error) => error,
            }
        }
        70 => {
            let resp_ptr = arg0;
            let resp_len = arg1 as usize;
            if resp_len == 0 || resp_len > net::MAX_HTTP_RESPONSE {
                -22
            } else {
                let mut data = alloc::vec![0u8; resp_len];
                if unsafe {
                    Memory::copy_from_pinned_root(kernel_root, user_root, resp_ptr, &mut data)
                }
                .is_err()
                {
                    -14
                } else {
                    net::tcp_respond_and_close(&data)
                        .map(|n| n as i64)
                        .unwrap_or_else(|error| error)
                }
            }
        }
        _ => -38,
    }
}
