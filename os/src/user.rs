extern crate alloc;

use crate::spin::SpinLock;
use alloc::alloc::{alloc_zeroed, handle_alloc_error, Layout};
use alloc::sync::Arc;
use core::arch::{asm, global_asm};
use core::fmt::Write;
use core::ptr::{addr_of, addr_of_mut, copy_nonoverlapping, null_mut};
#[cfg(smp_scheduler_lab)]
use core::sync::atomic::AtomicU64;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::ata;
use crate::elf::{Elf, STACK_SIZE, STACK_TOP};
use crate::exec_args::ExecArgs;
use crate::files::{FileRead, Files, EBADF};
use crate::memory::{Memory, SwapKey, UserRoot};
use crate::pipe::{self, End, Operation, Request};
use crate::vmem;
use crate::{interrupts, Serial};

global_asm!(
    include_str!("user.S"),
    return_stack = const core::mem::offset_of!(CpuEntry, return_stack),
    syscall_stack = const core::mem::offset_of!(CpuEntry, syscall_stack),
    syscall_rsp = const core::mem::offset_of!(CpuEntry, syscall_rsp),
);

const USER_CODE: u64 = 0x4000_2000;
const USER_STACK: u64 = 0x4000_3000;
const USER_DATA: u64 = 0x4000_4000;
const PAGE: usize = 4096;
const TSS_SIZE: usize = 104;
const SAVED_R10: usize = 5;
const SAVED_R9: usize = 6;
const SAVED_R8: usize = 7;
const SAVED_RDI: usize = 9;
const SAVED_RSI: usize = 10;
const SAVED_RDX: usize = 11;
const SAVED_RAX: usize = 14;
const MAX_PROGRAM_PATH: usize = 256;

#[repr(C, packed)]
struct GdtPointer {
    limit: u16,
    base: u64,
}

#[repr(C, align(16))]
struct KernelStack {
    #[cfg(smp_scheduler_lab)]
    canary: AtomicU64,
    #[cfg(smp_scheduler_lab)]
    bytes: [u8; 16 * 1024 - 8],
    #[cfg(not(smp_scheduler_lab))]
    bytes: [u8; 16 * 1024],
}

#[cfg(smp_scheduler_lab)]
const ENTRY_STACK_CANARY: u64 = 0x5149_414e_454e_5452;

const FS_BASE: u32 = 0xc0000100;
const GS_BASE: u32 = 0xc0000101;
const KERNEL_GS_BASE: u32 = 0xc0000102;

#[repr(C)]
struct CpuEntry {
    self_pointer: *mut Self,
    return_stack: u64,
    syscall_stack: u64,
    syscall_rsp: u64,
    active_run: *mut RunState,
    #[cfg(smp_scheduler_lab)]
    remote_run: *mut RemoteRun,
    gdt: [u64; 7],
    tss: [u8; TSS_SIZE],
    entry_stack: KernelStack,
}

const _: () = assert!(core::mem::offset_of!(CpuEntry, self_pointer) == 0);

const CPU_ENTRY_COUNT: usize = if cfg!(smp_scheduler_lab) { 4 } else { 1 };
static CPU_ENTRIES: AtomicPtr<CpuEntry> = AtomicPtr::new(null_mut());

/// User entry and trap handlers access the slot on their own CPU with a kernel GS base.
unsafe fn current_cpu() -> *mut CpuEntry {
    let entry: *mut CpuEntry;
    asm!("mov {}, gs:[0]", out(reg) entry, options(readonly, nostack, preserves_flags));
    entry
}

extern "C" {
    fn qian_enter_task(context: *const Context, user_root: u64, kernel_root: u64);
    fn qian_user_interrupt();
    fn qian_user_syscall();
    static qian_user_program_start: u8;
    static qian_user_program_end: u8;
    static qian_user_fault_start: u8;
    static qian_user_fault_end: u8;
    static qian_user_write_start: u8;
    static qian_user_write_end: u8;
    static qian_user_execute_start: u8;
    static qian_user_execute_end: u8;
    static qian_user_invalid_opcode_start: u8;
    static qian_user_invalid_opcode_end: u8;
}

pub enum Fault {
    SupervisorRead,
    ReadOnlyWrite,
    NonExecutableJump,
    InvalidOpcode,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Exit {
        status: u64,
        output: Option<i64>,
    },
    Fault {
        vector: u64,
        error: u64,
        rip: u64,
        cr2: Option<u64>,
    },
}

// Shared by the interrupt entry and qian_enter_task. The 15 registers are
// stored in order from R15 down to R8, followed by RBP, RDI, RSI, RDX, RCX, RBX, RAX.
#[repr(C, align(16))]
#[derive(Clone)]
pub(crate) struct Context {
    fx: [u8; 512],
    registers: [u64; 15],
    vector: u64,
    error: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

const _: () = {
    assert!(core::mem::size_of::<Context>() == 688);
    assert!(core::mem::offset_of!(Context, vector) == 632);
    assert!(core::mem::offset_of!(Context, rip) == 648);
    assert!(core::mem::offset_of!(Context, cs) == 656);
};

impl Context {
    pub(crate) unsafe fn set_kernel_resume(frame: *mut Self, rip: u64) {
        unsafe { core::ptr::addr_of_mut!((*frame).rip).write(rip) };
    }

    fn initial(entry: u64, stack: u64) -> Self {
        let mut fx = [0; 512];
        fx[..2].copy_from_slice(&0x037fu16.to_le_bytes());
        fx[24..28].copy_from_slice(&0x1f80u32.to_le_bytes());
        Self {
            fx,
            registers: [0; 15],
            vector: 0,
            error: 0,
            rip: entry,
            cs: 0x23,
            rflags: 0x202,
            rsp: stack,
            ss: 0x1b,
        }
    }
}

/// A saved user frame, containing no reference to a BSP task or its address space.
#[cfg(smp_scheduler_lab)]
pub(crate) struct RemoteContext {
    frame: Context,
    root: u64,
    tls: u64,
    runtime_before_slice: Option<u64>,
    #[cfg(smp_performance_lab)]
    measurement: (u64, u64, u64),
}

#[cfg(smp_scheduler_lab)]
impl RemoteContext {
    pub(crate) fn root(&self) -> u64 {
        self.root
    }

    #[cfg(smp_performance_lab)]
    pub(crate) fn measured(mut self, pid: u64, sequence: u64, ready: u64) -> Self {
        self.measurement = (pid, sequence, ready);
        self
    }
}

#[cfg(smp_scheduler_lab)]
pub(crate) struct RemoteSlice {
    frame: Context,
    quantum: u8,
    remaining: u8,
    entry_stack: u64,
    event: RemoteEvent,
    local_runtime_queries: u64,
}

#[cfg(smp_scheduler_lab)]
impl RemoteSlice {
    pub(crate) fn range_change(&self) -> Option<vmem::RangeChange> {
        let (number, address) = self.syscall()?;
        let length = self.frame.registers[SAVED_RSI];
        match number {
            14 => Some(vmem::RangeChange::Unmap { address, length }),
            26 => Some(vmem::RangeChange::Protect {
                address,
                length,
                prot: self.frame.registers[SAVED_RDX],
            }),
            _ => None,
        }
    }

    pub(crate) fn page_fault(&self) -> Option<(u64, u64)> {
        match self.event {
            RemoteEvent::Fault(Outcome::Fault {
                vector: 14,
                cr2: Some(address),
                error,
                ..
            }) => Some((address, error)),
            _ => None,
        }
    }

    pub(crate) fn swap_out_address(&self) -> Option<u64> {
        self.syscall()
            .filter(|&(number, _)| number == 28)
            .map(|(_, address)| address)
    }

    pub(crate) fn syscall(&self) -> Option<(u64, u64)> {
        matches!(self.event, RemoteEvent::Syscall).then(|| {
            (
                self.frame.registers[SAVED_RAX],
                self.frame.registers[SAVED_RDI],
            )
        })
    }

    pub(crate) fn ticks(&self) -> u8 {
        self.quantum - self.remaining
    }

    pub(crate) fn local_runtime_queries(&self) -> u64 {
        self.local_runtime_queries
    }

    pub(crate) fn entry_stack(&self) -> u64 {
        self.entry_stack
    }

    pub(crate) fn is_preempted(&self) -> bool {
        matches!(self.event, RemoteEvent::Preempted(_))
    }

    pub(crate) fn entry_vector(&self) -> u64 {
        self.frame.vector
    }

    pub(crate) fn entry_cs(&self) -> u64 {
        self.frame.cs
    }

    pub(crate) fn rip(&self) -> u64 {
        self.frame.rip
    }
}

#[cfg(smp_scheduler_lab)]
enum RemoteEvent {
    Syscall,
    Preempted(u64),
    Fault(Outcome),
}

#[cfg(smp_scheduler_lab)]
struct RemoteRun {
    frame: *mut Context,
    quantum: u8,
    remaining: u8,
    entry_stack: u64,
    event: Option<RemoteEvent>,
    runtime_before_slice: Option<u64>,
    local_runtime_queries: u64,
}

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
    Poll(PollRequest),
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

// Keep path staging inline across the interrupt and scheduler boundary.
#[allow(clippy::large_enum_variant)]
pub(crate) enum FileCall {
    Open(ProgramPath),
    Read(FileRead),
    Close(u64),
    ReadDisk(ata::Read),
    ReadCachedDisk(ata::Read),
    WriteDisk(ata::Read),
    FlushDisk,
    CommitDisk(u64),
    RecoverDisk,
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

struct Image {
    space: Arc<AddressSpace>,
    context: Context,
    tls: u64,
}

struct AddressSpace {
    root: UserRoot,
    regions: SpinLock<vmem::Regions>,
}

impl Image {
    fn release(self, memory: &mut Memory, pid: u64) {
        if let Some(space) = Arc::into_inner(self.space) {
            #[cfg(smp_scheduler_lab)]
            crate::smp::address_space::unregister(space.root.physical_address());
            memory.release_user_root(space.root);
            space.regions.into_inner().release(memory, pid);
        }
    }

