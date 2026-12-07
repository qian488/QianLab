bits 64
default rel
global _start

%ifndef CHANGE
    %define CHANGE 0
%endif
%define JOIN 0
%define PROTECT 1
%define REMAP 2
%define PAGE 4096
%define TARGET 0x60001000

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

%macro thread 3
    lea rdi, [%1]
    lea rsi, [%2]
    xor edx, edx
    mov eax, 24
    int 0x80
    expect %3
%endmacro

%ifdef CONCURRENT
%macro await_disk_irq 0
%%wait_irq:
    syscall 42, 1
    cmp rax, 1
    jne %%wait_irq
%endmacro
%endif

section .text
_start:
    mov r15d, 206
    syscall 36, 1, 3
    expect 0
    syscall 36, 0, 1
    expect 0
    syscall 13, TARGET, PAGE, 3
    expect TARGET
    mov edi, TARGET
    mov ecx, PAGE
    mov al, 0xa6
    rep stosb

%ifdef CONCURRENT
    ; The AP can run a newly created thread before this parent resumes.
    syscall 28, TARGET
    expect 0
%endif
    thread first_reader, first_stack_top, 2
    thread second_reader, second_stack_top, 3
%if CHANGE = JOIN
    thread gate_helper, gate_stack_top, 4
%endif
%ifndef CONCURRENT
    syscall 28, TARGET
    expect 0
%endif
    syscall 8, 2
%if CHANGE = PROTECT
    expect -5
%else
    expect 21
%endif
    syscall 8, 3
    expect 22
%if CHANGE = JOIN
    syscall 8, 4
    expect 23
%endif
    syscall 0, 'T'
    syscall 1, 0
    ud2

first_reader:
    mov r15d, 207
%ifdef CONCURRENT
    ; Both readers use the AP queue. This reader keeps priority until faulting.
    syscall 36, 1, 2
    expect 0
%endif
    syscall 0, 'R'
    mov edi, TARGET
    mov ecx, PAGE
%if CHANGE = REMAP
    mov al, 0x5c
%else
    mov al, 0xa6
%endif
    repe scasb
    jne fail
    syscall 0, 'D'
%if CHANGE = PROTECT
    mov byte [abs TARGET], 0xc7
    jmp fail
%else
    syscall 1, 21
    ud2
%endif

second_reader:
    mov r15d, 208
%if CHANGE != JOIN
%ifdef CONCURRENT
    ; Wait for the first IRQ while the original read is still gated.
    await_disk_irq
%endif
%endif
%if CHANGE = PROTECT
    syscall 26, TARGET, PAGE, 1
    expect 0
    syscall 0, 'P'
%elif CHANGE = REMAP
    syscall 14, TARGET, PAGE
    expect 0
    syscall 13, TARGET, PAGE, 3
    expect TARGET
    mov edi, TARGET
    mov ecx, PAGE
    xor eax, eax
    repe scasb
    jne fail
    mov edi, TARGET
    mov ecx, PAGE
    mov al, 0x5c
    rep stosb
    syscall 0, 'M'
%endif
%if CHANGE != JOIN
    syscall 42, 0
    expect 0
%endif
%if CHANGE = PROTECT
%ifdef CONCURRENT
    ; The old ticket drains but cannot install after the root version changes.
    ; Wait for the new first IRQ before permitting the fresh request to finish.
    await_disk_irq
    syscall 42, 0
    expect 0
%endif
%endif
    mov edi, TARGET
    mov ecx, PAGE
%if CHANGE = REMAP
    mov al, 0x5c
%else
    mov al, 0xa6
%endif
    repe scasb
    jne fail
    syscall 1, 22
    ud2

%if CHANGE = JOIN
gate_helper:
    mov r15d, 212
    syscall 42, 0
    expect 0
    syscall 1, 23
    ud2
%endif

fail:
    syscall 1, r15
    ud2

section .data
align 4096
first_stack: times PAGE db 0
first_stack_top:
second_stack: times PAGE db 0
second_stack_top:
%if CHANGE = JOIN
gate_stack: times PAGE db 0
gate_stack_top:
%endif
