bits 64
default rel
global _start

%define PAGE 4096
%define TARGET 0x60001000
%define CONTROL 0x60200000
%define STACK 0x60201000
%define OBSERVER_READY (CONTROL + 0)
%define OBSERVER_RELEASE (CONTROL + 4)
%define PARENT_READY (CONTROL + 8)
%define SIBLING_READY (CONTROL + 12)
%define OBSERVER_STATUS 41
%define SIBLING_STATUS 42

%define SYS_WRITE_BYTE 0
%define SYS_EXIT 1
%define SYS_WAIT 8
%define SYS_MAP 13
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_FUTEX_WAIT 17
%define SYS_FUTEX_WAKE 18
%define SYS_THREAD 24

%macro qcall 2-4 0, 0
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

%macro wait_flag 1
    mov ecx, 16000000
%%poll:
    cmp dword [abs %1], 1
    je %%ready
    pause
    dec ecx
    jnz %%poll
    jmp fail
%%ready:
%endmacro

section .text
_start:
    mov r15d, 110
    qcall SYS_MAP, TARGET, PAGE, 3
    expect TARGET
    mov word [abs TARGET], 0x4a35
    qcall SYS_MAP_SHARED, CONTROL, PAGE, 3
    expect CONTROL
    mov dword [abs OBSERVER_RELEASE], 0

    qcall SYS_FORK, 0
    test rax, rax
    jz observer
    expect 2

    mov r15d, 111
    wait_flag OBSERVER_READY
    qcall SYS_MAP, STACK, PAGE, 3
    expect STACK
    mov qword [abs STACK + PAGE - 8], 0
    lea rdi, [sibling]
    mov esi, STACK + PAGE
    xor edx, edx
    mov eax, SYS_THREAD
    syscall
    expect 3

    mov r15d, 112
    mov dword [abs PARENT_READY], 1
    wait_flag SIBLING_READY
    ; Both stores enter their first COW fault before the scheduler commits
    ; either because both CPUs have already dispatched the shared root.
    mov byte [abs TARGET], 0x6c
    qcall SYS_WAIT, 3
    expect SIBLING_STATUS
    cmp word [abs TARGET], 0x976c
    jne fail

    mov r15d, 113
    mov dword [abs OBSERVER_RELEASE], 1
    qcall SYS_FUTEX_WAKE, OBSERVER_RELEASE, 1
    expect 1
    qcall SYS_WAIT, 2
    expect OBSERVER_STATUS
    qcall SYS_WRITE_BYTE, 'C'
    qcall SYS_EXIT, 0
    ud2

sibling:
    mov r15d, 114
    mov dword [abs SIBLING_READY], 1
    wait_flag PARENT_READY
    mov byte [abs TARGET + 1], 0x97
    qcall SYS_EXIT, SIBLING_STATUS
    ud2

observer:
    mov r15d, 115
    mov dword [abs OBSERVER_READY], 1
    ; Block on CPU 1 so the sibling can use that core. Keep the original
    ; private page mapped in this process until both writers finish.
    qcall SYS_FUTEX_WAIT, OBSERVER_RELEASE, 0
    expect 0
    cmp word [abs TARGET], 0x4a35
    jne fail
    qcall SYS_WRITE_BYTE, 'O'
    qcall SYS_EXIT, OBSERVER_STATUS
    ud2

fail:
    qcall SYS_EXIT, r15
    ud2
