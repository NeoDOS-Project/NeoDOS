//! Generic window registry, stacking order and keyboard focus.
//!
//! The manager knows nothing about application types: windows are identified
//! by an opaque [`WindowId`] and only carry geometry plus the flags needed to
//! decide visibility, stacking and keyboard routing. Applications register a
//! window when they open it and update its rect as it moves or changes size,
//! so adding a new GUI program does not require touching focus logic.

pub const MAX_WINDOWS: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WindowId(u32);

impl WindowId {
    /// Invalid/sentinel id used in fixed-size view arrays.
    pub const NONE: WindowId = WindowId(0);
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn contains(&self, px: i32, py: i32) -> bool {
        self.w > 0
            && self.h > 0
            && px >= self.x
            && px < self.x + self.w
            && py >= self.y
            && py < self.y + self.h
    }
}

#[derive(Clone, Copy)]
struct WindowEntry {
    id: WindowId,
    rect: Rect,
    minimized: bool,
    accepts_keyboard: bool,
}

pub struct FocusManager {
    slots: [Option<WindowEntry>; MAX_WINDOWS],
    /// Stacking order, bottom (index 0) to top (`len - 1`).
    order: [WindowId; MAX_WINDOWS],
    len: usize,
    focus: Option<WindowId>,
    next_id: u32,
}

impl FocusManager {
    pub const fn new() -> Self {
        FocusManager {
            slots: [None; MAX_WINDOWS],
            order: [WindowId::NONE; MAX_WINDOWS],
            len: 0,
            focus: None,
            next_id: 1,
        }
    }

