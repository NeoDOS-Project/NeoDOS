#![allow(dead_code)]

mod legacy;
mod ncq;
mod tests;

use core::sync::atomic::{fence, Ordering};
use core::alloc::Layout;
use alloc::alloc::alloc_zeroed;

use crate::drivers::block::BlockDevice;
use crate::drivers::pci::{pci_config_read_dword, pci_config_read_word, pci_config_write_word};
use crate::irp::{self, IrpId, IrpOp, IrpTagMap, NCQ_MAX_TAGS};
use crate::log::LogSubsys;
/// Saved AHCI port info so we can reclaim the port after NEM AHCI driver overrides it.
/// Stores (abar, port, clb, fb) — the DMA buffer addresses needed to restore the port.
static BOOT_AHCI_PORTS: spin::Mutex<[Option<(u64, usize, u32, u32)>; MAX_PORTS]> =
    spin::Mutex::new([None; MAX_PORTS]);

/// AHCI implements up to 32 ports (HBA_PI bits 0..31); scan them all (#1020).
const MAX_PORTS: usize = 32;
const MAX_CMD_SLOTS: usize = 32;
const MAX_PRD_ENTRIES: usize = 8;
const DMA_BUF_SIZE: usize = 4096;

/// Validate a DMA transfer against the caller buffer and the per-port bounce
/// buffer. Rejects empty transfers and any count whose byte length does not
/// fit both (#965).
fn validated_xfer_len(count: u8, buf_len: usize) -> Result<usize, ()> {
    if count == 0 {
        return Err(());
    }
    let len = (count as usize) * 512;
    if len > DMA_BUF_SIZE || buf_len < len {
        return Err(());
    }
    Ok(len)
}

/// Validate IRP parameters and return the byte transfer length for the
/// caller-provided sector count (#980). Rejects null buffers and zero or
/// oversized sector counts instead of deriving a count from `buf_len`.
fn validated_irp_xfer(params: &irp::IrpParams) -> Result<usize, ()> {
    if params.buf.is_null() {
        return Err(());
    }
    validated_xfer_len(params.count, params.buf_len)
}

const HBA_GHC: u64 = 0x04;
const HBA_PI: u64 = 0x0C;

const HBA_GHC_AE: u32 = 0x8000_0000;
const HBA_GHC_HR: u32 = 0x0000_0001;

const PORT_STRIDE: u64 = 0x80;
const PORT_REG_BASE: u64 = 0x100;

const PORT_CLB: u64 = 0x00;
const PORT_CLBU: u64 = 0x04;
const PORT_FB: u64 = 0x08;
const PORT_FBU: u64 = 0x0C;
const PORT_CMD: u64 = 0x18;
const PORT_IS: u64 = 0x10;
const PORT_TFD: u64 = 0x20;
const PORT_SIG: u64 = 0x24;
const PORT_SSTS: u64 = 0x28;
const PORT_SCTL: u64 = 0x2C;
const PORT_SERR: u64 = 0x30;
const PORT_CI: u64 = 0x38;
const PORT_IE: u64 = 0x14;

const CMD_ST: u32 = 0x0001;
const CMD_FRE: u32 = 0x0010;
const CMD_POD: u32 = 0x0002;
const CMD_SUD: u32 = 0x0004;
const CMD_CR: u32 = 0x8000;
const CMD_FR: u32 = 0x4000;

const SATA_SIG_ATA: u32 = 0x0000_0101;
const SATA_SIG_ATAPI: u32 = 0xEB14_0101;

const TFD_BSY: u32 = 0x80;
const TFD_DRQ: u32 = 0x08;

const ATA_CMD_READ_DMA_EXT: u8 = 0x25;
const ATA_CMD_WRITE_DMA_EXT: u8 = 0x35;
const ATA_CMD_READ_FPDMA_QUEUED: u8 = 0x60;
const ATA_CMD_WRITE_FPDMA_QUEUED: u8 = 0x61;
const ATA_CMD_IDENTIFY_DEVICE: u8 = 0xEC;
/// Per NCQ slot DMA buffer size (4KB = 8 sectors max per PRDT)
const NCQ_SLOT_BUF_SIZE: usize = DMA_BUF_SIZE;

const PORT_SACT: u64 = 0x34;

