.section .text
.altmacro

.macro trap vector
.Linterrupt_\vector:
    .if (\vector != 8 && \vector != 10 && \vector != 11 && \vector != 12 && \vector != 13 && \vector != 14 && \vector != 17 && \vector != 21 && \vector != 29 && \vector != 30)
        push 0
    .endif
    push \vector
    jmp .Linterrupt_common
.endm

.set vector, 0
.rept 34
    trap %vector
    .set vector, vector + 1
.endr

.Linterrupt_common:
    cld
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15

    # Between the CPU frame, vector, error code, and registers are 176 bytes
    # below the hardware-aligned RSP. The FXSAVE area stays 16-byte aligned.
    sub rsp, 512
    mov rdi, rsp
    mov ecx, 64
    xor eax, eax
    rep stosq                   # Initialize bytes that FXSAVE leaves reserved.
    fxsave64 [rsp]

    mov rdi, [rsp + 632]        # Context.vector
    mov rsi, [rsp + 640]        # Context.error
    mov rdx, [rsp + 648]        # Context.rip
    mov rcx, [rsp + 656]        # Context.cs
    xor r8d, r8d
    cmp rdi, 14
    jne .Laddress_saved
    mov r8, cr2                 # Capture the address before calling Rust.
.Laddress_saved:
    mov r9, rsp                 # &Context
    call qian_interrupt_dispatch
    test al, al
    jz qian_restore_context
    xor eax, eax
    jmp qian_resume_kernel

.global qian_restore_context
qian_restore_context:
    fxrstor64 [rsp]
    add rsp, 512
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax
    add rsp, 16
    iretq

.section .rodata
.p2align 3
.global qian_interrupt_handlers
qian_interrupt_handlers:
.macro entry vector
    .quad .Linterrupt_\vector
.endm
.set vector, 0
.rept 34
    entry %vector
    .set vector, vector + 1
.endr
