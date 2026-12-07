bits 64
default rel
global _start

%define PAGE 4096
%define BASE_PARENT 0x601ff000
%define BASE_CHILD 0x70400000
%define CONTROL 0x60500000
%define CHILD_STATUS 47

%define SYS_WRITE_BYTE 0
%define SYS_EXIT 1
%define SYS_OPEN 4
%define SYS_CLOSE 6
%define SYS_WAIT 8
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_MAP_FILE 22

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
    lock inc dword [abs CONTROL + %1]
    mov ecx, 16000000
%%poll:
    cmp dword [abs CONTROL + %1], 2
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
    mov qword [abs CONTROL], 0
    qcall SYS_FORK
    test rax, rax
    jz .child
    expect 2
    mov r13d, BASE_PARENT
    jmp .map
.child:
    mov r13d, BASE_CHILD

.map:
    mov r15d, 232
    lea rdi, [file_path]
    mov esi, file_path_length
    mov eax, SYS_OPEN
    syscall
    test rax, rax
    js fail
    mov r12, rax

    mov rdi, r13
    mov esi, 2 * PAGE
    mov edx, 1
    mov r10, r12
    xor r8d, r8d
    mov r9d, 1
    mov eax, SYS_MAP_FILE
    syscall
    expect r13
    qcall SYS_CLOSE, r12
    expect 0

    mov r15d, 233
    rendezvous 0
    xor ecx, ecx
.full_page:
    imul eax, ecx, 17
    mov ebx, ecx
    shr ebx, 7
    xor eax, ebx
    xor al, 0x5a
    cmp byte [r13 + rcx], al
    jne fail
    inc ecx
    cmp ecx, PAGE
    jb .full_page

    mov r15d, 234
    rendezvous 4
    cmp dword [r13 + PAGE], 'WXYZ'
    jne fail
    cmp byte [r13 + PAGE + 4], 'T'
    jne fail
    lea rdi, [r13 + PAGE + 5]
    mov ecx, PAGE - 5
    xor eax, eax
    repe scasb
    jne fail

    cmp r13d, BASE_CHILD
    je .child_done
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

file_path: db "/etc/archive-pages"
file_path_length equ $ - file_path
