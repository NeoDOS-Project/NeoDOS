pub mod async_io;
pub mod crash_dump;
pub mod crc32;
pub mod fat32;
pub(crate) mod fat32_write;
pub mod fsck;
pub mod neofs;
pub mod notify;
pub mod overlay;
pub mod vfs;
pub mod writeback;

// Historical `crate::fs::<name>` paths preserved after grouping NeoFS under
// `fs/neofs/`.
pub use neofs::{btree, freelist, neodos_dir, neodos_io, neodos_v2, snapshot};
