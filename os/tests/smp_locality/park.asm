bits 64
default rel
global _start

section .text
_start:
    mov eax, 15
    syscall
    test rax, rax
    jz child
    cmp eax, 2
    jne fail
    mov edi, eax
    mov eax, 8
    syscall
    cmp eax, 41
    jne fail
    xor edi, edi
    jmp exit

child:
    mov edi, 41
    jmp exit

fail:
    mov edi, 91

exit:
    mov eax, 1
    syscall
    ud2
