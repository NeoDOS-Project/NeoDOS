//! Internationalization runtime for NeoDOS (Ring 3).
//!
//! This module is the **compatibility facade** over `libi18n`: it keeps the
//! per-process file cache (several app catalogs share one process) but stores
//! each one as canonical NLTv3 and routes lookups, plurals, regions and
//! formatting through the `i18n.nxl` client. `libneodos` registers the NXL
//! loader with `libi18n::engine` during [`i18n_init`], so the client has no
//! syscall dependency of its own (no crate cycle).
//!
//! Format reference: `docs/userland/nlt.md`.

use core::str;
use core::sync::atomic::{AtomicUsize, Ordering};

use libnlt::{self, lang, plural, region, Header};

pub use libi18n::locale::{Locale, Tag};

use crate::{res, syscall};

// ── Limits ─────────────────────────────────────────────────────────────

const MAX_TABLES: usize = 8;
/// Maximum raw `.nlt` file size (payload + optional region/signature blocks).
///
/// Sized to the 8 KiB catalog budget (#576, `docs/design/i18n-nxl-design.md`):
/// the table pool and the four load/format buffers are all `MAX_FILE`-sized,
/// so the static footprint is `(MAX_TABLES + 4) * MAX_FILE`. The largest
/// shipped decoded table is ~5 KiB (`neocfg`), so 8 KiB leaves headroom; the
/// per-binary `.bss` grows to ~96 KiB, still comfortably inside the 1 MiB
/// `MAX_BIN_SIZE` code region for the largest NXEs (`neoget`).
const MAX_FILE: usize = 8192;
const MAX_APP_NAME: usize = 32;
const MAX_LANG: usize = 16;

/// Why a locale table could not be loaded (#576).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadError {
    /// The `.nlt` file / app table was not found.
    NotFound,
    /// The file exists but is not a valid NLT table.
    BadFormat,
    /// The decoded payload exceeds [`MAX_FILE`].
    TooBig,
    /// All [`MAX_TABLES`] slots are occupied.
    TableFull,
    /// Signature verification failed (or a signature was required and absent).
    Unsigned,
    /// Underlying syscall error.
    Io(i64),
}

impl LoadError {
    /// Short human-readable description.
    pub fn as_str(self) -> &'static str {
        match self {
            LoadError::NotFound => "translation table not found",
            LoadError::BadFormat => "invalid NLT table",
            LoadError::TooBig => "translation table too large",
            LoadError::TableFull => "no free translation-table slot",
            LoadError::Unsigned => "translation table signature rejected",
            LoadError::Io(_) => "I/O error loading translation table",
        }
    }
}

/// Runtime table-pool capacity `(max_tables, max_bytes_per_table)` (#576).
///
/// The pool is static; exceeding either limit yields
/// [`LoadError::TableFull`] / [`LoadError::TooBig`].
pub const fn i18n_capacity() -> (usize, usize) {
    (MAX_TABLES, MAX_FILE)
}

const REG_LOCALE_KEY: &str =
    "\\Registry\\Machine\\System\\CurrentControlSet\\Control\\Locale";
const REG_LANG_VALUE: &str = "Language";
const DEFAULT_LANG: &str = "en-US";

/// When the `i18n-signatures` feature is enabled, reject unsigned tables if
/// `i18n-require-signed` (which implies `i18n-signatures`) is also enabled.
/// Off by default so development images keep loading unsigned tables;
/// production images flip `i18n-require-signed` on (#582).
#[cfg(feature = "i18n-signatures")]
const REQUIRE_SIGNED: bool = cfg!(feature = "i18n-require-signed");

/// Development public key embedded in builds that enable `i18n-signatures`.
#[cfg(feature = "i18n-signatures")]
pub const NLT_DEV_PUBLIC_KEY: [u8; 32] = [
    0xA3, 0x16, 0x89, 0xB7, 0x75, 0x2B, 0x7B, 0xEE, 0x2E, 0xDD, 0x66, 0xA2,
    0xD5, 0x48, 0x5C, 0xBE, 0x04, 0x32, 0x0B, 0x39, 0x53, 0x78, 0x41, 0x69,
    0x37, 0x4E, 0xE5, 0x1C, 0xB9, 0x61, 0x89, 0xF8,
];

/// Provisioning hook (#582): release builds can set `NLT_PUBLIC_KEY` to the
/// 64-hex-character Ed25519 public key. Without it the development key is used;
/// an invalid value falls back to the development key instead of panicking at
/// compile time, but `i18n_verify_signature` will then reject release packs.
#[cfg(feature = "i18n-signatures")]
const fn hex_nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => 0xFF,
    }
}

#[cfg(feature = "i18n-signatures")]
const fn key_from_hex(s: &str) -> [u8; 32] {
    let bytes = s.as_bytes();
    if bytes.len() != 64 {
        return NLT_DEV_PUBLIC_KEY;
    }
    let mut out = [0u8; 32];
    let mut i = 0usize;
    while i < 32 {
        let hi = hex_nibble(bytes[i * 2]);
        let lo = hex_nibble(bytes[i * 2 + 1]);
        if hi == 0xFF || lo == 0xFF {
            return NLT_DEV_PUBLIC_KEY;
        }
        out[i] = (hi << 4) | lo;
        i += 1;
    }
    out
}

/// Key used to verify NLT signatures: release provisioning or the dev key.
#[cfg(feature = "i18n-signatures")]
pub const NLT_PUBLIC_KEY: [u8; 32] = match option_env!("NLT_PUBLIC_KEY") {
    Some(hex) => key_from_hex(hex),
    None => NLT_DEV_PUBLIC_KEY,
};

// ── Static state ───────────────────────────────────────────────────────

static mut NLT_NAMES: [[u8; MAX_APP_NAME]; MAX_TABLES] = [[0; MAX_APP_NAME]; MAX_TABLES];
static mut NLT_NAME_LENS: [usize; MAX_TABLES] = [0; MAX_TABLES];
static mut NLT_DATA: [[u8; MAX_FILE]; MAX_TABLES] = [[0; MAX_FILE]; MAX_TABLES];
static mut NLT_DATA_LENS: [usize; MAX_TABLES] = [0; MAX_TABLES];
static mut NLT_COUNT: usize = 0;

static mut LOAD_RAW: [u8; MAX_FILE] = [0; MAX_FILE];
static mut LOAD_SCRATCH: [u8; MAX_FILE] = [0; MAX_FILE];
static mut LOAD_OUT: [u8; MAX_FILE] = [0; MAX_FILE];

/// Canonical NLTv3 of the app catalog for the active **format** locale when it
/// differs from the message language (design §8: language and format are
/// independent). Empty means "use the language catalog for formatting".
static mut FORMAT_NLT: [u8; MAX_FILE] = [0; MAX_FILE];
static mut FORMAT_LEN: usize = 0;

/// One embedded catalog (`.nlt` bytes shipped inside the NXE).
pub struct EmbeddedCatalog {
    pub locale: &'static str,
    pub bytes: &'static [u8],
}

const MAX_EMBEDDED_APPS: usize = 8;
static mut EMBEDDED_APPS: [Option<(&'static str, &'static [EmbeddedCatalog])>; MAX_EMBEDDED_APPS] =
    [None; MAX_EMBEDDED_APPS];
static mut EMBEDDED_COUNT: usize = 0;

/// Register the catalogs embedded in the calling NXE (see
/// [`crate::embed_catalogs!`]). Re-registering an app replaces its table.
pub fn register_embedded(app: &'static str, catalogs: &'static [EmbeddedCatalog]) {
    unsafe {
        let count = *core::ptr::addr_of!(EMBEDDED_COUNT);
        let slots = &mut *core::ptr::addr_of_mut!(EMBEDDED_APPS);
        for slot in slots.iter_mut().take(count) {
            if let Some((name, _)) = slot {
                if *name == app {
                    *slot = Some((app, catalogs));
                    return;
                }
            }
        }
        if count < MAX_EMBEDDED_APPS {
            slots[count] = Some((app, catalogs));
            *core::ptr::addr_of_mut!(EMBEDDED_COUNT) = count + 1;
        }
    }
}

/// Number of apps whose catalogs are embedded in this NXE.
pub fn embedded_catalog_count() -> usize {
    unsafe { *core::ptr::addr_of!(EMBEDDED_COUNT) }
}

/// Number of locales embedded for `app` (0 when the app did not register any).
pub fn embedded_locale_count(app: &str) -> usize {
    embedded_for(app).map(|c| c.len()).unwrap_or(0)
}

fn embedded_for(app: &str) -> Option<&'static [EmbeddedCatalog]> {
    unsafe {
        let count = *core::ptr::addr_of!(EMBEDDED_COUNT);
        let slots = &*core::ptr::addr_of!(EMBEDDED_APPS);
        for slot in slots.iter().take(count) {
            if let Some((name, catalogs)) = slot {
                if *name == app {
                    return Some(catalogs);
                }
            }
        }
    }
    None
}

fn embedded_catalog<'a>(
    catalogs: &'a [EmbeddedCatalog],
    locale: &str,
) -> Option<&'a EmbeddedCatalog> {
    catalogs
        .iter()
        .find(|c| c.locale.eq_ignore_ascii_case(locale))
}

static mut LANG_BUF: [u8; MAX_LANG] = [0; MAX_LANG];
static mut LANG_LEN: usize = 0;
static mut INITIALIZED: bool = false;

// ── Language state ─────────────────────────────────────────────────────

fn lang_str() -> &'static str {
    unsafe {
        if LANG_LEN == 0 {
            return DEFAULT_LANG;
        }
        let s = core::slice::from_raw_parts(core::ptr::addr_of!(LANG_BUF) as *const u8, LANG_LEN);
        str::from_utf8(s).unwrap_or(DEFAULT_LANG)
    }
}

fn set_lang(s: &str) {
    // Locale tags come from the Registry (user-writable). Canonicalize and
    // bound them so a crafted value cannot inject path separators into
    // `Globalization\<tag>\<app>.nlt` or overflow the language buffer.
    let tag = libi18n::locale::Tag::parse(s).unwrap_or_else(|_| {
        libi18n::locale::Tag::parse(DEFAULT_LANG).expect("default locale")
    });
    let bytes = tag.as_bytes();
    if bytes.len() >= MAX_LANG {
        let fallback = libi18n::locale::Tag::parse(DEFAULT_LANG).expect("default locale");
        let bytes = fallback.as_bytes();
        unsafe {
            LANG_BUF[..bytes.len()].copy_from_slice(bytes);
            LANG_LEN = bytes.len();
        }
        return;
    }
    unsafe {
        LANG_BUF[..bytes.len()].copy_from_slice(bytes);
        LANG_LEN = bytes.len();
    }
}

fn active_lang_id() -> u32 {
    lang::lang_to_id(lang_str())
}

// ── Table storage ──────────────────────────────────────────────────────

unsafe fn table_name(idx: usize) -> &'static str {
    let ptr = core::ptr::addr_of!(NLT_NAMES[idx]) as *const u8;
    let s = core::slice::from_raw_parts(ptr, NLT_NAME_LENS[idx]);
    str::from_utf8(s).unwrap_or("")
}

/// Normalized NLTv3 (uncompressed UTF-8 + region block) for `idx`.
unsafe fn table_nlt(idx: usize) -> &'static [u8] {
    let ptr = core::ptr::addr_of!(NLT_DATA[idx]) as *const u8;
    core::slice::from_raw_parts(ptr, NLT_DATA_LENS[idx])
}

/// Open the cached catalog through `libi18n` (None when the engine is absent).
fn table_catalog(idx: usize) -> Option<libi18n::Catalog<'static>> {
    let bytes = unsafe { table_nlt(idx) };
    libi18n::Catalog::open(bytes, "libneodos").ok()
}

fn find_table_idx(app: &str) -> Option<usize> {
    unsafe {
        for i in 0..NLT_COUNT {
            if table_name(i) == app {
                return Some(i);
            }
        }
    }
    None
}

fn put_u16(buf: &mut [u8], off: usize, value: u16) {
    buf[off..off + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

/// Store a decoded table as canonical uncompressed UTF-8 NLTv3 in the next
/// free slot. `libi18n` reads this single representation, so version, entry
/// count, language and region are not duplicated in side arrays.
fn encode_table_into(
    out: &mut [u8],
    header: &Header,
    payload: &[u8],
    region_raw: Option<&[u8]>,
) -> Option<usize> {
    use libnlt::{FLAG_COMPRESSED, FLAG_SIGNED, FLAG_UTF16, HEADER_V3_SIZE, VERSION_V3};

    let region_len = region_raw.map(|r| r.len()).unwrap_or(0);
    let total = HEADER_V3_SIZE + payload.len() + region_len;
    if total > out.len() || total > MAX_FILE {
        return None;
    }

    let out = &mut out[..total];
    out.fill(0);
    put_u32(out, 0, u32::from_le_bytes(*b"NLT3"));
    put_u16(out, 4, VERSION_V3);
    put_u32(out, 8, header.language_id);
    put_u32(out, 12, header.application_id);
    put_u32(out, 16, header.entry_count);
    let flags = header.flags & !(FLAG_COMPRESSED | FLAG_UTF16 | FLAG_SIGNED);
    put_u32(out, 20, flags);
    put_u32(out, 24, HEADER_V3_SIZE as u32);
    put_u32(out, 28, payload.len() as u32);
    put_u32(out, 32, payload.len() as u32);
    put_u32(out, 36, libnlt::crc32(payload));
    let region_offset = if region_len > 0 {
        put_u32(out, 40, (HEADER_V3_SIZE + payload.len()) as u32);
        put_u32(out, 44, region_len as u32);
        HEADER_V3_SIZE + payload.len()
    } else {
        0
    };
    put_u32(out, 48, 0);
    put_u32(out, 52, 0);
    out[HEADER_V3_SIZE..HEADER_V3_SIZE + payload.len()].copy_from_slice(payload);
    if region_len > 0 {
        out[region_offset..region_offset + region_len]
            .copy_from_slice(region_raw.unwrap());
    }
    Some(total)
}

fn store_table(app: &str, header: &Header, payload: &[u8], region_raw: Option<&[u8]>) -> bool {
    let app_bytes = app.as_bytes();
    if app_bytes.len() > MAX_APP_NAME {
        return false;
    }
    unsafe {
        let idx = NLT_COUNT;
        if idx >= MAX_TABLES {
            return false;
        }
        let Some(total) = encode_table_into(&mut NLT_DATA[idx], header, payload, region_raw) else {
            return false;
        };
        NLT_DATA_LENS[idx] = total;
        NLT_NAMES[idx][..app_bytes.len()].copy_from_slice(app_bytes);
        NLT_NAME_LENS[idx] = app_bytes.len();
        NLT_COUNT = idx + 1;
    }
    true
}
/// Read, verify and decode `<locale>/<app>.nlt`, then call `f` with the
/// decoded payload and optional region. All scratch buffers are reused, so the
/// slices are only valid for the duration of `f`.
fn with_decoded_catalog<F, R>(
    app: &str,
    locale: &str,
    f: F,
) -> Result<R, LoadError>
where
    F: FnOnce(&Header, &[u8], Option<&[u8]>) -> R,
{
    let path_buf = build_nlt_path(app, locale).map_err(|_| LoadError::NotFound)?;
    let path_str =
        str::from_utf8(&path_buf.0[..path_buf.1]).map_err(|_| LoadError::BadFormat)?;

    const FS_PREFIX: &str = "\\Global\\FileSystem\\";
    let mut ob_buf = [0u8; 512];
    let ob_bytes = FS_PREFIX.as_bytes();
    let vfs_bytes = path_str.as_bytes();
    let total = ob_bytes.len() + vfs_bytes.len();
    if total >= 510 {
        return Err(LoadError::BadFormat);
    }
    ob_buf[..ob_bytes.len()].copy_from_slice(ob_bytes);
    ob_buf[ob_bytes.len()..total].copy_from_slice(vfs_bytes);
    let ob_path = unsafe { str::from_utf8_unchecked(&ob_buf[..total]) };

    let fd = syscall::sys_ob_open(ob_path, syscall::ob_access::READ).map_err(LoadError::Io)?;
    let n = match syscall::sys_ob_query_info(
        fd,
        syscall::ObInfoClass::ReadContent,
        unsafe { &mut *core::ptr::addr_of_mut!(LOAD_RAW) },
    ) {
        Ok(n) => n,
        Err(e) => {
            let _ = syscall::sys_close(fd);
            return Err(LoadError::Io(e));
        }
    };
    let _ = syscall::sys_close(fd);

    if n > MAX_FILE {
        return Err(LoadError::TooBig);
    }

    let data: &[u8] = unsafe { &LOAD_RAW[..n] };

    // Optional signature verification.
    if !verify_if_signed(data) {
        return Err(LoadError::Unsigned);
    }

    let header = libnlt::parse_header(data).ok_or(LoadError::BadFormat)?;
    let decoded = unsafe {
        libnlt::decode(
            data,
            &mut *core::ptr::addr_of_mut!(LOAD_SCRATCH),
            &mut *core::ptr::addr_of_mut!(LOAD_OUT),
        )
        .ok_or(LoadError::BadFormat)?
    };

    Ok(f(&header, decoded.payload, decoded.region_raw))
}

fn try_load_table(app: &str, locale: &str) -> Result<(), LoadError> {
    let stored = with_decoded_catalog(app, locale, |header, payload, region_raw| {
        store_table(app, header, payload, region_raw)
    })?;
    if stored { Ok(()) } else { Err(LoadError::TableFull) }
}

/// Decode and verify an embedded catalog, then call `f`.
fn with_decoded_embedded<F, R>(data: &[u8], f: F) -> Result<R, LoadError>
where
    F: FnOnce(&Header, &[u8], Option<&[u8]>) -> R,
{
    if !verify_if_signed(data) {
        return Err(LoadError::Unsigned);
    }
    let header = libnlt::parse_header(data).ok_or(LoadError::BadFormat)?;
    let decoded = unsafe {
        libnlt::decode(
            data,
            &mut *core::ptr::addr_of_mut!(LOAD_SCRATCH),
            &mut *core::ptr::addr_of_mut!(LOAD_OUT),
        )
        .ok_or(LoadError::BadFormat)?
    };
    Ok(f(&header, decoded.payload, decoded.region_raw))
}

fn try_load_embedded(app: &str, data: &[u8]) -> Result<(), LoadError> {
    let stored = with_decoded_embedded(data, |header, payload, region_raw| {
        store_table(app, header, payload, region_raw)
    })?;
    if stored { Ok(()) } else { Err(LoadError::TableFull) }
}

/// Load the app catalog for the active format locale into [`FORMAT_NLT`] when
/// it differs from the message language. Best-effort: a missing region pack
/// leaves `FORMAT_LEN == 0` and formatting falls back to the language catalog.
fn try_load_format_table(app: &str, format: &str) {
    unsafe { FORMAT_LEN = 0; }
    if format.is_empty() || format == lang_str() {
        return;
    }
    if let Some(catalogs) = embedded_for(app) {
        if let Some(catalog) = embedded_catalog(catalogs, format) {
            let stored = with_decoded_embedded(catalog.bytes, |header, payload, region_raw| unsafe {
                match encode_table_into(
                    &mut *core::ptr::addr_of_mut!(FORMAT_NLT),
                    header,
                    payload,
                    region_raw,
                ) {
                    Some(n) => {
                        FORMAT_LEN = n;
                        true
                    }
                    None => false,
                }
            });
            if matches!(stored, Ok(true)) {
                return;
            }
            unsafe { FORMAT_LEN = 0; }
        }
    }
    let stored = with_decoded_catalog(app, format, |header, payload, region_raw| unsafe {
        match encode_table_into(
            &mut *core::ptr::addr_of_mut!(FORMAT_NLT),
            header,
            payload,
            region_raw,
        ) {
            Some(n) => {
                FORMAT_LEN = n;
                true
            }
            None => false,
        }
    });
    if !matches!(stored, Ok(true)) {
        unsafe { FORMAT_LEN = 0; }
    }
}
fn build_nlt_path(app: &str, locale: &str) -> Result<([u8; 256], usize), ()> {
    let prefix = b"C:\\NeoDOS\\System\\Globalization\\";
    let sep = b"\\";
    let ext = b".nlt";
    let total = prefix.len() + locale.len() + sep.len() + app.len() + ext.len();
    if total > 255 || locale.len() > 128 || app.len() > 128 {
        return Err(());
    }
    let mut buf = [0u8; 256];
    let mut pos = 0;
    buf[pos..pos + prefix.len()].copy_from_slice(prefix);
    pos += prefix.len();
    buf[pos..pos + locale.len()].copy_from_slice(locale.as_bytes());
    pos += locale.len();
    buf[pos..pos + sep.len()].copy_from_slice(sep);
    pos += sep.len();
    buf[pos..pos + app.len()].copy_from_slice(app.as_bytes());
    pos += app.len();
    buf[pos..pos + ext.len()].copy_from_slice(ext);
    pos += ext.len();
    Ok((buf, pos))
}

// ── Public API ─────────────────────────────────────────────────────────

fn format_sid(bytes: &[u8], len: usize, out: &mut [u8; 48]) -> usize {
    if len < 8 {
        return 0;
    }
    let mut p = 0usize;
    let push = |src: &[u8], out: &mut [u8; 48], p: &mut usize| {
        for &b in src {
            if *p < out.len() {
                out[*p] = b;
                *p += 1;
            }
        }
    };
    push(b"S-", out, &mut p);
    let mut num = [0u8; 20];
    let mut n = num.len();
    let mut v = bytes[0] as u64;
    if v == 0 {
        n -= 1;
        num[n] = b'0';
    }
    while v > 0 {
        n -= 1;
        num[n] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    push(&num[n..], out, &mut p);
    push(b"-", out, &mut p);
    let authority = u64::from_be_bytes([0, 0, bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]]);
    n = num.len();
    v = authority;
    if v == 0 {
        n -= 1;
        num[n] = b'0';
    }
    while v > 0 {
        n -= 1;
        num[n] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    push(&num[n..], out, &mut p);
    let count = (bytes[1] as usize).min((len.saturating_sub(8)) / 4);
    for i in 0..count {
        push(b"-", out, &mut p);
        let sub = u32::from_le_bytes([
            bytes[8 + i * 4],
            bytes[9 + i * 4],
            bytes[10 + i * 4],
            bytes[11 + i * 4],
        ]);
        n = num.len();
        v = sub as u64;
        if v == 0 {
            n -= 1;
            num[n] = b'0';
        }
        while v > 0 {
            n -= 1;
            num[n] = b'0' + (v % 10) as u8;
            v /= 10;
        }
        push(&num[n..], out, &mut p);
    }
    p
}

/// Build `\Registry\User\<SID><suffix>` for the current token.
fn sid_path<'a>(suffix: &str, buf: &'a mut [u8; 256]) -> Option<&'a str> {
    let info = syscall::ob_query_token_info().ok()?;
    let mut sid = [0u8; 48];
    let sid_len = format_sid(&info.sid, info.sid_len as usize, &mut sid);
    if sid_len == 0 {
        return None;
    }
    let prefix = b"\\Registry\\User\\";
    let total = prefix.len() + sid_len + suffix.len();
    if total > buf.len() {
        return None;
    }
    buf[..prefix.len()].copy_from_slice(prefix);
    buf[prefix.len()..prefix.len() + sid_len].copy_from_slice(&sid[..sid_len]);
    buf[prefix.len() + sid_len..total].copy_from_slice(suffix.as_bytes());
    str::from_utf8(&buf[..total]).ok()
}

const USER_SUFFIX: &str = "\\Control Panel\\International";
const APP_SUFFIX: &str = "\\Software\\";

fn read_tag(key: &crate::registry::RegistryKey, name: &str) -> Option<libi18n::locale::Tag> {
    let mut buf = [0u8; MAX_LANG];
    let n = key.query_string(name, &mut buf);
    if n == 0 || n > buf.len() {
        return None;
    }
    libi18n::locale::Tag::parse(str::from_utf8(&buf[..n]).ok()?).ok()
}

/// Read `Language` (or the legacy `Locale` value) plus `Format` from `key`.
fn read_locale(key: &crate::registry::RegistryKey) -> Option<libi18n::locale::Locale> {
    let language = read_tag(key, "Language").or_else(|| read_tag(key, "Locale"))?;
    let format = read_tag(key, "Format").unwrap_or(language);
    Some(libi18n::locale::Locale::from_tags(language, format))
}

fn write_locale(
    key: &crate::registry::RegistryKey,
    language: &libi18n::locale::Tag,
    format: Option<&libi18n::locale::Tag>,
) -> Result<(), i64> {
    key.set_string("Language", language.as_bytes())?;
    match format {
        Some(tag) => key.set_string("Format", tag.as_bytes())?,
        None => {
            let _ = key.delete_value("Format");
        }
    }
    // Drop the legacy value so the new schema is the single source of truth.
    let _ = key.delete_value("Locale");
    let _ = key.flush();
    Ok(())
}

fn clear_locale(key: &crate::registry::RegistryKey) -> Result<(), i64> {
    let _ = key.delete_value("Language");
    let _ = key.delete_value("Format");
    let _ = key.delete_value("Locale");
    let _ = key.flush();
    Ok(())
}

/// Per-user locale preference (`\Registry\User\<SID>\Control Panel\International`).
pub mod user {
    use super::*;

    /// Current user's preference, or `None` when unset/invalid (inherit system).
    pub fn locale() -> Option<libi18n::locale::Locale> {
        let mut buf = [0u8; 256];
        let path = sid_path(USER_SUFFIX, &mut buf)?;
        let key = crate::registry::RegistryKey::open(path).ok()?;
        read_locale(&key)
    }

    /// Persist the current user's language/format (`None` format = language).
    pub fn write(
        language: &libi18n::locale::Tag,
        format: Option<&libi18n::locale::Tag>,
    ) -> Result<(), i64> {
        let mut buf = [0u8; 256];
        let path = sid_path(USER_SUFFIX, &mut buf).ok_or(-1)?;
        let key = crate::registry::RegistryKey::create_tree(path)?;
        write_locale(&key, language, format)
    }

    /// Remove the current user's preference (fall back to the system locale).
    pub fn clear() -> Result<(), i64> {
        let mut buf = [0u8; 256];
        let path = match sid_path(USER_SUFFIX, &mut buf) {
            Some(p) => p,
            None => return Ok(()),
        };
        match crate::registry::RegistryKey::open(path) {
            Ok(key) => clear_locale(&key),
            Err(_) => Ok(()),
        }
    }
}

/// Optional per-app locale preference (design §8.1, priority 2).
pub mod app {
    use super::*;

    fn path<'a>(app: &str, buf: &'a mut [u8; 256]) -> Option<&'a str> {
        if app.is_empty() || app.len() > MAX_APP_NAME || app.contains('\\') || app.contains('/') {
            return None;
        }
        let mut suffix_buf = [0u8; 96];
        let prefix = APP_SUFFIX.as_bytes();
        let mid = b"\\International";
        let app_bytes = app.as_bytes();
        let total = prefix.len() + app_bytes.len() + mid.len();
        if total > suffix_buf.len() {
            return None;
        }
        suffix_buf[..prefix.len()].copy_from_slice(prefix);
        suffix_buf[prefix.len()..prefix.len() + app_bytes.len()].copy_from_slice(app_bytes);
        suffix_buf[prefix.len() + app_bytes.len()..total].copy_from_slice(mid);
        let suffix = str::from_utf8(&suffix_buf[..total]).ok()?;
        sid_path(suffix, buf)
    }

    /// Preference for `app`, or `None` when unset (inherit user/system).
    pub fn locale(app: &str) -> Option<libi18n::locale::Locale> {
        let mut buf = [0u8; 256];
        let path = path(app, &mut buf)?;
        let key = crate::registry::RegistryKey::open(path).ok()?;
        read_locale(&key)
    }

    pub fn write(
        app: &str,
        language: &libi18n::locale::Tag,
        format: Option<&libi18n::locale::Tag>,
    ) -> Result<(), i64> {
        let mut buf = [0u8; 256];
        let path = path(app, &mut buf).ok_or(-1)?;
        let key = crate::registry::RegistryKey::create_tree(path)?;
        write_locale(&key, language, format)
    }

    pub fn clear(app: &str) -> Result<(), i64> {
        let mut buf = [0u8; 256];
        let path = match path(app, &mut buf) {
            Some(p) => p,
            None => return Ok(()),
        };
        match crate::registry::RegistryKey::open(path) {
            Ok(key) => clear_locale(&key),
            Err(_) => Ok(()),
        }
    }
}

/// Where the effective locale came from (design §8.1 precedence).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocaleSource {
    App,
    User,
    System,
}

/// Effective locale: app → user → system (design §8.1).
pub fn effective_locale(app: Option<&str>) -> (libi18n::locale::Locale, LocaleSource) {
    if let Some(name) = app {
        if let Some(locale) = app::locale(name) {
            return (locale, LocaleSource::App);
        }
    }
    if let Some(locale) = user::locale() {
        return (locale, LocaleSource::User);
    }
    (system::locale(), LocaleSource::System)
}

/// Apply the effective locale's message language to this process.
fn apply_effective_language(app: Option<&str>) {
    let (locale, _) = effective_locale(app);
    set_lang(locale.language().as_str());
}

/// Apply the current user's preference, falling back to the system locale when
/// the value is absent. Returns `true` when a user value applied.
pub fn load_user_locale() -> bool {
    let Some(locale) = user::locale() else {
        return false;
    };
    set_lang(locale.language().as_str());
    i18n_reload_all();
    true
}

/// Persist the current user's locale (language only) and apply it.
pub fn set_user_locale(tag: &str) -> Result<(), i64> {
    set_user_locale_with_format(tag, None)
}

/// Persist the current user's language and optional format tag.
pub fn set_user_locale_with_format(tag: &str, format: Option<&str>) -> Result<(), i64> {
    let language = libi18n::locale::Tag::parse(tag).map_err(|_| -1)?;
    let format = match format {
        Some(raw) => Some(libi18n::locale::Tag::parse(raw).map_err(|_| -1)?),
        None => None,
    };
    user::write(&language, format.as_ref())?;
    set_lang(language.as_str());
    i18n_reload_all();
    Ok(())
}

/// Remove the current user's preference and fall back to the system locale.
pub fn clear_user_locale() -> Result<(), i64> {
    user::clear()?;
    apply_effective_language(current_app_name());
    i18n_reload_all();
    Ok(())
}

/// Persist an app-scoped locale for the current user.
pub fn set_app_locale(app: &str, tag: &str, format: Option<&str>) -> Result<(), i64> {
    let language = libi18n::locale::Tag::parse(tag).map_err(|_| -1)?;
    let format = match format {
        Some(raw) => Some(libi18n::locale::Tag::parse(raw).map_err(|_| -1)?),
        None => None,
    };
    app::write(app, &language, format.as_ref())?;
    if current_app_name() == Some(app) {
        set_lang(language.as_str());
        i18n_reload_all();
    }
    Ok(())
}

/// Remove an app-scoped locale for the current user.
pub fn clear_app_locale(app: &str) -> Result<(), i64> {
    app::clear(app)?;
    if current_app_name() == Some(app) {
        apply_effective_language(Some(app));
        i18n_reload_all();
    }
    Ok(())
}

/// Format tag for `app`: app → user → system (language-independent).
fn active_format_for(app: &str) -> libi18n::locale::Tag {
    app::locale(app)
        .or_else(user::locale)
        .map(|locale| *locale.format())
        .unwrap_or_else(|| *system::locale().format())
}

