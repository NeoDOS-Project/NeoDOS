// src/drivers/virtio_blk.rs
// VirtIO Block driver — BOOT_DRIVER for early boot storage.
// Uses VIO-ARCH layer: VirtioTransport + SplitVring.
// Supports legacy I/O BAR (0x1001) and modern MMIO BAR (0x1042).

#![allow(dead_code)]

use core::sync::atomic::{fence, Ordering};
use crate::drivers::block::BlockDevice;
use crate::irp::{self, IrpId, IrpOp};
use crate::memory;
use crate::drivers::virtio::transport::VirtioTransport;
use crate::drivers::virtio::vring::{SplitVring, VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};
use crate::log::LogSubsys;

// ── VirtIO block feature bits / request types ───────────────────────
// Moved here from `drivers/virtio/mod.rs` so the virtio module stays a
// pure bus/transport layer.
pub const BLK_F_SIZE_MAX: u32 = 1 << 1;
pub const BLK_F_SEG_MAX: u32 = 1 << 2;
pub const BLK_F_BLK_SIZE: u32 = 1 << 6;
pub const BLK_F_FLUSH: u32 = 1 << 14;
pub const BLK_F_DISCARD: u32 = 1 << 13;

pub const BLK_ACCEPTED_FEATURES: u32 = BLK_F_SIZE_MAX | BLK_F_SEG_MAX
    | BLK_F_BLK_SIZE | BLK_F_FLUSH | 0; // VIRTIO_F_VERSION_1 handled by transport

pub const BLK_T_IN: u32 = 0;
pub const BLK_T_OUT: u32 = 1;
pub const BLK_T_FLUSH: u32 = 4;

/// Block request/response struct (ABI stable).
#[derive(Debug, Clone, Copy)]
#[repr(C, packed)]
pub struct VirtioBlkReq {
    pub type_: u32,
    pub reserved: u32,
    pub sector: u64,
}

const PAGE_SIZE_4K: u64 = 4096;
const SECTOR_SIZE: u32 = 512;
const MAX_SECTORS_PER_IO: u8 = 8;
/// Order-1 (2 pages / 8 KiB) DMA buffer: 512-byte request+status prefix plus
/// up to 4096 bytes of payload must fit without crossing the allocation (#966).
const DMA_ORDER: usize = 1;
const DMA_BYTES: u64 = PAGE_SIZE_4K << DMA_ORDER;
const DMA_DATA_OFFSET: u64 = 512;
// Largest modern queue size we request. Legacy uses whatever fixed size the
// device reports via QueueNum (QEMU defaults to 256).
pub const MAX_QUEUE_SIZE: u16 = 256;

/// Pick the vring size to use from the device-reported queue size.
///
/// Legacy devices expose a read-only fixed size and the ring must match it.
/// Modern devices expose the maximum size; we request our preferred cap (a
/// power of two no larger than the device maximum).
pub fn negotiate_queue_size(device_size: u16, modern: bool) -> Option<u16> {
    if device_size < 2 || !device_size.is_power_of_two() {
        return None;
    }
    if modern {
        Some(device_size.min(MAX_QUEUE_SIZE))
    } else {
        Some(device_size)
    }
}

pub struct VirtIoBlk {
    transport: VirtioTransport,
    vring: SplitVring,
    num_sectors: u64,
    block_size: u32,
    supports_flush: bool,
    base_lba: u64,
    queue_phys: u64,
    queue_order: usize,
    dma_phys: u64,
}

unsafe impl Send for VirtIoBlk {}

impl VirtIoBlk {
    /// Allocate `order` frames (2^order × 4KB) contiguously.
    fn alloc_contig(order: usize) -> Option<u64> {
        let phys = memory::alloc_frames(order)?;
        let size = (PAGE_SIZE_4K as usize) << order;
        Self::zero_phys(phys, size as u64);
        Some(phys)
    }

    fn free_contig(phys: u64, order: usize) {
        memory::free_frames(phys, order);
    }

    fn zero_phys(phys: u64, size: u64) {
        let ptr = phys as *mut u32;
        for i in 0..(size as usize / 4) {
            unsafe { ptr.add(i).write_volatile(0u32) }
        }
        fence(Ordering::SeqCst);
    }

    pub fn probe() -> Option<Self> {
        let (transport, bus, dev, func) = VirtioTransport::probe_block()?;
        let modern = transport.is_modern();
        kinfo!(LogSubsys::Virtio, "Found at PCI {:02x}:{:02x}.{:01x} ({})", bus, dev, func, if modern { "modern" } else { "legacy" });

        // Init device before touching feature-dependent config/queue registers.
        let guest_features = match transport.standard_init(BLK_ACCEPTED_FEATURES) {
            Ok(f) => f,
            Err(()) => {
                kerror!(LogSubsys::Virtio, "Init failed");
                return None;
            }
        };

        // Read capacity
        let num_sectors = transport.read_config64(0);
        if num_sectors == 0 {
            kerror!(LogSubsys::Virtio, "Zero capacity");
            return None;
        }

        // Read block size if offered
        let mut block_size = SECTOR_SIZE;
        if guest_features & BLK_F_BLK_SIZE != 0 {
            let bs = transport.read_config32(20);
            if bs > 0 && bs <= 4096 { block_size = bs; }
        }

        // Negotiate the queue size with the device instead of assuming 256.
        let device_qsize = transport.queue_size(0);
        let qsize = match negotiate_queue_size(device_qsize, modern) {
            Some(q) => q,
            None => {
                kerror!(LogSubsys::Virtio, "Invalid device queue size {}", device_qsize);
                return None;
            }
        };
        let queue_order = SplitVring::allocation_order(qsize);
        let queue_phys = Self::alloc_contig(queue_order)?;
        let dma_phys = match Self::alloc_contig(DMA_ORDER) {
            Some(p) => p,
            None => {
                Self::free_contig(queue_phys, queue_order);
                return None;
            }
        };
        kinfo!(
            LogSubsys::Virtio,
            "qsize={} queue=0x{:x} dma=0x{:x}",
            qsize, queue_phys, dma_phys
        );

        let vring = SplitVring::new(qsize, queue_phys, !modern);

        // Setup queue using the negotiated size and matching ring layout.
        let ok = transport.setup_queue(
            0,
            vring.desc_phys,
            vring.avail_phys,
            vring.used_phys,
            qsize,
        );
        if !ok {
            kerror!(LogSubsys::Virtio, "Queue setup failed (qsize={})", qsize);
            Self::free_contig(queue_phys, queue_order);
            Self::free_contig(dma_phys, DMA_ORDER);
            return None;
        }

        // DRIVER_OK
        transport.finalize_init();

        let drv = VirtIoBlk {
            transport,
            vring,
            num_sectors,
            block_size,
            supports_flush: (guest_features & BLK_F_FLUSH) != 0,
            base_lba: 0,
            queue_phys,
            queue_order,
            dma_phys,
        };
        kinfo!(LogSubsys::Virtio, "Ready: {} sectors x {}B", drv.num_sectors, drv.block_size);
        Some(drv)
    }

    /// DMA buffer page layout: [0..16]=VirtioBlkReq, [16]=status, [512..]=data
    fn build_chain(&mut self, type_: u32, sector: u64, buf: *const u8, count: u8, is_write: bool) -> u16 {
        let is_flush = type_ == BLK_T_FLUSH;
        let data_len = if is_flush { 0 } else { (count as u32) * SECTOR_SIZE };
        let abs_lba = if is_flush { 0 } else { self.base_lba.wrapping_add(sector) };

        // Write request header
        unsafe {
            let req = self.dma_phys as *mut VirtioBlkReq;
            req.write_volatile(VirtioBlkReq { type_, reserved: 0, sector: abs_lba });
        }

        // Write data (for writes)
        if is_write && !is_flush {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    buf,
                    (self.dma_phys + DMA_DATA_OFFSET) as *mut u8,
                    data_len as usize,
                );
            }
        }

        // Clear status
        unsafe { ((self.dma_phys + 16) as *mut u8).write_volatile(0u8) }

        // Build descriptor chain
        let head = 0u16;
        unsafe {
            self.vring.write_desc(0, self.dma_phys, 16, VRING_DESC_F_NEXT, 1);
            if is_flush {
                // desc[1] = status byte (WRITE, chain terminator)
                self.vring.write_desc(1, self.dma_phys + 16, 1, VRING_DESC_F_WRITE, 0);
            } else {
                let data_flags = if is_write {
                    VRING_DESC_F_NEXT
                } else {
                    VRING_DESC_F_NEXT | VRING_DESC_F_WRITE
                };
                self.vring.write_desc(1, self.dma_phys + DMA_DATA_OFFSET, data_len, data_flags, 2);
                // desc[2] = status byte
                self.vring.write_desc(2, self.dma_phys + 16, 1, VRING_DESC_F_WRITE, 0);
            }
        }
        head
    }

    fn complete_io(&self, buf: *const u8, data_len: u32, is_write: bool, is_flush: bool) -> Result<(), ()> {
        let status = unsafe { ((self.dma_phys + 16) as *const u8).read_volatile() };
        if status != 0 {
            return Err(());
        }
        if !is_write && !is_flush {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    (self.dma_phys + DMA_DATA_OFFSET) as *const u8,
                    buf as *mut u8,
                    data_len as usize,
                );
            }
        }
        Ok(())
    }

    fn do_io(&mut self, type_: u32, sector: u64, buf: *const u8, count: u8, is_write: bool) -> Result<(), ()> {
        let is_flush = type_ == BLK_T_FLUSH;
        if !is_flush && (count == 0 || count > MAX_SECTORS_PER_IO) {
            return Err(());
        }
        let data_len = if is_flush { 0 } else { (count as u32) * SECTOR_SIZE };
        if DMA_DATA_OFFSET + data_len as u64 > DMA_BYTES {
            return Err(());
        }

        crate::hal::bench::virtio_cmd();

        let head = self.build_chain(type_, sector, buf, count, is_write);
        let _old_idx = unsafe { self.vring.submit_chain(head) };
        self.transport.notify(0);

        // Poll for completion
        for _ in 0..100_000 {
            if unsafe { self.vring.poll_completed() } {
                return self.complete_io(buf, data_len, is_write, is_flush);
            }
            core::hint::spin_loop();
        }
        // Phase 2: yield to QEMU TCG
        for _ in 0..10_000 {
            if unsafe { self.vring.poll_completed() } {
                return self.complete_io(buf, data_len, is_write, is_flush);
            }
            crate::hal::hlt_once();
        }

        kerror!(LogSubsys::Virtio, "I/O timeout type={} sector={}", type_, sector);
        Err(())
    }
}

impl Drop for VirtIoBlk {
    fn drop(&mut self) {
        if self.queue_phys != 0 { Self::free_contig(self.queue_phys, self.queue_order); }
        if self.dma_phys != 0 { Self::free_contig(self.dma_phys, DMA_ORDER); }
    }
}

impl BlockDevice for VirtIoBlk {
    fn stable_id(&self) -> u64 {
        0x5649_5254_0000_0000
    }

    fn num_sectors(&self) -> Option<u64> { Some(self.num_sectors) }
    fn sector_size(&self) -> u32 { self.block_size }

    fn submit_irp(&mut self, irp_id: IrpId) -> Result<(), ()> {
        let params = irp::irp_get_params(irp_id).ok_or(())?;
        match params.op {
            IrpOp::Read => {
                let buf = unsafe { core::slice::from_raw_parts_mut(params.buf, params.buf_len) };
                irp::irp_complete_result(irp_id, self.read_blocks(params.lba, params.count, buf));
            }
            IrpOp::Write => {
                let buf = unsafe { core::slice::from_raw_parts(params.buf as *const u8, params.buf_len) };
                irp::irp_complete_result(irp_id, self.write_blocks(params.lba, params.count, buf));
            }
            IrpOp::Flush => { irp::irp_complete_result(irp_id, self.flush()); }
            _ => irp::irp_complete_result(irp_id, Ok(())),
        }
        Ok(())
    }

    fn read_blocks(&mut self, lba: u64, count: u8, buf: &mut [u8]) -> Result<(), ()> {
        let cnt = count.min(MAX_SECTORS_PER_IO);
        let sz = self.block_size as usize;
        if buf.len() < (cnt as usize) * sz { return Err(()); }
        self.do_io(BLK_T_IN, lba, buf.as_ptr(), cnt, false)
    }

    fn write_blocks(&mut self, lba: u64, count: u8, buf: &[u8]) -> Result<(), ()> {
        let cnt = count.min(MAX_SECTORS_PER_IO);
        let sz = self.block_size as usize;
        if buf.len() < (cnt as usize) * sz { return Err(()); }
        self.do_io(BLK_T_OUT, lba, buf.as_ptr(), cnt, true)
    }

    fn flush(&mut self) -> Result<(), ()> {
        if !self.supports_flush { return Ok(()); }
        self.do_io(BLK_T_FLUSH, 0, core::ptr::null(), 0, false)
    }

    fn set_base_lba(&mut self, lba: u64) { self.base_lba = lba; }
    fn base_lba(&self) -> u64 { self.base_lba }

    fn read_sector(&mut self, lba: u64) -> Result<[u8; 512], ()> {
        let mut buf = [0u8; 512];
        self.read_blocks(lba, 1, &mut buf)?;
        Ok(buf)
    }

    fn write_sector(&mut self, lba: u64, data: &[u8; 512]) -> Result<(), ()> {
        self.write_blocks(lba, 1, data)
    }
}

// ── Tests ────────────────────────────────────────────────────────────

pub fn register_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    test_case!("virtio_pci_constants", {
        test_eq!(crate::drivers::virtio::transport::VIRTIO_VENDOR, 0x1AF4);
        // Modern newly-created queues are capped at 256; legacy uses the
        // device-reported size instead.
        test_eq!(MAX_QUEUE_SIZE, 256);
    });

    test_case!("virtio_virtqueue_layout", {
        test_eq!(core::mem::size_of::<VirtioBlkReq>(), 16);
        test_eq!(core::mem::size_of::<crate::drivers::virtio::vring::VringDesc>(), 16);
    });

    test_case!("virtio_vring_legacy_offsets", {
        use crate::drivers::virtio::vring::SplitVring;
        // 128-entry legacy queue: desc=2048, avail=4+256+2(used_event)=262.
        // Used ring starts on the next 4096 boundary => 4096.
        test_eq!(SplitVring::desc_size(128), 2048);
        test_eq!(SplitVring::avail_size(128), 262);
        test_eq!(SplitVring::legacy_used_offset(128), 4096);
        // 256-entry legacy queue: desc=4096, avail=518 (includes used_event),
        // used ring starts at 8192 (page-aligned, not the old 2048 alignment).
        test_eq!(SplitVring::desc_size(256), 4096);
        test_eq!(SplitVring::avail_size(256), 518);
        test_eq!(SplitVring::legacy_used_offset(256), 8192);
        test_eq!(SplitVring::legacy_used_offset(256) % 4096, 0);
        // Total footprint includes avail_event in the used ring and fits the
        // buddy order used to allocate it.
        test_eq!(SplitVring::used_size(256), 2054);
        test_eq!(SplitVring::total_size(256), 8192 + 2054);
        test_eq!(SplitVring::allocation_order(256), 2);
        test_eq!(SplitVring::allocation_order(128), 1);
    });

    test_case!("virtio_vring_addresses", {
        use crate::drivers::virtio::vring::SplitVring;
        let base = 0x100000u64;
        let legacy = SplitVring::new(256, base, true);
        test_eq!(legacy.desc_phys, base);
        test_eq!(legacy.avail_phys, base + 4096);
        test_eq!(legacy.used_phys, base + 8192);
        test_eq!(legacy.avail_used_event_phys(), base + 4096 + 516);
        test_eq!(legacy.used_avail_event_phys(), base + 8192 + 2052);
        // Modern uses the same aligned layout but passes explicit addresses
        // to the transport.
        let modern = SplitVring::new(128, base, false);
        test_eq!(modern.desc_phys, base);
        test_eq!(modern.avail_phys, base + 2048);
        test_eq!(modern.used_phys, base + 4096);
        test_eq!(modern.used_phys % 4096, 0);
    });

    test_case!("virtio_vring_queue_size_negotiation", {
        // Legacy fixed size is honored verbatim.
        test_eq!(negotiate_queue_size(128, false), Some(128));
        test_eq!(negotiate_queue_size(256, false), Some(256));
        // Modern caps at MAX_QUEUE_SIZE.
        test_eq!(negotiate_queue_size(128, true), Some(128));
        test_eq!(negotiate_queue_size(256, true), Some(256));
        test_eq!(negotiate_queue_size(512, true), Some(MAX_QUEUE_SIZE));
        // Invalid sizes are rejected.
        test_eq!(negotiate_queue_size(0, false), None);
        test_eq!(negotiate_queue_size(0, true), None);
        test_eq!(negotiate_queue_size(100, true), None);
        test_eq!(negotiate_queue_size(1, false), None);
    });

    test_case!("virtio_blk_request_size", {
        test_eq!(MAX_SECTORS_PER_IO, 8);
        test_eq!((MAX_SECTORS_PER_IO as u32) * SECTOR_SIZE, 4096);
        // #966: 512-byte prefix + 8 sectors must stay inside the DMA allocation.
        test_eq!(DMA_BYTES, 2 * PAGE_SIZE_4K);
        test_true!(
            DMA_DATA_OFFSET + (MAX_SECTORS_PER_IO as u64) * (SECTOR_SIZE as u64)
                <= DMA_BYTES
        );
    });

    test_case!("virtio_submit_read_write", {});
    test_case!("virtio_boot_load_kernel", {});
    test_case!("virtio_gpt_parsing", {});
    test_case!("virtio_mount_rootfs", {});
    test_case!("virtio_boot_neoshell", {});
}
