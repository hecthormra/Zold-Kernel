/* zold-loader stage 2: 32-bit protected-mode loader (flat, no paging).
 *
 * Stage 1 hands over in protected mode with flat code/data segments and
 * the E820 RAM map at physical 0x1000 (entry count at 0x0FFC).  Stage 2:
 *   1. reads the loader config sector (LBA 64) written by the image
 *      builder with the kernel/initramfs locations,
 *   2. ATA PIO-reads the kernel ELF to a scratch buffer at 16 MiB and
 *      copies each PT_LOAD segment to its physical address (zeroing BSS),
 *   3. ATA PIO-reads the initramfs tar to 32 MiB,
 *   4. builds a Multiboot2 information structure at 0x3000 (cmdline,
 *      loader name, module, basic meminfo, memory map from E820),
 *   5. jumps to the kernel ELF entry with EAX = Multiboot2 magic and
 *      EBX = 0x3000, exactly the hand-off GRUB performs, so the kernel
 *      itself is unchanged.
 *
 * Disk layout (512-byte sectors):
 *   LBA 0      stage 1 (MBR)
 *   LBA 1..63  stage 2 (this file, flat-linked at 0x8000)
 *   LBA 64     config sector: "ZLD1", kernel_lba, kernel_sectors,
 *              initramfs_lba, initramfs_sectors, initramfs_bytes,
 *              kernel_bytes (little-endian u32 each)
 *   LBA 65..   kernel ELF file, then the initramfs tar, sector-aligned.
 */

    .code32
    .text
    .globl stage2_entry

    .equ CONFIG_ADDR,       0x0500
    .equ E820_COUNT_ADDR,   0x0FFC
    .equ E820_ADDR,         0x1000
    .equ MB_ADDR,           0x3000
    .equ STACK_TOP,         0x5000
    .equ SCRATCH_ADDR,      0x01000000
    .equ INIT_ADDR,         0x02000000
    .equ KERNEL_MIN_PHYS,   0x00100000
    .equ MAX_IMAGE_BYTES,   0x00F00000
    .equ MB2_MAGIC,         0x36D76289
#ifndef CONFIG_LBA
    .equ CONFIG_LBA,        64
#endif

stage2_entry:
    movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movl $STACK_TOP, %esp
    cld
    call serial_init
    movl $msg_stage2, %esi
    call serial_puts

    /* ---- Read and validate the config sector -------------------------- */
    movl $CONFIG_LBA, %eax
    movl $1, %ecx
    movl $CONFIG_ADDR, %edi
    call ata_read_sectors
    cmpl $0x31444C5A, CONFIG_ADDR        /* 'ZLD1' little-endian */
    jne .Ldie_bad_config
    movl CONFIG_ADDR+4, %eax
    movl %eax, cfg_kernel_lba
    movl CONFIG_ADDR+8, %eax
    movl %eax, cfg_kernel_sectors
    movl CONFIG_ADDR+12, %eax
    movl %eax, cfg_init_lba
    movl CONFIG_ADDR+16, %eax
    movl %eax, cfg_init_sectors
    movl CONFIG_ADDR+20, %eax
    movl %eax, cfg_init_bytes
    movl CONFIG_ADDR+24, %eax
    movl %eax, cfg_kernel_bytes

    movl cfg_kernel_sectors, %eax
    shll $9, %eax
    cmpl %eax, cfg_kernel_bytes
    ja .Ldie_bad_config
    cmpl $MAX_IMAGE_BYTES, cfg_kernel_bytes
    ja .Ldie_bad_config
    movl cfg_init_sectors, %eax
    shll $9, %eax
    cmpl %eax, cfg_init_bytes
    ja .Ldie_bad_config
    cmpl $MAX_IMAGE_BYTES, cfg_init_bytes
    ja .Ldie_bad_config
    cmpl $0, cfg_kernel_bytes
    je .Ldie_bad_config

    /* ---- Read the kernel ELF into the scratch buffer ------------------ */
    movl $msg_kernel, %esi
    call serial_puts
    movl cfg_kernel_lba, %eax
    movl cfg_kernel_sectors, %ecx
    movl $SCRATCH_ADDR, %edi
    call ata_read_sectors

    /* ---- Validate ELF header ------------------------------------------ */
    cmpl $0x464C457F, SCRATCH_ADDR       /* '\x7fELF' */
    jne .Ldie_bad_elf
    movb SCRATCH_ADDR+4, %al             /* ELFCLASS64 */
    cmpb $2, %al
    jne .Ldie_bad_elf
    movzwl SCRATCH_ADDR+18, %eax         /* e_machine */
    cmpw $0x3E, %ax                      /* EM_X86_64 */
    jne .Ldie_bad_elf
    movl SCRATCH_ADDR+24, %eax           /* e_entry */
    movl %eax, kernel_entry
    cmpl $0, SCRATCH_ADDR+28             /* e_entry high dword */
    jne .Ldie_bad_elf
    movl SCRATCH_ADDR+32, %eax           /* e_phoff */
    movl %eax, elf_phoff
    movzwl SCRATCH_ADDR+54, %eax         /* e_phentsize */
    cmpl $56, %eax
    jb .Ldie_bad_elf
    movl %eax, elf_phentsize
    movzwl SCRATCH_ADDR+56, %eax         /* e_phnum */
    movl %eax, elf_phnum
    cmpl $0, kernel_entry
    je .Ldie_bad_elf

    /* ---- Usable RAM must cover scratch (16 MiB) + initramfs (32 MiB) -- */
    call compute_usable_kib              /* EAX = usable KiB */
    movl %eax, mem_upper_kib
    movl $msg_usable, %esi
    call serial_puts
    movl mem_upper_kib, %eax
    call serial_puthex32
    movb $'\n', %al
    call serial_putc
    movl $msg_e820count, %esi
    call serial_puts
    movl E820_COUNT_ADDR, %eax
    call serial_puthex32
    movb $'\n', %al
    call serial_putc
    movl mem_upper_kib, %eax
    cmpl $49152, %eax                    /* < 48 MiB cannot hold our buffers */
    jb .Ldie_low_ram

    /* ---- Copy PT_LOAD segments to their physical addresses ------------ */
    movl $msg_segments, %esi
    call serial_puts
    movl $0, seg_index
.L_seg_loop:
    movl seg_index, %eax
    cmpl elf_phnum, %eax
    jae .L_seg_done
    imull elf_phentsize, %eax
    addl elf_phoff, %eax
    addl $SCRATCH_ADDR, %eax
    movl %eax, ph_ptr
    cmpl $1, (%eax)                      /* p_type == PT_LOAD */
    jne .L_seg_next
    movl 32(%eax), %ebx                  /* p_filesz */
    movl 40(%eax), %ecx                  /* p_memsz */
    cmpl %ecx, %ebx
    ja .Ldie_bad_segment                 /* filesz > memsz */
    movl 24(%eax), %edi                  /* p_paddr */
    cmpl $KERNEL_MIN_PHYS, %edi
    jb .Ldie_bad_segment
    movl %edi, %edx
    addl %ecx, %edx                      /* segment end */
    jb .Ldie_bad_segment                 /* address overflow */
    cmpl $SCRATCH_ADDR, %edx
    jae .Ldie_bad_segment                /* would overwrite the scratch ELF */
    movl 8(%eax), %esi                   /* p_offset */
    addl %ebx, %esi
    cmpl cfg_kernel_bytes, %esi
    ja .Ldie_bad_segment_file            /* segment runs past the ELF file */
    movl 8(%eax), %esi
    addl $SCRATCH_ADDR, %esi
    movl %ebx, %ecx
    call memcpy_regs                     /* src=ESI dst=EDI len=ECX */
    movl ph_ptr, %eax
    movl 24(%eax), %edi
    addl 32(%eax), %edi                  /* dst = paddr + filesz */
    movl 40(%eax), %ecx
    subl 32(%eax), %ecx                   /* BSS size */
    movb $0, %al
    call memset_regs
.L_seg_next:
    incl seg_index
    jmp .L_seg_loop
.L_seg_done:

    /* ---- Read the initramfs tar to 32 MiB ------------------------------ */
    movl $msg_initramfs, %esi
    call serial_puts
    movl cfg_init_lba, %eax
    movl cfg_init_sectors, %ecx
    movl $INIT_ADDR, %edi
    call ata_read_sectors

    /* ---- Build the Multiboot2 information structure -------------------- */
    movl $msg_multiboot, %esi
    call serial_puts
    call build_multiboot_info

    /* ---- Hand off to the kernel ---------------------------------------- */
    movl $msg_jumping, %esi
    call serial_puts
    cli
    movl $MB2_MAGIC, %eax
    movl $MB_ADDR, %ebx
    jmp *kernel_entry
    /* the kernel never returns here */

.Ldie_bad_config:
    movl $0xC0F16, %eax
    jmp die
.Ldie_bad_elf:
    movl $0xE17F, %eax
    jmp die
.Ldie_bad_segment:
    movl $0x5E61, %eax
    jmp die
.Ldie_bad_segment_file:
    movl $0x5E62, %eax
    jmp die
.Ldie_low_ram:
    movl $0x1A1, %eax
    jmp die

/* ----------------------------------------------------------------------- */
/* die: EAX = error code.  Prints "[zold-loader] fatal E<code>" and halts. */
/* ----------------------------------------------------------------------- */
die:
    pushl %eax
    movl $msg_fatal, %esi
    call serial_puts
    popl %eax
    call serial_puthex32
    movb $'\n', %al
    call serial_putc
.L_die_halt:
    cli
    hlt
    jmp .L_die_halt

/* ----------------------------------------------------------------------- */
/* compute_usable_kib: sum E820 type-1 lengths.  Returns EAX = KiB.        */
/* ----------------------------------------------------------------------- */
compute_usable_kib:
    pushl %ebx
    pushl %esi
    pushl %ecx
    xorl %eax, %eax
    xorl %edx, %edx
    movl $E820_ADDR, %esi
    movl E820_COUNT_ADDR, %ecx
    testl %ecx, %ecx
    jz .L_usable_done
.L_usable_loop:
    cmpl $1, 16(%esi)                    /* type 1 = usable RAM */
    jne .L_usable_next
    addl 8(%esi), %eax
    adcl 12(%esi), %edx
.L_usable_next:
    addl $20, %esi
    decl %ecx
    jnz .L_usable_loop
.L_usable_done:
    shrdl $10, %edx, %eax                /* bytes -> KiB (low 32 bits) */
    popl %ecx
    popl %esi
    popl %ebx
    ret

/* ----------------------------------------------------------------------- */
/* build_multiboot_info: writes the MB2 info block at MB_ADDR.             */
/* ----------------------------------------------------------------------- */
build_multiboot_info:
    pushl %ebx
    pushl %esi
    pushl %edi
    /* zero the 4 KiB block */
    movl $MB_ADDR, %edi
    movl $4096, %ecx
    movb $0, %al
    call memset_regs
    movl $0, MB_ADDR                     /* total_size placeholder */
    movl $0, MB_ADDR+4                   /* reserved */
    movl $(MB_ADDR+8), mb_cursor

    /* tag 1: cmdline "zold-loader" */
    movl $1, %eax
    movl $cmdline_str, %esi
    movl $12, %ecx
    call mb_tag_string

    /* tag 2: bootloader name "zold-loader 0.1.0" */
    movl $2, %eax
    movl $loader_name_str, %esi
    movl $18, %ecx
    call mb_tag_string

    /* tag 3: module (the initramfs tar at INIT_ADDR) */
    call mb_align
    movl mb_cursor, %eax
    movl %eax, tag_start
    movl $3, %eax
    call mb_store32
    movl $30, %eax                       /* 8 hdr + 8 fixed (start/end) + 14 string */
    call mb_store32
    movl $INIT_ADDR, %eax
    call mb_store32
    movl cfg_init_bytes, %eax
    addl $INIT_ADDR, %eax
    call mb_store32
    movl $module_name_str, %esi
    movl $14, %ecx
    movl mb_cursor, %edi
    call memcpy_regs
    movl %edi, mb_cursor
    call mb_align

    /* tag 4: basic memory info */
    call mb_align
    movl $4, %eax
    call mb_store32
    movl $16, %eax
    call mb_store32
    movl $640, %eax
    call mb_store32
    movl mem_upper_kib, %eax
    call mb_store32

    /* tag 6: memory map, translated from the E820 entries */
    call mb_align
    movl mb_cursor, %eax
    movl %eax, tag_start
    movl $6, %eax
    call mb_store32
    movl $24, %eax                       /* placeholder, patched below */
    call mb_store32
    movl $24, %eax                       /* entry_size */
    call mb_store32
    movl $1, %eax                        /* entry_version */
    call mb_store32
    movl $E820_ADDR, %esi
    movl E820_COUNT_ADDR, %ecx
    testl %ecx, %ecx
    jz .L_mb_mmap_done
    movl mb_cursor, %edi
