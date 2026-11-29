bits 64
default rel

global _start

%define BASE 0x601ff000
%define LENGTH 0x8000
%define PAGE_SIZE 0x1000
%define FIRST (BASE + 8)
%define SECOND (BASE + PAGE_SIZE + 16)

section .text
_start:
    mov r15d, 131
    mov edi, BASE
%ifdef READONLY
    mov esi, PAGE_SIZE
    mov edx, 1
%elifdef NOEXEC
    mov esi, PAGE_SIZE
    mov edx, 1
%elifdef NOEXEC_PRESENT
    mov esi, PAGE_SIZE
    mov edx, 1
%elifdef UNMAPPED
    mov esi, PAGE_SIZE
    mov edx, 3
%else
    mov esi, LENGTH
    mov edx, 3
%endif
    mov eax, 13
    int 0x80
    cmp rax, BASE
    jne fail

%ifdef NOEXEC
    mov r15d, 135
    jmp rax                     ; Instruction fetch into an untouched non-executable page.
%else
    mov r15d, 132
    mov edx, FIRST
    cmp qword [rdx], 0
    jne fail
%ifdef READONLY
    mov r15d, 133
    mov qword [rdx], 1
    jmp fail
%elifdef NOEXEC_PRESENT
    mov r15d, 138
    mov eax, BASE
    jmp rax                     ; The first read installed the non-executable page.
%elifdef UNMAPPED
    mov r15d, 134
    mov edi, BASE
    mov esi, PAGE_SIZE
    mov eax, 14
    int 0x80
    test rax, rax
    jne fail
    mov edx, FIRST
    mov rax, [rdx]
    jmp fail
%else
    mov r15d, 136
    mov qword [rdx], 0x11226677
    mov edx, SECOND
    mov qword [rdx], 0x55776622
    cmp qword [rdx], 0x55776622
    jne fail
    mov edx, FIRST
    cmp qword [rdx], 0x11226677
    jne fail
    mov edi, 21                ; Both pages remain resident until process teardown.
    jmp exit
%endif
%endif
fail:
    mov edi, r15d
exit:
    mov eax, 1
    int 0x80
    ud2

section .data
    db 0
