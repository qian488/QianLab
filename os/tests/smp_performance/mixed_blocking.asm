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
%define CONTROL 0x60200000
%define READY 0
%define START 64
%define FINISHED 128
%define COMPUTE_RESULT 192
%define CHANNELS 256
%define CHANNEL_STRIDE 256
%define REQUEST 0
%define REPLY 64
%define PAYLOAD 128
%define REQUEST_ARMED 136
%define REPLY_ARMED 140
%define RESULT 192
%define CHILDREN 5
%define CHILD_STATUS 73
%define WAKE_ATTEMPTS 128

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

%macro await 3
%%retry:
    cmp dword [%1 + %2], %3
    je %%ready
    pause
    jmp %%retry
%%ready:
%endmacro

%macro park 2
    lea rdi, [rbp + %1]
    mov [rbp + %2], r12d
    qcall SYS_FUTEX_WAIT, rdi
    expect 0
%endmacro

%macro wake_peer 2
    await rbp, %2, r12d
    mov r10d, WAKE_ATTEMPTS
%%retry:
    lea rdi, [rbp + %1]
    qcall SYS_FUTEX_WAKE, rdi, 1
    cmp rax, 1
    je %%done
    test rax, rax
    jne fail
    dec r10d
    jz fail
    mov ecx, 512
%%pause:
    pause
    dec ecx
    jnz %%pause
    jmp %%retry
%%done:
%endmacro

section .text
_start:
    mov r15d, 175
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
    await r14, READY, CHILDREN

    mov r15d, 176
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
    mov r15d, 177
    lock inc dword [r14 + READY]
    await r14, START, 1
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
    mov r15d, 178
    lea eax, [r12 + r13]
    mov [rbp + PAYLOAD], eax
    wake_peer REQUEST, REQUEST_ARMED
    park REPLY, REPLY_ARMED
    inc r12d
    cmp r12d, UNITS
    jbe sender
    jmp done

receiver:
    mov r15d, 179
    xor ebx, ebx
.round:
    park REQUEST, REQUEST_ARMED
    lea eax, [r12 + r13]
    cmp [rbp + PAYLOAD], eax
    jne fail
    add ebx, eax
    wake_peer REPLY, REPLY_ARMED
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
    ; Keep each root alive until all measured handoffs and compute finish.
    lock inc dword [r14 + FINISHED]
    await r14, FINISHED, CHILDREN
    qcall SYS_EXIT, CHILD_STATUS
    ud2

fail:
    qcall SYS_EXIT, r15
    ud2
