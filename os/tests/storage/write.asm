bits 64
default rel

global _start

%ifndef CHECK_ONLY
    %define CHECK_ONLY 0
%endif
%ifndef FAIL_FLUSH
    %define FAIL_FLUSH 0
%endif

section .text
_start:
%if !CHECK_ONLY
    mov r15d, 72
    call read_block
    cmp byte [buffer], 4
    jne fail

    mov r15d, 73
    lea rdi, [buffer]
    mov ecx, 512
    mov al, 0xc4
    rep stosb
    mov edi, 4
    lea rsi, [buffer]
    mov edx, 1
    mov eax, 44
    int 0x80
    cmp rax, 512
    jne fail

    mov r15d, 74
    mov eax, 45
    int 0x80
%if FAIL_FLUSH
    cmp rax, -5
    jne fail
    mov eax, 45
    int 0x80
%endif
    test rax, rax
    jne fail
%endif
    mov r15d, 75
    call read_block
    lea rsi, [buffer]
    mov ecx, 512
    mov rdi, rsi
    mov al, 0xc4
    repe scasb
    jne fail
    xor r15d, r15d
fail:
    mov edi, r15d
    mov eax, 1
    int 0x80

read_block:
    mov eax, 43
    mov edi, 4
    lea rsi, [buffer]
    mov edx, 1
    int 0x80
    cmp rax, 512
    jne fail
    ret

section .data
buffer: times 512 db 0
