bits 64
default rel
global _start

%define PAGE 4096
%define TARGET 0x601ff000
%define CONTROL 0x60400000
%define READY (CONTROL + 4)
%define WARM (CONTROL + 8)
%define CHANGED (CONTROL + 12)

%macro call_os 2-4 0,0
    mov edi, %2
    mov esi, %3
    mov edx, %4
    mov eax, %1
    syscall
%endmacro

%macro expect 1
    cmp rax, %1
    jne fail
%endmacro

%macro await 2
    mov ecx, 300000000
%%wait:
    cmp dword [abs %1], %2
    je %%ready
    pause
    dec ecx
    jnz %%wait
    jmp fail
%%ready:
%endmacro

section .text
_start:
    call_os 13, TARGET, 2 * PAGE, 3
    expect TARGET
    mov byte [abs TARGET], 0x35
    mov byte [abs TARGET + PAGE], 0x4a
    call_os 13, CONTROL, 4 * PAGE, 3
    expect CONTROL
    mov dword [abs CONTROL], 0
    mov r12d, CONTROL + 2 * PAGE
    mov r13d, 2
.spawn:
    mov qword [r12 - 8], 0
    lea rdi, [worker]
    mov esi, r12d
    xor edx, edx
    mov eax, 24
    syscall
    expect r13
    add r12d, PAGE
    inc r13d
    cmp r13d, 5
    jne .spawn
    mov dword [abs READY], 1
    await WARM, 3
    ; Retain an acknowledgement from the preceding generation at each target.
    call_os 26, TARGET, 2 * PAGE, 1
    expect 0
    call_os 14, TARGET, 2 * PAGE
    expect 0
    mov dword [abs CHANGED], 1
    mov r12d, 2
.reap:
    call_os 8, r12d
    expect -5
    inc r12d
    cmp r12d, 5
    jne .reap
    call_os 13, TARGET, 2 * PAGE, 3
    expect TARGET
    cmp byte [abs TARGET], 0
    jne fail
    cmp byte [abs TARGET + PAGE], 0
    jne fail
    call_os 1, 0
    ud2

worker:
    await READY, 1
    cmp byte [abs TARGET], 0x35
    jne fail
    cmp byte [abs TARGET + PAGE], 0x4a
    jne fail
    lock inc dword [abs WARM]
    await CHANGED, 1
    cmp byte [abs TARGET + PAGE], 0x4a
    jmp fail

fail:
    call_os 1, 101
    ud2
