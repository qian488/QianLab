bits 64
default rel

global _start

section .text
_start:
    mov r15d, 90
    lea rdi, [pipe_fds]
    mov eax, 9                  ; pipe
    int 0x80
    test rax, rax
    jne fail
    cmp dword [pipe_fds], 0
    jne fail
    cmp dword [pipe_fds + 4], 1
    jne fail

    mov r15d, 91
    lea rdi, [launcher_path]
    mov esi, launcher_length
    mov edx, 1
    mov eax, 11                 ; spawn_with_fd
    int 0x80
    cmp rax, 2
    jne fail
    mov r12, rax
    mov edi, 1
    mov eax, 6                  ; close
    int 0x80
    test rax, rax
    jne fail

    mov r15d, 92
    xor edi, edi
    lea rsi, [received]
    mov edx, 1
    mov eax, 5                  ; read
    int 0x80
    cmp rax, 1
    jne fail
    cmp byte [received], 'C'
    jne fail
    xor edi, edi
    lea rsi, [received]
    mov edx, 1
    mov eax, 5
    int 0x80
    test rax, rax
    jne fail
    cmp byte [received], 'C'
    jne fail
    xor edi, edi
    mov eax, 6
    int 0x80
    test rax, rax
    jne fail

    mov r15d, 93
    mov rdi, r12
    mov eax, 8                  ; wait
    int 0x80
    cmp rax, 37
    jne fail

    mov r15d, 94
    mov edi, 1237
    mov eax, 2                  ; write_integer
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    jmp exit
fail:
    mov edi, r15d
exit:
    mov eax, 1
    int 0x80
    ud2

launcher_path: db "/bin/launcher"
launcher_length equ $ - launcher_path

section .data
pipe_fds: dq 0

section .bss
received: resb 1
