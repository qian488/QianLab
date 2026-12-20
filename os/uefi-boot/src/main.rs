//! Pure `#![no_std]` x86-64 UEFI (OVMF) Chain-Bootloader for QianOS.
//!
//! Zero external crates:
//! 1. Discovers UEFI GOP linear framebuffer & ACPI 2.0 RSDP (XSDT -> MADT).
//! 2. Loads `\EFI\BOOT\QIANOS.BIN` (the exact same main `qian-kernel-lab` binary!)
//!    from the EFI System Partition via `EFI_SIMPLE_FILE_SYSTEM_PROTOCOL`.
//! 3. Calls `GetMemoryMap` + `ExitBootServices`.
//! 4. Translates UEFI MemoryMap into QianOS's `QMMP\x01\x00` E820 handoff at `0x5000`
//!    and writes UEFI BootInfo `QUBI\x01\x00` (RSDP + GOP) at `0x5a00`.
//! 5. Installs a 64-bit GDT (`0x08` code / `0x10` data), builds `BOOT_ROOT = 0x1000`
//!    identity page tables (`0..1 GiB`), copies `QIANOS.BIN` to `0x0010_0000`,
//!    loads `CR3 = 0x1000`, and far-jumps `0x08:0x0010_0000` into `qian-kernel-lab`!

#![no_std]
#![no_main]

use core::arch::asm;
use core::ffi::c_void;
use core::fmt::{self, Write};
use core::panic::PanicInfo;
use core::ptr::{copy_nonoverlapping, write_bytes, write_volatile};

const COM1: u16 = 0x3f8;
const KERNEL_LOAD_ADDR: usize = 0x0010_0000;
const KERNEL_MAX_BYTES: usize = 896 * 1024;
const BOOT_ROOT_ADDR: usize = 0x1000;
const GDT_ADDR: usize = 0x4800;
const HANDOFF_E820_ADDR: usize = 0x5000;
const HANDOFF_UEFI_ADDR: usize = 0x5a00;
const MAX_E820_ENTRIES: usize = 64;

struct Serial;

#[inline]
unsafe fn outb(port: u16, val: u8) {
    asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags));
}

#[inline]
unsafe fn inb(port: u16) -> u8 {
    let v: u8;
    asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack, preserves_flags));
    v
}

#[inline]
unsafe fn outw(port: u16, val: u16) {
    asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack, preserves_flags));
}

fn serial_init() {
    unsafe {
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x80);
        outb(COM1, 0x03);
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x03);
        outb(COM1 + 2, 0xc7);
        outb(COM1 + 4, 0x0b);
    }
}

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            unsafe {
                while inb(COM1 + 5) & 0x20 == 0 {}
                outb(COM1, b);
            }
        }
        Ok(())
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct EfiGuid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const EFI_ACPI_20_TABLE_GUID: EfiGuid = EfiGuid {
    data1: 0x8868_e871,
    data2: 0xe4f1,
    data3: 0x11d3,
    data4: [0xbc, 0x22, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81],
};

const EFI_GRAPHICS_OUTPUT_PROTOCOL_GUID: EfiGuid = EfiGuid {
    data1: 0x9042_a9de,
    data2: 0x23dc,
    data3: 0x4a38,
    data4: [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a],
};

const EFI_SIMPLE_FILE_SYSTEM_PROTOCOL_GUID: EfiGuid = EfiGuid {
    data1: 0x964e_5b22,
    data2: 0x6459,
    data3: 0x11d2,
    data4: [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b],
};

#[repr(C)]
struct EfiTableHeader {
    signature: u64,
    revision: u32,
    header_size: u32,
    crc32: u32,
    reserved: u32,
}

#[repr(C)]
struct EfiConfigurationTable {
    vendor_guid: EfiGuid,
    vendor_table: *const c_void,
}

#[repr(C)]
struct EfiSystemTable {
    hdr: EfiTableHeader,
    firmware_vendor: *const u16,
    firmware_revision: u32,
    console_in_handle: *mut c_void,
    con_in: *mut c_void,
    console_out_handle: *mut c_void,
    con_out: *mut c_void,
    std_err_handle: *mut c_void,
    std_err: *mut c_void,
    runtime_services: *mut c_void,
    boot_services: *mut EfiBootServices,
    number_of_table_entries: usize,
    configuration_table: *const EfiConfigurationTable,
}

type AllocatePagesFn = unsafe extern "efiapi" fn(
    alloc_type: u32,
    mem_type: u32,
    pages: usize,
    memory: *mut u64,
) -> usize;

type GetMemoryMapFn = unsafe extern "efiapi" fn(
    memory_map_size: *mut usize,
    memory_map: *mut u8,
    map_key: *mut usize,
    descriptor_size: *mut usize,
    descriptor_version: *mut u32,
) -> usize;

type ExitBootServicesFn =
    unsafe extern "efiapi" fn(image_handle: *mut c_void, map_key: usize) -> usize;

type LocateProtocolFn = unsafe extern "efiapi" fn(
    protocol: *const EfiGuid,
    registration: *mut c_void,
    interface: *mut *mut c_void,
) -> usize;

#[repr(C)]
struct EfiBootServices {
    hdr: EfiTableHeader,
    slots: [*const c_void; 38],
}

#[repr(C)]
struct EfiGraphicsOutputModeInfo {
    version: u32,
    horizontal_resolution: u32,
    vertical_resolution: u32,
    pixel_format: u32,
    pixel_information: [u32; 4],
    pixels_per_scan_line: u32,
}

#[repr(C)]
struct EfiGraphicsOutputProtocolMode {
    max_mode: u32,
    mode: u32,
    info: *const EfiGraphicsOutputModeInfo,
    size_of_info: usize,
    frame_buffer_base: u64,
    frame_buffer_size: usize,
}

#[repr(C)]
struct EfiGraphicsOutputProtocol {
    query_mode: *const c_void,
    set_mode: *const c_void,
    blt: *const c_void,
    mode: *const EfiGraphicsOutputProtocolMode,
}

type OpenVolumeFn =
    unsafe extern "efiapi" fn(this: *mut EfiSimpleFileSystem, root: *mut *mut EfiFile) -> usize;

#[repr(C)]
struct EfiSimpleFileSystem {
    revision: u64,
    open_volume: OpenVolumeFn,
}

type FileOpenFn = unsafe extern "efiapi" fn(
    this: *mut EfiFile,
    new_handle: *mut *mut EfiFile,
    file_name: *const u16,
    open_mode: u64,
    attributes: u64,
) -> usize;

type FileCloseFn = unsafe extern "efiapi" fn(this: *mut EfiFile) -> usize;

type FileReadFn = unsafe extern "efiapi" fn(
    this: *mut EfiFile,
    buffer_size: *mut usize,
    buffer: *mut u8,
) -> usize;

#[repr(C)]
struct EfiFile {
    revision: u64,
    open: FileOpenFn,
    close: FileCloseFn,
    delete: *const c_void,
    read: FileReadFn,
}

#[repr(C)]
struct EfiMemoryDescriptor {
    mem_type: u32,
    _pad: u32,
    physical_start: u64,
    virtual_start: u64,
    number_of_pages: u64,
    attribute: u64,
}

#[repr(C, packed)]
struct Gdtr {
    limit: u16,
    base: u64,
}

static mut MEM_MAP_BUF: [u8; 32768] = [0; 32768];

fn load_kernel_from_esp(bs: &EfiBootServices) -> Option<(u64, usize)> {
    let locate_protocol: LocateProtocolFn = unsafe { core::mem::transmute(bs.slots[37]) };
    let allocate_pages: AllocatePagesFn = unsafe { core::mem::transmute(bs.slots[2]) };

    let mut fs_ptr: *mut c_void = core::ptr::null_mut();
    let st = unsafe {
        locate_protocol(
            &EFI_SIMPLE_FILE_SYSTEM_PROTOCOL_GUID,
            core::ptr::null_mut(),
            &mut fs_ptr,
        )
    };
    if st != 0 || fs_ptr.is_null() {
        return None;
    }
    let fs = fs_ptr as *mut EfiSimpleFileSystem;
    let mut root: *mut EfiFile = core::ptr::null_mut();
    if unsafe { ((*fs).open_volume)(fs, &mut root) } != 0 || root.is_null() {
        return None;
    }

    // UTF-16LE path: "\EFI\BOOT\QIANOS.BIN\0"
    let path_utf16: [u16; 21] = [
        b'\\' as u16,
        b'E' as u16,
        b'F' as u16,
        b'I' as u16,
        b'\\' as u16,
        b'B' as u16,
        b'O' as u16,
        b'O' as u16,
        b'T' as u16,
        b'\\' as u16,
        b'Q' as u16,
        b'I' as u16,
        b'A' as u16,
        b'N' as u16,
        b'O' as u16,
        b'S' as u16,
        b'.' as u16,
        b'B' as u16,
        b'I' as u16,
        b'N' as u16,
        0,
    ];
    let mut file: *mut EfiFile = core::ptr::null_mut();
    let open_st = unsafe { ((*root).open)(root, &mut file, path_utf16.as_ptr(), 1, 0) };
    if open_st != 0 || file.is_null() {
        unsafe { ((*root).close)(root) };
        return None;
    }

    // Allocate 224 pages (896 KiB) staging buffer via UEFI Boot Services
    let mut stage_phys: u64 = 0;
    let alloc_st = unsafe { allocate_pages(0, 2, KERNEL_MAX_BYTES / 4096, &mut stage_phys) };
    if alloc_st != 0 {
        unsafe {
            ((*file).close)(file);
            ((*root).close)(root);
        }
        return None;
    }

    let mut total = 0usize;
    while total < KERNEL_MAX_BYTES {
        let mut chunk = (KERNEL_MAX_BYTES - total).min(65536);
        let r_st = unsafe { ((*file).read)(file, &mut chunk, (stage_phys as *mut u8).add(total)) };
        if r_st != 0 || chunk == 0 {
            break;
        }
        total += chunk;
    }
    unsafe {
        ((*file).close)(file);
        ((*root).close)(root);
    }
    (total > 0).then_some((stage_phys, total))
}

/// Convert UEFI memory descriptors into QianOS's `QMMP\x01\x00` E820 table at `0x5000`,
/// coalescing adjacent regions of the same usable/reserved class to stay <= 64 entries.
fn write_e820_handoff(map_buf: &[u8], map_size: usize, desc_size: usize) -> usize {
    let mut merged: [(u64, u64, u32); MAX_E820_ENTRIES] = [(0, 0, 0); MAX_E820_ENTRIES];
    let mut count = 0usize;

    let mut off = 0usize;
    while off + core::mem::size_of::<EfiMemoryDescriptor>() <= map_size && desc_size > 0 {
        let desc = unsafe { &*(map_buf.as_ptr().add(off) as *const EfiMemoryDescriptor) };
        let start = desc.physical_start;
        let len = desc.number_of_pages.saturating_mul(4096);
        // EfiConventionalMemory (7) and reclaimable BootServices/Loader regions (1..=4) become usable RAM
        let kind: u32 = match desc.mem_type {
            1 | 2 | 3 | 4 | 7 => 1,
            _ => 2,
        };
        if len > 0 {
            if count > 0 {
                let prev = &mut merged[count - 1];
                if prev.2 == kind && prev.0.saturating_add(prev.1) == start {
                    prev.1 = prev.1.saturating_add(len);
                    off += desc_size;
                    continue;
                }
            }
            if count < MAX_E820_ENTRIES {
                merged[count] = (start, len, kind);
                count += 1;
            }
        }
        off += desc_size;
    }

    unsafe {
        let dst = HANDOFF_E820_ADDR as *mut u8;
        write_bytes(dst, 0, 16 + MAX_E820_ENTRIES * 24);
        let magic: [u8; 6] = [b'Q', b'M', b'M', b'P', 1, 0];
        copy_nonoverlapping(magic.as_ptr(), dst, 6);
        // status = 0 (u16 at +6), count (u16 at +8)
        let cnt_bytes = (count as u16).to_le_bytes();
        copy_nonoverlapping(cnt_bytes.as_ptr(), dst.add(8), 2);
        for (i, &(start, len, kind)) in merged[..count].iter().enumerate() {
            let rec = dst.add(16 + i * 24);
            copy_nonoverlapping(start.to_le_bytes().as_ptr(), rec, 8);
            copy_nonoverlapping(len.to_le_bytes().as_ptr(), rec.add(8), 8);
            copy_nonoverlapping(kind.to_le_bytes().as_ptr(), rec.add(16), 4);
            copy_nonoverlapping(1u32.to_le_bytes().as_ptr(), rec.add(20), 4); // ACPI valid bit
        }
    }
    count
}

fn write_uefi_bootinfo(rsdp_phys: u64, gop_fb: u64, gop_w: u32, gop_h: u32, gop_stride: u32) {
    unsafe {
        let dst = HANDOFF_UEFI_ADDR as *mut u8;
        write_bytes(dst, 0, 64);
        let magic: [u8; 6] = [b'Q', b'U', b'B', b'I', 1, 0];
        copy_nonoverlapping(magic.as_ptr(), dst, 6);
        copy_nonoverlapping(rsdp_phys.to_le_bytes().as_ptr(), dst.add(8), 8);
        copy_nonoverlapping(gop_fb.to_le_bytes().as_ptr(), dst.add(16), 8);
        copy_nonoverlapping(gop_w.to_le_bytes().as_ptr(), dst.add(24), 4);
        copy_nonoverlapping(gop_h.to_le_bytes().as_ptr(), dst.add(28), 4);
        copy_nonoverlapping(gop_stride.to_le_bytes().as_ptr(), dst.add(32), 4);
    }
}

/// Build QianOS's bootstrap identity page tables at `BOOT_ROOT = 0x1000` mapping `0..1 GiB`
/// with 2 MiB huge pages so both `0x0010_0000` and this UEFI loader remain identity-mapped.
unsafe fn build_bootstrap_page_tables() {
    let pml4 = BOOT_ROOT_ADDR as *mut u64;
    let pdpt = (BOOT_ROOT_ADDR + 0x1000) as *mut u64;
    let pd = (BOOT_ROOT_ADDR + 0x2000) as *mut u64;
    write_bytes(pml4 as *mut u8, 0, 0x3000);

    write_volatile(pml4.add(0), (pdpt as u64) | 0x3);
    write_volatile(pdpt.add(0), (pd as u64) | 0x3);
    for i in 0..512u64 {
        write_volatile(pd.add(i as usize), (i * 0x20_0000) | 0x83); // P | W | HUGE
    }
}

/// Install a clean 64-bit GDT at `0x4800` with `0x08` = 64-bit kernel CS and `0x10` = kernel DS.
unsafe fn install_kernel_gdt() {
    let gdt = GDT_ADDR as *mut u64;
    write_volatile(gdt.add(0), 0); // null
    write_volatile(gdt.add(1), 0x00af_9a00_0000_ffff); // 0x08: 64-bit code
    write_volatile(gdt.add(2), 0x00cf_9200_0000_ffff); // 0x10: data
    let gdtr = Gdtr {
        limit: 23,
        base: GDT_ADDR as u64,
    };
    asm!("lgdt [{}]", in(reg) &gdtr, options(readonly, nostack, preserves_flags));
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    writeln!(Serial, "uefi: panic").ok();
    shutdown_qemu();
}

fn shutdown_qemu() -> ! {
    unsafe {
        outw(0x604, 0x2000);
        outw(0xb004, 0x2000);
        loop {
            asm!("cli; hlt", options(nomem, nostack));
        }
    }
}

