//! Crash-dump file writer used by the watchdog (kept in fs so watchdog does
//! not depend on the filesystem subsystem).

use alloc::format;

/// Write the crash header bytes to `C:\Logs\WDT_<timestamp>.dmp` using the
/// VfsNode returned by `create` (never the volume root). Returns a short error
/// string for logging.
pub(crate) fn write_crash_dump_to_vfs(
    vfs: &mut crate::fs::vfs::Vfs,
    timestamp: u64,
    header_bytes: &[u8],
) -> Result<(), &'static str> {
    let path = format!("C:\\Logs\\WDT_{}.dmp", timestamp);

    let (drive_idx, _) = match vfs.resolve_path("C:\\Logs") {
        Ok(v) => v,
        Err(_) => {
            vfs.mkdir("C:\\Logs").map_err(|_| "mkdir C:\\Logs failed")?;
            vfs.resolve_path("C:\\Logs").map_err(|_| "resolve C:\\Logs failed")?
        }
    };

    let node = vfs.create(&path).map_err(|_| "create dump file failed")?;
    let written = vfs
        .write(drive_idx, node.inode, 0, header_bytes)
        .map_err(|_| "write dump file failed")?;
    if written != header_bytes.len() {
        return Err("short dump write");
    }
    Ok(())
}

pub fn register_crash_dump_tests() {
    use super::neodos_v2::{mkfs_ne2, NeoDosFsV2};
    use super::vfs::io::IoStack;
    use alloc::boxed::Box;

    crate::test_case!("watchdog_dump_writes_created_inode_with_timestamp", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "WDT").unwrap();
        let fs = NeoDosFsV2::new(io).unwrap();
        let mut vfs = super::vfs::Vfs::new_test();
        vfs.mount('C', Box::new(fs)).unwrap();

        // Snapshot volume root inode (drive 2, inode 0) metadata.
        let root_before = vfs.stat(2, 0).unwrap();

        let mut header = crate::crash::CrashDumpHeader::new_zeroed();
        header.timestamp = 0x1234_ABCD;
        let header_bytes = unsafe {
            core::slice::from_raw_parts(
                &header as *const crate::crash::CrashDumpHeader as *const u8,
                core::mem::size_of::<crate::crash::CrashDumpHeader>(),
            )
        };
        let res = write_crash_dump_to_vfs(&mut vfs, header.timestamp, header_bytes);
        crate::test_true!(res.is_ok());

        let expected_path = alloc::format!("C:\\Logs\\WDT_{}.dmp", 0x1234_ABCDu64);
        crate::test_true!(vfs.resolve_path("C:\\Logs\\WDT_.dmp").is_err());
        let (drive, node) = vfs.resolve_path(&expected_path).unwrap();
        crate::test_eq!(drive, 2);
        crate::test_true!(node.inode != 0);
        let header_size = core::mem::size_of::<crate::crash::CrashDumpHeader>();
        crate::test_eq!(node.size as usize, header_size);

        let mut buf = alloc::vec![0u8; header_size];
        let n = vfs.read(2, node.inode, 0, &mut buf).unwrap();
        crate::test_eq!(n, header_size);
        crate::test_eq!(&buf[0..4], &crate::crash::CRASH_DUMP_MAGIC);
        let ts = u64::from_le_bytes([
            buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
        ]);
        crate::test_eq!(ts, 0x1234_ABCD);

        // Root inode must not have been overwritten.
        let root_after = vfs.stat(2, 0).unwrap();
        crate::test_eq!(root_after.size, root_before.size);
        crate::test_eq!(root_after.mode, root_before.mode);
        let mut root_bytes = [0u8; 4];
        if let Ok(n) = vfs.read(2, 0, 0, &mut root_bytes) {
            crate::test_true!(n == 0 || root_bytes != crate::crash::CRASH_DUMP_MAGIC);
        }

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });
}
