#![allow(dead_code)]
use core::sync::atomic::{fence, Ordering};
use crate::log::LogSubsys;

struct NvmeInfo {
    bus: u8,
    device: u8,
    func: u8,
    bar0_phys: u64,
}

fn find_nvme_controller() -> Option<NvmeInfo> {
    for bus in 0..=0 {
        for dev in 0..32 {
            for func in 0..8 {
                let vendor = crate::drivers::pci::pci_config_read_word(bus, dev, func, 0);
                if vendor == 0xFFFF || vendor == 0 {
                    if func == 0 { break; }
                    continue;
                }

                let class_rev = crate::drivers::pci::pci_config_read_dword(bus, dev, func, 0x08);
                let class = ((class_rev >> 24) & 0xFF) as u8;
                let subclass = ((class_rev >> 16) & 0xFF) as u8;
                let prog_if = ((class_rev >> 8) & 0xFF) as u8;

                if class == 0x01 && subclass == 0x08 && prog_if == 0x02 {
                    let bar0 = crate::drivers::pci::pci_config_read_dword(bus, dev, func, 0x10);
                    let bar_is_64bit = (bar0 & 0x06) == 0x04;
                    let bar0_phys = if bar_is_64bit {
                        let bar1 = crate::drivers::pci::pci_config_read_dword(bus, dev, func, 0x14);
                        ((bar1 as u64) << 32) | (bar0 as u64 & 0xFFFF_FFF0)
                    } else {
                        (bar0 & 0xFFFF_FFF0) as u64
                    };
                    return Some(NvmeInfo { bus, device: dev, func, bar0_phys });
                }
            }
        }
    }
    None
}

fn nvme_enable(nvme: &NvmeInfo) {
    let cmd = crate::drivers::pci::pci_config_read_word(nvme.bus, nvme.device, nvme.func, 0x04);
    crate::drivers::pci::pci_config_write_word(nvme.bus, nvme.device, nvme.func, 0x04, cmd | 0x06);
}

const NVME_CC: u64 = 0x0014;
const NVME_CSTS: u64 = 0x001C;

const CC_EN: u32 = 1 << 0;

const CSTS_RDY: u32 = 1 << 0;
const CSTS_CFS: u32 = 1 << 1;

const ADMIN_IDENTIFY: u8 = 0x06;
const ADMIN_CREATE_IO_CQ: u8 = 0x05;
const ADMIN_CREATE_IO_SQ: u8 = 0x01;
const ADMIN_DELETE_IO_CQ: u8 = 0x04;
const ADMIN_DELETE_IO_SQ: u8 = 0x00;

const IO_WRITE: u8 = 0x01;
const IO_READ: u8 = 0x02;

const ASQ_ENTRIES: u16 = 64;
const ACQ_ENTRIES: u16 = 64;
const IOSQ_ENTRIES: u16 = 32;
const IOCQ_ENTRIES: u16 = 32;

const SQE_SIZE: u16 = 64;
const CQE_SIZE: u16 = 16;
const PAGE_SIZE_4K: u64 = 4096;

const NVME_MMIO_VIRT: u64 = 0xFFE0_0000;

#[repr(C, align(4096))]
struct IdentifyCtrl {
    _data: [u8; 4096],
}

impl IdentifyCtrl {
    fn nn(&self) -> u32 {
        u32::from_ne_bytes([self._data[384], self._data[385], self._data[386], self._data[387]])
    }
    fn serial(&self) -> &[u8] {
        &self._data[4..24]
    }
    fn model(&self) -> &[u8] {
        &self._data[24..64]
    }
}

#[repr(C, align(4096))]
struct IdentifyNs {
    data: [u8; 4096],
}

impl IdentifyNs {
    fn nsze(&self) -> u64 {
        u64::from_le_bytes(self.data[0..8].try_into().unwrap())
    }
    fn flbas(&self) -> u8 {
        // NVMe Identify Namespace: FLBAS is byte 26, bits 3:0 (#1019).
        self.data[26] & 0x0F
    }
    fn lbads(&self) -> u8 {
        let flbas = self.flbas();
        let lbaf_off = 128 + (flbas as usize) * 4;
        self.data[lbaf_off + 2] // LBADS is 3rd byte of LBAF entry
    }
}

pub struct NvmeDriver {
    regs_virt: u64,
    dstrd: u8,
    timeout_ms: u32,
    asq_phys: u64,
    acq_phys: u64,
    asq_tail: u16,
    acq_head: u16,
    acq_phase: bool,
    iosq_phys: u64,
    iocq_phys: u64,
    iosq_tail: u16,
    iocq_head: u16,
    iocq_phase: bool,
    io_sq_id: u16,
    io_cq_id: u16,
    dma_buf_phys: u64,
    nsid: u32,
    /// Total device capacity in 512-byte sectors (BlockDevice contract).
    ns_sectors: u64,
    lbads: u8,
    base_lba: u64,
    bus: u8,
    dev: u8,
    func: u8,
    msi_vector: Option<u8>,
    /// Guard against recursive controller recovery from within recovery.
    recovering: bool,
    /// Number of timeout recoveries performed (diagnostics/tests).
    recovery_count: u32,
}

unsafe impl Send for NvmeDriver {}

impl NvmeDriver {
    fn mmio_read32(&self, off: u64) -> u32 {
        unsafe { crate::hal::mmio::read32((self.regs_virt + off) as usize) }
    }
    fn mmio_write32(&self, off: u64, val: u32) {
        unsafe { crate::hal::mmio::write32((self.regs_virt + off) as usize, val) }
    }
    fn mmio_read64(&self, off: u64) -> u64 {
        unsafe { crate::hal::mmio::read64((self.regs_virt + off) as usize) }
    }
    fn mmio_write64(&self, off: u64, val: u64) {
        unsafe { crate::hal::mmio::write64((self.regs_virt + off) as usize, val) }
    }

    fn sq_db(&self, qid: u16) -> *mut u32 {
        let stride = 4u64 << self.dstrd;
        (self.regs_virt + 0x1000 + (2 * qid as u64) * stride) as *mut u32
    }
    fn cq_db(&self, qid: u16) -> *mut u32 {
        let stride = 4u64 << self.dstrd;
        (self.regs_virt + 0x1000 + (2 * qid as u64 + 1) * stride) as *mut u32
    }

    fn ring_sq_db(&self, qid: u16, tail: u16) {
        ktrace!(LogSubsys::Nvme, "SQ doorbell: qid={} tail={}", qid, tail);
        fence(Ordering::SeqCst);
        unsafe { crate::hal::mmio::write32(self.sq_db(qid) as usize, tail as u32) };
    }
    fn ring_cq_db(&self, qid: u16, head: u16) {
        fence(Ordering::SeqCst);
        unsafe { crate::hal::mmio::write32(self.cq_db(qid) as usize, head as u32) };
    }

    fn wait_rdy(&self, target: u32) -> bool {
        for _ in 0..self.timeout_ms * 10 {
            if (self.mmio_read32(NVME_CSTS) & CSTS_RDY) == target {
                return true;
            }
            wait_tick();
        }
        false
    }

    fn alloc_contig(count: u16, entry_size: u16) -> (u64, u64) {
        let total = (count as u64) * (entry_size as u64);
        let npages = total.div_ceil(PAGE_SIZE_4K);
        let first = crate::memory::allocate_frame().unwrap_or(0);
        if first == 0 { return (0, 0); }
        for i in 1..npages {
            if crate::memory::allocate_frame().is_none() {
                for j in 0..i { crate::memory::free_frame(first + j * PAGE_SIZE_4K); }
                return (0, 0);
            }
        }
        (first, npages * PAGE_SIZE_4K)
    }

    fn free_contig(phys: u64, size: u64) {
        let npages = size.div_ceil(PAGE_SIZE_4K);
        for i in 0..npages { crate::memory::free_frame(phys + i * PAGE_SIZE_4K); }
    }

    fn zero_phys(phys: u64, size: u64) {
        let ptr = phys as *mut u32;
        for i in 0..(size as usize / 4) {
            unsafe { ptr.add(i).write_volatile(0u32) };
        }
        fence(Ordering::SeqCst);
    }

    /// Write 64-byte admin SQE to ASQ entry 0 using volatile u32 stores.
    /// NVMe SQE layout: DW0=CDW0, DW1=NSID, DW2-5=RSVD, DW6-7=PRP1, DW8-9=PRP2, DW10-15=CDW10-15
    unsafe fn poke_admin_sqe(asq: u64, cdw0: u32, nsid: u32, prp1: u64, cdw10: u32, cdw11: u32) {
        let p = asq as *mut u32;
        p.add(0).write_volatile(cdw0);
        p.add(1).write_volatile(nsid);
        p.add(2).write_volatile(0);
        p.add(3).write_volatile(0);
        p.add(4).write_volatile(0);
        p.add(5).write_volatile(0);
        p.add(6).write_volatile(prp1 as u32);
        p.add(7).write_volatile((prp1 >> 32) as u32);
        p.add(8).write_volatile(0);
        p.add(9).write_volatile(0);
        p.add(10).write_volatile(cdw10);
        p.add(11).write_volatile(cdw11);
        p.add(12).write_volatile(0);
        p.add(13).write_volatile(0);
        p.add(14).write_volatile(0);
        p.add(15).write_volatile(0);
        fence(Ordering::SeqCst);
    }

    unsafe fn poke_io_sqe(sq: u64, cdw0: u32, nsid: u32, prp1: u64, slba: u64, nlb: u16) {
        let p = sq as *mut u32;
        p.add(0).write_volatile(cdw0);
        p.add(1).write_volatile(nsid);
        p.add(2).write_volatile(0);
        p.add(3).write_volatile(0);
        p.add(4).write_volatile(0);
        p.add(5).write_volatile(0);
        p.add(6).write_volatile(prp1 as u32);
        p.add(7).write_volatile((prp1 >> 32) as u32);
        p.add(8).write_volatile(0);
        p.add(9).write_volatile(0);
        p.add(10).write_volatile(slba as u32);
        p.add(11).write_volatile((slba >> 32) as u32);
        p.add(12).write_volatile((nlb as u32).wrapping_sub(1));
        p.add(13).write_volatile(0);
        p.add(14).write_volatile(0);
        p.add(15).write_volatile(0);
        fence(Ordering::SeqCst);
    }

    /// Consume one completion entry at `cqe_base` if its phase matches.
    /// Returns `(cdw0, cid, status)` and advances head/phase. The CID is
    /// reported for diagnostics only; per NVMe 1.4 the CQ is consumed by phase
    /// and a stale/timed-out completion must not desynchronize the queue
    /// (#1021).
    fn consume_cqe_at(cqe_base: u64, head: &mut u16, phase: &mut bool, entries: u16)
        -> Option<(u32, u16, u16)>
    {
        let cqe = (cqe_base + (*head as u64) * CQE_SIZE as u64) as *const u32;
        let w3 = unsafe { cqe.add(3).read_volatile() };
        let status_field = (w3 >> 16) as u16;
        let cqe_phase = (status_field & 0x1) != 0;
        if cqe_phase != *phase {
            return None;
        }
        let w0 = unsafe { cqe.add(0).read_volatile() };
        let cid = (w3 & 0xFFFF) as u16;
        let status = status_field >> 1;
        *head += 1;
        if *head >= entries {
            *head = 0;
            *phase = !*phase;
        }
        Some((w0, cid, status))
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn admin_cmd_raw(asq: u64, acq: u64, sq_doorbell: *mut u32, acq_head: u16, acq_phase: bool,
                     opcode: u8, nsid: u32, cdw10: u32, cdw11: u32, prp1: u64, timeout_ms: u32,
                     asq_tail: &mut u16)
        -> Result<(u32, u16, u16, bool), u16>
    {
        let cid = *asq_tail;
        let cdw0 = (opcode as u32) | ((cid as u32) << 16);

        unsafe {
            let sq_entry = asq + (*asq_tail as u64) * SQE_SIZE as u64;
            Self::poke_admin_sqe(sq_entry, cdw0, nsid, prp1, cdw10, cdw11);
            fence(Ordering::SeqCst);
            *asq_tail = (*asq_tail + 1) % ASQ_ENTRIES;
            crate::hal::mmio::write32(sq_doorbell as usize, *asq_tail as u32);

            let mut head = acq_head;
            let mut phase = acq_phase;
            let attempts = timeout_ms.saturating_mul(10).max(1000);
            for _ in 0..attempts {
                if let Some((w0, cq_cid, status)) =
                    Self::consume_cqe_at(acq, &mut head, &mut phase, ACQ_ENTRIES)
                {
                    if cq_cid != cid {
                        kdebug!(LogSubsys::Nvme,
                            "admin CQE CID mismatch: head cid={} expected={}", cq_cid, cid);
                    }
                    return Ok((w0, status, head, phase));
                }
                wait_tick();
            }
            kerror!(LogSubsys::Nvme,
                "admin CQ timeout op=0x{:x} cid={} head={} phase={}", opcode, cid, head, phase);
            Err(0xFFFF)
        }
    }

    fn admin_cmd(&mut self, opcode: u8, nsid: u32, cdw10: u32, cdw11: u32, prp1: u64) -> Result<u32, u16> {
        let doorbell = self.sq_db(0);
        match Self::admin_cmd_raw(self.asq_phys, self.acq_phys, doorbell,
                                  self.acq_head, self.acq_phase,
                                  opcode, nsid, cdw10, cdw11, prp1, self.timeout_ms,
                                  &mut self.asq_tail)
        {
            Ok((cdw0, status, new_head, new_phase)) => {
                self.acq_head = new_head;
                self.acq_phase = new_phase;
                self.ring_cq_db(0, self.acq_head);
                if status != 0 {
                    kerror!(LogSubsys::Nvme, "CMD err: op=0x{:x} st=0x{:04x}", opcode, status);
                    return Err(status);
                }
                Ok(cdw0)
            }
            Err(e) => {
                kerror!(LogSubsys::Nvme, "CMD timeout: op=0x{:x} nsid={} cdw10={} prp1=0x{:x}",
                    opcode, nsid, cdw10, prp1);
                if !self.recovering && self.recover_controller_after_timeout() {
                    kerror!(LogSubsys::Nvme, "Controller reset after admin timeout");
                }
                Err(e)
            }
        }
    }

    /// Reset the controller and reinitialise admin/I/O queues after a timeout
    /// (#1021).  Leaves the driver usable for subsequent commands when the
    /// controller answers the reset; otherwise returns false.
    fn recover_controller_after_timeout(&mut self) -> bool {
        if self.regs_virt == 0 || self.recovering {
            return false;
        }
        self.recovering = true;
        let ok = self.do_recover_controller();
        self.recovering = false;
        if ok {
            self.recovery_count = self.recovery_count.wrapping_add(1);
            kinfo!(LogSubsys::Nvme,
                "Controller recovered after timeout (count={})", self.recovery_count);
        } else {
            kerror!(LogSubsys::Nvme, "Controller recovery failed");
        }
        ok
    }

    fn do_recover_controller(&mut self) -> bool {
        // Disable controller and wait for RDY=0.
        let cc = self.mmio_read32(NVME_CC);
        self.mmio_write32(NVME_CC, cc & !CC_EN);
        fence(Ordering::SeqCst);
        if !self.wait_rdy(0) {
            return false;
        }
        // Zero queues and reset software head/tail/phase state.
        Self::zero_phys(self.asq_phys, ASQ_ENTRIES as u64 * SQE_SIZE as u64);
        Self::zero_phys(self.acq_phys, ACQ_ENTRIES as u64 * CQE_SIZE as u64);
        if self.iosq_phys != 0 {
            Self::zero_phys(self.iosq_phys, IOSQ_ENTRIES as u64 * SQE_SIZE as u64);
        }
        if self.iocq_phys != 0 {
            Self::zero_phys(self.iocq_phys, IOCQ_ENTRIES as u64 * CQE_SIZE as u64);
        }
        self.asq_tail = 0;
        self.acq_head = 0;
        self.acq_phase = true;
        self.iosq_tail = 0;
        self.iocq_head = 0;
        self.iocq_phase = true;

        // Re-program admin queue registers and enable.
        unsafe {
            crate::hal::mmio::write32((self.regs_virt + 0x24) as usize,
                ((ACQ_ENTRIES as u32 - 1) << 16) | (ASQ_ENTRIES as u32 - 1));
            crate::hal::mmio::write64((self.regs_virt + 0x28) as usize, self.asq_phys);
            crate::hal::mmio::write64((self.regs_virt + 0x30) as usize, self.acq_phys);
        }
        let cc_val = 1u32 | (6 << 16) | (4 << 20);
        self.mmio_write32(NVME_CC, cc_val);
        fence(Ordering::SeqCst);
        wait_tick();
        if !self.wait_rdy(CSTS_RDY) {
            return false;
        }
        // Recreate I/O queues if they were allocated (not during initial probe).
        if self.iosq_phys != 0 && self.iocq_phys != 0 {
            let cq_cdw10 = (self.io_cq_id as u32) | ((IOCQ_ENTRIES as u32 - 1) << 16);
            if self.admin_cmd(ADMIN_CREATE_IO_CQ, 0, cq_cdw10, 3, self.iocq_phys).is_err() {
                return false;
            }
            let sq_cdw10 = (self.io_sq_id as u32) | ((IOSQ_ENTRIES as u32 - 1) << 16);
            let sq_cdw11 = ((self.io_cq_id as u32) << 16) | 1;
            if self.admin_cmd(ADMIN_CREATE_IO_SQ, 0, sq_cdw10, sq_cdw11, self.iosq_phys).is_err() {
                return false;
            }
        }
        true
    }

    fn alloc_dma_buffer() -> Option<u64> {
        let phys = crate::memory::allocate_frame()?;
        Self::zero_phys(phys, PAGE_SIZE_4K);
        Some(phys)
    }

    fn validate_lbads(lbads: u8) -> Result<(), ()> {
        if (9..=12).contains(&lbads) { Ok(()) } else { Err(()) }
    }

    /// Invoke `f(block_lba, nblocks, byte_offset, byte_len)` for every device
    /// block range needed to satisfy a 512-byte-sector transfer.  Supports
    /// sub-block 512-byte accesses on 4Kn namespaces via read-modify-write in
    /// the caller, and groups full blocks up to one 4 KiB DMA buffer.
    fn for_each_xfer_chunk(lba512: u64, count: u8, lbads: u8,
        mut f: impl FnMut(u64, u16, usize, usize) -> Result<(), ()>,
    ) -> Result<(), ()> {
        if count == 0 || count > 8 || Self::validate_lbads(lbads).is_err() {
            return Err(());
        }
        let block_size = 1u64 << lbads;
        let total = (count as u64) * 512;
        let start_byte = lba512.checked_mul(512).ok_or(())?;
        let mut done = 0u64;
        while done < total {
            let abs_byte = start_byte.checked_add(done).ok_or(())?;
            let block = abs_byte / block_size;
            let off = (abs_byte % block_size) as usize;
            let remaining = total - done;
            let (nblocks, len) = if off == 0 && remaining >= block_size {
                let max_blocks = (PAGE_SIZE_4K / block_size) as u64;
                let full_blocks = remaining / block_size;
                let nb = full_blocks.min(max_blocks).max(1);
                (nb as u16, (nb * block_size) as usize)
            } else {
                let len = (block_size - off as u64).min(remaining);
                (1u16, len as usize)
            };
            f(block, nblocks, off, len)?;
            done += len as u64;
        }
        Ok(())
    }

    pub fn probe_all() -> [Option<NvmeDriver>; 1] {
        let info = match find_nvme_controller() {
            Some(i) => i,
            None => return [None,],
        };

        kinfo!(LogSubsys::Nvme, "Controller found: bar0=0x{:016X}", info.bar0_phys);
        nvme_enable(&info);
        let bar0_phys = info.bar0_phys;

        crate::arch::x64::paging::split_2mb_page(NVME_MMIO_VIRT).ok();
        let bar_size = 0x2000u64 + 131072u64;
        use x86_64::structures::paging::PageTableFlags;
        let mmio_flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::NO_CACHE;
        if !crate::arch::x64::paging::map_mmio_4k(NVME_MMIO_VIRT, bar0_phys, bar_size, mmio_flags) {
            kerror!(LogSubsys::Nvme, "Failed to map BAR");
            return [None,];
        }
        let bar = NVME_MMIO_VIRT;

        let cap = unsafe { crate::hal::mmio::read64(bar as usize) };
        let dstrd = ((cap >> 32) & 0xF) as u8;
        let to = ((cap >> 24) & 0xFF) as u32;
        let timeout_ms = core::cmp::max(to * 500, 2000);
        kinfo!(LogSubsys::Nvme, "CAP=0x{:016X} DSTRD={} TO={}", cap, dstrd, to);

        if (cap & (1 << 43)) == 0 {
            kwarn!(LogSubsys::Nvme, "NVM CSS not supported");
            return [None,];
        }

        // Reset
        kinfo!(LogSubsys::Nvme, "Resetting...");
        unsafe { crate::hal::mmio::write32((bar + 0x14) as usize, 0u32) };
        fence(Ordering::SeqCst);
        wait_tick();
        if !Self::wait_rdy_raw(bar, timeout_ms, 0) {
            kerror!(LogSubsys::Nvme, "Reset timeout");
            return [None,];
        }

        // Allocate admin queues + DMA buffer
        let (asq_phys, asq_sz) = Self::alloc_contig(ASQ_ENTRIES, SQE_SIZE);
        if asq_phys == 0 { return [None,]; }
        let (acq_phys, acq_sz) = Self::alloc_contig(ACQ_ENTRIES, CQE_SIZE);
        if acq_phys == 0 { Self::free_contig(asq_phys, asq_sz); return [None,]; }
        Self::zero_phys(asq_phys, asq_sz);
        Self::zero_phys(acq_phys, acq_sz);
        // DMA bounce buffer owned by this driver instance (#1022).  It is
        // allocated from the buddy allocator and released in Drop/error paths.
        let dma_phys = match Self::alloc_dma_buffer() {
            Some(p) => p,
            None => {
                kerror!(LogSubsys::Nvme, "Failed to allocate DMA buffer");
                Self::free_contig(asq_phys, asq_sz);
                Self::free_contig(acq_phys, acq_sz);
                return [None,];
            }
        };
        let dma_sz = PAGE_SIZE_4K;

        // Verify ACQ zeroed
        let test_ptr = acq_phys as *mut u32;
        let test_dw0 = unsafe { test_ptr.add(0).read_volatile() };
        let test_dw2 = unsafe { test_ptr.add(2).read_volatile() };
        let test_dw3 = unsafe { test_ptr.add(3).read_volatile() };
        kdebug!(LogSubsys::Nvme, "ACQ[0] after zero: {:08x} {:08x} {:08x} {:08x}", test_dw0, unsafe { test_ptr.add(1).read_volatile() }, test_dw2, test_dw3);

        // Program registers
        unsafe {
            crate::hal::mmio::write32((bar + 0x24) as usize,
                ((ACQ_ENTRIES as u32 - 1) << 16) | (ASQ_ENTRIES as u32 - 1));
            crate::hal::mmio::write64((bar + 0x28) as usize, asq_phys);
            crate::hal::mmio::write64((bar + 0x30) as usize, acq_phys);
        }
        fence(Ordering::SeqCst);
        wait_tick();

        // Enable controller
        // CC bits: [0]=EN, [3:2]=CSS=NVM, [5:4]=IOCQES, [7:6]=IOSQES, [19:16]=MPS
        // Admin SQ entry=64B, Admin CQ entry=16B (spec-mandated fixed sizes)
        // IOSQES=6 (log2(64)), IOCQES=4 (log2(16))
        let cc_val = 1u32 | (6 << 16) | (4 << 20);
        unsafe { crate::hal::mmio::write32((bar + 0x14) as usize, cc_val) };
        fence(Ordering::SeqCst);
        wait_tick();
        if !Self::wait_rdy_raw(bar, timeout_ms, CSTS_RDY) {
            kerror!(LogSubsys::Nvme, "Enable timeout");
            Self::free_contig(asq_phys, asq_sz);
            Self::free_contig(acq_phys, acq_sz);
            crate::memory::free_frame(dma_phys);
            return [None,];
        }
        let cc_after = unsafe { crate::hal::mmio::read32((bar + 0x14) as usize) };
        kinfo!(LogSubsys::Nvme, "CC after enable: 0x{:08x} (expected 0x{:08x})", cc_after, cc_val);
        kinfo!(LogSubsys::Nvme, "Enabled ASQ=0x{:x} ACQ=0x{:x} DMA=0x{:x}", asq_phys, acq_phys, dma_phys);

        let mut drv = NvmeDriver {
            regs_virt: bar, dstrd, timeout_ms,
            // The admin CQ is zeroed by the host; the controller sets the phase
            // bit of its first completion to 1, so the expected initial phase is
            // `true` (same as the I/O CQ).
            asq_phys, acq_phys, asq_tail: 0, acq_head: 0, acq_phase: true,
            iosq_phys: 0, iocq_phys: 0,
            iosq_tail: 0, iocq_head: 0, iocq_phase: true,
            io_sq_id: 1, io_cq_id: 1,
            dma_buf_phys: dma_phys,
            nsid: 0, ns_sectors: 0, lbads: 9, base_lba: 0,
            bus: info.bus, dev: info.device, func: info.func,
            msi_vector: None,
            recovering: false, recovery_count: 0,
        };

        // Identify Controller
        kinfo!(LogSubsys::Nvme, "Identify controller...");
        Self::zero_phys(dma_phys, 4096);
        if drv.admin_cmd(ADMIN_IDENTIFY, 0, 1, 0, dma_phys).is_err() { // CNS=1: Identify Controller
            kerror!(LogSubsys::Nvme, "Identify controller failed");
            return [None,];
        }
        // Dump ASQ after SQE write
        let asq8 = drv.asq_phys as *const u8;
        kdebug!(LogSubsys::Nvme, "ASQ[0..64]: {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X}", unsafe { asq8.add(0).read_volatile() }, unsafe { asq8.add(1).read_volatile() },
            unsafe { asq8.add(2).read_volatile() }, unsafe { asq8.add(3).read_volatile() },
            unsafe { asq8.add(4).read_volatile() }, unsafe { asq8.add(5).read_volatile() },
            unsafe { asq8.add(6).read_volatile() }, unsafe { asq8.add(7).read_volatile() },
            unsafe { asq8.add(8).read_volatile() }, unsafe { asq8.add(9).read_volatile() },
            unsafe { asq8.add(10).read_volatile() }, unsafe { asq8.add(11).read_volatile() },
            unsafe { asq8.add(12).read_volatile() }, unsafe { asq8.add(13).read_volatile() },
            unsafe { asq8.add(14).read_volatile() }, unsafe { asq8.add(15).read_volatile() },
            unsafe { asq8.add(16).read_volatile() }, unsafe { asq8.add(17).read_volatile() },
            unsafe { asq8.add(18).read_volatile() }, unsafe { asq8.add(19).read_volatile() },
            unsafe { asq8.add(20).read_volatile() }, unsafe { asq8.add(21).read_volatile() },
            unsafe { asq8.add(22).read_volatile() }, unsafe { asq8.add(23).read_volatile() },
            unsafe { asq8.add(24).read_volatile() }, unsafe { asq8.add(25).read_volatile() },
            unsafe { asq8.add(26).read_volatile() }, unsafe { asq8.add(27).read_volatile() },
            unsafe { asq8.add(28).read_volatile() }, unsafe { asq8.add(29).read_volatile() },
            unsafe { asq8.add(30).read_volatile() }, unsafe { asq8.add(31).read_volatile() },
            unsafe { asq8.add(32).read_volatile() }, unsafe { asq8.add(33).read_volatile() },
            unsafe { asq8.add(34).read_volatile() }, unsafe { asq8.add(35).read_volatile() },
            unsafe { asq8.add(36).read_volatile() }, unsafe { asq8.add(37).read_volatile() },
            unsafe { asq8.add(38).read_volatile() }, unsafe { asq8.add(39).read_volatile() },
            unsafe { asq8.add(40).read_volatile() }, unsafe { asq8.add(41).read_volatile() },
            unsafe { asq8.add(42).read_volatile() }, unsafe { asq8.add(43).read_volatile() },
            unsafe { asq8.add(44).read_volatile() }, unsafe { asq8.add(45).read_volatile() },
            unsafe { asq8.add(46).read_volatile() }, unsafe { asq8.add(47).read_volatile() },
            unsafe { asq8.add(48).read_volatile() }, unsafe { asq8.add(49).read_volatile() },
            unsafe { asq8.add(50).read_volatile() }, unsafe { asq8.add(51).read_volatile() },
            unsafe { asq8.add(52).read_volatile() }, unsafe { asq8.add(53).read_volatile() },
            unsafe { asq8.add(54).read_volatile() }, unsafe { asq8.add(55).read_volatile() },
            unsafe { asq8.add(56).read_volatile() }, unsafe { asq8.add(57).read_volatile() },
            unsafe { asq8.add(58).read_volatile() }, unsafe { asq8.add(59).read_volatile() },
            unsafe { asq8.add(60).read_volatile() }, unsafe { asq8.add(61).read_volatile() },
            unsafe { asq8.add(62).read_volatile() }, unsafe { asq8.add(63).read_volatile() });

        let ctrl = unsafe { &*(dma_phys as *const IdentifyCtrl) };
        let nn = ctrl.nn();
        let sn = core::str::from_utf8(&ctrl.serial()[..20]).unwrap_or("?");
        let mn = core::str::from_utf8(&ctrl.model()[..40]).unwrap_or("?");
        // Dump DMA[0-64] header + DMA[384-400] around NN field
        let dma8 = dma_phys as *const u8;
        kinfo!(LogSubsys::Nvme, "{} {} (ns={})", sn.trim_end(), mn.trim_end(), nn);
        kdebug!(LogSubsys::Nvme, "DMA[0..64]: {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X}", unsafe { dma8.add(0).read_volatile() }, unsafe { dma8.add(1).read_volatile() },
            unsafe { dma8.add(2).read_volatile() }, unsafe { dma8.add(3).read_volatile() },
            unsafe { dma8.add(4).read_volatile() }, unsafe { dma8.add(5).read_volatile() },
            unsafe { dma8.add(6).read_volatile() }, unsafe { dma8.add(7).read_volatile() },
            unsafe { dma8.add(8).read_volatile() }, unsafe { dma8.add(9).read_volatile() },
            unsafe { dma8.add(10).read_volatile() }, unsafe { dma8.add(11).read_volatile() },
            unsafe { dma8.add(12).read_volatile() }, unsafe { dma8.add(13).read_volatile() },
            unsafe { dma8.add(14).read_volatile() }, unsafe { dma8.add(15).read_volatile() },
            unsafe { dma8.add(16).read_volatile() }, unsafe { dma8.add(17).read_volatile() },
            unsafe { dma8.add(18).read_volatile() }, unsafe { dma8.add(19).read_volatile() },
            unsafe { dma8.add(20).read_volatile() }, unsafe { dma8.add(21).read_volatile() },
            unsafe { dma8.add(22).read_volatile() }, unsafe { dma8.add(23).read_volatile() },
            unsafe { dma8.add(24).read_volatile() }, unsafe { dma8.add(25).read_volatile() },
            unsafe { dma8.add(26).read_volatile() }, unsafe { dma8.add(27).read_volatile() },
            unsafe { dma8.add(28).read_volatile() }, unsafe { dma8.add(29).read_volatile() },
            unsafe { dma8.add(30).read_volatile() }, unsafe { dma8.add(31).read_volatile() },
            unsafe { dma8.add(32).read_volatile() }, unsafe { dma8.add(33).read_volatile() },
            unsafe { dma8.add(34).read_volatile() }, unsafe { dma8.add(35).read_volatile() },
            unsafe { dma8.add(36).read_volatile() }, unsafe { dma8.add(37).read_volatile() },
            unsafe { dma8.add(38).read_volatile() }, unsafe { dma8.add(39).read_volatile() },
            unsafe { dma8.add(40).read_volatile() }, unsafe { dma8.add(41).read_volatile() },
            unsafe { dma8.add(42).read_volatile() }, unsafe { dma8.add(43).read_volatile() },
            unsafe { dma8.add(44).read_volatile() }, unsafe { dma8.add(45).read_volatile() },
            unsafe { dma8.add(46).read_volatile() }, unsafe { dma8.add(47).read_volatile() },
            unsafe { dma8.add(48).read_volatile() }, unsafe { dma8.add(49).read_volatile() },
            unsafe { dma8.add(50).read_volatile() }, unsafe { dma8.add(51).read_volatile() },
            unsafe { dma8.add(52).read_volatile() }, unsafe { dma8.add(53).read_volatile() },
            unsafe { dma8.add(54).read_volatile() }, unsafe { dma8.add(55).read_volatile() },
            unsafe { dma8.add(56).read_volatile() }, unsafe { dma8.add(57).read_volatile() },
            unsafe { dma8.add(58).read_volatile() }, unsafe { dma8.add(59).read_volatile() },
            unsafe { dma8.add(60).read_volatile() }, unsafe { dma8.add(61).read_volatile() },
            unsafe { dma8.add(62).read_volatile() }, unsafe { dma8.add(63).read_volatile() });
        // Dump DMA[380-400] around NN field
        kdebug!(LogSubsys::Nvme, "DMA[380-399]: {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X}", unsafe { dma8.add(380).read_volatile() }, unsafe { dma8.add(381).read_volatile() },
            unsafe { dma8.add(382).read_volatile() }, unsafe { dma8.add(383).read_volatile() },
            unsafe { dma8.add(384).read_volatile() }, unsafe { dma8.add(385).read_volatile() },
            unsafe { dma8.add(386).read_volatile() }, unsafe { dma8.add(387).read_volatile() },
            unsafe { dma8.add(388).read_volatile() }, unsafe { dma8.add(389).read_volatile() },
            unsafe { dma8.add(390).read_volatile() }, unsafe { dma8.add(391).read_volatile() },
            unsafe { dma8.add(392).read_volatile() }, unsafe { dma8.add(393).read_volatile() },
            unsafe { dma8.add(394).read_volatile() }, unsafe { dma8.add(395).read_volatile() },
            unsafe { dma8.add(396).read_volatile() }, unsafe { dma8.add(397).read_volatile() },
            unsafe { dma8.add(398).read_volatile() }, unsafe { dma8.add(399).read_volatile() });
        // Try CNS=2: Active Namespace ID List
        Self::zero_phys(dma_phys, 4096);
        kinfo!(LogSubsys::Nvme, "Identify active NSID list (CNS=2)...");
        if drv.admin_cmd(ADMIN_IDENTIFY, 0, 2, 0, dma_phys).is_ok() {
            let nsid0 = unsafe { (dma_phys as *const u32).read_volatile() };
            kinfo!(LogSubsys::Nvme, "Active NSID[0]={}", nsid0);
        } else {
            kerror!(LogSubsys::Nvme, "CNS=2 failed");
        }
        // Dump DMA[64-128] around FR and RAB
        kdebug!(LogSubsys::Nvme, "DMA[64-95]: {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X}", unsafe { dma8.add(64).read_volatile() }, unsafe { dma8.add(65).read_volatile() },
            unsafe { dma8.add(66).read_volatile() }, unsafe { dma8.add(67).read_volatile() },
            unsafe { dma8.add(68).read_volatile() }, unsafe { dma8.add(69).read_volatile() },
            unsafe { dma8.add(70).read_volatile() }, unsafe { dma8.add(71).read_volatile() },
            unsafe { dma8.add(72).read_volatile() }, unsafe { dma8.add(73).read_volatile() },
            unsafe { dma8.add(74).read_volatile() }, unsafe { dma8.add(75).read_volatile() },
            unsafe { dma8.add(76).read_volatile() }, unsafe { dma8.add(77).read_volatile() },
            unsafe { dma8.add(78).read_volatile() }, unsafe { dma8.add(79).read_volatile() },
            unsafe { dma8.add(80).read_volatile() }, unsafe { dma8.add(81).read_volatile() },
            unsafe { dma8.add(82).read_volatile() }, unsafe { dma8.add(83).read_volatile() },
            unsafe { dma8.add(84).read_volatile() }, unsafe { dma8.add(85).read_volatile() },
            unsafe { dma8.add(86).read_volatile() }, unsafe { dma8.add(87).read_volatile() },
            unsafe { dma8.add(88).read_volatile() }, unsafe { dma8.add(89).read_volatile() },
            unsafe { dma8.add(90).read_volatile() }, unsafe { dma8.add(91).read_volatile() },
            unsafe { dma8.add(92).read_volatile() }, unsafe { dma8.add(93).read_volatile() },
            unsafe { dma8.add(94).read_volatile() }, unsafe { dma8.add(95).read_volatile() });
        // Dump DMA[200-264] around OACS and other fields
        kdebug!(LogSubsys::Nvme, "DMA[200-231]: {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X} {:02X}{:02X}{:02X}{:02X}", unsafe { dma8.add(200).read_volatile() }, unsafe { dma8.add(201).read_volatile() },
            unsafe { dma8.add(202).read_volatile() }, unsafe { dma8.add(203).read_volatile() },
            unsafe { dma8.add(204).read_volatile() }, unsafe { dma8.add(205).read_volatile() },
            unsafe { dma8.add(206).read_volatile() }, unsafe { dma8.add(207).read_volatile() },
            unsafe { dma8.add(208).read_volatile() }, unsafe { dma8.add(209).read_volatile() },
            unsafe { dma8.add(210).read_volatile() }, unsafe { dma8.add(211).read_volatile() },
            unsafe { dma8.add(212).read_volatile() }, unsafe { dma8.add(213).read_volatile() },
            unsafe { dma8.add(214).read_volatile() }, unsafe { dma8.add(215).read_volatile() },
            unsafe { dma8.add(216).read_volatile() }, unsafe { dma8.add(217).read_volatile() },
            unsafe { dma8.add(218).read_volatile() }, unsafe { dma8.add(219).read_volatile() },
            unsafe { dma8.add(220).read_volatile() }, unsafe { dma8.add(221).read_volatile() },
            unsafe { dma8.add(222).read_volatile() }, unsafe { dma8.add(223).read_volatile() },
            unsafe { dma8.add(224).read_volatile() }, unsafe { dma8.add(225).read_volatile() },
            unsafe { dma8.add(226).read_volatile() }, unsafe { dma8.add(227).read_volatile() },
            unsafe { dma8.add(228).read_volatile() }, unsafe { dma8.add(229).read_volatile() },
            unsafe { dma8.add(230).read_volatile() }, unsafe { dma8.add(231).read_volatile() });

        let ns_to_try = if nn > 0 { nn } else { 1 };

        // Identify Namespace
        Self::zero_phys(dma_phys, 4096);
        kerror!(LogSubsys::Nvme, "Identify ns {}...", ns_to_try);
        if drv.admin_cmd(ADMIN_IDENTIFY, ns_to_try, 0, 0, dma_phys).is_err() {
            // Dump ASQ[2] after failure
            let sq_dbg = drv.asq_phys as *mut u32;
            kdebug!(LogSubsys::Nvme, "ASQ[2]: {:08x} {:08x} {:08x} {:08x} | {:08x} {:08x} {:08x} {:08x} | {:08x} {:08x} {:08x} {:08x} | {:08x} {:08x} {:08x} {:08x}", unsafe { sq_dbg.add(32).read_volatile() }, unsafe { sq_dbg.add(33).read_volatile() },
                unsafe { sq_dbg.add(32+2).read_volatile() }, unsafe { sq_dbg.add(32+3).read_volatile() },
                unsafe { sq_dbg.add(32+4).read_volatile() }, unsafe { sq_dbg.add(32+5).read_volatile() },
                unsafe { sq_dbg.add(32+6).read_volatile() }, unsafe { sq_dbg.add(32+7).read_volatile() },
                unsafe { sq_dbg.add(32+8).read_volatile() }, unsafe { sq_dbg.add(32+9).read_volatile() },
                unsafe { sq_dbg.add(32+10).read_volatile() }, unsafe { sq_dbg.add(32+11).read_volatile() },
                unsafe { sq_dbg.add(32+12).read_volatile() }, unsafe { sq_dbg.add(32+13).read_volatile() },
                unsafe { sq_dbg.add(32+14).read_volatile() }, unsafe { sq_dbg.add(32+15).read_volatile() });
            kerror!(LogSubsys::Nvme, "Identify ns {} failed", ns_to_try);
            return [None,];
        }
        let ns = unsafe { &*(dma_phys as *const IdentifyNs) };
        let nsze = ns.nsze();
        let flbas = ns.flbas();
        let lbads = ns.lbads();
        if Self::validate_lbads(lbads).is_err() {
            kerror!(LogSubsys::Nvme,
                "Namespace {} has unsupported LBA format FLBAS={} LBADS={} (supported 9..=12)",
                ns_to_try, flbas, lbads);
            return [None,];
        }
        let block_size = 1u64 << lbads;
        let sectors_per_block = block_size / 512;
        let ns_sectors = match nsze.checked_mul(sectors_per_block) {
            Some(v) => v,
            None => {
                kerror!(LogSubsys::Nvme, "Namespace {} capacity overflow", ns_to_try);
                return [None,];
            }
        };
        kinfo!(LogSubsys::Nvme,
            "NS {}: nsze={} blocks x {}B (flbas={} lbads={}) => {} 512B sectors",
            ns_to_try, nsze, block_size, flbas, lbads, ns_sectors);
        for i in 0..4 {
            let off = 128 + i * 4;
            kdebug!(LogSubsys::Nvme, "LBAF[{}]: {:02X} {:02X} {:02X} {:02X}", i,
                ns.data[off], ns.data[off+1], ns.data[off+2], ns.data[off+3]);
        }

        // Create I/O Completion Queue
        let io_cq_id = 1;
        let (iocq_phys, iocq_sz) = Self::alloc_contig(IOCQ_ENTRIES, CQE_SIZE);
        if iocq_phys == 0 { return [None,]; }
        Self::zero_phys(iocq_phys, iocq_sz);
        let cq_cdw10 = (io_cq_id as u32) | ((IOCQ_ENTRIES as u32 - 1) << 16);
        let cq_cdw11 = 3u32;
        kinfo!(LogSubsys::Nvme, "Create IOCQ {}...", io_cq_id);
        if drv.admin_cmd(ADMIN_CREATE_IO_CQ, 0, cq_cdw10, cq_cdw11, iocq_phys).is_err() {
            kerror!(LogSubsys::Nvme, "Create IOCQ failed");
            Self::free_contig(iocq_phys, iocq_sz);
            return [None,];
        }

        // Create I/O Submission Queue
        let io_sq_id = 1;
        let (iosq_phys, iosq_sz) = Self::alloc_contig(IOSQ_ENTRIES, SQE_SIZE);
        if iosq_phys == 0 {
            drv.admin_cmd(ADMIN_DELETE_IO_CQ, 0, io_cq_id as u32, 0, 0).ok();
            Self::free_contig(iocq_phys, iocq_sz);
            return [None,];
        }
        Self::zero_phys(iosq_phys, iosq_sz);
        let sq_cdw10 = (io_sq_id as u32) | ((IOSQ_ENTRIES as u32 - 1) << 16);
        let sq_cdw11 = (io_cq_id as u32) << 16 | 1; // PC=1, CQID=1
        kinfo!(LogSubsys::Nvme, "Create IOSQ {}...", io_sq_id);
        if drv.admin_cmd(ADMIN_CREATE_IO_SQ, 0, sq_cdw10, sq_cdw11, iosq_phys).is_err() {
            kerror!(LogSubsys::Nvme, "Create IOSQ failed");
            drv.admin_cmd(ADMIN_DELETE_IO_CQ, 0, io_cq_id as u32, 0, 0).ok();
            Self::free_contig(iocq_phys, iocq_sz);
            Self::free_contig(iosq_phys, iosq_sz);
            return [None,];
        }
        drv.iocq_phys = iocq_phys;
        drv.io_cq_id = io_cq_id;
        drv.iosq_phys = iosq_phys;
        drv.io_sq_id = io_sq_id;
        drv.nsid = ns_to_try;
        drv.ns_sectors = ns_sectors;
        drv.lbads = lbads;

        kinfo!(LogSubsys::Nvme, "Ready: {} 512B sectors x {}B blocks, QID {}→{}",
            ns_sectors, block_size, io_sq_id, io_cq_id);

        // Prefer MSI-X (QEMU's NVMe exposes cap 0x11 but not baseline MSI cap
        // 0x05); fall back to MSI for devices that only implement it.
        let vector = match crate::interrupts::msi::configure_msix_entries(
            drv.bus, drv.dev, drv.func, 1, nvme_irq_handler,
        ) {
            Ok(vecs) => vecs.into_iter().next(),
            Err(e) => {
                kdebug!(LogSubsys::Nvme, "MSI-X unavailable ({}); trying MSI", e);
                crate::interrupts::msi::msi_request(drv.bus, drv.dev, drv.func, nvme_irq_handler)
                    .ok()
            }
        };
        if let Some(vec) = vector {
            drv.msi_vector = Some(vec);
            kinfo!(LogSubsys::Nvme, "Interrupt vector {} configured", vec);
        } else {
            kerror!(LogSubsys::Nvme, "Warning: Failed to configure MSI/MSI-X");
        }

        [Some(drv)]
    }

    fn wait_rdy_raw(bar: u64, timeout_ms: u32, target: u32) -> bool {
        for _ in 0..timeout_ms * 10 {
            if (unsafe { crate::hal::mmio::read32((bar + 0x1C) as usize) } & CSTS_RDY) == target {
                return true;
            }
            wait_tick();
        }
        false
    }

    fn sector_size(&self) -> u64 { 1u64 << self.lbads }

    fn checked_transfer_lba(&self, lba: u64, count: u8, buf_len: usize) -> Result<u64, ()> {
        if count == 0 || count > 8 || Self::validate_lbads(self.lbads).is_err() {
            return Err(());
        }
        let need = (count as usize).checked_mul(512).ok_or(())?;
        if buf_len < need {
            return Err(());
        }
        let abs_lba = self.base_lba.checked_add(lba).ok_or(())?;
        let end = abs_lba.checked_add(count as u64).ok_or(())?;
        if end > self.ns_sectors {
            return Err(());
        }
        Ok(abs_lba)
    }

    pub fn read_sectors(&mut self, lba: u64, count: u8, buf: &mut [u8]) -> Result<(), ()> {
        let abs_lba = self.checked_transfer_lba(lba, count, buf.len())?;
        let lbads = self.lbads;
        let dma = self.dma_buf_phys;
        let mut done = 0usize;
        Self::for_each_xfer_chunk(abs_lba, count, lbads, |block, nblocks, off, len| {
            self.io_cmd(IO_READ, block, nblocks, dma).map_err(|_| ())?;
            let src = (dma as *const u8).wrapping_add(off);
            unsafe {
                core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr().add(done), len);
            }
            done += len;
            Ok(())
        })
    }

    pub fn write_sectors(&mut self, lba: u64, count: u8, buf: &[u8]) -> Result<(), ()> {
        let abs_lba = self.checked_transfer_lba(lba, count, buf.len())?;
        let lbads = self.lbads;
        let block_size = 1u64 << lbads;
        let dma = self.dma_buf_phys;
        let mut done = 0usize;
        Self::for_each_xfer_chunk(abs_lba, count, lbads, |block, nblocks, off, len| {
            let full = off == 0 && (len as u64) == (nblocks as u64) * block_size;
            if full {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        buf.as_ptr().add(done), dma as *mut u8, len);
                }
                self.io_cmd(IO_WRITE, block, nblocks, dma).map_err(|_| ())?;
            } else {
                // Partial device block (512-byte RMW on 4Kn): read, merge, write.
                self.io_cmd(IO_READ, block, 1, dma).map_err(|_| ())?;
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        buf.as_ptr().add(done), (dma as *mut u8).wrapping_add(off), len);
                }
                self.io_cmd(IO_WRITE, block, 1, dma).map_err(|_| ())?;
            }
            done += len;
            Ok(())
        })
    }

    /// NVMe Flush (opcode 0x00) for the namespace (#975).
    pub fn flush(&mut self) -> Result<(), ()> {
        self.io_cmd(0x00, 0, 0, 0).map_err(|_| ())
    }

    pub fn set_base_lba(&mut self, lba: u64) { self.base_lba = lba; }
    pub fn base_lba(&self) -> u64 { self.base_lba }

    pub fn read_sector(&mut self, lba: u32) -> Result<[u8; 512], ()> {
        let mut buf = [0u8; 512];
        self.read_sectors(lba as u64, 1, &mut buf)?;
        Ok(buf)
    }

    pub fn write_sector(&mut self, lba: u32, data: &[u8; 512]) -> Result<(), ()> {
        self.write_sectors(lba as u64, 1, data)
    }

    pub fn num_sectors(&self) -> Option<u64> { Some(self.ns_sectors) }

    /// Stable identity for the system-disk guard (#1118).
    pub fn stable_id(&self) -> u64 {
        0x4E56_4D45_0000_0000 | (self.nsid as u64)
    }

    fn io_cmd(&mut self, opcode: u8, slba: u64, nlb: u16, prp1: u64) -> Result<(), u16> {
        let idx = self.iosq_tail;
        let cdw0 = (opcode as u32) | ((idx as u32) << 16);
        let sqe_addr = self.iosq_phys + (idx as u64) * SQE_SIZE as u64;
        unsafe {
            Self::poke_io_sqe(sqe_addr, cdw0, self.nsid, prp1, slba, nlb);
        }
        self.iosq_tail = (self.iosq_tail + 1) % IOSQ_ENTRIES;
        self.ring_sq_db(self.io_sq_id, self.iosq_tail);

        let mut head = self.iocq_head;
        let mut phase = self.iocq_phase;
        let attempts = self.timeout_ms.saturating_mul(10).max(1000);
        for _ in 0..attempts {
            if let Some((_w0, cid, status)) =
                Self::consume_cqe_at(self.iocq_phys, &mut head, &mut phase, IOCQ_ENTRIES)
            {
                self.iocq_head = head;
                self.iocq_phase = phase;
                self.ring_cq_db(self.io_cq_id, self.iocq_head);
                if cid != idx {
                    kdebug!(LogSubsys::Nvme,
                        "IOCQ CID mismatch: head cid={} expected={} (consumed by phase)",
                        cid, idx);
                }
                if status != 0 { return Err(status); }
                return Ok(());
            }
            wait_tick();
        }
        kerror!(LogSubsys::Nvme, "IOCQ timeout op={} head={} idx={} phase={}",
            opcode, self.iocq_head, idx, self.iocq_phase);
        if !self.recovering {
            let ok = self.recover_controller_after_timeout();
            kerror!(LogSubsys::Nvme, "IOCQ timeout recovery {}", if ok { "OK" } else { "FAILED" });
        }
        Err(0xFFFF)
    }
}

impl Drop for NvmeDriver {
    fn drop(&mut self) {
        if self.regs_virt != 0 {
            // Try to delete I/O queues
            if self.iosq_phys != 0 && self.io_sq_id != 0 {
                self.admin_cmd(ADMIN_DELETE_IO_SQ, 0, self.io_sq_id as u32, 0, 0).ok();
            }
            if self.iocq_phys != 0 && self.io_cq_id != 0 {
                self.admin_cmd(ADMIN_DELETE_IO_CQ, 0, self.io_cq_id as u32, 0, 0).ok();
            }
            // Disable controller
            let cc = self.mmio_read32(NVME_CC);
            self.mmio_write32(NVME_CC, cc & !CC_EN);
            self.wait_rdy(0);
        }

        // Free resources (only what this instance allocated).
        if self.asq_phys != 0 { Self::free_contig(self.asq_phys, ASQ_ENTRIES as u64 * SQE_SIZE as u64); }
        if self.acq_phys != 0 { Self::free_contig(self.acq_phys, ACQ_ENTRIES as u64 * CQE_SIZE as u64); }
        if self.iosq_phys != 0 { Self::free_contig(self.iosq_phys, IOSQ_ENTRIES as u64 * SQE_SIZE as u64); }
        if self.iocq_phys != 0 { Self::free_contig(self.iocq_phys, IOCQ_ENTRIES as u64 * CQE_SIZE as u64); }
        if self.dma_buf_phys != 0 {
            crate::memory::free_frame(self.dma_buf_phys);
        }

        if let Some(vec) = self.msi_vector {
            crate::interrupts::msi::msi_release(self.bus, self.dev, self.func, vec);
        }
    }
}

