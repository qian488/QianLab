bits 64
default rel

global _start

%define SYS_EXIT 1
%define SYS_KEY 3
%define SYS_WRITE 10

section .text
_start:
%ifdef WRITER_A
    mov r15d, 216
    mov eax, SYS_KEY
    int 0x80
    cmp rax, 0x1e
    jne fail
    mov edi, 1
    lea rsi, [letter]
    mov edx, 1
%elifdef WRITER_B
    mov r15d, 217
    mov eax, SYS_KEY
    int 0x80
    cmp rax, 0x30
    jne fail
    mov edi, 3
    lea rsi, [letter]
    mov edx, 1
%else
    %error Select WRITER_A or WRITER_B.
%endif
    mov eax, SYS_WRITE
    int 0x80
    cmp rax, 1
    jne fail
    mov eax, SYS_KEY
    int 0x80
%ifdef WRITER_A
    cmp rax, 0x2e
%else
    cmp rax, 0x20
%endif
    jne fail
    xor edi, edi
    jmp exit
fail:
    mov edi, r15d
exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

%ifdef WRITER_A
letter: db 'A'
%else
letter: db 'B'
%endif

section .data
    db 0
