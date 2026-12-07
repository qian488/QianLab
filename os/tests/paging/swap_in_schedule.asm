bits 64
default rel
global _start

%ifndef HOLD_GATE
    %define HOLD_GATE 0
%endif
%ifndef PERMANENT_ERROR
    %define PERMANENT_ERROR 0
%endif

%ifndef CHECK_NX
    %define CHECK_NX 0
%endif

%ifndef CHECK_READONLY
    %define CHECK_READONLY 0
%endif

%define PAGE 4096
%define TARGET 0x60001000
%define WORKER_PAGE 0x60008000
%define READER 2
%define WORKER 3
%define TICKS 4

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
    mov r15d, 201
    syscall 36, 1, 3
    expect 0
    syscall 36, 0, 1
    expect 0

    syscall 15, 0
    test rax, rax
    jz reader
    expect READER
    syscall 15, 0
    test rax, rax
    jz worker
    expect WORKER

    mov r15d, 202
    syscall 8, READER
%if PERMANENT_ERROR || CHECK_NX || CHECK_READONLY
    expect -5
%else
    expect 0
%endif
    syscall 8, WORKER
    cmp rax, TICKS
    jb fail
    syscall 2, rax
    syscall 1, 0
    ud2

reader:
    mov r15d, 203
    syscall 36, 1, 2
    expect 0
    syscall 13, TARGET, PAGE, 3
    expect TARGET
    mov edi, TARGET
    xor ecx, ecx
.fill:
    imul eax, ecx, 13
    mov edx, ecx
    shr edx, 9
    lea eax, [rax + rdx + 37]
    mov [rdi + rcx], al
    inc ecx
    cmp ecx, PAGE
    jb .fill
    syscall 28, TARGET
    expect 0
    ; The kernel owns slot zero until the saved page has been restored.
    syscall 44, 35, _start, 1
    expect -16
    syscall 0, 'G'

    mov r15d, 204
%if CHECK_READONLY
    syscall 26, TARGET, PAGE, 1
    expect 0
    syscall 0, 'R'
    ; The first access since swap-out is a write to a read-only region.
    mov byte [abs TARGET + PAGE - 1], 0x5a
    jmp fail
%else
    syscall 0, 'R'
    mov edi, TARGET
    xor ecx, ecx
.verify:
    imul eax, ecx, 13
    mov edx, ecx
    shr edx, 9
    lea eax, [rax + rdx + 37]
    cmp [rdi + rcx], al
    jne fail
    inc ecx
    cmp ecx, PAGE
    jb .verify
    mov byte [abs TARGET + PAGE - 1], 0x5a
    cmp byte [abs TARGET + PAGE - 1], 0x5a
    jne fail
    syscall 0, 'D'
%if CHECK_NX
    mov byte [abs TARGET], 0xc3
    mov eax, TARGET
    call rax
    jmp fail
%endif
    syscall 1, 0
    ud2
%endif

worker:
    mov r15d, 205
%ifdef FAULT_DURING_IO
.wait_irq:
    syscall 42, 1
    cmp rax, 1
    jne .wait_irq
    syscall 13, WORKER_PAGE, PAGE, 3
    expect WORKER_PAGE
    mov byte [abs WORKER_PAGE], 0x5d
    cmp byte [abs WORKER_PAGE], 0x5d
    jne fail
%endif
    syscall 37, 0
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
    cmp rax, TICKS
    jb .compute
    mov r13, rax
    syscall 0, 'W'
%if !HOLD_GATE
    syscall 42, 0
    expect 0
%endif
    syscall 1, r13
    ud2

fail:
    syscall 1, r15
    ud2
