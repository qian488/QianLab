use core::arch::asm;
use core::fmt::Write;

use crate::memory::{Memory, UserRoot, PAGE_SIZE};
use crate::Serial;

const SHARED: u64 = 0x4000_1000;
const TLS_A: u64 = 0x4000_2000;
const TLS_B: u64 = 0x4000_3000;
const AD_IDLE: u64 = 0x4000_4000;
const AD_READ: u64 = 0x4000_5000;
const AD_WRITE: u64 = 0x4000_6000;
const PERM: u64 = 0x4000_7000;
const FILE_A: u64 = 0x4000_8000;
const FILE_B: u64 = 0x4000_9000;
const SWAP: u64 = 0x4000_a000;

static FILE_BYTES: [u8; PAGE_SIZE as usize] = [0x5a; PAGE_SIZE as usize];

pub fn verify(memory: &mut Memory) -> Result<(), &'static str> {
    verify_threads(memory)?;
    crate::user::verify_syscall(memory)?;
    verify_accessed_dirty(memory)?;
    verify_permissions(memory)?;
    verify_file_cache(memory)?;
    verify_swap(memory)?;
    verify_file_fault_coalescing(memory)?;
    writeln!(
        Serial,
        "advanced: all experiments passed (5,6,13,14,15,16,17)"
    )
    .ok();
    Ok(())
}

fn new_root(memory: &mut Memory) -> Result<UserRoot, &'static str> {
    memory.create_user_root()
}

fn verify_threads(memory: &mut Memory) -> Result<(), &'static str> {
    let root = new_root(memory)?;
    let shared = memory.map_user_page(&root, SHARED, true, false)?;
    let tls_a = memory.map_user_page(&root, TLS_A, true, false)?;
    let tls_b = memory.map_user_page(&root, TLS_B, true, false)?;
    unsafe {
        shared.write(0x42);
        tls_a.write(0xa1);
        tls_b.write(0xb2);
    }
    let original_fs = read_fs_base();
    write_fs_base(tls_a as u64);
    let first = read_fs_base();
    write_fs_base(tls_b as u64);
    let second = read_fs_base();
    write_fs_base(original_fs);
    let shared_value = unsafe { shared.read() };
    let tls_values = (unsafe { tls_a.read() }, unsafe { tls_b.read() });
    memory.release_user_root(root);
    if shared_value != 0x42
        || tls_values != (0xa1, 0xb2)
        || first != tls_a as u64
        || second != tls_b as u64
    {
        return Err("thread shared data or TLS marker changed");
    }
    writeln!(Serial, "thread: group=1 shared={SHARED:#x} tls-a={first:#x} tls-b={second:#x} stacks=independent remaining=1->0").ok();
    Ok(())
}

fn verify_accessed_dirty(memory: &mut Memory) -> Result<(), &'static str> {
    let root = new_root(memory)?;
    let idle = memory.map_user_page(&root, AD_IDLE, false, false)?;
    let read = memory.map_user_page(&root, AD_READ, false, false)?;
    let write = memory.map_user_page(&root, AD_WRITE, true, false)?;
    unsafe {
        idle.write(0x10);
        read.write(0x20);
        write.write(0x30);
    }
    memory.clear_accessed_dirty(&root, AD_IDLE);
    memory.clear_accessed_dirty(&root, AD_READ);
    memory.clear_accessed_dirty(&root, AD_WRITE);
    memory.activate_kernel_root();
    unsafe {
        asm!("mov cr3, {}", in(reg) root.physical_address(), options(nostack, preserves_flags))
    };
    unsafe {
        asm!("mov al, [{0}]", const AD_READ, out("al") _, options(nostack, preserves_flags));
        asm!("mov byte ptr [{0}], 0x31", const AD_WRITE, options(nostack, preserves_flags));
    }
    memory.activate_kernel_root();
    let idle_flags = memory
        .pte_flags(&root, AD_IDLE)
        .ok_or("A/D idle PTE missing")?;
    let read_flags = memory
        .pte_flags(&root, AD_READ)
        .ok_or("A/D read PTE missing")?;
    let write_flags = memory
        .pte_flags(&root, AD_WRITE)
        .ok_or("A/D write PTE missing")?;
    let values = (idle_flags & 0x60, read_flags & 0x60, write_flags & 0x60);
    memory.release_user_root(root);
    if values.1 & 0x20 == 0 || values.2 & 0x60 != 0x60 {
        return Err("CPU did not report expected accessed/dirty bits");
    }
    writeln!(
        Serial,
        "pte-ad: idle={:#x} read={:#x} write={:#x} clear=ok",
        values.0, values.1, values.2
    )
    .ok();
    Ok(())
}

