bits 64
default rel

global _start

%define PAGE 4096
%define BASE 0x601ff000
%define OTHER 0x70400000

%macro map_file 5
    mov edi, %1
    mov esi, %2
    mov edx, %3
    mov r10, r12
    mov r8d, %4
    mov r9d, %5
    mov eax, 22
    int 0x80
%endmacro

%macro unmap 2
    mov edi, %1
    mov esi, %2
    mov eax, 14
    int 0x80
    test rax, rax
    jne fail
%endmacro

%macro spawn_wait 3
    lea rdi, [%1]
    mov esi, %1_length
    mov eax, 7
    int 0x80
    cmp rax, %2
    jne fail
    mov rdi, rax
    mov eax, 8
    int 0x80
    cmp rax, %3
    jne fail
%endmacro

section .text
_start:
    mov r15d, 101
    lea rdi, [file_path]
    mov esi, file_path_length
    mov eax, 4
    int 0x80
    test rax, rax
    js fail
    mov r12, rax

%ifdef PARENT
    mov r15d, 102
    map_file BASE, PAGE, 3, 0, 1
    cmp rax, -13                ; A shared write would modify initramfs data.
    jne fail
    map_file BASE, PAGE, 1, 1, 0
    cmp rax, -22                ; Misaligned file offset.
    jne fail
    map_file BASE, PAGE, 5, 0, 0
    cmp rax, -22                ; Unsupported execute permission.
    jne fail
    map_file BASE, PAGE, 1, 0, 2
    cmp rax, -22                ; Unknown flags.
    jne fail
    map_file BASE, 2 * PAGE, 1, 0, 1
    cmp rax, BASE
    jne fail
    map_file BASE + PAGE, PAGE, 1, PAGE, 1
    cmp rax, -17                ; Overlap with a reserved and absent page.
    jne fail
    ; Mapping with an explicit file offset must leave the descriptor offset alone.
    mov rdi, r12
    lea rsi, [scratch]
    mov edx, 1
    mov eax, 5
    int 0x80
    cmp rax, 1
    jne fail
    cmp byte [scratch], 'A'
    jne fail
%elifdef EOF_PAGE
    map_file OTHER, PAGE, 1, 2 * PAGE, 0
    cmp rax, OTHER
    jne fail
%elifdef READONLY
    map_file OTHER, PAGE, 1, PAGE, 0
    cmp rax, OTHER
    jne fail
%else
    map_file OTHER, PAGE, 3, PAGE, 0
    cmp rax, OTHER
    jne fail
%endif

    mov r15d, 103
    mov rdi, r12
    mov eax, 6
    int 0x80
    test rax, rax
    jne fail

%ifdef PARENT
    mov r15d, 104
    map_file 0x71000000, PAGE, 1, 0, 1
    cmp rax, -9                 ; The closed descriptor cannot create a mapping.
    jne fail
    cmp byte [abs BASE], 'A'
    jne fail
    cmp dword [abs BASE + PAGE], 'WXYZ'
    jne fail
    cmp byte [abs BASE + PAGE + 4], 'T'
    jne fail
    cmp qword [abs BASE + PAGE + 5], 0
    jne fail
    cmp byte [abs BASE + 2 * PAGE - 1], 0
    jne fail

    mov r15d, 105
    spawn_wait private_path, 2, 21
    cmp dword [abs BASE + PAGE], 'WXYZ'
    jne fail
    cmp byte [abs BASE + PAGE + 5], 0
    jne fail

    mov r15d, 106
    spawn_wait readonly_path, 3, -5
    spawn_wait eof_path, 4, -5

    mov r15d, 107
    unmap BASE, 2 * PAGE
    mov edi, 4101
    mov eax, 2
    int 0x80
    xor edi, edi
    jmp exit
%elifdef EOF_PAGE
    mov al, [abs OTHER]         ; A complete page past EOF cannot be faulted in.
%else
    mov r15d, 108
    cmp dword [abs OTHER], 'WXYZ'
    jne fail
    mov byte [abs OTHER], 'p'   ; Writable private view takes a COW fault.
    mov byte [abs OTHER + 5], 'q'
    cmp dword [abs OTHER], 'pXYZ'
    jne fail
    cmp byte [abs OTHER + 5], 'q'
    jne fail
    unmap OTHER, PAGE
    mov edi, 21
    jmp exit
%endif
fail:
    mov edi, r15d
exit:
    mov eax, 1
    int 0x80
    ud2

file_path: db "/etc/mapped"
file_path_length equ $ - file_path
private_path: db "/bin/private"
private_path_length equ $ - private_path
readonly_path: db "/bin/readonly"
readonly_path_length equ $ - readonly_path
eof_path: db "/bin/eof"
eof_path_length equ $ - eof_path

section .data
scratch: db 0
