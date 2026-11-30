bits 64
default abs

global _start

%define BASE 0x60300000
%define PAGE_SIZE 0x1000
%define LOOPS 8
%define COUNTER (BASE + 4)
%define READ_TWO (BASE + 8)
%define READ_THREE (BASE + 12)
%define WRITE_TWO (BASE + 16)
%define WRITE_THREE (BASE + 20)
%define SYS_EXIT 1
%define SYS_PRINT 2
%define SYS_WAIT 8
%define SYS_FORK 15
%define SYS_MAP_SHARED 16

section .text
_start:
    mov edi, BASE
    mov esi, PAGE_SIZE
    mov edx, 3
    mov eax, SYS_MAP_SHARED
    int 0x80
    cmp rax, BASE
    jne fail
    mov dword [COUNTER], 0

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
    cmp rax, 51
    jne fail
    mov edi, 3
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, 52
    jne fail
    mov eax, [COUNTER]
    cmp eax, LOOPS
    jne fail
    mov edi, eax
    mov eax, SYS_PRINT
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    jmp exit

child_one:
    mov r13d, 51
    mov r8d, READ_TWO
    mov r9d, READ_THREE
    mov r10d, WRITE_TWO
    mov r11d, WRITE_THREE
    jmp race_loop

child_two:
    mov r13d, 52
    mov r8d, READ_THREE
    mov r9d, READ_TWO
    mov r10d, WRITE_THREE
    mov r11d, WRITE_TWO

race_loop:
    mov r12d, 1
.next:
    mov ebx, [COUNTER]
    ; Force both loads to complete before either worker stores its result.
    mov dword [r8], r12d
.wait_for_load:
    pause
    cmp dword [r9], r12d
    jb .wait_for_load
    inc ebx
    mov [COUNTER], ebx
    mov dword [r10], r12d
.wait_for_store:
    pause
    cmp dword [r11], r12d
    jb .wait_for_store
    inc r12d
    cmp r12d, LOOPS
    jbe .next
    mov edi, r13d

exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

fail:
    mov edi, 200
    jmp exit
