//! Interrupt Descriptor Table.

use core::arch::asm;
use core::ptr;

pub const KERNEL_CODE_SELECTOR: u16 = 0x08;
pub const EXCEPTION_COUNT: usize = 32;
pub const IRQ_COUNT: usize = 16;
pub const VECTOR_SYSCALL: u8 = 0x80;

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

impl IdtEntry {
    const fn missing() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            type_attr: 0,
            offset_mid: 0,
            offset_high: 0,
            reserved: 0,
        }
    }

    fn new(handler: u64, selector: u16, ist: u8, dpl: u8) -> Self {
        Self {
            offset_low: handler as u16,
            selector,
            ist: ist & 0x7,
            type_attr: 0x8E | ((dpl & 0x3) << 5),
            offset_mid: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            reserved: 0,
        }
    }
}

#[repr(C, packed)]
struct DescriptorPointer {
    limit: u16,
    base: u64,
}

pub const VECTOR_LAPIC_TIMER: u8 = 0x30;
pub const VECTOR_SPURIOUS: u8 = 0xFF;

extern "C" {
    static isr_stub_table: [u64; EXCEPTION_COUNT + IRQ_COUNT];
    fn isr_default();
    fn int80_stub();
    fn lapic_timer_stub();
}

// `no_mangle` keeps the table in the final image.  Without external linkage the
// optimizer is allowed to prove that the raw-pointer writes are dead and drop
// the whole array.
#[no_mangle]
pub static mut IDT: [IdtEntry; 256] = [IdtEntry::missing(); 256];

pub fn init() {
    unsafe {
        let table = ptr::addr_of!(isr_stub_table) as *const u64;
        for vector in 0..EXCEPTION_COUNT + IRQ_COUNT {
            let handler = ptr::read_volatile(table.add(vector));
            let ist = if vector == 8 { 1 } else { 0 };
            write_gate(vector as u8, IdtEntry::new(handler, KERNEL_CODE_SELECTOR, ist, 0));
        }
        for vector in EXCEPTION_COUNT + IRQ_COUNT..256 {
            let handler = isr_default as *const () as u64;
            write_gate(vector as u8, IdtEntry::new(handler, KERNEL_CODE_SELECTOR, 0, 0));
        }
        // Future syscall gate, callable from user mode.
        write_gate(
            VECTOR_SYSCALL,
            IdtEntry::new(int80_stub as *const () as u64, KERNEL_CODE_SELECTOR, 0, 3),
        );
        // Local APIC timer (BSP).  Spurious vector (0xFF) keeps the default
        // stub but is handled as a no-op in dispatch (no EOI).
        write_gate(
            VECTOR_LAPIC_TIMER,
            IdtEntry::new(lapic_timer_stub as *const () as u64, KERNEL_CODE_SELECTOR, 0, 0),
        );

        let idtr = DescriptorPointer {
            limit: (core::mem::size_of::<[IdtEntry; 256]>() - 1) as u16,
            base: ptr::addr_of!(IDT) as u64,
        };
        asm!("lidt [{}]", in(reg) &idtr, options(preserves_flags));
    }
}

unsafe fn write_gate(vector: u8, entry: IdtEntry) {
    let idt = ptr::addr_of_mut!(IDT) as *mut IdtEntry;
    // SAFETY: vector < 256 and the IDT is static storage.
    unsafe { idt.add(vector as usize).write_unaligned(entry) };
}
