bits 64
default rel

global _start

%define BASE 0x60200000
%define SYS_EXIT 1
%define SYS_WAIT 8
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_FUTEX_WAKE 18
%define SYS_FUTEX_WAIT_TIMED 19
%define ETIMEDOUT -110

%macro wait_child 2
    mov edi, %1
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, %2
    jne fail
%endmacro

%macro wake 0
    lea rdi, [r14 + r12 * 4]
    mov esi, 1
    mov eax, SYS_FUTEX_WAKE
    int 0x80
%endmacro

section .text
_start:
    mov r14d, BASE
    mov edi, r14d
    mov esi, 0x1000
    mov edx, 3
    mov eax, SYS_MAP_SHARED
    int 0x80
    cmp rax, r14
    jne fail
    mov dword [r14], 0
    xor r12d, r12d
    mov r13d, 2

round:
    ; Give the long waiter time to queue before the short deadline.
    mov eax, SYS_FORK
    int 0x80
    test rax, rax
    jz long_waiter
    cmp rax, r13
    jne fail

    mov eax, SYS_FORK
    int 0x80
    test rax, rax
    jz short_waiter
    lea rbx, [r13 + 1]
    cmp rax, rbx
    jne fail

    ; The short waiter exits as soon as it receives ETIMEDOUT. The parent
    ; wakes the long waiter in its first slice after reaping the short one.
    wait_child ebx, 101
    wake
    cmp rax, 1
    jne fail
    wait_child r13d, 102
    wake
    test rax, rax
    jne fail

    add r13d, 2
    inc r12d
    cmp r12d, ROUNDS
    jb round
    xor edi, edi
    jmp exit

long_waiter:
    mov r15d, 102
    mov edx, 64
    xor ebx, ebx
    jmp timed_wait

short_waiter:
    mov r15d, 101
    mov edx, 8
    mov rbx, ETIMEDOUT

timed_wait:
    lea rdi, [r14 + r12 * 4]
    xor esi, esi
    mov eax, SYS_FUTEX_WAIT_TIMED
    int 0x80
    cmp rax, rbx
    jne fail
    mov edi, r15d
    jmp exit

fail:
    mov edi, 200
exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2
