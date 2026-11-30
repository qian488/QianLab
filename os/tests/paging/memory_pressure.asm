bits 64
default rel

global _start

%define PAGE 4096
%define CLEAN 0x601ff000
%define KEEP 0x60201000
%define FIRST_REGION 0x50000000
%define REGION_SPAN 0x200000
%define PREALLOC 0x50040000
%define PRESSURE 0x50800000
%define PRESSURE2 0x52000000

%macro map_anon 2
    mov rdi, %1
    mov rsi, %2
    shl rsi, 12
    mov edx, 3
    mov eax, 13
    int 0x80
    cmp rax, %1
    jne fail
%endmacro

%macro map_file 2
    mov rdi, %1
    mov rsi, %2
    shl rsi, 12
    mov edx, 1
    mov r10, r12
    xor r8d, r8d
    mov r9d, 1
    mov eax, 22
    int 0x80
    cmp rax, %1
    jne fail
%endmacro

%macro unmap 2
    mov rdi, %1
    mov rsi, %2
    shl rsi, 12
    mov eax, 14
    int 0x80
    test rax, rax
    jne fail
%endmacro

%macro reclaim 1
    mov edi, %1
    mov eax, 27
    int 0x80
    cmp rax, 1
    jne fail
%endmacro

section .text
_start:
    ; Load one clean archive page before exhausting anonymous frames.
    lea rdi, [file_path]
    mov esi, file_path_length
    mov eax, 4
    int 0x80
    test rax, rax
    js fail
    mov r12, rax
    map_file CLEAN, 2
    mov edi, r12d
    mov eax, 6
    int 0x80
    test rax, rax
    jne fail
    cmp byte [abs CLEAN], 5
    jne fail
    cmp byte [abs CLEAN + PAGE], 97
    jne fail
    map_anon KEEP, 1
    mov byte [abs KEEP], 17

    ; Match the existing 3 MiB rollback geometry while leaving one fewer
    ; anonymous page. The existing first page table is reused for PREALLOC.
    mov r12d, FIRST_REGION
    mov r13d, 4
next_region:
    mov r14d, 64
    cmp r13d, 1
    jne reserve_region
    mov r14d, 14
reserve_region:
    map_anon r12, r14
    mov rbx, r12
touch_region:
    mov byte [rbx], 47
    add rbx, PAGE
    dec r14d
    jnz touch_region
    add r12d, REGION_SPAN
    dec r13d
    jnz next_region

    ; Consume one frame while the first page table is already present. The
    ; next mapping needs a new page table and its data frame together.
    map_anon PREALLOC, 1
    mov rbx, PREALLOC
    mov ecx, 1
touch_prealloc:
    mov byte [rbx], 91
    add rbx, PAGE
    dec ecx
    jnz touch_prealloc

    reclaim CLEAN
    reclaim CLEAN + PAGE

    map_anon PRESSURE, 1
    mov byte [abs PRESSURE], 123

    ; A second page table leaves no clean file page. The allocator must
    ; automatically swap a private anonymous page before retrying this fault.
    map_anon PRESSURE2, 1
    mov byte [abs PRESSURE2], 124
    cmp byte [abs PRESSURE2], 124
    jne fail

    ; Reclaim must have removed only the clean cache page. Its next access
    ; faults and reloads the original archive bytes.
    cmp byte [abs CLEAN], 5
    jne fail

    unmap CLEAN, 2
    unmap KEEP, 1
    unmap PREALLOC, 1
    unmap PRESSURE, 1
    unmap PRESSURE2, 1
    mov r12d, FIRST_REGION
    mov r13d, 4
unmap_region:
    mov r14d, 64
    cmp r13d, 1
    jne remove_region
    mov r14d, 14
remove_region:
    unmap r12, r14
    add r12d, REGION_SPAN
    dec r13d
    jnz unmap_region

    xor r15d, r15d
fail:
    mov edi, r15d
    mov eax, 1
    int 0x80
    ud2

file_path: db "/etc/cache-data"
file_path_length equ $ - file_path
