bits 64
default rel
global _start

%define PAGE 4096
%define FILLER_BASE 0x50000000
%define FILLER_SPAN 0x200000
%define FILE_BASE 0x40010000
%define ANONYMOUS (FILE_BASE + 3 * PAGE)
%define A 0
%define B 1
%define C 2
%define X 3

%macro syscall 2-4 0, 0
    mov rdi, %2
    mov rsi, %3
    mov rdx, %4
    mov eax, %1
    int 0x80
%endmacro

%macro expect 1
    cmp rax, %1
    jne fail
%endmacro

%macro open_file 1
    lea rdi, [%1]
    mov esi, %1_length
    mov eax, 4
    int 0x80
    test rax, rax
    js fail
%endmacro

%macro phase 2
    mov r15d, %1
    syscall 0, %2
%endmacro

%macro read_file 1
    mov ebx, %1
    call make_room
    call verify_file
%endmacro

%macro check_anonymous 1
    mov edi, ANONYMOUS
    mov al, %1
    mov ecx, PAGE
    repe scasb
    jne fail
%endmacro

%macro fill_anonymous 1
    mov edi, ANONYMOUS
    mov al, %1
    mov ecx, PAGE
    rep stosb
%endmacro

section .text
_start:
    cld
    mov r15d, 185
    open_file config_path
    mov rbp, rax
    sub rsp, 16
    syscall 5, rbp, rsp, 2
    expect 2
    movzx r12d, byte [rsp]        ; Data-frame budget.
    movzx r13d, byte [rsp + 1]    ; 0 selects explicit reclaim, 1 automatic.
    add rsp, 16
    syscall 6, rbp
    expect 0
    cmp r13d, 1
    ja fail
    cmp r12d, 1
    je .configure
    cmp r12d, 2
    je .configure
    cmp r12d, 4
    jne fail
.configure:
    test r13d, r13d
    jz .reserve
    syscall 30, 0
    expect 0

.reserve:
    mov r15d, 186
    ; The RX fixture, stack and root tables consume seven frames. Four
    ; filler page tables leave 213 available data frames in the 3 MiB guest.
    ; The shared fillers cannot be selected as private swap candidates.
    mov ebx, FILLER_BASE
    mov r14d, 64
    call fill_shared_region
    add ebx, FILLER_SPAN
    call fill_shared_region
    add ebx, FILLER_SPAN
    call fill_shared_region
    add ebx, FILLER_SPAN
    mov r14d, 21
    sub r14d, r12d
    call fill_shared_region

    ; All four workload pages use the page table already holding this code.
    syscall 13, ANONYMOUS, PAGE, 3
    expect ANONYMOUS
    open_file data_path
    mov rbp, rax
    mov r10, rbp
    xor r8d, r8d
    mov r9d, 1
    syscall 22, FILE_BASE, 3 * PAGE, 1
    expect FILE_BASE
    xor r14d, r14d               ; Resident-page bitset for the explicit run.

    phase 187, '1'
    read_file A
    phase 188, '2'
    mov ebx, X
    call make_room
    fill_anonymous 0x58
    check_anonymous 0x58
    phase 189, '3'
    read_file B
    phase 190, '4'
    read_file A
    phase 191, '5'
    mov ebx, X
    call make_room
    check_anonymous 0x58
    fill_anonymous 0x78
    check_anonymous 0x78
    phase 192, '6'
    read_file C

    phase 193, '7'
    read_file A
    phase 194, '8'
    mov ebx, X
    call make_room
    check_anonymous 0x78
    phase 195, '9'
    read_file B
    syscall 26, FILE_BASE, 3 * PAGE, 3
    expect -13                   ; Shared archive mappings reject write permission.
    syscall 6, rbp
    expect 0
    syscall 14, ANONYMOUS, PAGE
    expect 0
    syscall 14, FILE_BASE, 3 * PAGE
    expect 0
    syscall 1, 0
    ud2

fail:
    syscall 1, r15
    ud2

fill_shared_region:
    mov rsi, r14
    shl rsi, 12
    mov rdi, rbx
    mov edx, 3
    mov eax, 16
    int 0x80
    expect rbx
    mov edi, ebx
    mov ecx, r14d
.touch:
    mov byte [rdi], 0x47
    add edi, PAGE
    loop .touch
    ret

make_room:
    test r13d, r13d
    jnz .done
    bt r14d, ebx
    jc .done
    ; The kernel's fixed policy prefers the lowest-offset clean page, then X.
    mov eax, r14d
    xor ecx, ecx
.count:
    test eax, eax
    jz .counted
    lea edx, [rax - 1]
    and eax, edx
    inc ecx
    jmp .count
.counted:
    cmp ecx, r12d
    jb .commit
    bsf ecx, r14d
    btr r14d, ecx
    cmp ecx, X
    je .swap
    mov edi, ecx
    shl edi, 12
    add edi, FILE_BASE
    mov eax, 27
    int 0x80
    expect 1
    jmp .commit
.swap:
    syscall 28, ANONYMOUS
    expect 0
.commit:
    bts r14d, ebx
.done:
    ret

verify_file:
    mov r11d, ebx
    shl r11d, 12
    add r11d, FILE_BASE
    ; The first instruction in this loop faults if the file page was reclaimed.
    imul edx, ebx, 29
    add edx, 5
    xor ecx, ecx
.check:
    mov eax, ecx
    shr eax, 8
    lea esi, [rcx + rcx * 2]
    add eax, esi
    add eax, edx
    cmp [r11 + rcx], al
    jne fail
    inc ecx
    cmp ecx, PAGE
    jb .check
    syscall 5, rbp, r11, 1         ; Kernel copyout into the resident page must fail too.
    expect -14
    ret

config_path: db "/etc/pressure-config"
config_path_length equ $ - config_path
data_path: db "/etc/pressure-pages"
data_path_length equ $ - data_path