    fn from_elf(
        memory: &mut Memory,
        bytes: &[u8],
        args: Option<&ExecArgs>,
    ) -> Result<Self, &'static str> {
        let elf = Elf::parse(bytes)?;
        Self::load(memory, elf.entry(), |memory, root| {
            for segment in elf.segments() {
                let end = segment.address + segment.memory_size;
                let file_end = segment.address + segment.bytes.len() as u64;
                let mut page = segment.address & !(PAGE as u64 - 1);
                while page < end {
                    let pointer =
                        memory.map_user_page(root, page, segment.writable, segment.executable)?;
                    let start = page.max(segment.address);
                    let copy_end = (page + PAGE as u64).min(file_end);
                    if start < copy_end {
                        let first = (start - segment.address) as usize;
                        let last = (copy_end - segment.address) as usize;
                        let bytes = &segment.bytes[first..last];
                        unsafe {
                            copy_nonoverlapping(
                                bytes.as_ptr(),
                                pointer.add((start - page) as usize),
                                bytes.len(),
                            );
                        }
                    }
                    page += PAGE as u64;
                }
            }
            memory.map_user_page(root, STACK_TOP - STACK_SIZE, true, false)?;
            match args {
                Some(args) => args.write_stack(memory, root),
                None => Ok(STACK_TOP),
            }
        })
    }

    fn load(
        memory: &mut Memory,
        entry: u64,
        map: impl FnOnce(&mut Memory, &UserRoot) -> Result<u64, &'static str>,
    ) -> Result<Self, &'static str> {
        let root = memory.create_user_root()?;
        match map(memory, &root) {
            Ok(stack) => Ok(Self {
                space: Arc::new(AddressSpace {
                    root,
                    regions: SpinLock::new(vmem::Regions::default()),
                }),
                context: Context::initial(entry, stack),
                tls: 0,
            }),
            Err(error) => {
                memory.release_user_root(root);
                Err(error)
            }
        }
    }
}

pub(crate) struct Task {
    image: Image,
    output: Option<i64>,
    syscalls: u64,
    pub(crate) cpu_ticks: u64,
    files: Files,
}

impl Task {
    pub fn new(memory: &mut Memory, body: &[u8], data: u8) -> Result<Self, &'static str> {
        let image = Image::load(memory, USER_CODE, |memory, root| {
            program(memory, root, body, data)?;
            Ok(USER_STACK + PAGE as u64)
        })?;
        Ok(Self::from_image(image))
    }

    pub(crate) fn from_elf(memory: &mut Memory, bytes: &[u8]) -> Result<Self, &'static str> {
        Image::from_elf(memory, bytes, None).map(Self::from_image)
    }

    fn from_image(image: Image) -> Self {
        Self {
            image,
            output: None,
            syscalls: 0,
            cpu_ticks: 0,
            files: Files::default(),
        }
    }

    pub(crate) fn replace_elf(
        &mut self,
        memory: &mut Memory,
        pid: u64,
        bytes: &[u8],
        args: &ExecArgs,
    ) -> Result<(), &'static str> {
        let new_image = Image::from_elf(memory, bytes, Some(args))?;
        let old_image = core::mem::replace(&mut self.image, new_image);
        self.output = None;
        old_image.release(memory, pid);
        Ok(())
    }

    pub(crate) fn fork(&self, memory: &mut Memory) -> Result<(Self, usize), &'static str> {
        let (root, shared) = memory.fork_user_root(self.user_root())?;
        let mut context = self.image.context.clone();
        context.registers[SAVED_RAX] = 0;
        let image = Image {
            space: Arc::new(AddressSpace {
                root,
                regions: SpinLock::new(self.image.space.regions.lock().fork(memory)),
            }),
            context,
            tls: self.image.tls,
        };
        Ok((
            Self {
                files: self.files.clone(),
                ..Self::from_image(image)
            },
            shared,
        ))
    }

    pub(crate) fn thread(
        &self,
        memory: &Memory,
        entry: u64,
        stack: u64,
        tls: u64,
    ) -> Result<Self, i64> {
        let root = self.user_root();
        if !memory.user_executable(root, entry)
            || !stack.is_multiple_of(16)
            || stack
                .checked_sub(16)
                .is_none_or(|address| memory.check_task_write(root, address, 16).is_err())
            || (stack.saturating_sub(1) / PAGE as u64
                == self.image.context.rsp.saturating_sub(1) / PAGE as u64)
            || !Self::valid_tls(memory, root, tls)
        {
            return Err(-22);
        }
        Ok(Self {
            files: self.files.clone(),
            ..Self::from_image(Image {
                space: Arc::clone(&self.image.space),
                context: Context::initial(entry, stack),
                tls,
            })
        })
    }

    fn valid_tls(memory: &Memory, root: &UserRoot, tls: u64) -> bool {
        tls == 0 || memory.user_page_present(root, tls)
    }

    pub(crate) fn set_tls(&mut self, memory: &Memory, tls: u64) -> i64 {
        if !Self::valid_tls(memory, self.user_root(), tls) {
            return -22;
        }
        self.image.tls = tls;
        0
    }

    pub fn root(&self) -> u64 {
        self.user_root().physical_address()
    }

    pub(crate) fn user_root(&self) -> &UserRoot {
        &self.image.space.root
    }

    pub(crate) fn files_mut(&mut self) -> &mut Files {
        &mut self.files
    }

    pub(crate) fn files(&self) -> &Files {
        &self.files
    }

    pub(crate) fn vmem_call(&mut self, memory: &mut Memory, pid: u64, call: vmem::Call) -> i64 {
        self.image
            .space
            .regions
            .lock()
            .syscall(memory, self.user_root(), pid, call)
    }

    /// The scheduler must retain this root and serialize its changes through ACK.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn begin_live_change(
        &self,
        memory: &mut Memory,
        change: vmem::RangeChange,
    ) -> Result<vmem::LiveRange, i64> {
        unsafe {
            self.image
                .space
                .regions
                .lock()
                .begin_live_change(memory, self.user_root(), change)
        }
    }

    pub(crate) fn futex_key(&self, address: u64) -> Option<vmem::FutexKey> {
        self.image.space.regions.lock().futex_key(address)
    }

    pub(crate) fn swap_out(&self, memory: &mut Memory, disk: &mut ata::Disk, address: u64) -> i64 {
        self.image
            .space
            .regions
            .lock()
            .swap_out(memory, disk, self.user_root(), address)
    }

    pub(crate) fn swap_in(
        &self,
        memory: &mut Memory,
        disk: &mut ata::Disk,
        address: u64,
        error: u64,
    ) -> Option<Result<(), i64>> {
        self.image
            .space
            .regions
            .lock()
            .swap_in(memory, disk, self.user_root(), address, error)
    }

    pub(crate) fn swap_in_permissions(
        &self,
        memory: &Memory,
        key: SwapKey,
        cached: Option<bool>,
    ) -> Option<bool> {
        if self.root() != key.root
            || !memory.swap_key_is_live(key)
            || memory.user_page_present(self.user_root(), key.address)
        {
            return None;
        }
        cached.or_else(|| {
            self.image
                .space
                .regions
                .lock()
                .swap_in_permissions(key.address)
        })
    }

    pub(crate) fn file_page(&self, address: u64) -> Option<(crate::memory::BackingId, usize)> {
        self.image.space.regions.lock().file_page(address)
    }

    pub(crate) fn for_each_file_page_address(
        &self,
        backing: crate::memory::BackingId,
        offset: usize,
        visit: impl FnMut(u64),
    ) {
        self.image
            .space
            .regions
            .lock()
            .file_page_addresses(backing, offset)
            .for_each(visit);
    }

    pub(crate) fn anonymous_swap_candidate(&self, memory: &Memory, exclude: u64) -> Option<u64> {
        let regions = self.image.space.regions.lock();
        let stack = self.image.context.rsp.saturating_sub(1) & !(PAGE as u64 - 1);
        if Arc::strong_count(&self.image.space) != 1 {
            return None;
        }
        let tls = self.image.tls & !(PAGE as u64 - 1);
        memory.anonymous_swap_candidate(self.user_root(), |address| {
            address != exclude
                && address != stack
                && address != tls
                && regions.is_private_anonymous(address)
        })
    }

    pub(crate) fn disk_page(&self, address: u64, error: u64) -> Option<vmem::DiskPage> {
        self.image.space.regions.lock().disk_page(address, error)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn can_swap_out(&self, address: u64) -> bool {
        self.image.space.regions.lock().can_swap_out(address)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn fault_region(&self, address: u64, error: u64) -> Option<vmem::FaultRegion> {
        self.image.space.regions.lock().fault_region(address, error)
    }

    pub(crate) fn resolve_page_fault(
        &self,
        memory: &mut Memory,
        pid: u64,
        address: u64,
        error: u64,
        async_swap: bool,
    ) -> Result<vmem::FaultResolution, &'static str> {
        if memory.resolve_cow_fault(self.user_root(), pid, address, error)? {
            return Ok(vmem::FaultResolution::Mapped);
        }
        self.image.space.regions.lock().commit(
            memory,
            self.user_root(),
            pid,
            address,
            error,
            async_swap,
        )
    }

    pub fn slice(
        &mut self,
        memory: &Memory,
        quantum: u8,
        older_key_waiter: bool,
    ) -> Result<Slice, &'static str> {
        self.run_slice(memory, quantum, older_key_waiter, false)
    }

    pub(crate) fn process_slice(
        &mut self,
        memory: &Memory,
        quantum: u8,
        older_key_waiter: bool,
    ) -> Result<Slice, &'static str> {
        self.run_slice(memory, quantum, older_key_waiter, true)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn remote_context(&self) -> RemoteContext {
        RemoteContext {
            frame: self.image.context.clone(),
            root: self.root(),
            tls: self.image.tls,
            runtime_before_slice: None,
            #[cfg(smp_performance_lab)]
            measurement: (0, 0, 0),
        }
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn concurrent_context(&self) -> RemoteContext {
        RemoteContext {
            runtime_before_slice: Some(self.cpu_ticks),
            ..self.remote_context()
        }
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn complete_remote(
        &mut self,
        memory: &Memory,
        slice: RemoteSlice,
        older_key_waiter: bool,
    ) -> Option<Slice> {
        self.cpu_ticks += u64::from(slice.ticks());
        self.syscalls += slice.local_runtime_queries();
        self.image.context = slice.frame;
        match slice.event {
            RemoteEvent::Preempted(tick) => Some(Slice::Preempted {
                tick,
                rip: self.image.context.rip,
                syscalls: self.syscalls,
            }),
            RemoteEvent::Fault(outcome) => Some(Slice::Stopped(outcome)),
            RemoteEvent::Syscall => {
                // The BSP owns the task, files and memory. Reuse the normal syscall
                // dispatcher after the AP has saved the frame and left this root.
                let mut frame = self.image.context.clone();
                let mut state = RunState {
                    output: self.output,
                    context: &raw mut self.image.context,
                    memory,
                    root: self.root(),
                    files: &raw mut self.files,
                    ticks_left: slice.remaining,
                    syscalls: self.syscalls,
                    scheduled: true,
                    older_key_waiter,
                    process_calls: true,
                    ..RunState::default()
                };
                let stopped = unsafe { dispatch_remote_syscall(&mut frame, &mut state) };
                self.output = state.output;
                self.syscalls = state.syscalls;
                if !stopped {
                    self.image.context = frame;
                }
                state.stop
            }
        }
    }

    fn run_slice(
        &mut self,
        memory: &Memory,
        quantum: u8,
        older_key_waiter: bool,
        process_calls: bool,
    ) -> Result<Slice, &'static str> {
        let mut state = RunState {
            output: self.output,
            syscalls: self.syscalls,
            ticks_left: quantum,
            scheduled: true,
            older_key_waiter,
            process_calls,
            ..RunState::default()
        };
        let result = execute(
            memory,
            &self.image.space.root,
            &mut self.image.context,
            &mut self.files,
            &mut state,
            self.image.tls,
        );
        self.output = state.output;
        self.syscalls = state.syscalls;
        self.cpu_ticks += u64::from(quantum - state.ticks_left);
        result
    }

    pub fn deliver_key(&mut self, code: u8) {
        self.return_syscall(i64::from(code));
    }

    pub(crate) fn return_syscall(&mut self, value: i64) {
        self.image.context.registers[SAVED_RAX] = value as u64;
    }

    pub(crate) fn disk_page_failure(&self, address: u64) -> Outcome {
        let context = &self.image.context;
        Outcome::Fault {
            vector: context.vector,
            error: context.error,
            rip: context.rip,
            cr2: Some(address),
        }
    }

    pub fn release(self, memory: &mut Memory) {
        self.image.release(memory, 0);
    }

    pub(crate) fn release_process(self, memory: &mut Memory, pid: u64) {
        self.image.release(memory, pid);
    }
}

#[derive(Default)]
struct RunState {
    output: Option<i64>,
    stop: Option<Slice>,
    context: *mut Context,
    memory: *const Memory,
    root: u64,
    files: *mut Files,
    ticks_left: u8,
    syscalls: u64,
    scheduled: bool,
    older_key_waiter: bool,
    process_calls: bool,
}

pub fn init() {
    // BSP allocates the entry records before any AP starts. The records have
    // kernel lifetime because GS, GDTR, and TR refer directly into them.
    let layout = Layout::new::<[CpuEntry; CPU_ENTRY_COUNT]>();
    // CpuEntry contains only raw pointers and integers, all valid when zeroed.
    let entries = unsafe { alloc_zeroed(layout) }.cast::<CpuEntry>();
    if entries.is_null() {
        handle_alloc_error(layout);
    }
    CPU_ENTRIES.store(entries, Ordering::Release);
    unsafe { init_cpu(entries) };
    interrupts::install_user_gate(qian_user_interrupt as *const () as usize);
}

/// Initialize on the AP with interrupts disabled, after the BSP installed the user gate.
#[cfg(smp_scheduler_lab)]
pub(crate) unsafe fn init_ap() -> Result<(), &'static str> {
    let apic = (core::arch::x86_64::__cpuid(1).ebx >> 24) as usize;
    if !(1..CPU_ENTRY_COUNT).contains(&apic) {
        return Err("the APIC ID has no user entry slot");
    }
    let entries = CPU_ENTRIES.load(Ordering::Acquire);
    if entries.is_null() {
        return Err("CPU entry storage was not allocated");
    }
    unsafe { init_cpu(entries.add(apic)) };
    Ok(())
}

/// Check the entry stack after its CPU has acknowledged startup or shutdown.
#[cfg(smp_scheduler_lab)]
pub(crate) fn checked_entry_stack(cpu: usize) -> Result<u64, &'static str> {
    let entries = CPU_ENTRIES.load(Ordering::Acquire);
    if entries.is_null() || cpu >= CPU_ENTRY_COUNT {
        return Err("the CPU has no user entry stack");
    }
    // Each core owns its slot. Inspect only the atomic canary, never borrow
    // the stack contents or the neighbouring slots.
    let stack = unsafe { addr_of!((*entries.add(cpu)).entry_stack) };
    if unsafe { (*stack).canary.load(Ordering::Relaxed) } != ENTRY_STACK_CANARY {
        return Err("the CPU entry stack canary changed");
    }
    Ok(stack as u64)
}

unsafe fn write_msr(register: u32, value: u64) {
    asm!(
        "wrmsr",
        in("ecx") register,
        in("eax") value as u32,
        in("edx") (value >> 32) as u32,
        options(nostack, preserves_flags)
    );
}

unsafe fn read_msr(register: u32) -> u64 {
    let low: u32;
    let high: u32;
    asm!(
        "rdmsr",
        in("ecx") register,
        out("eax") low,
        out("edx") high,
        options(nostack, preserves_flags)
    );
    u64::from(high) << 32 | u64::from(low)
}

