bits 64
default rel
global _start

%define COMPUTE 0
%define FUTEX 1
%define SWAP 2
%define SAME_ROOT 3

%define SYS_EXIT 1
%define SYS_OPEN 4
%define SYS_CLOSE 6
%define SYS_WAIT 8
%define SYS_MAP 13
%define SYS_FORK 15
%define SYS_MAP_SHARED 16
%define SYS_FUTEX_WAIT 17
%define SYS_FUTEX_WAKE 18
%define SYS_MAP_FILE 22
%define SYS_THREAD 24
%define SYS_SET_TLS 25
%define SYS_SWAP_OUT 28
%define SYS_BENCHMARK 63
%define EAGAIN -11

%define PAGE 4096
%define CONTROL 0x60200000
%define TARGET 0x40010000
%define CLEAN 0x40011000
%define KEEP_FREE 3
%define CONTROL_READY 0
%define CONTROL_START 64
%define CONTROL_RESULT 128
%define ROUND_READY 192
%define ROUND_SIGNAL 256
%define ROUND_PAYLOAD 320

%if WORKLOAD = SWAP
    %define CONTROL_LENGTH (KEEP_FREE + 2) * PAGE
%else
    %define CONTROL_LENGTH PAGE
%endif

%define WORKER 2
%define WORKER_STATUS 73
%define SWAP_COMPUTE 262144
%define SAME_ROOT_COMPUTE 32768

%macro qcall 1-4 0, 0, 0
    mov rdi, %2
    mov rsi, %3
    mov rdx, %4
    mov eax, %1
    syscall
%endmacro

%macro expect 1
    cmp rax, %1
    jne fail
%endmacro

%macro futex 3
    lea rdi, [r14 + %2]
    mov esi, %3
    mov eax, %1
    syscall
%endmacro

%macro signal 1
    futex SYS_FUTEX_WAKE, %1, 1
    cmp rax, 1
    ja fail
%endmacro

%macro wait_until 2
%%retry:
    mov esi, [r14 + %1]
    cmp esi, %2
    je %%ready
    futex SYS_FUTEX_WAIT, %1, esi
    test rax, rax
    jz %%retry
    cmp rax, EAGAIN
    je %%retry
    jmp fail
%%ready:
%endmacro

%macro advance_checksum 1
    mov ecx, %1
%%loop:
    imul ebx, ebx, 1664525
    add ebx, 1013904223
    dec ecx
    jnz %%loop
%endmacro

section .text
_start:
    mov r15d, 150
    mov r14d, CONTROL
    qcall SYS_MAP_SHARED, CONTROL, CONTROL_LENGTH, 3
    expect CONTROL
    mov dword [r14 + CONTROL_READY], 0

    mov r15d, 151
%if WORKLOAD = SAME_ROOT
    lea rdi, [worker_entry]
    ; The control words occupy the start of this prefaulted writable page.
    lea rsi, [r14 + PAGE]
    xor edx, edx
    mov eax, SYS_THREAD
    syscall
%else
    qcall SYS_FORK
    test rax, rax
    jz worker_entry
%endif
    expect WORKER
    wait_until CONTROL_READY, 1

%if WORKLOAD = SWAP
    call prepare_swap
%endif

    mov r15d, 152
    qcall SYS_BENCHMARK, 0
    expect 0
%if WORKLOAD != SWAP
    mov dword [r14 + CONTROL_START], 1
    signal CONTROL_START
%endif

    mov r15d, 153
%if WORKLOAD = COMPUTE
    mov ebx, 1
    advance_checksum UNITS
    mov r13d, ebx
%elif WORKLOAD = FUTEX
    xor r13d, r13d
    call futex_rounds
    mov r13d, ebx
%elif WORKLOAD = SWAP
    call swap_rounds
    mov dword [r14 + ROUND_SIGNAL], 1
    signal ROUND_SIGNAL
%elif WORKLOAD = SAME_ROOT
    call call_rounds
    mov r13d, UNITS
%else
    %error unknown WORKLOAD
%endif

    mov r15d, 154
    qcall SYS_WAIT, WORKER
    expect WORKER_STATUS
    mov eax, [r14 + CONTROL_RESULT]
%if WORKLOAD = FUTEX
    add r13d, eax
%else
    shl r13, 32
    or r13, rax
%endif

    mov r15d, 155
%if WORKLOAD = COMPUTE
    qcall SYS_BENCHMARK, 1, 2 * UNITS, r13
%else
    qcall SYS_BENCHMARK, 1, UNITS, r13
%endif
    expect 0
    qcall SYS_EXIT
    ud2

worker_entry:
    mov r15d, 156
    mov r14d, CONTROL
    ; Materialize the writable stack before the pressure case reserves frames.
    push rax
    pop rax
    mov dword [r14 + CONTROL_READY], 1
    signal CONTROL_READY
    wait_until CONTROL_START, 1

    mov r15d, 157
%if WORKLOAD = COMPUTE
    mov ebx, 2
    advance_checksum UNITS
%elif WORKLOAD = FUTEX
    mov r13d, 1
    call futex_rounds
%elif WORKLOAD = SWAP
    mov ebx, 2
    advance_checksum UNITS * SWAP_COMPUTE
    ; Keep the second root and its frames alive through every read.
    wait_until ROUND_SIGNAL, 1
%elif WORKLOAD = SAME_ROOT
    call compute_rounds
%endif
    mov [r14 + CONTROL_RESULT], ebx
    qcall SYS_EXIT, WORKER_STATUS
    ud2

%if WORKLOAD = FUTEX
futex_rounds:
    xor ebx, ebx
    mov r12d, 1
.round:
    mov eax, r12d
    and eax, 1
    cmp eax, r13d
    je .waiter

    wait_until ROUND_READY, r12d
    mov [r14 + ROUND_PAYLOAD], r12d
    ; READY is published before WAIT queues. An early wake returns zero.
    mov ebp, 256
.wake:
    futex SYS_FUTEX_WAKE, ROUND_SIGNAL, 1
    cmp rax, 1
    je .next
    test rax, rax
    jne fail
    pause
    dec ebp
    jnz .wake
    jmp fail

.waiter:
    mov [r14 + ROUND_READY], r12d
    signal ROUND_READY
    futex SYS_FUTEX_WAIT, ROUND_SIGNAL, 0
    expect 0
    cmp [r14 + ROUND_PAYLOAD], r12d
    jne fail
    add ebx, r12d
.next:
    inc r12d
    cmp r12d, UNITS
    jbe .round
    ret
%endif

%if WORKLOAD = SWAP
prepare_swap:
    mov r15d, 158
    qcall SYS_MAP, TARGET, PAGE, 3
    expect TARGET
    mov byte [abs TARGET], 0

    lea rdi, [clean_path]
    mov esi, clean_path_length
    mov eax, SYS_OPEN
    syscall
    test rax, rax
    js fail
    mov rbp, rax
    mov r10, rax
    xor r8d, r8d
    mov r9d, 1
    qcall SYS_MAP_FILE, CLEAN, PAGE, 1
    expect CLEAN
    qcall SYS_CLOSE, rbp
    expect 0
    cmp byte [abs CLEAN], 0x79
    jne fail

    qcall SYS_BENCHMARK, 2, KEEP_FREE
    expect 0
    ret

swap_rounds:
    xor r13d, r13d
    mov r12d, 1
.round:
    mov r15d, 159
    imul ebx, r12d, 17
    add ebx, 37
    mov edi, TARGET
    xor ecx, ecx
.fill:
    imul eax, ecx, 13
    mov edx, ecx
    shr edx, 9
    add eax, edx
    add eax, ebx
    mov [rdi + rcx], al
    inc ecx
    cmp ecx, PAGE
    jne .fill

    qcall SYS_SWAP_OUT, TARGET
    expect 0
    cmp r12d, 1
    jne .restore
    ; Consume the three remaining frames and the one that swap-out freed.
    ; These pages share the already-present control page table in both roots.
    lea rdi, [r14 + PAGE]
    mov ecx, KEEP_FREE + 1
.pressure:
    mov byte [rdi], 1
    add rdi, PAGE
    loop .pressure

    mov dword [r14 + CONTROL_START], 1
    signal CONTROL_START
.restore:
    mov r15d, 160
    mov edi, TARGET
    xor ecx, ecx
.verify:
    imul eax, ecx, 13
    mov edx, ecx
    shr edx, 9
    add eax, edx
    add eax, ebx
    cmp [rdi + rcx], al
    jne fail
    movzx eax, al
    add r13d, eax
    inc ecx
    cmp ecx, PAGE
    jne .verify
    inc r12d
    cmp r12d, UNITS
    jbe .round
    ret

clean_path: db "/etc/clean-page"
clean_path_length equ $ - clean_path
%endif

%if WORKLOAD = SAME_ROOT
call_rounds:
    mov r12d, 1
.round:
    cmp [r14 + ROUND_READY], r12d
    je .ready
    pause
    jmp .round
.ready:
    mov [r14 + ROUND_SIGNAL], r12d
    qcall SYS_SET_TLS, 0
    expect 0
    inc r12d
    cmp r12d, UNITS
    jbe .round
    ret

compute_rounds:
    mov ebx, 2
    mov r12d, 1
.round:
    mov [r14 + ROUND_READY], r12d
.await_call:
    cmp [r14 + ROUND_SIGNAL], r12d
    je .compute
    pause
    jmp .await_call
.compute:
    advance_checksum SAME_ROOT_COMPUTE
    qcall SYS_SET_TLS, 0
    expect 0
    inc r12d
    cmp r12d, UNITS
    jbe .round
    ret

%endif

fail:
    qcall SYS_EXIT, r15
    ud2
