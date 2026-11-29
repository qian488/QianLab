bits 64
default rel

global _start

%define SHARED 0x601ff000
%define SHARED_LENGTH 0x2000
%define PRIVATE 0x60400000
%define PAGE_SIZE 0x1000
%define SHARED_FIRST (SHARED + 8)
%define SHARED_SECOND (SHARED + 0x1010)
%define PRIVATE_WORD (PRIVATE + 8)
%define PARENT_FIRST 0x13572468
%define CHILD_FIRST 0x23670189
%define CHILD_SECOND 0x4a536d72
%define PARENT_PRIVATE 0x63528170
%define CHILD_PRIVATE 0x52317608
%define REPLACED_SENTINEL 0x77992011

%macro map_region 4
    mov edi, %2
    mov esi, %3
    mov edx, %4
    mov eax, %1
    int 0x80
%endmacro

%macro unmap_shared 0
    mov edi, SHARED
    mov esi, SHARED_LENGTH
    mov eax, 14
    int 0x80
    test rax, rax
    jne fail
%endmacro

%macro wait_child 2
    mov edi, %1
    mov eax, 8
    int 0x80
    cmp rax, %2
    jne fail
%endmacro

section .text
_start:
    mov r15d, 160
    map_region 16, SHARED + 1, PAGE_SIZE, 3
    cmp rax, -22
    jne fail
    map_region 16, SHARED, SHARED_LENGTH, 3
    cmp rax, SHARED
    jne fail
    map_region 13, SHARED + PAGE_SIZE, PAGE_SIZE, 3
    cmp rax, -17                ; A private mapping cannot overlap an untouched shared page.
    jne fail
    map_region 13, PRIVATE, PAGE_SIZE, 3
    cmp rax, PRIVATE
    jne fail

    mov edx, SHARED_FIRST
    mov qword [rdx], PARENT_FIRST
    mov edx, PRIVATE_WORD
    mov qword [rdx], PARENT_PRIVATE

    mov r15d, 161
    mov eax, 15                 ; fork
    int 0x80
    test rax, rax
    jz first_child
    cmp rax, 2
    jne fail
    wait_child 2, 23

    mov r15d, 162
    mov edx, SHARED_FIRST
    cmp qword [rdx], CHILD_FIRST
    jne fail
    mov edx, SHARED_SECOND
    cmp qword [rdx], CHILD_SECOND
    jne fail
    mov edx, PRIVATE_WORD
    cmp qword [rdx], PARENT_PRIVATE
    jne fail

    mov r15d, 163
    unmap_shared
    map_region 16, SHARED, SHARED_LENGTH, 3
    cmp rax, SHARED
    jne fail
    mov edx, SHARED_FIRST
    cmp qword [rdx], 0
    jne fail
    mov qword [rdx], REPLACED_SENTINEL

    mov r15d, 164
    mov eax, 15                 ; fork
    int 0x80
    test rax, rax
    jz second_child
    cmp rax, 3
    jne fail
    wait_child 3, 29
    mov edx, SHARED_FIRST
    cmp qword [rdx], REPLACED_SENTINEL
    jne fail

    mov r15d, 165
    mov edi, 1617
    mov eax, 2
    int 0x80
    test rax, rax
    jne fail
    xor edi, edi
    jmp exit

first_child:
    mov r15d, 166
    mov edx, SHARED_FIRST
    cmp qword [rdx], PARENT_FIRST
    jne fail
    mov edx, PRIVATE_WORD
    cmp qword [rdx], PARENT_PRIVATE
    jne fail
    mov eax, 3                  ; Wait for the host to observe the blocked parent.
    int 0x80
    cmp rax, 0x1e
    jne fail

    mov r15d, 167
    mov edx, SHARED_FIRST
    mov qword [rdx], CHILD_FIRST
    mov edx, SHARED_SECOND
    mov qword [rdx], CHILD_SECOND
    mov edx, PRIVATE_WORD
    mov qword [rdx], CHILD_PRIVATE
    cmp qword [rdx], CHILD_PRIVATE
    jne fail
    mov edx, SHARED_SECOND
    cmp qword [rdx], CHILD_SECOND
    jne fail
    unmap_shared
    mov edi, 23
    jmp exit

second_child:
    mov r15d, 171
    lea rdi, [missing_path]
    mov esi, missing_length
    xor edx, edx
    xor r10d, r10d
    mov eax, 12                 ; exec must preserve the old mapping on ENOENT.
    int 0x80
    cmp rax, -2
    jne fail
    mov edx, SHARED_FIRST
    cmp qword [rdx], REPLACED_SENTINEL
    jne fail

    mov r15d, 168
    lea rdi, [replacement_path]
    mov esi, replacement_length
    xor edx, edx
    xor r10d, r10d
    mov eax, 12                 ; exec
    int 0x80
fail:
    mov edi, r15d
exit:
    mov eax, 1
    int 0x80
    ud2

replacement_path: db "/bin/replacement"
replacement_length equ $ - replacement_path
missing_path: db "/bin/missing"
missing_length equ $ - missing_path

section .data
    db 0
