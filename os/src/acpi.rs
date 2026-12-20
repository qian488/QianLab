//! Real ACPI RSDP / RSDT / XSDT / MADT (APIC) firmware table parser.
//!
//! Discovers Local APIC address, I/O APIC address & ID, enabled CPU APIC IDs,
//! and ISA Interrupt Source Overrides (e.g. PIT IRQ 0 -> GSI 2) directly from
//! QEMU SeaBIOS / OVMF firmware tables instead of hardcoding MMIO addresses.

#![cfg_attr(not(test), allow(dead_code))]

#[cfg(not(test))]
use crate::memory::Memory;
#[cfg(not(test))]
use crate::Serial;
#[cfg(not(test))]
use core::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MadtInfo {
    pub(crate) lapic_addr: u64,
    pub(crate) ioapic_id: u8,
    pub(crate) ioapic_addr: u64,
    pub(crate) ioapic_gsi_base: u32,
    pub(crate) pit_gsi: u32,
    pub(crate) cpu_count: usize,
    pub(crate) cpu_apic_ids: [u8; 8],
}

pub(crate) fn acpi_checksum_ok(bytes: &[u8]) -> bool {
    let mut sum = 0u8;
    for &b in bytes {
        sum = sum.wrapping_add(b);
    }
    sum == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RsdpInfo {
    pub(crate) revision: u8,
    pub(crate) rsdt_addr: u32,
    pub(crate) xsdt_addr: Option<u64>,
}

/// Parse an ACPI 1.0 (20 B) or ACPI 2.0+ (36 B) RSDP structure and validate its checksum(s).
pub(crate) fn parse_rsdp(slice: &[u8]) -> Option<RsdpInfo> {
    if slice.len() < 20 || &slice[0..8] != b"RSD PTR " {
        return None;
    }
    if !acpi_checksum_ok(&slice[0..20]) {
        return None;
    }
    let revision = slice[15];
    let rsdt_addr = u32::from_le_bytes([slice[16], slice[17], slice[18], slice[19]]);
    let xsdt_addr = if revision >= 2 && slice.len() >= 36 && acpi_checksum_ok(&slice[0..36]) {
        let addr = u64::from_le_bytes(slice[24..32].try_into().ok()?);
        (addr != 0).then_some(addr)
    } else {
        None
    };
    Some(RsdpInfo {
        revision,
        rsdt_addr,
        xsdt_addr,
    })
}

/// Parse an ACPI MADT (`"APIC"`) table buffer and extract LAPIC, IOAPIC, CPUs, and IRQ0 override.
pub(crate) fn parse_madt(table: &[u8]) -> Option<MadtInfo> {
    if table.len() < 44 || &table[0..4] != b"APIC" {
        return None;
    }
    let length = u32::from_le_bytes([table[4], table[5], table[6], table[7]]) as usize;
    if length < 44 || length > table.len() || !acpi_checksum_ok(&table[..length]) {
        return None;
    }
    let mut info = MadtInfo {
        lapic_addr: u64::from(u32::from_le_bytes([
            table[36], table[37], table[38], table[39],
        ])),
        ioapic_id: 0,
        ioapic_addr: 0xfec0_0000,
        ioapic_gsi_base: 0,
        pit_gsi: 0,
        cpu_count: 0,
        cpu_apic_ids: [0; 8],
    };

    let mut off = 44usize;
    while off + 2 <= length {
        let entry_type = table[off];
        let entry_len = usize::from(table[off + 1]);
        if entry_len < 2 || off + entry_len > length {
            break;
        }
        let rec = &table[off..off + entry_len];
        match entry_type {
            // Type 0: Processor Local APIC
            0 if entry_len >= 8 => {
                let apic_id = rec[3];
                let flags = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
                if (flags & 1) != 0 && info.cpu_count < info.cpu_apic_ids.len() {
                    info.cpu_apic_ids[info.cpu_count] = apic_id;
                    info.cpu_count += 1;
                }
            }
            // Type 1: I/O APIC
            1 if entry_len >= 12 => {
                info.ioapic_id = rec[2];
                info.ioapic_addr = u64::from(u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]));
                info.ioapic_gsi_base = u32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]);
            }
            // Type 2: Interrupt Source Override (e.g. ISA IRQ 0 -> GSI 2)
            2 if entry_len >= 10 => {
                let bus = rec[2];
                let source_irq = rec[3];
                let gsi = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
                if bus == 0 && source_irq == 0 {
                    info.pit_gsi = gsi;
                }
            }
            // Type 5: Local APIC Address Override (64-bit)
            5 if entry_len >= 12 => {
                info.lapic_addr = u64::from_le_bytes(rec[4..12].try_into().ok()?);
            }
            _ => {}
        }
        off += entry_len;
    }
    Some(info)
}

#[cfg(not(test))]
fn scan_rsdp_region(start: usize, end: usize) -> Option<RsdpInfo> {
    let mut addr = start & !0xf;
    while addr + 36 <= end {
        let slice = unsafe { core::slice::from_raw_parts(addr as *const u8, 36) };
        if let Some(rsdp) = parse_rsdp(slice) {
            return Some(rsdp);
        }
        addr += 16;
    }
    None
}

#[cfg(not(test))]
const UEFI_BOOTINFO_ADDR: usize = 0x5a00;

/// Check if the UEFI bootloader placed a `QUBI\x01\x00` handoff block at `0x5a00`
/// containing `(rsdp_phys, gop_fb, gop_w, gop_h, gop_stride)`.
#[cfg(not(test))]
fn read_uefi_rsdp(memory: &mut Memory) -> Option<RsdpInfo> {
    let hdr = unsafe { core::slice::from_raw_parts(UEFI_BOOTINFO_ADDR as *const u8, 40) };
    if &hdr[0..6] != b"QUBI\x01\x00" {
        return None;
    }
    let rsdp_phys = u64::from_le_bytes(hdr[8..16].try_into().ok()?);
    let gop_fb = u64::from_le_bytes(hdr[16..24].try_into().ok()?);
    let gop_w = u32::from_le_bytes(hdr[24..28].try_into().ok()?);
    let gop_h = u32::from_le_bytes(hdr[28..32].try_into().ok()?);
    writeln!(
        Serial,
        "uefi-handoff: rsdp={rsdp_phys:#x} gop={gop_fb:#x} res={gop_w}x{gop_h}"
    )
    .ok();
    if rsdp_phys == 0 {
        return None;
    }
    let mut rsdp_buf = [0u8; 64];
    memory.read_physical_window(rsdp_phys, &mut rsdp_buf);
    parse_rsdp(&rsdp_buf)
}

