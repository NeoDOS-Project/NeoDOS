//! Frozen NLT string IDs for `neodisk`.
//!
//! Each constant maps to the matching `<app>.<key>` entry in
//! `userbin/neodisk/locale/<lang>.toml`; the numeric ids are a stable ABI.
//! Keeping them in this module lets `main.rs` stay under the 800-line limit.

use libneodos::i18n;

pub const IDS_HELP_USAGE: u32 = i18n::key_id("neodisk.help.usage");
pub const IDS_HELP_INTERACTIVE: u32 = i18n::key_id("neodisk.help.interactive");
pub const IDS_HELP_LIST_PARTITION: u32 = i18n::key_id("neodisk.help.list_partition");
pub const IDS_HELP_JSON_VOLUME: u32 = i18n::key_id("neodisk.help.json_volume");
pub const IDS_HELP_MOUNT_VOLUME: u32 = i18n::key_id("neodisk.help.mount_volume");
pub const IDS_HELP_UNMOUNT_ASSIGN_REMOVE: u32 = i18n::key_id("neodisk.help.unmount_assign_remove");
pub const IDS_HELP_FORMAT_VOLUME: u32 = i18n::key_id("neodisk.help.format_volume");
pub const IDS_HELP_CREATE_PARTITION: u32 = i18n::key_id("neodisk.help.create_partition");
pub const IDS_HELP_DELETE_PARTITION: u32 = i18n::key_id("neodisk.help.delete_partition");
pub const IDS_HEADER_DISKS: u32 = i18n::key_id("neodisk.header.disks");
pub const IDS_HEADER_PARTITIONS: u32 = i18n::key_id("neodisk.header.partitions");
pub const IDS_HEADER_VOLUMES: u32 = i18n::key_id("neodisk.header.volumes");
pub const IDS_HEADER_MOUNTS: u32 = i18n::key_id("neodisk.header.mounts");
pub const IDS_ROW_DISK_PREFIX: u32 = i18n::key_id("neodisk.row.disk_prefix");
pub const IDS_ROW_PARTITION_PREFIX: u32 = i18n::key_id("neodisk.row.partition_prefix");
pub const IDS_ROW_SECTORS: u32 = i18n::key_id("neodisk.row.sectors");
pub const IDS_PARTITION_NONE: u32 = i18n::key_id("neodisk.partition.none");
pub const IDS_DISK_SIZE_MB: u32 = i18n::key_id("neodisk.disk.size_mb");
pub const IDS_PARTITION_DISK: u32 = i18n::key_id("neodisk.partition.disk");
pub const IDS_PARTITION_START: u32 = i18n::key_id("neodisk.partition.start");
pub const IDS_PARTITION_NAME: u32 = i18n::key_id("neodisk.partition.name");
pub const IDS_ERR_SELECT_DISK_FIRST: u32 = i18n::key_id("neodisk.err.select_disk_first");
pub const IDS_STATUS_DISK_SELECTED: u32 = i18n::key_id("neodisk.status.disk_selected");
pub const IDS_MOUNT_AS_PREFIX: u32 = i18n::key_id("neodisk.mount.as_prefix");
pub const IDS_PARTITION_CREATED_PREFIX: u32 = i18n::key_id("neodisk.partition.created_prefix");
pub const IDS_STATUS_DELETED: u32 = i18n::key_id("neodisk.status.deleted");
pub const IDS_ERR_SYSTEM_PARTITION_FORCE: u32 = i18n::key_id("neodisk.err.system_partition_force");
pub const IDS_STATUS_FORMATTED: u32 = i18n::key_id("neodisk.status.formatted");
pub const IDS_ERR_FAT32_UNSUPPORTED: u32 = i18n::key_id("neodisk.err.fat32_unsupported");
pub const IDS_STATUS_UNMOUNTED: u32 = i18n::key_id("neodisk.status.unmounted");
pub const IDS_STATUS_ASSIGNED: u32 = i18n::key_id("neodisk.status.assigned");
pub const IDS_SESSION_BANNER: u32 = i18n::key_id("neodisk.session.banner");
pub const IDS_CONFIRM_PROMPT: u32 = i18n::key_id("neodisk.confirm.prompt");
pub const IDS_CONFIRM_REJECTED: u32 = i18n::key_id("neodisk.confirm.rejected");
pub const IDS_ERR_DESTRUCTIVE_REQUIRES_YES: u32 = i18n::key_id("neodisk.err.destructive_requires_yes");
