//! `libi18n` — the process-side client for the stateless `i18n.nxl` engine.
//!
//! Phase 1 (#882) covers engine loading, tag canonicalization, catalog views
//! and message lookup for **uncompressed UTF-8 NLTv3**. Compressed and UTF-16
//! tables arrive with the client `Context` and its decode buffers in the next
//! phase; until then `Catalog::open` reports [`Error::Unsupported`].
//!
//! # Fallback
//!
//! When `i18n.nxl` is missing or its table is not ABI-compatible,
//! [`canonical_tag`] falls back to the local [`tag`] parser. The compatibility
//! facade lives in `libneodos::i18n`, which registers the NXL loader and keeps
//! the per-process catalog cache.

#![no_std]

pub mod engine;
pub mod locale;
pub mod tag;

pub use libi18n_abi as abi;

use core::mem::MaybeUninit;
use libi18n_abi::*;

/// Client-side error, richer than the raw `i64` status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// `i18n.nxl` is absent or ABI-incompatible.
    Unavailable,
    /// The requested id/key does not exist.
    NotFound,
    /// Output buffer too small; `needed` bytes are required.
    BufferSmall { needed: usize },
    /// Malformed tag, catalog, profile or arguments.
    Malformed,
    /// The engine does not implement the requested feature.
    Unsupported,
    /// Local tag grammar rejected the input.
    Tag(tag::TagError),
}

fn from_status(status: i64) -> Result<(), Error> {
    match status {
        I18N_OK => Ok(()),
        I18N_NOT_FOUND => Err(Error::NotFound),
        I18N_BUFFER_SMALL => Err(Error::BufferSmall { needed: 0 }),
        I18N_MALFORMED => Err(Error::Malformed),
        I18N_UNSUPPORTED => Err(Error::Unsupported),
        _ => Err(Error::Malformed),
    }
}

/// True when the engine is loaded and its ABI is compatible.
pub fn available() -> bool {
    engine::table().is_some()
}

/// Feature and data version negotiation.
pub fn capabilities() -> Result<I18nCapabilities, Error> {
    let table = engine::table().ok_or(Error::Unavailable)?;
    let mut caps = MaybeUninit::<I18nCapabilities>::zeroed();
    let status = unsafe { (table.capabilities)(caps.as_mut_ptr()) };
    from_status(status)?;
    Ok(unsafe { caps.assume_init() })
}

/// Canonicalize a BCP 47 tag into `out`, returning its byte length.
///
/// Uses the engine when available and the local parser otherwise, so the
/// result is stable across the migration.
pub fn canonical_tag(input: &str, out: &mut [u8; I18N_TAG_MAX]) -> Result<usize, Error> {
    if let Some(table) = engine::table() {
        let mut tag = MaybeUninit::<I18nTag>::zeroed();
        let status = unsafe { (table.tag_parse)(input.as_ptr(), input.len(), tag.as_mut_ptr()) };
        if status == I18N_OK {
            let tag = unsafe { tag.assume_init() };
            let len = tag.len as usize;
            if len > I18N_TAG_MAX {
                return Err(Error::Malformed);
            }
            out[..len].copy_from_slice(&tag.bytes[..len]);
            return Ok(len);
        }
        return from_status(status).map(|()| 0);
    }
    tag::canonicalize(input, out).map_err(Error::Tag)
}

/// Validated, borrowed view over an NLTv3 catalog supplied by the caller.
pub struct Catalog<'a> {
    bytes: &'a [u8],
    view: I18nCatalog,
}

impl<'a> Catalog<'a> {
    /// Validate `bytes` as an uncompressed UTF-8 NLTv3 and bind it to `domain`.
    pub fn open(bytes: &'a [u8], domain: &str) -> Result<Self, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut view = MaybeUninit::<I18nCatalog>::zeroed();
        let status = unsafe {
            (table.catalog_open)(
                bytes.as_ptr(),
                bytes.len(),
                domain.as_ptr(),
                domain.len(),
                view.as_mut_ptr(),
            )
        };
        from_status(status)?;
        Ok(Self {
            bytes,
            view: unsafe { view.assume_init() },
        })
    }

    /// Backing bytes; the view borrows them, so they outlive the catalog.
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Domain recorded by `catalog_open`.
    pub fn domain(&self) -> &[u8] {
        &self.view.domain
    }

    /// Regional-format block, when the catalog carries one.
    pub fn region(&self) -> Option<libnlt::region::Region<'a>> {
        if self.view.region.is_null() || self.view.region_len < 2 {
            return None;
        }
        let bytes = unsafe { core::slice::from_raw_parts(self.view.region, self.view.region_len) };
        libnlt::region::parse(bytes)
    }

    /// Diagnostic metadata.
    pub fn info(&self) -> Result<I18nCatalogInfo, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut info = MaybeUninit::<I18nCatalogInfo>::zeroed();
        let status = unsafe { (table.catalog_info)(&self.view, info.as_mut_ptr()) };
        from_status(status)?;
        Ok(unsafe { info.assume_init() })
    }

    /// Materialize a compressed/UTF-16 NLT into `out` (canonical uncompressed
    /// UTF-8 NLTv3) and open it. `scratch` is used for LZSS decompression and
    /// must not overlap `out`.
    pub fn decode<'d>(
        data: &[u8],
        domain: &str,
        scratch: &mut [u8],
        out: &'d mut [u8],
    ) -> Result<Catalog<'d>, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut needed = 0usize;
        let status = unsafe {
            (table.catalog_decode)(
                data.as_ptr(),
                data.len(),
                scratch.as_mut_ptr(),
                scratch.len(),
                out.as_mut_ptr(),
                out.len(),
                &mut needed,
            )
        };
        if status == I18N_BUFFER_SMALL {
            return Err(Error::BufferSmall { needed });
        }
        from_status(status)?;
        Self::open_normalized(&out[..needed], domain)
    }

    fn open_normalized<'b>(bytes: &'b [u8], domain: &str) -> Result<Catalog<'b>, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut view = MaybeUninit::<I18nCatalog>::zeroed();
        let status = unsafe {
            (table.catalog_open)(
                bytes.as_ptr(),
                bytes.len(),
                domain.as_ptr(),
                domain.len(),
                view.as_mut_ptr(),
            )
        };
        from_status(status)?;
        Ok(Catalog {
            bytes,
            view: unsafe { view.assume_init() },
        })
    }

    /// Select the CLDR plural form of `id` for `n`.
    pub fn get_plural(&self, id: u32, n: u64, out: &mut [u8]) -> Result<usize, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut needed = 0usize;
        let status = unsafe {
            (table.catalog_get_plural)(&self.view, id, n, out.as_mut_ptr(), out.len(), &mut needed)
        };
        if status == I18N_BUFFER_SMALL {
            return Err(Error::BufferSmall { needed });
        }
        from_status(status)?;
        Ok(needed)
    }

    /// Format `id` with typed arguments (`{0}`, `{1:d}`, `{2:x}`).
    pub fn format(&self, id: u32, args: &[Arg], out: &mut [u8]) -> Result<usize, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        if args.len() > MAX_ARGS {
            return Err(Error::Malformed);
        }
        let mut raw = [I18nArg {
            kind: I18N_ARG_STR,
            flags: 0,
            i64_value: 0,
            text: core::ptr::null(),
            text_len: 0,
        }; MAX_ARGS];
        for (slot, arg) in raw.iter_mut().zip(args.iter()) {
            *slot = arg.to_abi();
        }
        let mut needed = 0usize;
        let status = unsafe {
            (table.message_format)(
                &self.view,
                id,
                raw.as_ptr(),
                args.len(),
                out.as_mut_ptr(),
                out.len(),
                &mut needed,
            )
        };
        if status == I18N_BUFFER_SMALL {
            return Err(Error::BufferSmall { needed });
        }
        from_status(status)?;
        Ok(needed)
    }

    /// Format an integer with the region's grouping.
    pub fn format_number(&self, value: i64, out: &mut [u8]) -> Result<usize, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut needed = 0usize;
        let status = unsafe {
            (table.format_number)(&self.view, value, out.as_mut_ptr(), out.len(), &mut needed)
        };
        if status == I18N_BUFFER_SMALL {
            return Err(Error::BufferSmall { needed });
        }
        from_status(status)?;
        Ok(needed)
    }

    /// Format a currency amount in minor units (`10^decimals`).
    pub fn format_currency(
        &self,
        value: i64,
        decimals: u8,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut needed = 0usize;
        let status = unsafe {
            (table.format_currency)(
                &self.view,
                value,
                decimals,
                out.as_mut_ptr(),
                out.len(),
                &mut needed,
            )
        };
        if status == I18N_BUFFER_SMALL {
            return Err(Error::BufferSmall { needed });
        }
        from_status(status)?;
        Ok(needed)
    }

    /// Format a percentage value scaled by `10^decimals`.
    pub fn format_percent(&self, value: i64, decimals: u8, out: &mut [u8]) -> Result<usize, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut needed = 0usize;
        let status = unsafe {
            (table.format_percent)(
                &self.view,
                value,
                decimals,
                out.as_mut_ptr(),
                out.len(),
                &mut needed,
            )
        };
        if status == I18N_BUFFER_SMALL {
            return Err(Error::BufferSmall { needed });
        }
        from_status(status)?;
        Ok(needed)
    }

    /// Format a civil date; `long` selects the long pattern.
    pub fn format_date(
        &self,
        year: i32,
        month: u8,
        day: u8,
        long: bool,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut needed = 0usize;
        let status = unsafe {
            (table.format_date)(
                &self.view,
                year,
                month,
                day,
                long as u8,
                out.as_mut_ptr(),
                out.len(),
                &mut needed,
            )
        };
        if status == I18N_BUFFER_SMALL {
            return Err(Error::BufferSmall { needed });
        }
        from_status(status)?;
        Ok(needed)
    }

    /// Format a civil date with weekday names; 1 = Monday … 7 = Sunday.
    #[allow(clippy::too_many_arguments)]
    pub fn format_date_weekday(
        &self,
        year: i32,
        month: u8,
        day: u8,
        weekday: u8,
        long: bool,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut needed = 0usize;
        let status = unsafe {
            (table.format_date_weekday)(
                &self.view,
                year,
                month,
                day,
                weekday,
                long as u8,
                out.as_mut_ptr(),
                out.len(),
                &mut needed,
            )
        };
        if status == I18N_BUFFER_SMALL {
            return Err(Error::BufferSmall { needed });
        }
        from_status(status)?;
        Ok(needed)
    }

    /// Format a civil time using the region's pattern.
    pub fn format_time(
        &self,
        hour: u8,
        minute: u8,
        second: u8,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut needed = 0usize;
        let status = unsafe {
            (table.format_time)(
                &self.view,
                hour,
                minute,
                second,
                out.as_mut_ptr(),
                out.len(),
                &mut needed,
            )
        };
        if status == I18N_BUFFER_SMALL {
            return Err(Error::BufferSmall { needed });
        }
        from_status(status)?;
        Ok(needed)
    }

    /// Format a measurement unit; `style` is reserved (short).
    pub fn format_unit(
        &self,
        value: i64,
        unit: u32,
        style: u8,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut needed = 0usize;
        let status = unsafe {
            (table.format_unit)(
                &self.view,
                value,
                unit,
                style,
                out.as_mut_ptr(),
                out.len(),
                &mut needed,
            )
        };
        if status == I18N_BUFFER_SMALL {
            return Err(Error::BufferSmall { needed });
        }
        from_status(status)?;
        Ok(needed)
    }

    /// Copy the message for `id` into `out`, returning its byte length.
    pub fn get(&self, id: u32, out: &mut [u8]) -> Result<usize, Error> {
        let table = engine::table().ok_or(Error::Unavailable)?;
        let mut needed = 0usize;
        let ptr = if out.is_empty() {
            core::ptr::null_mut()
        } else {
            out.as_mut_ptr()
        };
        let status = unsafe { (table.catalog_get)(&self.view, id, ptr, out.len(), &mut needed) };
        if status == I18N_BUFFER_SMALL {
            return Err(Error::BufferSmall { needed });
        }
        from_status(status)?;
        if needed > out.len() {
            return Err(Error::Malformed);
        }
        Ok(needed)
    }
}

/// Per-process client state: selected locale, one catalog and a message buffer.
///
/// Deliberately small and `!Sync`; each process owns its context (design §6.4).
/// The catalog borrows the caller's bytes, which must outlive the context.
pub struct Context<'a> {
    locale: [u8; I18N_TAG_MAX],
    locale_len: u8,
    catalog: Option<Catalog<'a>>,
    scratch: [u8; 128],
}

impl<'a> Context<'a> {
    /// Empty context; call [`Context::init`] before `tr`.
    pub const fn new() -> Self {
        Self {
            locale: [0; I18N_TAG_MAX],
            locale_len: 0,
            catalog: None,
            scratch: [0; 128],
        }
    }

    /// Select `locale`, open `bytes` for `domain` and make it the message source.
    pub fn init(&mut self, locale: &str, domain: &str, bytes: &'a [u8]) -> Result<(), Error> {
        self.set_locale(locale)?;
        self.catalog = Some(Catalog::open(bytes, domain)?);
        Ok(())
    }

    /// Canonicalize and store the locale tag.
    pub fn set_locale(&mut self, locale: &str) -> Result<(), Error> {
        let mut buf = [0u8; I18N_TAG_MAX];
        let len = canonical_tag(locale, &mut buf)?;
        self.locale[..len].copy_from_slice(&buf[..len]);
        self.locale_len = len as u8;
        Ok(())
    }

    /// Canonical locale selected for this process (empty before `init`).
    pub fn locale(&self) -> &str {
        core::str::from_utf8(&self.locale[..self.locale_len as usize]).unwrap_or("")
    }

