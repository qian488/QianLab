bits 64
default rel
global _start

%define CONTROL 0x60000000
%define FIRST 0x60001000
%define SECOND 0x60002000

section .text
_start:
    mov edi, CONTROL
    mov esi, FIRST
    mov edx, SECOND
    cmp byte [rsi], 0x35
    jne .failed
    cmp byte [rdx], 0x4a
    jne .failed
    mov qword [rdi], 1
    cmp byte [rdi + 8], 0
    je .wait

    ; Report a harmless value. The scheduler keeps us stopped on the kernel
    ; CR3 until the range IPI has acknowledged the switch away from this root.
    mov eax, 2
    syscall
.wait:
    cmp qword [rdi], 2
    je .replaced
    pause
    jmp .wait
.replaced:
    cmp byte [rsi], 0x6c
    jne .failed
    cmp byte [rdx], 0x97
    jne .failed
    xor edi, edi
    jmp .exit
.failed:
    mov edi, 1
.exit:
    mov eax, 1
    syscall
    ud2