/// Wait for one completion poll. `hlt` never wakes when interrupts are masked
/// (some kernel tests run with IF=0); fall back to a busy spin instead of
/// hanging the lookup forever (#1102).
fn wait_tick() {
    if crate::hal::interrupts_enabled() {
        crate::hal::hlt_once();
    } else {
        core::hint::spin_loop();
    }
}

fn nvme_irq_handler(vector: u8) {
    // Basic MSI handler for NVMe.
    // Right now the driver polls synchronously, so we just acknowledge the interrupt.
    kinfo!(LogSubsys::Nvme, "MSI interrupt fired on vector {}", vector);
}

pub fn register_tests() {
    use crate::{test_case, test_eq, test_ne, test_true};
    use alloc::vec::Vec;

    fn sample_ns(flbas_idx: u8, lbads: u8) -> IdentifyNs {
        let mut ns = IdentifyNs { data: [0u8; 4096] };
        ns.data[26] = flbas_idx & 0x0F;
        ns.data[27] = 0xFF; // MC byte must not be interpreted as FLBAS
        let off = 128 + (flbas_idx as usize) * 4;
        ns.data[off + 2] = lbads;
        ns
    }

    test_case!("nvme_identify_flbas_reads_byte_26", {
        let ns = sample_ns(1, 12);
        test_eq!(ns.flbas(), 1);
        test_eq!(ns.lbads(), 12);
        let ns0 = sample_ns(0, 9);
        test_eq!(ns0.flbas(), 0);
        test_eq!(ns0.lbads(), 9);
        // Upper bits of byte 26 are reserved; only FLBAS[3:0] select the format.
        let mut ns_hi = sample_ns(2, 10);
        ns_hi.data[26] |= 0xE0;
        test_eq!(ns_hi.flbas(), 2);
        test_eq!(ns_hi.lbads(), 10);
    });

    test_case!("nvme_lbads_validation_512_to_4k", {
        test_true!(NvmeDriver::validate_lbads(9).is_ok());
        test_true!(NvmeDriver::validate_lbads(10).is_ok());
        test_true!(NvmeDriver::validate_lbads(11).is_ok());
        test_true!(NvmeDriver::validate_lbads(12).is_ok());
        test_true!(NvmeDriver::validate_lbads(0).is_err());
        test_true!(NvmeDriver::validate_lbads(8).is_err());
        test_true!(NvmeDriver::validate_lbads(13).is_err());
    });

    test_case!("nvme_512_lba_translation_512_and_4kn", {
        let mut chunks: Vec<(u64, u16, usize, usize)> = Vec::new();
        NvmeDriver::for_each_xfer_chunk(0, 8, 9, |b, n, o, l| {
            chunks.push((b, n, o, l)); Ok(())
        }).unwrap();
        test_eq!(chunks.len(), 1);
        test_eq!(chunks[0], (0, 8, 0, 4096));

        chunks.clear();
        NvmeDriver::for_each_xfer_chunk(0, 8, 12, |b, n, o, l| {
            chunks.push((b, n, o, l)); Ok(())
        }).unwrap();
        test_eq!(chunks.len(), 1);
        test_eq!(chunks[0], (0, 1, 0, 4096));

        // Sector 7 spans the end of 4K block 0 and start of block 1.
        chunks.clear();
        NvmeDriver::for_each_xfer_chunk(7, 2, 12, |b, n, o, l| {
            chunks.push((b, n, o, l)); Ok(())
        }).unwrap();
        test_eq!(chunks.len(), 2);
        test_eq!(chunks[0], (0, 1, 3584, 512));
        test_eq!(chunks[1], (1, 1, 0, 512));

        // Unaligned single 512-byte sector inside a 4Kn block: byte offset 512 in block 0.
        chunks.clear();
        NvmeDriver::for_each_xfer_chunk(1, 1, 12, |b, n, o, l| {
            chunks.push((b, n, o, l)); Ok(())
        }).unwrap();
        test_eq!(chunks.len(), 1);
        test_eq!(chunks[0], (0, 1, 512, 512));

        // Sector 8 is block 1 byte 0.
        chunks.clear();
        NvmeDriver::for_each_xfer_chunk(8, 8, 12, |b, n, o, l| {
            chunks.push((b, n, o, l)); Ok(())
        }).unwrap();
        test_eq!(chunks.len(), 1);
        test_eq!(chunks[0], (1, 1, 0, 4096));

        test_true!(NvmeDriver::for_each_xfer_chunk(0, 0, 9, |_,_,_,_| Ok(())).is_err());
        test_true!(NvmeDriver::for_each_xfer_chunk(0, 9, 9, |_,_,_,_| Ok(())).is_err());
        test_true!(NvmeDriver::for_each_xfer_chunk(0, 1, 8, |_,_,_,_| Ok(())).is_err());
    });

    test_case!("nvme_cqe_consumed_by_phase_not_cid", {
        // Simulate an abandoned CQE (old CID) at head and a newer command's
        // completion: head must advance by phase without matching CID (#1021).
        let mut cq = [0u32; 32 * 4];
        let base = cq.as_mut_ptr() as u64;
        let mut head: u16 = 0;
        let mut phase = true;
        let set = |cq: &mut [u32; 128], idx: usize, cid: u16, ph: bool, status: u16, cdw0: u32| {
            cq[idx * 4] = cdw0;
            cq[idx * 4 + 3] = (cid as u32) | ((ph as u32) << 16) | ((status as u32) << 17);
        };
        set(&mut cq, 0, 7, true, 0, 0x1111);
        let r = NvmeDriver::consume_cqe_at(base, &mut head, &mut phase, 32);
        test_eq!(r, Some((0x1111, 7, 0)));
        test_eq!(head, 1);
        test_true!(phase);

        // Empty next slot (stranger phase) is not consumed.
        test_eq!(NvmeDriver::consume_cqe_at(base, &mut head, &mut phase, 32), None);
        test_eq!(head, 1);

        // Wrap flips phase at index 31 -> 0.
        head = 31;
        set(&mut cq, 31, 9, true, 2, 0x2222);
        let r = NvmeDriver::consume_cqe_at(base, &mut head, &mut phase, 32);
        test_eq!(r, Some((0x2222, 9, 2)));
        test_eq!(head, 0);
        test_true!(!phase);
        set(&mut cq, 0, 10, false, 0, 0x3333);
        let r = NvmeDriver::consume_cqe_at(base, &mut head, &mut phase, 32);
        test_eq!(r, Some((0x3333, 10, 0)));
        test_eq!(head, 1);
    });

    test_case!("nvme_dma_buffer_owned_and_instance_drop", {
        let p1 = NvmeDriver::alloc_dma_buffer().expect("dma1");
        let p2 = NvmeDriver::alloc_dma_buffer().expect("dma2");
        test_ne!(p1, 0);
        test_ne!(p2, 0);
        test_ne!(p1, p2);
        test_true!(!crate::memory::buddy::is_free_frame(p1));
        test_true!(!crate::memory::buddy::is_free_frame(p2));
        // Drop only releases the buffer owned by that driver instance.
        let drv1 = NvmeDriver {
            regs_virt: 0, dstrd: 0, timeout_ms: 1,
            asq_phys: 0, acq_phys: 0, asq_tail: 0, acq_head: 0, acq_phase: true,
            iosq_phys: 0, iocq_phys: 0, iosq_tail: 0, iocq_head: 0, iocq_phase: true,
            io_sq_id: 0, io_cq_id: 0, dma_buf_phys: p1,
            nsid: 0, ns_sectors: 0, lbads: 9, base_lba: 0,
            bus: 0, dev: 0, func: 0, msi_vector: None,
            recovering: false, recovery_count: 0,
        };
        drop(drv1);
        test_true!(crate::memory::buddy::is_free_frame(p1));
        test_true!(!crate::memory::buddy::is_free_frame(p2));
        crate::memory::free_frame(p2);
        test_true!(crate::memory::buddy::is_free_frame(p2));
    });
}