#[no_mangle]
extern "efiapi" fn efi_main(image_handle: *mut c_void, system_table: *mut EfiSystemTable) -> usize {
    serial_init();
    writeln!(Serial, "uefi: boot QianOS UEFI x86_64").ok();

    let st = unsafe { &*system_table };
    let bs = unsafe { &*st.boot_services };

    // 1. Discover UEFI GOP Linear Framebuffer
    let mut gop_ptr: *mut c_void = core::ptr::null_mut();
    let locate_protocol: LocateProtocolFn = unsafe { core::mem::transmute(bs.slots[37]) };
    let mut gop_info: (u64, u32, u32, u32) = (0, 0, 0, 0);
    let gop_status = unsafe {
        locate_protocol(
            &EFI_GRAPHICS_OUTPUT_PROTOCOL_GUID,
            core::ptr::null_mut(),
            &mut gop_ptr,
        )
    };
    if gop_status == 0 && !gop_ptr.is_null() {
        let gop = unsafe { &*(gop_ptr as *const EfiGraphicsOutputProtocol) };
        let mode = unsafe { &*gop.mode };
        let info = unsafe { &*mode.info };
        gop_info = (
            mode.frame_buffer_base,
            info.horizontal_resolution,
            info.vertical_resolution,
            info.pixels_per_scan_line,
        );
        writeln!(
            Serial,
            "uefi: gop fb={:#x} res={}x{} stride={} size={}",
            gop_info.0, gop_info.1, gop_info.2, gop_info.3, mode.frame_buffer_size
        )
        .ok();
    }

    // 2. Locate ACPI 2.0 RSDP from UEFI Configuration Table
    let tables =
        unsafe { core::slice::from_raw_parts(st.configuration_table, st.number_of_table_entries) };
    let mut rsdp_phys = 0u64;
    for entry in tables {
        if entry.vendor_guid == EFI_ACPI_20_TABLE_GUID {
            rsdp_phys = entry.vendor_table as u64;
            break;
        }
    }
    writeln!(Serial, "uefi: acpi rsdp={rsdp_phys:#x}").ok();

    // 3. Load main QianOS kernel binary (\EFI\BOOT\QIANOS.BIN) from ESP
    let kernel_stage = load_kernel_from_esp(bs);
    if let Some((stage_phys, klen)) = kernel_stage {
        writeln!(
            Serial,
            "uefi: loaded \\EFI\\BOOT\\QIANOS.BIN bytes={klen} stage={stage_phys:#x}"
        )
        .ok();
    } else {
        writeln!(Serial, "uefi: QIANOS.BIN not found on ESP").ok();
        shutdown_qemu();
    }

    // 4. Transition out of UEFI Boot Services via GetMemoryMap + ExitBootServices
    let get_memory_map: GetMemoryMapFn = unsafe { core::mem::transmute(bs.slots[4]) };
    let exit_boot_services: ExitBootServicesFn = unsafe { core::mem::transmute(bs.slots[26]) };
    let mut map_size = 0usize;
    let mut desc_size = 0usize;
    let mut exited = false;
    for _ in 0..4 {
        map_size = core::mem::size_of::<[u8; 32768]>();
        let mut map_key = 0usize;
        let mut desc_ver = 0u32;
        let buf_ptr = (&raw mut MEM_MAP_BUF).cast::<u8>();
        let st_map = unsafe {
            get_memory_map(
                &mut map_size,
                buf_ptr,
                &mut map_key,
                &mut desc_size,
                &mut desc_ver,
            )
        };
        if st_map != 0 {
            continue;
        }
        let st_exit = unsafe { exit_boot_services(image_handle, map_key) };
        if st_exit == 0 {
            exited = true;
            break;
        }
    }
    if !exited {
        writeln!(Serial, "uefi: exit-boot-services failed").ok();
        shutdown_qemu();
    }

    unsafe { asm!("cli", options(nomem, nostack)) };

    // 5. Render quick splash bar directly into GOP framebuffer before handing off to kernel
    if gop_info.0 != 0 && gop_info.1 > 0 && gop_info.2 > 0 {
        let fb = gop_info.0 as *mut u32;
        let w = gop_info.1 as usize;
        let bar_h = (gop_info.2 as usize).min(64);
        let stride = gop_info.3 as usize;
        for y in 0..bar_h {
            let color = if y < 24 { 0x001e_3a5f } else { 0x000f_172a };
            for x in 0..w {
                unsafe { write_volatile(fb.add(y * stride + x), color) };
            }
        }
    }

    // 6. Populate QMMP E820 handoff at 0x5000 + QUBI UEFI BootInfo at 0x5a00
    let map_slice =
        unsafe { core::slice::from_raw_parts((&raw const MEM_MAP_BUF).cast::<u8>(), map_size) };
    let e820_count = write_e820_handoff(map_slice, map_size, desc_size);
    write_uefi_bootinfo(rsdp_phys, gop_info.0, gop_info.1, gop_info.2, gop_info.3);
    writeln!(
        Serial,
        "uefi: handoff e820_entries={e820_count} chain-booting QianOS kernel at 0x100000"
    )
    .ok();

    let (stage_phys, klen) = kernel_stage.expect("kernel loaded");
    unsafe {
        build_bootstrap_page_tables();
        install_kernel_gdt();
        copy_nonoverlapping(stage_phys as *const u8, KERNEL_LOAD_ADDR as *mut u8, klen);
        // Switch CR3 to BOOT_ROOT (0x1000), reload data segments (0x10), far-jump 0x08:0x100000!
        asm!(
            "mov cr3, {root}",
            "mov ax, 0x10",
            "mov ds, ax",
            "mov es, ax",
            "mov ss, ax",
            "push 0x08",
            "push {entry}",
            "retfq",
            root = in(reg) BOOT_ROOT_ADDR as u64,
            entry = in(reg) KERNEL_LOAD_ADDR as u64,
            options(noreturn)
        );
    }
}
