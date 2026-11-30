bits 64
default rel
global _start

%ifndef MODE
    %define MODE 0
%endif
%ifndef READER
    %define READER 0
%endif
%ifndef TIMEOUT
    %define TIMEOUT 0
%endif

%macro submit 4
    mov eax, %1
    mov edi, %2
    mov edx, %3
    mov r10d, %4
    lea rsi, [buffer]
    int 0x80
%endmacro

%macro check 2
    cmp rax, 512 * %2
    jne fail
    mov r14d, %1
    mov r13d, 512 * %2
    call verify_data
%endmacro

section .text
_start:
    mov r15d, 80
%if MODE = 0
    submit 23, 4, 8, 0
    check 4, 8
    submit 40, 4, 8, 0
    check 4, 8
    submit 41, 4, 8, 0
    check 4, 8
    cmp byte [buffer - 1], 0x5a
    jne fail
    cmp byte [buffer + 4096], 0x5a
    jne fail
    submit 40, 1, 1, 1
    check 1, 1
%elif READER = 1
    %if TIMEOUT
        mov byte [buffer], 0xc3
        submit 40, 1, 1, 3
        cmp rax, -5
        jne fail
        cmp byte [buffer], 0xc3
        jne fail
    %else
        submit 40, 1, 1, 2
        check 1, 1
    %endif
%elif READER = 2
    submit 40, 2, 1, 0
    check 2, 1
%elif READER = 3
    ; Print the sum of the integers 1 to 100. The host observes the resulting
    ; child-exit log before the parent releases the deferred disk completion.
    xor edi, edi
    mov ecx, 100
.compute:
    add edi, ecx
    loop .compute
    cmp edi, 5050
    jne fail
    mov r15d, 81
    mov eax, 2
    int 0x80
    test rax, rax
    jne fail
%else
    mov r15d, 82
    lea rdi, [first]
    mov esi, 10
    mov eax, 7
    int 0x80
    cmp rax, 2
    jne fail
    lea rdi, [second]
    mov esi, 11
    mov eax, 7
    int 0x80
    cmp rax, 3
    jne fail
    lea rdi, [worker]
    mov esi, 11
    mov eax, 7
    int 0x80
    cmp rax, 4
    jne fail

    mov edi, 4
    mov eax, 8
    int 0x80
    test rax, rax
    jne fail
    %if !TIMEOUT
        mov eax, 42
        int 0x80
        test rax, rax
        jne fail
    %endif
    mov edi, 2
    mov eax, 8
    int 0x80
    test rax, rax
    jne fail
    mov edi, 3
    mov eax, 8
    int 0x80
    test rax, rax
    jne fail
%endif
    xor r15d, r15d
fail:
    mov edi, r15d
    mov eax, 1
    int 0x80

verify_data:
    lea rsi, [buffer]
    xor ecx, ecx
.next:
    mov edi, ecx
    shr edi, 9
    and ecx, 511
    lea edx, [rcx + rcx * 2]
    add edx, edi
    add edx, r14d
    shl edi, 9
    add ecx, edi
    cmp byte [rsi + rcx], dl
    jne fail
    inc ecx
    cmp ecx, r13d
    jne .next
    ret

section .data
first: db '/bin/first', 0
second: db '/bin/second', 0
worker: db '/bin/worker', 0
before: db 0x5a
buffer: times 4096 db 0x5a
after: db 0x5a
