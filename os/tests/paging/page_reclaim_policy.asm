bits 64
default rel
global _start

%define PAGE 4096
%define FIRST_ANON 0x50000000
%define REGION_SPAN 0x200000
%define FILE_BASE 0x60000000

%macro open_file 1
    lea rdi, [%1]
    mov esi, %1_length
    mov eax, 4
    int 0x80
    test rax, rax
    js fail
    mov r12, rax
%endmacro

%macro close_file 0
    mov rdi, r12
    mov eax, 6
    int 0x80
    test rax, rax
    jne fail
%endmacro

section .text
_start:
    mov r15d, 168
    open_file config_path
    ; Reuse the resident initial stack, keeping the executable RX-only.
    sub rsp, 16
    mov rdi, r12
    mov rsi, rsp
    mov edx, 2
    mov eax, 5
    int 0x80
    cmp rax, 2
    jne fail
    movzx r13d, byte [rsp]
    movzx ebp, byte [rsp + 1]
    add rsp, 16
    close_file
    cmp r13d, 2
    ja fail
    cmp ebp, 1
    je .configure
    cmp ebp, 2
    je .configure
    cmp ebp, 4
    jne fail
.configure:
    mov edi, r13d
    mov eax, 31
    int 0x80
    test rax, rax
    jne fail

    ; After the last reservation, one free frame funds the file page table
    ; and the remaining free frames are this run's file-data budget.
    mov r15d, 169
    mov r12d, FIRST_ANON
    mov r13d, 3
    mov r14d, 64
.reserve:
    call allocate_resident_range
    add r12d, REGION_SPAN
    dec r13d
    jnz .reserve
    mov r14d, 20
    sub r14d, ebp
    call allocate_resident_range

    mov r15d, 170
    open_file data_path
    mov edi, FILE_BASE
    mov esi, 6 * PAGE
    mov edx, 1
    mov r10, r12
    xor r8d, r8d
    mov r9d, 1
    mov eax, 22
    int 0x80
    cmp eax, FILE_BASE
    jne fail
    close_file

    mov r15d, 171
    lea r12, [access_order]
    lea r13, [access_end]
.access:
    movzx edx, byte [r12]
    mov edi, edx
    shl edi, 12
    add edi, FILE_BASE
    imul edx, 29
    add edx, 5
    xor ecx, ecx
.verify:
    mov eax, ecx
    shr eax, 8
    lea r8d, [rcx + rcx * 2]
    add eax, r8d
    add eax, edx
    cmp byte [rdi + rcx], al
    jne fail
    inc ecx
    cmp ecx, PAGE
    jb .verify
    inc r12
    cmp r12, r13
    jb .access

    mov r15d, 172
    mov edi, FILE_BASE
    mov esi, 6 * PAGE
    mov eax, 14
    int 0x80
    test rax, rax
    jne fail

    xor r15d, r15d
fail:
    mov edi, r15d
    mov eax, 1
    int 0x80
    ud2

allocate_resident_range:
    mov edi, r12d
    mov esi, r14d
    shl esi, 12
    mov edx, 3
    mov eax, 13
    int 0x80
    cmp eax, r12d
    jne fail
    mov ebx, r12d
    mov ecx, r14d
.touch:
    mov byte [rbx], 0x47
    add ebx, PAGE
    loop .touch
    ret

config_path: db "/etc/pressure-policy"
config_path_length equ $ - config_path
data_path: db "/etc/pressure-pages"
data_path_length equ $ - data_path
access_order: db 0, 1, 2, 3, 4, 1, 5, 1
access_end:
