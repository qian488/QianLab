bits 64
default rel
global _start

%ifndef SYNC_READ
    %define SYNC_READ 0
%endif
%ifndef HOLD_GATE
    %define HOLD_GATE 0
%endif
%ifndef PERMANENT_ERROR
    %define PERMANENT_ERROR 0
%endif

%define PAGE 4096
%define PAGE_ADDRESS 0x60001000
%define READER_PID 2
%define WORKER_PID 3
%define WORKER_TICKS 4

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
    mov r15d, 180
    ; Init stays ahead of its children until it has created both and waits.
    syscall 36, 1, 3
    expect 0
    syscall 36, 0, 1
    expect 0
    syscall 15, 0
    test rax, rax
    jz reader
    expect READER_PID
    syscall 15, 0
    test rax, rax
    jz worker
    expect WORKER_PID

    mov r15d, 181
    syscall 8, READER_PID
%if PERMANENT_ERROR
    expect -5
%else
    expect 0
%endif
    syscall 8, WORKER_PID
    cmp rax, WORKER_TICKS
    jl fail
    syscall 2, rax
    syscall 1, 0
    ud2

reader:
    mov r15d, 182
    ; The reader reaches the device request before the worker runs.
    syscall 36, 1, 2
    expect 0
%if SYNC_READ
    syscall 0, 'R'
    lea r12, [buffer]
    syscall 23, 8, r12, 8
    expect PAGE
%else
    syscall 29, PAGE_ADDRESS, 1
    expect PAGE_ADDRESS
    syscall 0, 'R'
    mov r12d, PAGE_ADDRESS
    mov al, [r12]                 ; A cold load starts the deferred IRQ request.
%endif
    syscall 0, 'D'
    mov r15d, 183
    xor ecx, ecx
.verify:
    imul eax, ecx, 13
    mov edx, ecx
    shr edx, 9
    add eax, edx
    add eax, 5
    cmp [r12 + rcx], al
    jne fail
    inc ecx
    cmp ecx, PAGE
    jb .verify
    syscall 1, 0
    ud2

worker:
    mov r15d, 184
    syscall 37, 0                ; Read this task's charged PIT ticks.
    mov r12, rax
    syscall 0, 'B'
.compute:
    mov ecx, 65536
.rotate:
    rol rbx, 7
    add rbx, rcx
    dec ecx
    jnz .rotate
    syscall 37, 0
    sub rax, r12
    cmp rax, WORKER_TICKS
    jb .compute
    mov r13, rax
    syscall 0, 'W'
%if !SYNC_READ && !HOLD_GATE
    syscall 42, 0
    expect 0
%endif
    syscall 1, r13
    ud2

fail:
    syscall 1, r15
    ud2

%if SYNC_READ
section .bss
align 4096
buffer: resb PAGE
%endif
