bits 64
default rel
global _start

%ifndef WRITE_FAILURE
    %define WRITE_FAILURE 0
%endif

%define PAGE 4096
%define SWAPPED 0x601ff000
%define RESIDENT 0x60200000

%macro map_anon 1
    mov edi, %1
    mov esi, PAGE
    mov edx, 3
    mov eax, 13
    int 0x80
    cmp rax, %1
    jne fail
%endmacro

%macro swap_out 1
    mov edi, %1
    mov eax, 28
    int 0x80
%endmacro

%macro unmap 1
    mov edi, %1
    mov esi, PAGE
    mov eax, 14
    int 0x80
    test rax, rax
    jne fail
%endmacro

section .text
_start:
    mov r15d, 140
    map_anon SWAPPED
    map_anon RESIDENT

    mov edi, SWAPPED
    mov edx, 19
    call fill
    mov edi, RESIDENT
    mov edx, 73
    call fill

    mov r15d, 141
%if WRITE_FAILURE
    swap_out SWAPPED
    cmp rax, -5
    jne fail
    mov edi, SWAPPED
    mov edx, 19
    call verify
%endif
    swap_out SWAPPED
    test rax, rax
    jne fail

    ; Read the resident control first. Its address must never appear among
    ; swap-in events. The following verification faults in the swapped page.
    mov r15d, 142
    mov edi, RESIDENT
    mov edx, 73
    call verify
    mov r15d, 143
    mov edi, SWAPPED
    mov edx, 19
    call verify

    mov r15d, 144
    mov byte [abs SWAPPED + PAGE - 1], 0x5a
    cmp byte [abs SWAPPED + PAGE - 1], 0x5a
    jne fail

    ; The previous read freed the slot. Swap out again and discard it by
    ; unmapping without touching the page. The host checks both slot events.
    mov r15d, 145
    swap_out SWAPPED
    test rax, rax
    jne fail
    unmap SWAPPED
    unmap RESIDENT

    xor r15d, r15d
fail:
    mov edi, r15d
    mov eax, 1
    int 0x80
    ud2

; Vary bytes within each sector and between sectors, so sector reordering
; is detectable instead of repeating the same 256-byte pattern.
fill:
    xor ecx, ecx
.next:
    mov eax, ecx
    shr eax, 8
    lea eax, [rax + rcx * 8]
    add eax, ecx
    add eax, edx
    mov [rdi + rcx], al
    inc ecx
    cmp ecx, PAGE
    jb .next
    ret

verify:
    xor ecx, ecx
.next:
    mov eax, ecx
    shr eax, 8
    lea eax, [rax + rcx * 8]
    add eax, ecx
    add eax, edx
    cmp [rdi + rcx], al
    jne fail
    inc ecx
    cmp ecx, PAGE
    jb .next
    ret
