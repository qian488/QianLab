bits 64
default rel
global _start

%define PAGE 4096
%define TARGET 0x60001000
%define STACK 0x60201000
%define ORIGINAL_BYTE 0x5c
%define REPLACEMENT_BYTE 0x39
%define READER_STATUS 43

%define SYS_WRITE_BYTE 0
%define SYS_EXIT 1
%define SYS_WAIT 8
%define SYS_EXEC 12
%define SYS_MAP 13
%define SYS_THREAD 24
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

%macro fill_target 1
    mov edi, TARGET
    mov ecx, PAGE
    mov al, %1
    rep stosb
%endmacro

%macro check_target 1
    mov edi, TARGET
    mov ecx, PAGE
    mov al, %1
    repe scasb
    jne fail
%endmacro

section .text
_start:
    mov r15d, 221
    qcall SYS_MAP, TARGET, PAGE, 3
    expect TARGET
%ifdef REPLACEMENT
    ; The old root still holds a swap entry at this same virtual address.
    fill_target REPLACEMENT_BYTE
    qcall SYS_WRITE_BYTE, 'N'
    qcall SYS_DISK_GATE, 0
    expect 0

    mov r15d, 222
    qcall SYS_WAIT, 2
    expect READER_STATUS
    check_target REPLACEMENT_BYTE
    qcall SYS_WRITE_BYTE, 'V'
    qcall SYS_EXIT, 0
    ud2
%else
    fill_target ORIGINAL_BYTE
    qcall SYS_SWAP_OUT, TARGET
    expect 0
    qcall SYS_MAP, STACK, PAGE, 3
    expect STACK
    mov qword [abs STACK + PAGE - 8], 0
    lea rdi, [reader]
    mov esi, STACK + PAGE
    xor edx, edx
    mov eax, SYS_THREAD
    syscall
    expect 2

    mov r15d, 223
.wait_irq:
    qcall SYS_DISK_GATE, 1
    test rax, rax
    jz .wait_irq
    expect 1
    lea rdi, [replacement_path]
    mov esi, replacement_path_length
    xor edx, edx
    xor r10d, r10d
    mov eax, SYS_EXEC
    syscall
    jmp fail

reader:
    mov r15d, 224
    check_target ORIGINAL_BYTE
    mov byte [abs TARGET], 0xa6
    qcall SYS_WRITE_BYTE, 'D'
    qcall SYS_EXIT, READER_STATUS
    ud2

replacement_path: db "/bin/replacement"
replacement_path_length equ $ - replacement_path
%endif

fail:
    qcall SYS_EXIT, r15
    ud2
