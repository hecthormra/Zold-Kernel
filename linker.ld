/* Zold-Kernel linker script.
 *
 * The first MiB of RAM is left alone (BIOS, VGA, GRUB data).  The boot
 * trampoline lives at physical 1 MiB so that GRUB can enter 32-bit code at a
 * low address.  The real kernel is linked in the higher half and loaded at
 * physical 0x110000 (right above the boot section, so the kernel image ends below 0x400000 where the
 * EFI loader itself is loaded).
 */

OUTPUT_FORMAT(elf64-x86-64)
OUTPUT_ARCH(i386:x86-64)
ENTRY(_start32)

KERNEL_VMA = 0xFFFF800000000000;
KERNEL_LMA = 0x110000;

PHDRS
{
    boot_text PT_LOAD FLAGS(5) ;  /* R + X */
    boot_data PT_LOAD FLAGS(6) ;  /* R + W */
    kernel_text PT_LOAD FLAGS(5) ; /* R + X */
    kernel_rodata PT_LOAD FLAGS(4) ; /* R */
    kernel_data PT_LOAD FLAGS(6) ; /* R + W */
}

SECTIONS
{
    . = 1M;
    .boot.text : ALIGN(4K)
    {
        KEEP(*(.multiboot))
        *(.boot.text)
        *(.boot.rodata)
        __boot_rx_end = .;
    } :boot_text

    /* The writable boot objects (page tables, boot stack) start on a
     * fresh page so the code page above can be mapped read-only. */
    . = ALIGN(4K);
    .boot.data : ALIGN(4K)
    {
        __boot_rw_start = .;
        *(.boot.data)
        *(.boot.bss)
    } :boot_data
    __boot_start = ADDR(.boot.text);
    __boot_end = .;

    . = KERNEL_VMA + KERNEL_LMA;
    __kernel_start = .;

    .text : AT(ADDR(.text) - KERNEL_VMA)
    {
        __kernel_text_start = .;
        *(.text .text.*)
        *(.ltext .ltext.*)
        __kernel_text_end = .;
    } :kernel_text

    /* One unmapped guard page between the executable text and the
     * read-only data: the W^X split in `memory::protect_kernel_image`
     * unmaps it, so a stray jump/write across the boundary faults on a
     * page that has no mapping at all. */
    . = ALIGN(4K) + 4K;

    .rodata : AT(ADDR(.rodata) - KERNEL_VMA)
    {
        __kernel_rodata_start = .;
        *(.rodata .rodata.*)
        *(.lrodata .lrodata.*)
        __kernel_rodata_end = .;
    } :kernel_rodata

    /* Guard page between read-only data and writable data. */
    . = ALIGN(4K) + 4K;

    .data : AT(ADDR(.data) - KERNEL_VMA)
    {
        __kernel_data_start = .;
        *(.data .data.*)
        *(.ldata .ldata.*)
    } :kernel_data

    .bss : AT(ADDR(.bss) - KERNEL_VMA)
    {
        __bss_start = .;
        *(.bss .bss.*)
        *(.lbss .lbss.*)
        *(COMMON)
        __bss_end = .;
    } :kernel_data

    /* Trailing guard page after .bss (part of the reserved kernel image,
     * so the frame allocator never hands it out, but left unmapped). */
    . = ALIGN(4K) + 4K;
    __kernel_end = .;
    __kernel_start_phys = __kernel_start - KERNEL_VMA;
    __kernel_end_phys = __kernel_end - KERNEL_VMA;

    /* The UEFI loader image lives at physical 0x400000 (its PE preferred
     * base; it has no base relocations).  If the kernel image ever grows
     * into it, EFI segment allocation fails at boot — catch that here. */
    ASSERT(__kernel_end_phys <= 0x400000, "kernel invade o loader EFI")

    /DISCARD/ :
    {
        *(.eh_frame)
        *(.eh_frame_hdr)
        *(.note)
        *(.note.*)
        *(.comment)
    }
}
