bits 64
default rel

global _start

%define BASE 0x601ff000
%define LENGTH 0x3000
%define FIRST (BASE + 8)
%define SECOND (BASE + 0x1010)
%define THIRD (BASE + 0x2008)
%define PARENT_FIRST 0x11335577
%define CHILD_FIRST 0x66778822
%define PARENT_UPDATED 0x22774466
%define REGISTER_TOKEN 0x75896214
%define FRAME_TOKEN 0x61559238
%define STACK_TOKEN 0x6adc5f2a
%define DATA_TOKEN 0x5ea1f05a

%macro read_file_byte 1
    mov rdi, r12
    mov esi, %1
    mov edx, 1
    mov eax, 5
    int 0x80
%endmacro

%macro verify_context 0
    cmp rbx, REGISTER_TOKEN
    jne fail
    cmp rbp, FRAME_TOKEN
    jne fail
    cmp rsp, r14
    jne fail
    cmp qword [rsp], STACK_TOKEN
    jne fail
    cmp dword [private_bss], DATA_TOKEN
    jne fail
    movdqu xmm0, [vector_token]
    pcmpeqb xmm0, xmm15
    pmovmskb eax, xmm0
    cmp eax, 0xffff
    jne fail
%endmacro

section .text
_start:
    mov r15d, 140
    mov edi, BASE
    mov esi, LENGTH
    mov edx, 3
    mov eax, 13                 ; map_anon
    int 0x80
    cmp rax, BASE
    jne fail
    mov edx, FIRST
    mov qword [rdx], PARENT_FIRST
    mov edx, SECOND
    mov qword [rdx], 0

    mov r15d, 141
    lea rdi, [message_path]
    mov esi, message_length
    mov eax, 4                  ; open
    int 0x80
    test rax, rax
    js fail
    mov r12, rax
    read_file_byte SECOND
    cmp rax, 1
    jne fail
    mov edx, SECOND
    cmp qword [rdx], 'A'
    jne fail

    mov rbx, REGISTER_TOKEN
    mov rbp, FRAME_TOKEN
    push STACK_TOKEN
    mov r14, rsp
    mov dword [private_bss], DATA_TOKEN
    movdqu xmm15, [vector_token]

    mov r15d, 142
    mov eax, 15                 ; fork
    int 0x80
    test rax, rax
    jz child
    cmp rax, 2
    jne fail
    mov r13, rax

    mov r15d, 143
    mov rdi, r13
    mov eax, 8                  ; wait
    int 0x80
    cmp rax, 23
    jne fail

    mov r15d, 144
    verify_context
    mov edx, FIRST
    cmp qword [rdx], PARENT_FIRST
    jne fail
    mov edx, SECOND
    cmp qword [rdx], 'A'
    jne fail

    mov r15d, 145
    mov edx, FIRST
    mov qword [rdx], PARENT_UPDATED  ; The parent's COW frame now has one owner.
    cmp qword [rdx], PARENT_UPDATED
    jne fail
    read_file_byte FIRST + 8
    cmp rax, 1
    jne fail
    mov edx, FIRST + 8
    cmp qword [rdx], 'C'       ; The child's read advanced the shared file offset.
    jne fail
    mov edx, THIRD
    cmp qword [rdx], 0         ; The child's lazy commit left this page untouched.
    jne fail

    mov r15d, 146
    mov edi, 1500
    mov eax, 2                  ; write_integer
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    jmp exit

child:
    mov r15d, 147
    verify_context
    mov edx, FIRST
    cmp qword [rdx], PARENT_FIRST
    jne fail
    mov edx, SECOND
    cmp qword [rdx], 'A'
    jne fail

    mov r15d, 148
    mov eax, 3                  ; read_key
    int 0x80
    cmp rax, 0x1e
    jne fail
    verify_context

    mov r15d, 149
    mov edx, FIRST
    mov qword [rdx], CHILD_FIRST
    cmp qword [rdx], CHILD_FIRST
    jne fail
    read_file_byte SECOND
    cmp rax, 1
    jne fail
    mov edx, SECOND
    cmp qword [rdx], 'B'
    jne fail

    mov r15d, 150
    mov edx, THIRD
    cmp qword [rdx], 0
    jne fail
    mov qword [rdx], 0x55667722
    cmp qword [rdx], 0x55667722
    jne fail
    mov edi, 23
    jmp exit

fail:
    mov edi, r15d
exit:
    mov eax, 1
    int 0x80
    ud2

message_path: db "/etc/message"
message_length equ $ - message_path
vector_token: dq 0x123456789abcdef0, 0xfedcba9876543210

section .data
    db 0

section .bss
private_bss: resd 1
