.section .rodata

# The scheduler copies each entry and its RIP-relative constants to a user page.
.macro scheduler_task name, count, token, failure
.global qian_scheduler_\name\()_start
.global qian_scheduler_\name\()_end
qian_scheduler_\name\()_start:
    mov ebx, 0x11220000 + \token
    mov r12d, 0x22660000 + \token
    mov r15d, 0x33990000 + \token
    mov r8d, 0x44aa0000 + \token
    mov r11d, 0x55cc0000 + \token
    push 0x4a000000 + \token
    mov r14, rsp
    movdqu xmm0, xmmword ptr [rip + .Lvalues\@]
    movdqu xmm15, xmmword ptr [rip + .Lvalues\@ + 16]

    # Count in two registers so a missed restore can change the result.
    xor eax, eax
    mov ecx, \count
.Lbusy\@:
    add eax, 1
    dec ecx
    jne .Lbusy\@

    cmp eax, \count
    jne .Lbad_registers\@
    cmp rbx, 0x11220000 + \token
    jne .Lbad_registers\@
    cmp r12, 0x22660000 + \token
    jne .Lbad_registers\@
    cmp r15, 0x33990000 + \token
    jne .Lbad_registers\@
    cmp r8, 0x44aa0000 + \token
    jne .Lbad_registers\@
    cmp r11, 0x55cc0000 + \token
    jne .Lbad_registers\@
    cmp rsp, r14
    jne .Lbad_stack\@
    cmp qword ptr [rsp], 0x4a000000 + \token
    jne .Lbad_stack\@
    add rsp, 8

    movdqu xmm1, xmmword ptr [rip + .Lvalues\@]
    pcmpeqb xmm0, xmm1
    pmovmskb ecx, xmm0
    cmp ecx, 0xffff
    jne .Lbad_vector\@
    movdqu xmm1, xmmword ptr [rip + .Lvalues\@ + 16]
    pcmpeqb xmm15, xmm1
    pmovmskb ecx, xmm15
    cmp ecx, 0xffff
    jne .Lbad_vector\@

    mov edx, 0x40004000
    movzx edi, byte ptr [rdx]
    cmp edi, \token
    jne .Lbad_page\@
    mov eax, 2                  # write_integer
    int 0x80
    test rax, rax
    jne .Lbad_syscall\@
    xor edi, edi
    jmp .Lexit\@

.Lbad_registers\@:
    mov edi, \failure + 1
    jmp .Lexit\@
.Lbad_stack\@:
    mov edi, \failure + 2
    jmp .Lexit\@
.Lbad_vector\@:
    mov edi, \failure + 3
    jmp .Lexit\@
.Lbad_page\@:
    mov edi, \failure + 4
    jmp .Lexit\@
.Lbad_syscall\@:
    mov edi, \failure + 5
.Lexit\@:
    mov eax, 1                  # exit
    int 0x80
    ud2
.Lvalues\@:
    .quad 0x1020304050607000 + \token, 0x1122334455667700 + \token
    .quad 0x7abcdef012345600 + \token, 0x76543210fedcba00 + \token
qian_scheduler_\name\()_end:
.endm

# Each loop consumes three instructions and reaches no syscall before validation.
scheduler_task a, 8000000, 0x41, 20
scheduler_task b, 1800000, 0x42, 30
scheduler_task survivor, 2000000, 0x43, 40

.global qian_scheduler_fault_start
.global qian_scheduler_fault_end
qian_scheduler_fault_start:
    mov edx, 0x10000            # Strictly supervisor-only page.
    mov al, byte ptr [rdx]
    ud2
qian_scheduler_fault_end:
