bits 64
default rel
global _start

%define CONTROL 0x60200000
%define READY 0
%define RELEASED 4
%define TLS_DATA 64
%define ROUNDS 16000000
%define EAGAIN -11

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

%macro wait_until 2
%%retry:
    mov esi, [rbp + %1]
    cmp esi, %2
    je %%done
    lea rdi, [rbp + %1]
    mov eax, 17
    syscall
    test rax, rax
    jz %%retry
    cmp rax, EAGAIN
    je %%retry
    jmp fail
%%done:
%endmacro

section .text
_start:
    xor r12d, r12d
    mov ebp, CONTROL
    qcall 16, CONTROL, 4096, 3
    expect CONTROL
    mov qword [rbp + READY], 0
    mov r12d, 1
.fork:
    qcall 15
    test rax, rax
    jz worker
    lea edx, [r12 + 1]
    expect rdx
    inc r12d
    cmp r12d, 4
    jne .fork
    xor r12d, r12d
    wait_until READY, 3
    mov dword [rbp + RELEASED], 1
    lea rdi, [rbp + RELEASED]
    mov esi, 3
    mov eax, 18
    syscall
    cmp rax, 3
    ja fail
    call compute
    mov r13d, 2
.reap:
    qcall 8, r13
    lea edx, [r13 + 39]
    expect rdx
    inc r13d
    cmp r13d, 5
    jne .reap
    qcall 1
    ud2

worker:
    lock inc dword [rbp + READY]
    qcall 18, CONTROL, 1
    cmp rax, 1
    ja fail
    wait_until RELEASED, 1
    call compute
    lea edi, [r12 + 40]
    mov eax, 1
    syscall
    ud2

compute:
    lea rdi, [rbp + TLS_DATA + r12 * 8]
    mov r14, 0x5149414e00000100
    add r14, r12
    mov [rdi], r14
    mov eax, 25
    syscall
    expect 0

    push r14
    mov r15, rsp
    movq xmm15, r14
    mov ecx, ROUNDS
    mov ebx, r12d
.loop:
    add ebx, 3
    dec ecx
    jnz .loop

    lea eax, [r12 + ROUNDS * 3]
    cmp ebx, eax
    jne fail
    cmp rsp, r15
    jne fail
    pop rdx
    cmp rdx, r14
    jne fail
    movq rax, xmm15
    cmp rax, r14
    jne fail
    cmp [fs:0], r14
    jne fail
    ret

fail:
    qcall 1, 91
    ud2
