bits 64
default rel
global _start

%define PAGE 4096
%define SPAN 0x200000
%define FIRST 0x50000000
%define LAST 0x50600000
%define PRESSURE (LAST + 21 * PAGE)

%macro map_anon 2
    mov edi, %1
    mov esi, %2 * PAGE
    mov edx, 3
    mov eax, 13
    int 0x80
    cmp eax, %1
    jne fail
%endmacro

%macro unmap 2
    mov edi, %1
    mov esi, %2 * PAGE
    mov eax, 14
    int 0x80
    test rax, rax
    jne fail
%endmacro

section .text
_start:
    mov r15d, 161
%ifndef SWAP_DISABLED
    mov eax, 30
    int 0x80
    test rax, rax
    jne fail
%endif
    mov r12d, FIRST
    mov r13d, 3
.reserve:
    map_anon r12d, 64
    mov ebx, r12d
    mov ecx, 64
.touch:
    mov byte [rbx], 0x47
    add ebx, PAGE
    loop .touch
    add r12d, SPAN
    dec r13d
    jnz .reserve

    mov r15d, 162
    mov r14d, 19
    call fill_victim

    ; Look for a one-frame eviction on the 22nd page of the fourth range.
    mov r15d, 163
    call apply_pressure
    unmap LAST, 22
    mov r15d, 164
    call verify_victim

    ; Swap-in freed slot zero. Store a new payload in the second cycle.
    mov r15d, 165
    mov r14d, 73
    call fill_victim
    call apply_pressure
    unmap LAST, 22
    mov r15d, 166
    call verify_victim

    mov byte [abs FIRST + PAGE - 1], 0xa5
    cmp byte [abs FIRST + PAGE - 1], 0xa5
    jne fail

    mov r15d, 167
    mov r12d, FIRST
    mov r13d, 3
.release:
    unmap r12d, 64
    add r12d, SPAN
    dec r13d
    jnz .release

    xor r15d, r15d
fail:
    mov edi, r15d
    mov eax, 1
    int 0x80
    ud2

apply_pressure:
    map_anon LAST, 22
    mov ebx, LAST
    mov ecx, 21
.touch:
    mov byte [rbx], 0x91
    add ebx, PAGE
    loop .touch
    mov byte [abs PRESSURE], 0x6d
    cmp byte [abs PRESSURE], 0x6d
    jne fail
    ret

; Vary each 512-byte sector as well as the bytes within each sector.
fill_victim:
    mov edi, FIRST
    xor ecx, ecx
.next:
    mov eax, ecx
    shr eax, 9
    lea eax, [rax + rcx * 8]
    add eax, ecx
    add eax, r14d
    mov [rdi + rcx], al
    inc ecx
    cmp ecx, PAGE
    jb .next
    ret

verify_victim:
    mov edi, FIRST
    xor ecx, ecx
.next:
    mov eax, ecx
    shr eax, 9
    lea eax, [rax + rcx * 8]
    add eax, ecx
    add eax, r14d
    cmp [rdi + rcx], al
    jne fail
    inc ecx
    cmp ecx, PAGE
    jb .next
    ret
