bits 64
default rel

global _start

%define SYS_EXIT 1
%define SYS_PRINT 2
%define SYS_PIPE 9
%define SYS_READ 5
%define SYS_CLOSE 6
%define SYS_WAIT 8
%define SYS_WRITE 10
%define SYS_SPAWN_WITH_FD 11
%define SYS_POLL 20
%define POLLIN 1
%define POLLOUT 4
%define POLLERR 8
%define POLLHUP 16
%define POLLNVAL 32

%macro poll_call 1
    lea rdi, [%1]
    mov esi, 2
    mov rdx, -1
    mov eax, SYS_POLL
    int 0x80
%endmacro

section .text
_start:
    mov r15d, 210
    lea rdi, [pipe_a]
    mov eax, SYS_PIPE
    int 0x80
    test rax, rax
    jne fail
    cmp dword [pipe_a], 0
    jne fail
    cmp dword [pipe_a + 4], 1
    jne fail

    mov r15d, 211
    lea rdi, [pipe_b]
    mov eax, SYS_PIPE
    int 0x80
    test rax, rax
    jne fail
    cmp dword [pipe_b], 2
    jne fail
    cmp dword [pipe_b + 4], 3
    jne fail

    mov r15d, 218
    lea rdi, [poll_controls]
    mov esi, 3
    xor edx, edx
    mov eax, SYS_POLL
    int 0x80
    cmp rax, 2
    jne fail
    cmp word [poll_controls + 6], POLLOUT
    jne fail
    cmp word [poll_controls + 14], POLLNVAL
    jne fail
    cmp word [poll_controls + 22], 0
    jne fail

    mov r15d, 219
    lea rdi, [poll_a]
    mov esi, 2
    mov edx, 2                 ; No runnable peer can change readiness yet.
    mov eax, SYS_POLL
    int 0x80
    test rax, rax
    jne fail
    mov ax, [poll_a + 6]
    or ax, [poll_b + 6]
    jne fail

    mov r15d, 223
    mov rdi, -1                ; Count zero ignores the array address.
    xor esi, esi
    xor edx, edx
    mov eax, SYS_POLL
    int 0x80
    test rax, rax
    jne fail
    mov esi, 9                 ; Over-limit count is rejected before copyin.
    mov eax, SYS_POLL
    int 0x80
    cmp rax, -22
    jne fail
    xor esi, esi
    mov rdx, -2
    mov eax, SYS_POLL
    int 0x80
    cmp rax, -22
    jne fail

    mov r15d, 220
    lea rdi, [buffer_end - 4]
    mov esi, 2
    xor edx, edx
    mov eax, SYS_POLL
    int 0x80
    cmp rax, -14
    jne fail
    lea rdi, [readonly_poll]
    mov esi, 1
    mov rdx, -1
    mov eax, SYS_POLL
    int 0x80                   ; No readiness, but copyout is already invalid.
    cmp rax, -14
    jne fail

    mov r15d, 212
    lea rdi, [writer_a_path]
    mov esi, writer_a_length
    mov edx, 1
    mov eax, SYS_SPAWN_WITH_FD
    int 0x80
    cmp rax, 2
    jne fail
    mov r12, rax

    mov r15d, 213
    lea rdi, [writer_b_path]
    mov esi, writer_b_length
    mov edx, 3
    mov eax, SYS_SPAWN_WITH_FD
    int 0x80
    cmp rax, 3
    jne fail
    mov r13, rax

    ; Parent retains only the two read ends. Children own the writers.
    mov edi, 1
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail
    mov edi, 3
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail

    ; A zero timeout observes both empty pipes without sleeping.
    mov word [poll_a + 6], 0xffff
    mov word [poll_b + 6], 0xffff
    lea rdi, [poll_a]
    mov esi, 2
    xor edx, edx
    mov eax, SYS_POLL
    int 0x80
    test rax, rax
    jne fail
    mov ax, [poll_a + 6]
    or ax, [poll_b + 6]
    jne fail

    mov r15d, 214
    poll_call poll_a
    cmp rax, 1
    jne fail
    cmp word [poll_a + 6], POLLIN
    jne fail
    test word [poll_b + 6], 0xffff
    jne fail
    xor edi, edi
    lea rsi, [byte_a]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    cmp rax, 1
    jne fail
    cmp byte [byte_a], 'A'
    jne fail

    mov r15d, 215
    poll_call poll_a
    cmp rax, 1
    jne fail
    cmp word [poll_b + 6], POLLIN
    jne fail
    test word [poll_a + 6], 0xffff
    jne fail
    mov edi, 2
    lea rsi, [byte_b]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    cmp rax, 1
    jne fail
    cmp byte [byte_b], 'B'
    jne fail

    mov r15d, 221
    poll_call poll_a
    cmp rax, 1
    jne fail
    cmp word [poll_a + 6], POLLHUP
    jne fail
    cmp word [poll_b + 6], 0
    jne fail
    xor edi, edi
    lea rsi, [byte_a]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    test rax, rax              ; HUP without bytes yields EOF.
    jne fail

    mov dword [poll_a], -1
    mov r15d, 222
    poll_call poll_a
    cmp rax, 1
    jne fail
    cmp word [poll_a + 6], 0
    jne fail
    cmp word [poll_b + 6], POLLHUP
    jne fail

    mov edi, 0
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail
    mov edi, 2
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail
    mov rdi, r12
    mov eax, SYS_WAIT
    int 0x80
    test rax, rax
    jne fail
    mov rdi, r13
    mov eax, SYS_WAIT
    int 0x80
    test rax, rax
    jne fail

    mov r15d, 224
    lea rdi, [pipe_a]
    mov eax, SYS_PIPE
    int 0x80
    test rax, rax
    jne fail
    mov edi, 1
    lea rsi, [full_payload]
    mov edx, 16
    mov eax, SYS_WRITE
    int 0x80
    cmp rax, 16
    jne fail
    lea rdi, [poll_full]
    mov esi, 2
    xor edx, edx
    mov eax, SYS_POLL
    int 0x80
    cmp rax, 1
    jne fail
    cmp word [poll_full + 6], POLLIN
    jne fail
    cmp word [poll_full + 14], 0
    jne fail
    xor edi, edi
    lea rsi, [byte_a]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    cmp rax, 1
    jne fail
    cmp byte [byte_a], '0'
    jne fail
    lea rdi, [poll_full]
    mov esi, 2
    xor edx, edx
    mov eax, SYS_POLL
    int 0x80
    cmp rax, 2
    jne fail
    cmp word [poll_full + 6], POLLIN
    jne fail
    cmp word [poll_full + 14], POLLOUT
    jne fail
    xor edi, edi
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail
    lea rdi, [poll_full + 8]
    mov esi, 1
    xor edx, edx
    mov word [poll_full + 12], 0
    mov eax, SYS_POLL
    int 0x80
    cmp rax, 1
    jne fail
    cmp word [poll_full + 14], POLLERR
    jne fail
    mov edi, 1
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail

    mov r15d, 225
    lea rdi, [pipe_a]
    mov eax, SYS_PIPE
    int 0x80
    test rax, rax
    jne fail
    mov edi, 1
    lea rsi, [full_payload]
    mov edx, 1
    mov eax, SYS_WRITE
    int 0x80
    cmp rax, 1
    jne fail
    mov edi, 1
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail

    lea rdi, [poll_full]
    mov esi, 1
    xor edx, edx
    mov eax, SYS_POLL
    int 0x80
    cmp rax, 1
    jne fail
    cmp word [poll_full + 6], POLLIN | POLLHUP
    jne fail
    xor edi, edi
    lea rsi, [byte_a]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    cmp rax, 1
    jne fail
    cmp byte [byte_a], '0'
    jne fail

    lea rdi, [poll_full]
    mov esi, 1
    xor edx, edx
    mov eax, SYS_POLL
    int 0x80
    cmp rax, 1
    jne fail
    cmp word [poll_full + 6], POLLHUP
    jne fail
    xor edi, edi
    lea rsi, [byte_a]
    mov edx, 1
    mov eax, SYS_READ
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    mov eax, SYS_CLOSE
    int 0x80
    test rax, rax
    jne fail

    mov edi, 321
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

writer_a_path: db "/bin/poll-a"
writer_a_length equ $ - writer_a_path
writer_b_path: db "/bin/poll-b"
writer_b_length equ $ - writer_b_path
readonly_poll: dd 0
               dw POLLIN, 0
full_payload: db "0123456789abcdef"

section .data
pipe_a: dq 0
pipe_b: dq 0
poll_a: dd 0
        dw POLLIN, 0
poll_b: dd 2
        dw POLLIN, 0
poll_controls: dd 1
               dw POLLIN | POLLOUT, 0xffff
               dd 7
               dw 0, 0xffff
               dd -1
               dw POLLIN | POLLOUT, 0xffff
poll_full: dd 0
           dw POLLIN, 0
           dd 1
           dw POLLOUT, 0

section .bss align=4096
byte_a: resb 1
byte_b: resb 1
alignb 4096
buffer: resb 4096
buffer_end:
