bits 64
default rel

global _start

%define SYS_EXIT  1
%define SYS_PRINT 2
%define SYS_OPEN  4
%define SYS_READ  5
%define SYS_CLOSE 6
%define SYS_SPAWN 7
%define SYS_WAIT  8

%macro path_call 3
    lea rdi, [%2]
    mov esi, %3
    mov eax, %1
    int 0x80
%endmacro

%macro read_byte 0
    mov rdi, r12
    lea rsi, [file_byte]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
%endmacro

%macro wait_child 1
    mov rdi, %1
    mov eax, SYS_WAIT
    int 0x80
%endmacro

section .text
_start:
    mov r15d, 31
    path_call SYS_SPAWN, missing_path, missing_length
    cmp rax, -2                 ; ENOENT
    jne fail
    mov r15d, 32
    xor edi, edi
    mov esi, child_length
    mov eax, SYS_SPAWN
    int 0x80
    cmp rax, -14                ; EFAULT
    jne fail
    mov r15d, 33
    path_call SYS_SPAWN, malformed_path, malformed_length
    cmp rax, -8                 ; ENOEXEC
    jne fail

    mov r15d, 34
    path_call SYS_OPEN, message_path, message_length
    test rax, rax
    js fail
    mov r12, rax
    read_byte
    cmp rax, 1
    jne fail
    cmp byte [file_byte], 'A'
    jne fail

    mov dword [private_value], 0x424255aa
    mov ebx, 0x1a2b3c4d
    push 0x44556677
    mov r13, rsp
    movdqu xmm15, [parent_vector]

    mov r15d, 35
    path_call SYS_SPAWN, child_path, child_length
    test rax, rax
    jle fail
    mov r14, rax
    path_call SYS_SPAWN, second_path, second_length
    test rax, rax
    jle fail
    cmp rax, r14
    je fail
    mov rbp, rax

    mov r15d, 36
    wait_child rbp
    cmp rax, 43
    jne fail
    mov r15d, 37
    wait_child r14
    cmp rax, 42
    jne fail
    mov r15d, 38
    wait_child rbp
    cmp rax, -10                ; ECHILD for an already reaped PID.
    jne fail
    wait_child r14
    cmp rax, -10
    jne fail
    mov edi, 0x7ffffffe
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, -10
    jne fail

    mov r15d, 39
    cmp rbx, 0x1a2b3c4d
    jne fail
    cmp rsp, r13
    jne fail
    cmp qword [rsp], 0x44556677
    jne fail
    add rsp, 8
    movdqu xmm0, [parent_vector]
    pcmpeqb xmm15, xmm0
    pmovmskb eax, xmm15
    cmp eax, 0xffff
    jne fail
    cmp dword [private_value], 0x424255aa
    jne fail

    mov r15d, 40
    read_byte
    cmp rax, 1
    jne fail
    cmp byte [file_byte], 'B'
    jne fail
    mov rdi, r12
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail

    mov r15d, 41
    path_call SYS_SPAWN, fault_path, fault_length
    test rax, rax
    jle fail
    mov r14, rax
    wait_child r14
    cmp rax, -5                 ; EIO for a child fault.
    jne fail
    wait_child r14
    cmp rax, -10
    jne fail

    mov r15d, 44
    path_call SYS_SPAWN, branch_path, branch_length
    test rax, rax
    jle fail
    mov r14, rax
    wait_child r14
    cmp rax, 44
    jne fail

    ; This fixture starts exactly two children under branch, with consecutive PIDs.
    mov r15d, 45
    lea rdi, [r14 + 1]
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, 42
    jne fail
    lea rdi, [r14 + 2]
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, 47
    jne fail

    ; Leave one child parked in read_key when this boot's init exits.
    mov r15d, 43
    path_call SYS_SPAWN, second_path, second_length
    test rax, rax
    jle fail
    cmp rax, r14
    jbe fail

    mov r15d, 42
    mov edi, 4242
    mov eax, SYS_PRINT
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    jmp exit

fail:
    mov edi, r15d
exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

child_path: db "/bin/child"
child_length equ $ - child_path
second_path: db "/bin/child-two"
second_length equ $ - second_path
fault_path: db "/bin/fault"
fault_length equ $ - fault_path
branch_path: db "/bin/branch"
branch_length equ $ - branch_path
malformed_path: db "/bin/malformed"
malformed_length equ $ - malformed_path
missing_path: db "/bin/missing"
missing_length equ $ - missing_path
message_path: db "/etc/message"
message_length equ $ - message_path
parent_vector: dq 0x123456789abcdef0, 0xfeedfaceaabbccdd

section .data
    db 0

section .bss
private_value: resd 1
file_byte: resb 1
