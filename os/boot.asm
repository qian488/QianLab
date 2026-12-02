; The BIOS loads this sector at 0x7c00 and passes the drive in DL.
bits 16
org 0x7c00

kernel_addr equ 0x10000
pml4 equ 0x1000
pdpt equ 0x2000
page_dir equ 0x3000
; QEMU PC reserves the conventional-memory area from 0x9fc00 for the BIOS.
; Keep the boot CPU stack below it and above the kernel's 0x80000 link limit.
stack_top equ 0x9f000
memory_map equ 0x5000
memory_entries equ memory_map + 16
memory_entry_size equ 24
memory_entry_limit equ 64
smap equ 0x534d4150

    jmp 0x0000:boot
boot:
    cli
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x7c00
    cld
    sti
    mov [drive], dl

    ; Read one sector per EDD call so the buffer never crosses 64 KiB.
.read_sector:
    mov dl, [drive]
    mov si, disk_packet
    mov ah, 0x42
    int 0x13
    jc disk_error
    add word [disk_packet + 6], 32
    inc word [disk_packet + 8]
    dec word [sectors_left]
    jnz .read_sector

    mov ax, 0x0013                 ; VGA 320 x 200, 8-bit indexed color
    int 0x10
    cld
    xor ax, ax
    mov ds, ax
    mov es, ax
    call read_memory_map
    cli
    cld
    xor ax, ax
    mov ds, ax
    mov es, ax

    in al, 0x92
    and al, 0xfe                   ; Leave fast reset deasserted.
    or al, 2                       ; Enable A20.
    out 0x92, al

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
    dw 1, 0, kernel_addr >> 4
    dq 1
sectors_left dw KERNEL_SECTORS
drive db 0
error_message db 'Qian boot disk read failed', 0

align 8
gdt:
    dq 0
    dq 0x00af9a000000ffff           ; ring 0, 64-bit code
    dq 0x00cf92000000ffff           ; ring 0, data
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

times 510 - ($ - $$) db 0
dw 0xaa55
