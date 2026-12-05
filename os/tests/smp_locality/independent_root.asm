bits 64
default rel
global _start

%define PAGE 4096
%define TARGET 0x601ff000
%define OBSERVER_PAGE 0x60010000
%define CONTROL 0x60400000
%define WORKER_STACKS 0x60600000
%define WORKERS_READY (CONTROL + 8)
%define WORKERS_WARM (CONTROL + 12)
%define RANGE_CHANGED (CONTROL + 16)
%define OBSERVER_READY (CONTROL + 20)

%macro call_os 1-4 0, 0, 0
    mov edi, %2
    mov esi, %3
    mov edx, %4
    mov eax, %1
    syscall
%endmacro

%macro expect 1
    cmp rax, %1
    jne fail
%endmacro

%macro await 2
    mov ecx, 300000000
%%poll:
    cmp dword [abs %1], %2
    je %%ready
    pause
    dec ecx
    jnz %%poll
    jmp fail
%%ready:
%endmacro

section .text
_start:
    call_os 16, CONTROL, PAGE, 3
    expect CONTROL
    mov qword [abs CONTROL], 0
    call_os 13, WORKER_STACKS, 2 * PAGE, 3
    expect WORKER_STACKS
    mov r12d, WORKER_STACKS + PAGE
    mov r13d, 2
.spawn:
    mov qword [r12 - 8], 0
    lea rdi, [worker]
    mov esi, r12d
    xor edx, edx
    mov eax, 24
    syscall
    expect r13
    add r12d, PAGE
    inc r13d
    cmp r13d, 4
    jne .spawn

    call_os 15
    test rax, rax
    jz observer
    expect 4
    await OBSERVER_READY, 1
    ; Both target pages are populated after fork and belong only to the
    ; parent's address space. They straddle a page-table boundary.
    call_os 13, TARGET, 2 * PAGE, 3
    expect TARGET
    mov byte [abs TARGET], 0x35
    mov byte [abs TARGET + PAGE], 0x4a
    mov dword [abs WORKERS_READY], 1
    await WORKERS_WARM, 2
    call_os 14, TARGET, 2 * PAGE
    expect 0
    mov dword [abs RANGE_CHANGED], 1
    ; Thread creation starts both workers at the same entry, so either may
    ; increment WORKERS_WARM first. Both must acknowledge the completed range.
    call_os 8, 2
    expect 41
    call_os 8, 3
    expect 41
    call_os 8, 4
    expect 43
    call_os 13, TARGET, 2 * PAGE, 3
    expect TARGET
    cmp byte [abs TARGET], 0
    jne fail
    cmp byte [abs TARGET + PAGE], 0
    jne fail
    call_os 1
    ud2

worker:
    await WORKERS_READY, 1
    cmp byte [abs TARGET], 0x35
    jne fail
    cmp byte [abs TARGET + PAGE], 0x4a
    jne fail
    lock inc dword [abs WORKERS_WARM]
    await RANGE_CHANGED, 1
    call_os 1, 41
    ud2

observer:
    call_os 13, OBSERVER_PAGE, PAGE, 3
    expect OBSERVER_PAGE
    mov dword [abs OBSERVER_READY], 1
    ; The kernel writes the first control qword after deferring an ACK.
    await CONTROL, 1
    cmp byte [abs OBSERVER_PAGE], 0
    jne fail
    mov byte [abs OBSERVER_PAGE], 0x73
    cmp byte [abs OBSERVER_PAGE], 0x73
    jne fail
    call_os 1, 43
    ud2

fail:
    call_os 1, 101
    ud2