/// Loader handed to `libi18n`: resolve `i18n.nxl` and return its export table.
fn load_i18n_nxl(name: &str, path_buf: &mut [u8]) -> Option<u64> {
    let n = crate::nxl::library_path(name, path_buf)?;
    let path = str::from_utf8(&path_buf[..n]).ok()?;
    crate::loadlib(path).ok()
}

/// Initialise the i18n subsystem and read the active locale from the Registry.
pub fn i18n_init() {
    // libi18n has no syscall dependency: register the NXL loader before any
    // catalog is opened.
    libi18n::engine::set_loader(load_i18n_nxl);
    unsafe {
        if INITIALIZED {
            return;
        }
        INITIALIZED = true;
    }
    if let Ok(key) = crate::registry::RegistryKey::open(REG_LOCALE_KEY) {
        let mut buf = [0u8; 128];
        let n = key.query_string(REG_LANG_VALUE, &mut buf);
        if n > 0 {
            if let Ok(l) = str::from_utf8(&buf[..n]) {
                if !l.is_empty() {
                    set_lang(l);
                }
            }
        }
    }
    unsafe {
        if LANG_LEN == 0 {
            set_lang(DEFAULT_LANG);
        }
    }
    // #92/fase 2b: a per-user preference wins over the system locale; absence
    // keeps the system value already loaded above.
    if let Some(locale) = user::locale() {
        set_lang(locale.language().as_str());
    }
}

/// Current language tag, e.g. `"es-ES"`.
pub fn i18n_language() -> &'static str {
    lang_str()
}

/// Active locale (alias of [`i18n_language`]).
pub fn i18n_active_locale() -> &'static str {
    lang_str()
}

/// Whether the active locale reads right-to-left.
pub fn i18n_is_rtl() -> bool {
    plural::is_rtl(active_lang_id())
}

/// Load the NLT file for `app` under the active language.
///
/// Negotiation chain (#580): exact tag → language-only → canonical tag for the
/// language → `en-US`. Supports NLTv2 and NLTv3 (compressed / UTF-16 / plural /
/// region / signed).
pub fn i18n_load(app: &str) -> Result<(), LoadError> {
    i18n_set_app_name(app);
    // Per-app preference (design §8.1, priority 2) overrides user/system for
    // message lookup. It is applied before the catalog is opened, so the
    // negotiation chain and the format profile use the same tag.
    if let Some(locale) = app::locale(app) {
        let language = locale.language().as_str();
        if language != lang_str() {
            set_lang(language);
        }
    }
    let format = active_format_for(app);
    if find_table_idx(app).is_some() {
        try_load_format_table(app, format.as_str());
        return Ok(());
    }
    let (chain, n) = locale_chain(lang_str());
    // Catalogs embedded in the NXE are the primary source: they travel with
    // the binary and cannot disappear from the image. The VFS remains the
    // fallback for language packs and locales not shipped in the NXE.
    if let Some(catalogs) = embedded_for(app) {
        for locale in chain.iter().take(n) {
            if let Some(catalog) = embedded_catalog(catalogs, locale) {
                if try_load_embedded(app, catalog.bytes).is_ok() {
                    try_load_format_table(app, format.as_str());
                    return Ok(());
                }
            }
        }
    }
    let mut last = LoadError::NotFound;
    let mut i = 0usize;
    while i < n {
        match try_load_table(app, chain[i]) {
            Ok(()) => {
                try_load_format_table(app, format.as_str());
                return Ok(());
            }
            Err(e) => last = e,
        }
        i += 1;
    }
    Err(last)
}

/// Fallback locales for `tag`, most specific first, deduplicated (#580).
///
/// `"es-MX"` → `["es-MX", "es", "es-ES", "en-US"]`.
pub fn locale_chain(tag: &str) -> ([&str; 4], usize) {
    libnlt::lang::fallback_chain(tag)
}

// ── Lookup over the libi18n facade ─────────────────────────────────────
//
// The cached bytes are canonical NLTv3, so the engine opens them without
// decoding. Results are copied into a small ring because the public API
// returns `&'static str`; the next ~16 lookups invalidate older pointers.

const LOOK_SLOTS: usize = 16;
const LOOK_LEN: usize = 512;
static mut LOOK_BUF: [[u8; LOOK_LEN]; LOOK_SLOTS] = [[0; LOOK_LEN]; LOOK_SLOTS];
static LOOK_NEXT: AtomicUsize = AtomicUsize::new(0);

fn look_slot() -> &'static mut [u8] {
    let slot = LOOK_NEXT.fetch_add(1, Ordering::Relaxed) % LOOK_SLOTS;
    unsafe { &mut *core::ptr::addr_of_mut!(LOOK_BUF[slot]) }
}

fn lookup_legacy(idx: usize, id: u32) -> Option<&'static str> {
    let bytes = unsafe { table_nlt(idx) };
    let header = libnlt::parse_header(bytes)?;
    let start = header.payload_offset as usize;
    let payload = bytes.get(start..start + header.payload_size as usize)?;
    libnlt::lookup(payload, header.version, header.entry_count, id)
}

fn lookup_in(idx: usize, id: u32) -> Option<&'static str> {
    if let Some(catalog) = table_catalog(idx) {
        let buf = look_slot();
        if let Ok(n) = catalog.get(id, buf) {
            return str::from_utf8(&buf[..n]).ok();
        }
        return None;
    }
    lookup_legacy(idx, id)
}

fn current_table_idx() -> Option<usize> {
    current_app_name().and_then(find_table_idx)
}

fn current_catalog() -> Option<libi18n::Catalog<'static>> {
    current_table_idx().and_then(table_catalog)
}

/// Catalog used for regional formatting: the format-locale profile when it
/// differs from the message language, otherwise the active app catalog.
fn format_catalog() -> Option<libi18n::Catalog<'static>> {
    unsafe {
        if FORMAT_LEN > 0 {
            if let Ok(catalog) = libi18n::Catalog::open(&FORMAT_NLT[..FORMAT_LEN], "libneodos") {
                return Some(catalog);
            }
        }
    }
    current_catalog()
}

/// Look up `id` in the **current application's** catalog. Returns `None` when
/// missing: IDs are namespaced by app, so there is no global by-ID search.
pub fn i18n_try_get_id(id: u32) -> Option<&'static str> {
    lookup_in(current_table_idx()?, id)
}

/// Look up `id`, falling back to a `#<id>` marker. **Never panics.**
///
/// See `missing_marker` for the marker buffer's lifetime contract.
pub fn i18n_get_id(id: u32) -> &'static str {
    match i18n_try_get_id(id) {
        Some(s) => s,
        None => missing_marker(id),
    }
}

// ── Missing-key markers (#574) ─────────────────────────────────────────
//
// A missing key returns `#<id>` from a small ring of static buffers, so the
// failure is identifiable without grepping ids by hand. The ring index is
// atomic; a returned marker stays valid for the next ~16 misses.

const MARKER_SLOTS: usize = 16;
const MARKER_LEN: usize = 16;

static mut MARKER_BUF: [[u8; MARKER_LEN]; MARKER_SLOTS] = [[0; MARKER_LEN]; MARKER_SLOTS];
static MARKER_NEXT: AtomicUsize = AtomicUsize::new(0);

/// Write `#<id>` into `out`; returns the number of bytes written.
fn write_marker(id: u32, out: &mut [u8]) -> usize {
    let mut tmp = [0u8; 12];
    let mut n = 0usize;
    let mut v = id;
    if v == 0 {
        tmp[0] = b'0';
        n = 1;
    } else {
        while v > 0 && n < tmp.len() {
            tmp[n] = b'0' + (v % 10) as u8;
            v /= 10;
            n += 1;
        }
    }
    let mut pos = 0usize;
    if pos < out.len() {
        out[pos] = b'#';
        pos += 1;
    }
    let mut i = n;
    while i > 0 {
        i -= 1;
        if pos < out.len() {
            out[pos] = tmp[i];
            pos += 1;
        }
    }
    pos
}

/// Return a `#<id>` marker from the shared ring.
fn missing_marker(id: u32) -> &'static str {
    let slot = MARKER_NEXT.fetch_add(1, Ordering::Relaxed) % MARKER_SLOTS;
    unsafe {
        let buf = &mut *core::ptr::addr_of_mut!(MARKER_BUF[slot]);
        let n = write_marker(id, &mut buf[..]);
        str::from_utf8(&buf[..n]).unwrap_or("?")
    }
}

// ── Symbolic key resolution (#578) ─────────────────────────────────────

/// Resolve a symbolic key (`"<app>.<NAME>"`) to its numeric id.
///
/// `const`-evaluable: used by `tr!` inside a `const`, an unknown key is a
/// **compile-time error**.
pub const fn key_id(key: &str) -> u32 {
    libnlt::keys::require(crate::i18n_keymap::NLT_KEYMAP, key)
}

/// Runtime variant of [`key_id`]; `None` for an unknown key.
pub fn try_key_id(key: &str) -> Option<u32> {
    libnlt::keys::find(crate::i18n_keymap::NLT_KEYMAP, key)
}

/// Look up a plural group and select the form for `n`.
///
/// Falls back to a `#<id>` marker when the group is absent.
pub fn i18n_plural(id: u32, n: u64) -> &'static str {
    let Some(idx) = current_table_idx() else {
        return missing_marker(id);
    };
    unsafe {
        if let Some(catalog) = table_catalog(idx) {
            let buf = look_slot();
            if let Ok(len) = catalog.get_plural(id, n, buf) {
                return str::from_utf8(&buf[..len]).unwrap_or("?");
            }
            return missing_marker(id);
        }
        // Fallback when the engine is unavailable: read the canonical NLTv3
        // header and use the shared libnlt selection.
        let bytes = table_nlt(idx);
        let Some(header) = libnlt::parse_header(bytes) else {
            return missing_marker(id);
        };
        let start = header.payload_offset as usize;
        let Some(payload) = bytes.get(start..start + header.payload_size as usize) else {
            return missing_marker(id);
        };
        if let Some((off, flags)) =
            libnlt::find_entry(payload, header.version, header.entry_count, id)
        {
            if flags & libnlt::ENTRY_FLAG_PLURAL != 0 {
                return plural::select(payload, off, header.language_id, n)
                    .unwrap_or_else(|| missing_marker(id));
            }
            return libnlt::str_at(payload, off).unwrap_or_else(|| missing_marker(id));
        }
    }
    missing_marker(id)
}

/// Regional-format block of the current application's catalog.
pub fn i18n_region() -> Option<region::Region<'static>> {
    if let Some(catalog) = format_catalog() {
        if let Some(region) = catalog.region() {
            return Some(region);
        }
    }
    let idx = current_table_idx()?;
    unsafe {
        if let Some(catalog) = table_catalog(idx) {
            return catalog.region();
        }
        let bytes = table_nlt(idx);
        let header = libnlt::parse_header(bytes)?;
        if header.region_size == 0 {
            return None;
        }
        let start = header.region_offset as usize;
        let raw = bytes.get(start..start + header.region_size as usize)?;
        region::parse(raw)
    }
}

// ── Formatting (#575) ──────────────────────────────────────────────────

const FMT_SLOTS: usize = 8;
const FMT_LEN: usize = 256;
static mut FMT_BUF: [[u8; FMT_LEN]; FMT_SLOTS] = [[0; FMT_LEN]; FMT_SLOTS];
static FMT_NEXT: AtomicUsize = AtomicUsize::new(0);

/// Format a translated template into a **caller-owned** buffer (#575).
///
/// Fully reentrant/thread-safe: unlike [`i18n_format`] there is no shared
/// buffer, so the result can be held while formatting others.
pub fn i18n_format_into<'a>(id: u32, args: &[&str], out: &'a mut [u8]) -> &'a str {
    match i18n_try_get_id(id) {
        Some(tmpl) => i18n_format_str_into(tmpl, args, out),
        None => {
            let n = write_marker(id, out);
            str::from_utf8(&out[..n]).unwrap_or("?")
        }
    }
}

/// Format an arbitrary template into a caller-owned buffer (#575).
pub fn i18n_format_str_into<'a>(template: &str, args: &[&str], out: &'a mut [u8]) -> &'a str {
    let n = libnlt::format::format_template(template, args, out);
    str::from_utf8(&out[..n]).unwrap_or("?")
}

fn fmt_ring_slot() -> &'static mut [u8] {
    let slot = FMT_NEXT.fetch_add(1, Ordering::Relaxed) % FMT_SLOTS;
    unsafe {
        let p = core::ptr::addr_of_mut!(FMT_BUF[slot]) as *mut u8;
        core::slice::from_raw_parts_mut(p, FMT_LEN)
    }
}

/// Format a translated template identified by `id` with `{0}`, `{0:d}`, …
///
/// Ring-backed for backwards compatibility; prefer [`i18n_format_into`] when
/// the result must outlive the next call.
pub fn i18n_format(id: u32, args: &[&str]) -> &'static str {
    match i18n_try_get_id(id) {
        Some(template) => i18n_format_str(template, args),
        None => missing_marker(id),
    }
}

/// Format an arbitrary template (`{0}`, `{0:d}`, `{0:x}`, `{0:X}`, `{{`, `}}`).
///
/// Ring-backed; see [`i18n_format_str_into`] for a reentrant form.
pub fn i18n_format_str(template: &str, args: &[&str]) -> &'static str {
    let out = fmt_ring_slot();
    let n = libnlt::format::format_template(template, args, out);
    str::from_utf8(&out[..n]).unwrap_or("?")
}

/// Plural selection + formatting in one call (#579).
pub fn i18n_plural_format(id: u32, n: u64, args: &[&str]) -> &'static str {
    i18n_format_str(i18n_plural(id, n), args)
}

// ── Regional formatting (#579) ─────────────────────────────────────────

/// Neutral profile used when the active catalog has no region block.
///
/// It keeps the historical ISO-like date/time output while funnelling all
/// formatting through `libi18n-core` (no local formatter duplicates).
fn default_region() -> region::Region<'static> {
    region::Region {
        decimal_separator: ".",
        thousands_separator: ",",
        currency_symbol: "",
        date_short: "yyyy-MM-dd",
        date_long: "yyyy-MM-dd",
        time_pattern: "HH:mm:ss",
        time_24h: true,
        currency_before: true,
        group_thousands: true,
        months_long: [""; 12],
        months_short: [""; 12],
        weekdays_long: [""; 7],
        weekdays_short: [""; 7],
        plural_raw: None,
    }
}

fn fallback_str(out: &[u8], len: Result<usize, libi18n_core::Error>) -> &str {
    match len {
        Ok(n) => str::from_utf8(&out[..n]).unwrap_or("?"),
        Err(_) => "?",
    }
}

/// Format an integer with the active region's grouping (#579).
///
/// Falls back to plain decimal when no region block is loaded.
pub fn i18n_format_number(value: i64, out: &mut [u8]) -> &str {
    if let Some(catalog) = format_catalog() {
        if let Ok(n) = catalog.format_number(value, out) {
            return str::from_utf8(&out[..n]).unwrap_or("?");
        }
    }
    let result = libi18n_core::format_number(value, &default_region(), out);
    fallback_str(out, result)
}

/// Format a currency amount (in minor units) using the active region (#579).
pub fn i18n_format_currency(minor_units: i64, out: &mut [u8]) -> &str {
    if let Some(catalog) = format_catalog() {
        if let Ok(n) = catalog.format_currency(minor_units, 2, out) {
            return str::from_utf8(&out[..n]).unwrap_or("?");
        }
    }
    let result = libi18n_core::format_currency(minor_units, 2, &default_region(), out);
    fallback_str(out, result)
}

/// Format a date using the active region's short/long pattern (#579).
pub fn i18n_format_date(year: i32, month: u8, day: u8, long: bool, out: &mut [u8]) -> &str {
    if let Some(catalog) = format_catalog() {
        if let Ok(n) = catalog.format_date(year, month, day, long, out) {
            return str::from_utf8(&out[..n]).unwrap_or("?");
        }
    }
    let result = libi18n_core::format_date(year, month, day, long, &default_region(), out);
    fallback_str(out, result)
}

