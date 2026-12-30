// src/virtio/vring.rs — Split Virtqueue (vring) 1.0
// Descriptor table, available ring, used ring management.
// ALL shared-memory writes use volatile stores (critical for DMA).

#![allow(dead_code)]

use core::sync::atomic::{fence, Ordering};

pub const VRING_DESC_F_NEXT: u16 = 1;
pub const VRING_DESC_F_WRITE: u16 = 2;
pub const VRING_AVAIL_F_NO_INTERRUPT: u16 = 1;
pub const VRING_USED_F_NO_NOTIFY: u16 = 1;

/// Alignment of the used ring (and of the whole legacy vring) in bytes.
/// Virtio 1.0 legacy queues are page-granular (PFN-addressed); the modern
/// transport writes three explicit addresses, which are also laid out with
/// this alignment so every part of the ring is safely aligned.
pub const VRING_ALIGN: usize = 4096;
/// Extra `used_event` field at the end of the available ring.
pub const VRING_AVAIL_USED_EVENT_SIZE: usize = 2;
/// Extra `avail_event` field at the end of the used ring.
pub const VRING_USED_AVAIL_EVENT_SIZE: usize = 2;

/// Round `value` up to the next multiple of `align` (must be a power of two).
pub const fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// virtq_desc — 16 bytes
#[derive(Clone, Copy)]
#[repr(C, align(16))]
pub struct VringDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

/// Split virtqueue state.
pub struct SplitVring {
    pub num: u16,
    pub desc_phys: u64,
    pub avail_phys: u64,
    pub used_phys: u64,
    pub last_used_idx: u16,
}

impl SplitVring {
    /// Size of the descriptor table: `num * 16` bytes.
    pub const fn desc_size(num: u16) -> usize {
        num as usize * 16
    }

    /// Size of the available ring including the trailing `used_event` field:
    /// flags(2) + idx(2) + ring(num * 2) + used_event(2).
    pub const fn avail_size(num: u16) -> usize {
        4 + num as usize * 2 + VRING_AVAIL_USED_EVENT_SIZE
    }

    /// Size of the used ring including the trailing `avail_event` field:
    /// flags(2) + idx(2) + ring(num * 8) + avail_event(2).
    pub const fn used_size(num: u16) -> usize {
        4 + num as usize * 8 + VRING_USED_AVAIL_EVENT_SIZE
    }

    /// Used ring offset: end of avail ring (including `used_event`) aligned
    /// up to 4096. QEMU derives this same layout from the legacy queue PFN.
    pub const fn used_offset(num: u16) -> usize {
        align_up(Self::desc_size(num) + Self::avail_size(num), VRING_ALIGN)
    }

    /// Backwards-compatible name for the legacy layout used-ring offset.
    pub const fn legacy_used_offset(num: u16) -> usize {
        Self::used_offset(num)
    }

    /// Total bytes required for the whole vring (`used_offset + used_size`).
    pub const fn total_size(num: u16) -> usize {
        Self::used_offset(num) + Self::used_size(num)
    }

    /// Number of 4 KiB pages required for the whole vring.
    pub const fn page_count(num: u16) -> usize {
        align_up(Self::total_size(num), VRING_ALIGN) / VRING_ALIGN
    }

    /// Smallest power-of-two buddy order that holds the whole vring.
    pub const fn allocation_order(num: u16) -> usize {
        let pages = Self::page_count(num);
        let mut order = 0usize;
        let mut cap = 1usize;
        while cap < pages {
            cap <<= 1;
            order += 1;
        }
        order
    }

    pub fn new(num: u16, queue_phys: u64, legacy: bool) -> Self {
        let desc_sz = Self::desc_size(num) as u64;
        let used_off = Self::used_offset(num) as u64;

        // Legacy devices derive avail/used from the PFN using this same
        // page-aligned layout; modern devices receive all three addresses
        // explicitly via the common configuration registers.
        let _ = legacy;
        let (desc_phys, avail_phys, used_phys) =
            (queue_phys, queue_phys + desc_sz, queue_phys + used_off);

        SplitVring { num, desc_phys, avail_phys, used_phys, last_used_idx: 0 }
    }

    /// Physical address of the `used_event` field inside the available ring.
    pub fn avail_used_event_phys(&self) -> u64 {
        self.avail_phys + Self::avail_size(self.num) as u64 - VRING_AVAIL_USED_EVENT_SIZE as u64
    }

    /// Physical address of the `avail_event` field inside the used ring.
    pub fn used_avail_event_phys(&self) -> u64 {
        self.used_phys + Self::used_size(self.num) as u64 - VRING_USED_AVAIL_EVENT_SIZE as u64
    }

    /// Write a single descriptor entry (volatile store).
    pub unsafe fn write_desc(&self, index: u16, addr: u64, len: u32, flags: u16, next: u16) {
        let p = self.desc_phys as *mut u64;
        let base = index as usize * 2;
        p.add(base).write_volatile(addr);
        p.add(base + 1).write_volatile(
            (len as u64) | ((flags as u64) << 32) | ((next as u64) << 48)
        );
    }

    /// Submit descriptor chain head to the available ring (volatile stores).
    /// Returns the old avail index for subsequent completion polling.
    pub unsafe fn submit_chain(&mut self, head: u16) -> u16 {
        fence(Ordering::SeqCst);
        let flags_ptr = self.avail_phys as *mut u16;
        let idx_ptr = (self.avail_phys + 2) as *mut u16;
        let ring_ptr = (self.avail_phys + 4) as *mut u16;

        let old = idx_ptr.read_volatile();
        let slot = (old as usize) % (self.num as usize);
        ring_ptr.add(slot).write_volatile(head);
        fence(Ordering::SeqCst);
        idx_ptr.write_volatile(old.wrapping_add(1));
        fence(Ordering::SeqCst);

        // Ensure flags is 0 (already zeroed from init)
        flags_ptr.write_volatile(0);
        fence(Ordering::SeqCst);

        old
    }

    /// Poll for completion. Returns True if used ring idx changed.
    /// The used ring is written by the device via DMA — must use volatile read.
    pub unsafe fn poll_completed(&mut self) -> bool {
        let used_idx_ptr = (self.used_phys + 2) as *const u16;
        let new_idx = used_idx_ptr.read_volatile();
        if new_idx == self.last_used_idx {
            return false;
        }
        self.last_used_idx = self.last_used_idx.wrapping_add(1);
        true
    }
}
