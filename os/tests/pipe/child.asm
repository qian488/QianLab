bits 64
default rel

global _start

%define SYS_EXIT  1
%define SYS_KEY   3
%define SYS_READ  5
%define SYS_CLOSE 6
%define SYS_WRITE 10

%macro key_gate 1
    mov eax, SYS_KEY
    int 0x80
    cmp rax, %1
    jne fail
%endmacro

%macro read_pipe 2
    xor edi, edi
    lea rsi, [%1]
    mov edx, %2
    mov eax, SYS_READ
    int 0x80
%endmacro

section .text
_start:
%ifdef WRITER
    mov r15d, 82
    key_gate 0x1e
    mov edi, 1
    lea rsi, [initial_bytes]
    mov edx, 3
    mov eax, SYS_WRITE
    int 0x80
    cmp rax, 3
    jne fail
%elifdef READER
    mov r15d, 83
    key_gate 0x30
    read_pipe buffer, 8
    cmp rax, 8
    jne fail
    mov rax, 0x4847464544434241
    cmp qword [buffer], rax
    jne fail

    mov r15d, 84
    xor ebx, ebx
finish_stream:
    lea rsi, [buffer]
    add rsi, rbx
    mov edx, 16
    sub edx, ebx
    xor edi, edi
    mov eax, SYS_READ
    int 0x80
    test rax, rax
    jle fail
    add ebx, eax
    cmp ebx, 16
    jb finish_stream
    jne fail
    mov rax, 0x504f4e4d4c4b4a49
    cmp qword [buffer], rax
    jne fail
    mov rax, 0x7877767574737271
    cmp qword [buffer + 8], rax
    jne fail
    read_pipe buffer, 1
    test rax, rax
    jne fail
%elifdef FAULT
    mov r15d, 85
    key_gate 0x2e
    ud2
%elifdef CLOSER
    mov r15d, 86
    key_gate 0x20
    mov edi, 1
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail
%else
    %error Select WRITER, READER, FAULT, or CLOSER.
%endif
    xor edi, edi
    jmp exit
fail:
    mov edi, r15d
exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

initial_bytes: db "ABC"

section .data
    db 0

section .bss
buffer: resb 16
