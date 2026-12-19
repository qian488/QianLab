; Stage 1 BIOS boot sector (512 bytes at 0x7c00).
; Loads Stage 2 high-memory loader (2 sectors at LBA 1..2) to 0x9000 and jumps to it.
bits 16
org 0x7c00

stage2_addr equ 0x9000
stage2_sectors equ 2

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

    mov si, stage2_packet
    mov ah, 0x42
    int 0x13
    jc disk_error

    mov dl, [drive]
    jmp 0x0000:stage2_addr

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
stage2_packet:
    db 0x10, 0
    dw stage2_sectors
    dw stage2_addr, 0
    dq 1

drive db 0
error_message db 'Qian stage1 disk read failed', 0

times 510 - ($ - $$) db 0
dw 0xaa55
