bits 64
default rel
global _start

%define PAGE 4096
%define SHARED 0x60000000
%define COW_PAGE 0x60001000
%define FILE_PAGE 0x60002000
%define COMPUTE_ROUNDS 12000000
%define SAMPLE_COMPLETE 12
%define PIPE_FDS (SHARED + 16)
%define PIPE_BYTE (SHARED + 32)
%define SWAP_DONE (SHARED + 36)

%macro qcall 2-5 0, 0, int 0x80
    mov rdi, %2
    mov rsi, %3
    mov rdx, %4
    mov eax, %1
    %5
%endmacro

%macro expect 1
    cmp rax, %1
    jne fail
%endmacro

%macro wait_phase 2
    mov ecx, 16000000
%%poll:
    cmp dword [abs SHARED + %1], %2
    je %%done
    pause
    loop %%poll
    jmp fail
%%done:
%endmacro

%macro verify_disk 0
    mov edi, FILE_PAGE
    xor ecx, ecx
%%verify:
    imul eax, ecx, 13
    mov edx, ecx
    shr edx, 9
    lea eax, [rax + rdx + 5]
    cmp [rdi + rcx], al
    jne fail
    inc ecx
    cmp ecx, PAGE
    jb %%verify
%endmacro

%macro compute 0
    xor ebx, ebx
    mov ecx, COMPUTE_ROUNDS
%%step:
    lea ebx, [ebx + 3]
    dec ecx
    jnz %%step
    cmp ebx, 3 * COMPUTE_ROUNDS
    jne fail
%endmacro

section .text
_start:
    mov r15d, 101
    ; Run both mapping calls before the first demand fault so PID 1 crosses CPUs.
    qcall 16, SHARED, PAGE, 3, syscall
    expect SHARED
    qcall 13, COW_PAGE, PAGE, 3, syscall
    expect COW_PAGE
    mov dword [abs SHARED], 0
    mov byte [abs COW_PAGE], 0x45
    compute

    lea rdi, [thread_entry]
    lea rsi, [thread_stack_top]
    lea rdx, [thread_tls]
    mov eax, 24
    int 0x80
    expect 2
    mov r15d, 102
    lock or dword [abs SHARED], 1
    wait_phase 0, 3

    ; The producer waits for charged CPU ticks before publishing its result.
    qcall 17, SHARED + 4, 0
    expect 0
    cmp dword [abs SHARED + 4], 1
    jne fail

%ifndef CONCURRENT
    ; The waking thread ran alone in the preceding batch. This puts PID 1
    ; first in the next batch while the thread uses its whole time slice.
    qcall 38, 1
    expect 0
    qcall 38, 0
    expect 0
%endif
    mov dword [abs SHARED + SAMPLE_COMPLETE], 1
    qcall 8, 2
    expect 21
    qcall 0, 'J'

    mov r15d, 103
    qcall 9, PIPE_FDS
    expect 0
    mov r13d, [abs PIPE_FDS]
    mov r14d, [abs PIPE_FDS + 4]
    qcall 15, 0
    test rax, rax
    jz child
    expect 3
    lock or dword [abs SHARED + 8], 1
    wait_phase 8, 3
    mov byte [abs COW_PAGE], 0x19

    qcall 6, r14
    expect 0
%ifdef CONCURRENT
.release_swap:
    qcall 42, 0
    expect 0
    cmp dword [abs SWAP_DONE], 1
    je .swap_done
    mov ecx, 65536
.delay:
    dec ecx
    jnz .delay
    jmp .release_swap
.swap_done:
%endif
    qcall 5, r13, PIPE_BYTE, 1
    expect 1
    cmp byte [abs PIPE_BYTE], 'P'
    jne fail
    qcall 6, r13
    expect 0
    qcall 8, 3
    expect 22
    cmp byte [abs COW_PAGE], 0x19
    jne fail
    qcall 0, 'C'
    qcall 2, 64235
    qcall 1, 0
    ud2

thread_entry:
    mov r15d, 104
    cmp dword [fs:0], 0x534d5021
    jne fail
    lock or dword [abs SHARED], 2
    wait_phase 0, 3
%ifdef CONCURRENT
    qcall 37, 0, 0, 0, syscall
%else
    qcall 37, 0
%endif
    mov r12, rax
.produce:
    compute
    qcall 37, 0
    sub rax, r12
    cmp rax, 2
    jb .produce
    mov dword [abs SHARED + 4], 1
    qcall 18, SHARED + 4, 1
    expect 1
    wait_phase SAMPLE_COMPLETE, 1
    qcall 1, 21
    ud2

child:
    mov r15d, 105
    cmp byte [abs COW_PAGE], 0x45
    jne fail
    lock or dword [abs SHARED + 8], 2
    wait_phase 8, 3
    mov byte [abs COW_PAGE], 0x67

    qcall 29, FILE_PAGE, 0
    expect FILE_PAGE
    qcall 0, 'R'
    verify_disk
    cmp byte [abs COW_PAGE], 0x67
    jne fail
    qcall 0, 'D'

    mov r15d, 106
    mov edi, COW_PAGE
    mov ecx, PAGE
    mov al, 0x67
    rep stosb
    qcall 28, COW_PAGE
    expect 0
    mov edi, COW_PAGE
    mov ecx, PAGE
    mov al, 0x67
    repe scasb
    jne fail
%ifdef CONCURRENT
    mov dword [abs SWAP_DONE], 1
%endif
    qcall 0, 'V'

    qcall 6, r13
    expect 0
    lea rsi, [pipe_message]
    qcall 10, r14, rsi, 1
    expect 1
    qcall 6, r14
    expect 0
    qcall 1, 22
    ud2

fail:
    qcall 1, r15
    ud2

pipe_message: db 'P'

section .data
thread_tls: dd 0x534d5021
align 4096
thread_stack: times PAGE db 0
thread_stack_top:
