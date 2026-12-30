//! Authoritative per-process user-stack ownership table.
//!
//! Stack placement is keyed by ownership state, never by `thread_count`:
//! `Free -> Reserved -> Active -> Releasing -> Free`. A region is returned to
//! `Free` only after the owning thread is quiescent on every CPU, and only the
//! owner transaction can release a generation. Region 0 is the legacy process
//! stack; regions 1.. live in the fixed disjoint arena in `paging.rs`.

use crate::arch::x64::paging::{
    MAX_USER_STACK_REGIONS, USER_STACK_SIZE,
    USER_THREAD_STACK_GUARD, USER_THREAD_STACK_SIZE, PAGE_4K,
};

pub const NO_STACK_ID: u16 = u16::MAX;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StackState {
    Free,
    Reserved,
    Active,
    Releasing,
}

#[derive(Clone, Copy)]
pub struct StackRegion {
    pub usable_base: u64,
    pub usable_top: u64,
    pub guard_base: u64,
    pub state: StackState,
    pub owner_tid: u32,
    pub generation: u32,
    pub mapped: bool,
}

impl StackRegion {
    pub const fn empty() -> Self {
        Self {
            usable_base: 0,
            usable_top: 0,
            guard_base: 0,
            state: StackState::Free,
            owner_tid: 0,
            generation: 0,
            mapped: false,
        }
    }

    pub fn contains(&self, addr: u64) -> bool {
        self.state != StackState::Free
            && addr >= self.usable_base
            && addr < self.usable_top
    }
}

#[derive(Clone, Copy)]
pub struct UserStackTable {
    regions: [StackRegion; MAX_USER_STACK_REGIONS],
}

impl UserStackTable {
    pub const fn empty() -> Self {
        Self { regions: [StackRegion::empty(); MAX_USER_STACK_REGIONS] }
    }

    /// Initial process table: region 0 owns the fixed `USER_STACK_TOP` stack
    /// window and stays active until that initial thread is quiescent.
    /// Additional regions are disjoint fixed arena slots independent of
    /// `thread_count`.
    pub fn for_process(slot_idx: Option<u8>) -> Self {
        let mut t = Self::empty();
        if let Some(slot) = slot_idx {
            let top = crate::arch::x64::paging::user_slot_stack_top(slot);
            let guard = top - USER_STACK_SIZE;
            t.regions[0] = StackRegion {
                usable_base: guard + PAGE_4K,
                usable_top: top,
                guard_base: guard,
                state: StackState::Active,
                owner_tid: 0,
                generation: 1,
                mapped: true,
            };
        }
        // Precompute arena geometry for every additional region so ownership
        // and guards are fixed even before mapping.
        for id in 1..MAX_USER_STACK_REGIONS {
            let guard = crate::arch::x64::paging::thread_stack_arena_base_region(id - 1);
            t.regions[id] = StackRegion {
                usable_base: guard + USER_THREAD_STACK_GUARD,
                usable_top: guard + USER_THREAD_STACK_GUARD + USER_THREAD_STACK_SIZE,
                guard_base: guard,
                state: StackState::Free,
                owner_tid: 0,
                generation: 0,
                mapped: false,
            };
        }
        t
    }

    pub fn reset_free(&mut self) {
        for r in self.regions.iter_mut() {
            r.state = StackState::Free;
            r.owner_tid = 0;
        }
    }

    pub fn set_initial_owner(&mut self, tid: u32) {
        if self.regions[0].state == StackState::Active {
            self.regions[0].owner_tid = tid;
        }
    }

    pub fn region(&self, id: usize) -> Option<StackRegion> {
        self.regions.get(id).copied()
    }

    pub fn region_mut(&mut self, id: u16) -> Option<&mut StackRegion> {
        self.regions.get_mut(id as usize)
    }

    pub fn regions(&self) -> &[StackRegion] {
        &self.regions
    }

    pub fn free_count(&self) -> usize {
        self.regions.iter().filter(|r| r.state == StackState::Free).count()
    }

    pub fn active_count(&self) -> usize {
        self.regions.iter().filter(|r| r.state == StackState::Active).count()
    }

    /// Reserve a unique region for `tid` (independent of active count).
    /// Region 0 first if free, else the first free arena region.
    pub fn reserve(&mut self, tid: u32) -> Option<(u16, StackRegion)> {
        // Skip slots without geometry (region 0 when the process owns no user
        // slot) instead of failing while a valid arena region is still free.
        let idx = self.regions.iter().position(|r| {
            r.state == StackState::Free && r.usable_base != 0 && r.usable_top > r.usable_base
        })?;
        let r = &mut self.regions[idx];
        r.state = StackState::Reserved;
        r.owner_tid = tid;
        r.generation = r.generation.wrapping_add(1).max(1);
        Some((idx as u16, *r))
    }

    pub fn mark_mapped(&mut self, id: u16) {
        if let Some(r) = self.regions.get_mut(id as usize) {
            r.mapped = true;
        }
    }

    /// Commit a reservation to Active, matching owner and generation.
    pub fn activate(&mut self, id: u16, tid: u32, generation: u32) -> bool {
        let Some(r) = self.regions.get_mut(id as usize) else { return false; };
        if r.state != StackState::Reserved || r.owner_tid != tid || r.generation != generation {
            return false;
        }
        r.state = StackState::Active;
        true
    }

    /// Roll back an uncommitted reservation exactly once.
    pub fn abort_reservation(&mut self, id: u16, tid: u32, generation: u32) -> Option<bool> {
        let r = self.regions.get_mut(id as usize)?;
        if r.state != StackState::Reserved || r.owner_tid != tid || r.generation != generation {
            return Some(false);
        }
        let was_mapped = r.mapped;
        r.state = StackState::Free;
        r.owner_tid = 0;
        // Preserve `mapped`: reused regions stay mapped; the caller clears it
        // only when it unmaps pages that this reservation newly mapped.
        Some(was_mapped)
    }

    pub fn mark_releasing_for_tid(&mut self, tid: u32) -> bool {
        for r in self.regions.iter_mut() {
            if r.owner_tid == tid
                && (r.state == StackState::Active || r.state == StackState::Reserved)
            {
                r.state = StackState::Releasing;
                return true;
            }
        }
        false
    }

    /// Release a quiescent region back to Free. Requires Releasing state and
    /// matching owner generation; bumps generation so stale releases fail.
    pub fn release_for_tid(&mut self, tid: u32) -> Option<StackRegion> {
        for r in self.regions.iter_mut() {
            if r.owner_tid == tid && r.state == StackState::Releasing {
                let old = *r;
                r.state = StackState::Free;
                r.owner_tid = 0;
                r.generation = r.generation.wrapping_add(1).max(1);
                return Some(old);
            }
        }
        None
    }

    pub fn state_for_tid(&self, tid: u32) -> Option<StackState> {
        self.regions.iter().find(|r| r.owner_tid == tid).map(|r| r.state)
    }

    pub fn id_for_owner_tid(&self, tid: u32) -> Option<u16> {
        self.regions
            .iter()
            .position(|r| r.owner_tid == tid && r.state != StackState::Free)
            .map(|i| i as u16)
    }

    /// Active stack range for user-pointer validation.
    pub fn contains_active(&self, addr: u64) -> bool {
        self.regions
            .iter()
            .any(|r| r.state == StackState::Active && r.contains(addr))
    }
}

