#![allow(dead_code)]

use crate::drivers::block::BlockDevice;
use crate::fs::vfs::gpt::{self, GptPartition, MAX_NEODOS_PARTITIONS};

pub const MAX_PARTITIONS: usize = MAX_NEODOS_PARTITIONS;

/// Re-export GPT GUIDs for backward compatibility
pub use crate::fs::vfs::gpt::{PART_TYPE_NEODOS, PART_TYPE_ESP};

#[derive(Clone, Copy, Debug)]
pub struct PartitionInfo {
    pub base_lba: u64,
    pub sector_count: u64,
    pub partition_type: [u8; 16],
}

impl PartitionInfo {
    pub fn new(base_lba: u64, sector_count: u64, partition_type: [u8; 16]) -> Self {
        PartitionInfo { base_lba, sector_count, partition_type }
    }

    /// Convert a GPT range, rejecting an inverted one.
    ///
    /// `end_lba - start_lba` underflowed on a corrupt table (#988); a
    /// partition whose end precedes its start is ignored instead.
    fn from_gpt(p: GptPartition, type_guid: &[u8; 16]) -> Option<Self> {
        p.end_lba.checked_sub(p.start_lba).map(|sector_count| PartitionInfo {
            base_lba: p.start_lba,
            sector_count,
            partition_type: *type_guid,
        })
    }
}

/// Parse GPT and return all partitions matching the given type GUID.
pub fn find_partitions_by_type(
    dev: &mut dyn BlockDevice,
    type_guid: &[u8; 16],
) -> [Option<PartitionInfo>; MAX_PARTITIONS] {
    let last_lba = dev.num_sectors().unwrap_or(0);
    let gpt_parts =
        gpt::parse_gpt_filter(|lba| gpt::read_sector_from_dev(dev, lba), last_lba, type_guid);
    let mut result = [None; MAX_PARTITIONS];
    for (i, part) in gpt_parts.iter().enumerate() {
        if let Some(p) = part {
            result[i] = PartitionInfo::from_gpt(*p, type_guid);
        }
    }
    result
}

pub fn register_partition_tests() {
    crate::test_case!("partition_inverted_gpt_range_is_rejected", {
        let p = GptPartition { start_lba: 4096, end_lba: 2048 };
        crate::test_true!(PartitionInfo::from_gpt(p, &PART_TYPE_NEODOS).is_none());
    });

    crate::test_case!("partition_valid_gpt_range_keeps_count", {
        let p = GptPartition { start_lba: 2048, end_lba: 4096 };
        let info = PartitionInfo::from_gpt(p, &PART_TYPE_NEODOS).unwrap();
        crate::test_eq!(info.base_lba, 2048);
        crate::test_eq!(info.sector_count, 2048);
    });
}