unsafe fn init_cpu(entry: *mut CpuEntry) {
    // The running kernel selectors keep the same descriptors as the boot GDT.
    let tss = addr_of_mut!((*entry).tss).cast::<u8>();
    let gdt = addr_of_mut!((*entry).gdt);
    let stack_top =
        addr_of!((*entry).entry_stack) as u64 + core::mem::size_of::<KernelStack>() as u64;
    let base = tss as u64;
    let limit = (TSS_SIZE - 1) as u64;
    let tss_low =
        limit | ((base & 0x00ff_ffff) << 16) | (0x89 << 40) | (((base >> 24) & 0xff) << 56);
    let pointer = GdtPointer {
        limit: (core::mem::size_of::<[u64; 7]>() - 1) as u16,
        base: gdt as u64,
    };
    unsafe {
        tss.add(4).cast::<u64>().write_unaligned(stack_top);
        tss.add(102).cast::<u16>().write_unaligned(TSS_SIZE as u16);
        gdt.write([
            0,
            0x00af_9a00_0000_ffff,
            0x00cf_9200_0000_ffff,
            0x00cf_f200_0000_ffff,
            0x00af_fa00_0000_ffff,
            tss_low,
            base >> 32,
        ]);
        asm!("lgdt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags));
        asm!("ltr ax", in("ax") 0x28u16, options(nostack, preserves_flags));
        (*entry).self_pointer = entry;
        (*entry).syscall_stack = stack_top;
        write_msr(GS_BASE, entry as u64);
        write_msr(KERNEL_GS_BASE, 0);
        // SYSCALL enters through the kernel code/data pair.  The user
        // selector is retained in STAR for a future SYSRET experiment, while
        // this lab deliberately returns through the common IRET path.
        write_msr(0xc0000081, (0x23u64 << 48) | (0x08u64 << 32));
        write_msr(0xc0000082, qian_user_syscall as *const () as usize as u64);
        write_msr(0xc0000084, 0x44700);
        let mut efer = read_msr(0xc0000080) | 1;
        if core::arch::x86_64::__cpuid(0x80000001).edx & (1 << 20) != 0 {
            efer |= 1 << 11;
        }
        write_msr(0xc0000080, efer);
        #[cfg(smp_scheduler_lab)]
        (*entry)
            .entry_stack
            .canary
            .store(ENTRY_STACK_CANARY, Ordering::Relaxed);
    }
}

pub(crate) fn program(
    memory: &mut Memory,
    root: &UserRoot,
    body: &[u8],
    value: u8,
) -> Result<(), &'static str> {
    if !(1..=PAGE).contains(&body.len()) {
        return Err("user program does not fit in a page");
    }
    let code = memory.map_user_page(root, USER_CODE, false, true)?;
    memory.map_user_page(root, USER_STACK, true, false)?;
    let data = memory.map_user_page(root, USER_DATA, false, false)?;
    unsafe {
        copy_nonoverlapping(body.as_ptr(), code, body.len());
        data.write(value);
    }
    Ok(())
}

pub(crate) fn run(memory: &Memory, root: &UserRoot) -> Result<Outcome, &'static str> {
    let mut context = Context::initial(USER_CODE, USER_STACK + PAGE as u64);
    let mut files = Files::default();
    let mut state = RunState::default();
    match execute(memory, root, &mut context, &mut files, &mut state, 0)? {
        Slice::Stopped(outcome) => Ok(outcome),
        Slice::Preempted { .. } => Err("a synchronous user program was preempted"),
        Slice::Blocked { .. } => Err("a synchronous user program was blocked"),
        Slice::Spawn(..)
        | Slice::Exec(..)
        | Slice::Fork
        | Slice::Thread { .. }
        | Slice::SetTls(_)
        | Slice::SwapOut(_)
        | Slice::EnablePressureSwap
        | Slice::SetReclaimPolicy(_)
        | Slice::ReclaimFile(_)
        | Slice::Wait(_)
        | Slice::File(..)
        | Slice::Pipe(_)
        | Slice::Vmem(_)
        | Slice::FileMap { .. }
        | Slice::FutexWait { .. }
        | Slice::FutexWake { .. }
        | Slice::Sync(_)
        | Slice::Poll(_)
        | Slice::Dup2 { .. }
        | Slice::ReadDiskAsync(..)
        | Slice::ReleaseDiskGate => Err("a synchronous user program requested process work"),
        #[cfg(smp_scheduler_lab)]
        Slice::ObserveDiskGate => Err("a synchronous user program requested process work"),
        #[cfg(smp_performance_lab)]
        Slice::PerformanceMarker { .. } => Err("a synchronous user program requested process work"),
    }
}

fn execute(
    memory: &Memory,
    root: &UserRoot,
    context: &mut Context,
    files: &mut Files,
    state: &mut RunState,
    tls: u64,
) -> Result<Slice, &'static str> {
    let context = &raw mut *context;
    state.context = context;
    state.memory = memory;
    state.root = root.physical_address();
    state.files = files;
    unsafe {
        let entry = current_cpu();
        if !(*entry).active_run.is_null() {
            return Err("a ring 3 program is already running on this CPU");
        }
        #[cfg(smp_scheduler_lab)]
        if !(*entry).remote_run.is_null() {
            return Err("a remote ring 3 program is already running on this CPU");
        }
        (*entry).active_run = &raw mut *state;
        write_msr(FS_BASE, tls);
        qian_enter_task(context, state.root, memory.root());
        write_msr(FS_BASE, 0);
        (*entry).active_run = null_mut();
    }
    if crate::memory::read_cr3() != memory.root() {
        return Err("return from ring 3 did not restore kernel CR3");
    }
    state
        .stop
        .take()
        .ok_or("user context resumed the kernel without an outcome")
}

/// Run a value-only frame on an initialized CPU.
///
/// # Safety
///
/// Only one CPU may execute a given saved frame at a time. The caller must keep
/// its root and mapped frames live until the CPU returns to the kernel root
/// and synchronize any concurrent mapping changes.
#[cfg(smp_scheduler_lab)]
pub(crate) unsafe fn run_remote(
    mut context: RemoteContext,
    kernel_root: u64,
    quantum: u8,
) -> Result<RemoteSlice, &'static str> {
    let entry = current_cpu();
    if !(*entry).active_run.is_null() || !(*entry).remote_run.is_null() {
        return Err("a ring 3 program is already running on this CPU");
    }
    let mut run = RemoteRun {
        frame: &raw mut context.frame,
        quantum,
        remaining: quantum,
        entry_stack: 0,
        event: None,
        runtime_before_slice: context.runtime_before_slice,
        local_runtime_queries: 0,
    };
    (*entry).remote_run = &raw mut run;
    write_msr(FS_BASE, context.tls);
    #[cfg(smp_performance_lab)]
    let (pid, sequence, ready) = context.measurement;
    #[cfg(smp_performance_lab)]
    crate::smp::performance::event("enter", pid, sequence, context.root);
    #[cfg(smp_performance_lab)]
    if ready != 0 {
        crate::smp::performance::event("resume", pid, sequence, ready);
    }
    qian_enter_task(run.frame, context.root, kernel_root);
    #[cfg(smp_performance_lab)]
    crate::smp::performance::event("stop", pid, sequence, context.root);
    #[cfg(smp_performance_lab)]
    if matches!(&run.event, Some(RemoteEvent::Syscall)) {
        crate::smp::performance::event(
            "syscall",
            pid,
            sequence,
            context.frame.registers[SAVED_RAX],
        );
    }
    write_msr(FS_BASE, 0);
    (*entry).remote_run = null_mut();
    if crate::memory::read_cr3() != kernel_root {
        return Err("return from remote ring 3 did not restore kernel CR3");
    }
    Ok(RemoteSlice {
        frame: context.frame,
        quantum,
        remaining: run.remaining,
        entry_stack: run.entry_stack,
        event: run.event.ok_or("remote ring 3 returned without an event")?,
        local_runtime_queries: run.local_runtime_queries,
    })
}

#[cfg(smp_scheduler_lab)]
unsafe fn dispatch_remote_syscall(frame: &mut Context, state: &mut RunState) -> bool {
    let flags: u64;
    let root: u64;
    // Existing copy-in routines require the calling task's page-table root.
    // Match the local syscall environment while keeping GS and the BSP stack.
    asm!(
        "pushfq",
        "pop {flags}",
        "cli",
        "mov {root}, cr3",
        "mov cr3, {task_root}",
        flags = out(reg) flags,
        root = out(reg) root,
        task_root = in(reg) state.root,
    );
    let stopped = dispatch_syscall(frame, state);
    asm!(
        "mov cr3, {root}",
        "push {flags}",
        "popfq",
        root = in(reg) root,
        flags = in(reg) flags,
    );
    stopped
}

pub(crate) fn built_in_body(
    start: *const u8,
    end: *const u8,
) -> Result<&'static [u8], &'static str> {
    let size = (end as usize)
        .checked_sub(start as usize)
        .filter(|size| (1..=PAGE).contains(size))
        .ok_or("user program does not fit in a page")?;
    // The assembly labels bound one immutable built-in program in kernel rodata.
    Ok(unsafe { core::slice::from_raw_parts(start, size) })
}

pub fn run_native(memory: &mut Memory, code: &[u8]) -> Result<Outcome, &'static str> {
    let initial_pages = memory.available_pages();
    let root = memory.create_user_root()?;
    let result = program(memory, &root, code, 0).and_then(|()| run(memory, &root));
    memory.release_user_root(root);
    if memory.available_pages() != initial_pages {
        return Err("user address-space teardown leaked a page");
    }
    result
}

pub fn verify_isolation(memory: &mut Memory) -> Result<(), &'static str> {
    let initial_pages = memory.available_pages();
    let first = memory.create_user_root()?;
    let result = verify_pair(memory, &first);
    memory.release_user_root(first);
    result?;
    if memory.available_pages() != initial_pages {
        return Err("user address-space teardown leaked a page");
    }
    Ok(())
}

fn verify_pair(memory: &mut Memory, first: &UserRoot) -> Result<(), &'static str> {
    let second = memory.create_user_root()?;
    let result = (|| {
        let start = addr_of!(qian_user_program_start);
        let end = addr_of!(qian_user_program_end);
        let body = built_in_body(start, end)?;
        program(memory, first, body, b'A')?;
        program(memory, &second, body, b'B')?;
        let expected = Outcome::Exit {
            status: 7,
            output: None,
        };
        if run(memory, first)? != expected || run(memory, &second)? != expected {
            return Err("a user program returned an unexpected outcome");
        }
        Ok(())
    })();
    let second_address = second.physical_address();
    memory.release_user_root(second);
    result?;
    writeln!(
        Serial,
        "user: isolated address={USER_DATA:#x} roots={:#x},{second_address:#x} exits=7,7",
        first.physical_address(),
    )
    .ok();
    Ok(())
}

