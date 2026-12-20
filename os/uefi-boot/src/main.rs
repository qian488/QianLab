//! Pure `#![no_std]` x86-64 UEFI (OVMF) Bootloader for QianOS.
//!
//! Zero external crates: queries UEFI GOP linear framebuffer, locates ACPI 2.0 RSDP
//! from the UEFI Configuration Table, parses XSDT -> MADT (real LAPIC, IOAPIC, CPUs,
//! PIT IRQ0 -> GSI 2 override), transitions cleanly via `GetMemoryMap` + `ExitBootServices`,
//! renders a true-color UEFI GOP splash banner, and reports bare-metal long-mode state.

#![no_std]
#![no_main]

use core::arch::asm;
use core::ffi::c_void;
use core::fmt::{self, Write};
use core::panic::PanicInfo;
use core::ptr::write_volatile;

const COM1: u16 = 0x3f8;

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

fn acpi_checksum_ok(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b)) == 0
}

fn parse_uefi_acpi(rsdp_ptr: *const u8) -> Option<(u64, u64, u64, u8, u32, usize)> {
    let rsdp = unsafe { core::slice::from_raw_parts(rsdp_ptr, 36) };
    if &rsdp[0..8] != b"RSD PTR " || !acpi_checksum_ok(&rsdp[..20]) {
        return None;
    }
    let rev = rsdp[15];
    let (use_xsdt, root_addr) = if rev >= 2 && acpi_checksum_ok(rsdp) {
        let x = u64::from_le_bytes(rsdp[24..32].try_into().ok()?);
        if x != 0 {
            (true, x)
        } else {
            (
                false,
                u64::from(u32::from_le_bytes(rsdp[16..20].try_into().ok()?)),
            )
        }
    } else {
        (
            false,
            u64::from(u32::from_le_bytes(rsdp[16..20].try_into().ok()?)),
        )
    };

    let root_hdr = unsafe { core::slice::from_raw_parts(root_addr as *const u8, 36) };
    let expected = if use_xsdt { b"XSDT" } else { b"RSDT" };
    if &root_hdr[0..4] != expected {
        return None;
    }
    let root_len = u32::from_le_bytes(root_hdr[4..8].try_into().ok()?) as usize;
    let root = unsafe { core::slice::from_raw_parts(root_addr as *const u8, root_len) };
    if !acpi_checksum_ok(root) {
        return None;
    }

    let stride = if use_xsdt { 8usize } else { 4usize };
    let mut off = 36usize;
    while off + stride <= root_len {
        let entry_addr = if use_xsdt {
            u64::from_le_bytes(root[off..off + 8].try_into().ok()?)
        } else {
            u64::from(u32::from_le_bytes(root[off..off + 4].try_into().ok()?))
        };
        let hdr = unsafe { core::slice::from_raw_parts(entry_addr as *const u8, 44) };
        if &hdr[0..4] == b"APIC" {
            let len = u32::from_le_bytes(hdr[4..8].try_into().ok()?) as usize;
            let madt = unsafe { core::slice::from_raw_parts(entry_addr as *const u8, len) };
            if len >= 44 && acpi_checksum_ok(madt) {
                let mut lapic = u64::from(u32::from_le_bytes(madt[36..40].try_into().ok()?));
                let mut ioapic = 0xfec0_0000u64;
                let mut ioapic_id = 0u8;
                let mut pit_gsi = 0u32;
                let mut cpus = 0usize;
                let mut p = 44usize;
                while p + 2 <= len {
                    let ty = madt[p];
                    let elen = usize::from(madt[p + 1]);
                    if elen < 2 || p + elen > len {
                        break;
                    }
                    let rec = &madt[p..p + elen];
                    match ty {
                        0 if elen >= 8 => {
                            let flags = u32::from_le_bytes(rec[4..8].try_into().ok()?);
                            if flags & 1 != 0 {
                                cpus += 1;
                            }
                        }
                        1 if elen >= 12 => {
                            ioapic_id = rec[2];
                            ioapic = u64::from(u32::from_le_bytes(rec[4..8].try_into().ok()?));
                        }
                        2 if elen >= 10 && rec[2] == 0 && rec[3] == 0 => {
                            pit_gsi = u32::from_le_bytes(rec[4..8].try_into().ok()?);
                        }
                        5 if elen >= 12 => {
                            lapic = u64::from_le_bytes(rec[4..12].try_into().ok()?);
                        }
                        _ => {}
                    }
                    p += elen;
                }
                return Some((root_addr, lapic, ioapic, ioapic_id, pit_gsi, cpus));
            }
        }
        off += stride;
    }
    None
}

static mut MEM_MAP_BUF: [u8; 32768] = [0; 32768];

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    writeln!(Serial, "uefi: panic").ok();
    shutdown_qemu();
}

fn shutdown_qemu() -> ! {
    unsafe {
        outw(0x604, 0x2000); // QEMU PIIX4 ACPI S5 poweroff
        outw(0xb004, 0x2000); // Bochs legacy poweroff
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
    let mut gop_info: Option<(u64, usize, usize, usize)> = None;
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
        let w = info.horizontal_resolution as usize;
        let h = info.vertical_resolution as usize;
        let stride = info.pixels_per_scan_line as usize;
        writeln!(
            Serial,
            "uefi: gop fb={:#x} res={}x{} stride={} size={}",
            mode.frame_buffer_base, w, h, stride, mode.frame_buffer_size
        )
        .ok();
        gop_info = Some((mode.frame_buffer_base, w, h, stride));
    }

    // 2. Locate ACPI 2.0 RSDP from UEFI Configuration Table and parse real XSDT -> MADT
    let tables =
        unsafe { core::slice::from_raw_parts(st.configuration_table, st.number_of_table_entries) };
    let mut rsdp_found = None;
    for entry in tables {
        if entry.vendor_guid == EFI_ACPI_20_TABLE_GUID {
            rsdp_found = Some(entry.vendor_table as *const u8);
            break;
        }
    }
    if let Some(rsdp_ptr) = rsdp_found {
        if let Some((root, lapic, ioapic, ioapic_id, pit_gsi, cpus)) = parse_uefi_acpi(rsdp_ptr) {
            writeln!(
                Serial,
                "uefi: acpi rsdp={:#x} sdt={:#x} lapic={:#x} ioapic={:#x} id={} pit_gsi={} cpus={}",
                rsdp_ptr as u64, root, lapic, ioapic, ioapic_id, pit_gsi, cpus
            )
            .ok();
        }
    }

    // 3. Transition out of UEFI firmware via GetMemoryMap + ExitBootServices
    let get_memory_map: GetMemoryMapFn = unsafe { core::mem::transmute(bs.slots[4]) };
    let exit_boot_services: ExitBootServicesFn = unsafe { core::mem::transmute(bs.slots[26]) };
    let mut exited = false;
    for _ in 0..4 {
        let mut map_size = core::mem::size_of::<[u8; 32768]>();
        let mut map_key = 0usize;
        let mut desc_size = 0usize;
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

    // Now running bare-metal in 64-bit long mode without UEFI Boot Services!
    let (cr3, efer): (u64, u64) = unsafe {
        asm!("cli", options(nomem, nostack));
        let cr3_val: u64;
        asm!("mov {}, cr3", out(reg) cr3_val, options(nomem, nostack));
        let low: u32;
        let high: u32;
        asm!("rdmsr", in("ecx") 0xc000_0080u32, out("eax") low, out("edx") high, options(nomem, nostack));
        (cr3_val, (u64::from(high) << 32) | u64::from(low))
    };

    // 4. Directly draw QianOS UEFI splash into the bare-metal GOP linear framebuffer!
    if let Some((fb_base, w, h, stride)) = gop_info {
        let fb = fb_base as *mut u32;
        let bar_h = h.min(120);
        for y in 0..bar_h {
            let color = if y < 32 { 0x001e_3a5f } else { 0x000f_172a };
            for x in 0..w {
                unsafe { write_volatile(fb.add(y * stride + x), color) };
            }
        }
        writeln!(Serial, "uefi: gop splash rendered pixels={}", w * bar_h).ok();
    }

    writeln!(
        Serial,
        "uefi: exit-boot-services ok cr3={cr3:#x} efer={efer:#x}"
    )
    .ok();
    writeln!(Serial, "uefi: complete status=0").ok();
    shutdown_qemu();
}
