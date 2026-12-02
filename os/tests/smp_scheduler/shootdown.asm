bits 64
default rel
global _start
global local_entry

%define CONTROL 0x60000000
%define TARGET 0x60001000

section .text
_start:
    mov edi, CONTROL
    mov esi, TARGET
    cmp byte [rsi], 0x5a
    jne fail
    mov qword [rdi], 1
.wait:
    cmp qword [rdi], 2
    je .revoked
    pause
    jmp .wait
.revoked:
    mov al, [rsi]
fail:
    mov edi, 97
    mov eax, 1
    int 0x80
    ud2

align 256
local_entry:
    cmp qword [fs:0], 1
    jne fail
    mov edi, CONTROL
    cmp qword [rdi], 1
    jne fail
    xor eax, eax
    mov edi, 'L'
    int 0x80
    mov edi, CONTROL
    cmp qword [rdi], 2
    jne fail
    xor eax, eax
    mov edi, 'S'
    int 0x80
    mov eax, 2
    mov edi, 54321
    int 0x80
    mov eax, 1
    xor edi, edi
    int 0x80
    ud2
