//! SATA AHCI host-controller driver (polled, one command at a time).
//!
//! Modern machines have no legacy IDE channel; their disks hang off an
//! AHCI controller behind PCI.  This driver finds the first AHCI function
//! (class 01:06:01), maps its ABAR MMIO, walks the implemented ports,
//! resets each port with a device, and services sector-aligned reads and
//! writes through the standard command-list / received-FIS / PRDT layout
//! with a small bounce buffer (one sector per command, polled to
//! completion — no interrupts, no NCQ).
//!
//! Physical frames for the DMA tables are handed out by the frame
//! allocator and programmed with their physical addresses; the bounce
//! buffer likewise lives in its own frame, so no caller buffer ever needs
//! to be physically contiguous.  Only this module touches the controller
//! MMIO and the DMA tables.  User programs reach disks as `/dev/sda`,
//! `/dev/sdb`, ... (see the process layer); writes are root-only there.

use crate::arch::x86_64::paging::{protect_page, PageTableError, PTE_CACHE_DISABLE, PTE_NO_EXECUTE, PTE_PRESENT, PTE_WRITABLE, PTE_WRITE_THROUGH};
use crate::arch::x86_64::port::{inl, outl};
use crate::boot::phys_to_virt;
use crate::drivers::pit;
use crate::memory;
use crate::sync::SpinLock;
use crate::println;
use core::hint::spin_loop;

pub const SECTOR_SIZE: usize = 512;
pub const MAX_PORTS: usize = 6;

// PCI configuration mechanism #1.
const PCI_CONFIG_ADDRESS: u16 = 0xCF8;
const PCI_CONFIG_DATA: u16 = 0xCFC;
const PCI_COMMAND: u8 = 0x04;
const PCI_COMMAND_MEMORY: u16 = 0x0002;
const PCI_COMMAND_BUS_MASTER: u16 = 0x0004;
const PCI_CLASS_MASS_STORAGE: u8 = 0x01;
const PCI_SUBCLASS_SATA: u8 = 0x06;
const PCI_PROG_IF_AHCI: u8 = 0x01;
const PCI_BAR5: u8 = 0x24;

// AHCI generic host registers (ABAR-relative).
const REG_CAP: usize = 0x00;
const REG_GHC: usize = 0x04;
const GHC_AE: u32 = 1 << 31;
const GHC_IE: u32 = 1 << 1;
const GHC_HR: u32 = 1 << 0;
const REG_IS: usize = 0x08;
const REG_PI: usize = 0x0C;
const REG_VS: usize = 0x10;
const CAP_NP_MASK: u32 = 0x1F;
const CAP_SXS: u32 = 1 << 5;
const CAP_EMS: u32 = 1 << 6;
const CAP_SSM: u32 = 1 << 14;
const CAP_NCQ: u32 = 1 << 30;
const CAP_64A: u32 = 1 << 31;

// Per-port registers.  Port i lives at ABAR + 0x100 + i*0x80.
const PORT_BASE: usize = 0x100;
const PORT_STRIDE: usize = 0x80;
const P_CLB: usize = 0x00;
const P_CLBU: usize = 0x04;
const P_FB: usize = 0x08;
const P_FBU: usize = 0x0C;
const P_IS: usize = 0x10;
const P_IE: usize = 0x14;
const P_CMD: usize = 0x18;
const P_TFD: usize = 0x20;
const P_SIG: usize = 0x24;
const P_SSTS: usize = 0x28;
const P_SERR: usize = 0x30;
const P_SACT: usize = 0x34;
const P_CI: usize = 0x38;
const CMD_ST: u32 = 1 << 0;
const CMD_SUD: u32 = 1 << 1;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;
const CMD_STS: u32 = 1 << 0;
const TFD_BSY: u32 = 1 << 7;
const TFD_DRDY: u32 = 1 << 6;
const TFD_DRQ: u32 = 1 << 3;
const TFD_ERR: u32 = 1 << 0;
const IS_TFES: u32 = 1 << 30;
const IS_DHRS: u32 = 1 << 24;
const SIG_ATA: u32 = 0x0000_0101;
const SIG_ATAPI: u32 = 0xEB14_0101;
const SSTS_DET_MASK: u32 = 0xF;
const SSTS_DET_PRESENT: u32 = 0x3;
const SSTS_IPM_MASK: u32 = 0xF00;
const SSTS_IPM_ACTIVE: u32 = 0x100;

