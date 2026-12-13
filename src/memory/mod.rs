//! Physical memory management and the bootstrap heap.

pub mod frame;
pub mod heap;

use crate::arch::x86_64::paging::{self, PageTableError, PTE_NO_EXECUTE, PTE_PRESENT, PTE_WRITABLE};
use crate::boot::{phys_to_virt, BootData};
use crate::sync::SpinLock;
use core::cell::UnsafeCell;
use frame::{
    FrameAllocator, FrameStats, PhysFrame, BITMAP_WORDS, FRAME_SIZE, MAX_PHYSICAL_ADDRESS,
};


extern "C" {
    static __kernel_end_phys: u8;
    static __boot_start: u8;
    static __boot_rx_end: u8;
    static __boot_rw_start: u8;
    static __boot_end: u8;
    static __boot_stack_guard_start: u8;
    static __kernel_text_start: u8;
    static __kernel_text_end: u8;
    static __kernel_rodata_start: u8;
    static __kernel_rodata_end: u8;
    static __kernel_data_start: u8;
    static __bss_end: u8;
}

#[derive(Clone, Copy, Debug)]
pub enum InitError {
    NoMemoryMap,
    NoUsableMemory,
    AlreadyInitialized,
    OutOfFrames,
    PageTable(PageTableError),
    HeapTooSmall,
}

impl From<PageTableError> for InitError {
    fn from(value: PageTableError) -> Self {
        Self::PageTable(value)
    }
}

struct BitmapCell(UnsafeCell<[u64; BITMAP_WORDS]>);

// SAFETY: `FRAME_ALLOCATOR` serializes all access to this bitmap.
unsafe impl Sync for BitmapCell {}

static BITMAP: BitmapCell = BitmapCell(UnsafeCell::new([0; BITMAP_WORDS]));
static FRAME_ALLOCATOR: SpinLock<Option<FrameAllocator<'static>>> = SpinLock::new(None);

/// Build the frame allocator from the Multiboot2 memory map.
pub fn init(boot: &BootData) -> Result<FrameStats, InitError> {
    if FRAME_ALLOCATOR.lock().is_some() {
        return Err(InitError::AlreadyInitialized);
    }
    if boot.region_count == 0 {
        return Err(InitError::NoMemoryMap);
    }

    // SAFETY: initialization happens once (guarded above) and the bitmap is
    // static storage exclusively owned by the frame allocator afterwards.
    let bitmap: &'static mut [u64] = unsafe { &mut *BITMAP.0.get() };
    let mut allocator = FrameAllocator::new(bitmap);

    for region in boot.memory_regions() {
        if region.kind == crate::boot::multiboot::MemoryKind::Available {
            allocator.mark_available(region.base, region.length);
        }
    }

    // Keep the first 2 MiB (BIOS, boot trampoline, GRUB data, kernel load
    // point) and the whole kernel image out of the allocator.
    let kernel_end = core::ptr::addr_of!(__kernel_end_phys) as u64;
    allocator.mark_used(0, kernel_end);
    allocator.mark_used(boot.info_start, boot.info_end - boot.info_start);
    for &(start, end) in boot.module_ranges() {
        if end > start {
            allocator.mark_used(start, end - start);
        }
    }
    allocator.finalize();

    let stats = allocator.stats();
    if stats.free_frames == 0 {
        return Err(InitError::NoUsableMemory);
    }
    *FRAME_ALLOCATOR.lock() = Some(allocator);
    Ok(stats)
}

pub fn allocate_frame() -> Option<PhysFrame> {
    FRAME_ALLOCATOR.lock().as_mut()?.allocate()
}

/// Allocate `count` physically contiguous frames.
pub fn allocate_frames(count: usize) -> Option<PhysFrame> {
    FRAME_ALLOCATOR.lock().as_mut()?.allocate_contiguous(count)
}

/// Release a contiguous run previously returned by [`allocate_frames`].
pub fn deallocate_frames(start: PhysFrame, count: usize) -> usize {
    let mut released = 0;
    for index in 0..count {
        if let Some(frame) = PhysFrame::from_address(start.start_address() + index as u64 * FRAME_SIZE)
        {
            if deallocate_frame(frame) {
                released += 1;
            }
        }
    }
    released
}

pub fn deallocate_frame(frame: PhysFrame) -> bool {
    FRAME_ALLOCATOR
        .lock()
        .as_mut()
        .map(|allocator| allocator.deallocate(frame))
        .unwrap_or(false)
}

pub fn stats() -> Option<FrameStats> {
    FRAME_ALLOCATOR.lock().as_ref().map(FrameAllocator::stats)
}

/// Map the fixed heap window to fresh physical frames and initialize the global
/// allocator.
pub fn init_heap() -> Result<heap::HeapStats, InitError> {
    let mut mapped = 0usize;
    for page in 0..heap::HEAP_PAGES {
        let frame = match allocate_frame() {
            Some(frame) => frame,
            None => {
                unmap_heap_pages(mapped);
                return Err(InitError::OutOfFrames);
            }
        };

        // Zero the frame through the direct map before exposing it to Rust.
        // SAFETY: the frame was just allocated and is direct-mapped.
        unsafe {
            core::ptr::write_bytes(
                phys_to_virt(frame.start_address()) as *mut u8,
                0,
                FRAME_SIZE as usize,
            );
        }

        let mut flags = PTE_PRESENT | PTE_WRITABLE;
        if crate::cpu::nx_enabled() {
            flags |= PTE_NO_EXECUTE;
        }
        let virt = heap::HEAP_BASE + page as u64 * FRAME_SIZE;
        if let Err(error) = paging::map_page(virt, frame.start_address(), flags) {
            let _ = deallocate_frame(frame);
            unmap_heap_pages(mapped);
            return Err(InitError::PageTable(error));
        }
        mapped += 1;
    }

    if !heap::init_at(heap::HEAP_BASE, heap::HEAP_SIZE) {
        unmap_heap_pages(mapped);
        return Err(InitError::HeapTooSmall);
    }
    Ok(heap::stats())
}

