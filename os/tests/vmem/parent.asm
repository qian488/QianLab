bits 64
default rel

global _start

%define BASE 0x601ff000
%define LENGTH 0x8000
%define PAGE_SIZE 0x1000
%define FIRST (BASE + 8)
%define SECOND (BASE + PAGE_SIZE + 16)
%define PARENT_FIRST 0x11335577
%define PARENT_SECOND 0x22446655

%macro map_at 3
    mov edi, %1
    mov esi, %2
    mov edx, %3
    mov eax, 13
    int 0x80
%endmacro

%macro unmap_at 2
    mov edi, %1
    mov esi, %2
    mov eax, 14
    int 0x80
%endmacro

%macro spawn_and_wait 4
    lea rdi, [%1]
    mov esi, %2
    mov eax, 7
    int 0x80
    cmp rax, %3
    jne fail
    mov rdi, rax
    mov eax, 8
    int 0x80
    cmp rax, %4
    jne fail
%endmacro

%macro read_byte 0
    mov rdi, r12
    mov esi, FIRST
    mov edx, 1
    mov eax, 5
    int 0x80
%endmacro

section .text
_start:
    mov r15d, 120
    map_at BASE, 0, 3
    cmp rax, -22
    jne fail
    map_at BASE, PAGE_SIZE + 1, 3
    cmp rax, -22
    jne fail
    map_at BASE, PAGE_SIZE, 5
    cmp rax, -22
    jne fail
    map_at BASE + 1, PAGE_SIZE, 3
    cmp rax, -22
    jne fail

    mov r15d, 121
    map_at 0x40005000, PAGE_SIZE, 3
    cmp rax, -17                ; EEXIST for a page belonging to the ELF.
    jne fail
    map_at BASE, LENGTH, 3
    cmp rax, BASE
    jne fail
    map_at BASE + PAGE_SIZE, PAGE_SIZE, 3
    cmp rax, -17                ; EEXIST for a reserved but untouched page.
    jne fail
    unmap_at BASE, PAGE_SIZE
    cmp rax, -22                ; Partial unmaps are rejected.
    jne fail

    mov r15d, 122
    lea rdi, [file_path]
    mov esi, file_length
    mov eax, 4
    int 0x80
    test rax, rax
    js fail
    mov r12, rax
    read_byte
    cmp rax, -14                ; Kernel copies require a present destination.
    jne fail

    mov r15d, 123
    mov edx, FIRST
    cmp qword [rdx], 0         ; First user read commits only this zero page.
    jne fail
    read_byte
    cmp rax, 1
    jne fail
    mov edx, FIRST
    cmp qword [rdx], 'A'
    jne fail
    read_byte
    test rax, rax              ; The successful read advances the offset to EOF.
    jne fail
    mov rdi, r12
    mov eax, 6
    int 0x80
    test rax, rax
    jne fail

    mov r15d, 124
    mov edx, FIRST
    mov qword [rdx], PARENT_FIRST
    mov edx, SECOND
    mov qword [rdx], PARENT_SECOND
    cmp qword [rdx], PARENT_SECOND
    jne fail
    mov edx, FIRST
    cmp qword [rdx], PARENT_FIRST
    jne fail

    mov r15d, 125
    spawn_and_wait child_path, child_length, 2, 21
    mov edx, FIRST
    cmp qword [rdx], PARENT_FIRST
    jne fail
    mov edx, SECOND
    cmp qword [rdx], PARENT_SECOND
    jne fail

    mov r15d, 126
    unmap_at BASE, LENGTH
    test rax, rax
    jne fail
    map_at BASE, LENGTH, 3
    cmp rax, BASE
    jne fail
    mov edx, FIRST
    cmp qword [rdx], 0
    jne fail
    mov edx, SECOND
    cmp qword [rdx], 0
    jne fail
    unmap_at BASE, LENGTH
    test rax, rax
    jne fail

    mov r15d, 127
    spawn_and_wait readonly_path, readonly_length, 3, -5
    mov r15d, 128
    spawn_and_wait unmapped_path, unmapped_length, 4, -5
    mov r15d, 129
    spawn_and_wait noexec_path, noexec_length, 5, -5
    mov r15d, 137
    spawn_and_wait noexec_present_path, noexec_present_length, 6, -5

    mov r15d, 130
    mov edi, 4096
    mov eax, 2
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    jmp exit
fail:
    mov edi, r15d
exit:
    mov eax, 1
    int 0x80
    ud2

file_path: db "/etc/message"
file_length equ $ - file_path
child_path: db "/bin/child"
child_length equ $ - child_path
readonly_path: db "/bin/readonly"
readonly_length equ $ - readonly_path
unmapped_path: db "/bin/unmapped"
unmapped_length equ $ - unmapped_path
noexec_path: db "/bin/noexec"
noexec_length equ $ - noexec_path
noexec_present_path: db "/bin/noexec-present"
noexec_present_length equ $ - noexec_present_path

section .data
    db 0
