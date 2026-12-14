// Kernel stack switches for user mode on an x86_64 host (Intel syntax;
// included by mod.rs via global_asm!). The same switch as on the bare
// machine: each task has a kernel stack, and a task blocked in the kernel
// is just a stack waiting to be switched back to.

.section .text

// switch_context(old_rsp: *mut u64 [rdi], new_rsp: u64 [rsi])
.global switch_context
switch_context:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rdi], rsp
    mov rsp, rsi
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret

// A new task's kernel stack "returns" here with its TrapFrame at rsp
// (16-byte aligned): run it, for good.
.global um_trap_return
um_trap_return:
    mov rdi, rsp
    call um_user_loop
    ud2