/// NCQ capability bit in IDENTIFY DEVICE data word 76.
const NCQ_SUPPORT_BIT: u16 = 1 << 8;

#[repr(C, packed)]
struct PrdtEntry {
    data_base: u32,
    data_base_hi: u32,
    reserved: u32,
    count: u32,
}

#[repr(C)]
struct CmdTableInner {
    cfis: [u8; 64],
    acmd: [u8; 16],
    reserved: [u8; 48],
    prdt: [PrdtEntry; MAX_PRD_ENTRIES],
}

#[repr(C)]
struct CmdHeader {
    opts: u16,
    prdtl: u16,
    prdbc: u32,
    ctba: u32,
    ctba_hi: u32,
    reserved: [u32; 4],
}

#[repr(C, align(1024))]
struct CmdList([CmdHeader; MAX_CMD_SLOTS]);

#[repr(C, align(256))]
struct RecvFis([u8; 256]);

#[repr(C, align(128))]
struct CmdTable(CmdTableInner);

const EMPTY_CMD_HEADER: CmdHeader = CmdHeader {
    opts: 0, prdtl: 0, prdbc: 0, ctba: 0, ctba_hi: 0, reserved: [0; 4],
};
const EMPTY_PRD: PrdtEntry = PrdtEntry {
    data_base: 0, data_base_hi: 0, reserved: 0, count: 0,
};

// ── Heap-allocated AHCI buffers (replaces static buffers, v0.40) ──
// Allocated from kernel heap during probe(). Pointers stored in the
// struct so they're alive for as long as BootAhci is registered.

fn ahci_alloc_buffers() -> (*mut CmdList, *mut RecvFis, *mut CmdTable, *mut u8) {
    let cl_layout = Layout::from_size_align(
        core::mem::size_of::<CmdList>() * MAX_PORTS, 1024).unwrap();
    let rf_layout = Layout::from_size_align(
        core::mem::size_of::<RecvFis>() * MAX_PORTS, 256).unwrap();
    let ct_layout = Layout::from_size_align(
        core::mem::size_of::<CmdTable>() * MAX_PORTS, 128).unwrap();

    let cl_ptr = unsafe { alloc_zeroed(cl_layout) } as *mut CmdList;
    let rf_ptr = unsafe { alloc_zeroed(rf_layout) } as *mut RecvFis;
    let ct_ptr = unsafe { alloc_zeroed(ct_layout) } as *mut CmdTable;
    let db_ptr = unsafe { alloc_zeroed(Layout::new::<[u8; DMA_BUF_SIZE * MAX_PORTS]>()) };

    if cl_ptr.is_null() || rf_ptr.is_null() || ct_ptr.is_null() || db_ptr.is_null() {
        // Free partial allocations on OOM
        if !cl_ptr.is_null() { unsafe { alloc::alloc::dealloc(cl_ptr as *mut u8, cl_layout); } }
        if !rf_ptr.is_null() { unsafe { alloc::alloc::dealloc(rf_ptr as *mut u8, rf_layout); } }
        if !ct_ptr.is_null() { unsafe { alloc::alloc::dealloc(ct_ptr as *mut u8, ct_layout); } }
        if !db_ptr.is_null() { unsafe { alloc::alloc::dealloc(db_ptr, Layout::new::<[u8; DMA_BUF_SIZE * MAX_PORTS]>()); } }
        return (core::ptr::null_mut(), core::ptr::null_mut(), core::ptr::null_mut(), core::ptr::null_mut());
    }

    (cl_ptr, rf_ptr, ct_ptr, db_ptr)
}

/// Send IDENTIFY DEVICE command to detect NCQ capability.
/// Returns true if device supports NCQ (word 76 bit 8).
fn self_detect_ncq(abar: u64, port: usize, is_atapi: bool,
    cmd_list: *mut CmdList, cmd_table: *mut CmdTable, dma_buf: *mut u8) -> bool
{
    if is_atapi {
        return false;
    }

    unsafe {
        let ct = &mut *cmd_table.add(port);
        let ct_inner = &mut ct.0;
        ct_inner.cfis = [0; 64];
        ct_inner.cfis[0] = 0x27;
        ct_inner.cfis[1] = 0x80;
        ct_inner.cfis[2] = ATA_CMD_IDENTIFY_DEVICE;
        ct_inner.cfis[7] = 0x40;

        for i in 0..MAX_PRD_ENTRIES {
            ct_inner.prdt[i] = EMPTY_PRD;
        }
        let dbuf = dma_buf.add(DMA_BUF_SIZE * port);
        ct_inner.prdt[0].data_base = dbuf as u32;
        ct_inner.prdt[0].data_base_hi = 0;
        ct_inner.prdt[0].count = (512 - 1) | (1 << 31);

        let cl = &mut *cmd_list.add(port);
        cl.0[0] = CmdHeader {
            opts: 5 | (1 << 6),
            prdtl: 1,
            prdbc: 0,
            ctba: ct as *mut CmdTable as u32,
            ctba_hi: 0,
            reserved: [0; 4],
        };

        fence(Ordering::SeqCst);
        port_write32(abar, port, PORT_CI, 1);

        for _ in 0..10_000_000 {
            let ci = port_read32(abar, port, PORT_CI);
            if (ci & 1) == 0 { break; }
            core::hint::spin_loop();
        }

        let tfd = port_read32(abar, port, PORT_TFD);
        if (tfd & (TFD_BSY | TFD_DRQ | 1)) != 0 {
            return false;
        }

        // Read word 76 from IDENTIFY data (512 bytes at dma_buf)
        let identify = dbuf as *const u16;
        let word76 = identify.add(76).read_volatile();
        (word76 & NCQ_SUPPORT_BIT) != 0
    }
}

fn mmio_read32(base: u64, offset: u64) -> u32 {
    unsafe { crate::hal::mmio::read32((base + offset) as usize) }
}

fn mmio_write32(base: u64, offset: u64, val: u32) {
    unsafe { crate::hal::mmio::write32((base + offset) as usize, val); }
}

fn mmio_read64(base: u64, offset: u64) -> u64 {
    unsafe { crate::hal::mmio::read64((base + offset) as usize) }
}

fn mmio_write64(base: u64, offset: u64, val: u64) {
    unsafe { crate::hal::mmio::write64((base + offset) as usize, val); }
}

fn port_reg_addr(abar: u64, port: usize, reg: u64) -> u64 {
    abar + PORT_REG_BASE + (port as u64) * PORT_STRIDE + reg
}

fn port_read32(abar: u64, port: usize, reg: u64) -> u32 {
    let addr = port_reg_addr(abar, port, reg);
    mmio_read32(addr, 0)
}

fn port_write32(abar: u64, port: usize, reg: u64, val: u32) {
    let addr = port_reg_addr(abar, port, reg);
    mmio_write32(addr, 0, val);
}

fn port_is_idle(abar: u64, port: usize) -> bool {
    let cmd = port_read32(abar, port, PORT_CMD);
    (cmd & CMD_CR) == 0 && (cmd & CMD_FR) == 0
}

