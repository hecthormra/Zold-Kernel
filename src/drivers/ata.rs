//! Legacy IDE ATA disk driver (primary channel, master/slave, LBA28 PIO).
//!
//! This is intentionally small and synchronous: transfers are polled, one
//! sector at a time, with bounded waits.  Polling is deliberate — the kernel
//! still has a cooperative process model and IRQ14 is not routed, so an
//! interrupt-driven path would add complexity without making the installer
//! any faster on the target IDE hardware.
//!
//! Physical I/O ports are only touched from this module.  User programs
//! never receive port access; they reach the disk through `/dev/hda` and
//! `/dev/hdb` file descriptors whose reads/writes are sector-aligned byte
//! streams serviced here under a lock.  Only root may open those nodes for
//! writing (enforced in the process layer).

use crate::arch::x86_64::port::{inb, inw, outb, outw};
use crate::sync::SpinLock;

pub const SECTOR_SIZE: usize = 512;
pub const MAX_SECTORS_LBA28: u64 = 0x1000_0000; // 128 GiB ceiling of LBA28

// Primary IDE channel registers.
const IO_BASE: u16 = 0x1F0;
const REG_DATA: u16 = IO_BASE;
const REG_ERROR: u16 = IO_BASE + 1;
const REG_SECTOR_COUNT: u16 = IO_BASE + 2;
const REG_LBA_LO: u16 = IO_BASE + 3;
const REG_LBA_MID: u16 = IO_BASE + 4;
const REG_LBA_HI: u16 = IO_BASE + 5;
const REG_DEVICE_HEAD: u16 = IO_BASE + 6;
const REG_STATUS: u16 = IO_BASE + 7;
const REG_COMMAND: u16 = IO_BASE + 7;
const REG_ALT_STATUS: u16 = IO_BASE + 0x206;
const REG_DEVICE_CONTROL: u16 = IO_BASE + 0x206;

// Status bits.
const STS_BSY: u8 = 0x80;
const STS_DRDY: u8 = 0x40;
const STS_DF: u8 = 0x20;
const STS_DRQ: u8 = 0x08;
const STS_ERR: u8 = 0x01;

// Commands.
const CMD_READ_SECTORS: u8 = 0x20;
const CMD_WRITE_SECTORS: u8 = 0x30;
const CMD_FLUSH_CACHE: u8 = 0xE7;
const CMD_IDENTIFY: u8 = 0xEC;

// Device/head register: LBA mode bit plus the top nibble of the LBA.
const DRIVE_LBA: u8 = 0xE0;

const POLL_LIMIT: u32 = 10_000_000;
const WRITE_POLLS: u32 = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtaDrive {
    Master,
    Slave,
}

impl AtaDrive {
    pub fn index(self) -> usize {
        match self {
            AtaDrive::Master => 0,
            AtaDrive::Slave => 1,
        }
    }

