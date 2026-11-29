bits 64
default rel

global _start

%define SYS_EXIT  1
%define SYS_PRINT 2
%define SYS_OPEN  4
%define SYS_READ  5
%define SYS_CLOSE 6

%define PAGE_SIZE 4096
%define FIRST_READ (PAGE_SIZE + 3)

%macro open_file 2
    lea rdi, [%1]
    mov esi, %2
    mov eax, SYS_OPEN
    int 0x80
%endmacro

%macro read_file 3
    mov rdi, %1
    lea rsi, [%2]
    mov edx, %3
    mov eax, SYS_READ
    int 0x80
%endmacro

%macro close_file 1
    mov rdi, %1
    mov eax, SYS_CLOSE
    int 0x80
%endmacro

section .text
_start:
    mov r15d, 10
    open_file missing_path, missing_length
    cmp rax, -2                 ; ENOENT
    jne fail
    mov r15d, 11
    xor edi, edi
    mov esi, message_length
    mov eax, SYS_OPEN
    int 0x80
    cmp rax, -14                ; EFAULT
    jne fail

    mov r15d, 23
    lea rsi, [message_path]
    lea rdi, [read_buffer + PAGE_SIZE - 1]
    mov ecx, message_length
    rep movsb
    open_file read_buffer + PAGE_SIZE - 1, message_length
    test rax, rax
    js fail
    close_file rax
    test rax, rax
    jne fail

    mov r15d, 24
    mov byte [read_buffer_end - 1], '/'
    open_file read_buffer_end - 1, message_length
    cmp rax, -14                ; The first pathname byte is mapped.
    jne fail

    mov r15d, 12
    open_file message_path, message_length
    test rax, rax
    js fail
    mov r12, rax
    open_file message_path, message_length
    test rax, rax
    js fail
    cmp rax, r12
    je fail
    mov r13, rax

    mov r15d, 20
    read_file r12, _start, 1
    cmp rax, -14                ; The executable source page is read-only.
    jne fail

    ; The final byte is writable, but a two-byte range crosses into an unmapped page.
    mov r15d, 13
    mov byte [read_buffer_end - 1], 0xaa
    read_file r12, read_buffer_end - 1, 2
    cmp rax, -14
    jne fail
    cmp byte [read_buffer_end - 1], 0xaa
    jne fail

    ; The first copy crosses the ELF data page boundary and reads past a file-page boundary.
    mov r15d, 14
    read_file r12, read_buffer + PAGE_SIZE - 2, FIRST_READ
    cmp rax, FIRST_READ
    jne fail
    lea rsi, [read_buffer + PAGE_SIZE - 2]
    mov ecx, PAGE_SIZE
    xor r14d, r14d
verify_body:
    movzx eax, byte [rsi]
    cmp eax, 0x31
    jne fail
    add r14d, eax
    inc rsi
    dec ecx
    jne verify_body
    cmp word [rsi], 0x5251
    jne fail
    cmp byte [rsi + 2], 0x53
    jne fail
    add r14d, 0x51 + 0x52 + 0x53

    mov r15d, 15
    mov byte [read_buffer + 4], 0xaa
    read_file r12, read_buffer, 16
    cmp rax, 4                  ; Four bytes remain in the file.
    jne fail
    mov ebx, [read_buffer]
    mov eax, ebx
    and eax, 0x00ffffff
    cmp eax, 0x00565554         ; The first three bytes are TUV in both fixtures.
    jne fail
    mov eax, ebx
    shr eax, 24
    sub eax, 'W'
    cmp eax, 1                  ; The comparison archive changes the last byte to X.
    ja fail
    cmp byte [read_buffer + 4], 0xaa
    jne fail
    lea rsi, [read_buffer]
    mov ecx, 4
sum_short_read:
    movzx eax, byte [rsi]
    add r14d, eax
    inc rsi
    dec ecx
    jne sum_short_read

    mov r15d, 16
    read_file r12, read_buffer, 16
    test rax, rax               ; EOF
    jne fail
    cmp dword [read_buffer], ebx
    jne fail

    mov r15d, 17
    close_file r12
    test rax, rax
    jne fail
    close_file r12
    cmp rax, -9                 ; EBADF
    jne fail
    read_file r12, read_buffer, 8
    cmp rax, -9
    jne fail

    ; The remaining descriptor still starts at offset zero.
    mov r15d, 18
    read_file r13, read_buffer, 8
    cmp rax, 8
    jne fail
    mov rax, 0x3131313131313131
    cmp qword [read_buffer], rax
    jne fail
    close_file r13
    test rax, rax
    jne fail

    mov r15d, 21
    mov ebx, 8
fill_descriptors:
    open_file message_path, message_length
    test rax, rax
    js fail
    push rax
    dec ebx
    jne fill_descriptors
    open_file message_path, message_length
    cmp rax, -24                ; EMFILE
    jne fail

    mov r15d, 22
    pop r12
    close_file r12
    test rax, rax
    jne fail
    open_file message_path, message_length
    cmp rax, r12                ; The only available descriptor is reused.
    jne fail
    push rax
    mov ebx, 8
close_descriptors:
    pop r12
    close_file r12
    test rax, rax
    jne fail
    dec ebx
    jne close_descriptors

    mov r15d, 19
    mov edi, r14d
    mov eax, SYS_PRINT
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    jmp exit

fail:
    mov edi, r15d
exit:
    mov eax, SYS_EXIT
    int 0x80
    ud2

message_path: db "/etc/message"
message_length equ $ - message_path
missing_path: db "/etc/missing"
missing_length equ $ - missing_path

section .data
    db 0                        ; Ensure the writable ELF segment has file-backed data.

section .bss align=4096
read_buffer:
    resb 3 * PAGE_SIZE
read_buffer_end:
