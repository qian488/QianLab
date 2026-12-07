bits 64
default rel
global _start

%define PAGE 4096
%define TARGET 0x60001000
%define OTHER 0x60003000
%define STACK 0x60201000
%define FILL 0x79
%define READER_STATUS 45

%define SYS_WRITE_BYTE 0
%define SYS_EXIT 1
%define SYS_WAIT 8
%define SYS_MAP 13
%define SYS_UNMAP 14
%define SYS_THREAD 24
%define SYS_PROTECT 26
%define SYS_MAP_DISK 29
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

%macro await_disk_irq 0
%%poll:
    qcall SYS_DISK_GATE, 1
    test rax, rax
    jz %%poll
    expect 1
%endmacro

%macro check_page 1
    mov edi, %1
    mov ecx, PAGE
    mov al, FILL
    repe scasb
    jne fail
%endmacro

section .text
_start:
    mov r15d, 225
    qcall SYS_MAP_DISK, TARGET, 1
    expect TARGET
    ; Keep the backing object live even if TARGET is remapped.
    qcall SYS_MAP_DISK, OTHER, 1
    expect OTHER
    qcall SYS_MAP, STACK, PAGE, 3
    expect STACK
    mov qword [abs STACK + PAGE - 8], 0
    lea rdi, [reader]
    mov esi, STACK + PAGE
    xor edx, edx
    mov eax, SYS_THREAD
    syscall
    expect 2

    mov r15d, 226
    await_disk_irq
%ifdef JOINED
    ; The reader has already blocked on the first alias. Fault this alias
    ; against the same data request while the device is still gated.
    check_page OTHER
%elifdef TIMEOUT
    ; Leave the first read gated. The reader retries after the device reset.
    qcall SYS_WRITE_BYTE, 'M'
%else
%ifdef REMAP
    qcall SYS_UNMAP, TARGET, PAGE
    expect 0
    qcall SYS_MAP_DISK, TARGET, 1
    expect TARGET
%else
    qcall SYS_PROTECT, OTHER, PAGE, 1
    expect 0
%endif
    qcall SYS_WRITE_BYTE, 'M'
    qcall SYS_DISK_GATE
    expect 0
    await_disk_irq
    qcall SYS_DISK_GATE
    expect 0
%endif

    mov r15d, 227
    qcall SYS_WAIT, 2
    expect READER_STATUS
    check_page OTHER
    qcall SYS_EXIT, 0
    ud2

reader:
    mov r15d, 228
    check_page TARGET
    qcall SYS_WRITE_BYTE, 'D'
    qcall SYS_EXIT, READER_STATUS
    ud2

fail:
    qcall SYS_EXIT, r15
    ud2
