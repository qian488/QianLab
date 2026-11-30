bits 64
default rel
global _start

%ifndef BUDGET
    %define BUDGET 2
%endif

%define PAGE 4096
%define CLEAN_A 0x601ff000
%define CLEAN_B (CLEAN_A + PAGE)
%define PRIVATE_A 0x61000000

%macro reserve 5
    mov edi, %1
    mov esi, %2
    mov edx, %3
    mov r10, r12
    mov r8d, %4
    mov r9d, %5
    mov eax, 22
    int 0x80
    cmp rax, %1
    jne fail
%endmacro

%macro check_data 3
    mov edi, %1
    mov edx, %2
    mov esi, %3
    call verify_page
%endmacro

%macro reclaim 2
    mov edi, %1
    mov eax, 27
    int 0x80
    cmp rax, %2
    jne fail
%endmacro

section .text
_start:
    mov r15d, 150
    lea rdi, [file_path]
    mov esi, file_path_length
    mov eax, 4
    int 0x80
    test rax, rax
    js fail
    mov r12, rax

    reserve CLEAN_A, 2 * PAGE, 1, 0, 1
    reserve PRIVATE_A, PAGE, 3, 0, 0
    mov rdi, r12
    mov eax, 6
    int 0x80
    test rax, rax
    jne fail

    ; Fork after populating A. The parent and child now both map its clean frame.
    check_data CLEAN_A, 5, 0
    lea rdi, [pipe_fds]
    mov eax, 9
    int 0x80
    test rax, rax
    jne fail
    mov eax, 15
    int 0x80
    cmp rax, 0
    je child
    cmp rax, 2
    jne fail
    mov r14, rax

    mov r15d, 151
    check_data PRIVATE_A, 5, 0
    mov byte [abs PRIVATE_A], 0xa6
    mov byte [abs PRIVATE_A + PAGE - 1], 0xb7
    check_data PRIVATE_A, 5, 1

    ; Access sequence A -> B -> A. With a one-page clean cache budget,
    ; evict the previous page before touching the next one.
    mov r15d, 152
%if BUDGET = 1
    reclaim CLEAN_A, 1
    reclaim CLEAN_A, 0
%endif
    check_data CLEAN_B, 97, 0
%if BUDGET = 1
    reclaim CLEAN_B, 1
%endif
    check_data CLEAN_A, 5, 0
    check_data PRIVATE_A, 5, 1

    mov r15d, 153
    mov edi, [pipe_fds + 4]
    lea rsi, [signal]
    mov edx, 1
    mov eax, 10
    int 0x80
    cmp rax, 1
    jne fail
    mov rdi, r14
    mov eax, 8
    int 0x80
    test rax, rax
    jne fail
    jmp success

child:
    mov r15d, 154
    mov edi, [pipe_fds]
    lea rsi, [signal]
    mov edx, 1
    mov eax, 5
    int 0x80
    cmp rax, 1
    jne fail
    check_data CLEAN_A, 5, 0
    check_data PRIVATE_A, 5, 0

success:
    xor r15d, r15d
fail:
    mov edi, r15d
    mov eax, 1
    int 0x80
    ud2

; AL = offset * 3 + floor(offset / 256) + seed, except for the two private bytes.
verify_page:
    xor ecx, ecx
.next:
    mov eax, ecx
    shr eax, 8
    lea r8d, [rcx + rcx * 2]
    add eax, r8d
    add eax, edx
    test esi, esi
    jz .compare
    cmp ecx, 0
    jne .tail
    mov al, 0xa6
.tail:
    cmp ecx, PAGE - 1
    jne .compare
    mov al, 0xb7
.compare:
    cmp [rdi + rcx], al
    jne fail
    inc ecx
    cmp ecx, PAGE
    jb .next
    ret

file_path: db "/etc/cache-data"
file_path_length equ $ - file_path

section .data
pipe_fds: dq 0
signal: db 'R'
