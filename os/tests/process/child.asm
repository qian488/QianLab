bits 64
default rel

global _start

%define SYS_EXIT  1
%define SYS_KEY   3
%define SYS_OPEN  4
%define SYS_READ  5
%define SYS_CLOSE 6
%define SYS_SPAWN 7
%define SYS_WAIT  8

%ifndef CHILD_EXIT
    %define CHILD_EXIT 42
%endif

section .text
_start:
%ifdef FAULT
    ud2
%elifdef BRANCH
    lea rdi, [child_path]
    mov esi, child_length
    mov eax, SYS_SPAWN
    int 0x80
    test rax, rax
    jle branch_fail
    lea rdi, [key_path]
    mov esi, key_length
    mov eax, SYS_SPAWN
    int 0x80
    test rax, rax
    jle branch_fail
    mov edi, 44
    jmp branch_exit
branch_fail:
    mov edi, 66
branch_exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

child_path: db "/bin/child"
child_length equ $ - child_path
key_path: db "/bin/child-key"
key_length equ $ - key_path
%else
    mov r15d, 61
    cmp dword [private_value], 0
    jne fail
    mov dword [private_value], CHILD_EXIT
    mov ebx, 0x11224400 + CHILD_EXIT
    push 0x55667700 + CHILD_EXIT
    mov r14, rsp
    movdqu xmm15, [child_vector]

    mov r15d, 62
    xor edi, edi                ; Fresh descriptor table, even when init holds fd 0.
    lea rsi, [file_byte]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    cmp rax, -9                 ; EBADF
    jne fail

    mov r15d, 63
    lea rdi, [message_path]
    mov esi, message_length
    mov eax, SYS_OPEN
    int 0x80
    test rax, rax
    js fail
    mov r12, rax
    mov rdi, r12
    lea rsi, [file_byte]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    cmp rax, 1
    jne fail
    cmp byte [file_byte], 'A'
    jne fail
    mov rdi, r12
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail

    mov r15d, 64
%if CHILD_EXIT == 43
    mov eax, SYS_KEY
    int 0x80
    cmp rax, 0x1e              ; The host sends 'a' only after the parent blocks in wait.
    jne fail
    mov r15d, 65
    mov edi, 2                  ; PID 2 is a sibling and belongs to init.
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, -10                ; ECHILD
    jne fail
    mov r15d, 64
%endif
%ifdef ADOPTED
    mov eax, SYS_KEY
    int 0x80
    cmp rax, 0x30              ; 'b' arrives after init adopts and waits on this child.
    jne fail
%endif
    mov ecx, 100000
    xor eax, eax
busy:
    add eax, 1
    dec ecx
    jne busy
    cmp eax, 100000
    jne fail
    cmp rbx, 0x11224400 + CHILD_EXIT
    jne fail
    cmp rsp, r14
    jne fail
    cmp qword [rsp], 0x55667700 + CHILD_EXIT
    jne fail
    add rsp, 8
    movdqu xmm0, [child_vector]
    pcmpeqb xmm15, xmm0
    pmovmskb eax, xmm15
    cmp eax, 0xffff
    jne fail
    cmp dword [private_value], CHILD_EXIT
    jne fail

    mov edi, CHILD_EXIT
    jmp exit
fail:
    mov edi, r15d
exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

message_path: db "/etc/message"
message_length equ $ - message_path
child_vector: dq 0x0123456789abcd00 + CHILD_EXIT, 0xaa55aa55aa55aa00 + CHILD_EXIT
%endif

section .data
    db 0

section .bss
private_value: resd 1
file_byte: resb 1
