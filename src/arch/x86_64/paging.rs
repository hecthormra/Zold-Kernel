//! x86_64 four-level paging.
//!
//! The bootstrap page tables created in `boot/entry.S` are reused.  New page
//! tables are allocated from the physical frame allocator and accessed through
//! the higher-half direct map.

use crate::boot::{phys_to_virt, KERNEL_VMA};
use core::arch::asm;
use crate::memory;
use core::sync::atomic::{fence, AtomicU8, AtomicU64, Ordering};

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

/// The physical address of the kernel's own PML4, saved at bring-up.
/// User processes get clones of this table so the kernel remains reachable
/// (via the direct map in PML4 slot 256) even when a user PML4 is loaded.
static KERNEL_PML4: AtomicU64 = AtomicU64::new(0);

/// Record the current CR3 as the kernel PML4.  Called once at bring-up,
/// after the direct map is fully established and the identity map removed.
pub fn init_kernel_pml4() {
    KERNEL_PML4.store(read_cr3() & PHYSICAL_MASK_4K, Ordering::SeqCst);
}

/// The kernel PML4 physical address, or 0 if not yet initialized.
pub fn kernel_pml4() -> u64 {
    KERNEL_PML4.load(Ordering::SeqCst)
}

/// Load `pml4` into CR3 (which implicitly flushes non-global TLB entries).
pub fn write_cr3(pml4: u64) {
    // SAFETY: writing CR3 only changes the active page-table base.
    unsafe { asm!("mov cr3, {}", in(reg) pml4, options(nostack, preserves_flags)) };
    fence(Ordering::SeqCst);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageTableError {
    InvalidAddress,
    AlreadyMapped,
    NotMapped,
    AlreadyHuge,
    UnsupportedHuge,
    OutOfMemory,
}

/// Map one 4 KiB page in the current page tables (`read_cr3()`).
pub fn map_page(virt: u64, phys: u64, flags: u64) -> Result<(), PageTableError> {
    map_page_in(virt, phys, flags, read_cr3())
}

/// Map one 4 KiB page in the page tables rooted at `pml4`.  Missing
/// intermediate tables are allocated on demand.
pub fn map_page_in(virt: u64, phys: u64, flags: u64, pml4: u64) -> Result<(), PageTableError> {
    if virt % PAGE_SIZE != 0 || phys % PAGE_SIZE != 0 || phys >= memory::frame::MAX_PHYSICAL_ADDRESS {
        return Err(PageTableError::InvalidAddress);
    }

    let pml4e = entry_in(pml4, pml4_index(virt));
    let pdpt = ensure_table_in(pml4e, flags)?;
    let pdpte = entry_in(pdpt, pdpt_index(virt));
    if unsafe { read_entry(pdpte) } & (PTE_PRESENT | PTE_HUGE) == (PTE_PRESENT | PTE_HUGE) {
        return Err(PageTableError::AlreadyHuge);
    }
    let pd = ensure_table_in(pdpte, flags)?;
    let pde = entry_in(pd, pd_index(virt));
    if unsafe { read_entry(pde) } & (PTE_PRESENT | PTE_HUGE) == (PTE_PRESENT | PTE_HUGE) {
        return Err(PageTableError::AlreadyHuge);
    }
    let pt = ensure_table_in(pde, flags)?;
    let pte = entry_in(pt, pt_index(virt));
    if unsafe { read_entry(pte) } & PTE_PRESENT != 0 {
        return Err(PageTableError::AlreadyMapped);
    }

    // SAFETY: `pte` points into a page table allocated by this function.
    unsafe { write_entry(pte, (phys & PHYSICAL_MASK_4K) | flags | PTE_PRESENT) };
    invalidate_if_current(virt, pml4);
    Ok(())
}

/// Remove a 4 KiB mapping in the current page tables (`read_cr3()`).
pub fn unmap_page(virt: u64) -> Result<u64, PageTableError> {
    unmap_page_in(virt, read_cr3())
}

/// Remove a 4 KiB mapping in the page tables rooted at `pml4` and return the
/// physical address it referred to.
pub fn unmap_page_in(virt: u64, pml4: u64) -> Result<u64, PageTableError> {
    if virt % PAGE_SIZE != 0 {
        return Err(PageTableError::InvalidAddress);
    }
    let pml4e = unsafe { read_entry(entry_in(pml4, pml4_index(virt))) };
    if pml4e & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    let pdpte = unsafe { read_entry(entry_in(pml4e & PHYSICAL_MASK_4K, pdpt_index(virt))) };
    if pdpte & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    if pdpte & PTE_HUGE != 0 {
        return Err(PageTableError::AlreadyHuge);
    }
    let pde = unsafe { read_entry(entry_in(pdpte & PHYSICAL_MASK_4K, pd_index(virt))) };
    if pde & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    if pde & PTE_HUGE != 0 {
        return Err(PageTableError::AlreadyHuge);
    }
    let pte_ptr = entry_in(pde & PHYSICAL_MASK_4K, pt_index(virt));
    let pte = unsafe { read_entry(pte_ptr) };
    if pte & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    // SAFETY: `pte_ptr` points into an existing page table.
    unsafe { write_entry(pte_ptr, 0) };
    invalidate_if_current(virt, pml4);
    Ok(pte & PHYSICAL_MASK_4K)
}

/// Translate a virtual address using the current page tables (`read_cr3()`).
pub fn translate(virt: u64) -> Option<u64> {
    translate_in(virt, read_cr3())
}

/// Translate a virtual address using the page tables rooted at `pml4`.
pub fn translate_in(virt: u64, pml4: u64) -> Option<u64> {
    let pml4e = unsafe { read_entry(entry_in(pml4, pml4_index(virt))) };
    if pml4e & PTE_PRESENT == 0 {
        return None;
    }
    let pdpte = unsafe { read_entry(entry_in(pml4e & PHYSICAL_MASK_4K, pdpt_index(virt))) };
    if pdpte & PTE_PRESENT == 0 {
        return None;
    }
    if pdpte & PTE_HUGE != 0 {
        return Some((pdpte & PHYSICAL_MASK_1G) + (virt & 0x3FFF_FFFF));
    }
    let pde = unsafe { read_entry(entry_in(pdpte & PHYSICAL_MASK_4K, pd_index(virt))) };
    if pde & PTE_PRESENT == 0 {
        return None;
    }
    if pde & PTE_HUGE != 0 {
        return Some((pde & PHYSICAL_MASK_2M) + (virt & 0x1F_FFFF));
    }
    let pte = unsafe { read_entry(entry_in(pde & PHYSICAL_MASK_4K, pt_index(virt))) };
    if pte & PTE_PRESENT == 0 {
        return None;
    }
    Some((pte & PHYSICAL_MASK_4K) + (virt & 0xFFF))
}

/// Translate a user virtual address using the current page tables,
/// requiring `PTE_USER` on every level.
pub fn translate_user(virt: u64) -> Option<u64> {
    translate_user_in(virt, read_cr3())
}

/// Translate a user virtual address in the page tables rooted at `pml4`,
/// requiring `PTE_USER` on every level.
pub fn translate_user_in(virt: u64, pml4: u64) -> Option<u64> {
    if virt >= 0x0000_8000_0000_0000 {
        return None;
    }
    let pml4e = unsafe { read_entry(entry_in(pml4, pml4_index(virt))) };
    if pml4e & (PTE_PRESENT | PTE_USER) != (PTE_PRESENT | PTE_USER) {
        return None;
    }
    let pdpte = unsafe { read_entry(entry_in(pml4e & PHYSICAL_MASK_4K, pdpt_index(virt))) };
    if pdpte & (PTE_PRESENT | PTE_USER) != (PTE_PRESENT | PTE_USER) {
        return None;
    }
    if pdpte & PTE_HUGE != 0 {
        return Some((pdpte & PHYSICAL_MASK_1G) + (virt & 0x3FFF_FFFF));
    }
    let pde = unsafe { read_entry(entry_in(pdpte & PHYSICAL_MASK_4K, pd_index(virt))) };
    if pde & (PTE_PRESENT | PTE_USER) != (PTE_PRESENT | PTE_USER) {
        return None;
    }
    if pde & PTE_HUGE != 0 {
        return Some((pde & PHYSICAL_MASK_2M) + (virt & 0x1F_FFFF));
    }
    let pte = unsafe { read_entry(entry_in(pde & PHYSICAL_MASK_4K, pt_index(virt))) };
    if pte & (PTE_PRESENT | PTE_USER) != (PTE_PRESENT | PTE_USER) {
        return None;
    }
    Some((pte & PHYSICAL_MASK_4K) + (virt & 0xFFF))
}

/// Change the flags of one present 4 KiB page in the current page tables.
pub fn protect_page(virt: u64, flags: u64) -> Result<(), PageTableError> {
    protect_page_in(virt, flags, read_cr3())
}

/// Change the flags of one present 4 KiB page in the page tables rooted at
/// `pml4`, keeping its physical frame.
pub fn protect_page_in(virt: u64, flags: u64, pml4: u64) -> Result<(), PageTableError> {
    if virt % PAGE_SIZE != 0 {
        return Err(PageTableError::InvalidAddress);
    }
    let pte_ptr = leaf_entry_in(virt, pml4)?;
    // SAFETY: `pte_ptr` points into an existing page table.
    let old = unsafe { read_entry(pte_ptr) };
    if old & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    // SAFETY: `pte_ptr` points into an existing page table.
    unsafe { write_entry(pte_ptr, (old & PHYSICAL_MASK_4K) | flags) };
    invalidate_if_current(virt, pml4);
    Ok(())
}

/// Clone the kernel PML4 into a newly allocated page table.  The clone
/// shares the kernel's direct-map and section mappings (PML4 slot 256 and
/// above), so the kernel remains reachable when a user PML4 is loaded.
/// Callers then map their own user pages into the low half of the clone.
pub fn clone_kernel_pml4() -> Result<u64, PageTableError> {
    let kernel_pml4 = kernel_pml4();
    if kernel_pml4 == 0 {
        return Err(PageTableError::NotMapped);
    }

    let frame = memory::allocate_frame().ok_or(PageTableError::OutOfMemory)?;
    let table = frame.start_address();
    // SAFETY: the frame is exclusively ours and direct-mapped.
    unsafe { core::ptr::write_bytes(phys_to_virt(table) as *mut u8, 0, PAGE_SIZE as usize) };

    // Copy only the higher-half PML4 entries (slot 256 and above): these
    // share the kernel image, direct map and heap mappings.  The low half
    // starts empty and is populated with this process's own page tables.
    for index in 256..512usize {
        let value = unsafe { read_entry(entry_in(kernel_pml4, index)) };
        // SAFETY: `entry_in(table, index)` points into the new PML4 page.
        unsafe { write_entry(entry_in(table, index), value) };
    }
    Ok(table)
}

/// Free the low-half page-table hierarchy rooted at `pml4`, then the PML4
/// frame itself.  User data frames are freed separately by the caller.
/// Refuses to free the kernel PML4 or the table currently loaded in CR3.
pub fn destroy_user_pml4(pml4: u64) {
    if pml4 == 0 || pml4 == kernel_pml4() || pml4 == read_cr3() & PHYSICAL_MASK_4K {
        return;
    }
    let free_table = |phys: u64| {
        if let Some(frame) = memory::frame::PhysFrame::from_address(phys) {
            let _ = memory::deallocate_frame(frame);
        }
    };
    // Only indices 0..256 belong to a user process; the kernel owns 256+.
    for pml4_i in 0..256usize {
        let pml4e = unsafe { read_entry(entry_in(pml4, pml4_i)) };
        if pml4e & PTE_PRESENT == 0 || pml4e & PTE_HUGE != 0 {
            continue;
        }
        let pdpt = pml4e & PHYSICAL_MASK_4K;
        for pdpt_i in 0..512usize {
            let pdpte = unsafe { read_entry(entry_in(pdpt, pdpt_i)) };
            if pdpte & PTE_PRESENT == 0 || pdpte & PTE_HUGE != 0 {
                continue;
            }
            let pd = pdpte & PHYSICAL_MASK_4K;
            for pd_i in 0..512usize {
                let pde = unsafe { read_entry(entry_in(pd, pd_i)) };
                if pde & PTE_PRESENT == 0 || pde & PTE_HUGE != 0 {
                    continue;
                }
                free_table(pde & PHYSICAL_MASK_4K);
            }
            free_table(pd);
        }
        free_table(pdpt);
    }
    free_table(pml4);
}

/// Ensure the page table pointed to by `entry_ptr` exists, allocating a new
/// frame if necessary.  `entry_ptr` must point into the table rooted at
/// `pml4` (the parent entry's physical address identifies the table).
fn ensure_table_in(entry_ptr: *mut u64, flags: u64) -> Result<u64, PageTableError> {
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

fn entry_in(table: u64, index: usize) -> *mut u64 {
    // SAFETY: callers only pass physical addresses of page tables that are
    // within the direct map.
    unsafe { (phys_to_virt(table) as *mut u64).add(index) }
}

fn leaf_entry_in(virt: u64, pml4: u64) -> Result<*mut u64, PageTableError> {
    let pml4e = unsafe { read_entry(entry_in(pml4, pml4_index(virt))) };
    if pml4e & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    let pdpte = unsafe { read_entry(entry_in(pml4e & PHYSICAL_MASK_4K, pdpt_index(virt))) };
    if pdpte & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    if pdpte & PTE_HUGE != 0 {
        return Err(PageTableError::AlreadyHuge);
    }
    let pde = unsafe { read_entry(entry_in(pdpte & PHYSICAL_MASK_4K, pd_index(virt))) };
    if pde & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    if pde & PTE_HUGE != 0 {
        return Err(PageTableError::AlreadyHuge);
    }
    Ok(entry_in(pde & PHYSICAL_MASK_4K, pt_index(virt)))
}

/// Drop the low identity map.  The kernel and all data remain reachable through
/// the higher-half direct map.
pub fn remove_identity_map() {
    let pml4 = read_cr3() & PHYSICAL_MASK_4K;
    let pml4e = entry_in(pml4, 0);
    // SAFETY: PML4 entry zero exists and the table is kernel-owned.
    unsafe { write_entry(pml4e, 0) };
    flush_tlb();
}

pub fn direct_map_active() -> bool {
    translate(phys_to_virt(0x1000)).is_some()
}

/// Replace every 2 MiB huge-page entry of the higher-half direct map
/// (PML4 slot 256, the shared boot page directories) with a 4 KiB page
/// table mapping the same physical range.  Returns the number of tables
/// created (one per 2 MiB entry that was present).
///
/// The trampoline shares its page directories between the low identity
/// map and the direct map, so demoting an entry updates both aliases;
/// callers remove the identity map afterwards.  Leaf flags preserve the
/// old huge-entry permissions exactly: this runs before the IDT exists,
/// so no page being executed (or any page at all) may change its
/// execute permission here.  NX and the per-section W^X split are
/// applied afterwards by `memory::protect_kernel_image`, which sets
/// flags explicitly per section.
pub fn demote_huge_direct_map() -> Result<usize, PageTableError> {
    let pml4 = read_cr3() & PHYSICAL_MASK_4K;
    let pdpt = unsafe { read_entry(entry_in(pml4, pml4_index(KERNEL_VMA))) };
    if pdpt & PTE_PRESENT == 0 {
        return Err(PageTableError::NotMapped);
    }
    if pdpt & PTE_HUGE != 0 {
        return Err(PageTableError::UnsupportedHuge);
    }
    let pdpt = pdpt & PHYSICAL_MASK_4K;
    let mut tables = 0usize;
    for pdpt_i in 0..512 {
        let pdpte = unsafe { read_entry(entry_in(pdpt, pdpt_i)) };
        if pdpte & PTE_PRESENT == 0 {
            continue;
        }
        if pdpte & PTE_HUGE != 0 {
            return Err(PageTableError::UnsupportedHuge);
        }
        let pd = pdpte & PHYSICAL_MASK_4K;
        for pd_i in 0..512 {
            let pde_ptr = entry_in(pd, pd_i);
            let pde = unsafe { read_entry(pde_ptr) };
            if pde & PTE_PRESENT == 0 || pde & PTE_HUGE == 0 {
                continue;
            }
            let base = (pde & PHYSICAL_MASK_2M) as u64;
            let frame = memory::allocate_frame().ok_or(PageTableError::OutOfMemory)?;
            let table = frame.start_address();
            // SAFETY: the frame was just allocated; while the current
            // entry is still a huge page (and for every previously
            // demoted entry, whose leaves stay present and writable) it
            // is reachable through the direct map.
            unsafe {
                core::ptr::write_bytes(phys_to_virt(table) as *mut u8, 0, PAGE_SIZE as usize);
            }
            let mut leaf_flags = (pde & 0xFFF) & !PTE_HUGE;
            leaf_flags |= PTE_PRESENT | PTE_WRITABLE;
            for index in 0..512u64 {
                let phys = base + index * PAGE_SIZE;
                // SAFETY: `table` is a fresh frame owned by this walk.
                unsafe {
                    write_entry(entry_in(table, index as usize), phys | leaf_flags);
                }
            }
            // SAFETY: `pde_ptr` belongs to a kernel page directory.
            unsafe {
                write_entry(
                    pde_ptr,
                    table | PTE_PRESENT | PTE_WRITABLE | (pde & PTE_USER),
                );
            }
            // Both aliases (identity and direct map) share this PD.
            invalidate(base);
            invalidate(KERNEL_VMA + base);
            let _ = pdpt_i;
            tables += 1;
        }
    }
    Ok(tables)
}

/// Return the raw leaf entry (physical bits included) for a 4 KiB page,
/// or the huge-entry value when the leaf is a huge page.
pub fn page_flags(virt: u64) -> Option<u64> {
    page_flags_in(virt, read_cr3())
}

/// Return the raw leaf entry (physical bits included) for a 4 KiB page in
/// the page tables rooted at `pml4`.
pub fn page_flags_in(virt: u64, pml4: u64) -> Option<u64> {
    let pml4e = unsafe { read_entry(entry_in(pml4, pml4_index(virt))) };
    if pml4e & PTE_PRESENT == 0 {
        return None;
    }
    let pdpte = unsafe { read_entry(entry_in(pml4e & PHYSICAL_MASK_4K, pdpt_index(virt))) };
    if pdpte & PTE_PRESENT == 0 {
        return None;
    }
    if pdpte & PTE_HUGE != 0 {
        return Some(pdpte);
    }
    let pde = unsafe { read_entry(entry_in(pdpte & PHYSICAL_MASK_4K, pd_index(virt))) };
    if pde & PTE_PRESENT == 0 {
        return None;
    }
    if pde & PTE_HUGE != 0 {
        return Some(pde);
    }
    let pte = unsafe { read_entry(entry_in(pde & PHYSICAL_MASK_4K, pt_index(virt))) };
    if pte & PTE_PRESENT == 0 {
        return None;
    }
    Some(pte)
}

/// Guard-page kinds recorded in the registry below.
pub const GUARD_KIND_STACK: u8 = 1;
pub const GUARD_KIND_SECTION: u8 = 2;

const MAX_GUARD_PAGES: usize = 16;
static GUARD_PAGES: [AtomicU64; MAX_GUARD_PAGES] = [const { AtomicU64::new(0) }; MAX_GUARD_PAGES];
static GUARD_KINDS: [AtomicU8; MAX_GUARD_PAGES] = [const { AtomicU8::new(0) }; MAX_GUARD_PAGES];
static RECOVERED_FAULTS: AtomicU64 = AtomicU64::new(0);

/// Record one intentionally-unmapped guard page so the page-fault handler
/// can tell a deliberate guard hit (fatal, reported by name) apart from a
/// recoverable not-present direct-map fault.  Registration happens once
/// at bring-up, while the kernel is still single-threaded.
pub fn register_guard_page(virt: u64, kind: u8) {
    let page = virt & !(PAGE_SIZE - 1);
    for (slot, entry_page) in GUARD_PAGES.iter().enumerate() {
        let current = entry_page.load(Ordering::SeqCst);
        if current == page {
            return;
        }
        if current == 0 {
            entry_page.store(page, Ordering::SeqCst);
            GUARD_KINDS[slot].store(kind, Ordering::SeqCst);
            return;
        }
    }
}

/// The registered kind for the guard page containing `virt`, or 0.
pub fn guard_kind(virt: u64) -> u8 {
    let page = virt & !(PAGE_SIZE - 1);
    for (slot, entry_page) in GUARD_PAGES.iter().enumerate() {
        if entry_page.load(Ordering::SeqCst) == page && page != 0 {
            return GUARD_KINDS[slot].load(Ordering::SeqCst);
        }
    }
    0
}

/// Number of ring-0 page faults recovered by demand-mapping a direct-map
/// page so far.
pub fn recovered_faults() -> u64 {
    RECOVERED_FAULTS.load(Ordering::SeqCst)
}

/// Try to recover a ring-0 not-present fault on a direct-map address by
/// mapping its 4 KiB page on demand.  Returns true when the faulting
/// instruction can simply be retried.  Guard pages, present-page
/// protection faults and non-direct-map addresses are not recoverable
/// here.  The direct map's page tables are fully populated, so this
/// never allocates a frame and is safe to run in fault context (it
/// takes no lock and prints nothing).
pub fn try_demand_map_direct(virt: u64, nx: bool) -> bool {
    let page = virt & !(PAGE_SIZE - 1);
    if page < KERNEL_VMA || page >= KERNEL_VMA + 0x1_0000_0000 {
        return false;
    }
    if guard_kind(page) != 0 || translate(page).is_some() {
        return false;
    }
    let phys = page - KERNEL_VMA;
    if phys >= memory::frame::MAX_PHYSICAL_ADDRESS {
        return false;
    }
    let mut flags = PTE_PRESENT | PTE_WRITABLE;
    if nx {
        flags |= PTE_NO_EXECUTE;
    }
    match map_page(page, phys, flags) {
        Ok(()) => {
            RECOVERED_FAULTS.fetch_add(1, Ordering::SeqCst);
            true
        }
        Err(_) => false,
    }
}

pub fn read_cr3() -> u64 {
    let value: u64;
    // SAFETY: reading CR3 is side-effect free.
    unsafe { asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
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

/// Invalidate `virt` only when `pml4` is the table currently loaded in CR3.
/// Mappings changed in another process's tables are flushed when that table
/// is next loaded (CR3 reload implies a full non-global TLB flush).
#[inline]
fn invalidate_if_current(virt: u64, pml4: u64) {
    if pml4 == read_cr3() & PHYSICAL_MASK_4K {
        invalidate(virt);
    }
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
    fn guard_registry_matches_the_registered_page_only() {
        let page = KERNEL_VMA + 0x5A5A_000;
        register_guard_page(page + 0x123, GUARD_KIND_STACK);
        assert_eq!(guard_kind(page), GUARD_KIND_STACK);
        assert_eq!(guard_kind(page + 0xFFF), GUARD_KIND_STACK);
        assert_eq!(guard_kind(page + PAGE_SIZE), 0);
        assert_eq!(guard_kind(0x1000), 0);
    }

    #[test]
    fn indices_match_canonical_layout() {
        assert_eq!(pml4_index(0xFFFF_FFFF_FFFF_F000), 511);
        assert_eq!(pdpt_index(0xFFFF_FFFF_FFFF_F000), 511);
        assert_eq!(pd_index(0xFFFF_FFFF_FFFF_F000), 511);
        assert_eq!(pt_index(0xFFFF_FFFF_FFFF_F000), 511);
    }
}
