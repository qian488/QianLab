use core::arch::{asm, x86_64::__cpuid};
use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile};
#[cfg(smp_scheduler_lab)]
use core::sync::atomic::AtomicU32;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::Serial;

mod backing_map;
mod backings;
mod frames;
mod reclaim;
mod regions;
mod shared;
mod swap;
mod user_io;

#[cfg(smp_scheduler_lab)]
pub(crate) use backing_map::{CopiedDiskFilePage, PreparedDiskFilePage};
use backings::Backings;
pub(crate) use backings::{BackingId, PAGES_PER_BACKING};
pub(crate) use frames::{Frame, FrameAllocator};
pub(crate) use reclaim::ReclaimPolicy;
pub(crate) use regions::PAGE_SIZE;
use regions::{Regions, FIRST_FREE, HANDOFF_SIZE};
use shared::SharedFrames;
pub(crate) use swap::SwapKey;
#[cfg(smp_scheduler_lab)]
pub(crate) use swap::{
    CopiedSwapPage, PreparedSwapOut, PreparedSwapPage, ProbedSwapReclaim, SwapReadFrame,
    SwapReclaimProbe,
};
use swap::{Swapped, SWAP_SLOTS};
#[cfg(smp_scheduler_lab)]
pub(crate) use user_io::{CopiedCowPage, PreparedCowCopy};

const HANDOFF_ADDRESS: usize = 0x5000;
const BOOT_ROOT: u64 = 0x1000;
const DIRECT_BASE: u64 = 0xffff_8000_0000_0000;
pub(crate) const HW_IOAPIC_VADDR: u64 = 0xffff_8080_0000_0000;
pub(crate) const HW_LAPIC_VADDR: u64 = 0xffff_8080_0000_1000;
const HW_ACPI_VADDR: u64 = 0xffff_8080_0000_2000;
pub(crate) const HW_LFB_VADDR: u64 = 0xffff_8080_0020_0000;
const DIRECT_LIMIT: u64 = 1 << 47;
const LARGE_SIZE: u64 = 0x20_0000;
const PAGE_ADDRESS: u64 = 0x000f_ffff_ffff_f000;
const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const UNCACHED: u64 = (1 << 4) | (1 << 3);
const HUGE: u64 = 1 << 7;
const COW: u64 = 1 << 9; // Available to software in a present 4 KiB PTE.
const SHARED: u64 = 1 << 10; // Preserve shared mapping permissions across fork.
const NX: u64 = 1 << 63;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;
const TABLE_COUNT: usize = 16;
const ALIAS_A: u64 = 0x4000_0000;
pub const FAULT_ADDRESS: u64 = ALIAS_A + PAGE_SIZE;
const USER_END: u64 = 0x8000_0000;
const SAMPLE: u64 = 0x5149_414e_4d45_4d31;
pub(crate) const OUT_OF_FRAMES: &str = "physical pages exhausted";

#[repr(C, align(4096))]
#[derive(Clone, Copy)]
struct Table([u64; 512]);

static mut BOOTSTRAP_TABLES: [Table; TABLE_COUNT] = [Table([0; 512]); TABLE_COUNT];
static mut HW_MMIO_PDPT: Table = Table([0; 512]);
static mut HW_MMIO_PD: Table = Table([0; 512]);
static mut HW_MMIO_PT: Table = Table([0; 512]);

pub struct Memory {
    frames: FrameAllocator,
    shared_frames: SharedFrames,
    backings: Backings,
    root: u64,
    tables_used: usize,
    direct_active: bool,
    nx_enabled: bool,
    swap: [Option<Swapped>; SWAP_SLOTS],
    swap_generation: u64,
    swap_read_pin: Option<SwapKey>,
    #[cfg(smp_scheduler_lab)]
    swap_write_pin: Option<usize>,
}

#[derive(Clone, Copy)]
pub(crate) struct CleanupInventory {
    pub(crate) swap_slots: usize,
    pub(crate) swap_pins: usize,
    pub(crate) resident_cache: usize,
}

pub struct UserRoot {
    pml4: Frame,
}

struct UnmappedUserPage {
    data: Frame,
    table: Option<Frame>,
    directory: Option<Frame>,
}

#[cfg(smp_scheduler_lab)]
#[must_use = "retain unmapped user frames until the TLB acknowledgement"]
pub(crate) struct RetiredUserFrames {
    data: [Option<Frame>; PAGES_PER_BACKING],
    tables: [Option<Frame>; 3],
    resident: usize,
}

#[cfg(smp_scheduler_lab)]
impl RetiredUserFrames {
    pub(crate) fn addresses(&self) -> impl Iterator<Item = u64> + '_ {
        self.data
            .iter()
            .chain(&self.tables)
            .flatten()
            .map(|frame| frame.0)
    }

    pub(crate) fn resident(&self) -> usize {
        self.resident
    }
}

#[cfg(smp_scheduler_lab)]
#[must_use = "keep the detached frame reserved until remote TLB acknowledgement"]
pub(crate) struct DetachedUserPage {
    frame: Frame,
    address: u64,
}

#[cfg(smp_scheduler_lab)]
impl DetachedUserPage {
    pub(crate) fn physical_address(&self) -> u64 {
        self.frame.0
    }

    pub(crate) fn address(&self) -> u64 {
        self.address
    }
}

#[cfg(smp_scheduler_lab)]
#[must_use = "install or return the replacement frame"]
pub(crate) struct UserPageReplacement {
    slot: *mut u64,
    old: u64,
    new: Frame,
    address: u64,
}

