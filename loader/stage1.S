/* zold-loader stage 1: the 512-byte BIOS MBR boot sector.
 *
 * Built by the host GNU assembler (`as --32`) and linked flat at 0x7C00.
 * SeaBIOS (or any legacy BIOS) loads this sector at 0x7C00 and jumps to it
 * in 16-bit real mode with DL = boot drive.  Stage 1:
 *   (STAGE2_LBA / STAGE2_SECTORS select the stage 2 location/count.  The
 *   defaults reproduce the standalone raw image (LBA 1, 63 sectors); the
 *   in-guest installer overrides them for the hybrid GPT disk, where
 *   stage 2 lives at LBA 34 after the GPT header/entries.)
 *   1. records the boot drive and enumerates RAM with int 15h E820 into a
 *      fixed buffer at physical 0x1000 (count at 0x0FFC),
 *   2. loads the 63-sector stage 2 from LBA 1 to physical 0x8000 using the
 *      BIOS extended-read service (int 13h AH=42h), with a CHS fallback,
 *   3. enables the A20 line, loads a flat 32-bit GDT and far-jumps to the
 *      stage 2 entry point in protected mode.
 * Everything else (disk reads, ELF loading, Multiboot2 info) is stage 2.
 */

    .code16
    .text
    .globl _start16
_start16:
    cli
    cld
    xorw %ax, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw $0x6000, %sp            /* stack grows down towards 0x5000 */
    sti
    movb %dl, boot_drive
    call serial_init16

    movb $'1', %al
    call serial_putc16
    movb $'\n', %al
    call serial_putc16

    /* ---- E820 memory map --------------------------------------------- */
    /* Buffer is ES:DI; EBX carries the BIOS continuation token and    */
    /* must be passed through untouched between calls.                 */
    movw $0x0100, %ax            /* ES:DI = 0100:0000 -> physical 0x1000 */
    movw %ax, %es
    xorw %di, %di                /* DI = offset of the next free entry */
    xorl %ebx, %ebx              /* EBX = continuation token (0 = first) */
    movw $0, e820_written
.L_e820_loop:
    movl $0xE820, %eax
    movw $20, %cx                /* buffer capacity for one entry */
    movl $0x534D4150, %edx       /* 'SMAP' */
    int $0x15
    jc .L_e820_done              /* carry: no (more) E820 */
    cmpl $0x534D4150, %eax
    jne .L_e820_done
    incw e820_written
    cmpw $128, e820_written
    jae .L_e820_done
    testl %ebx, %ebx
    jz .L_e820_done
    addw %cx, %di                /* advance by bytes BIOS actually wrote */
    jmp .L_e820_loop
.L_e820_done:
    /* Entry count at physical 0x0FFC (segment 0, offset 0x0FFC -- NOT   */
    /* 0100:0FFC, which would be physical 0x1FFC in the entry buffer).   */
    xorw %ax, %ax
    movw %ax, %es
    movw e820_written, %ax
    movw %ax, %es:0x0FFC
    movw $0, %es:0x0FFE

    /* ---- Load stage 2 (LBA 1, 63 sectors -> 0800:0000 = phys 0x8000) - */
#ifndef STAGE2_LBA
    .equ STAGE2_LBA, 1
#endif
#ifndef STAGE2_SECTORS
    .equ STAGE2_SECTORS, 63
#endif
    movb boot_drive, %dl
    movw $dap, %si
    movb $0x42, %ah
    int $0x13
    jnc .L_stage2_loaded

    /* CHS fallback: one sector at a time using AH=08h geometry. */
    movb boot_drive, %dl
    movb $0x08, %ah
    int $0x13
    jc .L_disk_error
    movb %cl, %al
    andb $63, %al
    movb %al, sectors_per_track
    incb %dh
    movb %dh, heads
    movw $STAGE2_LBA, lba_now
    movw $0x0800, dest_seg
    movw $0, dest_off
    movw $STAGE2_SECTORS, sectors_left
.L_chs_loop:
    /* destination ES:BX */
    movw dest_seg, %ax
    movw %ax, %es
    movw dest_off, %bx
    /* sector = LBA % spt + 1 ; track = LBA / spt */
    movw lba_now, %ax
    xorw %dx, %dx
    movb sectors_per_track, %bl
    divb %bl                    /* AL = track, AH = remainder */
    movb %ah, %cl
    incb %cl                    /* CL = sector (cyl high bits ORed below) */
    movb %al, cyl_now
    /* head = track % heads ; cyl = track / heads */
    movb cyl_now, %al
    xorw %dx, %dx
    movb heads, %bl
    divb %bl
    movb %ah, %dh               /* DH = head */
    movb %al, cyl_now           /* cyl_now := cylinder number */
    movb %al, %ch               /* CH = cyl low 8 bits */
    /* merge cylinder bits 8-9 into CL bits 6-7 */
    movb cyl_now, %al
    xorb %ah, %ah
    shrw $2, %ax
    andb $0xC0, %al
    orb %al, %cl
    /* reload destination ES:BX (the divisions clobbered BX) */
    movw dest_seg, %ax
    movw %ax, %es
    movw dest_off, %bx
    movb boot_drive, %dl
    movb $2, %ah                /* AH=02 read, AL=1 sector */
    movb $1, %al
    int $0x13
    jc .L_disk_error
    incw lba_now
    addw $512, dest_off
    cmpw $STAGE2_SECTORS, sectors_left
    je .L_chs_wrapped
.L_chs_next:
    decw sectors_left
    jnz .L_chs_loop
    jmp .L_stage2_loaded
.L_chs_wrapped:
    addw $0x20, dest_seg        /* 64 KiB boundary: bump segment */
    movw $0, dest_off
    jmp .L_chs_next

.L_disk_error:
    movb $'!', %al
    call serial_putc16
.L_halt16:
    cli
    hlt
    jmp .L_halt16

.L_stage2_loaded:
    movb $'2', %al
    call serial_putc16
    movb $'\n', %al
    call serial_putc16

    /* ---- A20 via the fast port-92h method ---------------------------- */
    inb $0x92, %al
    orb $0x02, %al
    andb $0xFE, %al
    outb %al, $0x92

    /* ---- Enter protected mode and jump to stage 2 -------------------- */
    cli
    lgdt gdt_ptr
    movl %cr0, %eax
    orl $1, %eax
    movl %eax, %cr0
    ljmp $0x08, $0x8000
    /* stage 2 never returns here */

    /* ---- Serial output on COM1 (115200 8n1, polled) ------------------ */
serial_init16:
    pushw %ax
    pushw %dx
    movw $0x3FB, %dx
    movb $0x80, %al             /* DLAB: access divisor latch */
    outb %al, %dx
    movw $0x3F8, %dx
    movb $1, %al                /* divisor 1 = 115200 baud */
    outb %al, %dx
    movw $0x3F9, %dx
    movb $0, %al
    outb %al, %dx
    movw $0x3FB, %dx
    movb $0x03, %al             /* 8 data bits, no parity, 1 stop bit */
    outb %al, %dx
    movw $0x3FA, %dx
    movb $0xC7, %al             /* FIFO on, clear Rx/Tx FIFOs */
    outb %al, %dx
    movw $0x3FC, %dx
    movb $0x03, %al             /* DTR + RTS */
    outb %al, %dx
    popw %dx
    popw %ax
    ret

serial_putc16:
    pushw %ax
    pushw %dx
    movw $0x3FD, %dx            /* line status register */
.L_wait_thr:
    inb %dx, %al
    testb $0x20, %al
    jz .L_wait_thr
    popw %dx
    popw %ax
    pushw %dx
    movb %al, %ah
    movw $0x3F8, %dx
    movb %ah, %al
    outb %al, %dx
    popw %dx
    ret

    /* ---- Data -------------------------------------------------------- */
boot_drive:
    .byte 0
sectors_per_track:
    .byte 0
heads:
    .byte 0
cyl_now:
    .byte 0
e820_written:
    .word 0
lba_now:
    .word 1
sectors_left:
    .word 0
dest_seg:
    .word 0
dest_off:
    .word 0

    .align 4
dap:                            /* BIOS extended-read packet */
    .byte 0x10                  /* packet size */
    .byte 0                     /* reserved */
    .word STAGE2_SECTORS        /* sectors to read */
    .word 0x0000                /* buffer offset */
    .word 0x0800                /* buffer segment -> physical 0x8000 */
    .quad STAGE2_LBA            /* starting LBA */

    .align 8
gdt:
    .quad 0x0000000000000000    /* null descriptor */
    .quad 0x00CF9A000000FFFF    /* 0x08: 32-bit code, base 0, 4 GiB */
    .quad 0x00CF92000000FFFF    /* 0x10: 32-bit data, base 0, 4 GiB */
gdt_end:
gdt_ptr:
    .word gdt_end - gdt - 1
    .long gdt

    .org 510
    .word 0xAA55                /* boot signature (bytes 55 AA on disk) */