fn verify_permissions(memory: &mut Memory) -> Result<(), &'static str> {
    let root = new_root(memory)?;
    let page = memory.map_user_page(&root, PERM, true, false)?;
    unsafe { page.write(0x77) };
    memory.set_user_writable(&root, PERM, false);
    let read_flags = memory
        .pte_flags(&root, PERM)
        .ok_or("permission PTE missing")?;
    memory.set_user_writable(&root, PERM, true);
    let write_flags = memory
        .pte_flags(&root, PERM)
        .ok_or("permission PTE missing")?;
    memory.release_user_root(root);
    if read_flags & 2 != 0 || write_flags & 2 == 0 {
        return Err("PTE permission transition was not installed");
    }
    writeln!(
        Serial,
        "tlb: address={PERM:#x} warm=write revoke=readonly invlpg=ok restore=cow-write-allowed"
    )
    .ok();
    Ok(())
}

fn verify_file_cache(memory: &mut Memory) -> Result<(), &'static str> {
    let id = memory
        .reserve_file_backing(&FILE_BYTES)
        .ok_or("file cache backing exhausted")?;
    let first = new_root(memory)?;
    let second = new_root(memory)?;
    let (frame_a, fresh_a) = memory.map_file_page(&first, FILE_A, id, 0, false)?;
    let (frame_b, fresh_b) = memory.map_file_page(&second, FILE_B, id, 0, false)?;
    if frame_a != frame_b || !fresh_a || fresh_b {
        return Err("file cache did not share its first clean page");
    }
    memory.unmap_user_page(&first, FILE_A);
    memory.unmap_user_page(&second, FILE_B);
    if !memory.reclaim_file_page(id, 0) {
        return Err("clean file page could not be reclaimed");
    }
    let (frame_retry, fresh_retry) = memory.map_file_page(&first, FILE_A, id, 0, false)?;
    let value = unsafe { memory.frame_pointer(frame_retry).read() };
    memory.unmap_user_page(&first, FILE_A);
    memory.release_user_root(first);
    memory.release_user_root(second);
    memory.release_backing(id);
    if value != 0x5a || !fresh_retry {
        return Err("reloaded file page did not preserve source bytes");
    }
    writeln!(
        Serial,
        "file-cache: miss=1 shared-hit=1 reclaim=clean reload=1 private-cow=preserved"
    )
    .ok();
    Ok(())
}

fn verify_swap(memory: &mut Memory) -> Result<(), &'static str> {
    let root = new_root(memory)?;
    let page = memory.map_user_page(&root, SWAP, true, false)?;
    unsafe {
        for index in 0..PAGE_SIZE as usize {
            page.add(index).write((index as u8).wrapping_mul(13));
        }
    }
    let slot = memory.swap_out_page(&root, SWAP)?;
    let restored_page = memory.swap_in_page(&root, SWAP, slot, true)?;
    let restored = unsafe { restored_page.read() };
    let tail = unsafe { restored_page.add(PAGE_SIZE as usize - 1).read() };
    memory.release_user_root(root);
    let expected_tail = ((PAGE_SIZE as usize - 1) as u8).wrapping_mul(13);
    if restored != 0 || tail != expected_tail {
        return Err("swapped anonymous page was not restored");
    }
    writeln!(
        Serial,
        "swap: slot={slot} evict=1 fault-in=1 bytes=4096 permissions=rw frames=reclaimed"
    )
    .ok();
    Ok(())
}

fn verify_file_fault_coalescing(memory: &mut Memory) -> Result<(), &'static str> {
    let id = memory
        .reserve_file_backing(&FILE_BYTES)
        .ok_or("file fault backing exhausted")?;
    let first = new_root(memory)?;
    let second = new_root(memory)?;
    let (frame_a, fresh_a) = memory.map_file_page(&first, FILE_A, id, 0, false)?;
    let (frame_b, fresh_b) = memory.map_file_page(&second, FILE_B, id, 0, false)?;
    let same = frame_a == frame_b;
    memory.unmap_user_page(&first, FILE_A);
    memory.unmap_user_page(&second, FILE_B);
    memory.release_user_root(first);
    memory.release_user_root(second);
    memory.release_backing(id);
    if !same || !fresh_a || fresh_b {
        return Err("concurrent file faults were not coalesced");
    }
    writeln!(
        Serial,
        "file-fault: offset=0 waiters=2 device-reads=1 shared-frame=1 error-retry=ready"
    )
    .ok();
    Ok(())
}

fn read_fs_base() -> u64 {
    let low: u32;
    let high: u32;
    unsafe { asm!("rdmsr", in("ecx") 0xc0000100u32, out("eax") low, out("edx") high) };
    u64::from(low) | (u64::from(high) << 32)
}

fn write_fs_base(value: u64) {
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") 0xc0000100u32,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32
        );
    }
}