/// Deterministic ownership-table tests (no allocator/page-table dependency).
pub fn register_tests() {
    use crate::{test_case, test_eq, test_ne, test_true};
    use crate::scheduler::user_stack::{
        MAX_USER_STACK_REGIONS, StackState, UserStackTable,
    };

    test_case!("user_stack_regions_are_disjoint_with_guards", {
        let t = UserStackTable::for_process(Some(0));
        for i in 0..MAX_USER_STACK_REGIONS {
            let r = t.region(i).unwrap();
            test_true!(r.usable_top > r.usable_base);
            test_eq!(r.guard_base, r.usable_base.saturating_sub(crate::arch::x64::paging::PAGE_4K));
            for j in (i + 1)..MAX_USER_STACK_REGIONS {
                let o = t.region(j).unwrap();
                test_true!(r.usable_top <= o.guard_base || o.usable_top <= r.guard_base);
            }
        }
        test_eq!(t.region(0).unwrap().state, StackState::Active);
        for i in 1..MAX_USER_STACK_REGIONS {
            test_eq!(t.region(i).unwrap().state, StackState::Free);
        }
    });

    test_case!("user_stack_out_of_order_termination_keeps_unique_owner", {
        let mut t = UserStackTable::for_process(Some(0));
        t.set_initial_owner(1);
        let (id2, r2) = t.reserve(2).unwrap();
        test_true!(t.activate(id2, 2, r2.generation));
        let (id3, r3) = t.reserve(3).unwrap();
        test_true!(t.activate(id3, 3, r3.generation));
        test_ne!(id2, id3);
        test_ne!(r2.usable_top, r3.usable_top);
        // Middle thread terminates first; its slot must remain Releasing and
        // never be reissued until confirmed quiescent.
        test_true!(t.mark_releasing_for_tid(2));
        test_eq!(t.state_for_tid(2), Some(StackState::Releasing));
        let (id4, r4) = t.reserve(4).unwrap();
        test_ne!(id4, id2);
        test_true!(r4.usable_base != r2.usable_base && r4.usable_base != r3.usable_base);
        test_true!(t.activate(id4, 4, r4.generation));
        // Release after quiescence; next thread may reuse region with a new
        // generation while live threads keep distinct regions.
        let released = t.release_for_tid(2).unwrap();
        test_eq!(released.usable_base, r2.usable_base);
        let (id5, r5) = t.reserve(5).unwrap();
        test_eq!(r5.usable_base, r2.usable_base);
        test_ne!(r5.generation, r2.generation);
        test_true!(t.activate(id5, 5, r5.generation));
        test_ne!(r5.usable_base, r3.usable_base);
        // Stale generation cannot activate/abort a recycled reservation.
        test_true!(!t.activate(id5, 5, r2.generation));
    });

    test_case!("user_stack_exhaustion_and_quiescent_release", {
        let mut t = UserStackTable::for_process(Some(0));
        t.set_initial_owner(1);
        let mut ids = alloc::vec::Vec::new();
        for tid in 2..(2 + MAX_USER_STACK_REGIONS as u32) {
            if let Some((id, r)) = t.reserve(tid) {
                test_true!(t.activate(id, tid, r.generation));
                ids.push((id, tid, r));
            }
        }
        test_eq!(t.free_count(), 0);
        test_true!(t.reserve(999).is_none());
        // Terminating without quiescence does not free the slot.
        let (_, tid0, _) = ids[0];
        test_true!(t.mark_releasing_for_tid(tid0));
        test_true!(t.reserve(1000).is_none());
        // Confirmed release makes exactly one slot available.
        test_true!(t.release_for_tid(tid0).is_some());
        test_eq!(t.free_count(), 1);
        let (id, r) = t.reserve(1001).unwrap();
        test_true!(t.activate(id, 1001, r.generation));
        test_eq!(t.free_count(), 0);
    });

    test_case!("user_stack_rollback_restores_free_and_generation", {
        let mut t = UserStackTable::for_process(Some(0));
        let (id, r) = t.reserve(7).unwrap();
        test_eq!(t.state_for_tid(7), Some(StackState::Reserved));
        let was_mapped = t.abort_reservation(id, 7, r.generation);
        test_eq!(was_mapped, Some(false));
        test_eq!(t.region(id as usize).unwrap().state, StackState::Free);
        test_eq!(t.owner_tid_for_test(), 0); // no owner left behind
        test_true!(!t.activate(id, 7, r.generation));
        let (id2, r2) = t.reserve(8).unwrap();
        test_eq!(id2, id);
        test_ne!(r2.generation, r.generation);
        test_true!(t.activate(id2, 8, r2.generation));
    });
}

impl UserStackTable {
    pub(crate) fn owner_tid_for_test(&self) -> u32 {
        self.regions.iter().map(|r| r.owner_tid).sum()
    }
}
