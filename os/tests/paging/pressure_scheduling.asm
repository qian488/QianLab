bits 64
default rel
global _start

%define PAGE 4096
%define ARCHIVE 0x40010000
%define DISK 0x40011000
%define X 0x40012000
%define Y (X + PAGE)
%define CONTROL 0x40014000
%define FILLER_BASE 0x50000000
%define FILLER_SPAN 0x200000
%define WORKER_TICKS 4

%macro syscall 2-4 0, 0
    mov rdi, %2
    mov rsi, %3
    mov rdx, %4
    mov eax, %1
    int 0x80
%endmacro

%macro expect 1
    cmp rax, %1
    jne fail
%endmacro

%macro fill 2
    mov edi, %1
    mov ecx, PAGE
    mov al, %2
    rep stosb
%endmacro

%macro verify_fill 2
    mov edi, %1
    mov ecx, PAGE
    mov al, %2
    repe scasb
    jne fail
%endmacro

; Keep both initial stacks shared and untouched after the fork. The parent
; executes through gates without making calls that would COW a stack page.
%macro verify_file 2
    mov edi, %1
    xor ecx, ecx
%%check:
    imul eax, ecx, 13
    mov edx, ecx
    shr edx, 9
    add eax, edx
    add eax, %2
    cmp [rdi + rcx], al
    jne fail
    inc ecx
    cmp ecx, PAGE
    jb %%check
%endmacro

section .text
_start:
    cld
    mov r15d, 196
    syscall 30, 0
    expect 0
    syscall 16, CONTROL, PAGE, 3
    expect CONTROL
    mov dword [abs CONTROL], 0
    syscall 36, 1, 3
    expect 0
    syscall 36, 0, 1
    expect 0
    syscall 15, 0
    test rax, rax
    jz worker
    expect 2

    ; Leave two data frames in the 3 MiB guest. Four page tables and 205
    ; shared filler frames cannot serve as anonymous swap candidates.
    mov r15d, 197
    mov ebx, FILLER_BASE
    mov r12d, 4
    mov r14d, 64
.region:
    cmp r12d, 1
    jne .reserve
    mov r14d, 13
.reserve:
    mov esi, r14d
    shl esi, 12
    mov rdi, rbx
    mov edx, 3
    mov eax, 16
    int 0x80
    expect rbx
    mov edi, ebx
    mov ecx, r14d
.touch:
    mov byte [rdi], 0x47
    add edi, PAGE
    loop .touch
    add ebx, FILLER_SPAN
    dec r12d
    jnz .region

    mov r15d, 198
    lea rdi, [file_path]
    mov esi, file_path_length
    mov eax, 4
    int 0x80
    test rax, rax
    js fail
    mov rbp, rax
    mov r10, rbp
    xor r8d, r8d
    mov r9d, 1
    syscall 22, ARCHIVE, PAGE, 1
    expect ARCHIVE
    syscall 6, rbp
    expect 0
    verify_file ARCHIVE, 97

    syscall 13, X, 2 * PAGE, 3
    expect X
    fill X, 0x58
    verify_fill X, 0x58

    ; The address space holds eight ranges. Every workload address shares
    ; the existing code page table, so installing the disk page costs one frame.
    syscall 29, DISK, 1
    expect DISK
    syscall 0, 'R'
    verify_file DISK, 5
    syscall 0, 'D'

    mov r15d, 199
    fill Y, 0x59
    verify_fill Y, 0x59
    verify_fill X, 0x58
    fill X, 0x78
    verify_fill X, 0x78
    verify_file DISK, 5
    syscall 26, DISK, PAGE, 3
    expect -13
    syscall 0, 'S'

    ; Y is now in slot 1. Unmapping both anonymous pages releases its slot.
    syscall 14, X, 2 * PAGE
    expect 0
    mov dword [abs CONTROL], 1
    syscall 18, CONTROL, 1
    expect 1
    syscall 8, 2
    cmp rax, WORKER_TICKS
    jl fail
    syscall 2, rax
    syscall 1, 0
    ud2

worker:
    mov r15d, 200
    syscall 37, 0
    mov r12, rax
    syscall 0, 'B'
.compute:
    mov ecx, 65536
.rotate:
    rol rbx, 7
    add rbx, rcx
    dec ecx
    jnz .rotate
    syscall 37, 0
    sub rax, r12
    cmp rax, WORKER_TICKS
    jb .compute
    mov r13, rax
    syscall 0, 'W'
    syscall 42, 0
    expect 0
    ; Hold the child's root until the reader has completed the swap checks.
    syscall 17, CONTROL, 0
    expect 0
    cmp dword [abs CONTROL], 1
    jne fail
    syscall 1, r13
    ud2

fail:
    syscall 1, r15
    ud2

file_path: db "/etc/archive-page"
file_path_length equ $ - file_path