/// Format a time using the active region's time pattern (#579).
pub fn i18n_format_time(hour: u8, minute: u8, second: u8, out: &mut [u8]) -> &str {
    if let Some(catalog) = format_catalog() {
        if let Ok(n) = catalog.format_time(hour, minute, second, out) {
            return str::from_utf8(&out[..n]).unwrap_or("?");
        }
    }
    let result = libi18n_core::format_time(hour, minute, second, &default_region(), out);
    fallback_str(out, result)
}

/// Reorder a logical line into visual order for the active locale.
pub fn i18n_reorder_visual(input: &str, out: &mut [u8]) -> usize {
    let dir = if i18n_is_rtl() {
        libnlt::bidi::Direction::Rtl
    } else {
        libnlt::bidi::Direction::Ltr
    };
    libnlt::bidi::reorder_visual(input, dir, out)
}

/// Unload the table for `app`.
pub fn i18n_unload(app: &str) {
    if current_app_name() == Some(app) {
        unsafe {
            CURRENT_APP_LEN = 0;
        }
    }
    unsafe {
        let idx = match find_table_idx(app) {
            Some(i) => i,
            None => return,
        };
        for i in idx..NLT_COUNT - 1 {
            NLT_NAMES[i] = NLT_NAMES[i + 1];
            NLT_NAME_LENS[i] = NLT_NAME_LENS[i + 1];
            NLT_DATA[i] = NLT_DATA[i + 1];
            NLT_DATA_LENS[i] = NLT_DATA_LENS[i + 1];
        }
        if NLT_COUNT > 0 {
            NLT_COUNT -= 1;
        }
    }
}

/// Reload all loaded tables (hot language switch).
pub fn i18n_set_language(tag: &str) {
    set_lang(tag);
}

/// Reload all loaded tables (hot language switch).
pub fn i18n_reload_all() {
    let mut current = [0u8; MAX_APP_NAME];
    let current_len;
    unsafe {
        current.copy_from_slice(&*core::ptr::addr_of!(CURRENT_APP));
        current_len = CURRENT_APP_LEN;
        let mut apps: [([u8; MAX_APP_NAME], usize); MAX_TABLES] =
            [([0; MAX_APP_NAME], 0); MAX_TABLES];
        let count = NLT_COUNT;
        for i in 0..count {
            apps[i] = (NLT_NAMES[i], NLT_NAME_LENS[i]);
        }
        NLT_COUNT = 0;

        for i in 0..count {
            let ptr = core::ptr::addr_of!(apps[i].0) as *const u8;
            let name_slice = core::slice::from_raw_parts(ptr, apps[i].1);
            if let Ok(app_name) = str::from_utf8(name_slice) {
                let _ = i18n_load(app_name);
            }
        }
    }
    // `i18n_load` switches the current app; restore the one that was active.
    if current_len > 0 {
        if let Ok(name) = str::from_utf8(&current[..current_len]) {
            i18n_set_app_name(name);
        }
    }
}

/// Number of loaded tables (diagnostics).
pub fn i18n_loaded_count() -> usize {
    unsafe { NLT_COUNT }
}

/// Canonical NLTv3 bytes for a loaded app, for direct `libi18n` use.
pub fn i18n_catalog_nlt(app: &str) -> Option<&'static [u8]> {
    let idx = find_table_idx(app)?;
    Some(unsafe { table_nlt(idx) })
}

/// Whether `app` has a loaded table.
pub fn i18n_is_loaded(app: &str) -> bool {
    find_table_idx(app).is_some()
}

// ── Current app name ───────────────────────────────────────────────────

static mut CURRENT_APP: [u8; MAX_APP_NAME] = [0; MAX_APP_NAME];
static mut CURRENT_APP_LEN: usize = 0;

/// Register the current application name for resource resolution.
pub fn i18n_set_app_name(app: &str) {
    unsafe {
        let bytes = app.as_bytes();
        let len = bytes.len().min(MAX_APP_NAME - 1);
        CURRENT_APP[..len].copy_from_slice(&bytes[..len]);
        CURRENT_APP_LEN = len;
    }
}

/// Current application name, if registered.
pub fn current_app_name() -> Option<&'static str> {
    unsafe {
        if CURRENT_APP_LEN == 0 {
            return None;
        }
        let s = core::slice::from_raw_parts(
            core::ptr::addr_of!(CURRENT_APP) as *const u8,
            CURRENT_APP_LEN,
        );
        str::from_utf8(s).ok()
    }
}

// ── Package resources ──────────────────────────────────────────────────

/// Load the NLT file from the current app's own package resources.
pub fn i18n_load_from_package() -> Result<(), LoadError> {
    let app = current_app_name().ok_or(LoadError::NotFound)?;
    if i18n_is_loaded(app) {
        return Ok(());
    }
    // `res_open_locale` prepends `locale/<lang>/` (and its fallbacks), so
    // pass only the file name `{app}.nlt` here.
    let mut name_buf = [0u8; 160];
    let name_len = app.len() + 4;
    if name_len > name_buf.len() {
        return i18n_load(app);
    }
    name_buf[..app.len()].copy_from_slice(app.as_bytes());
    name_buf[app.len()..name_len].copy_from_slice(b".nlt");
    let locale_path = str::from_utf8(&name_buf[..name_len]).map_err(|_| LoadError::BadFormat)?;

    if let Ok(fd) = res::res_open_locale(app, locale_path) {
        let n = res::res_read_all(fd, unsafe { &mut *core::ptr::addr_of_mut!(LOAD_RAW) })
            .map_err(|_| LoadError::BadFormat)?;
        let _ = syscall::sys_close(fd);
        let data = unsafe { &LOAD_RAW[..n] };
        let header = libnlt::parse_header(data).ok_or(LoadError::BadFormat)?;
        let decoded = unsafe {
            libnlt::decode(
                data,
                &mut *core::ptr::addr_of_mut!(LOAD_SCRATCH),
                &mut *core::ptr::addr_of_mut!(LOAD_OUT),
            )
            .ok_or(LoadError::BadFormat)?
        };
        if store_table(app, &header, decoded.payload, decoded.region_raw) {
            return Ok(());
        }
    }
    i18n_load(app)
}

// ── Available locales (#577) ───────────────────────────────────────────

/// Maximum locales retained.
pub const MAX_LOCALES: usize = 32;
/// Maximum bytes stored per locale tag.
pub const MAX_LOCALE_LEN: usize = 16;

static mut LOCALE_NAMES: [[u8; MAX_LOCALE_LEN]; MAX_LOCALES] =
    [[0; MAX_LOCALE_LEN]; MAX_LOCALES];
static mut LOCALE_NAME_LENS: [usize; MAX_LOCALES] = [0; MAX_LOCALES];
static mut LOCALE_COUNT: usize = 0;
static mut LOCALE_SCANNED: bool = false;

/// Enumerate `C:\System\Locale\` once.
///
/// `sys_ob_enum` is **stateless** — it always returns the first `max` entries,
/// so a single pass with a large-enough buffer is the only correct usage.
/// Looping over it expecting a continuation cursor hangs (this was the bug).
fn scan_locales_once() {
    const LOCALE_PATH: &str = "\\Global\\FileSystem\\C:\\NeoDOS\\System\\Globalization";
    unsafe {
        if LOCALE_SCANNED {
            return;
        }
        LOCALE_SCANNED = true;
        LOCALE_COUNT = 0;

        let mut entries: [syscall::ObEnumEntry; 64] = core::array::from_fn(|_| {
            syscall::ObEnumEntry {
                id: 0,
                obj_type: 0,
                name: [0; 32],
                mode: 0,
                _pad: [0; 2],
                size: 0,
            }
        });
        if let Ok(fd) = syscall::sys_ob_open(LOCALE_PATH, syscall::ob_access::READ) {
            if let Ok(count) = syscall::sys_ob_enum(fd, &mut entries) {
                for e in entries.iter().take(count.min(MAX_LOCALES)) {
                    let name = e.name_str();
                    let len = name.len().min(MAX_LOCALE_LEN - 1);
                    let idx = LOCALE_COUNT;
                    LOCALE_NAMES[idx][..len].copy_from_slice(&name.as_bytes()[..len]);
                    LOCALE_NAME_LENS[idx] = len;
                    LOCALE_COUNT += 1;
                }
            }
            let _ = syscall::sys_close(fd);
        }
    }
}

/// Force the next locale query to re-scan the filesystem.
pub fn i18n_rescan_locales() {
    unsafe {
        LOCALE_SCANNED = false;
        LOCALE_COUNT = 0;
    }
}

/// Number of installed locales found under `C:\System\Locale\`.
pub fn i18n_locale_count() -> usize {
    scan_locales_once();
    unsafe { LOCALE_COUNT }
}

/// Locale tag at `index`, or `None` when out of range.
pub fn i18n_locale_at(index: usize) -> Option<&'static str> {
    scan_locales_once();
    unsafe {
        if index >= LOCALE_COUNT {
            return None;
        }
        let s = core::slice::from_raw_parts(
            core::ptr::addr_of!(LOCALE_NAMES[index]) as *const u8,
            LOCALE_NAME_LENS[index],
        );
        str::from_utf8(s).ok()
    }
}

/// Semicolon-separated list of installed locales.
///
/// Compatibility helper; prefer [`i18n_locale_count`]/[`i18n_locale_at`].
pub fn i18n_available_locales() -> &'static str {
    const CAP: usize = 256;
    static mut LOCALE_RESULT: [u8; CAP] = [0; CAP];
    static mut LOCALE_RESULT_LEN: usize = 0;

    scan_locales_once();
    unsafe {
        let mut pos = 0usize;
        let mut push = |name: &[u8]| {
            if name.is_empty() || pos + name.len() + 1 > CAP {
                return;
            }
            // Deduplicate against the names already in the result.
            let mut start = 0usize;
            while start < pos {
                let end = LOCALE_RESULT[start..pos]
                    .iter()
                    .position(|&b| b == b';')
                    .map(|p| start + p)
                    .unwrap_or(pos);
                if &LOCALE_RESULT[start..end] == name {
                    return;
                }
                start = end + 1;
            }
            if pos > 0 {
                LOCALE_RESULT[pos] = b';';
                pos += 1;
            }
            LOCALE_RESULT[pos..pos + name.len()].copy_from_slice(name);
            pos += name.len();
        };

        // Locales shipped inside the NXE are always available, even when the
        // image does not pack the base catalog tree (embedded catalogs).
        let embedded_count = *core::ptr::addr_of!(EMBEDDED_COUNT);
        let embedded_apps = &*core::ptr::addr_of!(EMBEDDED_APPS);
        for slot in embedded_apps.iter().take(embedded_count) {
            if let Some((_, catalogs)) = slot {
                for catalog in catalogs.iter() {
                    push(catalog.locale.as_bytes());
                }
            }
        }
        // Installed language packs add their locales.
        for i in 0..LOCALE_COUNT {
            push(&LOCALE_NAMES[i][..LOCALE_NAME_LENS[i]]);
        }
        LOCALE_RESULT_LEN = pos;
        if pos == 0 {
            return "";
        }
        let s = core::slice::from_raw_parts(
            core::ptr::addr_of!(LOCALE_RESULT) as *const u8,
            LOCALE_RESULT_LEN,
        );
        str::from_utf8(s).unwrap_or("")
    }
}

/// Alias of [`i18n_available_locales`].
pub fn available_locales() -> &'static str {
    i18n_available_locales()
}

// ── Signature verification (optional) ──────────────────────────────────

/// Verify the signature of a raw NLT file against `public_key`.
#[cfg(feature = "i18n-signatures")]
pub fn i18n_verify_signature(data: &[u8], public_key: &[u8; 32]) -> bool {
    let header = match libnlt::parse_header(data) {
        Some(h) => h,
        None => return false,
    };
    if !header.is_signed() || header.signature_size != 64 {
        return false;
    }
    let sig_start = header.signature_offset as usize;
    let sig_end = sig_start + 64;
    if sig_end > data.len() {
        return false;
    }
    let mut sig = [0u8; 64];
    sig.copy_from_slice(&data[sig_start..sig_end]);
    // The signature covers everything before the signature block.
    libnlt::signature::verify(public_key, &data[..sig_start], &sig)
}

#[cfg(feature = "i18n-signatures")]
fn verify_if_signed(data: &[u8]) -> bool {
    match libnlt::parse_header(data) {
        Some(h) if h.is_signed() => i18n_verify_signature(data, &NLT_PUBLIC_KEY),
        _ => !REQUIRE_SIGNED,
    }
}

#[cfg(not(feature = "i18n-signatures"))]
fn verify_if_signed(_data: &[u8]) -> bool {
    true
}

// ── Translator seam (#581) ─────────────────────────────────────────────

/// UI-agnostic translation seam: resolves a numeric message id.
///
/// The runtime provides [`I18nTranslator`]; host tests and alternate UIs can
/// implement their own table without linking the kernel-facing code.
pub trait Translator {
    /// Resolve `id`; must not panic (return a marker on miss).
    fn tr(&self, id: u32) -> &str;
}

/// Runtime-backed [`Translator`] over [`i18n_get_id`].
pub struct I18nTranslator;

impl Translator for I18nTranslator {
    fn tr(&self, id: u32) -> &str {
        i18n_get_id(id)
    }
}

/// Symbolic-key translation for code that prefers `<app>.<NAME>` keys (#578).
pub struct I18nKeyTranslator;

impl I18nKeyTranslator {
    /// Resolve a symbolic key; returns a marker on miss.
    pub fn tr_key(&self, key: &str) -> &'static str {
        match try_key_id(key) {
            Some(id) => i18n_get_id(id),
            None => "?",
        }
    }
}

/// Ring 3 bindings for the system locale (`\Control\Locale`).
pub mod system {
    use libi18n::locale::{Locale, Tag};

    pub const LOCALE_KEY: &str =
        "\\Registry\\Machine\\System\\CurrentControlSet\\Control\\Locale";
    pub const LANGUAGE_VALUE: &str = "Language";
    pub const FORMAT_VALUE: &str = "Format";

    fn default_tag() -> Tag {
        Tag::parse("en-US").expect("en-US is a valid tag")
    }

    fn read_tag(key: &crate::registry::RegistryKey, name: &str) -> Option<Tag> {
        let mut buf = [0u8; libi18n::abi::I18N_TAG_MAX];
        let len = key.query_string(name, &mut buf);
        if len == 0 || len > buf.len() {
            return None;
        }
        Tag::parse(core::str::from_utf8(&buf[..len]).ok()?).ok()
    }

    /// Current system locale; invalid or missing values fall back to `en-US`.
    pub fn locale() -> Locale {
        let key = crate::registry::RegistryKey::open(LOCALE_KEY).ok();
        let language = key
            .as_ref()
            .and_then(|k| read_tag(k, LANGUAGE_VALUE))
            .unwrap_or_else(default_tag);
        let format = key
            .as_ref()
            .and_then(|k| read_tag(k, FORMAT_VALUE))
            .unwrap_or(language);
        Locale::from_tags(language, format)
    }

    /// Write the system locale; requires administrator rights (Cm ACL).
    pub fn write_system(language: &Tag, format: Option<&Tag>) -> Result<(), i64> {
        let fd = crate::syscall::sys_cm_open_key(LOCALE_KEY)?;
        let result = crate::syscall::sys_cm_set_value(
            fd,
            LANGUAGE_VALUE,
            crate::syscall::REG_SZ,
            language.as_bytes(),
        )
        .and_then(|()| match format {
            Some(tag) => crate::syscall::sys_cm_set_value(
                fd,
                FORMAT_VALUE,
                crate::syscall::REG_SZ,
                tag.as_bytes(),
            ),
            None => Ok(()),
        });
        let _ = crate::syscall::sys_close(fd);
        result
    }
}
