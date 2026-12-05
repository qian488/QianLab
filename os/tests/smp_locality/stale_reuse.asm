bits 64
default rel
global _start

%define CONTROL 0x60200000
%define RUNNER_READY (CONTROL + 8)

%macro qcall 1-4 0, 0, 0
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

%macro await 1
    mov ecx, 300000000
%%poll:
    cmp qword [abs %1], 1
    je %%ready
    pause
    dec ecx
    jnz %%poll
    jmp fail
%%ready:
%endmacro

section .text
_start:
    qcall 16, CONTROL, 4096, 3
    expect CONTROL
    mov qword [abs CONTROL], 0
    mov qword [abs RUNNER_READY], 0

    qcall 15
    test rax, rax
    jz runner
    expect 2
    await RUNNER_READY

    qcall 15
    test rax, rax
    jz captured
    expect 3
    qcall 8, 3
    expect 43

    ; Leave PID 2 unreaped so the next fork reuses PID 3's slot.
    qcall 15
    test rax, rax
    jz replacement
    expect 4
    qcall 8, 4
    expect 44
    qcall 8, 2
    expect 42
    qcall 1
    ud2

runner:
    mov qword [abs RUNNER_READY], 1
    ; The kernel releases AP1 once AP2 has captured the queued task.
    await CONTROL
    qcall 1, 42
    ud2

captured:
    qcall 1, 43
    ud2

replacement:
    qcall 1, 44
    ud2

fail:
    qcall 1, 91
    ud2
