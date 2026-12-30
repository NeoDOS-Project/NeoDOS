use super::*;

/// One native-command-queue transfer. The hardware tag is also the AHCI
/// command-list slot; keeping them in one field avoids slot/tag mismatches.
#[derive(Clone, Copy)]
pub(super) struct NcqCmd {
    pub tag: u8,
    pub lba: u64,
    pub count: u8,
    pub buf: *mut u8,
    pub is_write: bool,
}

/// Validate an NCQ batch and return the bitmask of hardware tags it uses.
pub(super) fn ncq_validate_cmds(cmds: &[NcqCmd]) -> Result<u32, ()> {
    if cmds.is_empty() || cmds.len() > NCQ_MAX_TAGS {
        return Err(());
    }
    let max_sectors = (NCQ_SLOT_BUF_SIZE / 512) as u8;
    let mut tags = 0u32;
    for cmd in cmds {
        if cmd.tag >= NCQ_MAX_TAGS as u8
            || cmd.buf.is_null()
            || cmd.count == 0
            || cmd.count > max_sectors
        {
            return Err(());
        }
        let bit = 1u32 << cmd.tag;
        if (tags & bit) != 0 {
            return Err(());
        }
        tags |= bit;
    }
    Ok(tags)
}

/// Tags that completed successfully: CI bit cleared and no TFD error.
pub(super) fn ncq_succeeded_tags(batch_tags: u32, ci_still: u32, tfd_error: bool) -> u32 {
    if tfd_error {
        0
    } else {
        batch_tags & !ci_still
    }
}

impl BootAhci {
    pub(super) fn build_ncq_cfis(lba: u64, count: u8, tag: u8, is_write: bool) -> Result<[u8; 64], ()> {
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

    /// NCQ batch transfer: issue up to 32 concurrent FPDMA QUEUED commands
    /// using the explicit hardware tags in `cmds`. Returns the bitmask of
    /// tags that completed successfully (out-of-order safe).
    pub(super) fn ncq_batch_xfer(&mut self, cmds: &[NcqCmd]) -> u32 {
        if !self.ncq_supported || cmds.is_empty() {
            return 0;
        }
        // Validate all commands before programming the engine (#1023, #980):
        // count 1..=8 sectors fits the 4 KiB per-tag DMA buffer, tags must be
        // unique/valid, and each buffer must exist.
        let batch_tags = match ncq_validate_cmds(cmds) {
            Ok(tags) => tags,
            Err(()) => return 0,
        };
        let port = self.port;
        let abar = self.abar;

        unsafe {
            let cl = &mut *self.cmd_list.add(port);

            for cmd in cmds {
                let (abs_lba, count, tag, is_write) = (
                    self.base_lba.wrapping_add(cmd.lba),
                    cmd.count,
                    cmd.tag,
                    cmd.is_write,
                );

                let ncq_ct = &mut *self.ncq_cmd_tables.add(tag as usize);
                let ncq_ct_inner = &mut ncq_ct.0;

                ncq_ct_inner.cfis = match Self::build_ncq_cfis(abs_lba, count, tag, is_write) {
                    Ok(cfis) => cfis,
                    Err(_) => return 0,
                };

                // Per-tag DMA buffer
                let slot_dma = self.ncq_dma_bufs.add(NCQ_SLOT_BUF_SIZE * tag as usize);
                if is_write {
                    core::ptr::copy_nonoverlapping(cmd.buf, slot_dma, (count as usize) * 512);
                }

                // PRDT: 1 entry per tag (max 8 sectors = 4096 bytes fits in 4KB buffer)
                for i in 0..MAX_PRD_ENTRIES {
                    ncq_ct_inner.prdt[i] = EMPTY_PRD;
                }
                ncq_ct_inner.prdt[0].data_base = slot_dma as u32;
                ncq_ct_inner.prdt[0].data_base_hi = 0;
                ncq_ct_inner.prdt[0].count = ((count as u32) * 512 - 1) | (1 << 31);

                // Set up command header for the same slot/tag
                let ct_phys = self.ncq_cmd_tables.add(tag as usize) as u32;
                cl.0[tag as usize] = CmdHeader {
                    opts: 5 | (1 << 6),
                    prdtl: 1,
                    prdbc: 0,
                    ctba: ct_phys,
                    ctba_hi: 0,
                    reserved: [0; 4],
                };
            }

            fence(Ordering::SeqCst);
            crate::hal::bench::ahci_cmd_start();
            let cmd_start = crate::hal::rdtsc();

            // Write all SActive bits before CI (AHCI spec requires SActive
            // before CI for NCQ), then issue all commands at once.
            port_write32(abar, port, PORT_SACT, batch_tags);
            port_write32(abar, port, PORT_CI, batch_tags);

            // Poll PORT_CI until all bits clear (or timeout)
            let mut poll_count: u64 = 0;
            let mut cmd_timed_out = false;
            for _ in 0..10_000_000 {
                let ci = port_read32(abar, port, PORT_CI);
                poll_count += 1;
                if (ci & batch_tags) == 0 {
                    break;
                }
                if poll_count.is_multiple_of(50_000)
                    && crate::hal::elapsed_ms(cmd_start, crate::hal::rdtsc()) > 2000
                {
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

            // Determine success per hardware tag, not by batch position.
            let tfd = port_read32(abar, port, PORT_TFD);
            let tfd_error = (tfd & (TFD_BSY | TFD_DRQ | 1)) != 0;
            if tfd_error {
                let serr = port_read32(abar, port, PORT_SERR);
                kerror!(LogSubsys::Ahci, "NCQ batch error tfd=0x{:02x} serr=0x{:08x}", tfd, serr);
            }
            let ci_still = port_read32(abar, port, PORT_CI) & batch_tags;
            let succeeded = ncq_succeeded_tags(batch_tags, ci_still, tfd_error);

            // Copy back data only for tags that actually succeeded.
            for cmd in cmds {
                let tag_bit = 1u32 << cmd.tag;
                if (succeeded & tag_bit) == 0 || cmd.is_write {
                    continue;
                }
                let slot_dma = self.ncq_dma_bufs.add(NCQ_SLOT_BUF_SIZE * cmd.tag as usize);
                core::ptr::copy_nonoverlapping(slot_dma, cmd.buf, (cmd.count as usize) * 512);
            }

            succeeded
        }
    }

    /// Queue multiple IRPs for NCQ batch execution. Up to 32 IRPs can be
    /// queued; they are dispatched in a single FPDMA QUEUED command batch.
    /// Returns number of IRPs successfully submitted.
    pub fn ncq_submit_irp_batch(&mut self, irp_ids: &[IrpId]) -> usize {
        if !self.ncq_supported || irp_ids.is_empty() {
            return 0;
        }

        let batch_size = irp_ids.len().min(NCQ_MAX_TAGS);
        let mut cmds = [NcqCmd {
            tag: 0,
            lba: 0,
            count: 0,
            buf: core::ptr::null_mut(),
            is_write: false,
        }; NCQ_MAX_TAGS];
        let mut valid = 0usize;

        for &irp_id in irp_ids.iter().take(batch_size) {
            let params = match irp::irp_get_params(irp_id) {
                Some(p) => p,
                None => continue,
            };
            // #965/#980: never queue a command that would overrun the IRP
            // buffer or the per-tag NCQ DMA buffer, and reject zero counts.
            if validated_irp_xfer(&params).is_err() {
                kerror!(LogSubsys::Ahci, "NCQ batch: invalid length count={} len={}", params.count, params.buf_len);
                continue;
            }
            let is_write = match params.op {
                IrpOp::Read => false,
                IrpOp::Write => true,
                _ => continue,
            };
            let tag = match self.tag_map.alloc_tag() {
                Some(t) => t,
                None => continue,
            };
            if !self.tag_map.assign(tag, irp_id) {
                continue;
            }
            cmds[valid] = NcqCmd {
                tag,
                lba: params.lba,
                count: params.count,
                buf: params.buf,
                is_write,
            };
            valid += 1;
        }

        if valid == 0 {
            return 0;
        }

        let succeeded = self.ncq_batch_xfer(&cmds[..valid]);

        // Complete each IRP from the result of its own hardware tag.
        let mut completed = 0usize;
        for cmd in cmds.iter().take(valid) {
            let tag = cmd.tag;
            if let Some(irp_id) = self.tag_map.free(tag) {
                let ok = (succeeded & (1u32 << tag)) != 0;
                irp::irp_complete_result(irp_id, if ok { Ok(()) } else { Err(()) });
                if ok {
                    completed += 1;
                }
            }
        }
        completed
    }
}
