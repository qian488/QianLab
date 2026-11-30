bits 64
default abs
global _start
%ifndef FAST
%define FAST 0
%endif
%define WAKE_WORD 0x60500000
%define PROBE_PAGE 0x60600000
%define SYS_MAP 13
%define SYS_PROTECT 26
%macro call_os 1
    mov eax, %1
%if FAST
    syscall
%else
    int 0x80
%endif
%endmacro
section .text
_start:
    lea rdi, [rel main_tls]
    call_os 25
    test rax, rax
    jnz fail
    mov ecx, 0x123456
    mov r11d, 0x654321
    mov edx, 0x4532
    mov r12, rsp
    pushfq
    pop r13
    mov eax, 99
%if FAST
    syscall
.return:
    lea rdi, [rel .return]
    cmp rcx, rdi
    jne fail
    cmp r11, r13
%else
    int 0x80
    cmp ecx, 0x123456
    jne fail
    cmp r11d, 0x654321
%endif
    jne fail
    cmp rsp, r12
    jne fail
    cmp edx, 0x4532
    jne fail
    cmp rax, -38
    jne fail

    xor edi, edi
    xor esi, esi
    mov edx, 3
    call_os 20
    test rax, rax
    jnz fail

    lfence
    rdtsc
    shl rdx, 32
    or rax, rdx
    mov r14, rax
    mov ebx, 1024
.bench:
    call_os 99
    dec ebx
    jnz .bench
    lfence
    rdtsc
    shl rdx, 32
    or rax, rdx
    sub rax, r14
    mov r15, rax

    mov edi, WAKE_WORD
    mov esi, 4096
    mov edx, 3
    call_os 16
    cmp rax, WAKE_WORD
    jne fail
    mov dword [WAKE_WORD], 0

    call_os 15
    test rax, rax
    js fail
    jz fork_child
    mov r14, rax
    mov edi, WAKE_WORD
    xor esi, esi
    mov edx, 30
    push 73
    call_os 19
    test rax, rax
    jnz fail
    pop rdx
    cmp rdx, 73
    jne fail
    cmp dword [WAKE_WORD], 29
    jne fail
    mov rdi, r14
    call_os 8
    cmp rax, 7
    jne fail
    cmp qword [rel value], 0
    jne fail

    lea rdi, [rel thread_child]
    lea rsi, [rel child_stack_top]
    lea rdx, [rel child_tls]
    call_os 24
    test rax, rax
    jle fail
    mov r14, rax
    push 42
    mov edi, 'P'
    call_os 0
    mov dword [rel parent_started], 1
    mov ecx, 16000000
.wait_child:
    cmp qword [rel value], 3
    je .child_done
    pause
    loop .wait_child
    jmp fail
.child_done:
    pop rcx
    cmp rcx, 42
    jne fail
    cmp qword [fs:0], 101
    jne fail
    mov edi, 'R'
    call_os 0
    mov rdi, r14
    call_os 8
    cmp rax, 9
    jne fail
    cmp qword [rel value], 3
    jne fail
    cmp qword [fs:0], 101
    jne fail

    mov edi, PROBE_PAGE
    mov esi, 4096
    mov edx, 3
    call_os SYS_MAP
    cmp rax, PROBE_PAGE
    jne fail
    mov dword [PROBE_PAGE], 41
    call_os 15
    test rax, rax
    js fail
    jz protect_child
    mov rdi, rax
    call_os 8
    cmp rax, 11
    jne fail
    cmp dword [PROBE_PAGE], 41
    jne fail

    call_os 15
    test rax, rax
    js fail
    jz readonly_child
    mov rdi, rax
    call_os 8
    cmp rax, -5
    jne fail
    cmp dword [PROBE_PAGE], 41
    jne fail

    mov rdi, r15
    call_os 2
    xor edi, edi
    call_os 1
fork_child:
    mov qword [rel value], 1
    xor edi, edi
    xor esi, esi
    mov edx, 2
    call_os 20
    test rax, rax
    jnz fail
    mov dword [WAKE_WORD], 29
    mov edi, WAKE_WORD
    mov esi, 1
    call_os 18
    cmp rax, 1
    jne fail
    mov edi, 7
    call_os 1
thread_child:
    cmp qword [fs:0], 202
    jne fail
    mov qword [rel value], 2
    mov edi, 'C'
    call_os 0
    push 99
    mov ecx, 16000000
.wait_parent:
    cmp dword [rel parent_started], 1
    je .parent_ran
    pause
    loop .wait_parent
    jmp fail
.parent_ran:
    pop rcx
    cmp rcx, 99
    jne fail
    cmp qword [fs:0], 202
    jne fail
    mov edi, 'D'
    call_os 0
    mov qword [rel value], 3
    mov edi, 9
    call_os 1

protect_child:
    mov edi, PROBE_PAGE
    mov esi, 4096
    mov edx, 1
    call_os SYS_PROTECT
    test rax, rax
    jnz fail
    cmp dword [PROBE_PAGE], 41
    jne fail

    mov edi, PROBE_PAGE
    mov esi, 4096
    mov edx, 3
    call_os SYS_PROTECT
    test rax, rax
    jnz fail
    mov dword [PROBE_PAGE], 73
    cmp dword [PROBE_PAGE], 73
    jne fail
    mov edi, 11
    call_os 1

readonly_child:
    mov edi, PROBE_PAGE
    mov esi, 4096
    mov edx, 1
    call_os SYS_PROTECT
    test rax, rax
    jnz fail
    cmp dword [PROBE_PAGE], 41
    jne fail
    mov dword [PROBE_PAGE], 99

fail:
    mov edi, 101
    call_os 1
    ud2

section .data
value: dq 0
main_tls: dq 101
child_tls: dq 202
parent_started: dd 0
section .bss
align 4096
resb 4096
child_stack_top:
