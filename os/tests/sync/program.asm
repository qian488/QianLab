bits 64
default abs
global _start

%define BASE 0x60400000
%define LOCK BASE
%define GATE (BASE + 4)
%define READY (BASE + 8)
%define FIRST (BASE + 12)
%define SECOND (BASE + 16)
%define COUNT (BASE + 20)
%define START (BASE + 24)
%define STOP (BASE + 32)
%define AUX (BASE + 40)

%macro syscall 2-6 0, 0, 0, 0
    mov eax, %1
    mov rdi, %2
    mov rsi, %3
    mov rdx, %4
    mov r10, %5
    mov r8, %6
    int 0x80
%endmacro

%macro check 1
    cmp rax, %1
    jne fail
%endmacro

%macro fork 2
    syscall 15, 0
    test rax, rax
    jz %1
    check %2
%endmacro

%macro wait_child 2
    syscall 8, %1
    check %2
%endmacro

%macro park 0
    inc dword [READY]
    syscall 17, GATE, 0
    check 0
%endmacro

%macro exit 1
    syscall 1, %1
    ud2
%endmacro

section .text
_start:
    syscall 16, BASE, 4096, 3
    check BASE
    mov dword [LOCK], 0
    mov dword [GATE], 0
    mov dword [READY], 0
    mov dword [FIRST], 0
    mov dword [SECOND], 0
    mov dword [COUNT], 0
    mov qword [START], 0
    mov qword [STOP], 0
    mov dword [AUX], 0

%ifdef UNMAP_MUTEX
    mov dword [FIRST], 41
    syscall 33, LOCK, -1
    check 0

    syscall 24, sibling_unmap, thread_stack_top
    check 2
    wait_child 2, 66

    fork fork_unmap, 3
    wait_child 3, 67
    cmp dword [FIRST], 41
    jne fail
    syscall 34, LOCK
    check 0
    syscall 14, BASE, 4096
    check 0
    syscall 2, 340
    exit 0

sibling_unmap:
    syscall 14, BASE, 4096
    check -16
    exit 66

fork_unmap:
    cmp dword [FIRST], 41
    jne fail
    syscall 14, BASE, 4096
    check 0
    exit 67
%endif

%ifdef PRIORITY
    fork low, 2
    fork high, 3
%if PRIORITY != 0
    fork medium, 4
%endif
    syscall 36, 1, 4
    check 0
%if PRIORITY == 2 || PRIORITY == 3
    syscall 36, 0, 2
%else
    syscall 36, 0, 1
%endif
    check 0
%if PRIORITY == 0
    syscall 18, GATE, 3
    check 2
%else
    syscall 18, GATE, 3
    check 3
%endif
    wait_child 3, 33
    wait_child 2, 22
%if PRIORITY != 0
    wait_child 4, 44
%endif
    mov rbx, [STOP]
    sub rbx, [START]
    syscall 2, rbx
    exit 0

low:
    syscall 33, LOCK, -1
    check 0
    syscall 14, BASE, 4096
    check -16
    park
%if PRIORITY == 3
    syscall 17, AUX, 0
    check 0
%endif
    syscall 37, 1
%if PRIORITY == 2
    check 3
%else
    check 1
%endif
    syscall 34, LOCK
    check 0
    syscall 37, 1
    check 1
    exit 22

high:
    syscall 36, 1, 3
    check 0
    park
    syscall 39, 0
    mov [START], rax
%if PRIORITY == 3
    syscall 33, LOCK, 4
    check -110
%else
    syscall 33, LOCK, -1
    check 0
%endif
    syscall 39, 0
    mov [STOP], rax
%if PRIORITY == 3
    syscall 18, AUX, 1
    check 1
%else
    syscall 34, LOCK
    check 0
%endif
    exit 33

%if PRIORITY != 0
medium:
    syscall 36, 1, 2
    check 0
    park
    syscall 39, 0
    lea rbx, [rax + 12]
.loop:
    mov ecx, 300000
.burn:
    dec ecx
    jnz .burn
    syscall 39, 0
    cmp rax, rbx
    jb .loop
    exit 44
%endif
%endif

%ifdef REQUEUE
    mov dword [LOCK], 2
    fork waiter, 2
    fork waiter, 3
    fork waiter, 4
%if REQUEUE == 0
    syscall 18, GATE, 3
    check 3
    cmp dword [FIRST], 3
%else
    syscall 32, GATE, LOCK, 1, 1, 2
    check -11
    syscall 32, GATE, 0x60500000, 0, 1, 2
    check -22
    syscall 32, GATE, LOCK, 0, 1, 2
    check 3
    cmp dword [FIRST], 1
%endif
    jne fail
%if REQUEUE == 2
    syscall 19, AUX, 0, 8
    check -110
%endif
    mov dword [LOCK], 0
    syscall 18, LOCK, 1
    check 1
    wait_child 2, 51
%if REQUEUE == 2
    wait_child 3, 52
    wait_child 4, 52
    cmp dword [COUNT], 1
%else
    wait_child 3, 51
    wait_child 4, 51
    cmp dword [COUNT], 3
%endif
    jne fail
    syscall 2, 320
    exit 0

waiter:
%if REQUEUE == 2
    syscall 19, GATE, 0, 6
    cmp rax, -110
    je .timeout
%else
    syscall 17, GATE, 0
%endif
    check 0
    inc dword [FIRST]
.acquire:
    mov eax, 2
    xchg eax, dword [LOCK]
    test eax, eax
    jz .held
    syscall 17, LOCK, 2
    cmp rax, -11
    je .acquire
    check 0
    jmp .acquire
.held:
    inc dword [COUNT]
    mov dword [LOCK], 0
    syscall 18, LOCK, 1
    exit 51
.timeout:
    exit 52
%endif

%ifdef ROBUST
    fork owner, 2
    fork recover, 3
    syscall 18, GATE, 1
    check 1
    wait_child 2, -5
    wait_child 3, 63
%if ROBUST == 0
    cmp dword [SECOND], 0
    jne fail
%elif ROBUST == 1
    syscall 33, LOCK, -1
    check 0
    cmp dword [FIRST], 41
    jne fail
    cmp dword [SECOND], 42
    jne fail
    syscall 34, LOCK
    check 0
%else
    syscall 33, LOCK, -1
    check -131
%endif
    syscall 2, 330
    exit 0

owner:
%if ROBUST == 0
    mov dword [LOCK], 1
%else
    syscall 33, LOCK, -1
    check 0
%endif
    mov dword [FIRST], 41
    park
    ud2

recover:
%if ROBUST == 0
    syscall 19, LOCK, 1, 6
    check -110
%else
    syscall 33, LOCK, -1
    check -130
    cmp dword [FIRST], 41
    jne fail
    cmp dword [SECOND], 0
    jne fail
%if ROBUST == 1
    mov dword [SECOND], 42
    syscall 35, LOCK
    check 0
%endif
    syscall 34, LOCK
    check 0
%endif
    exit 63
%endif

%ifdef WEIGHTED
    mov ebx, 1
    fork worker, 2
    mov ebx, 2
    fork worker, 3
    mov ebx, 4
    fork worker, 4
%ifdef PERIODIC
    fork sleeper, 5
%endif
    syscall 19, AUX, 0, 1
    check -110
%ifdef PERIODIC
    cmp dword [READY], 4
%else
    cmp dword [READY], 3
%endif
    jne fail
    syscall 36, 0, WEIGHTED
    check 0
    syscall 38, 700
    check 0
%ifdef PERIODIC
    syscall 18, GATE, 4
    check 4
    wait_child 5, 65
%else
    syscall 18, GATE, 3
    check 3
%endif
    wait_child 2, 62
    wait_child 3, 62
    wait_child 4, 62
    syscall 2, 370
    exit 0

worker:
    syscall 36, 2, rbx
    check 0
    park
.loop:
    mov ecx, 1250000
.burn:
    dec ecx
    jnz .burn
    syscall 38, 0
    test rax, rax
    jnz .loop
    exit 62

%ifdef PERIODIC
sleeper:
    park
    mov r12d, 8
.period:
    syscall 19, AUX, 0, 8
    check -110
    syscall 39, 0
    cmp rax, 255
    ja fail
    mov rdi, rax
    syscall 0, rdi
    check 0
    mov ecx, 1250000
.burn:
    dec ecx
    jnz .burn
    dec r12d
    jnz .period
    syscall 37, 0
    cmp rax, 255
    ja fail
    mov rdi, rax
    syscall 0, rdi
    check 0
    exit 65
%endif
%endif

fail:
    exit 200

%ifdef UNMAP_MUTEX
section .data
align 4096
thread_stack: times 4096 db 0
thread_stack_top:
%endif
