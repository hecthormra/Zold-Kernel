/* zold-loader stage 2 linker script.
 *
 * Stage 2 is loaded by stage 1 at physical 0x8000 and runs in flat
 * 32-bit protected mode (segment bases are 0), so virtual and physical
 * addresses are identical.  The output is a flat binary; the image
 * builder verifies that it fits in the 63 sectors reserved after the
 * MBR (LBA 1..63).
 */
OUTPUT_FORMAT(binary)
ENTRY(stage2_entry)

SECTIONS
{
    . = 0x8000;
    .text : {
        KEEP(*(.text))
    }
    .rodata : {
        *(.rodata)
    }
    .data : {
        *(.data)
    }
    ASSERT(ABSOLUTE(.) <= 0x8000 + 63 * 512, "stage2 exceeds LBA 1..63 reservation")
}
