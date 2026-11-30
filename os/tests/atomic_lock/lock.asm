bits 64
default abs

global _start

%define BASE 0x60300000
%define PAGE_SIZE 0x1000
%define LOOPS 8
%define SYS_EXIT 1
%define SYS_PRINT 2
%define SYS_KEY 3
%define SYS_WAIT 8
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_FUTEX_WAIT 17
%define SYS_FUTEX_WAKE 18
%define EAGAIN -11

section .text
_start:
    mov edi, BASE
    mov esi, PAGE_SIZE
    mov edx, 3
    mov eax, SYS_MAP_SHARED
    int 0x80
    cmp rax, BASE
    jne fail
    mov dword [BASE], 0
    mov dword [BASE + 4], 0

    ; Exercise acquire and release with no other process runnable.
    call acquire
    cmp dword [BASE], 1
    jne fail
    call release
    cmp dword [BASE], 0
    jne fail

    mov eax, SYS_FORK
    int 0x80
    test rax, rax
    jz child_one
    cmp rax, 2
    jne fail
    mov eax, SYS_FORK
    int 0x80
    test rax, rax
    jz child_two
    cmp rax, 3
    jne fail

    mov edi, 2
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, 41
    jne fail
    mov edi, 3
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, 42
    jne fail
    cmp dword [BASE + 4], 16
    jne fail
    mov edi, 16
    mov eax, SYS_PRINT
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    jmp exit

child_one:
    mov r12d, LOOPS
    mov r13d, 41
    call acquire
    ; Hold the lock until the verifier sees the other child go to sleep.
    mov eax, SYS_KEY
    int 0x80
    cmp rax, 0x1e
    jne fail
    jmp critical

child_two:
    mov r12d, LOOPS
    mov r13d, 42

increment:
    call acquire
critical:
    mov eax, [BASE + 4]
    inc eax
    mov [BASE + 4], eax
    call release
    dec r12d
    jnz increment
    mov edi, r13d

exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

acquire:
    xor eax, eax
    mov ebx, 1
    lock cmpxchg dword [BASE], ebx
    jz .done
.contended:
    mov eax, 2
    xchg dword [BASE], eax
    test eax, eax
    jz .done
    mov edi, BASE
    mov esi, 2
    mov eax, SYS_FUTEX_WAIT
    int 0x80
    test rax, rax
    jz .contended
    cmp rax, EAGAIN
    je .contended
    jmp fail
.done:
    ret

release:
    xor eax, eax
    xchg dword [BASE], eax
    cmp eax, 2
    jne .done
    mov edi, BASE
    mov esi, 1
    mov eax, SYS_FUTEX_WAKE
    int 0x80
    test rax, rax
    js fail
.done:
    ret

fail:
    mov edi, 200
    jmp exit
