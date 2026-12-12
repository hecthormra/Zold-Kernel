//! Global Descriptor Table and Task State Segment.
//!
//! A 64-bit kernel still needs a GDT for the TSS and for future user segments.
//! The TSS supplies RSP0 (user -> kernel transitions) and IST1 (double fault).

use core::arch::asm;
use core::mem::size_of;
use core::ptr;

const GDT_ENTRIES: usize = 7;

pub const KERNEL_CODE_SELECTOR: u16 = 0x08;
pub const KERNEL_DATA_SELECTOR: u16 = 0x10;
pub const USER_CODE_SELECTOR: u16 = 0x18;
pub const USER_DATA_SELECTOR: u16 = 0x20;
pub const TSS_SELECTOR: u16 = 0x28;

const STACK_SIZE: usize = 32 * 1024;

#[repr(align(16))]
struct Stack([u8; STACK_SIZE]);

static mut KERNEL_STACK: Stack = Stack([0; STACK_SIZE]);
static mut DOUBLE_FAULT_STACK: Stack = Stack([0; STACK_SIZE]);

#[repr(C, packed)]
struct Tss {
    reserved1: u32,
    rsp0: u64,
    rsp1: u64,
    rsp2: u64,
    reserved2: u64,
    ist1: u64,
    ist2: u64,
    ist3: u64,
    ist4: u64,
    ist5: u64,
    ist6: u64,
    ist7: u64,
    reserved3: u64,
    reserved4: u16,
    iomap_base: u16,
}

static mut TSS: Tss = Tss {
    reserved1: 0,
    rsp0: 0,
    rsp1: 0,
    rsp2: 0,
    reserved2: 0,
    ist1: 0,
    ist2: 0,
    ist3: 0,
    ist4: 0,
    ist5: 0,
    ist6: 0,
    ist7: 0,
    reserved3: 0,
    reserved4: 0,
    iomap_base: 0,
};

static mut GDT: [u64; GDT_ENTRIES] = [0; GDT_ENTRIES];

#[repr(C, packed)]
struct DescriptorPointer {
    limit: u16,
    base: u64,
}

pub fn init() {
    let kernel_stack = stack_top(ptr::addr_of!(KERNEL_STACK) as u64);
    let double_fault_stack = stack_top(ptr::addr_of!(DOUBLE_FAULT_STACK) as u64);

    unsafe {
        let tss = ptr::addr_of_mut!(TSS);
        ptr::addr_of_mut!((*tss).rsp0).write_unaligned(kernel_stack);
        ptr::addr_of_mut!((*tss).ist1).write_unaligned(double_fault_stack);
        ptr::addr_of_mut!((*tss).iomap_base).write_unaligned(size_of::<Tss>() as u16);

        let tss_base = tss as u64;
        let tss_limit = (size_of::<Tss>() - 1) as u32;
        let (tss_low, tss_high) = tss_descriptor(tss_base, tss_limit);

        let gdt = ptr::addr_of_mut!(GDT) as *mut u64;
        gdt.add(0).write(0);
        gdt.add(1).write(0x00AF_9A00_0000_FFFF); // kernel code, DPL0
        gdt.add(2).write(0x00CF_9200_0000_FFFF); // kernel data, DPL0
        gdt.add(3).write(0x00AF_FA00_0000_FFFF); // user code, DPL3
        gdt.add(4).write(0x00CF_F200_0000_FFFF); // user data, DPL3
        gdt.add(5).write(tss_low);
        gdt.add(6).write(tss_high);

        let gdtr = DescriptorPointer {
            limit: (GDT_ENTRIES * 8 - 1) as u16,
            base: ptr::addr_of!(GDT) as u64,
        };
        asm!("lgdt [{}]", in(reg) &gdtr, options(preserves_flags));

        // Reload CS with a far return and the data segments directly.
        let mut scratch: u64;
        asm!(
            "push 0x08",
            "lea {tmp}, [rip + 2f]",
            "push {tmp}",
            "retfq",
            "2:",
            "mov ax, 0x10",
            "mov ds, ax",
            "mov es, ax",
            "mov fs, ax",
            "mov gs, ax",
            "mov ss, ax",
            tmp = out(reg) scratch,
            options(preserves_flags),
        );
        let _ = scratch;

        // Load the TSS.  #TS would fire on the next privilege transition if
        // this step were omitted.
        asm!("ltr ax", in("ax") TSS_SELECTOR, options(nomem, nostack, preserves_flags));
    }
}

/// Update RSP0 for the next user -> kernel transition.
pub fn set_kernel_stack(top: u64) {
    unsafe {
        let tss = ptr::addr_of_mut!(TSS);
        ptr::addr_of_mut!((*tss).rsp0).write_unaligned(top);
    }
}

pub fn kernel_stack_top() -> u64 {
    stack_top(ptr::addr_of!(KERNEL_STACK) as u64)
}

fn tss_descriptor(base: u64, limit: u32) -> (u64, u64) {
    let mut low = 0u64;
    low |= (limit as u64) & 0xFFFF;
    low |= (base & 0x00FF_FFFF) << 16;
    low |= 0x89u64 << 40; // present, DPL0, available 64-bit TSS
    low |= ((limit as u64 >> 16) & 0xF) << 48;
    low |= ((base >> 24) & 0xFF) << 56;
    let high = (base >> 32) & 0xFFFF_FFFF;
    (low, high)
}

fn stack_top(base: u64) -> u64 {
    (base + STACK_SIZE as u64) & !0xF
}
