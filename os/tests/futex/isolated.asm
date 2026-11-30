bits 64
default rel

global _start

%define BASE 0x601ff000

section .text
_start:
    mov edi, BASE
    mov esi, 0x1000
    mov edx, 3
    mov eax, 16                 ; map_shared_anon
    int 0x80
    mov r15d, 190
    cmp rax, BASE
    jne fail
    mov edx, BASE
    mov dword [rdx + 8], 0x32545125
    cmp dword [rdx], 0
    jne fail
    mov edi, BASE
    mov esi, 1
    mov eax, 18                 ; futex_wake
    int 0x80
    mov r15d, 191
    test rax, rax
    jne fail
    mov edi, 25
    jmp exit
fail:
    mov edi, r15d
exit:
    mov eax, 1
    int 0x80
    ud2

section .data
    db 0
