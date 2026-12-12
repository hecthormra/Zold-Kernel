/* zold-loader-efi link script (ELF stage before objcopy -> PE).
 * The PE ImageBase is 0x400000; the first section starts at RVA 0x1000.
 * The base sits above the kernel's low PT_LOAD segments (which end well
 * below 16 MiB): the loader image is position-dependent (no PE base
 * relocations are emitted), so firmware must load it at its preferred
 * base, and the kernel segments must never grow into it — the loader
 * checks for overlap and fails loudly if they do.
 */
ENTRY(efi_main)
SECTIONS {
    . = 0x401000;
    .text : {
        *(.text .text.*)
        *(.ltext .ltext.*)
    }
    .rodata : ALIGN(0x1000) {
        *(.rodata .rodata.*)
        *(.lrodata .lrodata.*)
    }
    .data : ALIGN(0x1000) {
        *(.data .data.*)
        *(.ldata .ldata.*)
        *(.sdata .sdata.*)
    }
    .bss : ALIGN(0x1000) {
        *(.bss .bss.*)
        *(.lbss .lbss.*)
        *(.sbss .sbss.*)
        *(COMMON)
    }
    /DISCARD/ : {
        *(.eh_frame)
        *(.eh_frame_hdr)
        *(.note)
        *(.note.*)
        *(.comment)
    }
}