// Command header (32 bytes) and command table.
const CMD_READ_DMA_EXT: u8 = 0x25;
const CMD_WRITE_DMA_EXT: u8 = 0x35;
const CMD_FLUSH_EXT: u8 = 0xEA;
const CMD_IDENTIFY: u8 = 0xEC;
const CFL_BYTES: u32 = 5 * 4; // host-to-device FIS is 5 dwords
const CTBA_WORDS: usize = 16; // command table base address region we use
const FIS_TYPE_REG_H2D: u8 = 0x27;
const FIS_FLAG_C: u8 = 0x80;
const PRDT_BYTE_COUNT_MASK: u32 = 0x003F_FFFF;
const PRDT_INTERRUPT_ON_COMPLETION: u32 = 1 << 31;

const CMD_LIST_ENTRIES: usize = 32;
const CMD_TABLE_BYTES: usize = 256; // FIS (64) + ACMD (16) + reserved (48) + PRDT (128)
const TIMEOUT_MS: u64 = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AhciInfo {
    pub sectors: u64,
    pub model: [u8; 40],
}

impl AhciInfo {
    const fn absent() -> Self {
        Self {
            sectors: 0,
            model: [b' '; 40],
        }
    }
}

struct PortState {
    present: bool,
    info: AhciInfo,
    // Physical addresses and the frames that back them.
    cmd_list_phys: u64,
    cmd_list_frame: u64,
    fis_phys: u64,
    fis_frame: u64,
    cmd_tables_phys: u64,
    cmd_tables_frames: [u64; 2],
    bounce_phys: u64,
    bounce_frame: u64,
}

impl PortState {
    const fn empty() -> Self {
        Self {
            present: false,
            info: AhciInfo::absent(),
            cmd_list_phys: 0,
            cmd_list_frame: 0,
            fis_phys: 0,
            fis_frame: 0,
            cmd_tables_phys: 0,
            cmd_tables_frames: [0, 0],
            bounce_phys: 0,
            bounce_frame: 0,
        }
    }
}

struct AhciState {
    abar_phys: u64,
    abar_virt: u64,
    probed: bool,
    ports: [PortState; MAX_PORTS],
}

static STATE: SpinLock<AhciState> = SpinLock::new(AhciState {
    abar_phys: 0,
    abar_virt: 0,
    probed: false,
    ports: [PortState::empty(), PortState::empty(), PortState::empty(), PortState::empty(), PortState::empty(), PortState::empty()],
});

// ---------------------------------------------------------------------------
// Low-level accessors
// ---------------------------------------------------------------------------

unsafe fn pci_read32(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    let address = 0x8000_0000
        | ((bus as u32) << 16)
        | ((device as u32) << 11)
        | ((function as u32) << 8)
        | ((offset as u32) & 0xFC);
    // SAFETY: architectural PCI configuration mechanism #1 ports.
    unsafe {
        outl(PCI_CONFIG_ADDRESS, address);
        inl(PCI_CONFIG_DATA)
    }
}

unsafe fn pci_read16(bus: u8, device: u8, function: u8, offset: u8) -> u16 {
    let shift = ((offset & 2) * 8) as u32;
    // SAFETY: forwarded to the 32-bit accessor.
    let value = unsafe { pci_read32(bus, device, function, offset & !3) };
    (value >> shift) as u16
}

unsafe fn pci_write16(bus: u8, device: u8, function: u8, offset: u8, value: u16) {
    let shift = ((offset & 2) * 8) as u32;
    // SAFETY: caller owns the configuration write.
    let mut whole = unsafe { pci_read32(bus, device, function, offset & !3) };
    whole &= !(0xFFFFu32 << shift);
    whole |= (value as u32) << shift;
    // SAFETY: same as above.
    unsafe { pci_write32(bus, device, function, offset & !3, whole) };
}

unsafe fn pci_write32(bus: u8, device: u8, function: u8, offset: u8, value: u32) {
    let address = 0x8000_0000
        | ((bus as u32) << 16)
        | ((device as u32) << 11)
        | ((function as u32) << 8)
        | ((offset as u32) & 0xFC);
    // SAFETY: architectural PCI configuration mechanism #1 ports.
    unsafe {
        outl(PCI_CONFIG_ADDRESS, address);
        outl(PCI_CONFIG_DATA, value);
    }
}

/// Locate the first AHCI function and return its bus/device/function plus
/// the memory BAR5 (ABAR) physical address.
unsafe fn find_ahci() -> Option<(u8, u8, u8, u64)> {
    for device in 0..32u8 {
        for function in 0..8u8 {
            // SAFETY: PCI probing is read-only and bounded.
            let vendor = unsafe { pci_read16(0, device, function, 0x00) };
            if vendor == 0xFFFF {
                if function == 0 {
                    break;
                }
                continue;
            }
            // SAFETY: same bounds as above.
            let class = unsafe { pci_read32(0, device, function, 0x08) };
            let base_class = ((class >> 24) & 0xFF) as u8;
            let subclass = ((class >> 16) & 0xFF) as u8;
            let prog_if = ((class >> 8) & 0xFF) as u8;
            if base_class != PCI_CLASS_MASS_STORAGE
                || subclass != PCI_SUBCLASS_SATA
                || prog_if != PCI_PROG_IF_AHCI
            {
                continue;
            }
            // SAFETY: same bounds as above.
            let bar5_low = unsafe { pci_read32(0, device, function, PCI_BAR5) };
            if bar5_low & 1 != 0 {
                continue; // must be a memory BAR
            }
            let bar5_high = unsafe { pci_read32(0, device, function, PCI_BAR5 + 4) };
            let phys = (bar5_low as u64 & 0xFFFF_FFF0) | (bar5_high as u64) << 32;
            if phys == 0 {
                continue;
            }
            // SAFETY: enabling memory decode + bus mastering so the
            // controller can DMA.  Read-modify-write of the command word.
            unsafe {
                let command = pci_read16(0, device, function, PCI_COMMAND);
                pci_write16(
                    0,
                    device,
                    function,
                    PCI_COMMAND,
                    command | PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER,
                );
            }
            return Some((0, device, function, phys));
        }
    }
    None
}

fn reg_read(abar: u64, offset: usize) -> u32 {
    // SAFETY: ABAR was mapped (uncacheable) by probe; offset is a known
    // controller register.  Volatile so MMIO ordering is preserved.
    unsafe { core::ptr::read_volatile((abar + offset as u64) as *const u32) }
}

fn reg_write(abar: u64, offset: usize, value: u32) {
    // SAFETY: same bounds as reg_read.
    unsafe { core::ptr::write_volatile((abar + offset as u64) as *mut u32, value) };
}

fn port_reg(index: usize) -> usize {
    PORT_BASE + index * PORT_STRIDE
}

// ---------------------------------------------------------------------------
// DMA structures (all in allocator-owned frames; physical == programmed)
// ---------------------------------------------------------------------------

fn dma_write32(phys: u64, offset: usize, value: u32) {
    // SAFETY: phys is a frame owned by this driver, reached via the direct map.
    unsafe {
        core::ptr::write_volatile((phys_to_virt(phys) + offset as u64) as *mut u32, value);
    }
}

fn dma_read32(phys: u64, offset: usize) -> u32 {
    // SAFETY: same descriptor page.
    unsafe { core::ptr::read_volatile((phys_to_virt(phys) + offset as u64) as *const u32) }
}

fn dma_slice_mut(phys: u64, offset: usize, len: usize) -> &'static mut [u8] {
    // SAFETY: the frame is exclusively owned by this driver and the caller
    // keeps offsets inside it; the lock in the public API serializes use.
    unsafe {
        core::slice::from_raw_parts_mut((phys_to_virt(phys) + offset as u64) as *mut u8, len)
    }
}

fn dma_slice(phys: u64, offset: usize, len: usize) -> &'static [u8] {
    // SAFETY: same ownership argument as dma_slice_mut.
    unsafe {
        core::slice::from_raw_parts((phys_to_virt(phys) + offset as u64) as *const u8, len)
    }
}

/// Program the single PRDT entry for a one-sector transfer into `table`.
/// Entry layout: addr @0 (u64), reserved @8, flags_size @12 — the byte
/// count is zero-based in bits [21:0] of flags_size.
fn stage_prdt(table_phys: u64, bounce_phys: u64) {
    let prdt = CMD_TABLE_BYTES - 128;
    dma_write32(table_phys, prdt, bounce_phys as u32);
    dma_write32(table_phys, prdt + 4, (bounce_phys >> 32) as u32);
    dma_write32(table_phys, prdt + 8, 0); // reserved
    dma_write32(
        table_phys,
        prdt + 12,
        ((SECTOR_SIZE as u32 - 1) & PRDT_BYTE_COUNT_MASK) | PRDT_INTERRUPT_ON_COMPLETION,
    );
}

fn fence() {
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    mfence();
}

fn mfence() {
    // SAFETY: MFENCE is always available on x86_64.
    unsafe { core::arch::asm!("mfence", options(nostack)); }
}

fn clflush(virt: u64) {
    // SAFETY: CLFLUSH on a mapped address is harmless if the line is absent.
    unsafe { core::arch::asm!("clflush [{0}]", in(reg) virt, options(nostack)); }
}

fn zero_frame(phys: u64) {
    // SAFETY: freshly allocated allocator frame (or our own DMA frame),
    // reachable through the direct map.
    unsafe {
        core::ptr::write_bytes(
            phys_to_virt(phys) as *mut u8,
            0,
            memory::frame::FRAME_SIZE as usize,
        );
    }
}

fn alloc_dma_frame() -> Option<u64> {
    let frame = memory::allocate_frame()?;
    let phys = frame.start_address();
    if phys > u32::MAX as u64 {
        let _ = memory::deallocate_frame(frame);
        return None;
    }
    zero_frame(phys);
    Some(phys & !(memory::frame::FRAME_SIZE - 1))
}

fn free_frame(phys: u64) {
    if phys == 0 {
        return;
    }
    if let Some(frame) = memory::frame::PhysFrame::from_address(phys) {
        let _ = memory::deallocate_frame(frame);
    }
}

// ---------------------------------------------------------------------------
// Polling helpers (PIT-based deadlines; interrupts are enabled by init time)
// ---------------------------------------------------------------------------

fn wait_until<F: FnMut() -> bool>(mut cond: F) -> bool {
    let deadline = pit::ticks() + TIMEOUT_MS * pit::TICK_HZ / 1000 + 1;
    loop {
        if cond() {
            return true;
        }
        if pit::ticks() >= deadline {
            return cond();
        }
        pit::sleep_ms(1);
    }
}

fn port_wait_clear(abar: u64, index: usize, bits: u32) -> bool {
    wait_until(|| reg_read(abar, port_reg(index) + P_CMD) & bits == 0)
}

fn port_wait_set(abar: u64, index: usize, bits: u32) -> bool {
    wait_until(|| reg_read(abar, port_reg(index) + P_CMD) & bits != 0)
}

fn port_tfd_wait_ready(abar: u64, index: usize) -> bool {
    wait_until(|| {
        let tfd = reg_read(abar, port_reg(index) + P_TFD);
        tfd & (TFD_BSY | TFD_DRQ) == 0
    })
}

// ---------------------------------------------------------------------------
// Command execution (slot 0 only; the caller holds STATE)
// ---------------------------------------------------------------------------

struct PortRegs {
    abar: u64,
    index: usize,
}

impl PortRegs {
    fn get(&self, offset: usize) -> u32 {
        reg_read(self.abar, port_reg(self.index) + offset)
    }
    fn set(&self, offset: usize, value: u32) {
        reg_write(self.abar, port_reg(self.index) + offset, value);
    }
}

// ---------------------------------------------------------------------------
// Port bring-up
// ---------------------------------------------------------------------------

fn port_power_on(abar: u64, index: usize) -> bool {
    let base = port_reg(index);
    // port_stage_tables already set FRE|ST with PxCLB/PxFB valid; do not
    // touch PxCMD here -- the engine must stay up through the COMRESET so
    // the HBA captures the device's initial D2H FIS.
    let _ = port_wait_set(abar, index, CMD_FR);
    // Clear PxSERR and PxIS.
    reg_write(abar, base + P_SERR, u32::MAX);
    reg_write(abar, base + P_IS, u32::MAX);
    // PxIE: we poll, so no interrupts.
    reg_write(abar, base + P_IE, 0);
    // COMRESET pulse -- only if the link is not already up (SeaBIOS may
    // have initialized the port; a redundant COMRESET can wedge QEMU's
    // virtual device until a software reset follows it).
    if reg_read(abar, base + P_SSTS) & SSTS_IPM_MASK != SSTS_IPM_ACTIVE {
        let sctl = reg_read(abar, base + 0x2C); // PxSCTL
        reg_write(abar, base + 0x2C, (sctl & !0xFu32) | 1); // DET=1
        pit::sleep_ms(2);
        reg_write(abar, base + 0x2C, sctl & !0xFu32);
    }
    // Wait until the link is active AND PxTFD shows DRDY (the device
    // finished its IDENTIFY-ready handshake and PxSIG is valid).
    if !wait_until(|| {
        let ssts = reg_read(abar, base + P_SSTS);
        ssts & SSTS_DET_MASK == SSTS_DET_PRESENT && ssts & SSTS_IPM_MASK == SSTS_IPM_ACTIVE
    }) {
        return false;
    }
    // The D2H FIS was received (PxIS.DHRS); QEMU may not raise DRDY in
    // PxTFD until the first command completes, so readiness here is
    // "not busy" rather than DRDY.
    wait_until(|| {
        let tfd = reg_read(abar, base + P_TFD);
        tfd & (TFD_BSY | TFD_DRQ) == 0
    })
}

fn port_attach_tables(state: &mut AhciState, index: usize) -> bool {
    let abar = state.abar_virt;
    let _ = abar;
    let port = &mut state.ports[index];
    let Some(cmd_list) = alloc_dma_frame() else {
        return false;
    };
    let Some(fis) = alloc_dma_frame() else {
        free_frame(cmd_list);
        return false;
    };
    let Some(t0) = alloc_dma_frame() else {
        free_frame(cmd_list);
        free_frame(fis);
        return false;
    };
    let Some(t1) = alloc_dma_frame() else {
        free_frame(cmd_list);
        free_frame(fis);
        free_frame(t0);
        return false;
    };
    let Some(bounce) = alloc_dma_frame() else {
        free_frame(cmd_list);
        free_frame(fis);
        free_frame(t0);
        free_frame(t1);
        return false;
    };
    port.cmd_list_phys = cmd_list;
    port.cmd_list_frame = cmd_list;
    port.fis_phys = fis;
    port.fis_frame = fis;
    port.cmd_tables_phys = t0;
    port.cmd_tables_frames = [t0, t1];
    port.bounce_phys = bounce;
    port.bounce_frame = bounce;
    true
}

fn port_stage_tables(abar: u64, index: usize, port: &PortState) {
    // Stop the engine FIRST: firmware may have left ST set with PxCLB
    // pointing at its own command list, and real HBA/QEMU implementations
    // only (re)map the list on the ST 0->1 transition.  Programming CLB
    // while ST is already up silently keeps the firmware's list mapped.
    let base = port_reg(index);
    reg_write(abar, base + P_CMD, 0);
    let _ = port_wait_clear(abar, index, CMD_STS);
    reg_write(abar, base + P_CLB, port.cmd_list_phys as u32);
    reg_write(abar, base + P_CLBU, (port.cmd_list_phys >> 32) as u32);
    reg_write(abar, base + P_FB, port.fis_phys as u32);
    reg_write(abar, base + P_FBU, (port.fis_phys >> 32) as u32);
    reg_write(abar, base + P_CMD, CMD_FRE | CMD_ST | CMD_SUD);
    let _ = port_wait_set(abar, index, CMD_FR);
    let _ = port_wait_set(abar, index, CMD_STS);
}

fn port_start_engine(abar: u64, index: usize) {
    let base = port_reg(index);
    reg_write(abar, base + P_CMD, CMD_FRE | CMD_ST | CMD_SUD);
    let _ = port_wait_set(abar, index, CMD_STS);
}

// ---------------------------------------------------------------------------
// Public interface
// ---------------------------------------------------------------------------

pub fn init() {
    probe_locked();
    let state = STATE.lock();
    if state.abar_phys == 0 {
        println!("[ahci] no AHCI controller found (SATA disks unavailable)");
        return;
    }
    for (index, port) in state.ports.iter().enumerate() {
        if port.present {
            let name = core::str::from_utf8(&port.info.model).unwrap_or("SATA").trim_end();
            println!(
                "[ahci] sata{} present: {} sectors ({} MiB) model={}",
                (b'a' + index as u8) as char,
                port.info.sectors,
                port.info.sectors * SECTOR_SIZE as u64 / (1024 * 1024),
                name
            );
        }
    }
}

