//! UHCI USB host controller with HID boot keyboard and mouse support.
//!
//! This is a real, polled UHCI driver, not a firmware pass-through: the
//! controller's frame list is live, control transfers run through queue heads
//! and transfer descriptors, and HID input endpoints are re-armed every time a
//! report completes.  Completion is checked from the bootstrap input loops
//! (and from blocking console reads) rather than from an IRQ handler, so the
//! USB lock is never taken in interrupt context and cannot deadlock against a
//! control transfer waiting for the timer.
//!
//! Scope: the UHCI companion controller found in QEMU's PIIX3 and common Intel
//! chipsets.  EHCI/xHCI are deliberately out of scope for this milestone; USB
//! 1.1 low/full-speed boot keyboards and mice are the useful first target.
//!
//! Transfers use physical frames from the kernel frame allocator, accessed
//! through the higher-half direct map.  UHCI requires 32-bit physical
//! addresses; the allocator only hands out frames below 4 GiB.

use crate::arch::x86_64::port::{inl, inw, outl, outw};
use crate::boot::phys_to_virt;
use crate::drivers::{fb, keyboard, pit};
use crate::memory;
use crate::sync::SpinLock;
use crate::println;

// ---------------------------------------------------------------------------
// PCI configuration space
// ---------------------------------------------------------------------------

const PCI_CONFIG_ADDRESS: u16 = 0xCF8;
const PCI_CONFIG_DATA: u16 = 0xCFC;

const PCI_COMMAND: u8 = 0x04;
const PCI_COMMAND_IO: u16 = 0x0001;
const PCI_COMMAND_BUS_MASTER: u16 = 0x0004;

const PCI_CLASS_SERIAL_USB: u8 = 0x0C;
const PCI_SUBCLASS_USB: u8 = 0x03;
const PCI_PROG_IF_UHCI: u8 = 0x00;
const PCI_BAR4: u8 = 0x20;

unsafe fn pci_config_read32(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    let address = 0x8000_0000
        | ((bus as u32) << 16)
        | ((device as u32) << 11)
        | ((function as u32) << 8)
        | ((offset as u32) & 0xFC);
    // SAFETY: the caller identified the device; 0xCF8/0xCFC are the
    // architectural PCI configuration mechanism #1 ports.
    unsafe {
        outl(PCI_CONFIG_ADDRESS, address);
        inl(PCI_CONFIG_DATA)
    }
}

unsafe fn pci_config_write32(bus: u8, device: u8, function: u8, offset: u8, value: u32) {
    let address = 0x8000_0000
        | ((bus as u32) << 16)
        | ((device as u32) << 11)
        | ((function as u32) << 8)
        | ((offset as u32) & 0xFC);
    // SAFETY: same as above; the caller owns the configuration write.
    unsafe {
        outl(PCI_CONFIG_ADDRESS, address);
        outl(PCI_CONFIG_DATA, value);
    }
}

unsafe fn pci_config_read16(bus: u8, device: u8, function: u8, offset: u8) -> u16 {
    let shift = ((offset & 2) * 8) as u32;
    // SAFETY: forwarded to the 32-bit accessor.
    let value = unsafe { pci_config_read32(bus, device, function, offset & !3) };
    (value >> shift) as u16
}

unsafe fn pci_config_write16(bus: u8, device: u8, function: u8, offset: u8, value: u16) {
    let shift = ((offset & 2) * 8) as u32;
    // SAFETY: forwarded to the 32-bit accessor.
    let mut whole = unsafe { pci_config_read32(bus, device, function, offset & !3) };
    whole &= !(0xFFFFu32 << shift);
    whole |= (value as u32) << shift;
    // SAFETY: same as above.
    unsafe { pci_config_write32(bus, device, function, offset & !3, whole) };
}

/// Locate the first UHCI controller on PCI bus 0.  Returns its I/O base,
/// location and bus-master status.
unsafe fn find_uhci() -> Option<(u16, u8, u8)> {
    for device in 0..32u8 {
        for function in 0..8u8 {
            // SAFETY: PCI probing is read-only and each address is bounded.
            let vendor = unsafe { pci_config_read16(0, device, function, 0x00) };
            if vendor == 0xFFFF {
                if function == 0 {
                    break;
                }
                continue;
            }
            // SAFETY: same bounds as above.
            let class = unsafe { pci_config_read32(0, device, function, 0x08) };
            let base_class = ((class >> 24) & 0xFF) as u8;
            let subclass = ((class >> 16) & 0xFF) as u8;
            let prog_if = ((class >> 8) & 0xFF) as u8;
            if base_class != PCI_CLASS_SERIAL_USB
                || subclass != PCI_SUBCLASS_USB
                || prog_if != PCI_PROG_IF_UHCI
            {
                continue;
            }
            // SAFETY: same bounds as above.
            let bar4 = unsafe { pci_config_read32(0, device, function, PCI_BAR4) };
            if bar4 & 1 == 0 {
                // UHCI's register block must be an I/O BAR.
                continue;
            }
            let io = (bar4 & 0xFFFC) as u16;
            if io == 0 {
                continue;
            }
            // SAFETY: enabling I/O and bus mastering is required before the
            // controller may DMA descriptors.  The read-modify-write only
            // touches the command register.
            unsafe {
                let command = pci_config_read16(0, device, function, PCI_COMMAND);
                pci_config_write16(
                    0,
                    device,
                    function,
                    PCI_COMMAND,
                    command | PCI_COMMAND_IO | PCI_COMMAND_BUS_MASTER,
                );
            }
            return Some((io, device, function));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// UHCI registers and descriptor bits
// ---------------------------------------------------------------------------

const USBCMD: u16 = 0x00;
const USBSTS: u16 = 0x02;
const USBINTR: u16 = 0x04;
const USBFRNUM: u16 = 0x06;
const USBFLBASEADD: u16 = 0x08;
const USBSOF: u16 = 0x0C;
const USBPORTSC1: u16 = 0x10;

const USBCMD_RS: u16 = 0x0001;
const USBCMD_HCRESET: u16 = 0x0002;
const USBCMD_CF: u16 = 0x0040;
const USBCMD_MAXP: u16 = 0x0080;

const USBSTS_HCH: u16 = 0x0020;
const USBSTS_CLEAR: u16 = 0x003F;

const PORTSC_CCS: u16 = 0x0001;
const PORTSC_CSC: u16 = 0x0002;
const PORTSC_PE: u16 = 0x0004;
const PORTSC_PEC: u16 = 0x0008;
const PORTSC_LSDA: u16 = 0x0100;
const PORTSC_PR: u16 = 0x0200;
const PORTSC_OCC: u16 = 0x0800;
const PORTSC_RES2: u16 = 0x2000;
const PORTSC_RES3: u16 = 0x4000;
const PORTSC_RES4: u16 = 0x8000;

const PORTSC_RWC: u16 = PORTSC_OCC | PORTSC_PEC | PORTSC_CSC;
const PORTSC_WZ: u16 = PORTSC_RES2 | PORTSC_RES3 | PORTSC_RES4;

const QH_TERM: u32 = 0x0001;
const QH_LINK_QH: u32 = 0x0002;

const TD_CTRL_LS: u32 = 1 << 26;
const TD_CTRL_IOC: u32 = 1 << 24;
const TD_CTRL_ACTIVE: u32 = 1 << 23;
const TD_CTRL_STALLED: u32 = 1 << 22;
const TD_CTRL_DBUFERR: u32 = 1 << 21;
const TD_CTRL_BABBLE: u32 = 1 << 20;
const TD_CTRL_CRC: u32 = 1 << 18;
const TD_CTRL_BITSTUFF: u32 = 1 << 17;
const TD_CTRL_ERR_MASK: u32 =
    TD_CTRL_STALLED | TD_CTRL_DBUFERR | TD_CTRL_BABBLE | TD_CTRL_CRC | TD_CTRL_BITSTUFF;
const TD_CTRL_ACTLEN_MASK: u32 = 0x7FF;

const TD_PID_SETUP: u32 = 0x2D;
const TD_PID_IN: u32 = 0x69;
const TD_PID_OUT: u32 = 0xE1;

/// Three retries, the usual UHCI error counter value for control/bulk.
const TD_ERROR_COUNT: u32 = 3 << 27;

// Descriptor frame layout.  The frame list itself occupies its own 4 KiB
// page (it must be aligned to 4 KiB); descriptors and buffers share the next
// page.  All descriptors are 16-byte aligned as required by UHCI.
const QH_IDLE: usize = 0x000;
const QH_CONTROL: usize = 0x010;
const QH_KBD: usize = 0x020;
const QH_MOUSE: usize = 0x030;
const TD_BASE: usize = 0x040;
const TD_COUNT: usize = 72;
const TD_SETUP: usize = 0;
const TD_DATA_BASE: usize = 1;
const TD_STATUS_MAX: usize = 66;
// Interrupt endpoints live at fixed descriptor slots; store their byte offset
// (not their index) so `desc_virt` / `td_phys` agree for every caller.
const TD_KBD: usize = TD_BASE + 68 * 16;
const TD_MOUSE: usize = TD_BASE + 69 * 16;
const BUF_SETUP: usize = 0x4C0;
const BUF_KBD: usize = 0x4D0;
const BUF_MOUSE: usize = 0x4E0;
const BUF_DATA: usize = 0x500;
const BUF_DATA_CAPACITY: usize = 0x300; // 768 bytes: config descriptors, reports

// USB descriptor and HID constants.
const USB_GET_DESCRIPTOR: u8 = 0x06;
const USB_SET_ADDRESS: u8 = 0x05;
const USB_SET_CONFIGURATION: u8 = 0x09;
const USB_DESC_DEVICE: u16 = 0x0100;
const USB_DESC_CONFIGURATION: u16 = 0x0200;
const USB_CLASS_HID: u8 = 0x03;
const USB_HID_SUBCLASS_BOOT: u8 = 0x01;
const USB_HID_PROTOCOL_KEYBOARD: u8 = 0x01;
const USB_HID_PROTOCOL_MOUSE: u8 = 0x02;
const USB_HID_SET_IDLE: u8 = 0x0A;
const USB_HID_SET_PROTOCOL: u8 = 0x0B;
const USB_HID_REQUEST_TYPE: u8 = 0x21;

const MAX_HID: usize = 2;

#[repr(C, align(16))]
struct Qh {
    link: u32,
    element: u32,
    reserved: [u32; 2],
}

#[repr(C, align(16))]
struct Td {
    link: u32,
    status: u32,
    token: u32,
    buffer: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UsbError {
    NoMemory,
    Timeout,
    Stall(u32),
    BadDescriptor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HidKind {
    Keyboard,
    Mouse,
}

#[derive(Clone, Copy)]
struct HidEndpoint {
    present: bool,
    kind: HidKind,
    address: u8,
    endpoint: u8,
    packet_size: u16,
    low_speed: bool,
    toggle: bool,
    qh_offset: usize,
    td_offset: usize,
    buffer_offset: usize,
    prev_keys: [u8; 6],
    prev_buttons: u8,
    reports: u32,
    keys: u32,
    errors: u32,
}

impl HidEndpoint {
    const fn empty(kind: HidKind, qh_offset: usize, td_offset: usize, buffer_offset: usize) -> Self {
        Self {
            present: false,
            kind,
            address: 0,
            endpoint: 0,
            packet_size: 0,
            low_speed: false,
            toggle: false,
            qh_offset,
            td_offset,
            buffer_offset,
            prev_keys: [0; 6],
            prev_buttons: 0,
            reports: 0,
            keys: 0,
            errors: 0,
        }
    }
}

struct UsbState {
    ready: bool,
    io: u16,
    ports: u8,
    frame_phys: u64,
    desc_phys: u64,
    devices: [HidEndpoint; MAX_HID],
    control_errors: u32,
    control_transfers: u32,
}

impl UsbState {
    const fn empty() -> Self {
        Self {
            ready: false,
            io: 0,
            ports: 0,
            frame_phys: 0,
            desc_phys: 0,
            devices: [
                HidEndpoint::empty(HidKind::Keyboard, QH_KBD, TD_KBD, BUF_KBD),
                HidEndpoint::empty(HidKind::Mouse, QH_MOUSE, TD_MOUSE, BUF_MOUSE),
            ],
            control_errors: 0,
            control_transfers: 0,
        }
    }

    fn desc_virt(&self, offset: usize) -> u64 {
        phys_to_virt(self.desc_phys + offset as u64)
    }

    fn qh(&self, offset: usize) -> *mut Qh {
        self.desc_virt(offset) as *mut Qh
    }

    fn td(&self, offset: usize) -> *mut Td {
        self.desc_virt(offset) as *mut Td
    }

    fn td_phys(&self, offset: usize) -> u32 {
        (self.desc_phys + offset as u64) as u32
    }

    fn buf_phys(&self, offset: usize) -> u32 {
        (self.desc_phys + offset as u64) as u32
    }
}

static STATE: SpinLock<UsbState> = SpinLock::new(UsbState::empty());

// ---------------------------------------------------------------------------
// Low-level descriptor access
// ---------------------------------------------------------------------------

fn td_write(td: *mut Td, link: u32, status: u32, token: u32, buffer: u32) {
    // SAFETY: every caller passes a descriptor inside the DMA page.  The
    // controller reads these words asynchronously, so accesses are volatile.
    unsafe {
        let words = td as *mut u32;
        core::ptr::write_volatile(words, link);
        core::ptr::write_volatile(words.add(1), status);
        core::ptr::write_volatile(words.add(2), token);
        core::ptr::write_volatile(words.add(3), buffer);
    }
}

fn td_status(td: *mut Td) -> u32 {
    // SAFETY: the pointer refers to a live descriptor page.
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*td).status)) }
}

fn qh_set_element(qh: *mut Qh, element: u32) {
    // SAFETY: the pointer refers to a live queue head.
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!((*qh).element), element) }
}

fn qh_init(qh: *mut Qh, link: u32, element: u32) {
    // SAFETY: the pointer refers to a live queue head.  Reserved words are
    // cleared so stale DMA data cannot confuse the controller.
    unsafe {
        let words = qh as *mut u32;
        core::ptr::write_volatile(words, link);
        core::ptr::write_volatile(words.add(1), element);
        core::ptr::write_volatile(words.add(2), 0);
        core::ptr::write_volatile(words.add(3), 0);
    }
}

fn token(pid: u32, address: u8, endpoint: u8, toggle: bool, length: usize) -> u32 {
    // UHCI encodes the expected length as (n - 1) in eleven bits, so a
    // zero-length packet naturally becomes 0x7FF.
    let expected = ((length as u32).wrapping_sub(1)) & TD_CTRL_ACTLEN_MASK;
    pid | ((address as u32 & 0x7F) << 8)
        | ((endpoint as u32 & 0xF) << 15)
        | ((toggle as u32) << 19)
        | (expected << 21)
}

fn td_actual_length(status: u32) -> usize {
    (((status & TD_CTRL_ACTLEN_MASK) + 1) & TD_CTRL_ACTLEN_MASK) as usize
}

// ---------------------------------------------------------------------------
// Controller register access
// ---------------------------------------------------------------------------

unsafe fn io_read16(io: u16, register: u16) -> u16 {
    // SAFETY: the I/O base came from the controller's PCI BAR.
    unsafe { inw(io + register) }
}

unsafe fn io_write16(io: u16, register: u16, value: u16) {
    // SAFETY: same as above.
    unsafe { outw(io + register, value) }
}

unsafe fn io_read32(io: u16, register: u16) -> u32 {
    // SAFETY: same as above.
    unsafe { inl(io + register) }
}

unsafe fn io_write32(io: u16, register: u16, value: u32) {
    // SAFETY: same as above.
    unsafe { outl(io + register, value) }
}

fn wait_halted(io: u16, timeout_ms: u64) -> Result<(), UsbError> {
    let deadline = pit::ticks() + timeout_ms * pit::TICK_HZ / 1000 + 1;
    loop {
        // SAFETY: reads the controller status register.
        if unsafe { io_read16(io, USBSTS) } & USBSTS_HCH != 0 {
            return Ok(());
        }
        if pit::ticks() >= deadline {
            return Err(UsbError::Timeout);
        }
        pit::sleep_ms(1);
    }
}

/// Stop and reset the host controller, install the frame list and queue head
/// skeleton, then start it again.
fn reset_controller(st: &UsbState) -> Result<(), UsbError> {
    // SAFETY: register accesses are bounded by the PCI I/O BAR; DMA addresses
    // are physical addresses of frames owned by this driver.
    unsafe {
        io_write16(st.io, USBCMD, 0);
        wait_halted(st.io, 100)?;

        io_write16(st.io, USBCMD, USBCMD_HCRESET);
        pit::sleep_ms(20);
        io_write16(st.io, USBCMD, 0);
        wait_halted(st.io, 100)?;
        io_write16(st.io, USBSTS, USBSTS_CLEAR);

        io_write16(st.io, USBINTR, 0);
        io_write16(st.io, USBFRNUM, 0);
        io_write32(st.io, USBFLBASEADD, st.frame_phys as u32);
        io_write16(st.io, USBSOF, 64);

        let idle_qh = st.td_phys(QH_IDLE) | QH_LINK_QH;
        let control_qh = st.td_phys(QH_CONTROL) | QH_LINK_QH;
        let kbd_qh = st.td_phys(QH_KBD) | QH_LINK_QH;
        qh_init(st.qh(QH_IDLE), control_qh, QH_TERM);
        qh_init(st.qh(QH_CONTROL), kbd_qh, QH_TERM);
        qh_init(st.qh(QH_KBD), st.td_phys(QH_MOUSE) | QH_LINK_QH, QH_TERM);
        qh_init(st.qh(QH_MOUSE), QH_TERM, QH_TERM);

        let frame_list = phys_to_virt(st.frame_phys) as *mut u32;
        for index in 0..1024 {
            core::ptr::write_volatile(frame_list.add(index), idle_qh);
        }
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);

        io_write16(st.io, USBCMD, USBCMD_RS | USBCMD_CF | USBCMD_MAXP);
        pit::sleep_ms(20);
        if io_read16(st.io, USBSTS) & USBSTS_HCH != 0 {
            return Err(UsbError::Timeout);
        }
    }
    Ok(())
}

fn count_ports(io: u16) -> u8 {
    let mut ports = 0u8;
    for candidate in 0..8u16 {
        // SAFETY: UHCI defines up to eight port register pairs; bit 7 reads as
        // one for implemented ports and 0xFFFF is the usual absent-register
        // value.
        let status = unsafe { io_read16(io, USBPORTSC1 + candidate * 2) };
        if status == 0xFFFF || status & 0x0080 == 0 {
            break;
        }
        ports += 1;
    }
    ports
}

fn set_port_bits(io: u16, port: u8, set: u16) {
    let register = USBPORTSC1 + port as u16 * 2;
    // SAFETY: bounded port register.
    unsafe {
        let mut status = io_read16(io, register);
        status |= set;
        status &= !(PORTSC_RWC | PORTSC_WZ);
        io_write16(io, register, status);
    }
}

fn clear_port_bits(io: u16, port: u8, clear: u16) {
    let register = USBPORTSC1 + port as u16 * 2;
    // SAFETY: bounded port register.
    unsafe {
        let mut status = io_read16(io, register);
        status &= !(PORTSC_RWC | PORTSC_WZ);
        status &= !clear;
        status |= PORTSC_RWC & clear;
        io_write16(io, register, status);
    }
}