    fn slot_index(&self, id: WindowId) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| matches!(slot, Some(entry) if entry.id == id))
    }

    fn entry(&self, id: WindowId) -> Option<&WindowEntry> {
        self.slots
            .iter()
            .find_map(|slot| slot.as_ref().filter(|entry| entry.id == id))
    }

    fn entry_mut(&mut self, id: WindowId) -> Option<&mut WindowEntry> {
        self.slots
            .iter_mut()
            .filter_map(|slot| slot.as_mut())
            .find(|entry| entry.id == id)
    }

    fn remove_from_order(&mut self, id: WindowId) {
        let Some(pos) = (0..self.len).find(|&i| self.order[i] == id) else {
            return;
        };
        for i in pos..self.len - 1 {
            self.order[i] = self.order[i + 1];
        }
        self.len -= 1;
        self.order[self.len] = WindowId::NONE;
    }

    fn push_top(&mut self, id: WindowId) {
        if self.len < MAX_WINDOWS {
            self.order[self.len] = id;
            self.len += 1;
        }
    }

    fn topmost_visible(&self) -> Option<WindowId> {
        for i in (0..self.len).rev() {
            let id = self.order[i];
            if let Some(entry) = self.entry(id) {
                if !entry.minimized {
                    return Some(id);
                }
            }
        }
        None
    }

    /// Register a new open window on top of the stack. It does not receive
    /// focus until `activate` is called.
    pub fn register(&mut self, rect: Rect, accepts_keyboard: bool) -> Option<WindowId> {
        let slot = self.slots.iter().position(|s| s.is_none())?;
        let id = WindowId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        self.slots[slot] = Some(WindowEntry {
            id,
            rect,
            minimized: false,
            accepts_keyboard,
        });
        self.push_top(id);
        Some(id)
    }

    /// Remove a closed window and move focus to the topmost remaining window.
    pub fn unregister(&mut self, id: WindowId) -> bool {
        let Some(slot) = self.slot_index(id) else {
            return false;
        };
        self.slots[slot] = None;
        self.remove_from_order(id);
        if self.focus == Some(id) {
            self.focus = self.topmost_visible();
        }
        true
    }

    pub fn update_rect(&mut self, id: WindowId, rect: Rect) -> bool {
        let Some(entry) = self.entry_mut(id) else {
            return false;
        };
        entry.rect = rect;
        true
    }

    /// Minimize/restore a window. Minimizing the focused window moves focus to
    /// the topmost remaining visible window.
    pub fn set_minimized(&mut self, id: WindowId, minimized: bool) -> bool {
        let Some(entry) = self.entry_mut(id) else {
            return false;
        };
        entry.minimized = minimized;
        if minimized && self.focus == Some(id) {
            self.focus = self.topmost_visible();
        }
        true
    }

    pub fn set_accepts_keyboard(&mut self, id: WindowId, accepts: bool) -> bool {
        let Some(entry) = self.entry_mut(id) else {
            return false;
        };
        entry.accepts_keyboard = accepts;
        true
    }

    /// Raise a visible window to the top and give it focus.
    pub fn activate(&mut self, id: WindowId) -> bool {
        let Some(entry) = self.entry(id) else {
            return false;
        };
        if entry.minimized {
            return false;
        }
        let was_top = self.len > 0 && self.order[self.len - 1] == id;
        let was_focused = self.focus == Some(id);
        if !was_top {
            self.remove_from_order(id);
            self.push_top(id);
        }
        self.focus = Some(id);
        !was_top || !was_focused
    }

    /// Return focus to the desktop (no active window).
    pub fn clear_focus(&mut self) -> bool {
        self.focus.take().is_some()
    }

    pub fn focus_window(&self) -> Option<WindowId> {
        self.focus
    }

    /// Window that should receive keyboard bytes, or `None` when focus is on
    /// the desktop or on a window that does not accept keyboard input.
    pub fn keyboard_target(&self) -> Option<WindowId> {
        let id = self.focus?;
        let entry = self.entry(id)?;
        if entry.minimized || !entry.accepts_keyboard {
            return None;
        }
        Some(id)
    }

    pub fn is_active(&self, id: WindowId) -> bool {
        self.focus == Some(id)
    }

    pub fn is_minimized(&self, id: WindowId) -> bool {
        self.entry(id).map(|entry| entry.minimized).unwrap_or(false)
    }

    pub fn is_registered(&self, id: WindowId) -> bool {
        self.entry(id).is_some()
    }

    /// Topmost visible window containing `(px, py)`.
    pub fn hit_test(&self, px: i32, py: i32) -> Option<WindowId> {
        for i in (0..self.len).rev() {
            let id = self.order[i];
            if let Some(entry) = self.entry(id) {
                if !entry.minimized && entry.rect.contains(px, py) {
                    return Some(id);
                }
            }
        }
        None
    }

    pub fn order_len(&self) -> usize {
        self.len
    }

    /// Window id at stacking position `index`, bottom to top.
    pub fn order_id(&self, index: usize) -> Option<WindowId> {
        if index < self.len {
            Some(self.order[index])
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn rect_contains_respects_edges_and_empty_geometry() {
        let r = rect(10, 20, 30, 40);
        assert!(r.contains(10, 20));
        assert!(r.contains(39, 59));
        assert!(!r.contains(40, 59));
        assert!(!r.contains(39, 60));
        assert!(!r.contains(9, 20));
        assert!(!r.contains(10, 19));
        assert!(!rect(0, 0, 0, 10).contains(0, 0));
        assert!(!rect(0, 0, 10, 0).contains(0, 0));
        assert!(!rect(0, 0, -10, 10).contains(0, 0));
    }

    #[test]
    fn register_assigns_unique_ids_and_does_not_focus_automatically() {
        let mut fm = FocusManager::new();
        let a = fm.register(rect(0, 0, 100, 100), true).unwrap();
        let b = fm.register(rect(50, 50, 100, 100), true).unwrap();
        assert_ne!(a, b);
        assert_ne!(a, WindowId::NONE);
        assert_ne!(b, WindowId::NONE);
        assert!(fm.is_registered(a));
        assert!(fm.is_registered(b));
        assert_eq!(fm.focus_window(), None);
        assert_eq!(fm.keyboard_target(), None);
        assert_eq!(fm.order_len(), 2);
        assert_eq!(fm.order_id(0), Some(a));
        assert_eq!(fm.order_id(1), Some(b));
        assert_eq!(fm.order_id(2), None);
    }

    #[test]
    fn register_saturates_at_max_windows() {
        let mut fm = FocusManager::new();
        for i in 0..MAX_WINDOWS {
            assert!(fm.register(rect(i as i32, 0, 10, 10), true).is_some());
        }
        assert!(fm.register(rect(0, 0, 10, 10), true).is_none());
        assert_eq!(fm.order_len(), MAX_WINDOWS);
    }

    #[test]
    fn activate_raises_to_top_and_focuses() {
        let mut fm = FocusManager::new();
        let a = fm.register(rect(0, 0, 100, 100), true).unwrap();
        let b = fm.register(rect(50, 50, 100, 100), true).unwrap();

        assert!(fm.activate(a));
        assert!(fm.is_active(a));
        assert_eq!(fm.keyboard_target(), Some(a));
        assert_eq!(fm.order_id(0), Some(b));
        assert_eq!(fm.order_id(1), Some(a));

        // Already topmost and focused: no change.
        assert!(!fm.activate(a));

        assert!(fm.activate(b));
        assert!(fm.is_active(b));
        assert_eq!(fm.order_id(0), Some(a));
        assert_eq!(fm.order_id(1), Some(b));
        assert!(!fm.activate(b));

        assert!(fm.activate(a));
        assert!(fm.is_active(a));
        assert_eq!(fm.order_id(0), Some(b));
        assert_eq!(fm.order_id(1), Some(a));
    }

    #[test]
    fn activate_rejects_unknown_and_minimized_windows() {
        let mut fm = FocusManager::new();
        let a = fm.register(rect(0, 0, 100, 100), true).unwrap();
        assert!(!fm.activate(WindowId::NONE));
        assert!(fm.set_minimized(a, true));
        assert!(!fm.activate(a));
        assert_eq!(fm.focus_window(), None);
    }

    #[test]
    fn hit_test_uses_topmost_visible_window_and_skips_minimized() {
        let mut fm = FocusManager::new();
        let bottom = fm.register(rect(0, 0, 100, 100), true).unwrap();
        let top = fm.register(rect(50, 50, 100, 100), true).unwrap();

        assert_eq!(fm.hit_test(60, 60), Some(top));
        assert_eq!(fm.hit_test(10, 10), Some(bottom));
        assert_eq!(fm.hit_test(500, 500), None);

        fm.activate(bottom);
        assert_eq!(fm.hit_test(60, 60), Some(bottom));
        assert_eq!(fm.order_id(0), Some(top));
        assert_eq!(fm.order_id(1), Some(bottom));

        fm.set_minimized(bottom, true);
        assert_eq!(fm.hit_test(10, 10), None);
        assert_eq!(fm.hit_test(60, 60), Some(top));
        assert_eq!(fm.hit_test(99, 99), Some(top));
        assert_eq!(fm.hit_test(149, 149), Some(top));
        assert_eq!(fm.hit_test(150, 150), None);
    }

    #[test]
    fn keyboard_target_requires_visible_focused_window_that_accepts_keyboard() {
        let mut fm = FocusManager::new();
        let term = fm.register(rect(0, 0, 100, 100), true).unwrap();
        let viewer = fm.register(rect(200, 0, 100, 100), false).unwrap();

        assert_eq!(fm.keyboard_target(), None);
        fm.activate(viewer);
        assert_eq!(fm.focus_window(), Some(viewer));
        assert_eq!(fm.keyboard_target(), None);

        fm.set_accepts_keyboard(viewer, true);
        assert_eq!(fm.keyboard_target(), Some(viewer));
        fm.set_accepts_keyboard(viewer, false);
        assert_eq!(fm.keyboard_target(), None);

        fm.activate(term);
        assert_eq!(fm.keyboard_target(), Some(term));
        fm.set_minimized(term, true);
        assert_eq!(fm.focus_window(), Some(viewer));
        assert_eq!(fm.keyboard_target(), None);
    }

    #[test]
    fn minimizing_focused_window_falls_back_to_topmost_visible() {
        let mut fm = FocusManager::new();
        let a = fm.register(rect(0, 0, 100, 100), true).unwrap();
        let b = fm.register(rect(10, 10, 100, 100), true).unwrap();
        let c = fm.register(rect(20, 20, 100, 100), true).unwrap();

        fm.activate(c);
        assert_eq!(fm.focus_window(), Some(c));
        assert!(fm.set_minimized(c, true));
        assert!(fm.is_minimized(c));
        assert_eq!(fm.focus_window(), Some(b));

        fm.set_minimized(b, true);
        assert_eq!(fm.focus_window(), Some(a));

        fm.set_minimized(a, true);
        assert_eq!(fm.focus_window(), None);

        // Restoring does not steal focus; clicking/activating does.
        assert!(fm.set_minimized(c, false));
        assert!(!fm.is_minimized(c));
        assert_eq!(fm.focus_window(), None);
        assert!(fm.activate(c));
        assert_eq!(fm.focus_window(), Some(c));
    }

    #[test]
    fn unregister_focus_falls_back_and_preserves_other_focus() {
        let mut fm = FocusManager::new();
        let a = fm.register(rect(0, 0, 100, 100), true).unwrap();
        let b = fm.register(rect(10, 10, 100, 100), true).unwrap();
        let c = fm.register(rect(20, 20, 100, 100), true).unwrap();

        fm.activate(c);
        assert!(fm.unregister(c));
        assert!(!fm.is_registered(c));
        assert_eq!(fm.focus_window(), Some(b));
        assert_eq!(fm.order_len(), 2);
        assert_eq!(fm.order_id(0), Some(a));
        assert_eq!(fm.order_id(1), Some(b));

        fm.activate(a);
        assert!(fm.unregister(b));
        assert!(fm.is_active(a));
        assert!(!fm.unregister(b));
        assert!(!fm.unregister(WindowId::NONE));
    }

    #[test]
    fn unregister_minimized_top_chooses_visible_fallback() {
        let mut fm = FocusManager::new();
        let a = fm.register(rect(0, 0, 100, 100), true).unwrap();
        let b = fm.register(rect(10, 10, 100, 100), true).unwrap();
        let c = fm.register(rect(20, 20, 100, 100), true).unwrap();
        fm.set_minimized(b, true);
        fm.activate(c);
        fm.set_minimized(a, true);
        assert!(fm.unregister(c));
        assert_eq!(fm.focus_window(), None);
    }

    #[test]
    fn update_rect_moves_hit_test_and_rejects_unknown_ids() {
        let mut fm = FocusManager::new();
        let a = fm.register(rect(0, 0, 100, 100), true).unwrap();
        assert!(fm.update_rect(a, rect(300, 200, 50, 50)));
        assert_eq!(fm.hit_test(10, 10), None);
        assert_eq!(fm.hit_test(310, 210), Some(a));
        assert!(!fm.update_rect(WindowId::NONE, rect(0, 0, 1, 1)));
    }

    #[test]
    fn clear_focus_returns_to_desktop() {
        let mut fm = FocusManager::new();
        let a = fm.register(rect(0, 0, 100, 100), true).unwrap();
        fm.activate(a);
        assert!(fm.clear_focus());
        assert_eq!(fm.focus_window(), None);
        assert!(!fm.clear_focus());
        assert!(!fm.is_active(a));
        assert!(fm.is_registered(a));
    }

    #[test]
    fn unknown_ids_are_rejected_by_state_changes() {
        let mut fm = FocusManager::new();
        assert!(!fm.set_minimized(WindowId::NONE, true));
        assert!(!fm.set_accepts_keyboard(WindowId::NONE, true));
        assert!(!fm.is_minimized(WindowId::NONE));
        assert!(!fm.is_registered(WindowId::NONE));
        assert!(!fm.is_active(WindowId::NONE));
    }
}