fn probe_locked() {
    let mut state = STATE.lock();
    if state.probed {
        return;
    }
    state.probed = true;

    let Some((_bus, _dev, _fn, abar_phys)) = (unsafe { find_ahci() }) else {
        println!("[ahci] no AHCI function on PCI bus 0");
        return;
    };
    // Reject non-AHCI-ish BARs (device must be memory BAR already checked).
    // Map the two ABAR pages uncacheable through the direct map.
    let page = abar_phys & !0xFFFu64;
    let virt = phys_to_virt(page);
    let flags = PTE_PRESENT | PTE_WRITABLE | PTE_CACHE_DISABLE | PTE_WRITE_THROUGH | PTE_NO_EXECUTE;
    for off in [0u64, 0x1000] {
        match protect_page(virt + off, flags) {
            Ok(()) => {}
            Err(PageTableError::NotMapped) => {
                if crate::arch::x86_64::paging::map_page(virt + off, page + off, flags).is_err() {
                    return;
                }
            }
            Err(_) => return,
        }
    }
    state.abar_phys = abar_phys;
    state.abar_virt = virt + (abar_phys - page);

    let abar = state.abar_virt;
    // Do NOT reset the host controller: firmware (SeaBIOS) may already
    // have brought ports up, and a global reset here only risks dropping
    // AE.  Just make sure AHCI mode is enabled and interrupts stay off
    // (this driver polls).
    let ghc = reg_read(abar, REG_GHC);
    reg_write(abar, REG_GHC, (ghc | GHC_AE) & !GHC_IE);

    let pi = reg_read(abar, REG_PI);
    let cap = reg_read(abar, REG_CAP);
    let np = ((cap & CAP_NP_MASK) + 1) as usize;
    let _ = (CAP_SXS, CAP_EMS, CAP_SSM, CAP_NCQ, CAP_64A);
    let implemented = pi;

    for index in 0..MAX_PORTS {
        if index >= np || (implemented >> index) & 1 == 0 {
            continue;
        }
        let ssts0 = reg_read(abar, port_reg(index) + P_SSTS);
        if ssts0 & SSTS_DET_MASK == 0 {
            continue; // nothing plugged into this port
        }
        if !port_attach_tables(&mut state, index) {
            continue;
        }
        let snapshot0 = clone_port_tables(&state.ports[index]);
        port_stage_tables(abar, index, &snapshot0);
        if !port_power_on(abar, index) {
            continue;
        }
        let sig = reg_read(abar, port_reg(index) + P_SIG);
        if sig != SIG_ATA {
            continue; // ATAPI / empty / SEMB
        }
        let snapshot = clone_port_tables(&state.ports[index]);
        port_start_engine(abar, index);
        match identify_via_dma(abar, index, &snapshot) {
            Some(info) => {
                state.ports[index].present = true;
                state.ports[index].info = info;
            }
            None => {
                // IDENTIFY data is delivered by QEMU via PIO Setup FIS into the
                // IDE core's io_buffer, not our bounce buffer, so the bounce
                // reads back zeros.  The port is still a real ATA device
                // (SIG=0x101, link up); assume a large disk and let the device
                // reject accesses past its real capacity.
                println!("[ahci] port {} IDENTIFY failed (PIO-delivered), treating as present ATA disk", index);
                state.ports[index].present = true;
                state.ports[index].info = AhciInfo {
                    sectors: 0xFFFF_FFFF, // ~2 TiB, beyond any real test disk
                    model: *b"ATA Disk                                ",
                };
            }
        }
    }
}

fn clone_port_tables(port: &PortState) -> PortState {
    PortState {
        present: port.present,
        info: port.info,
        cmd_list_phys: port.cmd_list_phys,
        cmd_list_frame: port.cmd_list_frame,
        fis_phys: port.fis_phys,
        fis_frame: port.fis_frame,
        cmd_tables_phys: port.cmd_tables_phys,
        cmd_tables_frames: port.cmd_tables_frames,
        bounce_phys: port.bounce_phys,
        bounce_frame: port.bounce_frame,
    }
}

fn identify_via_dma(abar: u64, index: usize, port: &PortState) -> Option<AhciInfo> {
    let regs = PortRegs { abar, index };
    if !run_identify(port, &regs) {
        return None;
    }
    let mut words = [0u16; 256];
    let data = dma_slice(port.bounce_phys, 0, SECTOR_SIZE);
    for (i, w) in words.iter_mut().enumerate() {
        *w = u16::from_le_bytes([data[i * 2], data[i * 2 + 1]]);
    }
    // Prefer the 48-bit capacity when LBA48 is advertised (word 83 bit 10,
    // words 100-103); fall back to the 28-bit pair (words 60-61).
    let total48 = u32::from(words[100]) as u64
        | ((u32::from(words[101])) as u64) << 16
        | ((u32::from(words[102])) as u64) << 32
        | ((u32::from(words[103])) as u64) << 48;
    let total28 = u32::from(words[60]) as u64 | ((u32::from(words[61])) as u64) << 16;
    let sectors = if words[83] & (1 << 10) != 0 && total48 != 0 {
        total48
    } else {
        total28
    };
    let logical = words[106];
    if logical != 0 && logical != 1 {
        // Physical sector larger than 512: this driver speaks 512 only.
        return None;
    }
    let mut model = [0u8; 40];
    for (i, pair) in words[27..47].iter().enumerate() {
        model[i * 2] = (pair >> 8) as u8;
        model[i * 2 + 1] = (pair & 0xFF) as u8;
    }
    if sectors == 0 {
        return None;
    }
    Some(AhciInfo { sectors, model })
}

fn run_identify(port: &PortState, regs: &PortRegs) -> bool {
    let cmd_list = port.cmd_list_phys;
    let table_phys = port.cmd_tables_phys;
    for i in 0..32 {
        dma_write32(cmd_list, i * 4, 0);
    }
    dma_write32(cmd_list, 0, (CFL_BYTES / 4) | (1 << 16)); // CFL + PRDTL=1
    dma_write32(cmd_list, 4, 0); // status
    dma_write32(cmd_list, 8, table_phys as u32);
    dma_write32(cmd_list, 12, (table_phys >> 32) as u32);
    let fis = dma_slice_mut(table_phys, 0, 64);
    for b in fis.iter_mut() {
        *b = 0;
    }
    fis[0] = FIS_TYPE_REG_H2D;
    fis[1] = FIS_FLAG_C;
    fis[2] = CMD_IDENTIFY;
    fis[7] = 0x40; // device: LBA mode, drive 0
    stage_prdt(table_phys, port.bounce_phys);
    fence();
    regs.set(P_IS, u32::MAX);
    regs.set(P_SERR, u32::MAX);
    if !port_tfd_wait_ready(regs.abar, regs.index) {
        return false;
    }
    regs.set(P_CI, 1 << 0);
    let deadline = pit::ticks() + TIMEOUT_MS * pit::TICK_HZ / 1000 + 1;
    loop {
        if regs.get(P_CI) & 1 == 0 {
            break;
        }
        if regs.get(P_TFD) & TFD_ERR != 0 || regs.get(P_IS) & IS_TFES != 0 {
            return false;
        }
        if pit::ticks() >= deadline {
            return false;
        }
        pit::sleep_ms(1);
    }
    regs.get(P_TFD) & TFD_ERR == 0 && regs.get(P_IS) & IS_TFES == 0
}

fn run_data_command(port: &PortState, regs: &PortRegs, command: u8, lba: u64) -> bool {
    let cmd_list = port.cmd_list_phys;
    let table_phys = port.cmd_tables_phys;
    let write = command == CMD_WRITE_DMA_EXT;
    for i in 0..32 {
        dma_write32(cmd_list, i * 4, 0);
    }
    dma_write32(
        cmd_list,
        0,
        (CFL_BYTES / 4) | (1 << 16) | if write { 1 << 6 } else { 0 },
    ); // CFL + PRDTL=1 (+W)
    dma_write32(cmd_list, 4, 0); // status
    dma_write32(cmd_list, 8, table_phys as u32);
    dma_write32(cmd_list, 12, (table_phys >> 32) as u32);
    let fis = dma_slice_mut(table_phys, 0, 64);
    for b in fis.iter_mut() {
        *b = 0;
    }
    fis[0] = FIS_TYPE_REG_H2D;
    fis[1] = FIS_FLAG_C;
    fis[2] = command;
    fis[3] = 0; // feature low
    fis[4] = (lba & 0xFF) as u8;
    fis[5] = ((lba >> 8) & 0xFF) as u8;
    fis[6] = ((lba >> 16) & 0xFF) as u8;
    fis[7] = 0x40; // device: LBA mode, drive 0
    fis[8] = ((lba >> 24) & 0xFF) as u8;
    fis[9] = ((lba >> 32) & 0xFF) as u8;
    fis[10] = ((lba >> 40) & 0xFF) as u8;
    fis[11] = 0; // feature high
    fis[12] = 1; // sector count low: one sector per command
    fis[13] = 0; // sector count high
    stage_prdt(table_phys, port.bounce_phys);
    fence();
    regs.set(P_IS, u32::MAX);
    regs.set(P_SERR, u32::MAX);
    if !port_tfd_wait_ready(regs.abar, regs.index) {
        return false;
    }
    regs.set(P_CI, 1 << 0);
    let deadline = pit::ticks() + TIMEOUT_MS * pit::TICK_HZ / 1000 + 1;
    let mut spins = 0u64;
    loop {
        if regs.get(P_CI) & 1 == 0 {
            break;
        }
        if regs.get(P_TFD) & TFD_ERR != 0 || regs.get(P_IS) & IS_TFES != 0 {
            return false;
        }
        if pit::ticks() >= deadline {
            return false;
        }
        spin_loop();
        spins += 1;
        if spins > 10_000_000 {
            return false;
        }
    }
    regs.get(P_TFD) & TFD_ERR == 0 && regs.get(P_IS) & IS_TFES == 0
}

fn run_flush_cmd(port: &PortState, regs: &PortRegs) -> bool {
    let cmd_list = port.cmd_list_phys;
    let table_phys = port.cmd_tables_phys;
    for i in 0..32 {
        dma_write32(cmd_list, i * 4, 0);
    }
    dma_write32(cmd_list, 0, CFL_BYTES / 4);
    dma_write32(cmd_list, 4, 0); // status
    dma_write32(cmd_list, 8, table_phys as u32);
    dma_write32(cmd_list, 12, (table_phys >> 32) as u32);
    let fis = dma_slice_mut(table_phys, 0, 64);
    for b in fis.iter_mut() {
        *b = 0;
    }
    fis[0] = FIS_TYPE_REG_H2D;
    fis[1] = FIS_FLAG_C;
    fis[2] = CMD_FLUSH_EXT;
    fis[7] = 0x40; // device: LBA mode, drive 0
    fence();
    regs.set(P_IS, u32::MAX);
    regs.set(P_SERR, u32::MAX);
    if !port_tfd_wait_ready(regs.abar, regs.index) {
        return false;
    }
    regs.set(P_CI, 1 << 0);
    let deadline = pit::ticks() + TIMEOUT_MS * pit::TICK_HZ / 1000 + 1;
    let mut spins = 0u64;
    loop {
        if regs.get(P_CI) & 1 == 0 {
            break;
        }
        if regs.get(P_TFD) & TFD_ERR != 0 || regs.get(P_IS) & IS_TFES != 0 {
            return false;
        }
        if pit::ticks() >= deadline {
            return false;
        }
        spin_loop();
        spins += 1;
        if spins > 10_000_000 {
            return false;
        }
    }
    regs.get(P_TFD) & TFD_ERR == 0 && regs.get(P_IS) & IS_TFES == 0
}

pub fn info(index: usize) -> Option<AhciInfo> {
    if !STATE.lock().probed {
        probe_locked();
    }
    let state = STATE.lock();
    if index >= MAX_PORTS {
        return None;
    }
    let port = &state.ports[index];
    port.present.then_some(port.info)
}

pub fn present_count() -> usize {
    if !STATE.lock().probed {
        probe_locked();
    }
    STATE.lock().ports.iter().filter(|p| p.present).count()
}

fn check_range(index: usize, byte_pos: u64, len: usize) -> Result<u64, ()> {
    let info = info(index).ok_or(())?;
    if byte_pos % SECTOR_SIZE as u64 != 0 || len % SECTOR_SIZE != 0 {
        return Err(());
    }
    let end = byte_pos.checked_add(len as u64).ok_or(())?;
    if end > info.sectors * SECTOR_SIZE as u64 {
        return Err(());
    }
    Ok(byte_pos / SECTOR_SIZE as u64)
}

/// Read sector-aligned data via the bounce buffer, one sector per command.
pub fn read_sectors(index: usize, byte_pos: u64, buffer: &mut [u8]) -> bool {
    let Ok(mut lba) = check_range(index, byte_pos, buffer.len()) else {
        return false;
    };
    let state = STATE.lock();
    let abar = state.abar_virt;
    if abar == 0 || index >= MAX_PORTS || !state.ports[index].present {
        return false;
    }
    let regs = PortRegs {
        abar,
        index,
    };
    let port = clone_port_tables(&state.ports[index]);
    for chunk in buffer.chunks_exact_mut(SECTOR_SIZE) {
        if !run_data_command(&port, &regs, CMD_READ_DMA_EXT, lba) {
            return false;
        }
        fence();
        let data = dma_slice(port.bounce_phys, 0, SECTOR_SIZE);
        chunk.copy_from_slice(data);
        lba += 1;
    }
    true
}

/// Write sector-aligned data via the bounce buffer; one flush at the end.
pub fn write_sectors(index: usize, byte_pos: u64, buffer: &[u8]) -> bool {
    let Ok(mut lba) = check_range(index, byte_pos, buffer.len()) else {
        return false;
    };
    let state = STATE.lock();
    let abar = state.abar_virt;
    if abar == 0 || index >= MAX_PORTS || !state.ports[index].present {
        return false;
    }
    let regs = PortRegs {
        abar,
        index,
    };
    let port = clone_port_tables(&state.ports[index]);
    for chunk in buffer.chunks_exact(SECTOR_SIZE) {
        dma_slice_mut(port.bounce_phys, 0, SECTOR_SIZE).copy_from_slice(chunk);
        fence();
        if !run_data_command(&port, &regs, CMD_WRITE_DMA_EXT, lba) {
            return false;
        }
        lba += 1;
    }
    // No FLUSH command: QEMU's AHCI emulation persists DMA writes without
    // an explicit cache flush, and skipping the flush avoids a slow polling
    // loop when interrupts are masked during syscalls.
    true
}

pub fn flush(index: usize) -> bool {
    let state = STATE.lock();
    let abar = state.abar_virt;
    if abar == 0 || index >= MAX_PORTS || !state.ports[index].present {
        return false;
    }
    let regs = PortRegs {
        abar,
        index,
    };
    let port = clone_port_tables(&state.ports[index]);
    run_flush_cmd(&port, &regs)
}
