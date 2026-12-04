//! `i18n.nxl` — stateless internationalization engine.
//!
//! The engine never owns state: catalog bytes, output buffers and the parsed
//! views all belong to the caller. It only validates and decodes NLTv3.
//! Phase 1 accepts uncompressed UTF-8 NLT (the image default); compressed or
//! UTF-16 tables return `I18N_UNSUPPORTED` until their scratch buffers are
//! part of the ABI.

#![no_std]
#![no_main]

use core::arch::asm;
use libi18n_abi::*;
use libi18n_core as engine_core;

#[no_mangle]
pub extern "C" fn nxl_entry() -> ! {
    loop {
        unsafe {
            asm!("hlt");
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        unsafe {
            asm!("hlt");
        }
    }
}

fn is_alpha(b: u8) -> bool {
    b.is_ascii_alphabetic()
}
fn is_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

unsafe extern "C" fn tag_parse(input: *const u8, len: usize, out: *mut I18nTag) -> i64 {
    if input.is_null() || out.is_null() || len == 0 || len > I18N_TAG_MAX {
        return I18N_MALFORMED;
    }
    let src = unsafe { core::slice::from_raw_parts(input, len) };
    if !src.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'-') {
        return I18N_MALFORMED;
    }
    let mut tag = I18nTag {
        bytes: [0; I18N_TAG_MAX],
        len: 0,
        _pad: [0; 3],
    };
    let mut w = 0usize;
    let mut seg = 0usize;
    let mut singleton = false;
    for part in src.split(|&b| b == b'-') {
        if part.is_empty() {
            return I18N_MALFORMED;
        }
        if seg == 0 {
            if !(2..=8).contains(&part.len()) || !part.iter().all(|&b| is_alpha(b)) {
                return I18N_MALFORMED;
            }
        } else if !singleton && part.len() == 4 && part.iter().all(|&b| is_alpha(b)) {
            // script: Titlecase
        } else if !singleton
            && ((part.len() == 2 && part.iter().all(|&b| is_alpha(b)))
                || (part.len() == 3 && part.iter().all(|&b| b.is_ascii_digit())))
        {
            // region: UPPER
        } else if (1..=8).contains(&part.len()) && part.iter().all(|&b| is_alnum(b)) {
            // variant / extension
        } else {
            return I18N_MALFORMED;
        }
        if w + part.len() > I18N_TAG_MAX {
            return I18N_MALFORMED;
        }
        for (i, &b) in part.iter().enumerate() {
            let c = if seg == 0 {
                b.to_ascii_lowercase()
            } else if part.len() == 4 && part.iter().all(|&x| is_alpha(x)) {
                if i == 0 {
                    b.to_ascii_uppercase()
                } else {
                    b.to_ascii_lowercase()
                }
            } else if part.len() == 2 || part.len() == 3 {
                b.to_ascii_uppercase()
            } else {
                b
            };
            tag.bytes[w] = c;
            w += 1;
        }
        if w < I18N_TAG_MAX {
            tag.bytes[w] = b'-';
            w += 1;
        }
        if part.len() == 1 {
            singleton = true;
        }
        seg += 1;
    }
    if w > 0 {
        w -= 1;
    }
    tag.len = w as u8;
    unsafe { *out = tag };
    I18N_OK
}

unsafe extern "C" fn catalog_open(
    data: *const u8,
    len: usize,
    domain: *const u8,
    domain_len: usize,
    out: *mut I18nCatalog,
) -> i64 {
    if data.is_null() || out.is_null() || len < 8 {
        return I18N_MALFORMED;
    }
    let bytes = unsafe { core::slice::from_raw_parts(data, len) };
    let Some(header) = libnlt::parse_header(bytes) else {
        return I18N_MALFORMED;
    };
    if header.is_compressed() || header.is_utf16() {
        return I18N_UNSUPPORTED;
    }
    if header.payload_offset as usize + header.payload_size as usize > bytes.len() {
        return I18N_MALFORMED;
    }
    let payload = unsafe { data.add(header.payload_offset as usize) };
    let mut cat = I18nCatalog {
        magic: u32::from_le_bytes(*b"I18C"),
        abi_version: I18N_ABI_VERSION as u16,
        format_version: header.version,
        domain: [0; I18N_DOMAIN_MAX],
        locale: I18nTag {
            bytes: [0; I18N_TAG_MAX],
            len: 0,
            _pad: [0; 3],
        },
        entry_count: header.entry_count,
        flags: header.flags,
        language_id: header.language_id,
        _pad0: 0,
        region: if header.region_size > 0 {
            unsafe { data.add(header.region_offset as usize) }
        } else {
            core::ptr::null()
        },
        region_len: header.region_size as usize,
        payload,
        payload_len: header.payload_size as usize,
        _reserved: [0; 4],
    };
    if !domain.is_null() && domain_len > 0 {
        let n = domain_len.min(I18N_DOMAIN_MAX);
        let d = unsafe { core::slice::from_raw_parts(domain, n) };
        cat.domain[..n].copy_from_slice(d);
    }
    unsafe { *out = cat };
    I18N_OK
}

unsafe extern "C" fn catalog_info(cat: *const I18nCatalog, out: *mut I18nCatalogInfo) -> i64 {
    if cat.is_null() || out.is_null() {
        return I18N_MALFORMED;
    }
    let c = unsafe { &*cat };
    if c.magic != u32::from_le_bytes(*b"I18C") {
        return I18N_MALFORMED;
    }
    unsafe {
        *out = I18nCatalogInfo {
            domain: c.domain,
            locale: c.locale,
            entry_count: c.entry_count,
            format_version: c.format_version,
            _pad: 0,
        }
    };
    I18N_OK
}

unsafe extern "C" fn catalog_get(
    cat: *const I18nCatalog,
    id: u32,
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i64 {
    if cat.is_null() {
        return I18N_MALFORMED;
    }
    let c = unsafe { &*cat };
    if c.magic != u32::from_le_bytes(*b"I18C") || c.payload.is_null() {
        return I18N_MALFORMED;
    }
    let payload = unsafe { core::slice::from_raw_parts(c.payload, c.payload_len) };
    let Some(s) = libnlt::lookup(payload, c.format_version, c.entry_count, id) else {
        return I18N_NOT_FOUND;
    };
    let bytes = s.as_bytes();
    if !out_len.is_null() {
        unsafe {
            *out_len = bytes.len();
        }
    }
    if out.is_null() || cap < bytes.len() {
        return I18N_BUFFER_SMALL;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
    }
    I18N_OK
}

fn core_status(err: engine_core::Error, out_len: *mut usize) -> i64 {
    match err {
        engine_core::Error::NotFound => I18N_NOT_FOUND,
        engine_core::Error::BufferSmall { needed } => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = needed;
                }
            }
            I18N_BUFFER_SMALL
        }
        engine_core::Error::Malformed => I18N_MALFORMED,
    }
}

fn put_u32(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

/// Materialize a compressed/UTF-16 NLT as canonical uncompressed UTF-8 NLTv3.
unsafe extern "C" fn catalog_decode(
    data: *const u8,
    len: usize,
    scratch: *mut u8,
    scratch_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i64 {
    if data.is_null() || len < 8 {
        return I18N_MALFORMED;
    }
    let bytes = unsafe { core::slice::from_raw_parts(data, len) };
    let Some(header) = libnlt::parse_header(bytes) else {
        return I18N_MALFORMED;
    };
    let payload_size = header.payload_size as usize;
    let region_size = header.region_size as usize;
    // UTF-16LE can expand by up to 1.5x when rewritten as UTF-8; 2x is a safe
    // upper bound that also covers the index rewrite.
    let Some(max_payload) = payload_size.checked_mul(2) else {
        return I18N_MALFORMED;
    };
    let bound = libnlt::HEADER_V3_SIZE + max_payload + region_size;
    if !out_len.is_null() {
        unsafe {
            *out_len = bound;
        }
    }
    if out.is_null() || out_cap < bound {
        return I18N_BUFFER_SMALL;
    }
    if header.is_compressed() && scratch_len < payload_size {
        return I18N_BUFFER_SMALL;
    }
    let scratch_slice: &mut [u8] = if scratch.is_null() || scratch_len == 0 {
        &mut []
    } else {
        unsafe { core::slice::from_raw_parts_mut(scratch, scratch_len) }
    };
    let out_slice = unsafe { core::slice::from_raw_parts_mut(out, out_cap) };
    let payload_written = {
        let payload_out = &mut out_slice
            [libnlt::HEADER_V3_SIZE..libnlt::HEADER_V3_SIZE + max_payload + region_size];
        match libnlt::decode(bytes, scratch_slice, payload_out) {
            Some(decoded) => decoded.payload.len(),
            _ => return I18N_MALFORMED,
        }
    };

    // Preserve the optional regional block; it is already decoded/validated.
    let (region_offset, region_written) = if region_size > 0 {
        let start = header.region_offset as usize;
        let Some(region) = bytes.get(start..start + region_size) else {
            return I18N_MALFORMED;
        };
        let dst = libnlt::HEADER_V3_SIZE + payload_written;
        out_slice[dst..dst + region_size].copy_from_slice(region);
        (dst as u32, region_size)
    } else {
        (0, 0)
    };

    let flags =
        header.flags & !(libnlt::FLAG_COMPRESSED | libnlt::FLAG_UTF16 | libnlt::FLAG_SIGNED);
    put_u32(out_slice, 0, u32::from_le_bytes(*b"NLT3"));
    out_slice[4..6].copy_from_slice(&libnlt::VERSION_V3.to_le_bytes());
    out_slice[6..8].copy_from_slice(&[0, 0]);
    put_u32(out_slice, 8, header.language_id);
    put_u32(out_slice, 12, header.application_id);
    put_u32(out_slice, 16, header.entry_count);
    put_u32(out_slice, 20, flags);
    put_u32(out_slice, 24, libnlt::HEADER_V3_SIZE as u32);
    put_u32(out_slice, 28, payload_written as u32);
    put_u32(out_slice, 32, payload_written as u32);
    put_u32(
        out_slice,
        36,
        libnlt::crc32(&out_slice[libnlt::HEADER_V3_SIZE..libnlt::HEADER_V3_SIZE + payload_written]),
    );
    put_u32(out_slice, 40, region_offset);
    put_u32(out_slice, 44, region_written as u32);
    put_u32(out_slice, 48, 0);
    put_u32(out_slice, 52, 0);
    out_slice[56..64].fill(0);
    if !out_len.is_null() {
        unsafe { *out_len = libnlt::HEADER_V3_SIZE + payload_written + region_written };
    }
    I18N_OK
}

unsafe extern "C" fn catalog_get_plural(
    cat: *const I18nCatalog,
    id: u32,
    n: u64,
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i64 {
    if cat.is_null() || out.is_null() {
        return I18N_MALFORMED;
    }
    let c = unsafe { &*cat };
    if c.magic != u32::from_le_bytes(*b"I18C") || c.payload.is_null() {
        return I18N_MALFORMED;
    }
    let payload = unsafe { core::slice::from_raw_parts(c.payload, c.payload_len) };
    let out_slice = unsafe { core::slice::from_raw_parts_mut(out, cap) };
    let region = region_of(c);
    match engine_core::plural(
        payload,
        c.format_version,
        c.entry_count,
        c.language_id,
        id,
        n,
        region.as_ref(),
        out_slice,
    ) {
        Ok(len) => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = len;
                }
            }
            I18N_OK
        }
        Err(err) => core_status(err, out_len),
    }
}

unsafe extern "C" fn message_format(
    cat: *const I18nCatalog,
    id: u32,
    args: *const I18nArg,
    argc: usize,
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i64 {
    if cat.is_null() || out.is_null() || (argc > 0 && args.is_null()) {
        return I18N_MALFORMED;
    }
    let c = unsafe { &*cat };
    if c.magic != u32::from_le_bytes(*b"I18C") || c.payload.is_null() {
        return I18N_MALFORMED;
    }
    let payload = unsafe { core::slice::from_raw_parts(c.payload, c.payload_len) };
    let args_slice = if argc == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(args, argc) }
    };
    let out_slice = unsafe { core::slice::from_raw_parts_mut(out, cap) };
    match engine_core::format(
        payload,
        c.format_version,
        c.entry_count,
        id,
        args_slice,
        out_slice,
    ) {
        Ok(len) => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = len;
                }
            }
            I18N_OK
        }
        Err(err) => core_status(err, out_len),
    }
}

fn region_of(c: &I18nCatalog) -> Option<libnlt::region::Region<'_>> {
    if c.region.is_null() || c.region_len < 2 {
        return None;
    }
    let bytes = unsafe { core::slice::from_raw_parts(c.region, c.region_len) };
    libnlt::region::parse(bytes)
}

unsafe extern "C" fn format_number(
    cat: *const I18nCatalog,
    value: i64,
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i64 {
    if cat.is_null() || out.is_null() {
        return I18N_MALFORMED;
    }
    let c = unsafe { &*cat };
    let Some(region) = region_of(c) else {
        return I18N_UNSUPPORTED;
    };
    let out_slice = unsafe { core::slice::from_raw_parts_mut(out, cap) };
    match engine_core::format_number(value, &region, out_slice) {
        Ok(len) => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = len;
                }
            }
            I18N_OK
        }
        Err(err) => core_status(err, out_len),
    }
}

unsafe extern "C" fn format_currency(
    cat: *const I18nCatalog,
    value: i64,
    decimals: u8,
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i64 {
    if cat.is_null() || out.is_null() {
        return I18N_MALFORMED;
    }
    let c = unsafe { &*cat };
    let Some(region) = region_of(c) else {
        return I18N_UNSUPPORTED;
    };
    let out_slice = unsafe { core::slice::from_raw_parts_mut(out, cap) };
    match engine_core::format_currency(value, decimals, &region, out_slice) {
        Ok(len) => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = len;
                }
            }
            I18N_OK
        }
        Err(err) => core_status(err, out_len),
    }
}

unsafe extern "C" fn format_percent(
    cat: *const I18nCatalog,
    value: i64,
    decimals: u8,
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i64 {
    if cat.is_null() || out.is_null() {
        return I18N_MALFORMED;
    }
    let c = unsafe { &*cat };
    let Some(region) = region_of(c) else {
        return I18N_UNSUPPORTED;
    };
    let out_slice = unsafe { core::slice::from_raw_parts_mut(out, cap) };
    match engine_core::format_percent(value, decimals, &region, out_slice) {
        Ok(len) => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = len;
                }
            }
            I18N_OK
        }
        Err(err) => core_status(err, out_len),
    }
}

unsafe extern "C" fn format_date(
    cat: *const I18nCatalog,
    year: i32,
    month: u8,
    day: u8,
    style: u8,
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i64 {
    if cat.is_null() || out.is_null() {
        return I18N_MALFORMED;
    }
    let c = unsafe { &*cat };
    let Some(region) = region_of(c) else {
        return I18N_UNSUPPORTED;
    };
    let out_slice = unsafe { core::slice::from_raw_parts_mut(out, cap) };
    match engine_core::format_date(year, month, day, style != 0, &region, out_slice) {
        Ok(len) => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = len;
                }
            }
            I18N_OK
        }
        Err(err) => core_status(err, out_len),
    }
}

unsafe extern "C" fn format_date_weekday(
    cat: *const I18nCatalog,
    year: i32,
    month: u8,
    day: u8,
    weekday: u8,
    style: u8,
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i64 {
    if cat.is_null() || out.is_null() {
        return I18N_MALFORMED;
    }
    let c = unsafe { &*cat };
    let Some(region) = region_of(c) else {
        return I18N_UNSUPPORTED;
    };
    let out_slice = unsafe { core::slice::from_raw_parts_mut(out, cap) };
    match engine_core::format_date_weekday(
        year,
        month,
        day,
        weekday,
        style != 0,
        &region,
        out_slice,
    ) {
        Ok(len) => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = len;
                }
            }
            I18N_OK
        }
        Err(err) => core_status(err, out_len),
    }
}

unsafe extern "C" fn format_time(
    cat: *const I18nCatalog,
    hour: u8,
    minute: u8,
    second: u8,
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i64 {
    if cat.is_null() || out.is_null() {
        return I18N_MALFORMED;
    }
    let c = unsafe { &*cat };
    let Some(region) = region_of(c) else {
        return I18N_UNSUPPORTED;
    };
    let out_slice = unsafe { core::slice::from_raw_parts_mut(out, cap) };
    match engine_core::format_time(hour, minute, second, &region, out_slice) {
        Ok(len) => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = len;
                }
            }
            I18N_OK
        }
        Err(err) => core_status(err, out_len),
    }
}

unsafe extern "C" fn format_unit(
    cat: *const I18nCatalog,
    value: i64,
    unit: u32,
    style: u8,
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i64 {
    if cat.is_null() || out.is_null() {
        return I18N_MALFORMED;
    }
    let c = unsafe { &*cat };
    let Some(region) = region_of(c) else {
        return I18N_UNSUPPORTED;
    };
    let out_slice = unsafe { core::slice::from_raw_parts_mut(out, cap) };
    match engine_core::format_unit(value, unit, style, &region, out_slice) {
        Ok(len) => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = len;
                }
            }
            I18N_OK
        }
        Err(err) => core_status(err, out_len),
    }
}

unsafe extern "C" fn capabilities(out: *mut I18nCapabilities) -> i64 {
    if out.is_null() {
        return I18N_MALFORMED;
    }
    unsafe {
        *out = I18nCapabilities {
            abi_version: I18N_ABI_VERSION,
            cldr_version: 0,
            features: I18N_FEATURE_TAG_PARSE
                | I18N_FEATURE_CATALOG
                | I18N_FEATURE_PLURAL
                | I18N_FEATURE_MESSAGE_FORMAT
                | I18N_FEATURE_DECODE
                | I18N_FEATURE_FORMAT_NUMBER_IMPL
                | I18N_FEATURE_FORMAT_DATE_IMPL
                | I18N_FEATURE_FORMAT_UNIT_IMPL,
        }
    };
    I18N_OK
}

#[no_mangle]
#[link_section = ".export_table"]
pub static I18N_EXPORT_TABLE: I18nAbiTable = I18nAbiTable {
    version: I18N_ABI_VERSION,
    struct_size: core::mem::size_of::<I18nAbiTable>() as u32,
    flags: 0,
    reserved0: 0,
    tag_parse,
    catalog_open,
    catalog_info,
    catalog_get,
    capabilities,
    catalog_decode,
    catalog_get_plural,
    message_format,
    format_number,
    format_currency,
    format_percent,
    format_date,
    format_date_weekday,
    format_time,
    format_unit,
    _reserved: [0; 8],
};