    fn select_bit(self) -> u8 {
        match self {
            AtaDrive::Master => 0x00,
            AtaDrive::Slave => 0x10,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AtaInfo {
    pub present: bool,
    pub sectors: u64,
    pub model: [u8; 40],
}

impl AtaInfo {
    const fn absent() -> Self {
        Self {
            present: false,
            sectors: 0,
            model: [b' '; 40],
        }
    }
}

struct AtaState {
    drives: [AtaInfo; 2],
    probed: bool,
}

static STATE: SpinLock<AtaState> = SpinLock::new(AtaState {
    drives: [AtaInfo::absent(), AtaInfo::absent()],
    probed: false,
});

fn delay_400ns() {
    // Reading the alternate status register four times is the canonical
    // ~400 ns delay after a device-control write / drive select.
    for _ in 0..4 {
        // SAFETY: 0x3F6 is the alternate-status port of the primary channel.
        unsafe {
            let _ = inb(REG_ALT_STATUS);
        }
    }
}

fn wait_bsy(port: u16) -> bool {
    let mut spins = POLL_LIMIT;
    loop {
        // SAFETY: reading the status register of the probed channel.
        let status = unsafe { inb(port + 7) };
        if status & STS_BSY == 0 {
            return true;
        }
        spins -= 1;
        if spins == 0 {
            return false;
        }
        core::hint::spin_loop();
    }
}

fn wait_drq(port: u16) -> bool {
    let mut spins = POLL_LIMIT;
    loop {
        // SAFETY: reading the status register of the probed channel.
        let status = unsafe { inb(port + 7) };
        if status & (STS_ERR | STS_DF) != 0 {
            return false;
        }
        if status & STS_DRQ != 0 {
            return true;
        }
        spins -= 1;
        if spins == 0 {
            return false;
        }
        core::hint::spin_loop();
    }
}

fn wait_ready(port: u16, drive: AtaDrive) -> bool {
    let expected = DRIVE_LBA | drive.select_bit();
    let mut spins = POLL_LIMIT;
    loop {
        // SAFETY: reading the status register of the probed channel.
        let status = unsafe { inb(port + 7) };
        if status == 0xFF {
            return false;
        }
        if status & STS_BSY == 0 && status & STS_DRDY != 0 {
            // SAFETY: re-reading the device/head register echoes the select
            // bits written by the caller.
            let head = unsafe { inb(port + 6) };
            if head & 0xEF == expected & 0xEF {
                return true;
            }
        }
        spins -= 1;
        if spins == 0 {
            return false;
        }
        core::hint::spin_loop();
    }
}

fn select_drive(drive: AtaDrive, lba_top: u8) {
    // SAFETY: the primary channel ports are owned by this driver.
    unsafe {
        outb(
            REG_DEVICE_HEAD,
            DRIVE_LBA | drive.select_bit() | (lba_top & 0x0F),
        );
        outb(REG_DEVICE_CONTROL, 0x08); // nIEN: polled operation, no IRQ14
    }
    delay_400ns();
}

fn identify(drive: AtaDrive) -> AtaInfo {
    // Reset polling state on the channel and pick the device.
    // SAFETY: device-control software reset is bounded and standard.
    unsafe {
        outb(REG_DEVICE_CONTROL, 0x04);
        outb(REG_DEVICE_CONTROL, 0x08);
    }
    delay_400ns();

    // SAFETY: selecting one of the two primary-channel devices.
    unsafe {
        outb(REG_DEVICE_HEAD, DRIVE_LBA | drive.select_bit());
        outb(REG_DEVICE_CONTROL, 0x08);
    }
    delay_400ns();

    // A floating bus reads back 0xFF everywhere: no device there.
    // SAFETY: status/lba-mid reads are side-effect free.
    let status = unsafe { inb(REG_STATUS) };
    let mid = unsafe { inb(REG_LBA_MID) };
    let hi = unsafe { inb(REG_LBA_HI) };
    if status == 0xFF || (mid | hi) != 0 {
        return AtaInfo::absent();
    }

    if !wait_bsy(IO_BASE) || (unsafe { inb(REG_STATUS) } & STS_DRDY) == 0 {
        return AtaInfo::absent();
    }

    // SAFETY: command port of the selected drive.
    unsafe {
        outb(REG_LBA_LO, 0);
        outb(REG_LBA_MID, 0);
        outb(REG_LBA_HI, 0);
        outb(REG_COMMAND, CMD_IDENTIFY);
    }
    let status = unsafe { inb(REG_STATUS) };
    if status == 0 {
        return AtaInfo::absent(); // no device responded
    }
    if !wait_bsy(IO_BASE) {
        return AtaInfo::absent();
    }
    let mid = unsafe { inb(REG_LBA_MID) };
    let hi = unsafe { inb(REG_LBA_HI) };
    if mid != 0 || hi != 0 {
        return AtaInfo::absent(); // ATAPI or otherwise not ATA
    }
    if !wait_drq(IO_BASE) {
        return AtaInfo::absent();
    }

    // SAFETY: 256 words of IDENTIFY data are available (DRQ was set).
    let mut words = [0u16; 256];
    for word in words.iter_mut() {
        *word = unsafe { inw(REG_DATA) };
    }
    let total28 = u32::from(words[60]) | ((u32::from(words[61])) << 16);
    let mut model = [0u8; 40];
    for (index, pair) in words[27..47].iter().enumerate() {
        model[index * 2] = (pair >> 8) as u8;
        model[index * 2 + 1] = (pair & 0xFF) as u8;
    }
    AtaInfo {
        present: true,
        sectors: total28 as u64,
        model,
    }
}

fn probe_locked() {
    let mut state = STATE.lock();
    if state.probed {
        return;
    }
    state.probed = true;
    let master = identify(AtaDrive::Master);
    let slave = identify(AtaDrive::Slave);
    state.drives[AtaDrive::Master.index()] = master;
    state.drives[AtaDrive::Slave.index()] = slave;
}

/// Probe both primary-channel drives (idempotent) and log what was found.
pub fn init() {
    probe_locked();
    let state = STATE.lock();
    for drive in [AtaDrive::Master, AtaDrive::Slave] {
        let info = state.drives[drive.index()];
        if info.present {
            let name = core::str::from_utf8(&info.model)
                .unwrap_or("ATA")
                .trim_end();
            crate::println!(
                "[ata] {} present: {} sectors ({} MiB) model={}",
                if drive == AtaDrive::Master {
                    "primary master"
                } else {
                    "primary slave"
                },
                info.sectors,
                info.sectors * SECTOR_SIZE as u64 / (1024 * 1024),
                name
            );
        }
    }
}

pub fn info(drive: AtaDrive) -> Option<AtaInfo> {
    if !STATE.lock().probed {
        probe_locked();
    }
    let state = STATE.lock();
    let info = state.drives[drive.index()];
    info.present.then_some(info)
}

fn read_sector_locked(drive: AtaDrive, lba: u32, buffer: &mut [u8; SECTOR_SIZE]) -> bool {
    if !wait_bsy(IO_BASE) {
        return false;
    }
    // SAFETY: programming the selected drive's LBA28 registers.
    unsafe {
        outb(REG_DEVICE_HEAD, DRIVE_LBA | drive.select_bit() | ((lba >> 24) as u8 & 0x0F));
        outb(REG_SECTOR_COUNT, 1);
        outb(REG_LBA_LO, lba as u8);
        outb(REG_LBA_MID, (lba >> 8) as u8);
        outb(REG_LBA_HI, (lba >> 16) as u8);
        outb(REG_COMMAND, CMD_READ_SECTORS);
    }
    delay_400ns();
    if !wait_drq(IO_BASE) {
        return false;
    }
    // SAFETY: DRQ is set; exactly one 512-byte sector follows.
    for chunk in buffer.chunks_exact_mut(2) {
        let word = unsafe { inw(REG_DATA) };
        chunk[0] = word as u8;
        chunk[1] = (word >> 8) as u8;
    }
    true
}

fn write_sector_locked(drive: AtaDrive, lba: u32, buffer: &[u8; SECTOR_SIZE]) -> bool {
    if !wait_bsy(IO_BASE) {
        return false;
    }
    // SAFETY: programming the selected drive's LBA28 registers.
    unsafe {
        outb(REG_DEVICE_HEAD, DRIVE_LBA | drive.select_bit() | ((lba >> 24) as u8 & 0x0F));
        outb(REG_SECTOR_COUNT, 1);
        outb(REG_LBA_LO, lba as u8);
        outb(REG_LBA_MID, (lba >> 8) as u8);
        outb(REG_LBA_HI, (lba >> 16) as u8);
        outb(REG_COMMAND, CMD_WRITE_SECTORS);
    }
    delay_400ns();
    if !wait_drq(IO_BASE) {
        return false;
    }
    // SAFETY: DRQ is set; exactly one 512-byte sector is consumed.
    for chunk in buffer.chunks_exact(2) {
        let word = u16::from(chunk[0]) | (u16::from(chunk[1]) << 8);
        unsafe { outw(REG_DATA, word) };
    }
    // One flush per sector keeps the installer honest on real hardware:
    // a crash mid-install must not leave a half-written boot sector that
    // the drive cache silently reorders into something worse.
    for _ in 0..WRITE_POLLS {
        if !wait_bsy(IO_BASE) {
            return false;
        }
        // SAFETY: reading status after the transfer.
        let status = unsafe { inb(REG_STATUS) };
        if status & (STS_ERR | STS_DF) != 0 {
            return false;
        }
        if status & STS_DRDY != 0 {
            break;
        }
        core::hint::spin_loop();
    }
    // SAFETY: flush command port for the selected drive.
    unsafe {
        outb(REG_COMMAND, CMD_FLUSH_CACHE);
    }
    if !wait_bsy(IO_BASE) {
        return false;
    }
    // SAFETY: status read after flush.
    let status = unsafe { inb(REG_STATUS) };
    status & (STS_ERR | STS_DF) == 0
}

fn check_range(drive: AtaDrive, byte_pos: u64, len: usize) -> Result<u32, ()> {
    let info = info(drive).ok_or(())?;
    if byte_pos % SECTOR_SIZE as u64 != 0 || len % SECTOR_SIZE != 0 {
        return Err(());
    }
    let end = byte_pos.checked_add(len as u64).ok_or(())?;
    if end > info.sectors * SECTOR_SIZE as u64 || end > MAX_SECTORS_LBA28 * SECTOR_SIZE as u64 {
        return Err(());
    }
    Ok((byte_pos / SECTOR_SIZE as u64) as u32)
}

/// Read whole sectors into `buffer` (length must be a multiple of 512).
/// Returns false on any device error or out-of-address-space access.
pub fn read_sectors(drive: AtaDrive, byte_pos: u64, buffer: &mut [u8]) -> bool {
    let Ok(mut lba) = check_range(drive, byte_pos, buffer.len()) else {
        return false;
    };
    let _guard = STATE.lock();
    for chunk in buffer.chunks_exact_mut(SECTOR_SIZE) {
        let mut sector = [0u8; SECTOR_SIZE];
        if !read_sector_locked(drive, lba, &mut sector) {
            return false;
        }
        chunk.copy_from_slice(&sector);
        lba += 1;
    }
    true
}

/// Write whole sectors from `buffer` (length must be a multiple of 512),
/// flushing the drive cache after every sector.  Returns false on error.
pub fn write_sectors(drive: AtaDrive, byte_pos: u64, buffer: &[u8]) -> bool {
    let Ok(mut lba) = check_range(drive, byte_pos, buffer.len()) else {
        return false;
    };
    let _guard = STATE.lock();
    for chunk in buffer.chunks_exact(SECTOR_SIZE) {
        let mut sector = [0u8; SECTOR_SIZE];
        sector.copy_from_slice(chunk);
        if !write_sector_locked(drive, lba, &sector) {
            return false;
        }
        lba += 1;
    }
    true
}

pub fn flush(drive: AtaDrive) -> bool {
    let _guard = STATE.lock();
    if !wait_bsy(IO_BASE) {
        return false;
    }
    // SAFETY: flush command for the selected drive; device was selected by
    // probe/identify and re-selected by the caller paths above.
    unsafe {
        outb(
            REG_DEVICE_HEAD,
            DRIVE_LBA | drive.select_bit(),
        );
        outb(REG_COMMAND, CMD_FLUSH_CACHE);
    }
    delay_400ns();
    wait_bsy(IO_BASE)
}