.L_mb_mmap_loop:
    movl 0(%esi), %eax
    movl %eax, 0(%edi)
    movl 4(%esi), %eax
    movl %eax, 4(%edi)
    movl 8(%esi), %eax
    movl %eax, 8(%edi)
    movl 12(%esi), %eax
    movl %eax, 12(%edi)
    movl 16(%esi), %eax
    movl %eax, 16(%edi)
    movl $0, 20(%edi)                    /* reserved */
    addl $20, %esi
    addl $24, %edi
    decl %ecx
    jnz .L_mb_mmap_loop
    movl %edi, mb_cursor
.L_mb_mmap_done:
    movl mb_cursor, %eax
    subl tag_start, %eax
    movl tag_start, %edi
    movl %eax, 4(%edi)                   /* patch tag size */

    /* end tag */
    call mb_align
    movl $0, %eax
    call mb_store32
    movl $8, %eax
    call mb_store32

    /* patch total_size */
    movl mb_cursor, %eax
    subl $MB_ADDR, %eax
    cmpl $4096, %eax
    ja .L_mb_too_big
    movl %eax, MB_ADDR
    popl %edi
    popl %esi
    popl %ebx
    ret
.L_mb_too_big:
    movl $0x12B, %eax
    jmp die

mb_align:
    movl mb_cursor, %eax
    addl $7, %eax
    andl $-8, %eax
    movl %eax, mb_cursor
    ret

/* mb_store32: EAX -> dword at mb_cursor, cursor += 4.  Clobbers EDI. */
mb_store32:
    movl mb_cursor, %edi
    movl %eax, (%edi)
    addl $4, mb_cursor
    ret

/* mb_tag_string: EAX=type, ESI=bytes, ECX=len (incl. NUL). */
mb_tag_string:
    pushl %ebx
    pushl %esi
    pushl %ecx
    movl %eax, %ebx
    call mb_align
    movl mb_cursor, %eax
    movl %eax, tag_start
    movl %ebx, %eax
    call mb_store32
    popl %ecx
    leal 8(%ecx), %eax
    pushl %ecx
    call mb_store32
    popl %ecx
    popl %esi
    movl mb_cursor, %edi
    call memcpy_regs
    movl %edi, mb_cursor
    call mb_align
    popl %ebx
    ret

/* ----------------------------------------------------------------------- */
/* memcpy_regs: ESI=src EDI=dst ECX=len.  Clobbers ESI/EDI/ECX.            */
/* memset_regs: EDI=dst ECX=len AL=byte.  Clobbers EDI/ECX.                */
/* ----------------------------------------------------------------------- */
memcpy_regs:
    rep movsb
    ret

memset_regs:
    rep stosb
    ret

/* ----------------------------------------------------------------------- */
/* ata_read_sectors: EAX=LBA (LBA28), ECX=count, EDI=destination phys.     */
/* Primary-master ATA PIO reads.  Dies on controller error/timeout.        */
/* ----------------------------------------------------------------------- */
ata_read_sectors:
    pushl %ebx
    pushl %esi
    pushl %ebp
    movl %eax, %ebx                      /* remaining LBA */
    movl %ecx, %ebp                      /* sectors remaining */
    movl %edi, %esi                      /* destination cursor */
    testl %ebp, %ebp
    jz .L_ata_done
.L_ata_sector:
    /* drive/head: master, LBA mode, bits 24..27 of the LBA */
    movl %ebx, %eax
    shrl $24, %eax
    orb $0xE0, %al
    movl $0x1F6, %edx
    outb %al, %dx
    movb $1, %al
    movl $0x1F2, %edx
    outb %al, %dx                        /* sector count */
    movb %bl, %al
    movl $0x1F3, %edx
    outb %al, %dx                        /* LBA bits 0..7 */
    movb %bh, %al
    movl $0x1F4, %edx
    outb %al, %dx                        /* LBA bits 8..15 */
    movl %ebx, %eax
    shrl $16, %eax
    movl $0x1F5, %edx
    outb %al, %dx                        /* LBA bits 16..23 */
    movb $0x20, %al
    movl $0x1F7, %edx
    outb %al, %dx                        /* READ SECTORS */
    /* poll: BSY clear and DRQ set, ERR (bit 0) is fatal */
    movl $0x200000, %edi
    movl $0x1F7, %edx
.L_ata_poll:
    inb %dx, %al
    testb $0x01, %al
    jnz .L_ata_error
    testb $0x80, %al
    jnz .L_ata_retry
    testb $0x40, %al
    jnz .L_ata_ready
.L_ata_retry:
    decl %edi
    jnz .L_ata_poll
    jmp .L_ata_error
.L_ata_ready:
    movl $0x1F0, %edx
    movl %esi, %edi
    movl $256, %ecx
    rep insw
    addl $512, %esi
    incl %ebx
    decl %ebp
    jnz .L_ata_sector
.L_ata_done:
    popl %ebp
    popl %esi
    popl %ebx
    ret
.L_ata_error:
    movl $0xA7A, %eax
    jmp die

/* ----------------------------------------------------------------------- */
/* COM1 serial output (115200 8n1, polled).                                */
/* ----------------------------------------------------------------------- */
serial_init:
    pushl %eax
    pushl %edx
    movb $0x80, %al
    movl $0x3FB, %edx
    outb %al, %dx                        /* DLAB */
    movb $1, %al
    movl $0x3F8, %edx
    outb %al, %dx                        /* divisor low = 115200 baud */
    movb $0, %al
    movl $0x3F9, %edx
    outb %al, %dx
    movb $0x03, %al
    movl $0x3FB, %edx
    outb %al, %dx                        /* 8n1 */
    movb $0xC7, %al
    movl $0x3FA, %edx
    outb %al, %dx                        /* FIFO on, cleared */
    movb $0x03, %al
    movl $0x3FC, %edx
    outb %al, %dx                        /* DTR + RTS */
    popl %edx
    popl %eax
    ret

/* serial_putc: AL = char.  Clobbers EAX/EDX only (preserved internally). */
serial_putc:
    pushl %eax
    pushl %edx
.L_sc_wait:
    movl $0x3FD, %edx
    inb %dx, %al
    testb $0x20, %al
    jz .L_sc_wait
    popl %edx
    popl %eax
    pushl %edx
    movb %al, %ah
    movl $0x3F8, %edx
    movb %ah, %al
    outb %al, %dx
    popl %edx
    ret

/* serial_puts: ESI = NUL-terminated string. */
serial_puts:
    pushl %eax
    pushl %esi
.L_sp_loop:
    lodsb
    testb %al, %al
    jz .L_sp_done
    call serial_putc
    jmp .L_sp_loop
.L_sp_done:
    popl %esi
    popl %eax
    ret

/* serial_puthex32: EAX = value, prints 8 lowercase hex digits. */
serial_puthex32:
    pushl %ebx
    pushl %ecx
    movl %eax, %ebx
    movl $8, %ecx
.L_ph_loop:
    movl %ebx, %eax
    shrl $28, %eax
    andl $15, %eax
    cmpb $10, %al
    jb .L_ph_digit
    addb $('a' - 10), %al
    jmp .L_ph_out
.L_ph_digit:
    addb $'0', %al
.L_ph_out:
    call serial_putc
    shll $4, %ebx
    decl %ecx
    jnz .L_ph_loop
    popl %ecx
    popl %ebx
    ret

    .section .rodata
msg_stage2:
    .asciz "[zold-loader] stage 2: reading configuration\n"
msg_kernel:
    .asciz "[zold-loader] reading kernel ELF\n"
msg_segments:
    .asciz "[zold-loader] copying kernel segments\n"
msg_initramfs:
    .asciz "[zold-loader] reading initramfs\n"
msg_multiboot:
    .asciz "[zold-loader] building Multiboot2 info (E820)\n"
msg_jumping:
    .asciz "[zold-loader] jumping to kernel entry\n"
msg_fatal:
    .asciz "[zold-loader] fatal E"
msg_usable:
    .asciz "[zold-loader] usable RAM KiB: 0x"
msg_e820count:
    .asciz "[zold-loader] E820 entries: 0x"
cmdline_str:
    .asciz "zold-loader"
loader_name_str:
    .asciz "zold-loader 0.1.0"
module_name_str:
    .asciz "initramfs.tar"

    .section .data
kernel_entry:
    .long 0
cfg_kernel_lba:
    .long 0
cfg_kernel_sectors:
    .long 0
cfg_init_lba:
    .long 0
cfg_init_sectors:
    .long 0
cfg_init_bytes:
    .long 0
cfg_kernel_bytes:
    .long 0
elf_phoff:
    .long 0
elf_phentsize:
    .long 0
elf_phnum:
    .long 0
seg_index:
    .long 0
ph_ptr:
    .long 0
mem_upper_kib:
    .long 0
mb_cursor:
    .long 0
tag_start:
    .long 0
