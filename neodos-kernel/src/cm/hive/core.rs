use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::types::{Cell, KeyCell, NULL_CELL, MAX_CELLS};

#[derive(Clone)]
pub struct Hive {
    pub name: String,
    pub(crate) cells: Vec<Option<Cell>>,
    pub(crate) next_alloc_hint: u32,
    pub(crate) count: usize,
    pub(crate) dirty: bool,
    /// Monotonic mutation counter. A flush records it before dropping the lock
    /// and `mark_clean` only clears `dirty` when no write happened during the
    /// flush (#983).
    pub(crate) generation: u64,
}

impl Hive {
    pub fn new(name: &str) -> Self {
        let mut cells = Vec::with_capacity(MAX_CELLS);
        cells.resize(MAX_CELLS, None);
        let mut hive = Hive {
            name: name.to_string(),
            cells,
            next_alloc_hint: 1,
            count: 0,
            dirty: false,
            generation: 0,
        };
        let root = KeyCell::new(name, NULL_CELL);
        hive.cells[0] = Some(Cell::Key(root));
        hive.count = 1;
        hive
    }

    pub fn cell_count(&self) -> usize { self.count }

    pub fn is_dirty(&self) -> bool { self.dirty }

    pub fn generation(&self) -> u64 { self.generation }

    /// Mark the hive clean only if no mutation happened after `generation`
    /// was snapshotted. Returns `true` when the hive is now clean.
    pub fn mark_clean(&mut self, generation: u64) -> bool {
        if self.generation != generation {
            return false;
        }
        self.dirty = false;
        true
    }

    fn bump_generation(&mut self) {
        self.dirty = true;
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn alloc_cell(&mut self, cell: Cell) -> Option<u32> {
        let start = self.next_alloc_hint as usize;
        let len = self.cells.len();
        for offset in 0..len {
            let i = (start + offset) % len;
            if self.cells[i].is_none() {
                self.cells[i] = Some(cell);
                self.count += 1;
                self.bump_generation();
                self.next_alloc_hint = ((i as u32) + 1) % len as u32;
                return Some(i as u32);
            }
        }
        // Fixed-capacity hive: growing past MAX_CELLS made serialized hives
        // unloadable (`deserialize` rejects cell indexes >= MAX_CELLS).
        None
    }

    pub fn free_cell(&mut self, idx: u32) {
        if (idx as usize) >= self.cells.len() { return; }
        if self.cells[idx as usize].is_none() { return; }
        self.cells[idx as usize] = None;
        self.count -= 1;
        self.bump_generation();
    }

    pub(crate) fn slot(&self, idx: u32) -> Option<&Cell> {
        if (idx as usize) >= self.cells.len() { return None; }
        self.cells[idx as usize].as_ref()
    }

    pub(crate) fn slot_mut(&mut self, idx: u32) -> Option<&mut Cell> {
        if (idx as usize) >= self.cells.len() { return None; }
        if self.cells[idx as usize].is_none() { return None; }
        self.bump_generation();
        self.cells[idx as usize].as_mut()
    }

    pub fn root_cell(&self) -> u32 { 0 }
}
