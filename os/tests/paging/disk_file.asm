bits 64
default rel
global _start

%ifndef CHILD
    %define CHILD 0
%endif
%ifndef DEFERRED
    %define DEFERRED 1
%endif
%ifndef PERMANENT_FAILURE
    %define PERMANENT_FAILURE 0
%endif

%define PAGE 4096

%if CHILD
    %define ADDRESS 0x70002000
%else
    %define ADDRESS 0x60001000
%endif

section .text
_start:
%if !CHILD
    mov r15d, 146
    lea rdi, [child_path]
    mov esi, child_path_length
    mov eax, 7
    int 0x80
    cmp rax, 2
    jne fail
    mov r12, rax
%endif

%if CHILD || !PERMANENT_FAILURE
    mov r15d, 147
    mov edi, ADDRESS
    mov esi, DEFERRED
    mov eax, 29
    int 0x80
    cmp rax, ADDRESS
    jne fail

    ; The first load faults. After resuming, compare all 4096 bytes.
    mov r15d, 148
    mov edi, ADDRESS
    xor ecx, ecx
.verify:
    imul eax, ecx, 13
    mov edx, ecx
    shr edx, 9
    add eax, edx
    add eax, 5
    cmp [rdi + rcx], al
    jne fail
    inc ecx
    cmp ecx, PAGE
    jb .verify
%endif

%if !CHILD
    mov r15d, 149
    mov rdi, r12
    mov eax, 8
    int 0x80
    %if PERMANENT_FAILURE
        cmp rax, -5
        jne fail
    %else
        test rax, rax
        jne fail
    %endif
%endif

    xor r15d, r15d
fail:
    mov edi, r15d
    mov eax, 1
    int 0x80
    ud2

%if !CHILD
child_path: db '/bin/child'
child_path_length equ $ - child_path
%endif
