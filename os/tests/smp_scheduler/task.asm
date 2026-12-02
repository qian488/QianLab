bits 64
default rel
global _start

%ifndef TASK_ID
    %error TASK_ID is required
%endif

%define CONTROL 0x60000000
%define PRIVATE_VALUE (0x5149414e00000100 + TASK_ID)
%define STACK_VALUE (0x4253500000000100 + TASK_ID)
%define VECTOR_VALUE (0x584d4d0000000100 + TASK_ID)
%define ROUNDS 12000000

%macro emit 1
    mov eax, 0
    mov edi, %1
    int 0x80
%endmacro

section .text
_start:
    mov eax, 25
    lea rdi, [private_data]
    int 0x80
    test rax, rax
    jne fail
    mov rax, PRIVATE_VALUE
    cmp [fs:0], rax
    jne fail

    emit 'A' + TASK_ID
    mov edi, CONTROL
    lock or dword [rdi + 4], 1 << TASK_ID
    cmp dword [rdi], 0
    je .arrived
.wait:
    cmp dword [rdi + 4], 3
    je .arrived
    pause
    jmp .wait
.arrived:
    emit 'C' + TASK_ID

    ; The loop performs no system calls. The kernel must preserve the state
    ; across local timer interruptions and dispatches on another core.
    mov rax, STACK_VALUE
    push rax
    mov r15, rsp
    mov r14, PRIVATE_VALUE
    mov r13, VECTOR_VALUE
    movq xmm15, r13
    fld1
    mov ecx, ROUNDS
    mov ebx, TASK_ID
    std
    stc
.compute:
    lea ebx, [ebx + 3]
    dec ecx
    jnz .compute
    pushfq
    pop rdx
    cld
    and edx, 0x601
    cmp edx, 0x601
    jne fail
    cmp rsp, r15
    jne fail
    pop rax
    mov rdx, STACK_VALUE
    cmp rax, rdx
    jne fail
    mov rax, PRIVATE_VALUE
    cmp r14, rax
    jne fail
    cmp [private_data], rax
    jne fail
    cmp [fs:0], rax
    jne fail
    mov rax, VECTOR_VALUE
    cmp rax, r13
    jne fail
    movq rdx, xmm15
    cmp rax, rdx
    jne fail
    sub rsp, 8
    fstp qword [rsp]
    pop rdx
    mov rax, 0x3ff0000000000000
    cmp rax, rdx
    jne fail
    cmp ebx, ROUNDS * 3 + TASK_ID
    jne fail

    mov eax, 2
    mov edi, ebx
    int 0x80
    xor edi, edi
    jmp exit
fail:
    mov edi, 91 + TASK_ID
exit:
    mov eax, 1
    int 0x80
    ud2

section .data
private_data: dq PRIVATE_VALUE
