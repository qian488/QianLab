bits 64
default rel
global _start

%define SYS_EXIT 1
%define SYS_WAIT 8
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_FUTEX_WAIT 17
%define SYS_FUTEX_WAKE 18
%define SYS_BENCHMARK 63
%define EAGAIN -11
%define CONTROL 0x60200000
%define READY 0
%define START 64
%define COMPUTE_RESULT 128
%define CHANNELS 256
%define CHANNEL_STRIDE 256
%define REQUEST 0
%define REPLY 64
%define PAYLOAD 128
%define RESULT 192
%define CHILDREN 5
%define CHILD_STATUS 73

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

%macro wait_until 3
%%retry:
    mov esi, [%1 + %2]
    cmp esi, %3
    je %%ready
    lea rdi, [%1 + %2]
    mov eax, SYS_FUTEX_WAIT
    syscall
    test rax, rax
    jz %%retry
    cmp rax, EAGAIN
    je %%retry
    jmp fail
%%ready:
%endmacro

%macro wake_one 2
    lea rdi, [%1 + %2]
    mov esi, 1
    mov eax, SYS_FUTEX_WAKE
    syscall
    cmp rax, 1
    ja fail
%endmacro

section .text
_start:
    mov r15d, 170
    mov r14d, CONTROL
    qcall SYS_MAP_SHARED, CONTROL, 4096, 3
    expect CONTROL
    mov dword [r14 + READY], 0
    mov ebx, 2
.fork:
    qcall SYS_FORK
    test rax, rax
    jz child
    expect rbx
    inc ebx
    cmp ebx, CHILDREN + 1
    jbe .fork
    wait_until r14, READY, CHILDREN

    mov r15d, 171
    qcall SYS_BENCHMARK, 0
    expect 0
    mov dword [r14 + START], 1
    mov ebx, 2
.join:
    qcall SYS_WAIT, rbx
    expect CHILD_STATUS
    inc ebx
    cmp ebx, CHILDREN + 1
    jbe .join

    mov eax, [r14 + CHANNELS + RESULT]
    add eax, [r14 + CHANNELS + CHANNEL_STRIDE + RESULT]
    mov r12d, [r14 + COMPUTE_RESULT]
    shl r12, 32
    or r12, rax
    qcall SYS_BENCHMARK, 1, 2 * UNITS, r12
    expect 0
    qcall SYS_EXIT
    ud2

child:
    mov r15d, 172
    lock inc dword [r14 + READY]
    wake_one r14, READY
    ; Start in user space once PID 1 opens the measured interval.
.wait_start:
    cmp dword [r14 + START], 1
    je .start
    pause
    jmp .wait_start
.start:
    cmp ebx, CHILDREN + 1
    je compute
    lea ebp, [rbx - 2]
    shr ebp, 1
    mov r13d, ebp
    shl ebp, 8
    lea rbp, [r14 + CHANNELS + rbp]
    shl r13d, 10
    mov r12d, 1
    test ebx, 1
    jnz receiver

sender:
    lea r8d, [r12 - 1]
    wait_until rbp, REPLY, r8d
    lea eax, [r12 + r13]
    mov [rbp + PAYLOAD], eax
    mov [rbp + REQUEST], r12d
    wake_one rbp, REQUEST
    inc r12d
    cmp r12d, UNITS
    jbe sender
    wait_until rbp, REPLY, UNITS
    jmp done

receiver:
    xor ebx, ebx
.round:
    wait_until rbp, REQUEST, r12d
    lea eax, [r12 + r13]
    cmp [rbp + PAYLOAD], eax
    jne fail
    add ebx, eax
    mov [rbp + REPLY], r12d
    wake_one rbp, REPLY
    inc r12d
    cmp r12d, UNITS
    jbe .round
    mov [rbp + RESULT], ebx
    jmp done

compute:
    mov ebx, 17
    mov ecx, COMPUTE_UNITS
.step:
    imul ebx, ebx, 1664525
    add ebx, 1013904223
    dec ecx
    jnz .step
    mov [r14 + COMPUTE_RESULT], ebx

done:
    qcall SYS_EXIT, CHILD_STATUS
    ud2

fail:
    qcall SYS_EXIT, r15
    ud2
