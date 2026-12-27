#![allow(dead_code)]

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

    fn build_ncq_cfis(lba: u64, count: u8, tag: u8, is_write: bool) -> Result<[u8; 64], ()> {
        if count == 0 || count > 8 || tag >= NCQ_MAX_TAGS as u8 {
            return Err(());
        }
        let mut cfis = [0u8; 64];
        cfis[0] = 0x27;
        cfis[1] = 0x80;
        cfis[2] = if is_write { ATA_CMD_WRITE_FPDMA_QUEUED } else { ATA_CMD_READ_FPDMA_QUEUED };
        cfis[4] = (lba & 0xFF) as u8;
        cfis[5] = ((lba >> 8) & 0xFF) as u8;
        cfis[6] = ((lba >> 16) & 0xFF) as u8;
        cfis[7] = 0x40; // LBA mode
        cfis[8] = ((lba >> 24) & 0xFF) as u8;
        cfis[9] = ((lba >> 32) & 0xFF) as u8;
        cfis[10] = ((lba >> 40) & 0xFF) as u8;
        // ACS-4 FPDMA QUEUED: Features (byte 3, exp byte 11) carries the
        // sector count; Sector Count (byte 12) bits [7:3] carry the NCQ tag.
        cfis[3] = count;
        cfis[11] = 0;
        cfis[12] = tag << 3;
        cfis[13] = 0;
        Ok(cfis)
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

    /// Issue ATA FLUSH CACHE EXT and wait for completion (#975).
    fn flush_dev(&mut self) -> Result<(), ()> {
        if self.is_atapi {
            return Err(());
        }
        let port = self.port;
        let abar = self.abar;
        let slot = self.next_slot;
        self.next_slot = (self.next_slot + 1) % 2;
        let ci_mask = 1u32 << slot;

        for attempt in 0..2 {
            unsafe {
                let ct = &mut *self.cmd_table.add(port);
                let ct_inner = &mut ct.0;
                ct_inner.cfis = [0; 64];
                // H2D register FIS, command = FLUSH CACHE EXT (0xEA).
                ct_inner.cfis[0] = 0x27;
                ct_inner.cfis[1] = 0x80;
                ct_inner.cfis[2] = 0xEA;
                for entry in ct_inner.prdt.iter_mut() {
                    *entry = EMPTY_PRD;
                }
                let cl = &mut *self.cmd_list.add(port);
                cl.0[slot as usize] = CmdHeader {
                    opts: 5 | (1 << 6),
                    prdtl: 0,
                    prdbc: 0,
                    ctba: ct as *mut CmdTable as u32,
                    ctba_hi: 0,
                    reserved: [0; 4],
                };
            }
            fence(Ordering::SeqCst);
            let start = crate::hal::rdtsc();
            port_write32(abar, port, PORT_CI, ci_mask);

            let mut cleared = false;
            let mut poll: u64 = 0;
            for _ in 0..2_000_000 {
                if port_read32(abar, port, PORT_CI) & ci_mask == 0 {
                    cleared = true;
                    break;
                }
                poll += 1;
                if poll.is_multiple_of(10_000)
                    && crate::hal::elapsed_ms(start, crate::hal::rdtsc()) > 5000
                {
                    break;
                }
                core::hint::spin_loop();
            }
            let is = port_read32(abar, port, PORT_IS);
            if is != 0 {
                port_write32(abar, port, PORT_IS, is);
            }
            let _ = port_read32(abar, port, PORT_TFD);
            let tfd = port_read32(abar, port, PORT_TFD);
            let serr = port_read32(abar, port, PORT_SERR);
            if cleared && (tfd & (TFD_BSY | TFD_DRQ | 1)) == 0 {
                return Ok(());
            }
            kerror!(LogSubsys::Ahci,
                "[AHCI_FLUSH] attempt={} tfd=0x{:02x} serr=0x{:08x}",
                attempt, tfd, serr);
            if serr != 0 {
                port_write32(abar, port, PORT_SERR, serr);
            }
            // Reset the command engine before the single retry.
            let cmd = port_read32(abar, port, PORT_CMD);
            port_write32(abar, port, PORT_CMD, cmd & !(CMD_ST | CMD_FRE));
            for _ in 0..10_000 {
                if port_read32(abar, port, PORT_CMD) & (CMD_CR | CMD_FR) == 0 {
                    break;
                }
            }
            port_write32(abar, port, PORT_CMD, CMD_ST | CMD_FRE | CMD_POD | CMD_SUD);
            for _ in 0..10_000 {
                if port_read32(abar, port, PORT_CMD) & CMD_CR == 0 {
                    break;
                }
            }
        }
        Err(())
    }

    fn dma_xfer(&mut self, lba: u64, count: u8, buf: *const u8, buf_len: usize, is_write: bool) -> Result<(), ()> {
        // #965: never copy more than the caller's slice or the bounce buffer.
        let xfer_len = validated_xfer_len(count, buf_len)?;
        let port = self.port;
        let abar = self.abar;
        let abs_lba = self.base_lba.wrapping_add(lba);
        // Alternate slot between 0 and 1 to work around QEMU AHCI emulation
        // that can stall when reusing the same slot on back-to-back commands.
        let slot = self.next_slot;
        self.next_slot = (self.next_slot + 1) % 2;
        let ci_mask = 1u32 << slot;

        if self.is_atapi {
            return Err(());
        }

        // Retry loop: issue command, poll for completion, reset port + retry on timeout
        for attempt in 0..2 {
            // Prepare command table — re-done on each retry attempt
            unsafe {
                let dbuf = self.dma_buf.add(DMA_BUF_SIZE * port);
                let dbuf_phys = dbuf as u32;

                let ct = &mut *self.cmd_table.add(port);
                let ct_inner = &mut ct.0;
                ct_inner.cfis = [0; 64];
                ct_inner.cfis[0] = 0x27;
                ct_inner.cfis[1] = 0x80;
                if is_write {
                    ct_inner.cfis[2] = ATA_CMD_WRITE_DMA_EXT;
                } else {
                    ct_inner.cfis[2] = ATA_CMD_READ_DMA_EXT;
                }
                ct_inner.cfis[4] = (abs_lba & 0xFF) as u8;
                ct_inner.cfis[5] = ((abs_lba >> 8) & 0xFF) as u8;
                ct_inner.cfis[6] = ((abs_lba >> 16) & 0xFF) as u8;
                ct_inner.cfis[7] = 0x40;
                ct_inner.cfis[8] = ((abs_lba >> 24) & 0xFF) as u8;
                ct_inner.cfis[9] = ((abs_lba >> 32) & 0xFF) as u8;
                ct_inner.cfis[10] = ((abs_lba >> 40) & 0xFF) as u8;
                ct_inner.cfis[12] = count;
                ct_inner.cfis[13] = 0;

                if is_write {
                    core::ptr::copy_nonoverlapping(buf, dbuf, xfer_len);
                }

                let nprd = 1;
                for i in 0..MAX_PRD_ENTRIES {
                    ct_inner.prdt[i] = EMPTY_PRD;
                }
                ct_inner.prdt[0].data_base = dbuf_phys;
                ct_inner.prdt[0].data_base_hi = 0;
                ct_inner.prdt[0].count = (xfer_len as u32 - 1) | (1 << 31);

                let cl = &mut *self.cmd_list.add(port);
                cl.0[slot as usize] = CmdHeader {
                    opts: 5 | (1 << 6),
                    prdtl: nprd as u16,
                    prdbc: 0,
                    ctba: ct as *mut CmdTable as u32,
                    ctba_hi: 0,
                    reserved: [0; 4],
                };
            }

            fence(Ordering::SeqCst);
            crate::hal::bench::ahci_cmd_start();
            let cmd_start = crate::hal::rdtsc();
            port_write32(abar, port, PORT_CI, ci_mask);

            let mut poll_count: u64 = 0;
            let mut cmd_timed_out = false;
            let mut ci_cleared = false;
            for _ in 0..2_000_000 {
                let ci = port_read32(abar, port, PORT_CI);
                poll_count += 1;
                if (ci & ci_mask) == 0 {
                    ci_cleared = true;
                    break;
                }
                if poll_count.is_multiple_of(10_000)
                    && crate::hal::elapsed_ms(cmd_start, crate::hal::rdtsc()) > 5000 {
                        cmd_timed_out = true;
                        break;
                }
                core::hint::spin_loop();
            }
            // If we exhausted iterations without CI clearing, it's a timeout
            if !ci_cleared {
                cmd_timed_out = true;
            }
            crate::hal::bench::ahci_cmd_polled(poll_count);
            let wait = crate::hal::elapsed_ms(cmd_start, crate::hal::rdtsc());
            crate::hal::bench::ahci_cmd_done(wait);

            if !cmd_timed_out {
                // Clear pending IS bits (write-1-to-clear) — between back-to-back commands.
                let is_final = port_read32(abar, port, PORT_IS);
                if is_final != 0 {
                    port_write32(abar, port, PORT_IS, is_final);
                }
                // Double-read TFD to flush the IDE bus state in QEMU AHCI emulation.
                let _tfd_sync = port_read32(abar, port, PORT_TFD);

                let tfd = port_read32(abar, port, PORT_TFD);
                if (tfd & (TFD_BSY | TFD_DRQ | 1)) != 0 {
                    let serr = port_read32(abar, port, PORT_SERR);
                    crate::hal::bench::ahci_dma_failure();
                    kerror!(LogSubsys::Ahci,
                        "DMA error op={} lba={} tfd=0x{:02x} serr=0x{:08x}",
                        if is_write { "WR" } else { "RD" }, lba, tfd, serr);
                    return Err(());
                }

                if !is_write {
                    unsafe {
                        let dbuf = self.dma_buf.add(DMA_BUF_SIZE * port);
                        core::ptr::copy_nonoverlapping(dbuf, buf as *mut u8, xfer_len);
                    }
                }
                return Ok(());
            }

            // ── Timeout recovery ──
            let ci_st = port_read32(abar, port, PORT_CI);
            let is_st = port_read32(abar, port, PORT_IS);
            let serr_st = port_read32(abar, port, PORT_SERR);
            let tfd_st = port_read32(abar, port, PORT_TFD);
            crate::hal::bench::ahci_cmd_timeout();
            kwarn!(LogSubsys::Ahci,
                "[AHCI_TIMEOUT] attempt={} slot={} lba={} count={} \
                 CI=0x{:08x} IS=0x{:08x} SERR=0x{:08x} TFD=0x{:08x}",
                attempt, slot, lba, count, ci_st, is_st, serr_st, tfd_st);

            // Clear error status registers (write-1-to-clear)
            if serr_st != 0 {
                port_write32(abar, port, PORT_SERR, serr_st);
            }
            if is_st != 0 {
                port_write32(abar, port, PORT_IS, is_st);
            }

            // Stop command engine: clear ST and FRE, wait for CR and FR to clear
            let cmd = port_read32(abar, port, PORT_CMD);
            port_write32(abar, port, PORT_CMD, cmd & !(CMD_ST | CMD_FRE));
            for _ in 0..10_000 {
                let c = port_read32(abar, port, PORT_CMD);
                if (c & (CMD_CR | CMD_FR)) == 0 { break; }
            }

            // Restart command engine
            port_write32(abar, port, PORT_CMD, CMD_ST | CMD_FRE | CMD_POD | CMD_SUD);
            for _ in 0..10_000 {
                let c = port_read32(abar, port, PORT_CMD);
                if (c & CMD_CR) == 0 { break; }
            }

            // Fall through to retry
        }

        // Second timeout — give up
        kerror!(LogSubsys::Ahci,
            "[AHCI_FAIL] lba={} count={} slot={} — giving up after port reset + retry",
            lba, count, slot);
        Err(())
    }

    /// NCQ batch transfer: issue up to 32 concurrent FPDMA QUEUED commands.
    /// Each entry in `cmds` is (lba, count, buf, is_write).
    /// Returns number of successfully completed commands.
    pub fn ncq_batch_xfer(&mut self, cmds: &[(u64, u8, *mut u8, bool)]) -> usize {
        if !self.ncq_supported || cmds.is_empty() {
            return 0;
        }

        let batch_size = cmds.len().min(NCQ_MAX_TAGS);
        // Validate all commands before programming the engine (#1023): count
        // 1..=8 sectors fits the 4 KiB per-tag DMA buffer, and buf must exist.
        for &(_, count, buf, _) in cmds.iter().take(batch_size) {
            if count == 0 || count > 8 || buf.is_null() {
                return 0;
            }
        }
        let port = self.port;
        let abar = self.abar;
        let mut ci_mask: u32 = 0;
        let mut tag_of_slot = [0u8; NCQ_MAX_TAGS];

        unsafe {
            let cl = &mut *self.cmd_list.add(port);

            for slot in 0..batch_size {
                let (lba, count, buf, is_write) = cmds[slot];
                let abs_lba = self.base_lba.wrapping_add(lba);
                let tag = slot as u8;

                let ncq_ct = &mut *self.ncq_cmd_tables.add(tag as usize);
                let ncq_ct_inner = &mut ncq_ct.0;

                ncq_ct_inner.cfis = match Self::build_ncq_cfis(abs_lba, count, tag, is_write) {
                    Ok(cfis) => cfis,
                    Err(_) => return 0,
                };

                // Per-slot DMA buffer
                let slot_dma = self.ncq_dma_bufs.add(NCQ_SLOT_BUF_SIZE * tag as usize);
                if is_write {
                    core::ptr::copy_nonoverlapping(buf, slot_dma, (count as usize) * 512);
                }

                // PRDT: 1 entry per slot (max 8 sectors = 4096 bytes fits in 4KB buffer)
                for i in 0..MAX_PRD_ENTRIES {
                    ncq_ct_inner.prdt[i] = EMPTY_PRD;
                }
                ncq_ct_inner.prdt[0].data_base = slot_dma as u32;
                ncq_ct_inner.prdt[0].data_base_hi = 0;
                ncq_ct_inner.prdt[0].count = ((count as u32) * 512 - 1) | (1 << 31);

                // Write SActive before CI (AHCI spec: SActive must be written before CI)
                port_write32(abar, port, PORT_SACT, 1u32 << tag);

                // Set up command header for this slot
                let ct_phys = self.ncq_cmd_tables.add(tag as usize) as u32;
                cl.0[tag as usize] = CmdHeader {
                    opts: 5 | (1 << 6),
                    prdtl: 1,
                    prdbc: 0,
                    ctba: ct_phys,
                    ctba_hi: 0,
                    reserved: [0; 4],
                };

                ci_mask |= 1u32 << tag;
                tag_of_slot[slot] = tag;
            }

            fence(Ordering::SeqCst);
            crate::hal::bench::ahci_cmd_start();
            let cmd_start = crate::hal::rdtsc();

            // Issue all commands at once
            port_write32(abar, port, PORT_CI, ci_mask);

            // Poll PORT_CI until all bits clear (all commands complete)
            let mut poll_count: u64 = 0;
            let mut cmd_timed_out = false;
            for _ in 0..10_000_000 {
                let ci = port_read32(abar, port, PORT_CI);
                poll_count += 1;
                if (ci & ci_mask) == 0 {
                    break;
                }
                if poll_count.is_multiple_of(50_000)
                    && crate::hal::elapsed_ms(cmd_start, crate::hal::rdtsc()) > 2000 {
                        cmd_timed_out = true;
                        break;
                    }
                core::hint::spin_loop();
            }
            crate::hal::bench::ahci_cmd_polled(poll_count);
            let wait = crate::hal::elapsed_ms(cmd_start, crate::hal::rdtsc());
            crate::hal::bench::ahci_cmd_done(wait);

            if cmd_timed_out {
                crate::hal::bench::ahci_cmd_timeout();
            }

            // Check for errors and copy back data for reads
            let tfd = port_read32(abar, port, PORT_TFD);
            let mut completed = 0;
            for slot in 0..batch_size {
                let tag = tag_of_slot[slot];
                let ci_still = port_read32(abar, port, PORT_CI);
                if (ci_still & (1u32 << tag)) != 0 {
                    continue;
                }
                let (lba, _count, buf, is_write) = cmds[slot];
                let abs_lba = self.base_lba.wrapping_add(lba);

                if (tfd & (TFD_BSY | TFD_DRQ | 1)) != 0 {
                    let serr = port_read32(abar, port, PORT_SERR);
                    kerror!(LogSubsys::Ahci, "NCQ error slot={} tag={} lba={} tfd=0x{:02x} serr=0x{:08x}", slot, tag, abs_lba, tfd, serr);
                    continue;
                }

                if !is_write {
                    let slot_dma = self.ncq_dma_bufs.add(NCQ_SLOT_BUF_SIZE * tag as usize);
                    core::ptr::copy_nonoverlapping(slot_dma, buf, (_count as usize) * 512);
                }
                completed += 1;
            }

            completed
        }
    }
}

impl BootAhci {
    /// Queue multiple IRPs for NCQ batch execution. Up to 32 IRPs can be
    /// queued; they are dispatched in a single FPDMA QUEUED command batch.
    /// Returns number of IRPs successfully submitted.
    pub fn ncq_submit_irp_batch(&mut self, irp_ids: &[IrpId]) -> usize {
        if !self.ncq_supported || irp_ids.is_empty() {
            return 0;
        }

        let batch_size = irp_ids.len().min(NCQ_MAX_TAGS);
        let mut cmds = [(0u64, 0u8, core::ptr::null_mut(), false); NCQ_MAX_TAGS];
        let mut tag_for_irp: [u8; NCQ_MAX_TAGS] = [0xFF; NCQ_MAX_TAGS];
        let mut valid = 0usize;

        for &irp_id in irp_ids.iter().take(batch_size) {
            let params = match irp::irp_get_params(irp_id) {
                Some(p) => p,
                None => continue,
            };
            // #965: never queue a command that would overrun the IRP buffer
            // or the per-tag NCQ DMA buffer.
            if validated_xfer_len(params.count, params.buf_len).is_err() {
                kerror!(LogSubsys::Ahci, "NCQ batch: invalid length count={} len={}", params.count, params.buf_len);
                continue;
            }
            let tag = match self.tag_map.alloc_tag() {
                Some(t) => t,
                None => continue,
            };
            if !self.tag_map.assign(tag, irp_id) {
                continue;
            }
            let is_write = matches!(params.op, irp::IrpOp::Write);
            cmds[valid] = (params.lba, params.count, params.buf, is_write);
            tag_for_irp[valid] = tag;
            valid += 1;
        }

        if valid == 0 {
            return 0;
        }

        let completed = self.ncq_batch_xfer(&cmds[..valid]);

        // Complete IRPs based on completion results
        for (i, &tag) in tag_for_irp.iter().enumerate().take(valid) {
            if let Some(irp_id) = self.tag_map.free(tag) {
                if i < completed {
                    irp::irp_complete_result(irp_id, Ok(()));
                } else {
                    irp::irp_complete_result(irp_id, Err(()));
                }
            }
        }

        completed
    }
}

impl BlockDevice for BootAhci {
    fn stable_id(&self) -> u64 {
        0x4148_4349_0000_0000 | ((self.abar & 0xFFFF_FFFF) << 8) | self.port as u64
    }

    fn submit_irp(&mut self, irp_id: IrpId) -> Result<(), ()> {
        let params = irp::irp_get_params(irp_id).ok_or(())?;
        match params.op {
            IrpOp::Read => {
                // Use NCQ if supported (single command via NCQ slot 0)
                if self.ncq_supported {
                    if validated_xfer_len(params.count, params.buf_len).is_err() {
                        irp::irp_complete_result(irp_id, Err(()));
                        return Ok(());
                    }
                    let tag = self.tag_map.alloc_tag().unwrap_or(0);
                    self.tag_map.assign(tag, irp_id);
                    let cmds = [(params.lba, params.count, params.buf, false)];
                    let completed = self.ncq_batch_xfer(&cmds);
                    self.tag_map.free(tag);
                    if completed > 0 {
                        irp::irp_complete_result(irp_id, Ok(()));
                    } else {
                        irp::irp_complete_result(irp_id, Err(()));
                    }
                } else {
                    let buf_slice = unsafe { core::slice::from_raw_parts_mut(params.buf, params.buf_len) };
                    let count = (params.buf_len / 512) as u8;
                    let result = self.read_blocks(params.lba, count, buf_slice);
                    irp::irp_complete_result(irp_id, result);
                }
            }
            IrpOp::Write => {
                let buf_slice = unsafe { core::slice::from_raw_parts(params.buf, params.buf_len) };
                let count = (params.buf_len / 512) as u8;
                let result = self.write_blocks(params.lba, count, buf_slice);
                irp::irp_complete_result(irp_id, result);
            }
            _ => {
                irp::irp_complete_result(irp_id, Ok(()));
                return Ok(());
            }
        }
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

/// #965: the AHCI transfer length must fit both the caller slice and the
/// per-port bounce buffer; zero-sector commands are rejected too.
pub fn register_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("ahci_xfer_len_rejects_invalid_buffers", {
        // Zero sectors cannot be encoded (PRDT count would underflow).
        test_true!(validated_xfer_len(0, 512).is_err());
        // A 1-byte caller slice must never receive 8 sectors.
        test_true!(validated_xfer_len(8, 1).is_err());
        test_true!(validated_xfer_len(1, 511).is_err());
        // Exactly one/full bounce buffer is valid.
        test_true!(validated_xfer_len(1, 512).is_ok());
        test_true!(validated_xfer_len(8, 4096).is_ok());
        // More than the 4 KiB bounce buffer is rejected.
        test_true!(validated_xfer_len(9, 4608).is_err());
        test_eq!(validated_xfer_len(2, 1024).unwrap(), 1024);
    });

    #[repr(align(4096))]
    struct FakeAhci([u8; 0x2000]);
    static mut FAKE_AHCI: FakeAhci = FakeAhci([0; 0x2000]);

    fn fake_reset() -> u64 {
        let base = unsafe { core::ptr::addr_of_mut!(FAKE_AHCI.0) as u64 };
        unsafe { core::ptr::write_bytes(base as *mut u8, 0, 0x2000); }
        base
    }
    fn fake_wr(base: u64, off: u64, val: u32) {
        unsafe { core::ptr::write_volatile((base + off) as *mut u32, val); }
    }
    fn fake_port(base: u64, port: usize, reg: u64, val: u32) {
        fake_wr(base, PORT_REG_BASE + (port as u64) * PORT_STRIDE + reg, val);
    }

    test_case!("ahci_probe_skips_atapi_and_scans_all_ports", {
        let base = fake_reset();
        // Ports 0 (ATAPI), 2 (ATA) and 31 (ATA) implemented.
        fake_wr(base, HBA_PI, (1 << 0) | (1 << 2) | (1 << 31));
        for p in [0usize, 2, 31] {
            fake_port(base, p, PORT_SSTS, 0x03); // DET=3 link up
        }
        fake_port(base, 0, PORT_SIG, SATA_SIG_ATAPI);
        fake_port(base, 2, PORT_SIG, SATA_SIG_ATA);
        fake_port(base, 31, PORT_SIG, SATA_SIG_ATA);
        // Port 2 runs before probe; read_port_signature must stop and restore.
        fake_port(base, 2, PORT_CMD, CMD_ST | CMD_FRE);
        test_eq!(BootAhci::active_port(base, None), Some(2));
        test_eq!(port_read32(base, 2, PORT_CMD), CMD_ST | CMD_FRE);
        // Skipping the boot port finds the disk in port 31 (>=2).
        test_eq!(BootAhci::active_port(base, Some(2)), Some(31));
        // ATAPI alone yields None (never select an unusable device).
        fake_port(base, 31, PORT_SIG, SATA_SIG_ATAPI);
        test_eq!(BootAhci::active_port(base, Some(2)), None);
        // Offline port is ignored even if its signature looks like ATA.
        fake_port(base, 31, PORT_SSTS, 0);
    });

    test_case!("ahci_ncq_fis_encodes_count_and_tag", {
        let cfis = BootAhci::build_ncq_cfis(0x11_2233_4455, 8, 5, false).unwrap();
        test_eq!(cfis[2], ATA_CMD_READ_FPDMA_QUEUED);
        test_eq!(cfis[3], 8);
        test_eq!(cfis[11], 0);
        test_eq!(cfis[12], 5 << 3);
        test_eq!(cfis[13], 0);
        test_eq!(cfis[4], 0x55);
        test_eq!(cfis[5], 0x44);
        test_eq!(cfis[6], 0x33);
        test_eq!(cfis[8], 0x22);
        test_eq!(cfis[9], 0x11);
        let wr = BootAhci::build_ncq_cfis(0, 1, 31, true).unwrap();
        test_eq!(wr[2], ATA_CMD_WRITE_FPDMA_QUEUED);
        test_eq!(wr[3], 1);
        test_eq!(wr[12], 31 << 3);
        test_true!(BootAhci::build_ncq_cfis(0, 0, 0, false).is_err());
        test_true!(BootAhci::build_ncq_cfis(0, 9, 0, false).is_err());
        test_true!(BootAhci::build_ncq_cfis(0, 1, 32, false).is_err());
    });
}
