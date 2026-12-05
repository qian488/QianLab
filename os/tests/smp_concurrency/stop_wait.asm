bits 64
default rel
global _start

%define STACK 0x60200000
%define PAGE 4096

section .text
_start:
    mov edi, STACK
    mov esi, PAGE
    mov edx, 3
    mov eax, 13
    syscall
    cmp rax, STACK
    jne fail
    mov qword [abs STACK + PAGE - 8], 0
    lea rdi, [worker]
    mov esi, STACK + PAGE
    xor edx, edx
    mov eax, 24
    syscall
    cmp rax, 2
    jne fail

    mov ecx, 16000000
.wait:
    cmp dword [abs STACK], 1
    je .trap
    pause
    dec ecx
    jnz .wait
    jmp fail
.trap:
    xor edi, edi
    mov eax, 25
    syscall
    jmp fail

worker:
    mov dword [abs STACK], 1
.compute:
    pause
    jmp .compute

fail:
    mov edi, 101
    mov eax, 1
    syscall
    ud2
