bits 64
default rel

global _start

%define STACK_BASE 0x7ffff000
%define STACK_END  0x80000000

%macro check_stack_pointer 2
    lea rdx, [rsp + 48]
    cmp %1, rdx
    jb fail
    mov edx, STACK_END - %2
    cmp %1, rdx
    ja fail
%endmacro

%macro read_file 0
    xor edi, edi
    lea rsi, [file_byte]
    mov edx, 1
    mov eax, 5
    int 0x80
%endmacro

section .text
_start:
    ; Preserve the initial values until we have checked every GPR except RSP.
    push rax
    mov rax, [rsp]
    or rax, rbx
    or rax, rcx
    or rax, rdx
    or rax, rdi
    or rax, rsi
    or rax, rbp
    or rax, r8
    or rax, r9
    or rax, r10
    or rax, r11
    or rax, r12
    or rax, r13
    or rax, r14
    or rax, r15
    add rsp, 8
    mov r15d, 106
    test rax, rax
    jne fail
    pxor xmm0, xmm0
    pcmpeqb xmm15, xmm0
    pmovmskb eax, xmm15
    cmp eax, 0xffff
    jne fail
    cmp dword [private_value], 0
    jne fail

    mov r15d, 107
    test spl, 15
    jne fail
    mov eax, STACK_BASE + 8      ; Account for the initial push above.
    cmp rsp, rax
    jb fail
    mov eax, STACK_END - 48
    cmp rsp, rax
    ja fail
    cmp qword [rsp], 3
    jne fail
    cmp qword [rsp + 32], 0     ; argv terminator
    jne fail
    cmp qword [rsp + 40], 0     ; empty envp terminator
    jne fail

    mov r15d, 108
    mov rax, [rsp + 8]
    check_stack_pointer rax, 6
    cmp dword [rax], 0x73726966  ; "firs"
    jne fail
    cmp word [rax + 4], 't'      ; "t" and NUL
    jne fail
    mov rax, [rsp + 16]
    check_stack_pointer rax, 1
    cmp byte [rax], 0
    jne fail
    mov rax, [rsp + 24]
    check_stack_pointer rax, 5
    cmp dword [rax], 0x6c696174  ; "tail"
    jne fail
    cmp byte [rax + 4], 0
    jne fail

    mov r15d, 109
    read_file
    cmp rax, 1
    jne fail
    cmp byte [file_byte], 'C'
    jne fail
    read_file
    test rax, rax
    jne fail
    cmp byte [file_byte], 'C'
    jne fail

    mov r15d, 110
    mov edi, 1
    lea rsi, [file_byte]
    mov edx, 1
    mov eax, 10                 ; Write through the FD inherited by the launcher.
    int 0x80
    cmp rax, 1
    jne fail
    mov edi, 37
    jmp exit
fail:
    mov edi, r15d
exit:
    mov eax, 1
    int 0x80
    ud2

section .data
    db 0

section .bss align=4096
private_value: resd 1
file_byte: resb 1
%ifdef LARGE
    resb 230 * 4096
%endif
