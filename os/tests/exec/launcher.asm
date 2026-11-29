bits 64
default rel

global _start

%define PAGE_SIZE 4096
%define ARGC_LIMIT 8

%macro exec_program 4
    lea rdi, [%1]
    mov esi, %2
    lea rdx, [%3]
    mov r10d, %4
    mov eax, 12
    int 0x80
%endmacro

%macro read_file 0
    xor edi, edi
    lea rsi, [file_byte]
    mov edx, 1
    mov eax, 5
    int 0x80
%endmacro

section .text
_start:
    mov r15d, 95
    lea rdi, [message_path]
    mov esi, message_length
    mov eax, 4                  ; open
    int 0x80
    test rax, rax               ; fd 0, alongside the inherited fd 1
    jne fail
    read_file
    cmp rax, 1
    jne fail
    cmp byte [file_byte], 'A'
    jne fail

    mov dword [private_value], 0x12374466
    mov ebx, 0x21436507
    mov r12d, 0x1275ac6f
    push 0x8ac6431
    mov r14, rsp
    movdqu xmm15, [launcher_vector]

    mov r15d, 96
    exec_program missing_path, missing_length, buffer_end, 0
    cmp rax, -2                 ; ENOENT, argc=0 ignores an unreadable records address
    jne fail

    mov r15d, 97
    exec_program malformed_path, malformed_length, buffer_end, 0
    cmp rax, -8                 ; ENOEXEC
    jne fail

    mov r15d, 98
    mov byte [buffer_end - 1], '/'
    exec_program buffer_end - 1, replacement_length, records, 0
    cmp rax, -14                ; EFAULT for a path spanning into an unmapped page
    jne fail
    exec_program replacement_path, replacement_length, buffer_end - 8, 1
    cmp rax, -14                ; EFAULT for a partial argument record
    jne fail
    lea rax, [buffer_end - 1]
    mov [records], rax
    mov qword [records + 8], 2
    exec_program replacement_path, replacement_length, records, 1
    cmp rax, -14                ; EFAULT for a partial argument payload
    jne fail

    mov r15d, 99
    exec_program replacement_path, replacement_length, records, ARGC_LIMIT + 1
    cmp rax, -7                 ; E2BIG
    jne fail

    mov r15d, 100
    lea rax, [buffer]
    mov [records], rax
    mov qword [records + 8], 256 ; NUL terminator would push total beyond 256.
    exec_program replacement_path, replacement_length, records, 1
    cmp rax, -7
    jne fail

    mov r15d, 101
    lea rax, [embedded_nul]
    mov [records], rax
    mov qword [records + 8], embedded_length
    exec_program replacement_path, replacement_length, records, 1
    cmp rax, -22                ; EINVAL
    jne fail

    mov r15d, 102
    cmp dword [private_value], 0x12374466
    jne fail
    cmp rbx, 0x21436507
    jne fail
    cmp r12, 0x1275ac6f
    jne fail
    cmp rsp, r14
    jne fail
    cmp qword [rsp], 0x8ac6431
    jne fail
    movdqu xmm1, [launcher_vector]
    pcmpeqb xmm1, xmm15
    pmovmskb eax, xmm1
    cmp eax, 0xffff
    jne fail
    add rsp, 8

    mov r15d, 103
    read_file
    cmp rax, 1
    jne fail
    cmp byte [file_byte], 'B'
    jne fail

    mov r15d, 104
    mov eax, 3                  ; read_key
    int 0x80
    cmp rax, 0x1e
    jne fail

    ; Both records[0] and the first string cross a mapped page boundary.
    mov dword [buffer + 2 * PAGE_SIZE - 2], 0x73726966
    mov byte [buffer + 2 * PAGE_SIZE + 2], 't'
    lea rax, [buffer + 2 * PAGE_SIZE - 2]
    mov [buffer + PAGE_SIZE - 8], rax
    mov qword [buffer + PAGE_SIZE], 5
    mov qword [buffer + PAGE_SIZE + 8], -1 ; Empty argument needs no readable source pointer.
    mov qword [buffer + PAGE_SIZE + 16], 0
    lea rax, [last_argument]
    mov [buffer + PAGE_SIZE + 24], rax
    mov qword [buffer + PAGE_SIZE + 32], 4

    ; With 3 MiB of RAM this valid ELF exceeds available pages mid-load.
    push 0x7134628a
    mov r14, rsp
    mov r15d, 111
    exec_program large_path, large_length, buffer + PAGE_SIZE - 8, 3
    cmp rax, -12                ; ENOMEM
    jne fail

    mov r15d, 112
    cmp dword [private_value], 0x12374466
    jne fail
    cmp rbx, 0x21436507
    jne fail
    cmp r12, 0x1275ac6f
    jne fail
    cmp rsp, r14
    jne fail
    cmp qword [rsp], 0x7134628a
    jne fail
    movdqu xmm1, [launcher_vector]
    pcmpeqb xmm1, xmm15
    pmovmskb eax, xmm1
    cmp eax, 0xffff
    jne fail
    add rsp, 8

    mov r15d, 105
    exec_program replacement_path, replacement_length, buffer + PAGE_SIZE - 8, 3
fail:
    mov edi, r15d
    mov eax, 1                  ; Successful exec never returns to this image.
    int 0x80
    ud2

replacement_path: db "/bin/replacement"
replacement_length equ $ - replacement_path
large_path: db "/bin/large"
large_length equ $ - large_path
missing_path: db "/bin/missing"
missing_length equ $ - missing_path
malformed_path: db "/bin/malformed"
malformed_length equ $ - malformed_path
message_path: db "/etc/message"
message_length equ $ - message_path
embedded_nul: db "x", 0, "y"
embedded_length equ $ - embedded_nul
last_argument: db "tail"
launcher_vector: dq 0x123456789abcdef0, 0xfeedfaceaabbccdd

section .data
    db 0

section .bss align=4096
private_value: resd 1
file_byte: resb 1
alignb 8
records: resq 2
alignb PAGE_SIZE
buffer: resb 3 * PAGE_SIZE
buffer_end:
