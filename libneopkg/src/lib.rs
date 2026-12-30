//! NeoGet package manager engine and NXP/NXI/NXB container library.
//!
//! The crate is `no_std + alloc` and host-testable. The optional `guest`
//! feature adds the Ring 3 backend (Registry package DB, VFS I/O, HTTP(S)
//! downloader) used by `userbin/neoget`.
//!
//! Format references:
//! * `docs/userland/nxp-format.md`
//! * `docs/design/nxp-msi-package-management-design.md`
//! * `docs/architecture/package-manager-arch.md`

#![cfg_attr(not(test), no_std)]
#![cfg_attr(test, allow(clippy::all))]

extern crate alloc;

pub mod bundle;
pub mod crypto;
pub mod engine;
mod engine_ops;
pub mod error;
pub mod fsio;
pub mod index;
pub mod meta;
pub mod nxp;
pub mod repo;
pub mod resolve;
pub mod sig;
pub mod store;
pub mod tlv;
pub mod transaction;
pub mod trust;
pub mod update;
pub mod version;

#[cfg(feature = "guest")]
pub mod guest;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_engine;

pub use bundle::Bundle;
pub use crypto::{
    crc32, decode_key_hex, ed25519_sign, ed25519_verify, hex_decode, hex_encode, key_id,
    public_from_seed, sha256, SHA256_LEN, SIGNATURE_LEN,
};
pub use engine::{
    cache_package_path, cache_path_for, Diagnostic, Engine, FileCheck, FileStatus, InstallOptions,
    InstallReport, PackageInspection, PackageVerifyReport, RemoveReport, UpgradeReport,
};
pub use engine_ops::{PendingUpgrade, RollbackReport};
pub use error::Error;
pub use fsio::{Downloader, FileSystem, MemoryDownloader, MemoryFs, CACHE_DIR};
pub use index::{IndexEntry, RepositoryIndex};
pub use meta::{DepEntry, PackageKind, PackageMeta, Scripts};
pub use nxp::{
    build_into, build_package_into, parse, valid_path, BuildFile, BuildSpec, File, Files, Header,
    Nxp, SignatureBlock, ENTRY_SIZE, FLAG_COMPRESSED, FLAG_SIGNED, FOOTER_SIZE, HEADER_SIZE, MAGIC,
    MAX_ENTRIES, MAX_PATH, SIGNATURE_BLOCK_SIZE,
};
pub use resolve::{resolve, InstalledPkg, ResolvePlan, ResolveRequest};
pub use store::{
    FileRecord, HistoryRecord, MemoryStore, PackageRecord, PackageStore, RepoRecord, REGISTRY_ROOT,
};
pub use trust::TrustStore;
pub use update::{UpdateResult, UpdateStatus};
pub use version::{Comparator, Op, Version, VersionReq};
