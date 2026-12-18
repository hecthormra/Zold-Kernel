//! A small first-fit heap with coalescing.
//!
//! The bootstrap heap lives in a dedicated 2 MiB virtual window that is backed
//! by physical frames on demand.  Allocations carry a 32-byte header so that
//! freeing a pointer can recover the whole block, including alignment padding.
//! Alignment padding is intentionally not reused by the allocator itself.

use crate::sync::SpinLock;
use core::alloc::{GlobalAlloc, Layout};
use core::fmt::{self, Write as _};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

/// Virtual window reserved for the bootstrap heap.
pub const HEAP_BASE: u64 = 0xFFFF_C000_0000_0000;
pub const HEAP_SIZE: usize = 48 * 1024 * 1024;
pub const HEAP_PAGES: usize = HEAP_SIZE / 4096;

const HEADER_SIZE: usize = 32;
const HEADER_MAGIC: u64 = 0x5A4F_4C44_4845_4150; // "ZOLDHEAP"
const MIN_FREE_BLOCK: usize = 32;

#[repr(C)]
struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

#[repr(C)]
struct AllocHeader {
    magic: u64,
    block_start: usize,
    used_size: usize,
    reserved: usize,
}

pub struct Heap {
    head: *mut FreeBlock,
    base: usize,
    total: usize,
    used: usize,
    peak: usize,
    allocations: usize,
    frees: usize,
    oom_events: usize,
    last_oom_size: usize,
    last_oom_align: usize,
    initialized: bool,
}

// SAFETY: the heap is only accessed through the global spin lock.
unsafe impl Send for Heap {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeapStats {
    pub total_bytes: usize,
    pub used_bytes: usize,
    pub free_bytes: usize,
    pub peak_bytes: usize,
    pub allocations: usize,
    pub frees: usize,
    /// Allocation requests the heap had to refuse (no fitting block).
    pub oom_events: usize,
    pub last_oom_size: usize,
    pub last_oom_align: usize,
}

impl Heap {
    pub const fn new() -> Self {
        Self {
            head: ptr::null_mut(),
            base: 0,
            total: 0,
            used: 0,
            peak: 0,
            allocations: 0,
            frees: 0,
            oom_events: 0,
            last_oom_size: 0,
            last_oom_align: 0,
            initialized: false,
        }
    }

    /// # Safety
    /// `start..start + size` must be exclusively owned by the heap and remain
    /// mapped for the lifetime of the kernel.
    pub unsafe fn init(&mut self, start: *mut u8, size: usize) -> bool {
        if self.initialized {
            return false;
        }
        let start = align_up(start as usize, 16);
        let Some(end) = (start as u64).checked_add(size as u64) else {
            return false;
        };
        let end = end as usize & !15;
        if end <= start || end - start < MIN_FREE_BLOCK {
            return false;
        }
        let total = end - start;
        let block = start as *mut FreeBlock;
        // SAFETY: the caller guarantees the range is writable and large enough.
        unsafe {
            block.write(FreeBlock {
                size: total,
                next: ptr::null_mut(),
            });
        }
        self.head = block;
        self.base = start;
        self.total = total;
        self.used = 0;
        self.peak = 0;
        self.allocations = 0;
        self.frees = 0;
        self.oom_events = 0;
        self.last_oom_size = 0;
        self.last_oom_align = 0;
        self.initialized = true;
        true
    }

    pub fn stats(&self) -> HeapStats {
        HeapStats {
            total_bytes: self.total,
            used_bytes: self.used,
            free_bytes: self.total.saturating_sub(self.used),
            peak_bytes: self.peak,
            allocations: self.allocations,
            frees: self.frees,
            oom_events: self.oom_events,
            last_oom_size: self.last_oom_size,
            last_oom_align: self.last_oom_align,
        }
    }

    fn record_oom(&mut self, layout: Layout) -> *mut u8 {
        self.oom_events += 1;
        self.last_oom_size = layout.size();
        self.last_oom_align = layout.align();
        ptr::null_mut()
    }

    /// Allocate memory.  Returns null when the layout cannot be satisfied.
    ///
    /// # Safety
    /// `layout.size()` must be non-zero and `layout.align()` a power of two, as
    /// guaranteed by the `GlobalAlloc` contract.
    pub fn alloc(&mut self, layout: Layout) -> *mut u8 {
        if !self.initialized || layout.size() == 0 {
            return ptr::null_mut();
        }
        let align = layout.align().max(16);
        let Some(payload) = align_up_checked(layout.size(), 16) else {
            return self.record_oom(layout);
        };

        let mut prev: *mut FreeBlock = ptr::null_mut();
        let mut current = self.head;
        while !current.is_null() {
            // SAFETY: every node in the list was created by this allocator.
            let (block_start, block_size, next) = unsafe {
                (current as usize, (*current).size, (*current).next)
            };
            let Some(block_end) = block_start.checked_add(block_size) else {
                return self.record_oom(layout);
            };
            let Some(header_end) = block_start.checked_add(HEADER_SIZE) else {
                return self.record_oom(layout);
            };
            let Some(user_start) = align_up_checked(header_end, align) else {
                return self.record_oom(layout);
            };
            let Some(used_end) = user_start.checked_add(payload) else {
                return self.record_oom(layout);
            };

            if used_end <= block_end {
                // Unlink the current block.
                if prev.is_null() {
                    self.head = next;
                } else {
                    // SAFETY: `prev` is a free-list node.
                    unsafe { (*prev).next = next };
                }

                let mut consumed_end = used_end;
                if block_end - used_end >= MIN_FREE_BLOCK {
                    let leftover = used_end as *mut FreeBlock;
                    // SAFETY: `used_end` is 16-byte aligned and inside the block.
                    unsafe {
                        leftover.write(FreeBlock {
                            size: block_end - used_end,
                            next,
                        });
                        if prev.is_null() {
                            self.head = leftover;
                        } else {
                            (*prev).next = leftover;
                        }
                    }
                } else {
                    // The tail is too small to be useful; keep it in this
                    // allocation so it is returned when the caller frees.
                    consumed_end = block_end;
                }

                let header = (user_start - HEADER_SIZE) as *mut AllocHeader;
                // SAFETY: the header lies inside the removed block.
                unsafe {
                    header.write(AllocHeader {
                        magic: HEADER_MAGIC,
                        block_start,
                        used_size: consumed_end - block_start,
                        reserved: 0,
                    });
                }
                self.used += consumed_end - block_start;
                self.peak = self.peak.max(self.used);
                self.allocations += 1;
                return user_start as *mut u8;
            }

            prev = current;
            current = next;
        }
        self.record_oom(layout)
    }

    /// # Safety
    /// `ptr` must be a pointer previously returned by `alloc` and not yet freed.
    pub unsafe fn dealloc(&mut self, ptr: *mut u8) {
        if ptr.is_null() {
            return;
        }
        let header = (ptr as usize).wrapping_sub(HEADER_SIZE) as *mut AllocHeader;
        // SAFETY: by contract, `header` refers to a live allocation header.
        let (magic, block_start, used_size) = unsafe {
            ((*header).magic, (*header).block_start, (*header).used_size)
        };
        if magic != HEADER_MAGIC {
            return;
        }
        // SAFETY: clear the magic so a double free is ignored.
        unsafe { (*header).magic = 0 };
        if block_start < self.base
            || block_start + used_size > self.base + self.total
            || used_size < HEADER_SIZE
        {
            return;
        }

        let block = block_start as *mut FreeBlock;
        // SAFETY: the block belongs to the heap and is 16-byte aligned.
        unsafe {
            block.write(FreeBlock {
                size: used_size,
                next: ptr::null_mut(),
            });
            self.insert_free(block);
        }
        self.used = self.used.saturating_sub(used_size);
        self.frees += 1;
    }

    /// # Safety
    /// `block` must be a valid, currently unlinked free block inside the heap.
    unsafe fn insert_free(&mut self, block: *mut FreeBlock) {
        let address = block as usize;
        let mut prev: *mut FreeBlock = ptr::null_mut();
        let mut current = self.head;
        while !current.is_null() && (current as usize) < address {
            prev = current;
            // SAFETY: list traversal of allocator-owned nodes.
            current = unsafe { (*current).next };
        }

        // SAFETY: `block` and the list nodes are allocator-owned.
        unsafe {
            (*block).next = current;
            if prev.is_null() {
                self.head = block;
            } else {
                (*prev).next = block;
            }

            // Merge with the following block.
            if !(*block).next.is_null() && address + (*block).size == (*block).next as usize {
                let next = (*block).next;
                (*block).size += (*next).size;
                (*block).next = (*next).next;
            }

            // Merge with the preceding block.
            if !prev.is_null() && prev as usize + (*prev).size == address {
                (*prev).size += (*block).size;
                (*prev).next = (*block).next;
            }
        }
    }
}

fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

fn align_up_checked(value: usize, align: usize) -> Option<usize> {
    value.checked_add(align - 1).map(|v| v & !(align - 1))
}

static HEAP: SpinLock<Heap> = SpinLock::new(Heap::new());

struct GlobalHeap;

#[cfg(not(test))]
static OOM_REPORTING: AtomicBool = AtomicBool::new(false);

/// Minimal `fmt::Write` over the raw serial port: no allocation and no
/// locks, so it is safe to run from the allocation-failure path.
#[cfg(not(test))]
struct SerialWriter;

#[cfg(not(test))]
impl fmt::Write for SerialWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        crate::drivers::serial::write_str(s);
        Ok(())
    }
}

unsafe impl GlobalAlloc for GlobalHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = HEAP.lock().alloc(layout);
        if ptr.is_null() {
            // OOM hook: `Heap::alloc` already counted the failure; report
            // it on the serial console before the alloc crate turns the
            // null result into its default allocation-error panic.  The
            // heap lock is not held here and the report path allocates
            // nothing, so it cannot recurse.
            #[cfg(not(test))]
            self.report_oom(layout);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        // SAFETY: the global allocator contract guarantees `ptr` was returned
        // by `alloc` and has not been freed.
        unsafe { HEAP.lock().dealloc(ptr) };
    }
}

#[cfg(not(test))]
impl GlobalHeap {
    fn report_oom(&self, layout: Layout) {
        if OOM_REPORTING.swap(true, Ordering::SeqCst) {
            return;
        }
        let stats = HEAP.lock().stats();
        let _ = write!(
            SerialWriter,
            "\n[oom] kernel heap exhausted: requested {} bytes (align {}), used {}/{} bytes, event {}\n",
            layout.size(),
            layout.align(),
            stats.used_bytes,
            stats.total_bytes,
            stats.oom_events
        );
        OOM_REPORTING.store(false, Ordering::SeqCst);
    }
}

// The kernel provides its own global allocator.  Host unit tests use the system
// allocator instead, so the registration is compiled only for the real kernel.
#[cfg(not(test))]
#[global_allocator]
static ALLOCATOR: GlobalHeap = GlobalHeap;

/// Initialize the global heap over the mapped virtual window.
pub fn init_at(base: u64, size: usize) -> bool {
    // SAFETY: the caller mapped `base..base + size` exclusively for the heap.
    unsafe { HEAP.lock().init(base as *mut u8, size) }
}

pub fn stats() -> HeapStats {
    HEAP.lock().stats()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_heap(size: usize) -> (Vec<u64>, Heap) {
        let mut storage = vec![0u64; size.div_ceil(8)];
        let mut heap = Heap::new();
        unsafe {
            assert!(heap.init(
                storage.as_mut_ptr() as *mut u8,
                storage.len() * 8
            ));
        }
        (storage, heap)
    }

    #[test]
    fn allocates_aligned_blocks() {
        let (_storage, mut heap) = test_heap(64 * 1024);
        let layout = Layout::from_size_align(100, 64).unwrap();
        let ptr = heap.alloc(layout);
        assert!(!ptr.is_null());
        assert_eq!(ptr as usize % 64, 0);
        unsafe {
            ptr::write_bytes(ptr, 0xA5, 100);
            assert_eq!(ptr::read_volatile(ptr), 0xA5);
            assert_eq!(ptr::read_volatile(ptr.add(99)), 0xA5);
            heap.dealloc(ptr);
        }
        assert_eq!(heap.stats().allocations, 1);
        assert_eq!(heap.stats().frees, 1);
        assert_eq!(heap.stats().free_bytes, heap.stats().total_bytes);
    }

    #[test]
    fn allocated_blocks_do_not_overlap() {
        let (_storage, mut heap) = test_heap(64 * 1024);
        let layout = Layout::from_size_align(512, 16).unwrap();
        let a = heap.alloc(layout);
        let b = heap.alloc(layout);
        assert!(!a.is_null() && !b.is_null());
        assert!(a as usize + 512 <= b as usize || b as usize + 512 <= a as usize);
        unsafe {
            heap.dealloc(a);
            heap.dealloc(b);
        }
    }

    #[test]
    fn coalesces_after_freeing_everything() {
        let (_storage, mut heap) = test_heap(64 * 1024);
        let small = Layout::from_size_align(1024, 16).unwrap();
        let mut ptrs = Vec::new();
        for _ in 0..8 {
            let p = heap.alloc(small);
            assert!(!p.is_null());
            ptrs.push(p);
        }
        for p in ptrs {
            unsafe { heap.dealloc(p) };
        }
        let big = Layout::from_size_align(32 * 1024, 16).unwrap();
        let ptr = heap.alloc(big);
        assert!(!ptr.is_null(), "coalescing should recover a large block");
        unsafe { heap.dealloc(ptr) };
    }

    #[test]
    fn rejects_oversized_allocation() {
        let (_storage, mut heap) = test_heap(16 * 1024);
        let layout = Layout::from_size_align(1024 * 1024, 16).unwrap();
        assert!(heap.alloc(layout).is_null());
        let stats = heap.stats();
        assert_eq!(stats.oom_events, 1);
        assert_eq!(stats.last_oom_size, 1024 * 1024);
        assert_eq!(stats.last_oom_align, 16);
    }

    #[test]
    fn ignores_double_free() {
        let (_storage, mut heap) = test_heap(16 * 1024);
        let layout = Layout::from_size_align(64, 16).unwrap();
        let ptr = heap.alloc(layout);
        unsafe {
            heap.dealloc(ptr);
            heap.dealloc(ptr);
        }
        assert_eq!(heap.stats().frees, 1);
    }
}
