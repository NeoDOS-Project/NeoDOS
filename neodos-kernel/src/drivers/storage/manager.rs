use alloc::boxed::Box;
use crate::drivers::ata::BootAta;
use crate::drivers::boot_ahci::BootAhci;
use crate::drivers::nvme::NvmeDriver;
use crate::drivers::virtio_blk::VirtIoBlk;
use crate::drivers::block::BlockDevice;
use crate::log::LogSubsys;
/// Discover and register primary storage device for early boot (Phase 3).
///
/// Priority: NVMe > VirtIO > AHCI > ATA (PIO boot stub)
///
/// AHCI NEM driver loaded in Phase 3.85 registers additional block devices
/// at runtime idx ≥ 1, but the boot stub provides early-boot access.
pub fn init_storage() {
    // Probe devices *outside* the `BLOCK_DEVICES` lock: probing performs
    // device I/O (and, in the NVMe/AHCI cases, controller bring-up) and must
    // not extend the block-device registry critical section while APs are
    // already online (SMP is initialized before storage). Only the final
    // registration runs under the lock.

    // 1. Probe NVMe (highest priority)
    let nvme = {
        let mut nvme_results = NvmeDriver::probe_all();
        let nvme = nvme_results[0].take();
        drop(nvme_results);
        nvme
    };
    if let Some(nvme) = nvme {
        kinfo!(LogSubsys::Nvme, "Using NVMe as primary block device");
        let id = nvme.stable_id();
        crate::globals::with_block_devices(|bdevs| { bdevs.register(Box::new(nvme)); });
        crate::storage::set_system_disk_id(id);
        return;
    }

    // 2. Probe VirtIO Block (fast para QEMU/KVM)
    kdebug!(LogSubsys::Virtio, "calling VirtIoBlk::probe()...");
    if let Some(virtio) = VirtIoBlk::probe() {
        kinfo!(LogSubsys::Virtio, "Using VirtIO as primary block device");
        let id = virtio.stable_id();
        crate::globals::with_block_devices(|bdevs| { bdevs.register(Box::new(virtio)); });
        crate::storage::set_system_disk_id(id);
        return;
    }
    kdebug!(LogSubsys::Virtio, "VirtIoBlk::probe() returned None");

    // 3. Probe AHCI boot stub (DMA, primary channel)
    if let Some(ahci) = BootAhci::probe() {
        kinfo!(LogSubsys::Ahci, "Using AHCI boot stub as primary block device");
        let id = ahci.stable_id();
        crate::globals::with_block_devices(|bdevs| { bdevs.register(Box::new(ahci)); });
        crate::storage::set_system_disk_id(id);
        // A second disk on the same controller (AHCI port 1) is exposed as
        // another block device (#1114).
        if let Some(extra) = BootAhci::probe_secondary() {
            kinfo!(LogSubsys::Ahci, "Using AHCI secondary port as block device");
            crate::globals::with_block_devices(|bdevs| { bdevs.register(Box::new(extra)); });
        }
        return;
    }

    // 4. ATA boot stub (PIO only, primary channel)
    //    Fallback for PIIX3/QEMU without AHCI.
    kinfo!(LogSubsys::Ata, "Using PIO boot stub as primary block device");
    let ata = BootAta::new();
    let id = ata.stable_id();
    crate::globals::with_block_devices(|bdevs| { bdevs.register(Box::new(ata)); });
    crate::storage::set_system_disk_id(id);
}
