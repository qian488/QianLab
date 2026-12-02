bits 64
default rel

global _start

%define BASE 0x60200000
%define EARLY_WORD 0
%define BLOCK_WORD 4
%define TIMER_WORD 8
%define ROUND_PHASE 12
%define PAYLOAD 16
%define SYS_EXIT 1
%define SYS_WAIT 8
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_FUTEX_WAIT 17
%define SYS_FUTEX_WAKE 18
%define SYS_FUTEX_WAIT_TIMED 19
%define EAGAIN -11
%define ETIMEDOUT -110
%define CHILD_STATUS 71

%macro futex 3
    lea rdi, [r14 + %2]
    mov esi, %3
    mov eax, %1
    int 0x80
%endmacro

section .text
_start:
    mov r15d, 180
    mov r14d, BASE
    mov edi, r14d
    mov esi, 0x1000
    mov edx, 3
    mov eax, SYS_MAP_SHARED
    int 0x80
    cmp rax, r14
    jne fail
    mov dword [r14 + EARLY_WORD], 0   ; Materialize the page before fork.

    mov r15d, 181
    mov eax, SYS_FORK
    int 0x80
    xor r13d, r13d
    test rax, rax
    jz child
    cmp rax, 2
    jne fail
    jmp start_rounds

child:
    mov r13d, 1

start_rounds:
    mov r12d, 1

round:
    mov eax, r12d
    and eax, 1
    cmp eax, r13d
    je waiter

    ; Finish the early wake before publishing the odd phase to the waiter.
    mov r15d, 182
    mov [r14 + EARLY_WORD], r12d
    futex SYS_FUTEX_WAKE, EARLY_WORD, 1
    test rax, rax
    jne fail
    lea eax, [r12 * 2 - 1]
    mov [r14 + ROUND_PHASE], eax

    lea eax, [r12 * 2]
.await_waiter:
    pause
    cmp [r14 + ROUND_PHASE], eax
    jne .await_waiter

    ; The even phase precedes the wait syscall. Retry an early attempt
    ; without changing the wait word so the waiter can still enter the queue.
    mov r15d, 183
    mov [r14 + PAYLOAD], r12d
    mov ebx, 128
.try_wake:
    mov ecx, 256
.pause_before_wake:
    pause
    dec ecx
    jnz .pause_before_wake
    futex SYS_FUTEX_WAKE, BLOCK_WORD, 1
    cmp rax, 1
    je next_round
    test rax, rax
    jne fail
    dec ebx
    jnz .try_wake
    jmp fail

waiter:
    lea eax, [r12 * 2 - 1]
.await_early_wake:
    pause
    cmp [r14 + ROUND_PHASE], eax
    jne .await_early_wake

    mov r15d, 184
    lea ecx, [r12 - 1]
    futex SYS_FUTEX_WAIT, EARLY_WORD, ecx
    cmp rax, EAGAIN
    jne fail

    mov r15d, 185
    xor edx, edx
    futex SYS_FUTEX_WAIT_TIMED, TIMER_WORD, 0
    cmp rax, ETIMEDOUT
    jne fail

    mov r15d, 186
    lea eax, [r12 * 2]
    mov [r14 + ROUND_PHASE], eax
    futex SYS_FUTEX_WAIT, BLOCK_WORD, 0
    test rax, rax
    jne fail
    cmp [r14 + PAYLOAD], r12d
    jne fail

next_round:
    inc r12d
    cmp r12d, ROUNDS
    jbe round

    mov edi, CHILD_STATUS
    test r13d, r13d
    jnz exit

    mov r15d, 187
    mov edi, 2
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, CHILD_STATUS
    jne fail
    xor edi, edi
    jmp exit

fail:
    mov edi, r15d
exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2
