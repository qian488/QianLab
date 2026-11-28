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
    push rcx
    push rdx
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push rbx
    mov rbx, rsp
    mov rdi, [rbx + 80]
    mov rsi, [rbx + 88]
    mov rdx, [rbx + 96]
    mov rcx, [rbx + 104]        # Saved CS determines the interrupted privilege level.
    xor r8d, r8d
    cmp rdi, 14
    jne .Laddress_saved
    mov r8, cr2                 # Capture the address before calling Rust.
.Laddress_saved:
    and rsp, -16
    sub rsp, 512
    fxsave64 [rsp]
    call qian_interrupt_dispatch
    test al, al
    jz .Lreturn_from_interrupt
    xor eax, eax
    jmp qian_resume_kernel
.Lreturn_from_interrupt:
    fxrstor64 [rsp]
    mov rsp, rbx
    pop rbx
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rdx
    pop rcx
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
