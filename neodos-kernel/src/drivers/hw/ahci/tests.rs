use super::*;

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

    test_case!("ahci_irp_uses_params_count_not_buf_len", {
        // #980: a caller providing a 4 KiB buffer but count=1 must transfer
        // one sector, not derive eight sectors from buf_len / 512.
        let mut buf = [0u8; 4096];
        let ptr = buf.as_mut_ptr();
        let one = irp::IrpParams {
            op: IrpOp::Read,
            lba: 0,
            count: 1,
            buf: ptr,
            buf_len: 4096,
            id: 1,
        };
        test_eq!(validated_irp_xfer(&one).unwrap(), 512);

        let two = irp::IrpParams {
            op: IrpOp::Write,
            lba: 4,
            count: 2,
            buf: ptr,
            buf_len: 1024,
            id: 2,
        };
        test_eq!(validated_irp_xfer(&two).unwrap(), 1024);

        // Zero/invalid counts are rejected even when buf_len looks plausible.
        for count in [0u8, 9, 255] {
            let bad = irp::IrpParams {
                op: IrpOp::Read,
                lba: 0,
                count,
                buf: ptr,
                buf_len: 4096,
                id: 3,
            };
            test_true!(validated_irp_xfer(&bad).is_err());
        }

        // Buffer smaller than count*512 or null buffer is rejected.
        let short = irp::IrpParams {
            op: IrpOp::Read,
            lba: 0,
            count: 1,
            buf: ptr,
            buf_len: 511,
            id: 4,
        };
        test_true!(validated_irp_xfer(&short).is_err());
        let null_buf = irp::IrpParams {
            op: IrpOp::Read,
            lba: 0,
            count: 1,
            buf: core::ptr::null_mut(),
            buf_len: 512,
            id: 5,
        };
        test_true!(validated_irp_xfer(&null_buf).is_err());
    });

    fn ncq_cmd(tag: u8, count: u8, buf: *mut u8) -> ncq::NcqCmd {
        ncq::NcqCmd { tag, lba: 0, count, buf, is_write: false }
    }

    test_case!("ahci_ncq_validate_rejects_bad_cmds", {
        let mut buf = [0u8; 4096];
        let ptr = buf.as_mut_ptr();
        test_true!(ncq::ncq_validate_cmds(&[]).is_err());
        test_true!(ncq::ncq_validate_cmds(&[
            ncq_cmd(1, 1, ptr),
            ncq_cmd(1, 1, ptr),
        ]).is_err());
        test_true!(ncq::ncq_validate_cmds(&[ncq_cmd(32, 1, ptr)]).is_err());
        test_true!(ncq::ncq_validate_cmds(&[ncq_cmd(0, 0, ptr)]).is_err());
        test_true!(ncq::ncq_validate_cmds(&[ncq_cmd(0, 9, ptr)]).is_err());
        test_true!(ncq::ncq_validate_cmds(&[ncq_cmd(0, 1, core::ptr::null_mut())]).is_err());

        let all = core::array::from_fn::<_, NCQ_MAX_TAGS, _>(|i| ncq_cmd(i as u8, 1, ptr));
        test_eq!(ncq::ncq_validate_cmds(&all).unwrap(), 0xFFFF_FFFF);
    });

    test_case!("ahci_ncq_completes_per_hardware_tag", {
        // #980: completion is selected by hardware tag bits, not by batch
        // position. Simulate an out-of-order completion of tags 5, 2 and 9.
        let batch_tags = (1u32 << 5) | (1u32 << 2) | (1u32 << 9);
        let ci_still = (1u32 << 2) | (1u32 << 9);
        test_eq!(
            ncq::ncq_succeeded_tags(batch_tags, ci_still, false),
            1u32 << 5
        );
        let ci_still = (1u32 << 2) | (1u32 << 5);
        test_eq!(
            ncq::ncq_succeeded_tags(batch_tags, ci_still, false),
            1u32 << 9
        );
        // A TFD error fails the whole batch regardless of CI bits.
        test_eq!(ncq::ncq_succeeded_tags(batch_tags, 0, true), 0);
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
