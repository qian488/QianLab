bits 64
default rel

global _start

%define SECTOR 512
%define PAGE 4096

%macro read_disk 3
    mov edi, %1
    lea rsi, [%2]
    mov edx, %3
    mov eax, 23
    int 0x80
%endmacro

section .text
_start:
    mov r15d, 111
    read_disk 1, buffer, 0
    cmp rax, -22
    jne fail
    read_disk 1, buffer, 9
    cmp rax, -22
    jne fail

    mov r15d, 112
    mov byte [buffer + SECTOR], 0xaa
    read_disk 1, buffer, 1
    cmp rax, -19
    je absent
    cmp rax, SECTOR
    jne fail
    cmp byte [buffer], 1
    jne fail
    cmp byte [buffer + SECTOR - 1], 0xfe
    jne fail
    cmp byte [buffer + SECTOR], 0xaa
    jne fail

    mov r15d, 113
    mov word [buffer + PAGE - 2], 0x5aa5
    ; Sector 6 succeeds before the second sector may report an injected error.
    read_disk 6, buffer + PAGE - 2, 2
    cmp rax, -5
    je device_error
    cmp rax, 2 * SECTOR
    jne fail
    cmp byte [buffer + PAGE - 2], 6
    jne fail
    cmp byte [buffer + PAGE - 1], 9
    jne fail
    cmp byte [buffer + PAGE + SECTOR - 2], 7
    jne fail
    movzx r14d, byte [buffer + PAGE + 2 * SECTOR - 3]
    cmp r14d, 0x04
    je remaining
    cmp r14d, 0x05
    jne fail

remaining:
    mov r15d, 114
    read_disk 31, buffer, 1
    cmp rax, SECTOR
    jne fail
    cmp byte [buffer], 31
    jne fail
    cmp byte [buffer + SECTOR - 1], 0x1c
    jne fail

    mov r15d, 115
    mov byte [buffer], 0xaa
    read_disk 64, buffer, 1
    cmp rax, -22
    jne fail
    cmp byte [buffer], 0xaa
    jne fail

    mov r15d, 116
    mov byte [buffer + SECTOR], 0xaa
    read_disk 63, buffer, 4
    cmp rax, SECTOR              ; Only the final sector exists.
    jne fail
    cmp byte [buffer], 63
    jne fail
    cmp byte [buffer + SECTOR - 1], 0x3c
    jne fail
    cmp byte [buffer + SECTOR], 0xaa
    jne fail

    mov r15d, 117
    mov word [buffer_end - 2], 0x5aa5
    read_disk 31, buffer_end - 2, 1
    cmp rax, -14                 ; The second destination page is absent.
    jne fail
    cmp word [buffer_end - 2], 0x5aa5
    jne fail
    mov edi, r14d
    jmp output

device_error:
    mov r15d, 118
    cmp word [buffer + PAGE - 2], 0x5aa5
    jne fail
    read_disk 31, buffer, 1      ; A later command recovers the channel.
    cmp rax, SECTOR
    jne fail
    cmp byte [buffer], 31
    jne fail
    mov edi, 5
    jmp output

absent:
    mov r15d, 119
    cmp byte [buffer], 0
    jne fail
    mov edi, 19

output:
    mov eax, 2
    int 0x80
    xor edi, edi
    jmp exit
fail:
    mov edi, r15d
exit:
    mov eax, 1
    int 0x80
    ud2

section .data
    db 0

section .bss align=4096
buffer:
    resb 2 * PAGE
buffer_end:
