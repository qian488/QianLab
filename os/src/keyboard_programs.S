.section .rodata

.global qian_keyboard_reader_start
.global qian_keyboard_reader_end
qian_keyboard_reader_start:
    mov edx, 0x40004000
    movzx ebx, byte ptr [rdx]   # The kernel supplies this reader's expected make code.
    or ebx, 0x41000000
    push rbx
    mov r14, rsp
    mov r12d, 0x5566a203
    movd xmm2, ebx
    movdqu xmm15, xmmword ptr [rip + .Lreader_vector]
    pxor xmm15, xmm2

    mov eax, 3                  # read_key
    int 0x80
    mov r10, rax
    cmp r12, 0x5566a203
    jne .Lreader_bad_register
    cmp rsp, r14
    jne .Lreader_bad_stack
    cmp qword ptr [rsp], rbx
    jne .Lreader_bad_stack
    add rsp, 8

    movd xmm2, ebx
    movdqu xmm1, xmmword ptr [rip + .Lreader_vector]
    pxor xmm1, xmm2
    pcmpeqb xmm15, xmm1
    pmovmskb ecx, xmm15
    cmp ecx, 0xffff
    jne .Lreader_bad_vector

    mov edx, 0x40004000
    movzx edi, byte ptr [rdx]
    mov eax, edi
    or eax, 0x41000000
    cmp rbx, rax
    jne .Lreader_bad_page
    cmp r10, rdi
    jne .Lreader_bad_key
    mov rdi, r10
    mov eax, 2                  # write_integer
    int 0x80
    test rax, rax
    jne .Lreader_bad_output
    xor edi, edi
    jmp .Lreader_exit

.Lreader_bad_register:
    mov edi, 51
    jmp .Lreader_exit
.Lreader_bad_stack:
    mov edi, 52
    jmp .Lreader_exit
.Lreader_bad_vector:
    mov edi, 53
    jmp .Lreader_exit
.Lreader_bad_page:
    mov edi, 54
    jmp .Lreader_exit
.Lreader_bad_key:
    mov edi, 55
    jmp .Lreader_exit
.Lreader_bad_output:
    mov edi, 56
.Lreader_exit:
    mov eax, 1                  # exit
    int 0x80
    ud2
.Lreader_vector:
    .quad 0x123456789abcdef0, 0xfedcba9876543210
qian_keyboard_reader_end:

.global qian_keyboard_worker_start
.global qian_keyboard_worker_end
qian_keyboard_worker_start:
    mov r12d, 0x1122b304
    pxor xmm15, xmm15
    mov ecx, 300000
    xor eax, eax
.Lworker_loop:
    add eax, 1
    dec ecx
    jne .Lworker_loop
    cmp eax, 300000
    jne .Lworker_bad_count
    mov edi, 77
    mov eax, 2                  # write_integer
    int 0x80
    test rax, rax
    jne .Lworker_bad_output
    xor edi, edi
    jmp .Lworker_exit
.Lworker_bad_count:
    mov edi, 61
    jmp .Lworker_exit
.Lworker_bad_output:
    mov edi, 62
.Lworker_exit:
    mov eax, 1                  # exit
    int 0x80
    ud2
qian_keyboard_worker_end:
