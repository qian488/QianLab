bits 64
default rel

global _start

%ifndef COMMIT
    %define COMMIT 0
%endif
%ifndef RECOVER
    %define RECOVER 0
%endif
%ifndef FIRST
    %define FIRST 1
%endif
%ifndef SECOND
    %define SECOND FIRST
%endif

%macro verify_home 2
    mov edi, %1
    lea rsi, [buffer]
    mov edx, 1
    mov eax, 23
    int 0x80
    cmp rax, 512
    jne fail
    cmp qword [buffer], %2
    jne fail
    lea rdi, [buffer + 8]
    mov ecx, 504
    mov al, %1 + %2
    repe scasb
    jne fail
%endmacro

section .text
_start:
%if COMMIT
    mov r15d, 76
    lea rdi, [payload]
    mov eax, 46
    int 0x80
    test rax, rax
    jne fail
%endif
    mov r15d, 77
    mov eax, 47
    int 0x80
    cmp rax, RECOVER
    jne fail
    mov r15d, 78
    verify_home 16, FIRST
    mov r15d, 79
    verify_home 17, SECOND
    xor r15d, r15d
fail:
    mov edi, r15d
    mov eax, 1
    int 0x80

section .rodata
payload:
    dq 2
    times 504 db 18
    dq 2
    times 504 db 19

section .data
buffer: times 512 db 0