#[cfg(smp_scheduler_lab)]
impl UserPageReplacement {
    /// # Safety
    /// The caller must retain the root and page tables, and must be the sole
    /// writer to the mapping. The returned frame requires remote invalidation
    /// before it can be released.
    pub(crate) unsafe fn install(self) -> DetachedUserPage {
        let entry = unsafe { AtomicU64::from_ptr(self.slot) };
        let flags = self.old & !(PAGE_ADDRESS | ACCESSED | DIRTY);
        let old = entry.swap(flags | self.new.0, Ordering::AcqRel);
        assert_eq!(old & !(ACCESSED | DIRTY), self.old & !(ACCESSED | DIRTY));
        DetachedUserPage {
            frame: Frame(old & PAGE_ADDRESS),
            address: self.address,
        }
    }
}

impl UserRoot {
    pub fn physical_address(&self) -> u64 {
        self.pml4.0
    }
}

#[cfg(smp_scheduler_lab)]
#[must_use = "publish or release the initialized page"]
pub(crate) struct ZeroedAnonymousPage(Frame);

#[cfg(smp_scheduler_lab)]
impl ZeroedAnonymousPage {
    pub(crate) fn zero(frame: Frame) -> Self {
        // The reserved frame is owned by this request and has no user alias.
        unsafe { direct_pointer(frame.0).write_bytes(0, PAGE_SIZE as usize) };
        Self(frame)
    }
}

pub fn init() -> Result<Memory, &'static str> {
    if read_cr3() != BOOT_ROOT {
        return Err("memory manager already initialized");
    }
    let (physical_limit, nx) = cpu_memory_features()?;
    let handoff =
        unsafe { core::slice::from_raw_parts(HANDOFF_ADDRESS as *const u8, HANDOFF_SIZE) };
    let regions = Regions::parse(handoff, physical_limit)?;
    let mut memory = Memory {
        frames: FrameAllocator::new(regions),
        shared_frames: SharedFrames::default(),
        backings: Backings::default(),
        root: 0,
        tables_used: 0,
        direct_active: false,
        nx_enabled: nx,
        swap: [None; SWAP_SLOTS],
        swap_generation: 0,
        swap_read_pin: None,
        #[cfg(smp_scheduler_lab)]
        swap_write_pin: None,
    };
    memory.root = memory.allocate_table()?.0;
    memory.map(memory.root, 0, 0, WRITABLE | HUGE)?;
    // Each complete 2 MiB block can use a directory entry. Fragments retain their exact 4 KiB bounds.
    for index in 0.. {
        let Some(region) = memory.frames.region(index) else {
            break;
        };
        let mut physical = region.start;
        while physical < region.end {
            let large = physical.is_multiple_of(LARGE_SIZE) && region.end - physical >= LARGE_SIZE;
            let flags = WRITABLE | if large { HUGE } else { 0 };
            memory.map(memory.root, DIRECT_BASE + physical, physical, flags)?;
            physical += if large { LARGE_SIZE } else { PAGE_SIZE };
        }
    }
    // Reserve the two alias slots without mapping a data frame into either.
    memory.walk_to_leaf(memory.root, ALIAS_A, false, false)?;
    let interrupt_flags: u64;
    unsafe {
        asm!("pushfq", "pop {}", "cli", out(reg) interrupt_flags);
        if nx {
            // EFER.NXE allows the process-loader to map data and stacks as non-executable.
            let low: u32;
            let high: u32;
            asm!("rdmsr", in("ecx") 0xc0000080_u32, out("eax") low, out("edx") high);
            asm!("wrmsr", in("ecx") 0xc0000080_u32, in("eax") low | (1 << 11), in("edx") high);
        }
        let cr0: u64;
        asm!("mov {}, cr0", out(reg) cr0);
        asm!("mov cr0, {}", in(reg) cr0 | (1 << 16)); // Supervisor writes respect read-only PTEs.
        write_cr3(memory.root);
        if interrupt_flags & (1 << 9) != 0 {
            asm!("sti");
        }
    }
    memory.direct_active = true;
    if read_cr3() != memory.root {
        return Err("CR3 did not select the kernel page tables");
    }
    Ok(memory)
}

impl Memory {
    /// Clear one user leaf without freeing its data frame or any page tables.
    /// Two tasks may use this root, while the physical frame has one PTE.
    ///
    /// # Safety
    /// The caller must be the sole page-table writer, keep `root` and its page
    /// tables alive, and prevent new dispatches of the root while coordinating
    /// remote invalidation. User mappings use ordinary non-global entries and
    /// CR3 switches must flush them when the root is no longer active.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn smp_detach_user_page(
        &mut self,
        root: &UserRoot,
        address: u64,
    ) -> Result<DetachedUserPage, &'static str> {
        if !address.is_multiple_of(PAGE_SIZE) {
            return Err("SMP detach address is not page-aligned");
        }
        let physical_root = root.physical_address();
        let slot = self
            .user_leaf_slot(physical_root, address, false)
            .ok_or("SMP detach has no user page table")?;
        let entry = unsafe { AtomicU64::from_ptr(slot) };
        let mapped = entry.load(Ordering::Relaxed);
        if mapped & (PRESENT | USER) != PRESENT | USER {
            return Err("SMP detach requires a present user page");
        }
        let frame = mapped & PAGE_ADDRESS;
        if mapped & (COW | SHARED) != 0 || self.shared_frames.contains(frame) {
            return Err("SMP detach requires an exclusively mapped frame");
        }
        // A remote page walk can still update A/D. An atomic exchange clears
        // the whole entry before the runtime publishes the shootdown request.
        entry.swap(0, Ordering::AcqRel);
        if read_cr3() == physical_root {
            invalidate(address);
        }
        Ok(DetachedUserPage {
            frame: Frame(frame),
            address,
        })
    }

    /// # Safety
    /// Every core that could retain the detached translation must already
    /// have acknowledged its invalidation or a flushing switch away from the
    /// root. No kernel alias may still access the frame after this call.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn smp_release_detached_page(&mut self, page: DetachedUserPage) {
        self.smp_release_frame(page.frame.0);
    }

    /// Reserve a new data frame for one existing private page and fill its
    /// first byte before publishing the replacement PTE.
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn smp_prepare_user_replacement(
        &mut self,
        root: &UserRoot,
        address: u64,
        first_byte: u8,
    ) -> Result<UserPageReplacement, &'static str> {
        if !address.is_multiple_of(PAGE_SIZE) {
            return Err("SMP replacement address is not page-aligned");
        }
        let slot = self
            .user_leaf_slot(root.physical_address(), address, false)
            .ok_or("SMP replacement has no user page table")?;
        let old = unsafe { AtomicU64::from_ptr(slot) }.load(Ordering::Relaxed);
        if old & (PRESENT | USER | COW | SHARED) != PRESENT | USER
            || self.shared_frames.contains(old & PAGE_ADDRESS)
        {
            return Err("SMP replacement requires an exclusively mapped frame");
        }
        let new = self.frames.allocate()?;
        unsafe {
            let pointer = direct_pointer(new.0);
            pointer.write_bytes(0, PAGE_SIZE as usize);
            pointer.write(first_byte);
        }
        Ok(UserPageReplacement {
            slot,
            old,
            new,
            address,
        })
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn smp_cancel_user_replacement(&mut self, replacement: UserPageReplacement) {
        self.frames.release(replacement.new);
    }

    /// Map a zeroed control page in both roots and return its physical alias
    /// as a page-aligned pointer. Identical roots use one PTE.
    ///
    /// # Safety
    /// The caller must have exclusive access to both address spaces during
    /// setup. Keep the control page alive for any use of the returned pointer.
    /// While the page is published, use aligned atomic Rust and x86 accesses
    /// of matching sizes for each control word. Distinct words may differ in
    /// width when their byte ranges do not overlap.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn smp_map_shared_control_page(
        &mut self,
        first: &UserRoot,
        second: &UserRoot,
        address: u64,
    ) -> Result<*mut u8, &'static str> {
        if !(ALIAS_A..USER_END).contains(&address) || !address.is_multiple_of(PAGE_SIZE) {
            return Err("SMP control page address outside the private mapping range");
        }
        if !self.nx_enabled {
            return Err("CPU does not support non-executable pages");
        }
        let flags = USER | WRITABLE | NX | SHARED;
        let frame = self.frames.allocate()?;
        let pointer = direct_pointer(frame.0);
        unsafe { pointer.write_bytes(0, PAGE_SIZE as usize) };
        if let Err(error) = self.map(first.physical_address(), address, frame.0, flags) {
            self.frames.release(frame);
            return Err(error);
        }
        if first.physical_address() != second.physical_address() {
            if let Err(error) = self.shared_frames.retain(frame.0) {
                self.unmap_user_page(first, address);
                return Err(error);
            }
            if let Err(error) = self.map(second.physical_address(), address, frame.0, flags) {
                self.release_user_frame(frame);
                self.unmap_user_page(first, address);
                return Err(error);
            }
        }
        if [first.physical_address(), second.physical_address()].contains(&read_cr3()) {
            invalidate(address);
        }
        Ok(pointer)
    }

    /// Return the physical alias of an aligned 64-bit user control word.
    ///
    /// # Safety
    /// Keep the mapping and its frame alive while using the pointer. Once
    /// another core can access the control word, both sides must use aligned
    /// atomic accesses to it of the same width.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn smp_control_word(
        &self,
        root: &UserRoot,
        address: u64,
    ) -> Result<*const AtomicU64, &'static str> {
        if !address.is_multiple_of(core::mem::align_of::<AtomicU64>() as u64) {
            return Err("SMP control word address is not aligned");
        }
        let slot = self
            .user_leaf_slot(root.physical_address(), address, true)
            .ok_or("SMP control word has no user page table")?;
        let entry = unsafe { AtomicU64::from_ptr(slot) }.load(Ordering::Relaxed);
        if entry & (PRESENT | USER | WRITABLE) != PRESENT | USER | WRITABLE {
            return Err("SMP control word requires a writable user page");
        }
        Ok(direct_pointer((entry & PAGE_ADDRESS) + address % PAGE_SIZE).cast())
    }

    pub fn available_pages(&self) -> usize {
        self.frames.available()
    }

    pub(crate) fn cleanup_inventory(&self) -> CleanupInventory {
        CleanupInventory {
            swap_slots: self.swap.iter().flatten().count(),
            swap_pins: usize::from(self.swap_read_pin.is_some()),
            resident_cache: self.backings.resident.len(),
        }
    }

    pub fn root(&self) -> u64 {
        self.root
    }

    /// Map IOAPIC, LAPIC, and optional 2 MiB linear framebuffer BAR0 into PML4 slot 257
    /// (`0xffff_8080_0000_0000`) using static `.bss` page tables so zero physical frames
    /// are consumed from `FrameAllocator`.
    pub(crate) fn map_hw_mmio(&mut self, lfb_phys: Option<u64>) {
        self.map_hw_mmio_addrs(0xfec0_0000, 0xfee0_0000, lfb_phys);
    }

    pub(crate) fn map_hw_mmio_addrs(
        &mut self,
        ioapic_phys: u64,
        lapic_phys: u64,
        lfb_phys: Option<u64>,
    ) {
        let pdpt_phys = (&raw const HW_MMIO_PDPT) as u64;
        let pd_phys = (&raw const HW_MMIO_PD) as u64;
        let pt_phys = (&raw const HW_MMIO_PT) as u64;
        unsafe {
            let pt = (&raw mut HW_MMIO_PT).cast::<u64>();
            pt.add(0)
                .write_volatile((ioapic_phys & PAGE_ADDRESS) | PRESENT | WRITABLE | UNCACHED);
            pt.add(1)
                .write_volatile((lapic_phys & PAGE_ADDRESS) | PRESENT | WRITABLE | UNCACHED);

            let pd = (&raw mut HW_MMIO_PD).cast::<u64>();
            pd.add(0).write_volatile(pt_phys | PRESENT | WRITABLE);
            if let Some(fb) = lfb_phys {
                let aligned = fb & !(LARGE_SIZE - 1);
                pd.add(1)
                    .write_volatile(aligned | PRESENT | WRITABLE | HUGE | (1 << 3));
            }

            let pdpt = (&raw mut HW_MMIO_PDPT).cast::<u64>();
            pdpt.add(0).write_volatile(pd_phys | PRESENT | WRITABLE);

            let entry = pdpt_phys | PRESENT | WRITABLE;
            self.table(self.root).add(257).write_volatile(entry);
            let cur = read_cr3();
            if cur != self.root {
                self.table(cur).add(257).write_volatile(entry);
            }
            write_cr3(cur);
        }
    }

    /// Safely copy up to 4096 bytes from any physical address (including ACPI Reclaimable RAM)
    /// via static PT slots 2..=3 with zero frame allocations.
    pub(crate) fn read_physical_window(&mut self, phys: u64, out: &mut [u8]) {
        let page0 = phys & PAGE_ADDRESS;
        let page1 = page0.saturating_add(PAGE_SIZE);
        let offset = (phys & (PAGE_SIZE - 1)) as usize;
        let len = out.len().min((PAGE_SIZE as usize) * 2 - offset);
        self.map_hw_mmio(None);
        unsafe {
            let pt = (&raw mut HW_MMIO_PT).cast::<u64>();
            pt.add(2).write_volatile(page0 | PRESENT | UNCACHED);
            pt.add(3).write_volatile(page1 | PRESENT | UNCACHED);
            invalidate(HW_ACPI_VADDR);
            invalidate(HW_ACPI_VADDR + PAGE_SIZE);
            core::ptr::copy_nonoverlapping(
                (HW_ACPI_VADDR as *const u8).add(offset),
                out.as_mut_ptr(),
                len,
            );
        }
    }

    pub fn verify_aliases(&mut self) -> Result<(), &'static str> {
        let frame = self.install_aliases()?;
        let result = self.read_aliases_and_unmap_second(&frame);
        self.unmap_kernel_alias(ALIAS_A);
        self.unmap_kernel_alias(FAULT_ADDRESS);
        let physical = frame.0;
        self.frames.release(frame);
        result?;
        let recycled = self.frames.allocate()?;
        let reused = recycled.0 == physical;
        self.frames.release(recycled);
        if !reused {
            return Err("allocator did not reuse the released test frame");
        }
        writeln!(Serial, "memory: recycled frame={physical:#x}").ok();
        Ok(())
    }

    pub fn fault_alias(&mut self) -> Result<(), &'static str> {
        let frame = self.install_aliases()?;
        if let Err(error) = self.read_aliases_and_unmap_second(&frame) {
            self.unmap_kernel_alias(ALIAS_A);
            self.unmap_kernel_alias(FAULT_ADDRESS);
            self.frames.release(frame);
            return Err(error);
        }
        // The exception handler checks CR2 and terminates this dedicated experiment.
        unsafe { asm!("mov rax, [{}]", in(reg) FAULT_ADDRESS, out("rax") _, options(nostack)) };
        self.unmap_kernel_alias(ALIAS_A);
        self.frames.release(frame);
        Err("unmapped alias unexpectedly remained readable")
    }

    pub fn create_user_root(&mut self) -> Result<UserRoot, &'static str> {
        let root = self.allocate_table()?;
        let low = match self.allocate_table() {
            Ok(low) => low,
            Err(error) => {
                self.frames.release(root);
                return Err(error);
            }
        };
        unsafe {
            let kernel_root = self.table(self.root);
            let user_root = self.table(root.0);
            let kernel_low = self.table(kernel_root.read() & PAGE_ADDRESS);
            // User roots share the supervisor identity mapping and RAM direct map.
            self.table(low.0).write(kernel_low.read());
            user_root.write(low.0 | PRESENT | WRITABLE | USER);
            core::ptr::copy_nonoverlapping(kernel_root.add(256), user_root.add(256), 256);
        }
        Ok(UserRoot { pml4: root })
    }

    pub fn map_user_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        writable: bool,
        executable: bool,
    ) -> Result<*mut u8, &'static str> {
        if !(ALIAS_A..USER_END).contains(&address) || !address.is_multiple_of(PAGE_SIZE) {
            return Err("user page address outside the private mapping range");
        }
        if !executable && !self.nx_enabled {
            return Err("CPU does not support non-executable pages");
        }
        let mut flags = USER;
        if writable {
            flags |= WRITABLE;
        }
        if !executable {
            flags |= NX;
        }
        let frame = self.frames.allocate()?;
        let pointer = direct_pointer(frame.0);
        unsafe { pointer.write_bytes(0, PAGE_SIZE as usize) };
        if let Err(error) = self.map(root.physical_address(), address, frame.0, flags) {
            self.frames.release(frame);
            return Err(error);
        }
        if read_cr3() == root.physical_address() {
            invalidate(address);
        }
        Ok(pointer)
    }

    #[cfg(smp_scheduler_lab)]
    pub(crate) fn finish_anonymous_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        writable: Option<bool>,
        ZeroedAnonymousPage(frame): ZeroedAnonymousPage,
    ) -> bool {
        if let Some(writable) = writable.filter(|_| self.nx_enabled) {
            let flags = USER | NX | if writable { WRITABLE } else { 0 };
            if self
                .map(root.physical_address(), address, frame.0, flags)
                .is_ok()
            {
                if read_cr3() == root.physical_address() {
                    invalidate(address);
                }
                return true;
            }
        }
        self.frames.release_cached(frame);
        false
    }

    pub(crate) fn fork_user_root(
        &mut self,
        parent: &UserRoot,
    ) -> Result<(UserRoot, usize), &'static str> {
        let child = self.create_user_root()?;
        let mut shared = 0;
        // Fully build the child tree before changing the parent's permissions.
        // Its private entries are also the rollback log for frame references.
        for (address, parent_slot) in self.private_page_slots(parent) {
            let entry = unsafe { parent_slot.read() };
            let mapped = self
                .walk_to_leaf(child.physical_address(), address, false, true)
                .and_then(|child_slot| {
                    self.shared_frames.retain(entry & PAGE_ADDRESS)?;
                    unsafe { child_slot.write(fork_entry(entry)) };
                    Ok(())
                });
            if let Err(error) = mapped {
                self.release_user_root(child);
                return Err(error);
            }
            shared += 1;
        }
        for (_, slot) in self.private_page_slots(parent) {
            let entry = unsafe { slot.read() };
            let updated = fork_entry(entry);
            if updated != entry {
                unsafe { slot.write(updated) };
            }
        }
        if read_cr3() == parent.physical_address() {
            unsafe { write_cr3(parent.physical_address()) };
        }
        Ok((child, shared))
    }

    fn private_page_slots(&self, root: &UserRoot) -> impl Iterator<Item = (u64, *mut u64)> + use<> {
        let entry = unsafe { self.private_directory_slot(root).read() };
        let directory = (entry & PRESENT != 0).then(|| self.table(entry & PAGE_ADDRESS));
        (0..512)
            .filter_map(move |index| {
                let entry = unsafe { directory?.add(index).read() };
                let table = (entry & PRESENT != 0)
                    .then(|| direct_pointer(entry & PAGE_ADDRESS).cast::<u64>())?;
                Some((index, table))
            })
            .flat_map(|(index, table)| {
                (0..512).filter_map(move |page| {
                    let slot = unsafe { table.add(page) };
                    let entry = unsafe { slot.read() };
                    let address = ALIAS_A + index as u64 * LARGE_SIZE + page as u64 * PAGE_SIZE;
                    (entry & PRESENT != 0).then_some((address, slot))
                })
            })
    }

    unsafe fn private_directory_slot(&self, root: &UserRoot) -> *mut u64 {
        let entry = AtomicU64::from_ptr(self.table(root.physical_address()));
        let low = self.table(entry.load(Ordering::Relaxed) & PAGE_ADDRESS);
        // PDPT slot 0 is shared with the kernel, while slot 1 owns user mappings.
        low.add(1)
    }

    pub(crate) fn user_page_present(&self, root: &UserRoot, address: u64) -> bool {
        self.user_leaf(root.physical_address(), address, false)
            .is_some()
    }

    /// Read a naturally aligned futex word through the direct map. The
    /// caller must keep the backing and mapping stable for the atomic read.
    #[cfg(smp_scheduler_lab)]
    pub(crate) fn read_futex_word(&self, root: &UserRoot, address: u64) -> Result<u32, ()> {
        if !address.is_multiple_of(core::mem::align_of::<AtomicU32>() as u64) {
            return Err(());
        }
        let physical = self.user_frame(root, address).ok_or(())?;
        let word = direct_pointer(physical + address % PAGE_SIZE).cast::<u32>();
        Ok(unsafe { AtomicU32::from_ptr(word) }.load(Ordering::Acquire))
    }

    pub(crate) fn user_frame(&self, root: &UserRoot, address: u64) -> Option<u64> {
        let slot = self.user_leaf(root.physical_address(), address, false)?;
        Some(unsafe { slot.read() } & PAGE_ADDRESS)
    }

    pub(crate) fn anonymous_swap_candidate(
        &self,
        root: &UserRoot,
        allowed: impl Fn(u64) -> bool,
    ) -> Option<u64> {
        self.private_page_slots(root).find_map(|(address, slot)| {
            let entry = unsafe { slot.read() };
            (entry & (USER | COW | SHARED) == USER
                && !self.shared_frames.contains(entry & PAGE_ADDRESS)
                && allowed(address))
            .then_some(address)
        })
    }

    pub(crate) fn user_executable(&self, root: &UserRoot, address: u64) -> bool {
        self.pte_flags(root, address)
            .is_some_and(|flags| flags & NX == 0)
    }

    pub(crate) fn pte_flags(&self, root: &UserRoot, address: u64) -> Option<u64> {
        let slot = self.user_leaf(root.physical_address(), address, false)?;
        Some(unsafe { slot.read() } & !PAGE_ADDRESS)
    }

    pub(crate) fn clear_accessed_dirty(&mut self, root: &UserRoot, address: u64) -> bool {
        let Some(slot) = self.user_leaf(root.physical_address(), address, false) else {
            return false;
        };
        unsafe { slot.write(slot.read() & !(ACCESSED | DIRTY)) };
        if read_cr3() == root.physical_address() {
            invalidate(address);
        }
        true
    }

    pub(crate) fn set_user_writable(
        &mut self,
        root: &UserRoot,
        address: u64,
        writable: bool,
    ) -> bool {
        let Some(slot) = self.user_leaf_slot(root.physical_address(), address, false) else {
            return false;
        };
        let entry = unsafe { AtomicU64::from_ptr(slot) };
        // A page walk can set A/D while the syscall updates protection.
        // Retry with the current entry so those bits survive the update.
        let updated = entry.try_update(Ordering::AcqRel, Ordering::Relaxed, |old| {
            if old & (PRESENT | USER) != PRESENT | USER {
                return None;
            }
            let permissions = if !writable {
                0
            } else if old & SHARED == 0 && self.shared_frames.contains(old & PAGE_ADDRESS) {
                COW
            } else {
                WRITABLE
            };
            Some((old & !(WRITABLE | COW)) | permissions)
        });
        if updated.is_err() {
            return false;
        }
        if read_cr3() == root.physical_address() {
            invalidate(address);
        }
        true
    }

    pub(crate) fn unmap_user_page(&mut self, root: &UserRoot, address: u64) -> bool {
        let Some(page) = self.detach_user_page(root, address, None) else {
            return false;
        };
        self.release_unmapped_user_page(root, address, page);
        true
    }

    fn release_unmapped_user_page(
        &mut self,
        root: &UserRoot,
        address: u64,
        page: UnmappedUserPage,
    ) {
        if read_cr3() == root.physical_address() {
            invalidate(address);
        }
        self.release_user_frame(page.data);
        for frame in [page.table, page.directory].into_iter().flatten() {
            self.frames.release(frame);
        }
    }

    /// # Safety
    /// The caller must serialize page-table writers, retain the root and
    /// prevent redispatch while coordinating remote invalidation.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn detach_user_range(
        &mut self,
        root: &UserRoot,
        start: u64,
        end: u64,
    ) -> RetiredUserFrames {
        // At most 64 consecutive leaves can span two tables. Both tables
        // are beneath the one private page directory of this user root.
        const { assert!(PAGES_PER_BACKING <= 512) };
        assert!(end - start <= PAGES_PER_BACKING as u64 * PAGE_SIZE);
        let mut retired = RetiredUserFrames {
            data: [const { None }; PAGES_PER_BACKING],
            tables: [const { None }; 3],
            resident: 0,
        };
        let mut table_count = 0;
        for address in (start..end).step_by(PAGE_SIZE as usize) {
            if let Some(page) = self.detach_user_page(root, address, None) {
                retired.data[retired.resident] = Some(page.data);
                retired.resident += 1;
                for frame in [page.table, page.directory].into_iter().flatten() {
                    retired.tables[table_count] = Some(frame);
                    table_count += 1;
                }
            }
        }
        retired
    }

    /// # Safety
    /// Every CPU must have invalidated this range or flushed the user root.
    #[cfg(smp_scheduler_lab)]
    pub(crate) unsafe fn release_retired_user_frames(&mut self, retired: RetiredUserFrames) {
        for frame in retired.data.into_iter().flatten() {
            self.release_user_frame(frame);
        }
        for frame in retired.tables.into_iter().flatten() {
            self.frames.release(frame);
        }
    }

    fn detach_user_page(
        &self,
        root: &UserRoot,
        address: u64,
        clean_cache_frame: Option<u64>,
    ) -> Option<UnmappedUserPage> {
        assert!((ALIAS_A..USER_END).contains(&address) && address.is_multiple_of(PAGE_SIZE));
        let (mask, required) = if clean_cache_frame.is_some() {
            (PRESENT | USER | HUGE, PRESENT | USER)
        } else {
            (PRESENT, PRESENT)
        };
        unsafe {
            // The root and its low PDPT keep the shared supervisor mapping. Only
            // detach page tables owned by the PDPT's private user slot.
            let directory_slot = AtomicU64::from_ptr(self.private_directory_slot(root));
            let directory_entry = directory_slot.load(Ordering::Relaxed);
            if directory_entry & mask != required {
                return None;
            }
            let directory_frame = directory_entry & PAGE_ADDRESS;
            let directory = self.table(directory_frame);
            let table_slot = AtomicU64::from_ptr(directory.add(page_index(address, 21)));
            let table_entry = table_slot.load(Ordering::Relaxed);
            if table_entry & mask != required {
                return None;
            }
            let table_frame = table_entry & PAGE_ADDRESS;
            let table = self.table(table_frame);
            let leaf = AtomicU64::from_ptr(table.add(page_index(address, 12)));
            if let Some(frame) = clean_cache_frame {
                // The caller holds a quiesced root, so the validated leaf
                // remains stable until the following detach.
                let entry = leaf.load(Ordering::Relaxed);
                if entry & (PAGE_ADDRESS | PRESENT | USER | DIRTY) != frame | PRESENT | USER {
                    return None;
                }
                #[cfg(smp_performance_lab)]
                crate::smp::performance::event("file-reclaim-selected", 0, frame, 1);
            }
            let entry = leaf.swap(0, Ordering::AcqRel);
            if entry & PRESENT == 0 {
                return None;
            }
            let mut removed = UnmappedUserPage {
                data: Frame(entry & PAGE_ADDRESS),
                table: None,
                directory: None,
            };
            if table_empty(table) {
                // Remove parent links before invalidation so a post-ACK
                // page walk cannot recache a link about to be reclaimed.
                table_slot.swap(0, Ordering::AcqRel);
                removed.table = Some(Frame(table_frame));
                if table_empty(directory) {
                    directory_slot.swap(0, Ordering::AcqRel);
                    removed.directory = Some(Frame(directory_frame));
                }
            }
            Some(removed)
        }
    }

    fn user_leaf(&self, root: u64, address: u64, writable: bool) -> Option<*mut u64> {
        let slot = self.user_leaf_slot(root, address, writable)?;
        let entry = unsafe { slot.read() };
        (entry & (PRESENT | USER) == (PRESENT | USER)).then_some(slot)
    }

    fn user_leaf_slot(&self, root: u64, address: u64, writable: bool) -> Option<*mut u64> {
        if root == self.root {
            return None;
        }
        // The caller uses the active root or serializes page-table writers.
        unsafe { walk_user_leaf_slot(root, address, writable) }
    }

    pub fn activate_kernel_root(&self) {
        unsafe { write_cr3(self.root) };
    }

    pub fn release_user_root(&mut self, root: UserRoot) {
        self.release_swap_range(root.physical_address(), ALIAS_A, USER_END);
        if read_cr3() == root.physical_address() {
            self.activate_kernel_root();
        }
        unsafe {
            let low = self.table(root.physical_address()).read() & PAGE_ADDRESS;
            // Only PDPT slot 1 owns private mappings. Slot 0 is shared with the kernel.
            let private = self.private_directory_slot(&root).read();
            if private & PRESENT != 0 {
                self.release_subtree(private & PAGE_ADDRESS, 2);
            }
            self.frames.release(Frame(low));
        }
        self.frames.release(root.pml4);
    }

    unsafe fn release_subtree(&mut self, physical: u64, levels: usize) {
        let table = self.table(physical);
        for index in 0..512 {
            let entry = table.add(index).read();
            if entry & PRESENT != 0 {
                let child = entry & PAGE_ADDRESS;
                if levels == 1 {
                    self.release_user_frame(Frame(child));
                } else {
                    self.release_subtree(child, levels - 1);
                }
            }
        }
        self.frames.release(Frame(physical));
    }

    fn release_user_frame(&mut self, frame: Frame) {
        if self.shared_frames.release(frame.0) {
            self.frames.release(frame);
        }
    }

    fn install_aliases(&mut self) -> Result<Frame, &'static str> {
        if read_cr3() != self.root {
            return Err("kernel aliases require the kernel page tables");
        }
        let first = self.walk_to_leaf(self.root, ALIAS_A, false, false)?;
        let second = self.walk_to_leaf(self.root, FAULT_ADDRESS, false, false)?;
        if unsafe { first.read() | second.read() } & PRESENT != 0 {
            return Err("kernel alias already mapped");
        }
        let frame = self.frames.allocate()?;
        unsafe {
            first.write(frame.0 | PRESENT | WRITABLE);
            second.write(frame.0 | PRESENT | WRITABLE);
        }
        invalidate(ALIAS_A);
        invalidate(FAULT_ADDRESS);
        Ok(frame)
    }

    fn read_aliases_and_unmap_second(&mut self, frame: &Frame) -> Result<(), &'static str> {
        let first = ALIAS_A as *mut u64;
        let second = FAULT_ADDRESS as *const u64;
        let direct = direct_pointer(frame.0) as *const u64;
        unsafe { write_volatile(first, SAMPLE) };
        if unsafe { read_volatile(second) != SAMPLE || read_volatile(direct) != SAMPLE } {
            return Err("aliases and direct map disagree");
        }
        self.unmap_kernel_alias(FAULT_ADDRESS);
        if unsafe { read_volatile(first) } != SAMPLE {
            return Err("first alias failed after unmapping the second");
        }
        writeln!(
            Serial,
            "memory: alias frame={:#x} a={ALIAS_A:#x} b={FAULT_ADDRESS:#x} value={SAMPLE:#x}",
            frame.0
        )
        .ok();
        Ok(())
    }

    fn unmap_kernel_alias(&mut self, address: u64) {
        let entry = self
            .walk_to_leaf(self.root, address, false, false)
            .expect("kernel alias tables were allocated at startup");
        unsafe { entry.write(0) };
        invalidate(address);
    }

    fn allocate_table(&mut self) -> Result<Frame, &'static str> {
        let frame = if self.direct_active {
            self.frames.allocate()?
        } else {
            if self.tables_used == TABLE_COUNT {
                return Err("bootstrap page-table pool exhausted");
            }
            let address = unsafe {
                (&raw mut BOOTSTRAP_TABLES)
                    .cast::<Table>()
                    .add(self.tables_used)
            };
            self.tables_used += 1;
            Frame(address as u64)
        };
        unsafe { self.table(frame.0).write_bytes(0, 512) };
        Ok(frame)
    }

    fn table(&self, physical: u64) -> *mut u64 {
        table_pointer(physical)
    }

    fn map(
        &mut self,
        root: u64,
        address: u64,
        physical: u64,
        flags: u64,
    ) -> Result<(), &'static str> {
        let entry = self.walk_to_leaf(root, address, flags & HUGE != 0, flags & USER != 0)?;
        unsafe {
            if entry.read() & PRESENT != 0 {
                return Err("virtual address already mapped");
            }
            entry.write(physical | PRESENT | flags);
        }
        Ok(())
    }

    fn walk_to_leaf(
        &mut self,
        root: u64,
        address: u64,
        huge: bool,
        user: bool,
    ) -> Result<*mut u64, &'static str> {
        let shifts = [39, 30, 21];
        let count = if huge { 2 } else { 3 };
        let mut table = self.table(root);
        let mut allocated = [(core::ptr::null_mut::<u64>(), 0); 3];
        let mut created = 0;
        let mut permissions = PRESENT | WRITABLE;
        if user {
            permissions |= USER;
        }
        for shift in &shifts[..count] {
            let slot = unsafe { table.add(page_index(address, *shift)) };
            let mut entry = unsafe { slot.read() };
            if entry & PRESENT == 0 {
                let frame = match self.allocate_table() {
                    Ok(frame) => frame,
                    Err(error) => {
                        if self.direct_active {
                            for &(parent, _) in allocated[..created].iter().rev() {
                                unsafe { parent.write(0) };
                            }
                            if created != 0 && read_cr3() == root {
                                invalidate(address);
                            }
                            for &(_, page) in allocated[..created].iter().rev() {
                                self.frames.release(Frame(page));
                            }
                        }
                        return Err(error);
                    }
                };
                allocated[created] = (slot, frame.0);
                created += 1;
                entry = frame.0 | permissions;
                unsafe { slot.write(entry) };
            } else if entry & HUGE != 0 || (user && entry & USER == 0) {
                return Err("virtual address conflicts with an existing mapping");
            }
            table = self.table(entry & PAGE_ADDRESS);
        }
        let shift = if huge { 21 } else { 12 };
        Ok(unsafe { table.add(page_index(address, shift)) })
    }
}

/// The root and all linked page tables must remain valid during the walk.
unsafe fn walk_user_leaf_slot(root: u64, address: u64, writable: bool) -> Option<*mut u64> {
    let table = unsafe { walk_user_leaf_table(root, address, writable)? };
    Some(unsafe { table_pointer(table).add(page_index(address, 12)) })
}

/// The root and all linked page tables must remain valid during the walk.
unsafe fn walk_user_leaf_table(root: u64, address: u64, writable: bool) -> Option<u64> {
    if !(ALIAS_A..USER_END).contains(&address) {
        return None;
    }
    let required = PRESENT | USER | if writable { WRITABLE } else { 0 };
    let mut physical = root;
    for shift in [39, 30, 21] {
        let entry =
            unsafe { AtomicU64::from_ptr(table_pointer(physical).add(page_index(address, shift))) }
                .load(Ordering::Relaxed);
        if entry & required != required || entry & HUGE != 0 {
            return None;
        }
        physical = entry & PAGE_ADDRESS;
    }
    Some(physical)
}

/// The physical table must belong to a quiesced root retained by the caller.
#[cfg(smp_scheduler_lab)]
unsafe fn leaf_in_table<'a>(table: u64, address: u64) -> &'a AtomicU64 {
    unsafe { AtomicU64::from_ptr(table_pointer(table).add(page_index(address, 12))) }
}

fn table_pointer(physical: u64) -> *mut u64 {
    if physical < FIRST_FREE {
        physical as *mut u64
    } else {
        direct_pointer(physical).cast()
    }
}

fn page_index(address: u64, shift: u64) -> usize {
    ((address >> shift) & 0x1ff) as usize
}

fn fork_entry(entry: u64) -> u64 {
    if entry & (WRITABLE | SHARED) == WRITABLE {
        (entry & !WRITABLE) | COW
    } else {
        entry
    }
}

unsafe fn table_empty(table: *mut u64) -> bool {
    (0..512)
        .all(|index| AtomicU64::from_ptr(table.add(index)).load(Ordering::Relaxed) & PRESENT == 0)
}

fn direct_pointer(physical: u64) -> *mut u8 {
    (DIRECT_BASE + physical) as *mut u8
}

fn cpu_memory_features() -> Result<(u64, bool), &'static str> {
    let extended = __cpuid(0x8000_0000).eax;
    if extended < 0x8000_0008 {
        return Err("CPU physical address width unavailable");
    }
    let physical_bits = __cpuid(0x8000_0008).eax & 0xff;
    if !(32..=52).contains(&physical_bits) {
        return Err("unsupported CPU physical address width");
    }
    let nx = __cpuid(0x8000_0001).edx & (1 << 20) != 0;
    Ok(((1_u64 << physical_bits).min(DIRECT_LIMIT), nx))
}

pub(crate) fn read_cr3() -> u64 {
    let root;
    unsafe { asm!("mov {}, cr3", out(reg) root, options(nostack, preserves_flags)) };
    root
}

/// Reload the current address-space root, flushing all non-global TLB entries.
/// QianOS does not enable PCID or global user mappings.
#[cfg(smp_scheduler_lab)]
pub(crate) fn reload_cr3() {
    let root = read_cr3();
    unsafe { write_cr3(root) };
}

unsafe fn write_cr3(root: u64) {
    asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
}

fn invalidate(address: u64) {
    unsafe { asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags)) };
}