    /// Select the plural form of `id` for `n` into the context buffer.
    pub fn plural(&mut self, id: u32, n: u64) -> Result<&str, Error> {
        let catalog = self.catalog.as_ref().ok_or(Error::Unavailable)?;
        let len = catalog.get_plural(id, n, &mut self.scratch)?;
        core::str::from_utf8(&self.scratch[..len]).map_err(|_| Error::Malformed)
    }

    /// Format `id` with typed arguments into the context buffer.
    pub fn format(&mut self, id: u32, args: &[Arg]) -> Result<&str, Error> {
        let catalog = self.catalog.as_ref().ok_or(Error::Unavailable)?;
        let len = catalog.format(id, args, &mut self.scratch)?;
        core::str::from_utf8(&self.scratch[..len]).map_err(|_| Error::Malformed)
    }

    /// Translate `id` from the open catalog, or from the legacy table when no
    /// catalog is open. The string lives in the context's buffer.
    pub fn tr(&mut self, id: u32) -> Result<&str, Error> {
        if let Some(catalog) = self.catalog.as_ref() {
            let len = catalog.get(id, &mut self.scratch)?;
            return core::str::from_utf8(&self.scratch[..len]).map_err(|_| Error::Malformed);
        }
        Err(Error::Unavailable)
    }
}

impl<'a> Default for Context<'a> {
    fn default() -> Self {
        Self::new()
    }
}

/// Maximum typed arguments accepted by [`Catalog::format`].
pub const MAX_ARGS: usize = 8;

/// Borrowed typed message argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arg<'a> {
    /// UTF-8 string.
    Str(&'a str),
    /// Signed decimal/hex integer.
    I64(i64),
    /// Unsigned decimal/hex integer.
    U64(u64),
}

impl<'a> Arg<'a> {
    fn to_abi(self) -> I18nArg {
        match self {
            Arg::Str(text) => I18nArg {
                kind: I18N_ARG_STR,
                flags: 0,
                i64_value: 0,
                text: text.as_ptr(),
                text_len: text.len(),
            },
            Arg::I64(value) => I18nArg {
                kind: I18N_ARG_I64,
                flags: 0,
                i64_value: value,
                text: core::ptr::null(),
                text_len: 0,
            },
            Arg::U64(value) => I18nArg {
                kind: I18N_ARG_U64,
                flags: 0,
                i64_value: value as i64,
                text: core::ptr::null(),
                text_len: 0,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_tag_falls_back_to_the_local_parser() {
        // Host builds never load the engine, so this exercises the fallback.
        let mut buf = [0u8; I18N_TAG_MAX];
        let n = canonical_tag("pt-br", &mut buf).unwrap();
        assert_eq!(&buf[..n], b"pt-BR");
        assert_eq!(
            canonical_tag("e", &mut buf),
            Err(Error::Tag(tag::TagError::Shape))
        );
    }

    #[test]
    fn engine_is_unavailable_on_host() {
        assert!(!available());
        assert!(matches!(capabilities(), Err(Error::Unavailable)));
        assert_eq!(
            Catalog::open(b"NLT3", "app").err(),
            Some(Error::Unavailable)
        );
        let mut ctx = Context::new();
        assert_eq!(ctx.locale(), "");
        assert_eq!(ctx.tr(1), Err(Error::Unavailable));
        assert_eq!(
            ctx.init("en-us", "app", b"NLT3").err(),
            Some(Error::Unavailable)
        );
    }

    #[test]
    fn fixture_is_a_valid_uncompressed_nltv3() {
        let bytes = include_bytes!("../testdata/hello.nlt");
        let header = libnlt::parse_header(bytes).unwrap();
        assert!(!header.is_compressed() && !header.is_utf16());
        assert_eq!(header.version, libnlt::VERSION_V3);
        let start = header.payload_offset as usize;
        let payload = &bytes[start..start + header.payload_size as usize];
        assert_eq!(libnlt::crc32(payload), header.payload_crc32);
        assert_eq!(
            libnlt::lookup(payload, header.version, header.entry_count, 1),
            Some("i18n-ok")
        );
        assert_eq!(
            libnlt::lookup(payload, header.version, header.entry_count, 2),
            None
        );
    }

    #[test]
    fn status_mapping_covers_every_documented_code() {
        assert_eq!(from_status(I18N_OK), Ok(()));
        assert_eq!(from_status(I18N_NOT_FOUND), Err(Error::NotFound));
        assert_eq!(from_status(I18N_MALFORMED), Err(Error::Malformed));
        assert_eq!(from_status(I18N_UNSUPPORTED), Err(Error::Unsupported));
        assert_eq!(
            from_status(I18N_BUFFER_SMALL),
            Err(Error::BufferSmall { needed: 0 })
        );
        assert_eq!(from_status(-99), Err(Error::Malformed));
    }
}
