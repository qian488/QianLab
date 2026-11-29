bits 64
default rel

global _start

%define SHARED 0x601ff000
%define SHARED_LENGTH 0x2000

section .text
_start:
    mov edi, SHARED
    mov esi, SHARED_LENGTH
    mov edx, 3
    mov eax, 16
    int 0x80
    mov edi, 169
    cmp rax, SHARED
    jne exit
    mov edx, SHARED + 8
    mov edi, 170
    cmp qword [rdx], 0
    jne exit
    mov qword [rdx], 0x11aa44bb
    cmp qword [rdx], 0x11aa44bb
    jne exit
    mov edi, 29
exit:
    mov eax, 1
    int 0x80
    ud2

section .data
    db 0
