//! Boot-slot confirmation (`A:\\EFI\\NeoDOS\\slot.cfg`).
//!
//! Called once the kernel has finished boot initialization and self-tests:
//! resets the bootloader attempt counter (`TRIES=3`) while preserving the
//! active slot. If the new kernel panics before reaching this point, the
//! bootloader consumes the remaining attempts and automatically falls back to
//! the other slot.

use libboot_abi::slot::SlotState;

const SLOT_CFG_PATH: &str = "A:\\EFI\\NeoDOS\\slot.cfg";

pub fn confirm_boot_slot() {
    let Ok((drive, node)) = crate::globals::resolve_path(SLOT_CFG_PATH) else {
        return;
    };
    let mut buf = [0u8; libboot_abi::slot::SLOT_STATE_SIZE];
    let Ok(n) = crate::globals::read(drive, node.inode, 0, &mut buf) else {
        return;
    };
    let Some(state) = SlotState::parse(&buf[..n.min(buf.len())]) else {
        return;
    };
    let confirmed = state.confirmed();
    let encoded = confirmed.encode();
    if crate::globals::write(drive, node.inode, 0, &encoded).is_ok() {
        let _ = crate::globals::sync_inode(drive, node.inode);
        crate::serial_println!(
            "[boot] slot {} confirmed (tries={})",
            if confirmed.active == libboot_abi::slot::SLOT_A { "A" } else { "B" },
            confirmed.tries
        );
    }
}
