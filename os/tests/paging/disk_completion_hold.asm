bits 64
default rel
global _start

%define PAGE 4096
%define CONTROL 0x60500000
%define SUCCESSOR_SUBMITTING (CONTROL + 0)
%define RELEASE_HOLDER (CONTROL + 8)
%define FIRST (CONTROL + PAGE)
%define SECOND (CONTROL + 2 * PAGE)
%define SUCCESSOR_STACK_TOP (CONTROL + 4 * PAGE)
%define HOLDER_STACK_TOP (CONTROL + 5 * PAGE)
%define SENTINEL 0x5a
%define FIRST_BYTE 0xa5
%define SECOND_BYTE 0x79

%define SYS_WRITE_BYTE 0
%define SYS_EXIT 1
%define SYS_WAIT 8
%define SYS_MAP 13
%define SYS_THREAD 24
%define SYS_READ_DISK_ASYNC 40
%define SYS_OBSERVE_DISK_GATE 42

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

%macro spawn_thread 3
    lea rdi, [%1]
    mov esi, %2
    xor edx, edx
    mov eax, SYS_THREAD
    syscall
    expect %3
%endmacro

%macro check_sector 2
    mov edi, %1
    mov ecx, 512
    mov al, %2
    repe scasb
    jne fail
%endmacro

section .text
_start:
    mov r15d, 236
    qcall SYS_MAP, CONTROL, 5 * PAGE, 3
    expect CONTROL
    mov qword [abs SUCCESSOR_SUBMITTING], 0
    mov qword [abs RELEASE_HOLDER], 0
    mov edi, FIRST
    mov ecx, 512
    mov al, SENTINEL
    rep stosb
    mov edi, SECOND
    mov ecx, 512
    rep stosb
    mov qword [abs SUCCESSOR_STACK_TOP - 8], 0
    mov qword [abs HOLDER_STACK_TOP - 8], 0
    spawn_thread successor, SUCCESSOR_STACK_TOP, 2
    spawn_thread holder, HOLDER_STACK_TOP, 3

    mov r15d, 237
    mov r10d, 2
    qcall SYS_READ_DISK_ASYNC, 1, FIRST, 1
    expect 512
    check_sector FIRST, FIRST_BYTE
    qcall SYS_WRITE_BYTE, 'A'
    qcall SYS_WAIT, 2
    expect 48
    qcall SYS_WAIT, 3
    expect 49
    qcall SYS_EXIT, 0
    ud2

successor:
    mov r15d, 238
.wait_irq:
    qcall SYS_OBSERVE_DISK_GATE, 1
    test rax, rax
    jz .wait_irq
    expect 1
    ; CPU 1 resumes the holder only after this thread queues its request.
    mov qword [abs SUCCESSOR_SUBMITTING], 1
    xor r10d, r10d
    qcall SYS_READ_DISK_ASYNC, 2, SECOND, 1
    expect 512
    check_sector SECOND, SECOND_BYTE
    qcall SYS_WRITE_BYTE, 'B'
    qcall SYS_EXIT, 48
    ud2

holder:
    mov r15d, 239
.wait_successor:
    cmp qword [abs SUCCESSOR_SUBMITTING], 1
    je .active
    qcall SYS_OBSERVE_DISK_GATE, 1
    jmp .wait_successor
.active:
    mov ecx, 16000000
.wait_release:
    cmp qword [abs RELEASE_HOLDER], 1
    je .check_buffers
    pause
    dec ecx
    jnz .wait_release
    jmp fail
.check_buffers:
    ; Both destinations still contain their original bytes until this root stops.
    check_sector FIRST, SENTINEL
    check_sector SECOND, SENTINEL
    qcall SYS_EXIT, 49
    ud2

fail:
    qcall SYS_EXIT, r15
    ud2
