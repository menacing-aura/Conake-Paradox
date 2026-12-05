# Stable SysV entry stubs. Normalize to vector, error, then the CPU frame.
# -1 marks exceptions/IRQs for which the CPU did not push an error code.
.section .text.interrupts, "ax"
.code64

.macro without_error name, vector
    .global \name
\name:
    pushq $-1
    pushq $\vector
    jmp .Linterrupt_common
.endm

.macro with_error name, vector
    .global \name
\name:
    pushq $\vector
    jmp .Linterrupt_common
.endm

without_error paradox_divide_error, 0
without_error paradox_nmi, 2
without_error paradox_breakpoint, 3
without_error paradox_invalid_opcode, 6
with_error paradox_double_fault, 8
with_error paradox_invalid_tss, 10
with_error paradox_segment_not_present, 11
with_error paradox_stack_fault, 12
with_error paradox_general_protection, 13
with_error paradox_page_fault, 14
without_error paradox_syscall, {syscall_vector}
without_error paradox_timer_irq, {timer}
without_error paradox_keyboard_irq, {keyboard}
without_error paradox_pic_master_spurious, {master_spurious}
without_error paradox_pic_slave_spurious, {slave_spurious}

.Linterrupt_common:
    # The target has no red zone and uses no FP/SIMD registers. Preserve the
    # SysV caller-saved GPRs. Rust preserves the other GPRs, including RBX.
    pushq %rax
    pushq %rcx
    pushq %rdx
    pushq %rsi
    pushq %rdi
    pushq %r8
    pushq %r9
    pushq %r10
    pushq %r11
    pushq %rbx
    movq %rsp, %rbx
    movq %rbx, %rdi                 # &InterruptFrame at the ten saved GPRs
    andq $-16, %rsp                # SysV stack alignment before CALL
    cld                            # SysV expects DF=0; IRETQ restores RFLAGS
    call {dispatch}
    movq %rbx, %rsp
    popq %rbx
    popq %r11
    popq %r10
    popq %r9
    popq %r8
    popq %rdi
    popq %rsi
    popq %rdx
    popq %rcx
    popq %rax
    addq $16, %rsp                 # Remove vector and CPU/synthetic error code
    iretq
