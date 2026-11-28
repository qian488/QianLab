bits 64
default rel

global _start

section .text
    times 16 db 0xcc
_start:
%ifdef WRITE_RX
    lea rdx, [_start]
    mov byte [rdx], 0x90
%elifdef EXECUTE_RW
    lea rdx, [nx_target]
    jmp rdx
%else
    call check_image
%endif
    mov edi, 1
    mov eax, 1
    int 0x80
    ud2

    ; Exercise the executable mapping on a different page from the entry.
    times 4096 - ($ - $$) db 0xcc
check_image:
    cmp qword [initialized_value], 55
    jne .invalid
    cmp qword [zeroed_bytes], 0
    jne .invalid
    cmp qword [zeroed_bytes + 4088], 0
    jne .invalid
    mov qword [zeroed_bytes + 4088], 1
    mov rdi, [initialized_value]
    mov eax, 2
    int 0x80
    xor edi, edi
    mov eax, 1
    int 0x80
    ud2
.invalid:
    ret

section .data
nx_target:
    ud2
    times 4094 - ($ - $$) db 0x41
initialized_value:
    dq 55

section .bss
zeroed_bytes:
    resb 4096
