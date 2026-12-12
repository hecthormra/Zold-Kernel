/* zold-loader stage 1 linker script: flat 512-byte MBR sector at 0x7C00. */
OUTPUT_FORMAT(binary)
ENTRY(_start16)

SECTIONS
{
    . = 0x7C00;
    .text : {
        KEEP(*(.text))
    }
    /DISCARD/ : {
        *(.note*)
        *(.eh_frame*)
        *(.comment)
    }
    ASSERT(ABSOLUTE(.) <= 0x7C00 + 512, "stage1 exceeds one sector")
}
