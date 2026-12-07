bits 64
default rel
global _start

%define PAGE 4096
%define TARGET 0x60001000
%define SYS_WRITE_BYTE 0
%define SYS_EXIT 1
%define SYS_MAP 13
%define SYS_UNMAP 14
%define SYS_SWAP_OUT 28

%macro qcall 1-4 0, 0, 0
    mov rdi, %2
    mov rsi, %3
    mov rdx, %4
    mov eax, %1
    int 0x80
%endmacro

%macro expect 1
    cmp rax, %1
    jne fail
%endmacro

%macro swap_and_check 1
    qcall SYS_MAP, TARGET, PAGE, 3
    expect TARGET
    mov edi, TARGET
    mov ecx, PAGE
    mov al, %1
    rep stosb
    qcall SYS_SWAP_OUT, TARGET
    expect 0
    mov edi, TARGET
    mov ecx, PAGE
    mov al, %1
    repe scasb
    jne fail
%endmacro

section .text
_start:
    cld
    mov r15d, 236
    swap_and_check 0x5c
    qcall SYS_WRITE_BYTE, 'A'

    mov r15d, 237
    qcall SYS_UNMAP, TARGET, PAGE
    expect 0
    swap_and_check 0xa6
    qcall SYS_WRITE_BYTE, 'B'
    qcall SYS_EXIT, 0
    ud2

fail:
    qcall SYS_EXIT, r15
    ud2