pub fn probe_fault(memory: &mut Memory, fault: Fault) -> Result<Outcome, &'static str> {
    let (start, end, label) = match fault {
        Fault::SupervisorRead => (
            addr_of!(qian_user_fault_start),
            addr_of!(qian_user_fault_end),
            "supervisor address 0x10000",
        ),
        Fault::ReadOnlyWrite => (
            addr_of!(qian_user_write_start),
            addr_of!(qian_user_write_end),
            "read-only address 0x40004000",
        ),
        Fault::NonExecutableJump => (
            addr_of!(qian_user_execute_start),
            addr_of!(qian_user_execute_end),
            "non-executable address 0x40004000",
        ),
        Fault::InvalidOpcode => (
            addr_of!(qian_user_invalid_opcode_start),
            addr_of!(qian_user_invalid_opcode_end),
            "invalid opcode",
        ),
    };
    writeln!(Serial, "user: probing {label}").ok();
    run_native(memory, built_in_body(start, end)?)
}

pub(crate) unsafe fn record_fault(
    vector: u64,
    error: u64,
    rip: u64,
    cr2: Option<u64>,
    frame: *const Context,
) -> bool {
    let Some(state) = (*current_cpu()).active_run.as_mut() else {
        return false;
    };
    // A page fault in a process can resume at the same instruction. Preserve
    // all register state from the interrupt frame before leaving the user root.
    if state.process_calls && vector == 14 {
        copy_nonoverlapping(frame, state.context, 1);
    }
    state.stop = Some(Slice::Stopped(Outcome::Fault {
        vector,
        error,
        rip,
        cr2,
    }));
    true
}

#[cfg(smp_scheduler_lab)]
pub(crate) unsafe fn record_remote_fault(
    vector: u64,
    error: u64,
    rip: u64,
    cr2: Option<u64>,
    frame: *const Context,
) -> bool {
    let Some(run) = (*current_cpu()).remote_run.as_mut() else {
        return false;
    };
    run.stop(
        frame,
        RemoteEvent::Fault(Outcome::Fault {
            vector,
            error,
            rip,
            cr2,
        }),
    );
    true
}

pub(crate) unsafe fn on_user_tick(tick: u64, frame: *const Context) -> bool {
    let entry = current_cpu();
    #[cfg(smp_scheduler_lab)]
    if let Some(run) = (*entry).remote_run.as_mut() {
        if run.remaining == 0 {
            return false;
        }
        run.remaining -= 1;
        if run.remaining == 0 {
            run.stop(frame, RemoteEvent::Preempted(tick));
            return true;
        }
        return false;
    }
    let Some(state) = (*entry).active_run.as_mut() else {
        return false;
    };
    if state.ticks_left == 0 {
        return false;
    }
    state.ticks_left -= 1;
    if state.ticks_left != 0 {
        return false;
    }
    // The interrupt gate excludes another interrupt on this CPU. Copy the
    // entire initialized frame off the CPU-local TSS stack before rescheduling.
    copy_nonoverlapping(frame, state.context, 1);
    state.stop = Some(Slice::Preempted {
        tick,
        rip: (*frame).rip,
        syscalls: state.syscalls,
    });
    true
}

#[no_mangle]
extern "C" fn qian_user_dispatch(frame: *mut Context) -> bool {
    let frame = unsafe { &mut *frame };
    if frame.cs & 3 != 3 {
        frame.registers[SAVED_RAX] = -1_i64 as u64;
        return false;
    }
    // The interrupt gate and SYSCALL FMASK both leave external IRQs masked.
    let entry = unsafe { current_cpu() };
    #[cfg(smp_scheduler_lab)]
    if let Some(run) = unsafe { (*entry).remote_run.as_mut() } {
        // Syscall 37, field 0, reads only the executing task's recorded ticks.
        // Include LAPIC ticks consumed since dispatch before resuming ring 3.
        if frame.registers[SAVED_RAX] == 37 && frame.registers[SAVED_RDI] == 0 {
            if let Some(prior_ticks) = run.runtime_before_slice {
                frame.registers[SAVED_RAX] = prior_ticks + u64::from(run.quantum - run.remaining);
                run.local_runtime_queries += 1;
                return false;
            }
        }
        unsafe { run.stop(frame, RemoteEvent::Syscall) };
        return true;
    }
    if let Some(state) = unsafe { (*entry).active_run.as_mut() } {
        return dispatch_syscall(frame, state);
    }
    frame.registers[SAVED_RAX] = -1_i64 as u64;
    false
}

fn dispatch_syscall(frame: &mut Context, state: &mut RunState) -> bool {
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
            match ProgramPath::read(memory, state.root, argument, frame.registers[SAVED_RSI]) {
                Ok(path) if state.process_calls => {
                    return state.stop_at_syscall(
                        frame,
                        Slice::File(FileCall::Open(path), state.ticks_left),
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
        _ => -38,
    };
    frame.registers[SAVED_RAX] = result as u64;
    false
}

impl RunState {
    fn stop_at_syscall(&mut self, frame: &Context, stop: Slice) -> bool {
        unsafe { copy_nonoverlapping(frame, self.context, 1) };
        self.stop = Some(stop);
        true
    }
}

#[cfg(smp_scheduler_lab)]
impl RemoteRun {
    unsafe fn stop(&mut self, frame: *const Context, event: RemoteEvent) {
        copy_nonoverlapping(frame, self.frame, 1);
        self.entry_stack = frame as u64;
        self.event = Some(event);
    }
}
