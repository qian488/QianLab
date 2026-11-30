bits 64
default rel
global _start

%define PAGE 4096
%define ADDRESS 0x601ff000
%define SYS_EXIT 1
%define SYS_WAIT 8
%define SYS_MAP_ANON 13
%define SYS_UNMAP 14
%define SYS_FORK 15
%define SYS_SWAP_OUT 28

%macro map_page 0
    mov edi, ADDRESS
    mov esi, PAGE
    mov edx, 3
    mov eax, SYS_MAP_ANON
    int 0x80
    cmp rax, ADDRESS
    jne fail
%endmacro

%macro swap_out 1
    mov edi, %1
    mov eax, SYS_SWAP_OUT
    int 0x80
%endmacro

section .text
_start:
    mov r15d, 173
    map_page

    ; A reserved page without a physical frame cannot own a slot.
    swap_out ADDRESS
    cmp rax, -14
    jne fail
    swap_out ADDRESS + 1
    cmp rax, -22
    jne fail

    mov r15d, 174
    mov edi, ADDRESS
    mov ecx, PAGE / 8
    mov rax, 0x5566778899aabbcc
    rep stosq
    swap_out ADDRESS
    test rax, rax
    jne fail

    mov r15d, 175
    mov eax, SYS_FORK
    int 0x80
    cmp rax, -16
    jne fail

    mov r15d, 176
    mov edi, ADDRESS
    mov esi, PAGE
    mov eax, SYS_UNMAP
    int 0x80
    test rax, rax
    jne fail
    map_page
    mov edi, ADDRESS
    mov ecx, PAGE / 8
    xor eax, eax
    repe scasq
    jne fail

    mov r15d, 177
    mov eax, SYS_FORK
    int 0x80
    test rax, rax
    jz child
    cmp rax, 2
    jne fail
    mov rdi, rax
    mov eax, SYS_WAIT
    int 0x80
    cmp rax, 23
    jne fail

    ; Leave the newly acquired slot live when this address space exits.
    mov r15d, 178
    mov byte [abs ADDRESS], 0x6d
    swap_out ADDRESS
    test rax, rax
    jne fail
    xor r15d, r15d
    jmp fail

child:
    cmp byte [abs ADDRESS], 0
    jne fail
    mov r15d, 23
fail:
    mov edi, r15d
    mov eax, SYS_EXIT
    int 0x80
    ud2
