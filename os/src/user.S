.section .bss
.p2align 3
.Lreturn_stack:
    .quad 0
.Lsyscall_rsp:
    .quad 0

.section .text
.equ .Lcontext_size, 688

.global qian_enter_task
qian_enter_task:
    pushfq
    cli
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    sub rsp, 528
    fxsave64 [rsp]
    mov [rsp + 512], rdx        # Kernel page-table root
    mov [rip + .Lreturn_stack], rsp

    # Restore through the kernel stack so the saved Context stays a Rust object.
    mov rax, rsi                # User page-table root
    sub rsp, .Lcontext_size
    mov rsi, rdi
    mov rdi, rsp
    mov ecx, .Lcontext_size / 8
    cld
    rep movsq
    mov cr3, rax
    jmp qian_restore_context

.global qian_resume_kernel
qian_resume_kernel:
    mov rsp, [rip + .Lreturn_stack]
    mov qword ptr [rip + .Lreturn_stack], 0
    mov rdx, [rsp + 512]
    mov cr3, rdx
    fxrstor64 [rsp]
    add rsp, 528
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    popfq
    ret

.global qian_user_syscall
qian_user_syscall:
    mov [rip + .Lsyscall_rsp], rsp # Only the BSP enters ring 3, with IF masked.
    mov rsp, [rip + QIAN_SYSCALL_STACK]
    push 0x1b                     # user SS
    push qword ptr [rip + .Lsyscall_rsp]
    push r11                      # user RFLAGS
    push 0x23                     # user CS
    push rcx                      # user RIP
    push 0                        # synthetic error code
    push 0x81                     # synthetic vector
    jmp qian_user_interrupt_common

.section .rodata
.global qian_user_program_start
.global qian_user_program_end
qian_user_program_start:
    mov eax, 99                 # An unrecognized system call returns -38.
    int 0x80
    cmp rax, -38
    jne .Lbad_result
    mov edx, 0x40004000
    movzx edi, byte ptr [rdx]
    push rdi
    pop rdi
    xor eax, eax                # write_byte
    int 0x80
    test rax, rax
    jne .Lbad_result
    mov edi, 7
    jmp .Lprogram_exit
.Lbad_result:
    mov edi, 1
.Lprogram_exit:
    mov eax, 1                  # exit
    int 0x80
    ud2
qian_user_program_end:

.global qian_user_fault_start
.global qian_user_fault_end
qian_user_fault_start:
    mov edx, 0x10000            # Present supervisor-only kernel code
    mov al, byte ptr [rdx]
    ud2
qian_user_fault_end:

.global qian_user_write_start
.global qian_user_write_end
qian_user_write_start:
    mov edx, 0x40004000
    mov byte ptr [rdx], 1
    ud2
qian_user_write_end:

.global qian_user_execute_start
.global qian_user_execute_end
qian_user_execute_start:
    mov edx, 0x40004000
    jmp rdx
qian_user_execute_end:

.global qian_user_invalid_opcode_start
.global qian_user_invalid_opcode_end
qian_user_invalid_opcode_start:
    ud2
qian_user_invalid_opcode_end:

.global qian_user_syscall_program_start
.global qian_user_syscall_program_end
qian_user_syscall_program_start:
    mov eax, 2
    mov edi, 55
    syscall
    test rax, rax
    jne .Lsyscall_bad
    xor edi, edi
    jmp .Lsyscall_exit
.Lsyscall_bad:
    mov edi, 1
.Lsyscall_exit:
    mov eax, 1
    int 0x80
    ud2
qian_user_syscall_program_end:
