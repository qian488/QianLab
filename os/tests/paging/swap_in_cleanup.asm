bits 64
default rel
global _start

%define PAGE 4096
%define TARGET 0x60001000

%macro syscall 2-4 0, 0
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

section .text
_start:
    mov r15d, 211
    syscall 15, 0
    test rax, rax
    jz reader
    expect 2

    ; In this image syscall 42 with argument 1 observes a gated IRQ.
    ; Leave the gate closed and let scheduler cleanup abort the read.
.wait_irq:
    syscall 42, 1
    test rax, rax
    jz .wait_irq
    expect 1
    syscall 0, 'X'
    syscall 1, 0
    ud2

reader:
    mov r15d, 212
    syscall 13, TARGET, PAGE, 3
    expect TARGET
    mov edi, TARGET
    mov ecx, PAGE
    mov al, 0x5c
    rep stosb
    syscall 28, TARGET
    expect 0

    cmp byte [abs TARGET], 0x5c
    jne fail
    ; Reaching this marker means the page was installed before cleanup.
    syscall 0, 'D'
fail:
    syscall 1, r15
    ud2
