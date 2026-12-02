bits 64
default rel
global _start

%ifndef RECLAIM
    %define RECLAIM 1
%endif

%ifndef DONOR
    %define DONOR 0
%endif

%ifndef RESERVED_FRAMES
    %define RESERVED_FRAMES 0
%endif

%define PAGE 4096
%define TARGET 0x40010000
%define CLEAN 0x40011000
%define DONOR_ADDRESS 0x40012000
%define DONOR_VALUE 0x82
%define FILLER 0x50000000
%define REGION_SPAN 0x200000
%define FILLER_TAIL (21 - RECLAIM - DONOR - RESERVED_FRAMES)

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

section .text
_start:
    mov r15d, 209
%if DONOR
    syscall 30, 0
    expect 0
%endif
    syscall 13, TARGET, PAGE, 3
    expect TARGET
    mov edi, TARGET
    mov ecx, PAGE
    mov al, 0xc3
    rep stosb
    syscall 28, TARGET
    expect 0

    ; These 4 page tables and 212/213 shared data frames are ineligible
    ; for anonymous reclaim. The target uses the already-present ELF leaf.
    mov r15d, 210
    mov ebx, FILLER
    mov r12d, 4
    mov r14d, 64
.region:
    cmp r12d, 1
    jne .reserve
    mov r14d, FILLER_TAIL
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
    add ebx, REGION_SPAN
    dec r12d
    jnz .region

%if RECLAIM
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
    syscall 22, CLEAN, PAGE, 1
    expect CLEAN
    syscall 6, rbp
    expect 0
    cmp byte [abs CLEAN], 0x79
    jne fail
%endif
%if DONOR
    syscall 13, DONOR_ADDRESS, PAGE, 3
    expect DONOR_ADDRESS
    mov edi, DONOR_ADDRESS
    mov ecx, PAGE
    mov al, DONOR_VALUE
    rep stosb
%endif
    syscall 0, 'R'
    mov r15d, 211
    mov edi, TARGET
    mov ecx, PAGE
    mov al, 0xc3
    repe scasb
    jne fail
    mov byte [abs TARGET], 0x4b
    cmp byte [abs TARGET], 0x4b
    jne fail
    syscall 0, 'D'
%if DONOR
    ; Free one filler range before faulting the donor back from slot one.
    syscall 14, FILLER + 3 * REGION_SPAN, FILLER_TAIL * PAGE
    expect 0
    mov edi, DONOR_ADDRESS
    mov ecx, PAGE
    mov al, DONOR_VALUE
    repe scasb
    jne fail
    syscall 0, 'O'
%endif
    syscall 1, 0
    ud2

fail:
    syscall 1, r15
    ud2

file_path: db "/etc/clean-page"
file_path_length equ $ - file_path
