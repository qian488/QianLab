; Stage 2 BIOS high-memory loader (1024 bytes at 0x9000).
; Reads up to 896 KiB kernel from LBA 3.. to 0x0010_0000 via 16 KiB low bounce
; buffer + 32-bit protected-mode copy, captures E820 map, and enters 64-bit long mode.
bits 16
org 0x9000

kernel_addr equ 0x100000
bounce_seg equ 0x1000
bounce_phys equ 0x10000
chunk_sectors equ 32
pml4 equ 0x1000
pdpt equ 0x2000
page_dir equ 0x3000
; QEMU PC reserves the conventional-memory area from 0x9fc00 for the BIOS.
; The boot loader uses this stack until the kernel entry switches the BSP.
stack_top equ 0x9f000
memory_map equ 0x5000
memory_entries equ memory_map + 16
memory_entry_size equ 24
memory_entry_limit equ 64
smap equ 0x534d4150

stage2_start:
    cli
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x7c00
    cld
    mov [drive], dl
    sti

    ; Enable A20 before touching memory above 1 MiB.
    in al, 0x92
    and al, 0xfe                   ; Leave fast reset deasserted.
    or al, 2                       ; Enable A20.
    out 0x92, al

    ; Set VGA 320x200 8-bit indexed color and capture E820 handoff while still in real mode.
    mov ax, 0x0013
    int 0x10
    cld
    xor ax, ax
    mov ds, ax
    mov es, ax
    call read_memory_map
    cld
    xor ax, ax
    mov ds, ax
    mov es, ax

    ; Load kernel sectors in chunks of up to 32 sectors (16 KiB) into 0x10000,
    ; then copy each chunk to [dest_phys] (starting at 0x100000) in 32-bit protected mode.
.load_chunk:
    mov ax, [sectors_left]
    test ax, ax
    jz .enter_long_mode
    cmp ax, chunk_sectors
    jbe .chunk_ready
    mov ax, chunk_sectors
.chunk_ready:
    mov [chunk_count], ax
    mov [disk_packet + 2], ax
    mov dl, [drive]
    mov si, disk_packet
    mov ah, 0x42
    int 0x13
    jc disk_error

    ; Switch briefly to 32-bit protected mode to copy chunk_count * 512 bytes above 1 MiB.
    cli
    lgdt [gdt_pointer]
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    jmp 0x18:.pm32

bits 32
.pm32:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    movzx ecx, word [chunk_count]
    shl ecx, 7                     ; sectors * 512 / 4 dwords
    mov esi, bounce_phys
    mov edi, [dest_phys]
    rep movsd
    mov [dest_phys], edi
    jmp 0x20:.pm16

bits 16
.pm16:
    mov ax, 0x28
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov eax, cr0
    and eax, ~1
    mov cr0, eax
    jmp 0x0000:.rm_resume

.rm_resume:
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    sti

    movzx eax, word [chunk_count]
    add dword [disk_packet + 8], eax
    adc dword [disk_packet + 12], 0
    sub [sectors_left], ax
    jmp .load_chunk

.enter_long_mode:
    cli
    cld
    xor ax, ax
    mov ds, ax
    mov es, ax

    ; Map the first 2 MiB with one identity-mapped large page.
    xor ax, ax
    mov di, pml4
    mov cx, 3 * 4096 / 2
    rep stosw
    mov dword [pml4], pdpt | 3
    mov dword [pdpt], page_dir | 3
    mov dword [page_dir], 0x83

    lgdt [gdt_pointer]
    mov eax, cr4
    or eax, (1 << 5) | (1 << 9) | (1 << 10) ; PAE, OSFXSR, OSXMMEXCPT
    mov cr4, eax
    mov eax, pml4
    mov cr3, eax
    mov ecx, 0xc0000080            ; EFER
    rdmsr
    or eax, 1 << 8                 ; LME
    wrmsr
    mov eax, cr0
    and eax, ~((1 << 2) | (1 << 3)) ; clear EM and TS
    or eax, (1 << 31) | (1 << 1) | 1 ; PG, MP and PE
    mov cr0, eax
    jmp 0x08:long_mode

; Fixed little-endian handoff: QMMP, version, status, count, reserved, entries.
read_memory_map:
    xor eax, eax
    mov di, memory_map
    mov cx, 4096 / 4
    rep stosd
    mov dword [memory_map], 0x504d4d51
    mov dword [memory_map + 4], 0x00010001 ; Version 1, status 1 until complete.
    xor ebx, ebx
    mov di, memory_entries
    mov bp, 256                          ; Bound firmware calls, even for ignored entries.
.next:
    mov dword [es:di + 20], 1
    mov eax, 0xe820
    mov ecx, memory_entry_size
    mov edx, smap
    push bp
    push di
    push ds
    push es
    int 0x15
    pop es
    pop ds
    pop di
    pop bp
    jc .done
    cmp eax, smap
    jne .done
    cmp ecx, 20
    je .legacy
    cmp ecx, memory_entry_size
    jne .done
    test byte [es:di + 20], 1
    jz .continue
    jmp .length
.legacy:
    mov dword [es:di + 20], 1
.length:
    mov eax, [es:di + 8]
    or eax, [es:di + 12]
    jz .continue
    add di, memory_entry_size
    inc word [memory_map + 8]
.continue:
    test ebx, ebx
    jz .success
    cmp di, memory_entries + memory_entry_size * memory_entry_limit
    jae .truncated
    dec bp
    jnz .next
.truncated:
    mov word [memory_map + 6], 2
    ret
.success:
    mov word [memory_map + 6], 0
.done:
    ret

disk_error:
    mov si, error_message
.print:
    lodsb
    test al, al
    jz .stop
    mov ah, 0x0e
    xor bx, bx
    int 0x10
    jmp .print
.stop:
    cli
.halt:
    hlt
    jmp .halt

align 4
disk_packet:
    db 0x10, 0
    dw 0                           ; patched per chunk
    dw 0, bounce_seg               ; 0x1000:0000 = 0x10000
    dq 3                           ; kernel starts at LBA 3 (after MBR + 2-sector stage2)

dest_phys dd kernel_addr
sectors_left dw KERNEL_SECTORS
chunk_count dw 0
drive db 0
error_message db 'Qian stage2 kernel load failed', 0

align 8
gdt:
    dq 0
    dq 0x00af9a000000ffff           ; 0x08: ring 0, 64-bit code
    dq 0x00cf92000000ffff           ; 0x10: ring 0, flat 32/64-bit data
    dq 0x00cf9a000000ffff           ; 0x18: ring 0, flat 32-bit code
    dq 0x00009a000000ffff           ; 0x20: ring 0, 16-bit code (64 KiB)
    dq 0x000092000000ffff           ; 0x28: ring 0, 16-bit data (64 KiB)
gdt_pointer:
    dw gdt_pointer - gdt - 1
    dd gdt

bits 64
long_mode:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov fs, ax
    mov gs, ax
    mov esp, stack_top
    xor ebp, ebp
    mov eax, kernel_addr
    jmp rax

times 1024 - ($ - $$) db 0
