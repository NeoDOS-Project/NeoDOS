//! Ob set — font loading and default selection (`\Font\`).

use crate::font::{self, FontError};
use crate::font_manager;
use crate::object::types::ObSetInfoClass;
use crate::syscall::{copy_from_user, err_to_u64, SyscallError};

const FONT_LOAD_LEN: usize = 256 + 64 + 4;
const FONT_DEFAULT_LEN: usize = 64;

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObSetInfoClass::FontLoad as u32
        || info_class == ObSetInfoClass::FontSetDefault as u32
}

fn map_err(e: FontError) -> SyscallError {
    match e {
        FontError::InvalidFormat | FontError::UnsupportedVersion => SyscallError::NoSys,
        FontError::CorruptData => SyscallError::Inval,
        FontError::NotFound => SyscallError::NoEnt,
        FontError::AlreadyExists => SyscallError::Exist,
        FontError::IoError => SyscallError::Io,
        FontError::NoMem => SyscallError::NoMem,
    }
}

fn text_field(bytes: &[u8]) -> Option<&str> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    if end == 0 { return None; }
    core::str::from_utf8(&bytes[..end]).ok()
}

pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    if !crate::syscall::is_current_admin() {
        return err_to_u64(SyscallError::Perm);
    }
    let Some(obj) = crate::object::ob_lookup(entry.object_id) else {
        return err_to_u64(SyscallError::BadF);
    };
    if obj.obj_type != crate::object::ObType::Directory && obj.obj_type != crate::object::ObType::Font {
        return err_to_u64(SyscallError::Inval);
    }
    if info_class == ObSetInfoClass::FontLoad as u32 {
        if buf_size < FONT_LOAD_LEN { return err_to_u64(SyscallError::Inval); }
        let mut raw = [0u8; FONT_LOAD_LEN];
        if copy_from_user(&mut raw, buf_ptr).is_err() {
            return err_to_u64(SyscallError::Fault);
        }
        let Some(path) = text_field(&raw[..256]) else {
            return err_to_u64(SyscallError::Inval);
        };
        let Some(name) = text_field(&raw[256..320]) else {
            return err_to_u64(SyscallError::Inval);
        };
        let flags = u32::from_le_bytes([raw[320], raw[321], raw[322], raw[323]]);
        if flags & !1 != 0 { return err_to_u64(SyscallError::Inval); }
        match font_manager::load_from_vfs(path, name, flags & 1 != 0) {
            Ok(_) => 0,
            Err(e) => err_to_u64(map_err(e)),
        }
    } else {
        if buf_size < FONT_DEFAULT_LEN { return err_to_u64(SyscallError::Inval); }
        let mut raw = [0u8; FONT_DEFAULT_LEN];
        if copy_from_user(&mut raw, buf_ptr).is_err() {
            return err_to_u64(SyscallError::Fault);
        }
        let Some(name) = text_field(&raw) else {
            return err_to_u64(SyscallError::Inval);
        };
        match font::set_default_name(name) {
            Ok(()) => {
                let vt = crate::input::active_vt();
                if !crate::input::manager::vt_is_graphics(vt) {
                    crate::input::manager::redraw_vt_shadow(vt);
                }
                0
            }
            Err(e) => err_to_u64(map_err(e)),
        }
    }
}
