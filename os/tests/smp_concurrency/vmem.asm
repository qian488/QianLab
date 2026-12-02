bits 64
default rel
global _start

%define TIGHTEN 0
%define UNMAP 1
%define RELAX 2

%define PAGE 4096
%define TARGET 0x601ff000
%define SECOND (TARGET + PAGE)
%define LENGTH (2 * PAGE)

%macro qcall 2-4 0, 0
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

%macro wait_flag 1
    mov ecx, 16000000
%%poll:
    cmp dword [%1], 1
    je %%ready
    pause
    dec ecx
    jnz %%poll
    jmp fail
%%ready:
%endmacro

section .text
_start:
    mov r15d, 101
%if CHANGE = RELAX
    qcall 13, TARGET, LENGTH, 1
    expect TARGET
    call check_zero
%else
    qcall 13, TARGET, LENGTH, 3
    expect TARGET
    mov byte [abs TARGET], 0x15
    mov byte [abs SECOND], 0x2a
%endif

    lea rdi, [thread_entry]
    lea rsi, [thread_stack_top]
    xor edx, edx
    mov eax, 24
    syscall
    expect 2

    mov r15d, 102
%if CHANGE = RELAX
    ; These reads warm the read-only translations immediately before the AP's call.
    wait_flag ready
    qcall 37, 0
    call check_zero
    mov dword [warm], 1
    wait_flag changed
    mov byte [abs TARGET], 0x38
    mov byte [abs SECOND], 0x61
    cmp byte [abs TARGET], 0x38
    jne fail
    cmp byte [abs SECOND], 0x61
    jne fail
    qcall 0, 'W'
    qcall 8, 2
    expect 21
%else
    mov dword [ready], 1
    wait_flag warm
%if CHANGE = TIGHTEN
    qcall 26, TARGET, LENGTH, 1
%else
    qcall 14, TARGET, LENGTH
%endif
    expect 0
    mov dword [changed], 1
    qcall 8, 2
    expect -5
%if CHANGE = TIGHTEN
    call check_original
    qcall 0, 'P'
%else
    ; The old mapping has faulted and is gone. Both new pages must be zero-filled.
    qcall 0, 'M'
    qcall 13, TARGET, LENGTH, 3
    expect TARGET
    call check_zero
    qcall 0, 'Z'
%endif
%endif
    qcall 1, 0
    ud2

thread_entry:
    mov r15d, 103
%if CHANGE = RELAX
    mov dword [ready], 1
    wait_flag warm
    qcall 26, TARGET, LENGTH, 3
    expect 0
    mov dword [changed], 1
    qcall 1, 21
    ud2
%else
    wait_flag ready
    qcall 37, 0
    call check_original
%if CHANGE = TIGHTEN
    ; Populate writable translations on the AP as well as testing its reads.
    mov byte [abs TARGET], 0x15
    mov byte [abs SECOND], 0x2a
%endif
    mov dword [warm], 1
    wait_flag changed
%if CHANGE = TIGHTEN
    call check_original
    mov byte [abs SECOND], 0xff
%else
    mov al, [abs SECOND]
%endif
    ; Reaching this instruction means the old translation was still usable.
    jmp fail
%endif

%if CHANGE != RELAX
check_original:
    cmp byte [abs TARGET], 0x15
    jne fail
    cmp byte [abs SECOND], 0x2a
    jne fail
    ret
%endif

%if CHANGE != TIGHTEN
check_zero:
    cmp byte [abs TARGET], 0
    jne fail
    cmp byte [abs SECOND], 0
    jne fail
    ret
%endif

fail:
    qcall 1, r15
    ud2

section .data
ready: dd 0
warm: dd 0
changed: dd 0
align PAGE
thread_stack: times PAGE db 0
thread_stack_top:
