bits 64
default rel

global _start

%define PAGE_SIZE 4096
%define DIRECTORY_SPAN 0x200000
%define FIRST_REGION 0x50000000
%define LAST_REGION (FIRST_REGION + 3 * DIRECTORY_SPAN)

section .text
_start:
    ; Use distinct page tables to make fork exhaust frames partway through cloning.
    mov r12d, FIRST_REGION
    mov r13d, 4
next_region:
    mov r14d, 64
    cmp r13d, 1
    jne reserve
    mov r14d, 16
reserve:
    mov edi, r12d
    mov esi, r14d
    shl esi, 12
    mov edx, 3                  ; PROT_READ | PROT_WRITE
    mov eax, 13                 ; map_anon
    int 0x80
    cmp rax, r12
    jne fail
    mov rbx, r12
first_touch:
    mov byte [rbx], 47
    add rbx, PAGE_SIZE
    dec r14d
    jnz first_touch
    add r12d, DIRECTORY_SPAN
    dec r13d
    jnz next_region

    mov eax, 15                 ; fork with five available physical frames
    int 0x80
    cmp rax, -12                ; ENOMEM
    jne fail
    mov eax, 15
    int 0x80
    cmp rax, -12
    jne fail

    ; The host also checks the serial trace for an absence of COW faults here.
    mov eax, FIRST_REGION
    mov byte [rax], 85
    cmp byte [rax], 85
    jne fail

    mov eax, 14                 ; unmap
    mov edi, LAST_REGION
    mov esi, 16 * PAGE_SIZE
    int 0x80
    test rax, rax
    jne fail
    mov eax, 15                 ; fork with sufficient frames
    int 0x80
    test rax, rax
    js fail
    jz child
    mov rdi, rax
    mov eax, 8                  ; wait
    int 0x80
    cmp rax, 77
    jne fail
    mov eax, 2                  ; publish result
    mov edi, 5177
    int 0x80
    mov eax, 1                  ; exit
    xor edi, edi
    int 0x80
child:
    mov eax, 1
    mov edi, 77
    int 0x80
fail:
    mov eax, 1
    mov edi, 98
    int 0x80
    ud2
