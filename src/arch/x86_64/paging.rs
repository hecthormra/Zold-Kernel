//! x86_64 four-level paging.
//!
//! The bootstrap page tables created in `boot/entry.S` are reused.  New page
//! tables are allocated from the physical frame allocator and accessed through
//! the higher-half direct map.

use crate::boot::phys_to_virt;
use core::arch::asm;
use crate::memory;
use core::sync::atomic::{fence, Ordering};

pub const PAGE_SIZE: u64 = 4096;

pub const PTE_PRESENT: u64 = 1 << 0;
pub const PTE_WRITABLE: u64 = 1 << 1;
pub const PTE_USER: u64 = 1 << 2;
pub const PTE_WRITE_THROUGH: u64 = 1 << 3;
pub const PTE_CACHE_DISABLE: u64 = 1 << 4;
pub const PTE_ACCESSED: u64 = 1 << 5;
pub const PTE_DIRTY: u64 = 1 << 6;
pub const PTE_HUGE: u64 = 1 << 7;
pub const PTE_GLOBAL: u64 = 1 << 8;
pub const PTE_NO_EXECUTE: u64 = 1 << 63;

const PHYSICAL_MASK_4K: u64 = 0x000F_FFFF_FFFF_F000;
const PHYSICAL_MASK_2M: u64 = 0x000F_FFFF_FFE0_0000;
const PHYSICAL_MASK_1G: u64 = 0x000F_FFFF_C000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageTableError {
    InvalidAddress,
    AlreadyMapped,
    NotMapped,
    AlreadyHuge,
    OutOfMemory,
}

/// Map one 4 KiB page.  Missing intermediate tables are allocated on demand.
pub fn map_page(virt: u64, phys: u64, flags: u64) -> Result<(), PageTableError> {
    if virt % PAGE_SIZE != 0 || phys % PAGE_SIZE != 0 || phys >= memory::frame::MAX_PHYSICAL_ADDRESS {
        return Err(PageTableError::InvalidAddress);
    }

    let pml4 = read_cr3() & PHYSICAL_MASK_4K;
    let pml4e = entry(pml4, pml4_index(virt));
    let pdpt = ensure_table(pml4e, flags)?;
    let pdpte = entry(pdpt, pdpt_index(virt));
    if unsafe { read_entry(pdpte) } & (PTE_PRESENT | PTE_HUGE) == (PTE_PRESENT | PTE_HUGE) {
        return Err(PageTableError::AlreadyHuge);
    }
    let pd = ensure_table(pdpte, flags)?;
    let pde = entry(pd, pd_index(virt));
    if unsafe { read_entry(pde) } & (PTE_PRESENT | PTE_HUGE) == (PTE_PRESENT | PTE_HUGE) {
        return Err(PageTableError::AlreadyHuge);
    }
    let pt = ensure_table(pde, flags)?;
    let pte = entry(pt, pt_index(virt));
    if unsafe { read_entry(pte) } & PTE_PRESENT != 0 {
        return Err(PageTableError::AlreadyMapped);
    }

    // SAFETY: `pte` points into a page table allocated by this function.
    unsafe { write_entry(pte, (phys & PHYSICAL_MASK_4K) | flags | PTE_PRESENT) };
    invalidate(virt);
    Ok(())
}

/// Remove a 4 KiB mapping and return the physical address it referred to.
pub fn unmap_page(virt: u64) -> Result<u64, PageTableError> {
    if virt % PAGE_SIZE != 0 {
        return Err(PageTableError::InvalidAddress);
    }
    let pml4 = read_cr3() & PHYSICAL_MASK_4K;
    let pml4e = unsafe { read_entry(entry(pml4, pml4_index(virt))) };
    if pml4e & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    let pdpte = unsafe { read_entry(entry(pml4e & PHYSICAL_MASK_4K, pdpt_index(virt))) };
    if pdpte & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    if pdpte & PTE_HUGE != 0 {
        return Err(PageTableError::AlreadyHuge);
    }
    let pde = unsafe { read_entry(entry(pdpte & PHYSICAL_MASK_4K, pd_index(virt))) };
    if pde & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    if pde & PTE_HUGE != 0 {
        return Err(PageTableError::AlreadyHuge);
    }
    let pte_ptr = entry(pde & PHYSICAL_MASK_4K, pt_index(virt));
    let pte = unsafe { read_entry(pte_ptr) };
    if pte & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    // SAFETY: `pte_ptr` points into an existing page table.
    unsafe { write_entry(pte_ptr, 0) };
    invalidate(virt);
    Ok(pte & PHYSICAL_MASK_4K)
}

/// Translate a virtual address using the current page tables.
pub fn translate(virt: u64) -> Option<u64> {
    let pml4 = read_cr3() & PHYSICAL_MASK_4K;
    let pml4e = unsafe { read_entry(entry(pml4, pml4_index(virt))) };
    if pml4e & PTE_PRESENT == 0 {
        return None;
    }
    let pdpte = unsafe { read_entry(entry(pml4e & PHYSICAL_MASK_4K, pdpt_index(virt))) };
    if pdpte & PTE_PRESENT == 0 {
        return None;
    }
    if pdpte & PTE_HUGE != 0 {
        return Some((pdpte & PHYSICAL_MASK_1G) + (virt & 0x3FFF_FFFF));
    }
    let pde = unsafe { read_entry(entry(pdpte & PHYSICAL_MASK_4K, pd_index(virt))) };
    if pde & PTE_PRESENT == 0 {
        return None;
    }
    if pde & PTE_HUGE != 0 {
        return Some((pde & PHYSICAL_MASK_2M) + (virt & 0x1F_FFFF));
    }
    let pte = unsafe { read_entry(entry(pde & PHYSICAL_MASK_4K, pt_index(virt))) };
    if pte & PTE_PRESENT == 0 {
        return None;
    }
    Some((pte & PHYSICAL_MASK_4K) + (virt & 0xFFF))
}

/// Translate a user virtual address, requiring `PTE_USER` on every level.
///
/// The returned value includes the offset within the page.  This is the
/// primitive used by the Linux ABI layer to validate `copy_from_user` and
/// `copy_to_user` without enabling SMAP.
pub fn translate_user(virt: u64) -> Option<u64> {
    if virt >= 0x0000_8000_0000_0000 {
        return None;
    }
    let pml4 = read_cr3() & PHYSICAL_MASK_4K;
    let pml4e = unsafe { read_entry(entry(pml4, pml4_index(virt))) };
    if pml4e & (PTE_PRESENT | PTE_USER) != (PTE_PRESENT | PTE_USER) {
        return None;
    }
    let pdpte = unsafe { read_entry(entry(pml4e & PHYSICAL_MASK_4K, pdpt_index(virt))) };
    if pdpte & (PTE_PRESENT | PTE_USER) != (PTE_PRESENT | PTE_USER) {
        return None;
    }
    if pdpte & PTE_HUGE != 0 {
        return Some((pdpte & PHYSICAL_MASK_1G) + (virt & 0x3FFF_FFFF));
    }
    let pde = unsafe { read_entry(entry(pdpte & PHYSICAL_MASK_4K, pd_index(virt))) };
    if pde & (PTE_PRESENT | PTE_USER) != (PTE_PRESENT | PTE_USER) {
        return None;
    }
    if pde & PTE_HUGE != 0 {
        return Some((pde & PHYSICAL_MASK_2M) + (virt & 0x1F_FFFF));
    }
    let pte = unsafe { read_entry(entry(pde & PHYSICAL_MASK_4K, pt_index(virt))) };
    if pte & (PTE_PRESENT | PTE_USER) != (PTE_PRESENT | PTE_USER) {
        return None;
    }
    Some((pte & PHYSICAL_MASK_4K) + (virt & 0xFFF))
}

/// Drop the low identity map.  The kernel and all data remain reachable through
/// the higher-half direct map.
pub fn remove_identity_map() {
    let pml4 = read_cr3() & PHYSICAL_MASK_4K;
    let pml4e = entry(pml4, 0);
    // SAFETY: PML4 entry zero exists and the table is kernel-owned.
    unsafe { write_entry(pml4e, 0) };
    flush_tlb();
}

pub fn direct_map_active() -> bool {
    translate(phys_to_virt(0x1000)).is_some()
}

pub fn read_cr3() -> u64 {
    let value: u64;
    // SAFETY: reading CR3 is side-effect free.
    unsafe { asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

fn ensure_table(entry_ptr: *mut u64, flags: u64) -> Result<u64, PageTableError> {
    let value = unsafe { read_entry(entry_ptr) };
    if value & PTE_PRESENT != 0 {
        if value & PTE_HUGE != 0 {
            return Err(PageTableError::AlreadyHuge);
        }
        return Ok(value & PHYSICAL_MASK_4K);
    }

    let frame = memory::allocate_frame().ok_or(PageTableError::OutOfMemory)?;
    let table = frame.start_address();
    // SAFETY: the frame is exclusively ours and direct-mapped.
    unsafe { core::ptr::write_bytes(phys_to_virt(table) as *mut u8, 0, PAGE_SIZE as usize) };
    let mut value = table | PTE_PRESENT | PTE_WRITABLE;
    if flags & PTE_USER != 0 {
        value |= PTE_USER;
    }
    // SAFETY: `entry_ptr` belongs to the parent page table.
    unsafe { write_entry(entry_ptr, value) };
    Ok(table)
}

#[inline]
fn entry(table: u64, index: usize) -> *mut u64 {
    // SAFETY: callers only pass physical addresses of page tables that are
    // within the direct map.
    unsafe { (phys_to_virt(table) as *mut u64).add(index) }
}

#[inline]
unsafe fn read_entry(ptr: *mut u64) -> u64 {
    // SAFETY: the caller guarantees `ptr` points to a page-table entry.
    unsafe { core::ptr::read_volatile(ptr) }
}

#[inline]
unsafe fn write_entry(ptr: *mut u64, value: u64) {
    // SAFETY: the caller guarantees `ptr` points to a page-table entry.
    unsafe { core::ptr::write_volatile(ptr, value) };
}

#[inline]
fn invalidate(virt: u64) {
    // SAFETY: invlpg only affects the TLB entry for `virt`.
    unsafe { asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags)) };
}

fn flush_tlb() {
    // SAFETY: reloading CR3 flushes non-global TLB entries.
    unsafe { asm!("mov cr3, {}", in(reg) read_cr3(), options(nostack, preserves_flags)) };
    fence(Ordering::SeqCst);
}

#[inline]
pub const fn pml4_index(virt: u64) -> usize {
    ((virt >> 39) & 0x1FF) as usize
}

#[inline]
pub const fn pdpt_index(virt: u64) -> usize {
    ((virt >> 30) & 0x1FF) as usize
}

#[inline]
pub const fn pd_index(virt: u64) -> usize {
    ((virt >> 21) & 0x1FF) as usize
}

#[inline]
pub const fn pt_index(virt: u64) -> usize {
    ((virt >> 12) & 0x1FF) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boot::KERNEL_VMA;

    #[test]
    fn direct_map_uses_pml4_slot_256() {
        assert_eq!(pml4_index(KERNEL_VMA), 256);
        assert_eq!(pml4_index(KERNEL_VMA + 0x200000), 256);
    }

    #[test]
    fn heap_region_is_outside_direct_map() {
        assert_eq!(pml4_index(crate::memory::heap::HEAP_BASE), 0x180);
        assert_ne!(
            pml4_index(crate::memory::heap::HEAP_BASE),
            pml4_index(KERNEL_VMA)
        );
    }

    #[test]
    fn indices_match_canonical_layout() {
        assert_eq!(pml4_index(0xFFFF_FFFF_FFFF_F000), 511);
        assert_eq!(pdpt_index(0xFFFF_FFFF_FFFF_F000), 511);
        assert_eq!(pd_index(0xFFFF_FFFF_FFFF_F000), 511);
        assert_eq!(pt_index(0xFFFF_FFFF_FFFF_F000), 511);
    }
}
