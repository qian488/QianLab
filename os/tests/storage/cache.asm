bits 64
default rel

global _start

%ifndef CACHED
    %define CACHED 0
%endif
%ifndef FAULTED
    %define FAULTED 0
%endif

%macro read_block 1
    mov edi, %1
    lea rsi, [buffer]
    mov edx, 1
    mov eax, 23 + CACHED * 20
    int 0x80
%endmacro

section .text
_start:
%if FAULTED
    mov r15d, 70
    mov byte [buffer], 0x5a
    read_block 7
    cmp rax, -5
    jne fail
    cmp byte [buffer], 0x5a
    jne fail
    mov r14d, 7
    call check
    call check
%else
    mov r15d, 71
    mov r14d, 1
    call check
    mov r14d, 7
    call check
    mov r14d, 1
    call check
    mov r14d, 12
    call check
    mov r14d, 1
    call check
    mov r14d, 7
    call check
%endif
    xor r15d, r15d
fail:
    mov edi, r15d
    mov eax, 1
    int 0x80

check:
    read_block r14d
    cmp rax, 512
    jne fail
    xor ecx, ecx
.next:
    lea edx, [rcx + rcx * 2]
    add edx, r14d
    lea rsi, [buffer]
    cmp byte [rsi + rcx], dl
    jne fail
    inc ecx
    cmp ecx, 512
    jne .next
    ret

section .data
buffer: times 512 db 0
