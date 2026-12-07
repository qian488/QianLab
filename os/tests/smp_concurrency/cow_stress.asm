bits 64
default rel
global _start

%ifndef ROUNDS
%define ROUNDS 10000
%endif

%define PAGE 4096
%define TARGET 0x60001000
%define CONTROL 0x60200000
%define STACK 0x60201000
%define OBSERVER_READY (CONTROL + 0)
%define OBSERVER_RELEASE (CONTROL + 4)
%define PARENT_READY (CONTROL + 8)
%define SIBLING_READY (CONTROL + 12)
%define PARENT_WRITING (CONTROL + 16)
%define OBSERVER_STATUS 41
%define SIBLING_STATUS 42

%define SYS_WRITE_BYTE 0
%define SYS_EXIT 1
%define SYS_OPEN 4
%define SYS_READ 5
%define SYS_WAIT 8
%define SYS_MAP 13
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_FUTEX_WAIT 17
%define SYS_FUTEX_WAKE 18
%define SYS_THREAD 24
%define SYS_PROTECT 26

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
    mov r15d, 100
    qcall SYS_MAP, TARGET, PAGE, 3
    expect TARGET
    qcall SYS_MAP_SHARED, CONTROL, PAGE, 3
    expect CONTROL
    qcall SYS_MAP, STACK, PAGE, 3
    expect STACK
    mov qword [abs STACK + PAGE - 8], 0

    lea rdi, [probe_path]
    mov esi, probe_length
    mov eax, SYS_OPEN
    syscall
    test rax, rax
    js fail
    mov rbx, rax
    mov r12d, 1

.next_round:
    mov r15d, 101
    mov word [abs TARGET], r12w
    qcall SYS_PROTECT, TARGET, PAGE, 1
    expect 0
    qcall SYS_READ, rbx, TARGET, 1
    expect -14
    cmp word [abs TARGET], r12w
    jne fail

    xor eax, eax
    mov qword [abs OBSERVER_READY], rax
    mov qword [abs PARENT_READY], rax
    mov dword [abs PARENT_WRITING], eax
    qcall SYS_FORK, 0
    test rax, rax
    jz observer
    js fail
    mov r13, rax

    mov r15d, 102
    wait_flag OBSERVER_READY
    lea rdi, [sibling]
    mov esi, STACK + PAGE
    xor edx, edx
    mov eax, SYS_THREAD
    syscall
    test rax, rax
    jle fail
    mov r14, rax

    mov r15d, 103
    mov dword [abs PARENT_READY], 1
    wait_flag SIBLING_READY
    mov eax, r12d
    not al
    ; Each CPU has entered the shared root before the first store. The first
    ; stopped CPU must wait for its peer before it can publish a replacement.
    mov dword [abs PARENT_WRITING], 1
    mov byte [abs TARGET], al
    qcall SYS_WAIT, r14
    expect SIBLING_STATUS
    mov eax, r12d
    not al
    cmp byte [abs TARGET], al
    jne fail
    cmp byte [abs TARGET + 1], 0x97
    jne fail

    mov r15d, 104
    mov dword [abs OBSERVER_RELEASE], 1
    qcall SYS_FUTEX_WAKE, OBSERVER_RELEASE, 1
    expect 1
    qcall SYS_WAIT, r13
    expect OBSERVER_STATUS
    qcall SYS_WRITE_BYTE, 'C'
    inc r12d
    cmp r12d, ROUNDS
    jbe .next_round
    qcall SYS_EXIT, 0
    ud2

sibling:
    mov r15d, 105
    wait_flag PARENT_READY
    ; The parent is running this root and waiting for SIBLING_READY, so the
    ; permission change must be published and acknowledged by the other CPU.
    qcall SYS_PROTECT, TARGET, PAGE, 3
    expect 0
    mov dword [abs SIBLING_READY], 1
    wait_flag PARENT_WRITING
    mov byte [abs TARGET + 1], 0x97
    qcall SYS_EXIT, SIBLING_STATUS
    ud2

observer:
    mov r15d, 106
    mov dword [abs OBSERVER_READY], 1
    qcall SYS_FUTEX_WAIT, OBSERVER_RELEASE, 0
    expect 0
    cmp word [abs TARGET], r12w
    jne fail
    qcall SYS_EXIT, OBSERVER_STATUS
    ud2

fail:
    qcall SYS_EXIT, r15
    ud2

probe_path: db "/etc/cow-probe"
probe_length equ $ - probe_path
