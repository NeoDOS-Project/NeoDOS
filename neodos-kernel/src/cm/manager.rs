use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;
use lazy_static::lazy_static;

use crate::object::ObId;
use self::super::hive::Hive;

pub const MAX_HIVES: usize = 8;

/// Canonical mount paths of the core system hives. They are mounted at boot
/// and must never be unloaded at runtime (#982).
pub const SYSTEM_MOUNT: &str = "\\Registry\\Machine\\System";
pub const SOFTWARE_MOUNT: &str = "\\Registry\\Machine\\Software";

pub struct HiveMount {
    /// Stable hive identity encoded into every native key id. Unlike a Vec
    /// position this never changes when another hive is unmounted (#982).
    pub id: u32,
    pub name: String,
    pub mount_path: String,
    pub hive: Hive,
    pub ob_id: ObId,
}

impl HiveMount {
    pub fn relative_cell(&self, _encoded_cell: u32) -> Option<u32> {
        Some(_encoded_cell)
    }

    pub fn is_core(&self) -> bool {
        self.mount_path.eq_ignore_ascii_case(SYSTEM_MOUNT)
            || self.mount_path.eq_ignore_ascii_case(SOFTWARE_MOUNT)
            || self.name.eq_ignore_ascii_case("SYSTEM")
            || self.name.eq_ignore_ascii_case("SOFTWARE")
    }
}

/// An atomically reserved hive id and mount path. Reserving before loading
/// closes the duplicate-path / capacity race in `cm_load_hive` (#982).
#[derive(Clone)]
pub struct MountReservation {
    pub id: u32,
    pub mount_path: String,
}

pub struct CmManager {
    pub(crate) hives: Vec<HiveMount>,
    pending: Vec<MountReservation>,
    next_hive_id: u32,
}

impl CmManager {
    pub fn new() -> Self {
        CmManager { hives: Vec::new(), pending: Vec::new(), next_hive_id: 0 }
    }

    fn alloc_hive_id(&mut self) -> u32 {
        let id = self.next_hive_id;
        self.next_hive_id = self.next_hive_id.wrapping_add(1);
        if self.next_hive_id == 0 {
            self.next_hive_id = 1;
        }
        id
    }

    pub fn reserve_mount(&mut self, mount_path: &str) -> Option<MountReservation> {
        if self.hives.len() + self.pending.len() >= MAX_HIVES {
            return None;
        }
        if self.hives.iter().any(|h| h.mount_path == mount_path)
            || self.pending.iter().any(|r| r.mount_path == mount_path)
        {
            return None;
        }
        let id = self.alloc_hive_id();
        let reservation = MountReservation {
            id,
            mount_path: mount_path.to_string(),
        };
        self.pending.push(reservation.clone());
        Some(reservation)
    }

    pub fn cancel_mount(&mut self, reservation: &MountReservation) {
        self.pending.retain(|r| r.id != reservation.id);
    }

    pub fn complete_mount(
        &mut self,
        reservation: MountReservation,
        name: &str,
        hive: Hive,
        ob_id: ObId,
    ) -> Option<u32> {
        let pos = self
            .pending
            .iter()
            .position(|r| r.id == reservation.id && r.mount_path == reservation.mount_path)?;
        self.pending.swap_remove(pos);
        if self.hives.iter().any(|h| h.mount_path == reservation.mount_path) {
            return None;
        }
        let id = reservation.id;
        self.hives.push(HiveMount {
            id,
            name: name.to_string(),
            mount_path: reservation.mount_path,
            hive,
            ob_id,
        });
        Some(id)
    }

    pub fn mount(&mut self, name: &str, mount_path: &str, hive: Hive, ob_id: ObId) -> Option<u32> {
        let reservation = self.reserve_mount(mount_path)?;
        self.complete_mount(reservation, name, hive, ob_id)
    }

    pub fn unmount(&mut self, mount_path: &str) -> bool {
        if let Some(pos) = self.hives.iter().position(|h| h.mount_path == mount_path) {
            if self.hives[pos].is_core() {
                return false;
            }
            self.hives.remove(pos);
            true
        } else {
            false
        }
    }

    pub fn find_hive_by_id(&self, id: u32) -> Option<&HiveMount> {
        self.hives.iter().find(|h| h.id == id)
    }

    pub fn find_hive_by_id_mut(&mut self, id: u32) -> Option<&mut HiveMount> {
        self.hives.iter_mut().find(|h| h.id == id)
    }

    pub fn find_hive_by_key(&self, key_cell: u32) -> Option<(&HiveMount, u32)> {
        for hm in &self.hives {
            if let Some(relative) = hm.relative_cell(key_cell) {
                return Some((hm, relative));
            }
        }
        None
    }

    pub fn find_hive_by_key_mut(&mut self, key_cell: u32) -> Option<(&mut HiveMount, u32)> {
        for hm in &mut self.hives {
            if let Some(relative) = hm.relative_cell(key_cell) {
                return Some((hm, relative));
            }
        }
        None
    }

    pub fn find_hive_by_path(&self, mount_path: &str) -> Option<&HiveMount> {
        self.hives.iter().find(|h| h.mount_path == mount_path)
    }

    pub fn find_hive_by_path_mut(&mut self, mount_path: &str) -> Option<&mut HiveMount> {
        self.hives.iter_mut().find(|h| h.mount_path == mount_path)
    }

    pub fn hive_count(&self) -> usize {
        self.hives.len()
    }
}

lazy_static! {
    pub static ref CM_MANAGER: Mutex<CmManager> = Mutex::new(CmManager::new());
}

pub fn encode_cell(hive_idx: u32, cell_idx: u32) -> u64 {
    ((hive_idx as u64) << 24) | (cell_idx as u64)
}

pub fn decode_cell(native_id: u64) -> (u32, u32) {
    let hive_idx = (native_id >> 24) as u32;
    let cell_idx = (native_id & 0x00FFFFFF) as u32;
    (hive_idx, cell_idx)
}

pub fn find_by_native(native_id: u64) -> Option<(usize, u32)> {
    let (hive_id, cell_idx) = decode_cell(native_id);
    let cm = CM_MANAGER.lock();
    if cm.find_hive_by_id(hive_id).is_some() {
        Some((hive_id as usize, cell_idx))
    } else {
        None
    }
}

pub fn find_by_native_mut(native_id: u64) -> Option<(usize, u32)> {
    let (hive_id, cell_idx) = decode_cell(native_id);
    let cm = CM_MANAGER.lock();
    if cm.find_hive_by_id(hive_id).is_some() {
        drop(cm);
        Some((hive_id as usize, cell_idx))
    } else {
        None
    }
}
