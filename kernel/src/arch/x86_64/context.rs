//! Kernel-thread context switching for x86_64.
//!
//! Only the System V callee-saved registers and RFLAGS are saved: the switch
//! is always entered through a normal Rust call, so the compiler already
//! treats every caller-saved register as clobbered. When the switch happens
//! inside the timer IRQ, the interrupt stub has already saved the interrupted
//! thread's caller-saved registers and CPU frame on that thread's own stack,
//! and IRETQ restores them when the thread is switched back in.
//!
//! The `x86_64-unknown-none` target is soft-float and the kernel uses no
//! FP/SIMD registers, so there is no FPU/SSE state to save yet.

use core::arch::global_asm;

global_asm!(
    r#"
    .section .text.context, "ax"
    .global paradox_switch_context
    // rdi = where to store the outgoing stack pointer, rsi = incoming one.
paradox_switch_context:
    pushfq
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
    popfq
    ret

    .global paradox_thread_trampoline
    // First code a new thread runs. r12 = entry, r13 = argument.
paradox_thread_trampoline:
    mov rdi, r12
    mov rsi, r13
    and rsp, -16
    call {thread_start}
    ud2
    "#,
    thread_start = sym thread_start,
);

extern "C" {
    fn paradox_switch_context(save: *mut u64, next: u64);
    fn paradox_thread_trampoline();
}

/// RFLAGS for a new thread: reserved bit 1 set, IF clear. The thread enables
/// interrupts itself once it is running (see `sched::thread_entry`).
const INITIAL_RFLAGS: u64 = 0x2;

/// Save the current context into `*save` and resume the context at `next`.
///
/// # Safety
/// Interrupts must be disabled. `next` must be a stack pointer produced by a
/// previous `switch` or by [`prepare_stack`], whose stack is still mapped.
pub unsafe fn switch(save: *mut u64, next: u64) {
    unsafe { paradox_switch_context(save, next) };
}

/// Write the initial switch frame for a new thread at the top of its stack
/// and return the stack pointer to hand to [`switch`].
///
/// # Safety
/// `top` must be the 16-byte-aligned end of a mapped, writable, unused stack
/// with at least 80 bytes available.
pub unsafe fn prepare_stack(top: u64, entry: usize, arg: usize) -> u64 {
    // Matches the pop order in paradox_switch_context, lowest address first.
    let frame: [u64; 10] = [
        0,                                             // r15
        0,                                             // r14
        arg as u64,                                    // r13
        entry as u64,                                  // r12
        0,                                             // rbx
        0,                                             // rbp
        INITIAL_RFLAGS,                                // popfq
        paradox_thread_trampoline as *const () as u64, // ret
        0,                                             // padding: keeps trampoline alignment simple
        0,                                             // unused top slot
    ];
    let base = (top - core::mem::size_of_val(&frame) as u64) as *mut u64;
    for (index, value) in frame.into_iter().enumerate() {
        unsafe { base.add(index).write(value) };
    }
    base as u64
}

extern "C" fn thread_start(entry: usize, arg: usize) -> ! {
    crate::sched::thread_entry(entry, arg)
}
