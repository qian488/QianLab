bits 64
default rel
global _start

%define PAGE 4096
%define CONTROL 0x60200000
%define TARGET 0x60001000
%define WORKER_PAGE 0x60008000
%define FUTEX_WORD 0
%define REQUESTED_ROUND 64
%define WAITING_ROUND 128
%define READER_STATUS 71
%define EAGAIN -11

%define SYS_EXIT 1
%define SYS_WAIT 8
%define SYS_MAP 13
%define SYS_UNMAP 14
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_FUTEX_WAIT 17
%define SYS_FUTEX_WAKE 18
%define SYS_SWAP_OUT 28
%define SYS_DISK_GATE 42

%macro qcall 1-4 0, 0, 0
    mov rdi, %2
    mov rsi, %3
    mov rdx, %4
    mov eax, %1
    syscall
%endmacro

%macro expect 1
    cmp rax, %1
    jne fail
%endmacro

%macro await_round 1
%%wait:
    pause
    cmp [r14 + %1], r12d
    jne %%wait
%endmacro

section .text
_start:
    mov r15d, 201
    mov r14d, CONTROL
    qcall SYS_MAP_SHARED, CONTROL, PAGE, 3
    expect CONTROL
    mov dword [r14 + FUTEX_WORD], 0
    mov r12d, 1

    qcall SYS_FORK
    test rax, rax
    jz reader
    expect 2

worker_round:
    mov r15d, 202
    qcall SYS_MAP, WORKER_PAGE, PAGE, 3
    expect WORKER_PAGE
    await_round REQUESTED_ROUND
.wait_irq:
    qcall SYS_DISK_GATE, 1
    test rax, rax
    jz .wait_irq
    expect 1

    ; Fault a fresh private page while the reader's first sector is gated.
    cmp dword [abs WORKER_PAGE], 0
    jne fail
    mov [abs WORKER_PAGE], r12d
    qcall SYS_UNMAP, WORKER_PAGE, PAGE
    expect 0
    qcall SYS_DISK_GATE
    expect 0

.await_reader:
    mov eax, [r14 + WAITING_ROUND]
    cmp eax, r12d
    je .wake_reader
    ; Park the BSP so an ATA IRQ can advance the read immediately.
    qcall SYS_FUTEX_WAIT, CONTROL + WAITING_ROUND, rax
    test rax, rax
    jz .await_reader
    cmp rax, EAGAIN
    je .await_reader
    jmp fail
.wake_reader:
    qcall SYS_FUTEX_WAKE, CONTROL + FUTEX_WORD, 1
    test rax, rax
    jz .wake_reader
    expect 1
    inc r12d
    cmp r12d, ROUNDS
    jbe worker_round

    mov r15d, 203
    qcall SYS_WAIT, 2
    expect READER_STATUS
    qcall SYS_EXIT, 0
    ud2

reader:
    mov r15d, 204
    qcall SYS_MAP, TARGET, PAGE, 3
    expect TARGET
reader_round:
    mov r15d, 205
    mov edi, TARGET
    mov ecx, PAGE / 8
    mov eax, r12d
    rep stosq
    qcall SYS_SWAP_OUT, TARGET
    expect 0
    mov [r14 + REQUESTED_ROUND], r12d

    mov r15d, 206
    mov edi, TARGET
    mov ecx, PAGE / 8
    mov eax, r12d
    repe scasq
    jne fail

    ; Keep the futex word unchanged until the worker confirms a real wake.
    mov [r14 + WAITING_ROUND], r12d
    qcall SYS_FUTEX_WAKE, CONTROL + WAITING_ROUND, 1
    cmp rax, 1
    ja fail
    qcall SYS_FUTEX_WAIT, CONTROL + FUTEX_WORD
    expect 0
    inc r12d
    cmp r12d, ROUNDS
    jbe reader_round
    qcall SYS_EXIT, READER_STATUS
    ud2

fail:
    qcall SYS_EXIT, r15
    ud2
