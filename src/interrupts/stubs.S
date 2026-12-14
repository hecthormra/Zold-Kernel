/* x86_64 exception and IRQ entry stubs.
 *
 * Every stub normalizes the stack to:
 *     ... r15..rax, vector, error_code, rip, cs, rflags
 * and calls the Rust dispatcher with a pointer to that frame.
 */

.section .text
.code64

.macro isr_noerr num
.global isr\num
isr\num:
    pushq $0
    pushq $\num
    jmp isr_common
.endm

.macro isr_err num
.global isr\num
isr\num:
    pushq $\num
    jmp isr_common
.endm

.macro irq_stub num, vec
.global irq\num
irq\num:
    pushq $0
    pushq $\vec
    jmp isr_common
.endm

isr_noerr 0
isr_noerr 1
isr_noerr 2
isr_noerr 3
isr_noerr 4
isr_noerr 5
isr_noerr 6
isr_noerr 7
isr_err   8
isr_noerr 9
isr_err   10
isr_err   11
isr_err   12
isr_err   13
isr_err   14
isr_noerr 15
isr_noerr 16
isr_err   17
isr_noerr 18
isr_noerr 19
isr_noerr 20
isr_err   21
isr_noerr 22
isr_noerr 23
isr_noerr 24
isr_noerr 25
isr_noerr 26
isr_noerr 27
isr_noerr 28
isr_err   29
isr_err   30
isr_noerr 31

irq_stub 0, 32
irq_stub 1, 33
irq_stub 2, 34
irq_stub 3, 35
irq_stub 4, 36
irq_stub 5, 37
irq_stub 6, 38
irq_stub 7, 39
irq_stub 8, 40
irq_stub 9, 41
irq_stub 10, 42
irq_stub 11, 43
irq_stub 12, 44
irq_stub 13, 45
irq_stub 14, 46
irq_stub 15, 47

.global isr_default
isr_default:
    pushq $0
    pushq $0xFF
    jmp isr_common

/* Reserved for the future user-space syscall ABI.  It is reachable from CPL3
 * through IDT vector 0x80 and currently reports that no syscall exists. */
.global int80_stub
int80_stub:
    pushq $0
    pushq $0x80
    jmp isr_common

/* Local APIC timer (BSP, periodic).  Dispatched as a fixed vector; the
 * handler must acknowledge via the LAPIC EOI register, not the PIC. */
.global lapic_timer_stub
lapic_timer_stub:
    pushq $0
    pushq $0x30
    jmp isr_common

/* x86_64 `syscall` entry point (Linux ABI, vector 0x81).
 *
 * `syscall` does not switch stacks: it leaves the user RSP in RSP and masks
 * interrupts through IA32_FMASK.  We save the user RSP, switch to the dedicated
 * syscall stack and synthesize the same frame layout used by the IDT stubs.
 * The return path is the shared `iretq`, which restores RIP, CS, RFLAGS, RSP
 * and SS from our frame. */
.global syscall_entry
syscall_entry:
    movq %rsp, syscall_user_rsp(%rip)
    leaq zold_syscall_stack_top(%rip), %rsp
    pushq $0x23                 /* user SS */
    pushq syscall_user_rsp(%rip)
    pushq %r11                  /* user RFLAGS */
    pushq $0x1B                 /* user CS */
    pushq %rcx                  /* user RIP */
    pushq $0
    pushq $0x81
    jmp isr_common

isr_common:
    pushq %rax
    pushq %rbx
    pushq %rcx
    pushq %rdx
    pushq %rsi
    pushq %rdi
    pushq %rbp
    pushq %r8
    pushq %r9
    pushq %r10
    pushq %r11
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15

    movq %rsp, %rbx
    leaq isr_fx_area(%rip), %rax
    fxsave64 (%rax)

    andq $-16, %rsp
    movq %rbx, %rdi
    call interrupt_dispatch
    movq %rbx, %rsp

    leaq isr_fx_area(%rip), %rax
    fxrstor64 (%rax)

    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %r11
    popq %r10
    popq %r9
    popq %r8
    popq %rbp
    popq %rdi
    popq %rsi
    popq %rdx
    popq %rcx
    popq %rbx
    popq %rax

    addq $16, %rsp
    iretq

.section .rodata
.align 8
.global isr_stub_table
isr_stub_table:
    .quad isr0, isr1, isr2, isr3, isr4, isr5, isr6, isr7
    .quad isr8, isr9, isr10, isr11, isr12, isr13, isr14, isr15
    .quad isr16, isr17, isr18, isr19, isr20, isr21, isr22, isr23
    .quad isr24, isr25, isr26, isr27, isr28, isr29, isr30, isr31
    .quad irq0, irq1, irq2, irq3, irq4, irq5, irq6, irq7
    .quad irq8, irq9, irq10, irq11, irq12, irq13, irq14, irq15

.section .bss
.align 16
isr_fx_area:
    .skip 512

/* Dedicated kernel stack for the `syscall` instruction.  Interrupts are masked
 * during syscall entry and nested IRQs use TSS.RSP0, so this stack cannot be
 * re-entered. */
.align 16
zold_syscall_stack:
    .skip 32768
.global zold_syscall_stack_top
zold_syscall_stack_top:

.align 8
.global syscall_user_rsp
syscall_user_rsp:
    .quad 0
