.section .bss
.p2align 3
.Lreturn_stack:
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

.global qian_user_interrupt
qian_user_interrupt:
    cld
    push rdi
    push rsi
    push rdx
    push rcx
    push r8
    push r9
    push r10
    push r11
    push rbx
    mov rbx, rsp
    and rsp, -16
    sub rsp, 512
    fxsave64 [rsp]
    mov rsi, rdi
    mov rdi, rax
    mov rdx, [rbx + 80]         # Saved user CS after the saved RIP
    call qian_user_dispatch
    cmp rax, -4096              # Internal exit marker
    je .Luser_exit
    fxrstor64 [rsp]
    mov rsp, rbx
    pop rbx
    pop r11
    pop r10
    pop r9
    pop r8
    pop rcx
    pop rdx
    pop rsi
    pop rdi
    iretq

.Luser_exit:
    mov rax, [rbx + 64]         # Original exit status in user RDI
    jmp qian_resume_kernel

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
