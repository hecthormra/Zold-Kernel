/* Zold-Kernel x86_64 entry path.
 *
 * GRUB enters Multiboot2 kernels in 32-bit protected mode, even when the
 * kernel is an ELF64 file.  This file:
 *   1. validates long mode,
 *   2. builds identity + higher-half page tables covering the first 4 GiB,
 *   3. enables PAE, long mode and paging,
 *   4. loads a minimal 64-bit GDT,
 *   5. jumps to the Rust entry point in the higher half.
 */

.section .multiboot, "a", @progbits
.align 8
mb_header_start:
    .long 0xE85250D6                    /* magic */
    .long 0                             /* i386 architecture */
    .long mb_header_end - mb_header_start
    .long 0x17ADAF12                    /* -(magic + arch + length) */
    /* End tag. */
    .short 0
    .short 0
    .long 8
mb_header_end:

.section .boot.text, "ax", @progbits
.code32
.global _start32
.type _start32, @function
_start32:
    cli
    cld
    movl %eax, boot_magic
    movl %ebx, boot_info

    /* Use a stack owned by the kernel rather than GRUB's. */
    movl $boot_stack_top, %esp
    xorl %ebp, %ebp

    /* CPUID: is long mode available? */
    movl $0x80000000, %eax
    cpuid
    cmpl $0x80000001, %eax
    jb .Lno_long_mode
    movl $0x80000001, %eax
    cpuid
    testl $(1 << 29), %edx
    jz .Lno_long_mode

    /* Enable SSE so that the Rust compiler may use it freely. */
    movl %cr0, %eax
    andl $~((1 << 2) | (1 << 3)), %eax  /* clear EM, TS */
    orl  $(1 << 1), %eax                /* MP */
    movl %eax, %cr0
    movl %cr4, %eax
    orl  $((1 << 9) | (1 << 10)), %eax  /* OSFXSR | OSXMMEXCPT */
    movl %eax, %cr4

    /* Zero the boot page tables (7 pages). */
    movl $boot_pml4, %edi
    movl $(7 * 4096 / 4), %ecx
    xorl %eax, %eax
    rep stosl

    /* Four page directories with 2 MiB pages covering the first 4 GiB. */
    movl $boot_pd, %edi
    movl $0x00000083, %eax              /* present | writable | huge */
    xorl %ecx, %ecx
.Lfill_pd:
    movl %eax, 0(%edi, %ecx, 8)
    movl $0, 4(%edi, %ecx, 8)
    addl $0x200000, %eax
    incl %ecx
    cmpl $2048, %ecx
    jne .Lfill_pd

    /* PDPT entries: 4 x 1 GiB.  Both the low identity map and the
     * higher-half direct map share the same page directories. */
    movl $boot_pdpt_low, %edi
    movl $boot_pd, %eax
    orl $0x3, %eax
    movl $4, %ecx
.Lfill_pdpt_low:
    movl %eax, 0(%edi)
    movl $0, 4(%edi)
    addl $4096, %eax
    addl $8, %edi
    decl %ecx
    jnz .Lfill_pdpt_low

    movl $boot_pdpt_high, %edi
    movl $boot_pd, %eax
    orl $0x3, %eax
    movl $4, %ecx
.Lfill_pdpt_high:
    movl %eax, 0(%edi)
    movl $0, 4(%edi)
    addl $4096, %eax
    addl $8, %edi
    decl %ecx
    jnz .Lfill_pdpt_high

    /* PML4[0] = low identity map, PML4[256] = higher-half direct map. */
    movl $boot_pml4, %edi
    movl $boot_pdpt_low, %eax
    orl $0x3, %eax
    movl %eax, 0(%edi)
    movl $0, 4(%edi)
    movl $boot_pdpt_high, %eax
    orl $0x3, %eax
    movl %eax, 256 * 8(%edi)
    movl $0, 256 * 8 + 4(%edi)

    /* Firmware handoff hardening: GRUB enters with paging off, but a UEFI
     * loader (zold-loader-efi) arrives in compatibility mode with the
     * firmware page tables still active — possibly 5-level paging.  Turn
     * paging off and clear CR4.LA57 so the CR3 load below is always
     * interpreted as a 4-level PML4.  At this point RIP and the stack are
     * physical addresses in the low 2 MiB, so execution continues
     * seamlessly with paging disabled.
     */
    movl %cr0, %eax
    andl $0x7fffffff, %eax              /* clear PG */
    movl %eax, %cr0
    movl %cr4, %eax
    andl $0xffffefff, %eax              /* clear LA57 (bit 12) */
    movl %eax, %cr4

    /* PAE + long mode + paging. */
    movl $boot_pml4, %eax
    movl %eax, %cr3
    movl %cr4, %eax
    orl $(1 << 5), %eax                 /* PAE */
    movl %eax, %cr4

    movl $0xC0000080, %ecx              /* IA32_EFER */
    rdmsr
    orl $(1 << 8), %eax                 /* LME */
    wrmsr

    movl %cr0, %eax
    orl $0x80000001, %eax               /* PG | PE */
    movl %eax, %cr0

    lgdt boot_gdt_ptr
    ljmp $0x08, $_start64_low

.Lno_long_mode:
    /* No serial port yet: write a red 'L' directly to VGA text memory. */
    movl $0xFFFF8000000B8000, %edi
    movw $0x4C04, (%edi)                /* 'L', red on black */
    cli
.Lhalt32:
    hlt
    jmp .Lhalt32

.size _start32, . - _start32

.code64
.type _start64_low, @function
_start64_low:
    /* Switch to the higher-half direct-map alias of the boot stack. */
    movabsq $boot_stack_top, %rax
    movabsq $0xFFFF800000000000, %rcx
    addq %rcx, %rax
    movq %rax, %rsp
    andq $-16, %rsp
    subq $8, %rsp                       /* SysV entry alignment */

    movl boot_magic(%rip), %edi
    movl boot_info(%rip), %esi
    movabsq $_start64, %rax
    jmpq *%rax
.size _start64_low, . - _start64_low

.section .boot.rodata, "a", @progbits
.align 8
boot_gdt:
    .quad 0
    .quad 0x00AF9A000000FFFF            /* 0x08: 64-bit kernel code */
    .quad 0x00AF92000000FFFF            /* 0x10: 64-bit kernel data */
boot_gdt_end:
boot_gdt_ptr:
    .word boot_gdt_end - boot_gdt - 1
    .long boot_gdt

.section .boot.data, "aw", @progbits
.align 4
.global boot_magic
boot_magic:
    .long 0
.global boot_info
boot_info:
    .long 0

.section .boot.bss, "aw", @nobits
.align 4096
boot_pml4:
    .skip 4096
boot_pdpt_low:
    .skip 4096
boot_pdpt_high:
    .skip 4096
boot_pd:
    .skip 4096 * 4
/* Guard page below the boot stack: `memory::protect_kernel_image`
 * unmaps it (and registers it as a stack guard) once the huge direct
 * map has been demoted to 4 KiB pages, so a boot-stack overflow faults
 * on an unmapped page instead of silently corrupting the page tables
 * that sit right below this stack. */
.align 4096
.global __boot_stack_guard_start
__boot_stack_guard_start:
    .skip 4096
.align 16
boot_stack:
    .skip 16384
boot_stack_top:
