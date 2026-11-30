bits 64
default rel

global _start

%define SYS_EXIT 1
%define SYS_PRINT 2
%define SYS_KEY 3
%define SYS_OPEN 4
%define SYS_READ 5
%define SYS_CLOSE 6
%define SYS_WAIT 8
%define SYS_PIPE 9
%define SYS_EXEC 12
%define SYS_FORK 15
%define SYS_DUP2 21

%macro duplicate 3
    mov edi, %1
    mov esi, %2
    mov eax, SYS_DUP2
    int 0x80
    cmp rax, %3
    jne fail
%endmacro

%macro open_file 3
    lea rdi, [%1]
    mov esi, %2
    mov eax, SYS_OPEN
    int 0x80
    cmp rax, %3
    jne fail
%endmacro

%macro close_fd 1
    mov edi, %1
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail
%endmacro

%macro read_file_byte 2
    mov edi, %1
    lea rsi, [buffer]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    cmp rax, 1
    jne fail
    cmp byte [buffer], %2
    jne fail
%endmacro

%macro make_pipe 2
    lea rdi, [fds]
    mov eax, SYS_PIPE
    int 0x80
    test rax, rax
    jne fail
    cmp dword [fds], %1
    jne fail
    cmp dword [fds + 4], %2
    jne fail
%endmacro

%macro exec_program 2
    lea rdi, [%1]
    mov esi, %2
    xor edx, edx
    xor r10d, r10d
    mov eax, SYS_EXEC
    int 0x80
    jmp fail
%endmacro

section .text
_start:
    mov r15d, 230
    open_file message_path, message_length, 0
    open_file other_path, other_length, 1
    read_file_byte 0, 'A'
    duplicate 7, 1, -9
    duplicate 0, 8, -9
    duplicate 0, 0, 0
    read_file_byte 1, 'X'
    duplicate 0, 1, 1
    read_file_byte 1, 'B'
    read_file_byte 0, 'C'
    duplicate 0, 1, 1         ; Both already refer to one open file description.
    xor edi, edi
    lea rsi, [buffer]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    test rax, rax
    jne fail

    mov r15d, 231
    make_pipe 2, 3
    make_pipe 4, 5
    mov eax, SYS_FORK
    int 0x80
    test rax, rax
    jz producer
    cmp rax, 2
    jne fail
    mov r12, rax
    mov eax, SYS_FORK
    int 0x80
    test rax, rax
    jz transformer
    cmp rax, 3
    jne fail
    mov r13, rax

    mov r15d, 232
    close_fd 2
    close_fd 5
%ifdef RETAIN_WRITER
    mov r15d, 234
    mov eax, SYS_KEY            ; Host releases the last writer after the empty read blocks.
    int 0x80
    cmp rax, 0x1e
    jne fail
%endif
    close_fd 3
    mov r15d, 232
    mov edi, 4
    lea rsi, [buffer]
    mov edx, 5
    mov eax, SYS_READ
    int 0x80
    cmp rax, 5
    jne fail
    cmp dword [buffer], 'QIAN'
    jne fail
    cmp byte [buffer + 4], '!'
    jne fail
    mov edi, 4
    lea rsi, [buffer]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    test rax, rax
    jne fail
    close_fd 4

    mov r15d, 233
    mov rdi, r12
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, 31
    jne fail
    mov rdi, r13
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, 32
    jne fail
    close_fd 0
    mov edi, 1
    lea rsi, [buffer]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    test rax, rax
    jne fail
    close_fd 1
    mov edi, 2132
    mov eax, SYS_PRINT
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    jmp exit

producer:
    mov r15d, 235
    duplicate 3, 5, 5
    duplicate 5, 1, 1
    close_fd 0
    close_fd 2
    close_fd 3
    close_fd 4
    close_fd 5
    exec_program producer_path, producer_length

transformer:
    mov r15d, 236
    duplicate 2, 0, 0
    duplicate 5, 1, 1
    close_fd 2
    close_fd 3
    close_fd 4
    close_fd 5
    exec_program transformer_path, transformer_length

fail:
    mov edi, r15d
exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

message_path: db "/etc/message"
message_length equ $ - message_path
other_path: db "/etc/other"
other_length equ $ - other_path
producer_path: db "/bin/producer"
producer_length equ $ - producer_path
transformer_path: db "/bin/upper"
transformer_length equ $ - transformer_path

section .data
fds: dq 0

section .bss
buffer: resb 5