/// Discover ACPI RSDP (from UEFI handoff at 0x5a00 first, then BIOS EBDA/ROM scan),
/// walk RSDT/XSDT via zero-frame physical window, and parse MADT.
#[cfg(not(test))]
pub(crate) fn discover_madt(memory: &mut Memory) -> Option<MadtInfo> {
    let rsdp = read_uefi_rsdp(memory)
        .or_else(|| scan_rsdp_region(0x000e_0000, 0x0010_0000))
        .or_else(|| scan_rsdp_region(0x0008_0000, 0x000a_0000))?;

    let mut sdt_buf = [0u8; 4096];
    let (use_xsdt, root_phys) = if let Some(x) = rsdp.xsdt_addr {
        (true, x)
    } else {
        (false, u64::from(rsdp.rsdt_addr))
    };
    memory.read_physical_window(root_phys, &mut sdt_buf);
    let expected_sig = if use_xsdt { b"XSDT" } else { b"RSDT" };
    if &sdt_buf[0..4] != expected_sig {
        return None;
    }
    let root_len = u32::from_le_bytes([sdt_buf[4], sdt_buf[5], sdt_buf[6], sdt_buf[7]]) as usize;
    if root_len < 36 || root_len > sdt_buf.len() || !acpi_checksum_ok(&sdt_buf[..root_len]) {
        return None;
    }

    let stride = if use_xsdt { 8usize } else { 4usize };
    let mut off = 36usize;
    let mut tbl_buf = [0u8; 4096];
    while off + stride <= root_len {
        let entry_phys = if use_xsdt {
            u64::from_le_bytes(sdt_buf[off..off + 8].try_into().ok()?)
        } else {
            u64::from(u32::from_le_bytes(sdt_buf[off..off + 4].try_into().ok()?))
        };
        memory.read_physical_window(entry_phys, &mut tbl_buf);
        if &tbl_buf[0..4] == b"APIC" {
            if let Some(madt) = parse_madt(&tbl_buf) {
                writeln!(
                    Serial,
                    "acpi: madt rev={} lapic={:#x} ioapic={:#x} id={} pit_gsi={} cpus={}",
                    rsdp.revision,
                    madt.lapic_addr,
                    madt.ioapic_addr,
                    madt.ioapic_id,
                    madt.pit_gsi,
                    madt.cpu_count
                )
                .ok();
                return Some(madt);
            }
        }
        off += stride;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix_checksum(buf: &mut [u8], idx: usize) {
        buf[idx] = 0;
        let sum: u8 = buf.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        buf[idx] = 0u8.wrapping_sub(sum);
    }

    #[test]
    fn parses_acpi2_rsdp_and_rejects_bad_checksum() {
        let mut rsdp = [0u8; 36];
        rsdp[0..8].copy_from_slice(b"RSD PTR ");
        rsdp[15] = 2; // ACPI 2.0
        rsdp[16..20].copy_from_slice(&0x01fe_1000u32.to_le_bytes());
        rsdp[20..24].copy_from_slice(&36u32.to_le_bytes());
        rsdp[24..32].copy_from_slice(&0x01fe_2000u64.to_le_bytes());
        fix_checksum(&mut rsdp[..20], 8);
        fix_checksum(&mut rsdp, 32);

        let parsed = parse_rsdp(&rsdp).expect("valid RSDP 2.0");
        assert_eq!(parsed.revision, 2);
        assert_eq!(parsed.rsdt_addr, 0x01fe_1000);
        assert_eq!(parsed.xsdt_addr, Some(0x01fe_2000));

        rsdp[0] = b'X';
        assert!(parse_rsdp(&rsdp).is_none());
    }

    #[test]
    fn parses_madt_cpus_ioapic_and_pit_irq0_override() {
        // Header (44) + 2x LAPIC (8 each) + 1x IOAPIC (12) + 1x ISO IRQ0->GSI2 (10) = 82 bytes
        let mut madt = [0u8; 82];
        madt[0..4].copy_from_slice(b"APIC");
        let total_len = madt.len() as u32;
        madt[4..8].copy_from_slice(&total_len.to_le_bytes());
        madt[36..40].copy_from_slice(&0xfee0_0000u32.to_le_bytes());

        // CPU 0 (enabled)
        madt[44..52].copy_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]);
        // CPU 1 (enabled, APIC ID 1)
        madt[52..60].copy_from_slice(&[0, 8, 1, 1, 1, 0, 0, 0]);
        // IOAPIC (id=2, addr=0xfec0_0000, gsi_base=0)
        madt[60..64].copy_from_slice(&[1, 12, 2, 0]);
        madt[64..68].copy_from_slice(&0xfec0_0000u32.to_le_bytes());
        madt[68..72].copy_from_slice(&0u32.to_le_bytes());
        // ISO: bus=0 (ISA), source=0 (PIT IRQ0), gsi=2
        madt[72..76].copy_from_slice(&[2, 10, 0, 0]);
        madt[76..80].copy_from_slice(&2u32.to_le_bytes());

        fix_checksum(&mut madt, 9);

        let info = parse_madt(&madt).expect("valid MADT");
        assert_eq!(info.lapic_addr, 0xfee0_0000);
        assert_eq!(info.ioapic_id, 2);
        assert_eq!(info.ioapic_addr, 0xfec0_0000);
        assert_eq!(info.pit_gsi, 2);
        assert_eq!(info.cpu_count, 2);
        assert_eq!(&info.cpu_apic_ids[..2], &[0, 1]);
    }
}
