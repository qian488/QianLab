bits 64
default rel
global _start

%define PAGE 4096
%define ROUNDS 32
%define SHARED 0x601ff000
%define CONTROL 0x60500000
%define CHILD_STATUS 48

%define SYS_WRITE_BYTE 0
%define SYS_EXIT 1
%define SYS_WAIT 8
%define SYS_FORK 15
%define SYS_MAP_SHARED 16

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

%macro rendezvous 1
    lock inc dword [r13 * 4 + CONTROL + %1 * ROUNDS * 4]
    mov ecx, 16000000
%%poll:
    cmp dword [r13 * 4 + CONTROL + %1 * ROUNDS * 4], 2
    je %%ready
    pause
    dec ecx
    jnz %%poll
    jmp fail
%%ready:
%endmacro

section .text
_start:
    mov r15d, 231
    qcall SYS_MAP_SHARED, CONTROL, PAGE, 3
    expect CONTROL
    mov dword [abs CONTROL], 0
    qcall SYS_MAP_SHARED, SHARED, ROUNDS * PAGE, 3
    expect SHARED

    qcall SYS_FORK
    xor r14d, r14d
    test rax, rax
    jz .setup
    expect 2
    mov r14d, 1
.setup:
    cld
    mov r12d, SHARED
    xor r13d, r13d

.page:
    mov r15d, 232
    rendezvous 0
    mov rdi, r12
    mov ecx, PAGE / 8
    xor eax, eax
    repe scasq
    jne fail

    mov r15d, 233
    rendezvous 1
    lea edx, [r13 + 0x100]
    lea ebx, [r13 + 0x200]
    test r14d, r14d
    jz .write_child
    mov [r12], edx
    jmp .check_writes
.write_child:
    mov [r12 + PAGE - 4], ebx
.check_writes:
    mov r15d, 234
    rendezvous 2
    cmp [r12], edx
    jne fail
    cmp [r12 + PAGE - 4], ebx
    jne fail
    add r12d, PAGE
    inc r13d
    cmp r13d, ROUNDS
    jb .page

    test r14d, r14d
    jz .child_done
    qcall SYS_WRITE_BYTE, 'P'
    mov r15d, 235
    qcall SYS_WAIT, 2
    expect CHILD_STATUS
    qcall SYS_EXIT, 0
    ud2
.child_done:
    qcall SYS_WRITE_BYTE, 'C'
    qcall SYS_EXIT, CHILD_STATUS
    ud2

fail:
    qcall SYS_EXIT, r15
    ud2
