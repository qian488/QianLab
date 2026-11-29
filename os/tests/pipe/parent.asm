bits 64
default rel

global _start

%define SYS_EXIT  1
%define SYS_PRINT 2
%define SYS_READ  5
%define SYS_CLOSE 6
%define SYS_WAIT  8
%define SYS_PIPE  9
%define SYS_WRITE 10
%define SYS_SPAWN_WITH_FD 11
%define PAGE_SIZE 4096

%macro pipe_call 1
    lea rdi, [%1]
    mov eax, SYS_PIPE
    int 0x80
%endmacro

%macro transfer 4
    mov edi, %2
    lea rsi, [%3]
    mov edx, %4
    mov eax, %1
    int 0x80
%endmacro

%macro close_checked 1
    mov edi, %1
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail
%endmacro

%macro spawn_with_fd 3
    lea rdi, [%1]
    mov esi, %2
    mov edx, %3
    mov eax, SYS_SPAWN_WITH_FD
    int 0x80
%endmacro

%macro wait_child 1
    mov rdi, r14
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, %1
    jne fail
%endmacro

%macro make_pipe 0
    pipe_call descriptors
    test rax, rax
    jne fail
    mov r12d, [descriptors]
    mov r13d, [descriptors + 4]
    test r12d, r12d
    jne fail
    cmp r13d, 1
    jne fail
%endmacro

section .text
_start:
    mov r15d, 70
    mov dword [buffer_end - 4], 0x1234abcd
    pipe_call buffer_end - 4
    cmp rax, -14
    jne fail
    cmp dword [buffer_end - 4], 0x1234abcd
    jne fail

    mov r15d, 71
    make_pipe
    transfer SYS_READ, r13d, buffer, 1
    cmp rax, -9
    jne fail
    transfer SYS_WRITE, r12d, buffer, 1
    cmp rax, -9
    jne fail

    mov r15d, 87
    transfer SYS_READ, r12d, buffer_end, 0
    test rax, rax
    jne fail
    transfer SYS_WRITE, r13d, buffer_end, 0
    test rax, rax
    jne fail

    mov r15d, 72
    spawn_with_fd writer_path, writer_length, 7
    cmp rax, -9
    jne fail
    spawn_with_fd missing_path, missing_length, r13d
    cmp rax, -2
    jne fail
    spawn_with_fd writer_path, writer_length, r13d
    cmp rax, 2
    jne fail
    mov r14, rax
    close_checked r13d

    mov r15d, 73
    transfer SYS_READ, r12d, buffer, 1
    cmp rax, 1
    jne fail
    cmp byte [buffer], 'A'
    jne fail

    mov r15d, 74
    mov byte [buffer_end - 1], 0x5a
    transfer SYS_READ, r12d, buffer_end - 1, 2
    cmp rax, -14
    jne fail
    cmp byte [buffer_end - 1], 0x5a
    jne fail
    mov byte [buffer + 2], 0x5a
    transfer SYS_READ, r12d, buffer, 16
    cmp rax, 2
    jne fail
    cmp word [buffer], 0x4342
    jne fail
    cmp byte [buffer + 2], 0x5a
    jne fail
    transfer SYS_READ, r12d, buffer, 16
    test rax, rax
    jne fail
    close_checked r12d
    wait_child 0

    mov r15d, 75
    make_pipe
    spawn_with_fd reader_path, reader_length, r12d
    cmp rax, 3
    jne fail
    mov r14, rax
    close_checked r12d
    mov byte [buffer_end - 1], '!'
    transfer SYS_WRITE, r13d, buffer_end - 1, 2
    cmp rax, -14
    jne fail
    transfer SYS_WRITE, r13d, initial_bytes, 20
    cmp rax, 16
    jne fail

    mov r15d, 76
    transfer SYS_WRITE, r13d, wrapped_bytes, 12
    cmp rax, 8
    jne fail
    close_checked r13d
    wait_child 0

    mov r15d, 77
    make_pipe
    spawn_with_fd fault_path, fault_length, r12d
    cmp rax, 4
    jne fail
    mov r14, rax
    close_checked r12d
    transfer SYS_WRITE, r13d, initial_bytes, 16
    cmp rax, 16
    jne fail
    transfer SYS_WRITE, r13d, wrapped_bytes, 1
    cmp rax, -32
    jne fail
    close_checked r13d
    wait_child -5

    mov r15d, 78
    make_pipe
    spawn_with_fd closer_path, closer_length, r13d
    cmp rax, 5
    jne fail
    mov r14, rax
    close_checked r13d
    mov byte [buffer], 0x5a
    transfer SYS_READ, r12d, buffer, 1
    test rax, rax
    jne fail
    cmp byte [buffer], 0x5a
    jne fail
    close_checked r12d
    wait_child 0

    mov r15d, 79
    xor ebx, ebx
fill_slots:
    pipe_call descriptors
    test rax, rax
    jne fail
    cmp dword [descriptors], ebx
    jne fail
    inc ebx
    cmp dword [descriptors + 4], ebx
    jne fail
    inc ebx
    cmp ebx, 8
    jne fill_slots
    mov qword [descriptors], -1
    pipe_call descriptors
    cmp rax, -24                ; All eight descriptor slots are occupied.
    jne fail
    cmp qword [descriptors], -1
    jne fail

    mov r15d, 88
    close_checked 4
    close_checked 6
    pipe_call descriptors
    cmp rax, -23                ; Two descriptor slots are free, but all four pipes remain live.
    jne fail
    cmp qword [descriptors], -1
    jne fail

    mov r15d, 80
    close_checked 5
    pipe_call descriptors
    test rax, rax
    jne fail
    cmp dword [descriptors], 4
    jne fail
    cmp dword [descriptors + 4], 5
    jne fail
    close_checked 7
    pipe_call descriptors
    test rax, rax
    jne fail
    cmp dword [descriptors], 6
    jne fail
    cmp dword [descriptors + 4], 7
    jne fail
    xor ebx, ebx
drain_slots:
    close_checked ebx
    inc ebx
    cmp ebx, 8
    jne drain_slots

    mov r15d, 81
    mov edi, 1616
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

writer_path: db "/bin/writer"
writer_length equ $ - writer_path
reader_path: db "/bin/reader"
reader_length equ $ - reader_path
fault_path: db "/bin/fault"
fault_length equ $ - fault_path
closer_path: db "/bin/closer"
closer_length equ $ - closer_path
missing_path: db "/bin/missing"
missing_length equ $ - missing_path
initial_bytes: db "ABCDEFGHIJKLMNOPQRST"
wrapped_bytes: db "qrstuvwxyz12"

section .data
descriptors: dq 0

section .bss align=4096
buffer: resb PAGE_SIZE
buffer_end:
