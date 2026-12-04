//! `i18n.nxl` ABI — the single declaration of the table and its types.
//!
//! The engine is stateless: all catalog bytes, output buffers and locale data
//! live in the caller. `libi18n` (the static client) owns loading and caching.
//!
//! Version policy (design §6.7):
//! * `version` must be exactly [`I18N_ABI_VERSION`].
//! * `struct_size` must cover [`I18N_ABI_MIN_SIZE`].
//! * new functions are appended at the end; existing signatures never change.
//!   An incompatible change bumps the version and ships a new NXL.

#![no_std]

/// ABI revision of [`I18nAbiTable`].
pub const I18N_ABI_VERSION: u32 = 1;

/// Maximum canonical BCP 47 tag stored inline.
pub const I18N_TAG_MAX: usize = 64;
/// Maximum application/domain name stored in a catalog view.
pub const I18N_DOMAIN_MAX: usize = 32;

/// `Ok` status.
pub const I18N_OK: i64 = 0;
/// The requested id/key does not exist in the catalog/profile.
pub const I18N_NOT_FOUND: i64 = -2;
/// The output buffer is too small; `out_len` carries the required size.
pub const I18N_BUFFER_SMALL: i64 = -3;
/// Malformed tag, catalog, profile or arguments.
pub const I18N_MALFORMED: i64 = -4;
/// The engine does not implement the requested feature/version.
pub const I18N_UNSUPPORTED: i64 = -5;

/// Canonical locale tag (`language[-Script][-REGION]`, BCP 47 subset).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct I18nTag {
    pub bytes: [u8; I18N_TAG_MAX],
    pub len: u8,
    pub _pad: [u8; 3],
}

/// Parsed tag components; `present` is a bitmask of the fields that exist.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct I18nTagParts {
    pub language: [u8; 8],
    pub script: [u8; 4],
    pub region: [u8; 4],
    pub variants_len: u16,
    pub extensions_len: u16,
    pub present: u32,
}

/// Validated view over an NLTv3 catalog supplied by the caller.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct I18nCatalog {
    pub magic: u32,
    pub abi_version: u16,
    pub format_version: u16,
    pub domain: [u8; I18N_DOMAIN_MAX],
    pub locale: I18nTag,
    pub entry_count: u32,
    pub flags: u32,
    /// NLT language id, needed by CLDR plural selection.
    pub language_id: u32,
    pub _pad0: u32,
    /// Optional regional-format block inside the caller's bytes.
    pub region: *const u8,
    pub region_len: usize,
    /// NLT payload (index + string blob) inside the caller's bytes.
    pub payload: *const u8,
    pub payload_len: usize,
    pub _reserved: [u64; 4],
}

/// One typed message argument (design §6.2, phase 3 subset).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct I18nArg {
    pub kind: u32,
    pub flags: u32,
    pub i64_value: i64,
    pub text: *const u8,
    pub text_len: usize,
}

/// Measurement units accepted by `format_unit`.
pub const I18N_UNIT_METER: u32 = 0;
pub const I18N_UNIT_KILOMETER: u32 = 1;
pub const I18N_UNIT_KILOGRAM: u32 = 2;
pub const I18N_UNIT_GRAM: u32 = 3;
pub const I18N_UNIT_SECOND: u32 = 4;
pub const I18N_UNIT_MINUTE: u32 = 5;
pub const I18N_UNIT_HOUR: u32 = 6;
pub const I18N_UNIT_CELSIUS: u32 = 7;
pub const I18N_UNIT_BYTE: u32 = 8;
pub const I18N_UNIT_KILOBYTE: u32 = 9;

/// Argument kinds for [`I18nArg::kind`].
pub const I18N_ARG_STR: u32 = 0;
pub const I18N_ARG_I64: u32 = 1;
pub const I18N_ARG_U64: u32 = 2;

/// Diagnostic view of a catalog (no pointers into the caller's bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct I18nCatalogInfo {
    pub domain: [u8; I18N_DOMAIN_MAX],
    pub locale: I18nTag,
    pub entry_count: u32,
    pub format_version: u16,
    pub _pad: u16,
}

/// Feature/data version negotiation.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct I18nCapabilities {
    pub abi_version: u32,
    pub cldr_version: u32,
    pub features: u64,
}

/// `i18n_capabilities` feature bits.
pub const I18N_FEATURE_TAG_PARSE: u64 = 1 << 0;
pub const I18N_FEATURE_CATALOG: u64 = 1 << 1;
pub const I18N_FEATURE_PLURAL: u64 = 1 << 2;
pub const I18N_FEATURE_FORMAT_NUMBER: u64 = 1 << 3;
pub const I18N_FEATURE_FORMAT_DATE: u64 = 1 << 4;
pub const I18N_FEATURE_FORMAT_UNIT: u64 = 1 << 5;
pub const I18N_FEATURE_DECODE: u64 = 1 << 6;
pub const I18N_FEATURE_MESSAGE_FORMAT: u64 = 1 << 7;
pub const I18N_FEATURE_FORMAT_NUMBER_IMPL: u64 = 1 << 8;
pub const I18N_FEATURE_FORMAT_DATE_IMPL: u64 = 1 << 9;
pub const I18N_FEATURE_FORMAT_UNIT_IMPL: u64 = 1 << 10;

/// Export table published by `i18n.nxl` at its image base.
///
/// `struct_size` makes additions append-only without reordering. It sits in the
/// padding after `version`, preserving the NXL "version-first" convention.
#[repr(C)]
pub struct I18nAbiTable {
    pub version: u32,
    pub struct_size: u32,
    pub flags: u32,
    pub reserved0: u32,
    pub tag_parse: unsafe extern "C" fn(*const u8, usize, *mut I18nTag) -> i64,
    pub catalog_open:
        unsafe extern "C" fn(*const u8, usize, *const u8, usize, *mut I18nCatalog) -> i64,
    pub catalog_info: unsafe extern "C" fn(*const I18nCatalog, *mut I18nCatalogInfo) -> i64,
    pub catalog_get:
        unsafe extern "C" fn(*const I18nCatalog, u32, *mut u8, usize, *mut usize) -> i64,
    pub capabilities: unsafe extern "C" fn(*mut I18nCapabilities) -> i64,
    /// Materialize a compressed/UTF-16 NLT as canonical uncompressed UTF-8
    /// NLTv3 in `out` (caller-owned), using `scratch` for LZSS.
    pub catalog_decode:
        unsafe extern "C" fn(*const u8, usize, *mut u8, usize, *mut u8, usize, *mut usize) -> i64,
    /// Select the CLDR plural form of `id` for `n`.
    pub catalog_get_plural:
        unsafe extern "C" fn(*const I18nCatalog, u32, u64, *mut u8, usize, *mut usize) -> i64,
    /// Format a message with `[I18nArg]` placeholders (`{0}`, `{1:d}`, `{2:x}`).
    pub message_format: unsafe extern "C" fn(
        *const I18nCatalog,
        u32,
        *const I18nArg,
        usize,
        *mut u8,
        usize,
        *mut usize,
    ) -> i64,
    /// Format an integer using the catalog's regional profile.
    pub format_number:
        unsafe extern "C" fn(*const I18nCatalog, i64, *mut u8, usize, *mut usize) -> i64,
    /// Format a currency amount in minor units (`10^decimals`).
    pub format_currency:
        unsafe extern "C" fn(*const I18nCatalog, i64, u8, *mut u8, usize, *mut usize) -> i64,
    /// Format a percentage value scaled by `10^decimals`.
    pub format_percent:
        unsafe extern "C" fn(*const I18nCatalog, i64, u8, *mut u8, usize, *mut usize) -> i64,
    /// Format a civil date; `style` 0 = short, 1 = long.
    pub format_date: unsafe extern "C" fn(
        *const I18nCatalog,
        i32,
        u8,
        u8,
        u8,
        *mut u8,
        usize,
        *mut usize,
    ) -> i64,
    /// Format a civil time.
    pub format_time:
        unsafe extern "C" fn(*const I18nCatalog, u8, u8, u8, *mut u8, usize, *mut usize) -> i64,
    /// Format a date with weekday names; `weekday` 1 = Monday … 7 = Sunday.
    pub format_date_weekday: unsafe extern "C" fn(
        *const I18nCatalog,
        i32,
        u8,
        u8,
        u8,
        u8,
        *mut u8,
        usize,
        *mut usize,
    ) -> i64,
    /// Format a measurement unit (`I18N_UNIT_*`).
    pub format_unit:
        unsafe extern "C" fn(*const I18nCatalog, i64, u32, u8, *mut u8, usize, *mut usize) -> i64,
    pub _reserved: [u64; 8],
}

/// Bytes of the table that every v1 client may rely on: everything up to the
/// last mandatory function pointer.
pub const I18N_ABI_MIN_SIZE: u32 = core::mem::offset_of!(I18nAbiTable, _reserved) as u32;

/// True when a loaded table can be used by this client.
pub const fn table_compatible(version: u32, struct_size: u32) -> bool {
    version == I18N_ABI_VERSION && struct_size >= I18N_ABI_MIN_SIZE
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    #[test]
    fn version_first_layout_is_stable() {
        assert_eq!(offset_of!(I18nAbiTable, version), 0);
        assert_eq!(offset_of!(I18nAbiTable, struct_size), 4);
        assert_eq!(offset_of!(I18nAbiTable, flags), 8);
        assert_eq!(offset_of!(I18nAbiTable, reserved0), 12);
        // 16 bytes of header keeps every pointer 8-byte aligned.
        assert_eq!(offset_of!(I18nAbiTable, tag_parse), 16);
        assert_eq!(align_of::<I18nAbiTable>(), 8);
    }

    #[test]
    fn minimum_size_covers_every_mandatory_function() {
        assert!(I18N_ABI_MIN_SIZE as usize <= size_of::<I18nAbiTable>());
        assert!(I18N_ABI_MIN_SIZE >= offset_of!(I18nAbiTable, capabilities) as u32 + 8);
        assert!(I18N_ABI_MIN_SIZE >= offset_of!(I18nAbiTable, message_format) as u32 + 8);
        assert!(I18N_ABI_MIN_SIZE >= offset_of!(I18nAbiTable, format_unit) as u32 + 8);
        assert!(I18N_ABI_MIN_SIZE < size_of::<I18nAbiTable>() as u32);
        assert_eq!(I18N_ABI_MIN_SIZE % 8, 0);
    }

    #[test]
    fn compatibility_checks_version_and_size() {
        assert!(table_compatible(I18N_ABI_VERSION, I18N_ABI_MIN_SIZE));
        assert!(table_compatible(
            I18N_ABI_VERSION,
            size_of::<I18nAbiTable>() as u32
        ));
        assert!(!table_compatible(
            I18N_ABI_VERSION + 1,
            size_of::<I18nAbiTable>() as u32
        ));
        assert!(!table_compatible(I18N_ABI_VERSION, I18N_ABI_MIN_SIZE - 1));
    }

    #[test]
    fn tag_and_catalog_views_have_fixed_layouts() {
        assert_eq!(size_of::<I18nTag>(), I18N_TAG_MAX + 4);
        assert_eq!(
            size_of::<I18nCatalogInfo>(),
            I18N_DOMAIN_MAX + I18N_TAG_MAX + 4 + 8
        );
        assert!(size_of::<I18nCatalog>() >= size_of::<I18nTag>());
        assert_eq!(align_of::<I18nCatalog>(), 8);
        assert_eq!(offset_of!(I18nCatalog, payload) % 8, 0);
        assert_eq!(size_of::<I18nArg>(), 32);
        assert_eq!(align_of::<I18nArg>(), 8);
    }
}
