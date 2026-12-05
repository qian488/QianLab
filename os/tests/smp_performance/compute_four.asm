bits 64
default rel
global _start

%define SYS_EXIT 1
%define SYS_WAIT 8
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_FUTEX_WAIT 17
%define SYS_FUTEX_WAKE 18
%define SYS_BENCHMARK 63
%define EAGAIN -11
%define CONTROL 0x60200000
%define READY 0
%define START 64
%define RESULT 128
%define WORKERS 4
%define CHILD_STATUS 73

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

%macro wait_until 2
%%retry:
    mov esi, [r14 + %1]
    cmp esi, %2
    je %%ready
    lea rdi, [r14 + %1]
    mov eax, SYS_FUTEX_WAIT
    syscall
    test rax, rax
    jz %%retry
    cmp rax, EAGAIN
    je %%retry
    jmp fail
%%ready:
%endmacro

section .text
_start:
    mov r15d, 160
    mov r14d, CONTROL
    qcall SYS_MAP_SHARED, CONTROL, 4096, 3
    expect CONTROL
    mov dword [r14 + READY], 0
    mov ebx, 2
.fork:
    qcall SYS_FORK
    test rax, rax
    jz child
    expect rbx
    inc ebx
    cmp ebx, WORKERS
    jbe .fork
    wait_until READY, WORKERS - 1

    mov r15d, 161
    qcall SYS_BENCHMARK, 0
    expect 0
    mov dword [r14 + START], 1
    lea rdi, [r14 + START]
    mov esi, WORKERS - 1
    mov eax, SYS_FUTEX_WAKE
    syscall
    cmp rax, WORKERS - 1
    ja fail

    mov ebx, 1
    call compute
    mov r12d, ebx
    mov ebx, 2
.join:
    qcall SYS_WAIT, rbx
    expect CHILD_STATUS
    mov eax, [r14 + RESULT + rbx * 4]
    add r12, rax
    inc ebx
    cmp ebx, WORKERS
    jbe .join
    mov r15d, 162
    qcall SYS_BENCHMARK, 1, WORKERS * UNITS, r12
    expect 0
    qcall SYS_EXIT
    ud2

child:
    mov r15d, 163
    push rbx
    pop rbx
    lock inc dword [r14 + READY]
    lea rdi, [r14 + READY]
    mov esi, 1
    mov eax, SYS_FUTEX_WAKE
    syscall
    cmp rax, 1
    ja fail
    wait_until START, 1

    mov r12d, ebx
    call compute
    mov [r14 + RESULT + r12 * 4], ebx
    qcall SYS_EXIT, CHILD_STATUS
    ud2

compute:
    mov ecx, UNITS
.loop:
    imul ebx, ebx, 1664525
    add ebx, 1013904223
    dec ecx
    jnz .loop
    ret

fail:
    qcall SYS_EXIT, r15
    ud2