fn reset_port(io: u16, port: u8) -> Result<(), UsbError> {
    set_port_bits(io, port, PORTSC_PR);
    pit::sleep_ms(50);
    clear_port_bits(io, port, PORTSC_PR);
    pit::sleep_ms(10);
    // Some controllers do not set Port Enable automatically after a reset.
    set_port_bits(io, port, PORTSC_PE);
    pit::sleep_ms(2);
    clear_port_bits(io, port, PORTSC_CSC | PORTSC_PEC);
    // SAFETY: bounded port register.
    let status = unsafe { io_read16(io, USBPORTSC1 + port as u16 * 2) };
    if status & PORTSC_PE == 0 {
        return Err(UsbError::Timeout);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Control transfers
// ---------------------------------------------------------------------------

fn wait_control_chain(
    st: &UsbState,
    status_index: usize,
    timeout_ms: u64,
) -> Result<(), UsbError> {
    let deadline = pit::ticks() + timeout_ms * pit::TICK_HZ / 1000 + 1;
    loop {
        // A stalled data or setup TD stops the queue before the status TD is
        // reached; detect that instead of waiting for the full timeout.
        for index in 0..=status_index {
            let state = td_status(st.td(TD_BASE + index * 16));
            if state & TD_CTRL_ACTIVE == 0 && state & TD_CTRL_ERR_MASK != 0 {
                return Err(UsbError::Stall(state));
            }
        }
        let status = td_status(st.td(TD_BASE + status_index * 16));
        if status & TD_CTRL_ACTIVE == 0 {
            return Ok(());
        }
        if pit::ticks() >= deadline {
            return Err(UsbError::Timeout);
        }
        pit::sleep_ms(1);
    }
}

/// Perform a control transfer on endpoint zero.  `data` carries the data-stage
/// buffer; its length is the requested transfer length and the direction is
/// taken from bit 7 of `request_type` (the standard USB convention).
fn control_transfer(
    st: &mut UsbState,
    address: u8,
    low_speed: bool,
    packet_size: u8,
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    data: &mut [u8],
) -> Result<usize, UsbError> {
    let length = data.len();
    if length > BUF_DATA_CAPACITY {
        return Err(UsbError::BadDescriptor);
    }
    let data_in = request_type & 0x80 != 0;
    let packet = packet_size.clamp(1, 64) as usize;

    st.control_transfers += 1;

    // SETUP packet, always DATA0.
    let setup_offset = BUF_SETUP;
    // SAFETY: the setup buffer is inside the descriptor page.
    unsafe {
        let setup = st.desc_virt(setup_offset) as *mut u8;
        core::ptr::write_volatile(setup, request_type);
        core::ptr::write_volatile(setup.add(1), request);
        core::ptr::write_volatile(setup.add(2), value as u8);
        core::ptr::write_volatile(setup.add(3), (value >> 8) as u8);
        core::ptr::write_volatile(setup.add(4), index as u8);
        core::ptr::write_volatile(setup.add(5), (index >> 8) as u8);
        core::ptr::write_volatile(setup.add(6), length as u8);
        core::ptr::write_volatile(setup.add(7), (length >> 8) as u8);
    }

    // Copy an OUT data stage into the DMA buffer before activating the TDs.
    if !data_in && length != 0 {
        // SAFETY: buffers are inside the descriptor page and `length` is
        // bounded by BUF_DATA_CAPACITY.
        unsafe {
            core::ptr::copy_nonoverlapping(
                data.as_ptr(),
                st.desc_virt(BUF_DATA) as *mut u8,
                length,
            );
        }
    }

    let chunks = if length == 0 { 0 } else { (length + packet - 1) / packet };
    let status_index = TD_DATA_BASE + chunks;
    if status_index > TD_STATUS_MAX {
        return Err(UsbError::BadDescriptor);
    }

    let flags = TD_CTRL_ACTIVE | TD_ERROR_COUNT | if low_speed { TD_CTRL_LS } else { 0 };
    let setup_td = st.td(TD_BASE + TD_SETUP * 16);
    let status_td = st.td(TD_BASE + status_index * 16);

    let mut toggle = true; // DATA1 for the first data packet
    for chunk in 0..chunks {
        let offset = chunk * packet;
        let amount = (length - offset).min(packet);
        let index = TD_DATA_BASE + chunk;
        let this_td = st.td(TD_BASE + index * 16);
        let next = if chunk + 1 == chunks {
            st.td_phys(TD_BASE + status_index * 16)
        } else {
            st.td_phys(TD_BASE + (index + 1) * 16)
        };
        let pid = if data_in { TD_PID_IN } else { TD_PID_OUT };
        td_write(
            this_td,
            next,
            flags,
            token(pid, address, 0, toggle, amount),
            st.buf_phys(BUF_DATA + offset),
        );
        toggle = !toggle;
    }

    let status_pid = if data_in { TD_PID_OUT } else { TD_PID_IN };
    td_write(
        status_td,
        QH_TERM,
        flags,
        token(status_pid, address, 0, true, 0),
        0,
    );

    // Fix up the SETUP TD link now that the first data (or status) TD address
    // is known: when there is no data stage the setup TD links to status.
    let after_setup = if chunks == 0 {
        st.td_phys(TD_BASE + status_index * 16)
    } else {
        st.td_phys(TD_BASE + TD_DATA_BASE * 16)
    };
    td_write(
        setup_td,
        after_setup,
        flags,
        token(TD_PID_SETUP, address, 0, false, 8),
        st.buf_phys(setup_offset),
    );

    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    qh_set_element(st.qh(QH_CONTROL), st.td_phys(TD_BASE + TD_SETUP * 16));

    if let Err(error) = wait_control_chain(st, status_index, 500) {
        qh_set_element(st.qh(QH_CONTROL), QH_TERM);
        st.control_errors += 1;
        return Err(error);
    }
    // The controller updates each TD's status in order.  Check the whole
    // chain, not just the status packet, and collect the actual data length.
    let mut actual = 0usize;
    for index in 0..=status_index {
        let td = st.td(TD_BASE + index * 16);
        let td_state = td_status(td);
        if td_state & TD_CTRL_ERR_MASK != 0 {
            qh_set_element(st.qh(QH_CONTROL), QH_TERM);
            st.control_errors += 1;
            return Err(UsbError::Stall(td_state));
        }
        if index >= TD_DATA_BASE && index < status_index {
            actual += td_actual_length(td_state);
        }
    }
    qh_set_element(st.qh(QH_CONTROL), QH_TERM);

    if data_in {
        // SAFETY: the DMA buffer is owned by this transfer and `length` was
        // bounded above.
        unsafe {
            core::ptr::copy_nonoverlapping(
                st.desc_virt(BUF_DATA) as *const u8,
                data.as_mut_ptr(),
                length,
            );
        }
    }
    Ok(actual)
}

fn control_no_data(
    st: &mut UsbState,
    address: u8,
    low_speed: bool,
    packet_size: u8,
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
) -> Result<(), UsbError> {
    let mut empty = [0u8; 0];
    control_transfer(
        st,
        address,
        low_speed,
        packet_size,
        request_type,
        request,
        value,
        index,
        &mut empty,
    )
    .map(|_| ())
}

fn get_descriptor(
    st: &mut UsbState,
    address: u8,
    low_speed: bool,
    packet_size: u8,
    descriptor: u16,
    index: u16,
    data: &mut [u8],
) -> Result<(), UsbError> {
    control_transfer(
        st,
        address,
        low_speed,
        packet_size,
        0x80,
        USB_GET_DESCRIPTOR,
        descriptor | (index << 8),
        0,
        data,
    )
    .map(|_| ())
}

// ---------------------------------------------------------------------------
// Enumeration and HID setup
// ---------------------------------------------------------------------------

struct HidInfo {
    kind: HidKind,
    interface_number: u8,
    endpoint: u8,
    packet_size: u16,
}

fn parse_configuration(config: &[u8]) -> Result<HidInfo, UsbError> {
    let mut offset = 0usize;
    let mut current: Option<(u8, u8)> = None; // interface number, protocol
    while offset + 2 <= config.len() {
        let length = config[offset] as usize;
        if length < 2 || offset + length > config.len() {
            break;
        }
        let descriptor_type = config[offset + 1];
        match descriptor_type {
            4 if length >= 9 => {
                let number = config[offset + 2];
                let class = config[offset + 5];
                let subclass = config[offset + 6];
                let protocol = config[offset + 7];
                current = if class == USB_CLASS_HID
                    && subclass == USB_HID_SUBCLASS_BOOT
                    && (protocol == USB_HID_PROTOCOL_KEYBOARD
                        || protocol == USB_HID_PROTOCOL_MOUSE)
                {
                    Some((number, protocol))
                } else {
                    None
                };
            }
            5 if length >= 7 => {
                let address = config[offset + 2];
                let attributes = config[offset + 3];
                let packet_size = u16::from_le_bytes([config[offset + 4], config[offset + 5]]);
                if let Some((number, protocol)) = current {
                    let is_interrupt = attributes & 0x03 == 0x03;
                    if address & 0x80 != 0 && is_interrupt {
                        let kind = if protocol == USB_HID_PROTOCOL_KEYBOARD {
                            HidKind::Keyboard
                        } else {
                            HidKind::Mouse
                        };
                        return Ok(HidInfo {
                            kind,
                            interface_number: number,
                            endpoint: address,
                            packet_size: packet_size & 0x7FF,
                        });
                    }
                }
            }
            _ => {}
        }
        offset += length;
    }
    Err(UsbError::BadDescriptor)
}

fn configure_device(
    st: &mut UsbState,
    address: u8,
    low_speed: bool,
) -> Result<Option<HidEndpoint>, UsbError> {
    let mut device = [0u8; 18];
    get_descriptor(st, 0, low_speed, 8, USB_DESC_DEVICE, 0, &mut device[..8])?;
    let max_packet = if low_speed {
        8
    } else {
        device[7].clamp(8, 64)
    };
    get_descriptor(st, 0, low_speed, max_packet, USB_DESC_DEVICE, 0, &mut device)?;

    let vendor = u16::from_le_bytes([device[8], device[9]]);
    let product = u16::from_le_bytes([device[10], device[11]]);
    println!(
        "[usb] device at address 0: {:04x}:{:04x} class={:02x}/{:02x}/{:02x} maxp={}",
        vendor, product, device[4], device[5], device[6], max_packet
    );

    control_no_data(
        st,
        0,
        low_speed,
        max_packet,
        0x00,
        USB_SET_ADDRESS,
        address as u16,
        0,
    )?;
    pit::sleep_ms(5);

    let mut config_header = [0u8; 9];
    get_descriptor(
        st,
        address,
        low_speed,
        max_packet,
        USB_DESC_CONFIGURATION,
        0,
        &mut config_header,
    )?;
    let total = u16::from_le_bytes([config_header[2], config_header[3]]) as usize;
    if total < 9 || total > BUF_DATA_CAPACITY {
        return Err(UsbError::BadDescriptor);
    }
    let mut config = [0u8; 256];
    let total = total.min(config.len());
    get_descriptor(
        st,
        address,
        low_speed,
        max_packet,
        USB_DESC_CONFIGURATION,
        0,
        &mut config[..total],
    )?;

    let info = match parse_configuration(&config[..total]) {
        Ok(info) => info,
        Err(_) => {
            println!("[usb] address {}: no boot HID interface", address);
            return Ok(None);
        }
    };

    let configuration_value = config[5];
    control_no_data(
        st,
        address,
        low_speed,
        max_packet,
        0x00,
        USB_SET_CONFIGURATION,
        configuration_value as u16,
        0,
    )?;

    // Boot protocol: the report layout is fixed (8-byte keyboard, 3-byte
    // mouse), so no HID report descriptor is needed.
    control_no_data(
        st,
        address,
        low_speed,
        max_packet,
        USB_HID_REQUEST_TYPE,
        USB_HID_SET_PROTOCOL,
        1,
        info.interface_number as u16,
    )?;
    control_no_data(
        st,
        address,
        low_speed,
        max_packet,
        USB_HID_REQUEST_TYPE,
        USB_HID_SET_IDLE,
        0,
        info.interface_number as u16,
    )?;

    let mut endpoint = match info.kind {
        HidKind::Keyboard => HidEndpoint::empty(HidKind::Keyboard, QH_KBD, TD_KBD, BUF_KBD),
        HidKind::Mouse => HidEndpoint::empty(HidKind::Mouse, QH_MOUSE, TD_MOUSE, BUF_MOUSE),
    };
    endpoint.present = true;
    endpoint.address = address;
    endpoint.endpoint = info.endpoint & 0x0F;
    endpoint.packet_size = info.packet_size.clamp(1, 64);
    endpoint.low_speed = low_speed;
    endpoint.toggle = false;

    println!(
        "[usb] HID {} at address {} endpoint {:#04x} maxp={} ({})",
        if endpoint.kind == HidKind::Keyboard {
            "keyboard"
        } else {
            "mouse"
        },
        address,
        info.endpoint,
        endpoint.packet_size,
        if low_speed { "low speed" } else { "full speed" }
    );
    Ok(Some(endpoint))
}

fn arm_endpoint(st: &mut UsbState, index: usize) {
    let device = st.devices[index];
    if !device.present {
        return;
    }
    let flags = TD_CTRL_ACTIVE
        | TD_ERROR_COUNT
        | TD_CTRL_IOC
        | if device.low_speed { TD_CTRL_LS } else { 0 };
    let td = st.td(device.td_offset);
    td_write(
        td,
        QH_TERM,
        flags,
        token(
            TD_PID_IN,
            device.address,
            device.endpoint,
            device.toggle,
            device.packet_size as usize,
        ),
        st.buf_phys(device.buffer_offset),
    );
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    qh_set_element(st.qh(device.qh_offset), st.td_phys(device.td_offset));
}

// ---------------------------------------------------------------------------
// HID report decoding
// ---------------------------------------------------------------------------

fn hid_key_to_ascii(usage: u8) -> Option<(u8, u8)> {
    // Boot-protocol usage IDs from the HID Usage Tables (keyboard page).
    let pair = match usage {
        0x04..=0x1D => {
            let letter = b'a' + (usage - 0x04);
            (letter, letter - b'a' + b'A')
        }
        0x1E..=0x26 => {
            let digit = b'1' + (usage - 0x1E);
            let shifted = match usage {
                0x1E => b'!',
                0x1F => b'@',
                0x20 => b'#',
                0x21 => b'$',
                0x22 => b'%',
                0x23 => b'^',
                0x24 => b'&',
                0x25 => b'*',
                0x26 => b'(',
                _ => b')',
            };
            (digit, shifted)
        }
        0x27 => (b'0', b')'),
        0x28 => (b'\r', b'\r'),
        0x29 => (0x1B, 0x1B),
        0x2A => (0x08, 0x08),
        0x2B => (b'\t', b'\t'),
        0x2C => (b' ', b' '),
        0x2D => (b'-', b'_'),
        0x2E => (b'=', b'+'),
        0x2F => (b'[', b'{'),
        0x30 => (b']', b'}'),
        0x31 => (b'\\', b'|'),
        0x32 => (b';', b':'),
        0x33 => (b'\'', b'"'),
        0x34 => (b'`', b'~'),
        0x35 => (b',', b'<'),
        0x36 => (b'.', b'>'),
        0x37 => (b'/', b'?'),
        0x39 => return None, // Caps Lock itself
        _ => return None,
    };
    Some(pair)
}

fn handle_keyboard(st: &mut UsbState, index: usize, report: &[u8]) {
    if report.len() < 8 {
        return;
    }
    let modifiers = report[0];
    let shift = modifiers & 0x22 != 0; // left or right shift
    let ctrl = modifiers & 0x11 != 0;

    let device = &mut st.devices[index];
    for slot in 0..6 {
        let usage = report[2 + slot];
        if usage == 0 || usage == 1 {
            continue;
        }
        if device.prev_keys.contains(&usage) {
            continue;
        }
        if usage == 0x39 {
            continue; // Caps Lock is not delivered as text
        }
        if let Some((plain, shifted)) = hid_key_to_ascii(usage) {
            let mut byte = if shift { shifted } else { plain };
            if ctrl && byte.is_ascii_alphabetic() {
                byte = byte.to_ascii_lowercase() & 0x1F;
            }
            if byte != 0 {
                keyboard::push(byte);
                device.keys += 1;
                if byte.is_ascii_graphic() || byte == b' ' {
                    println!("[usb] key '{}' (usage {:#04x})", byte as char, usage);
                } else {
                    println!("[usb] key 0x{:02x} (usage {:#04x})", byte, usage);
                }
            }
        }
    }
    device.prev_keys.copy_from_slice(&report[2..8]);
}

fn handle_mouse(st: &mut UsbState, index: usize, report: &[u8]) -> bool {
    if report.len() < 3 {
        return false;
    }
    let buttons = report[0] & 0x07;
    let dx = report[1] as i8 as i32;
    let dy = report[2] as i8 as i32;
    let device = &mut st.devices[index];
    device.reports += 1;
    fb::mouse_move(dx, -dy);
    fb::mouse_set_buttons(buttons);
    if buttons != device.prev_buttons {
        println!(
            "[usb] mouse buttons {:#05b} at {:?}",
            buttons,
            fb::mouse_position()
        );
        device.prev_buttons = buttons;
    }
    dx != 0 || dy != 0 || buttons != 0
}

// ---------------------------------------------------------------------------
// Public interface
// ---------------------------------------------------------------------------

/// Probe PCI, reset the controller, enumerate root ports and configure HID
/// devices.  Called once during boot with interrupts enabled (the controller
/// waits use the PIT).
pub fn init() {
    let controller = match unsafe { find_uhci() } {
        Some(controller) => controller,
        None => {
            println!("[usb] no UHCI controller found (USB devices unavailable)");
            return;
        }
    };
    let (io, device, function) = controller;
    println!(
        "[usb] UHCI on PCI 0:{}.{} I/O {:#06x}",
        device, function, io
    );

    let ports = count_ports(io);
    if ports == 0 {
        println!("[usb] no root ports detected");
        return;
    }

    let Some(frame) = memory::allocate_frame() else {
        println!("[usb] cannot allocate frame list");
        return;
    };
    let Some(descriptors) = memory::allocate_frame() else {
        let _ = memory::deallocate_frame(frame);
        println!("[usb] cannot allocate descriptor page");
        return;
    };
    if frame.start_address() > u32::MAX as u64 || descriptors.start_address() > u32::MAX as u64 {
        println!("[usb] DMA frames above 4 GiB are not usable by UHCI");
        let _ = memory::deallocate_frame(frame);
        let _ = memory::deallocate_frame(descriptors);
        return;
    }

    // SAFETY: both frames were just allocated for exclusive use here and are
    // reachable through the direct map.
    unsafe {
        core::ptr::write_bytes(
            phys_to_virt(frame.start_address()) as *mut u8,
            0,
            memory::frame::FRAME_SIZE as usize,
        );
        core::ptr::write_bytes(
            phys_to_virt(descriptors.start_address()) as *mut u8,
            0,
            memory::frame::FRAME_SIZE as usize,
        );
    }

    let mut st = STATE.lock();
    st.io = io;
    st.ports = ports;
    st.frame_phys = frame.start_address();
    st.desc_phys = descriptors.start_address();
    st.ready = false;

    if let Err(error) = reset_controller(&st) {
        println!("[usb] controller reset failed: {:?}", error);
        return;
    }
    pit::sleep_ms(100);

    let mut next_address = 1u8;
    for port in 0..ports {
        // SAFETY: bounded port register.
        let status = unsafe { io_read16(io, USBPORTSC1 + port as u16 * 2) };
        if status == 0xFFFF || status & PORTSC_CCS == 0 {
            continue;
        }
        println!(
            "[usb] root port {}: device connected{}",
            port + 1,
            if status & PORTSC_LSDA != 0 {
                " (low speed)"
            } else {
                ""
            }
        );
        if let Err(error) = reset_port(io, port) {
            println!("[usb] port {} reset failed: {:?}", port + 1, error);
            continue;
        }
        // SAFETY: bounded port register.
        let status = unsafe { io_read16(io, USBPORTSC1 + port as u16 * 2) };
        let low_speed = status & PORTSC_LSDA != 0;

        match configure_device(&mut st, next_address, low_speed) {
            Ok(Some(endpoint)) => {
                let slot = match endpoint.kind {
                    HidKind::Keyboard => 0,
                    HidKind::Mouse => 1,
                };
                st.devices[slot] = endpoint;
                if endpoint.kind == HidKind::Mouse {
                    fb::mouse_enable();
                }
                arm_endpoint(&mut st, slot);
                next_address = next_address.wrapping_add(1);
                if next_address == 0 {
                    break;
                }
            }
            Ok(None) => {}
            Err(error) => println!(
                "[usb] port {} enumeration failed: {:?}",
                port + 1,
                error
            ),
        }
    }

    st.ready = true;
    let keyboards = st
        .devices
        .iter()
        .filter(|device| device.present && device.kind == HidKind::Keyboard)
        .count();
    let mice = st
        .devices
        .iter()
        .filter(|device| device.present && device.kind == HidKind::Mouse)
        .count();
    println!(
        "[usb] ready: {} root port(s), {} keyboard(s), {} mouse(s)",
        ports, keyboards, mice
    );
}

/// Check the HID interrupt endpoints.  Called from input polling loops; it
/// must not be called from an interrupt handler.
pub fn poll() {
    let Some(mut st) = STATE.try_lock() else {
        return;
    };
    if !st.ready {
        return;
    }
    for index in 0..MAX_HID {
        if !st.devices[index].present {
            continue;
        }
        let device = st.devices[index];
        let td = st.td(device.td_offset);
        let status = td_status(td);
        if status & TD_CTRL_ACTIVE != 0 {
            continue;
        }
        let mut deliver = false;
        let mut actual = 0usize;
        if status & TD_CTRL_ERR_MASK != 0 {
            st.devices[index].errors += 1;
            let errors = st.devices[index].errors;
            if errors == 1 || errors.is_power_of_two() {
                println!(
                    "[usb] {} endpoint error (status {:#010x}, count {})",
                    if device.kind == HidKind::Keyboard {
                        "keyboard"
                    } else {
                        "mouse"
                    },
                    status,
                    errors
                );
            }
        } else {
            actual = td_actual_length(status);
            deliver = true;
        }

        if deliver {
            // SAFETY: the report buffer is inside the descriptor page and is
            // `packet_size` bytes long (at most 64).
            let report = unsafe {
                core::slice::from_raw_parts(
                    st.desc_virt(device.buffer_offset) as *const u8,
                    (actual as usize).min(device.packet_size as usize),
                )
            };
            let mut report_copy = [0u8; 64];
            let amount = report.len().min(report_copy.len());
            report_copy[..amount].copy_from_slice(&report[..amount]);
            st.devices[index].reports += 1;
            if device.kind == HidKind::Keyboard {
                handle_keyboard(&mut st, index, &report_copy[..amount]);
            } else {
                handle_mouse(&mut st, index, &report_copy[..amount]);
            }
            st.devices[index].toggle = !st.devices[index].toggle;
        }
        arm_endpoint(&mut st, index);
    }
}

/// True when a USB keyboard is ready (used by diagnostics).
pub fn keyboard_present() -> bool {
    let st = STATE.lock();
    st.ready
        && st
            .devices
            .iter()
            .any(|device| device.present && device.kind == HidKind::Keyboard)
}

/// Print a one-line summary used by the `usbinfo` shell command.
pub fn info() {
    let st = STATE.lock();
    if !st.ready {
        println!("usb: not initialized");
        return;
    }
    println!(
        "usb: uhci io={:#06x} ports={} transfers={} errors={}",
        st.io, st.ports, st.control_transfers, st.control_errors
    );
    for device in st.devices.iter().filter(|device| device.present) {
        match device.kind {
            HidKind::Keyboard => println!(
                "usb: keyboard addr={} ep={:#04x} maxp={} keys={} reports={} errors={}",
                device.address,
                device.endpoint,
                device.packet_size,
                device.keys,
                device.reports,
                device.errors
            ),
            HidKind::Mouse => println!(
                "usb: mouse addr={} ep={:#04x} maxp={} moves={} buttons={} errors={} pos={:?} shown={}",
                device.address,
                device.endpoint,
                device.packet_size,
                device.reports,
                device.prev_buttons,
                device.errors,
                fb::mouse_position(),
                fb::mouse_shown()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_encodes_length_minus_one() {
        assert_eq!((token(TD_PID_IN, 1, 2, false, 8) >> 21) & 0x7FF, 7);
        assert_eq!((token(TD_PID_IN, 1, 2, false, 0) >> 21) & 0x7FF, 0x7FF);
        assert_eq!(token(TD_PID_IN, 3, 1, true, 8) & 0xFF, TD_PID_IN);
        assert_eq!(token(TD_PID_IN, 3, 1, true, 8) & (0x7F << 8), 3 << 8);
        assert_eq!(token(TD_PID_IN, 3, 1, true, 8) & (0xF << 15), 1 << 15);
        assert_eq!(token(TD_PID_IN, 3, 1, true, 8) & (1 << 19), 1 << 19);
    }

    #[test]
    fn actual_length_round_trips() {
        for length in [0usize, 1, 8, 63, 64, 1024, 2047] {
            let status = (((length as u32).wrapping_sub(1)) & 0x7FF) as u32;
            assert_eq!(td_actual_length(status), length);
        }
    }

    #[test]
    fn hid_usage_mapping_covers_boot_keyboard() {
        assert_eq!(hid_key_to_ascii(0x04), Some((b'a', b'A')));
        assert_eq!(hid_key_to_ascii(0x1D), Some((b'z', b'Z')));
        assert_eq!(hid_key_to_ascii(0x1E), Some((b'1', b'!')));
        assert_eq!(hid_key_to_ascii(0x27), Some((b'0', b')')));
        assert_eq!(hid_key_to_ascii(0x28), Some((b'\r', b'\r')));
        assert_eq!(hid_key_to_ascii(0x2C), Some((b' ', b' ')));
        assert_eq!(hid_key_to_ascii(0x39), None);
    }
}
