//! Ob query — font metrics and glyph bitmap (`\Font\<name>`).

use alloc::vec::Vec;
use crate::font::{self, FontMetricsInfo};
use crate::object::types::ObInfoClass;
use crate::syscall::{copy_from_user, copy_to_user, err_to_u64, SyscallError};

#[repr(C)]
#[derive(Clone, Copy)]
struct FontGlyphQuery {
    codepoint: u32,
    buf_size: u32,
    _pad: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FontGlyphResult {
    width: u32,
    height: u32,
    row_stride: u32,
    data_size: u32,
}

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObInfoClass::FontMetrics as u32
        || info_class == ObInfoClass::FontGlyph as u32
}

fn font_object(entry: crate::handle::HandleEntry) -> Result<u32, SyscallError> {
    let obj = crate::object::ob_lookup(entry.object_id).ok_or(SyscallError::BadF)?;
    if obj.obj_type != crate::object::ObType::Font {
        return Err(SyscallError::Inval);
    }
    let token = crate::security::current_token();
    if entry.access & crate::security::acl::ACCESS_READ == 0
        || !crate::object::ob_check_access(entry.object_id, &token, crate::security::acl::ACCESS_READ)
    {
        return Err(SyscallError::Acces);
    }
    Ok(obj.native_id as u32)
}

pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    let font_id = match font_object(entry) {
        Ok(id) => id,
        Err(e) => return err_to_u64(e),
    };
    if info_class == ObInfoClass::FontMetrics as u32 {
        let sz = core::mem::size_of::<FontMetricsInfo>();
        if buf_size < sz { return err_to_u64(SyscallError::Inval); }
        let Some(metrics) = font::metrics(font_id) else {
            return err_to_u64(SyscallError::Inval);
        };
        let bytes = unsafe {
            core::slice::from_raw_parts(&metrics as *const FontMetricsInfo as *const u8, sz)
        };
        if copy_to_user(buf_ptr, bytes).is_err() {
            return err_to_u64(SyscallError::Fault);
        }
        return sz as u64;
    }
    if buf_size < core::mem::size_of::<FontGlyphQuery>() {
        return err_to_u64(SyscallError::Inval);
    }
    let mut raw = [0u8; 16];
    if copy_from_user(&mut raw, buf_ptr).is_err() {
        return err_to_u64(SyscallError::Fault);
    }
    let q: FontGlyphQuery = unsafe { core::ptr::read_unaligned(raw.as_ptr() as *const _) };
    if q.buf_size < 16 || (q.buf_size as usize) > buf_size {
        return err_to_u64(SyscallError::Inval);
    }
    let Some(g) = font::glyph_data(font_id, q.codepoint) else {
        return err_to_u64(SyscallError::NoEnt);
    };
    let data_size = (g.row_stride as usize) * (g.height as usize);
    let cap = q.buf_size as usize;
    if cap < 16 + data_size {
        return err_to_u64(SyscallError::Inval);
    }
    let mut out: Vec<u8> = Vec::with_capacity(16 + data_size);
    let res = FontGlyphResult {
        width: g.width,
        height: g.height,
        row_stride: g.row_stride,
        data_size: data_size as u32,
    };
    let hdr = unsafe {
        core::slice::from_raw_parts(&res as *const FontGlyphResult as *const u8, 16)
    };
    out.extend_from_slice(hdr);
    out.extend_from_slice(g.data);
    if copy_to_user(buf_ptr, &out).is_err() {
        return err_to_u64(SyscallError::Fault);
    }
    out.len() as u64
}