fn port_wait_idle(abar: u64, port: usize, timeout_ms: u32) -> bool {
    for _ in 0..timeout_ms * 1000 {
        if port_is_idle(abar, port) {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

fn port_reset_and_start(abar: u64, port: usize) -> bool {
    let cmd = port_read32(abar, port, PORT_CMD);
    if (cmd & CMD_ST) != 0 || (cmd & CMD_FRE) != 0 {
        port_write32(abar, port, PORT_CMD, cmd & !(CMD_ST | CMD_FRE));
        for _ in 0..10000 {
            let c = port_read32(abar, port, PORT_CMD);
            if (c & (CMD_CR | CMD_FR)) == 0 { break; }
        }
    }

    port_write32(abar, port, PORT_IS, 0xFFFF_FFFF);
    port_write32(abar, port, PORT_SERR, 0xFFFF_FFFF);
    port_write32(abar, port, PORT_IE, 0);

    port_write32(abar, port, PORT_CMD, CMD_ST | CMD_FRE | CMD_POD | CMD_SUD);
    for _ in 0..10000 {
        let c = port_read32(abar, port, PORT_CMD);
        if (c & CMD_CR) == 0 { break; }
    }
    true
}

pub struct BootAhci {
    abar: u64,
    port: usize,
    base_lba: u64,
    num_sectors: u64,
    is_atapi: bool,
    ncq_supported: bool,
    // Heap-allocated DMA buffers (v0.40)
    cmd_list: *mut CmdList,
    recv_fis: *mut RecvFis,
    cmd_table: *mut CmdTable,
    dma_buf: *mut u8,
    // NCQ per-slot command tables (32 slots)
    ncq_cmd_tables: *mut CmdTable,
    // NCQ per-slot DMA buffers (32 * 4KB)
    ncq_dma_bufs: *mut u8,
    // NCQ tag → IRP mapping
    tag_map: IrpTagMap,
    // Legacy path: alternating command slot (0/1) to work around QEMU AHCI stall
    next_slot: u32,
}

impl Drop for BootAhci {
    fn drop(&mut self) {
        unsafe {
            if !self.cmd_list.is_null() {
                alloc::alloc::dealloc(
                    self.cmd_list as *mut u8,
                    Layout::from_size_align_unchecked(
                        core::mem::size_of::<CmdList>() * MAX_PORTS, 1024),
                );
            }
            if !self.recv_fis.is_null() {
                alloc::alloc::dealloc(
                    self.recv_fis as *mut u8,
                    Layout::from_size_align_unchecked(
                        core::mem::size_of::<RecvFis>() * MAX_PORTS, 256),
                );
            }
            if !self.cmd_table.is_null() {
                alloc::alloc::dealloc(
                    self.cmd_table as *mut u8,
                    Layout::from_size_align_unchecked(
                        core::mem::size_of::<CmdTable>() * MAX_PORTS, 128),
                );
            }
            if !self.dma_buf.is_null() {
                alloc::alloc::dealloc(
                    self.dma_buf,
                    Layout::new::<[u8; DMA_BUF_SIZE * MAX_PORTS]>());
            }
            if !self.ncq_cmd_tables.is_null() {
                let ncq_ct_layout = Layout::from_size_align_unchecked(
                    core::mem::size_of::<CmdTable>() * NCQ_MAX_TAGS, 128);
                alloc::alloc::dealloc(self.ncq_cmd_tables as *mut u8, ncq_ct_layout);
            }
            if !self.ncq_dma_bufs.is_null() {
                let ncq_db_layout = Layout::from_size_align_unchecked(
                    NCQ_SLOT_BUF_SIZE * NCQ_MAX_TAGS, 64);
                alloc::alloc::dealloc(self.ncq_dma_bufs, ncq_db_layout);
            }
        }
    }
}

unsafe impl Send for BootAhci {}

impl BootAhci {
    /// Locate the first AHCI controller and enable bus mastering.
    fn find_controller() -> Option<u64> {
        for bus in 0..=0 {
            for dev in 0..32 {
                for func in 0..8 {
                    let vendor = pci_config_read_word(bus, dev, func, 0);
                    if vendor == 0xFFFF || vendor == 0 {
                        if func == 0 { break; }
                        continue;
                    }
                    let class_rev = pci_config_read_dword(bus, dev, func, 0x08);
                    let class = ((class_rev >> 24) & 0xFF) as u8;
                    let subclass = ((class_rev >> 16) & 0xFF) as u8;
                    if class == 0x01 && subclass == 0x06 {
                        let bar5 = pci_config_read_dword(bus, dev, func, 0x24);
                        let abar = (bar5 & 0xFFFF_FFF0) as u64;
                        if abar == 0 { continue; }
                        let cmd = pci_config_read_word(bus, dev, func, 0x04);
                        pci_config_write_word(bus, dev, func, 0x04, cmd | 0x06);
                        kinfo!(LogSubsys::Ahci, "Found AHCI controller at PCI {:02x}:{:02x}.{:01x} ABAR=0x{:x}", bus, dev, func, abar);
                        return Some(abar);
                    }
                }
            }
        }
        None
    }

    fn enable_ahci(abar: u64) {
        let ghc = mmio_read32(abar, HBA_GHC);
        if (ghc & HBA_GHC_AE) == 0 {
            mmio_write32(abar, HBA_GHC, ghc | HBA_GHC_AE);
            fence(Ordering::SeqCst);
        }
    }

    /// Read PxSIG with the port command engine stopped (AHCI spec: PxSIG is
    /// only valid while PxCMD.ST=0).  Restores the previous PxCMD state for
    /// ports that were running before the probe.  (#1020)
    fn read_port_signature(abar: u64, port: usize) -> u32 {
        let cmd = port_read32(abar, port, PORT_CMD);
        let was_running = (cmd & (CMD_ST | CMD_FRE)) != 0;
        if was_running {
            port_write32(abar, port, PORT_CMD, cmd & !(CMD_ST | CMD_FRE));
            for _ in 0..10_000 {
                let c = port_read32(abar, port, PORT_CMD);
                if (c & (CMD_CR | CMD_FR)) == 0 { break; }
                core::hint::spin_loop();
            }
        }
        let sig = port_read32(abar, port, PORT_SIG);
        if was_running {
            port_write32(abar, port, PORT_CMD, cmd);
        }
        sig
    }

    /// First active SATA ATA port (ATAPI devices are deliberately ignored
    /// because the boot block-device path only implements ATA DMA), optionally
    /// skipping a port already claimed by the boot stub.  Scans all 32
    /// possible ports from HBA_PI (#1020).
    fn active_port(abar: u64, skip: Option<usize>) -> Option<usize> {
        let pi = mmio_read32(abar, HBA_PI);
        for p in 0..MAX_PORTS {
            if skip == Some(p) || (pi & (1u32 << p)) == 0 {
                continue;
            }
            let ssts = port_read32(abar, p, PORT_SSTS);
            if (ssts & 0x0F) != 0x03 {
                continue;
            }
            let sig = Self::read_port_signature(abar, p);
            // Prefer real SATA disks; an ATAPI CD-ROM in an earlier port must
            // never shadow the disk (dma_xfer only supports ATA).
            if sig == SATA_SIG_ATA {
                return Some(p);
            }
        }
        None
    }

    /// Bring up one port and return a block device for it. Buffers are
    /// per-device; two ports of the same controller get independent DMA rings.
    fn init_port(abar: u64, port: usize) -> Option<Self> {
        if port >= MAX_PORTS {
            return None;
        }
        let sig = port_read32(abar, port, PORT_SIG);
        let is_atapi = sig == SATA_SIG_ATAPI;
        kinfo!(LogSubsys::Ahci, "Using port {} sig=0x{:08x} {}", port, sig, if is_atapi { "ATAPI" } else { "ATA" });

        let (cmd_list, recv_fis, cmd_table, dma_buf) = ahci_alloc_buffers();
        if cmd_list.is_null() || recv_fis.is_null() || cmd_table.is_null() || dma_buf.is_null() {
            kerror!(LogSubsys::Ahci, "Failed to allocate DMA buffers from heap");
            return None;
        }

        let (clb_val, fb_val) = unsafe {
            let clb = &*cmd_list.add(port) as *const CmdList as u32;
            port_write32(abar, port, PORT_CLB, clb);
            port_write32(abar, port, PORT_CLBU, 0);
            let fb = &*recv_fis.add(port) as *const RecvFis as u32;
            port_write32(abar, port, PORT_FB, fb);
            port_write32(abar, port, PORT_FBU, 0);
            port_write32(abar, port, PORT_SERR, port_read32(abar, port, PORT_SERR));
            (clb, fb)
        };

        if !port_reset_and_start(abar, port) {
            kerror!(LogSubsys::Ahci, "Port {} failed to start", port);
            return None;
        }

        let ncq_ct_layout = Layout::from_size_align(
            core::mem::size_of::<CmdTable>() * NCQ_MAX_TAGS, 128).unwrap();
        let ncq_db_layout = Layout::from_size_align(
            NCQ_SLOT_BUF_SIZE * NCQ_MAX_TAGS, 64).unwrap();
        let ncq_ct_ptr = unsafe { alloc_zeroed(ncq_ct_layout) } as *mut CmdTable;
        let ncq_db_ptr = unsafe { alloc_zeroed(ncq_db_layout) };
        if ncq_ct_ptr.is_null() || ncq_db_ptr.is_null() {
            kerror!(LogSubsys::Ahci, "Failed to allocate NCQ buffers");
            if !ncq_ct_ptr.is_null() { unsafe { alloc::alloc::dealloc(ncq_ct_ptr as *mut u8, ncq_ct_layout); } }
            if !ncq_db_ptr.is_null() { unsafe { alloc::alloc::dealloc(ncq_db_ptr, ncq_db_layout); } }
            return None;
        }

        let ncq_supported = self_detect_ncq(abar, port, is_atapi, cmd_list, cmd_table, dma_buf);
        if ncq_supported {
            kinfo!(LogSubsys::Ahci, "Device supports NCQ (32 tags)");
        } else {
            kinfo!(LogSubsys::Ahci, "Device does NOT support NCQ, using legacy path");
        }

        let num_sectors = 0x0012_4F00u64;
        kinfo!(LogSubsys::Ahci, "Boot AHCI ready on port {}", port);
        let mut ports = BOOT_AHCI_PORTS.lock();
        if let Some(slot) = ports.iter_mut().find(|p| p.is_none()) {
            *slot = Some((abar, port, clb_val, fb_val));
        }

        Some(BootAhci {
            abar, port, base_lba: 0, num_sectors, is_atapi,
            ncq_supported,
            cmd_list, recv_fis, cmd_table, dma_buf,
            ncq_cmd_tables: ncq_ct_ptr,
            ncq_dma_bufs: ncq_db_ptr,
            tag_map: IrpTagMap::new(),
            next_slot: 0,
        })
    }

    pub fn probe() -> Option<Self> {
        let abar = Self::find_controller()?;
        Self::enable_ahci(abar);
        let pi = mmio_read32(abar, HBA_PI);
        kinfo!(LogSubsys::Ahci, "Ports implemented: 0x{:08x}", pi);
        let port = Self::active_port(abar, None)?;
        Self::init_port(abar, port)
    }

    /// Expose the next active port of the boot controller as a second block
    /// device (new disk attached to the same AHCI controller, #1114).
    pub fn probe_secondary() -> Option<Self> {
        let (abar, boot_port) = {
            let ports = BOOT_AHCI_PORTS.lock();
            let (abar, port, _, _) = (*ports.iter().flatten().next()?);
            (abar, port)
        };
        let port = Self::active_port(abar, Some(boot_port))?;
        Self::init_port(abar, port)
    }

    /// Physical port owned by the early-boot AHCI stub, if any. NEM AHCI
    /// must not register a second block device for this port: the boot stub
    /// keeps its own command list/FIS and I/O through the NEM path would be
    /// broken after `reclaim_ahci_port` (#1118).
    pub fn boot_ports() -> [Option<usize>; MAX_PORTS] {
        let ports = BOOT_AHCI_PORTS.lock();
        core::array::from_fn(|i| ports[i].map(|p| p.1))
    }

    /// Reclaim the AHCI port after a NEM AHCI driver overrides PORT_CLB/PORT_FB.
    /// Must be called after boot_load_all() but before any further DMA via BootAhci.
    pub fn reclaim_ahci_port() {
        let snapshot = *BOOT_AHCI_PORTS.lock();
        for entry in snapshot.into_iter().flatten() {
            Self::reclaim_one(entry);
        }
    }

    fn reclaim_one((abar, port, saved_clb, saved_fb): (u64, usize, u32, u32)) {
        kinfo!(LogSubsys::Ahci, "Reclaiming port {} after NEM driver init", port);

        // Stop the port so we can safely change CLB/FB
        let cmd = port_read32(abar, port, PORT_CMD);
        if (cmd & CMD_ST) != 0 || (cmd & CMD_FRE) != 0 {
            port_write32(abar, port, PORT_CMD, cmd & !(CMD_ST | CMD_FRE));
            for _ in 0..10000 {
                let c = port_read32(abar, port, PORT_CMD);
                if (c & (CMD_CR | CMD_FR)) == 0 { break; }
            }
        }

        // Restore BootAhci's own DMA buffer addresses (overwritten by NEM driver)
        port_write32(abar, port, PORT_CLB, saved_clb);
        port_write32(abar, port, PORT_CLBU, 0);
        port_write32(abar, port, PORT_FB, saved_fb);
        port_write32(abar, port, PORT_FBU, 0);

        // Clear error status
        port_write32(abar, port, PORT_IS, 0xFFFF_FFFF);
        port_write32(abar, port, PORT_SERR, 0xFFFF_FFFF);

        // Restart the port with BootAhci's buffers
        port_write32(abar, port, PORT_CMD, CMD_ST | CMD_FRE | CMD_POD | CMD_SUD);
        for _ in 0..10000 {
            let c = port_read32(abar, port, PORT_CMD);
            if (c & CMD_CR) == 0 { break; }
        }

        kinfo!(LogSubsys::Ahci, "Port reclaimed successfully (BootAhci buffers restored)");
    }
}

impl BlockDevice for BootAhci {
    fn stable_id(&self) -> u64 {
        0x4148_4349_0000_0000 | ((self.abar & 0xFFFF_FFFF) << 8) | self.port as u64
    }

    fn submit_irp(&mut self, irp_id: IrpId) -> Result<(), ()> {
        let params = irp::irp_get_params(irp_id).ok_or(())?;
        let is_write = match params.op {
            IrpOp::Read => false,
            IrpOp::Write => true,
            _ => {
                irp::irp_complete_result(irp_id, Ok(()));
                return Ok(());
            }
        };
        // #980: validate params.count (not buf_len / 512) for every path,
        // rejecting zero/oversized counts, short buffers and null pointers.
        let xfer_len = match validated_irp_xfer(&params) {
            Ok(len) => len,
            Err(()) => {
                irp::irp_complete_result(irp_id, Err(()));
                return Ok(());
            }
        };
        if !is_write && self.ncq_supported {
            // Single NCQ read: use the allocated hardware tag for both the
            // tag map and the command-list slot.
            let tag = match self.tag_map.alloc_tag() {
                Some(t) => t,
                None => {
                    irp::irp_complete_result(irp_id, Err(()));
                    return Ok(());
                }
            };
            if !self.tag_map.assign(tag, irp_id) {
                irp::irp_complete_result(irp_id, Err(()));
                return Ok(());
            }
            let cmd = ncq::NcqCmd {
                tag,
                lba: params.lba,
                count: params.count,
                buf: params.buf,
                is_write: false,
            };
            let succeeded = self.ncq_batch_xfer(&[cmd]);
            self.tag_map.free(tag);
            let ok = (succeeded & (1u32 << tag)) != 0;
            irp::irp_complete_result(irp_id, if ok { Ok(()) } else { Err(()) });
            return Ok(());
        }
        let result = if is_write {
            let buf_slice = unsafe { core::slice::from_raw_parts(params.buf, xfer_len) };
            self.write_blocks(params.lba, params.count, buf_slice)
        } else {
            let buf_slice = unsafe { core::slice::from_raw_parts_mut(params.buf, xfer_len) };
            self.read_blocks(params.lba, params.count, buf_slice)
        };
        irp::irp_complete_result(irp_id, result);
        Ok(())
    }

    fn read_blocks(&mut self, lba: u64, count: u8, buf: &mut [u8]) -> Result<(), ()> {
        self.dma_xfer(lba, count, buf.as_ptr(), buf.len(), false)
    }

    fn write_blocks(&mut self, lba: u64, count: u8, buf: &[u8]) -> Result<(), ()> {
        self.dma_xfer(lba, count, buf.as_ptr(), buf.len(), true)
    }

    fn flush(&mut self) -> Result<(), ()> {
        self.flush_dev()
    }

    fn num_sectors(&self) -> Option<u64> {
        Some(self.num_sectors)
    }

    fn set_base_lba(&mut self, lba: u64) {
        self.base_lba = lba;
    }

    fn base_lba(&self) -> u64 {
        self.base_lba
    }

    /// Poll for NCQ tag-based completion: check if a specific tag has completed.
    fn poll_irp(&mut self, irp_id: IrpId) -> irp::IrpStatus {
        if !self.ncq_supported {
            return irp::irp_get_status(irp_id);
        }
        // Check if any completed tag matches this IRP
        let ci = port_read32(self.abar, self.port, PORT_CI);
        for t in 0..NCQ_MAX_TAGS as u8 {
            if (ci & (1u32 << t)) == 0 {
                if let Some(mapped) = self.tag_map.lookup(t) {
                    if mapped == irp_id {
                        return irp::IrpStatus::Completed;
                    }
                }
            }
        }
        irp::irp_get_status(irp_id)
    }
}

/// Register AHCI regression tests (module in `ahci/tests.rs`).
pub fn register_tests() {
    tests::register_tests();
}
