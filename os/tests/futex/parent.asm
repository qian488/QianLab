bits 64
default rel

global _start

%define BASE 0x601ff000
%define PAGE_SIZE 0x1000
%define LENGTH (2 * PAGE_SIZE)
%define SYS_EXIT 1
%define SYS_PRINT 2
%define SYS_KEY 3
%define SYS_SPAWN 7
%define SYS_WAIT 8
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_FUTEX_WAIT 17
%define SYS_FUTEX_WAKE 18
%define INITIAL_FLAG 17
%define READY_FLAG 1
%define PAYLOAD 0x31415926

%macro futex 3
    mov edi, %2
    mov rsi, %3
    mov eax, %1
    int 0x80
%endmacro

%macro reap 2
    mov edi, %1
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, %2
    jne fail
%endmacro

section .text
_start:
    mov r15d, 180
    mov edi, BASE
    mov esi, LENGTH
    mov edx, 3
    mov eax, SYS_MAP_SHARED
    int 0x80
    cmp rax, BASE
    jne fail

    mov r15d, 181
    futex SYS_FUTEX_WAKE, BASE + PAGE_SIZE, 1
    test rax, rax
    jne fail
    futex SYS_FUTEX_WAIT, BASE + PAGE_SIZE, 0
    cmp rax, -14                ; Metadata exists, but the current PTE is absent.
    jne fail

    mov r15d, 182
    futex SYS_FUTEX_WAIT, BASE + 1, 0
    cmp rax, -22
    jne fail
    futex SYS_FUTEX_WAKE, BASE + 1, 1
    cmp rax, -22
    jne fail
    lea rdi, [private_word]
    xor esi, esi
    mov eax, SYS_FUTEX_WAIT
    int 0x80
    cmp rax, -22                ; An aligned ELF data word is private.
    jne fail
    lea rdi, [private_word]
    mov esi, 1
    mov eax, SYS_FUTEX_WAKE
    int 0x80
    cmp rax, -22
    jne fail
    futex SYS_FUTEX_WAIT, BASE, 0x100000000
    cmp rax, -22                ; Values and counts must fit in a u32.
    jne fail
    futex SYS_FUTEX_WAKE, BASE, 0x100000000
    cmp rax, -22
    jne fail

    mov r15d, 183
    mov edx, BASE
    mov dword [rdx], INITIAL_FLAG
    futex SYS_FUTEX_WAKE, BASE, 1
    test rax, rax
    jne fail
    futex SYS_FUTEX_WAIT, BASE, 0
    cmp rax, -11
    jne fail
    mov edx, BASE
    cmp dword [rdx], INITIAL_FLAG
    jne fail
    mov dword [rdx], 0

    mov r15d, 184
    mov r12d, 22
    mov eax, SYS_FORK
    int 0x80
    test rax, rax
    jz delayed_waiter
    cmp rax, 2
    jne fail
    mov r12d, 23
    mov eax, SYS_FORK
    int 0x80
    test rax, rax
    jz waiter
    cmp rax, 3
    jne fail

    mov r15d, 185
    mov eax, SYS_KEY
    int 0x80
    cmp rax, 0x1e
    jne fail
    futex SYS_FUTEX_WAKE, BASE, 0
    test rax, rax
    jne fail

    mov r15d, 186
    lea rdi, [isolated_path]
    mov esi, isolated_length
    mov eax, SYS_SPAWN
    int 0x80
    cmp rax, 4
    jne fail
    reap 4, 25
    futex SYS_FUTEX_WAKE, BASE + 4, 1
    test rax, rax
    jne fail

    mov r15d, 187
    mov edx, BASE
    mov dword [rdx + 8], PAYLOAD
    mov dword [rdx], READY_FLAG
    futex SYS_FUTEX_WAKE, BASE, 1
    cmp rax, 1
    jne fail
    reap 3, 23
    futex SYS_FUTEX_WAKE, BASE, 1
    cmp rax, 1
    jne fail
    reap 2, 22

    mov r15d, 188
    mov edi, 1718
    mov eax, SYS_PRINT
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    jmp exit

delayed_waiter:
    ; Queue PID 2 after PID 3 so FIFO order differs from PID order.
    mov r15d, 192
    mov eax, SYS_KEY
    int 0x80
    cmp rax, 0x30
    jne fail

waiter:
    mov r15d, 189
    movq xmm15, r12
    futex SYS_FUTEX_WAIT, BASE, 0
    test rax, rax
    jne fail
    movq rdx, xmm15
    cmp rdx, r12
    jne fail
    mov edx, BASE
    cmp dword [rdx], READY_FLAG
    jne fail
    cmp dword [rdx + 8], PAYLOAD
    jne fail
    mov edi, r12d
    jmp exit

fail:
    mov edi, r15d
exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

isolated_path: db "/bin/isolated"
isolated_length equ $ - isolated_path

section .data align=4
private_word: dd 0