/// Outcome of [`protect_kernel_image`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ProtectStats {
    pub guard_pages: usize,
}

const fn align_down(value: u64) -> u64 {
    value & !(FRAME_SIZE - 1)
}

const fn align_up(value: u64) -> u64 {
    (value + FRAME_SIZE - 1) & !(FRAME_SIZE - 1)
}

fn protect_range(start: u64, end: u64, flags: u64) -> Result<(), InitError> {
    let mut virt = align_down(start);
    let last = align_up(end);
    while virt < last {
        paging::protect_page(virt, flags)?;
        virt += FRAME_SIZE;
    }
    Ok(())
}

fn unmap_guard_range(
    start: u64,
    end: u64,
    kind: u8,
    stats: &mut ProtectStats,
) -> Result<(), InitError> {
    let mut virt = align_down(start);
    let last = align_up(end);
    while virt < last {
        // Register first: a fault in between must be classified as a
        // guard hit, never demand-mapped back in.
        paging::register_guard_page(virt, kind);
        match paging::unmap_page(virt) {
            Ok(_) => {}
            Err(PageTableError::NotMapped) | Err(PageTableError::AlreadyHuge) => {}
            Err(error) => return Err(InitError::PageTable(error)),
        }
        stats.guard_pages += 1;
        virt += FRAME_SIZE;
    }
    Ok(())
}

/// Split the kernel image into W^X sections — boot code and `.text`
/// read-only/executable, `.rodata` read-only, `.data`/`.bss`
/// read/write/no-execute — with one unmapped guard page between
/// sections and after `.bss`, plus the guard page below the boot stack.
/// Must run after the direct map was demoted to 4 KiB pages (see
/// `paging::demote_huge_direct_map`) and before the identity map goes.
pub fn protect_kernel_image(nx: bool) -> Result<ProtectStats, InitError> {
    let mut stats = ProtectStats::default();
    let nx_flags = if nx { PTE_NO_EXECUTE } else { 0 };
    let rx = PTE_PRESENT;
    let ro = PTE_PRESENT | nx_flags;
    let rw = PTE_PRESENT | PTE_WRITABLE | nx_flags;

    // The symbols are placed by linker.ld / entry.S; `.boot` addresses
    // are low physical addresses, the rest are higher-half virtual
    // addresses.  Only their numeric values are read (`addr_of!` never
    // dereferences them).
    let (boot_start, boot_rx_end, boot_rw_start, boot_end, boot_stack_guard) = (
        core::ptr::addr_of!(__boot_start) as u64,
        core::ptr::addr_of!(__boot_rx_end) as u64,
        core::ptr::addr_of!(__boot_rw_start) as u64,
        core::ptr::addr_of!(__boot_end) as u64,
        core::ptr::addr_of!(__boot_stack_guard_start) as u64,
    );
    let (text_start, text_end, rodata_start, rodata_end, data_start, bss_end) = (
        core::ptr::addr_of!(__kernel_text_start) as u64,
        core::ptr::addr_of!(__kernel_text_end) as u64,
        core::ptr::addr_of!(__kernel_rodata_start) as u64,
        core::ptr::addr_of!(__kernel_rodata_end) as u64,
        core::ptr::addr_of!(__kernel_data_start) as u64,
        core::ptr::addr_of!(__bss_end) as u64,
    );

    // Boot trampoline: code page RX, tables/stack pages RW.  The boot
    // section is addressed below 2 MiB, so go through the direct map.
    protect_range(phys_to_virt(boot_start), phys_to_virt(boot_rx_end), rx)?;
    protect_range(phys_to_virt(boot_rw_start), phys_to_virt(boot_end), rw)?;
    unmap_guard_range(
        phys_to_virt(boot_stack_guard),
        phys_to_virt(boot_stack_guard) + FRAME_SIZE,
        paging::GUARD_KIND_STACK,
        &mut stats,
    )?;

    protect_range(text_start, text_end, rx)?;
    unmap_guard_range(
        align_up(text_end),
        rodata_start,
        paging::GUARD_KIND_SECTION,
        &mut stats,
    )?;
    protect_range(rodata_start, rodata_end, ro)?;
    unmap_guard_range(
        align_up(rodata_end),
        data_start,
        paging::GUARD_KIND_SECTION,
        &mut stats,
    )?;
    protect_range(data_start, bss_end, rw)?;
    unmap_guard_range(
        align_up(bss_end),
        align_up(bss_end) + FRAME_SIZE,
        paging::GUARD_KIND_SECTION,
        &mut stats,
    )?;

    Ok(stats)
}

fn unmap_heap_pages(mapped: usize) {
    for page in (0..mapped).rev() {
        let virt = heap::HEAP_BASE + page as u64 * FRAME_SIZE;
        if let Ok(phys) = paging::unmap_page(virt) {
            if let Some(frame) = PhysFrame::from_address(phys) {
                let _ = deallocate_frame(frame);
            }
        }
    }
}

/// True if the physical address lies in the range covered by the bitmap.
pub fn is_managed(phys: u64) -> bool {
    phys < MAX_PHYSICAL_ADDRESS
}
