bits 64
default abs

global _start

%define BASE 0x60200000
%define PAGE_SIZE 0x1000
%define SYS_EXIT 1
%define SYS_PRINT 2
%define SYS_WAIT 8
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_FUTEX_WAKE 18
%define SYS_FUTEX_WAIT_TIMED 19
%define EAGAIN -11
%define EINVAL -22
%define ETIMEDOUT -110

%macro timed_wait 2-3 BASE
    mov edi, %3
    mov esi, %1
    mov rdx, %2
    mov eax, SYS_FUTEX_WAIT_TIMED
    int 0x80
%endmacro

%macro wake 0
    mov edi, BASE
    mov esi, 1
    mov eax, SYS_FUTEX_WAKE
    int 0x80
%endmacro

section .text
_start:
    mov edi, BASE
    mov esi, PAGE_SIZE
    mov edx, 3
    mov eax, SYS_MAP_SHARED
    int 0x80
    cmp rax, BASE
    jne fail
    mov dword [BASE], 0

    mov eax, SYS_FORK
    int 0x80
    test rax, rax
    jz child_short
    cmp rax, 2
    jne fail

    mov eax, SYS_FORK
    int 0x80
    test rax, rax
    jz child_long
    cmp rax, 3
    jne fail

    ; Waiting for the first child blocks the parent while both children wait.
    mov edi, 2
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, 101
    jne fail

    ; The short waiter must have timed out. The long waiter is still queued.
    wake
    cmp rax, 1
    jne fail
    mov edi, 3
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, 102
    jne fail

    ; Keep the guest running past the original long deadline on another word.
    timed_wait 0, 45, BASE + 4
    cmp rax, ETIMEDOUT
    jne fail

    ; Neither completed waiter can be selected after both original deadlines.
    wake
    test rax, rax
    jne fail

    timed_wait 1, 0
    cmp rax, EAGAIN
    jne fail
    timed_wait 0, 0
    cmp rax, ETIMEDOUT
    jne fail
    timed_wait 0, -1
    cmp rax, EINVAL
    jne fail

    mov edi, 1918
    mov eax, SYS_PRINT
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    jmp exit

child_short:
    timed_wait 0, 4
    cmp rax, ETIMEDOUT
    jne fail
    mov edi, 101
    jmp exit

child_long:
    timed_wait 0, 40
    test rax, rax
    jne fail
    mov edi, 102

exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

fail:
    mov edi, 200
    jmp exit
