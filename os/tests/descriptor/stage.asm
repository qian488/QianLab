bits 64
default rel

global _start

%define SYS_EXIT 1
%define SYS_READ 5
%define SYS_WRITE 10

section .text
_start:
%ifdef PRODUCER
    mov r15d, 237
    mov edi, 5                 ; Only the redirected writer remains open.
    lea rsi, [input]
    mov edx, 1
    mov eax, SYS_WRITE
    int 0x80
    cmp rax, -9
    jne fail
    mov edi, 1
    lea rsi, [input]
    mov edx, 5
    mov eax, SYS_WRITE
    int 0x80
    cmp rax, 5
    jne fail
    mov edi, 31
%elifdef UPPER
    mov r15d, 238
    xor edi, edi
    lea rsi, [buffer]
    mov edx, 5
    mov eax, SYS_READ
    int 0x80
    cmp rax, 5
    jne fail
    cmp dword [buffer], 'qian'
    jne fail
    cmp byte [buffer + 4], '!'
    jne fail

    mov r15d, 239
    xor edi, edi
    lea rsi, [buffer + 4]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80                   ; All copies of the first writer must close.
    test rax, rax
    jne fail
    and dword [buffer], 0xdfdfdfdf
    mov edi, 1
    lea rsi, [buffer]
    mov edx, 5
    mov eax, SYS_WRITE
    int 0x80
    cmp rax, 5
    jne fail
    mov edi, 32
%else
    %error Select PRODUCER or UPPER.
%endif
    jmp exit
fail:
    mov edi, r15d
exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

input: db "qian!"

section .data
    db 0

section .bss
buffer: resb 5
