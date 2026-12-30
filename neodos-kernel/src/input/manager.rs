use crate::input::vt::{VtInputQueue, VtShadowBuffer, VtCellAttr, ConsoleState, VtMode, VT_COUNT};
use crate::input::kbd::ring::{KeyEvent, KeyEventRing};
use crate::input::mouse::{MouseEvent, MouseEventRing};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

pub struct InputManager {
    active_vt: AtomicUsize,
    vt_queues: [VtInputQueue; VT_COUNT],
    vt_states: [ConsoleState; VT_COUNT],
    pub vt_shadow: [VtShadowBuffer; VT_COUNT],
    /// Foreground process per VT, set by `ObWait` on a process object. It is
    /// read from the keyboard IRQ (Ctrl+C) and written from syscall context, so
    /// it must be atomic.
    vt_foreground_pid: [AtomicU32; VT_COUNT],
    /// Raw keyboard event ring per VT (#466), drained by the foreground client.
    key_rings: [KeyEventRing; VT_COUNT],
    /// Normalized relative mouse event ring per VT, drained by MousePoll.
    mouse_rings: [MouseEventRing; VT_COUNT],
    /// Per-VT raw mode: when on, scancodes go to `key_rings` instead of cooked
    /// bytes on stdin (#466).
    raw_mode: [AtomicBool; VT_COUNT],
    /// Per-VT graphics owner encoded as `pid + 1` (0 = Text mode, #465).
    graphics_owner: [AtomicU32; VT_COUNT],
}

static mut INPUT_MANAGER: InputManager = InputManager::new();

impl InputManager {
    pub const fn new() -> Self {
        InputManager {
            active_vt: AtomicUsize::new(0),
            vt_queues: [
                VtInputQueue::new(),
                VtInputQueue::new(),
                VtInputQueue::new(),
                VtInputQueue::new(),
            ],
            vt_states: [
                ConsoleState::new(),
                ConsoleState::new(),
                ConsoleState::new(),
                ConsoleState::new(),
            ],
            vt_shadow: [
                VtShadowBuffer::new(),
                VtShadowBuffer::new(),
                VtShadowBuffer::new(),
                VtShadowBuffer::new(),
            ],
            vt_foreground_pid: [const { AtomicU32::new(0) }; VT_COUNT],
            key_rings: [
                KeyEventRing::new(),
                KeyEventRing::new(),
                KeyEventRing::new(),
                KeyEventRing::new(),
            ],
            mouse_rings: [
                MouseEventRing::new(),
                MouseEventRing::new(),
                MouseEventRing::new(),
                MouseEventRing::new(),
            ],
            raw_mode: [const { AtomicBool::new(false) }; VT_COUNT],
            graphics_owner: [const { AtomicU32::new(0) }; VT_COUNT],
        }
    }

    pub fn active_vt(&self) -> usize {
        self.active_vt.load(Ordering::Relaxed)
    }

    pub fn foreground_pid(&self) -> u32 {
        let vt = self.active_vt();
        self.vt_foreground_pid[vt].load(Ordering::Acquire)
    }

    /// Mark `pid` as the foreground process of VT `vt`. Called from `ObWait`
    /// when a parent blocks on a child, which is exactly "the child is in the
    /// foreground".
    pub fn set_foreground_pid_for(&self, vt: usize, pid: u32) {
        if vt < VT_COUNT {
            self.vt_foreground_pid[vt].store(pid, Ordering::Release);
        }
    }

    /// Clear the foreground marker for any VT currently owned by `pid`.
    /// Called when a process exits or is terminated.
    pub fn clear_foreground_pid(&self, pid: u32) {
        if pid == 0 {
            return;
        }
        for (i, q) in self.vt_foreground_pid.iter().enumerate() {
            if q.load(Ordering::Acquire) == pid {
                q.store(0, Ordering::Release);
                // A crashed/exited foreground client must not leave the VT deaf
                // to cooked input (#466).
                self.raw_mode[i].store(false, Ordering::Release);
            }
        }
    }

    pub fn switch_vt(&mut self, vt_num: usize) {
        if vt_num >= VT_COUNT || vt_num == self.active_vt() {
            return;
        }
        // Serialize the VT state transition with console writers and the
        // splash dismiss hand-off. Called from deferred work, never directly
        // from the keyboard IRQ.
        crate::console::with_console_lock(|| {
            let old_vt = self.active_vt();
            self.vt_states[old_vt] = crate::console::save_state_unlocked();
            // Publish the new active VT before restoring state so cursor
            // drawing observes the target VT's graphics/text mode (#465).
            self.active_vt.store(vt_num, Ordering::Release);
            crate::console::restore_state_unlocked(&self.vt_states[vt_num]);
            if matches!(
                self.vt_mode(vt_num),
                VtMode::Graphics { .. }
            ) {
                // A graphics VT keeps its surface: re-present it instead of
                // painting the text shadow over the game.
                crate::display::on_vt_activated(vt_num);
            } else {
                crate::console::redraw_from_shadow_unlocked(&self.vt_shadow[vt_num]);
            }
        });
    }

    /// Current mode of VT `vt` (#465).
    pub fn vt_mode(&self, vt: usize) -> VtMode {
        if vt >= VT_COUNT {
            return VtMode::Text;
        }
        let encoded = self.graphics_owner[vt].load(Ordering::Acquire);
        if encoded == 0 {
            VtMode::Text
        } else {
            VtMode::Graphics { owner_pid: encoded - 1 }
        }
    }

    /// Claim VT `vt` for graphics PID `pid`. Idempotent for the same owner;
    /// fails with false when another PID owns the VT.
    pub fn claim_graphics(&self, vt: usize, pid: u32) -> bool {
        if vt >= VT_COUNT || pid == u32::MAX {
            return false;
        }
        let desired = pid + 1;
        match self.graphics_owner[vt].compare_exchange(
            0, desired, Ordering::AcqRel, Ordering::Acquire,
        ) {
            Ok(_) => true,
            Err(cur) => cur == desired,
        }
    }

    /// Release graphics ownership of VT `vt` if it belongs to `pid`.
    pub fn release_graphics(&self, vt: usize, pid: u32) -> bool {
        if vt >= VT_COUNT || pid == u32::MAX {
            return false;
        }
        let desired = pid + 1;
        self.graphics_owner[vt]
            .compare_exchange(desired, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Release every VT owned by `pid`; returns a bitmask of released VTs.
    pub fn release_graphics_for_pid(&self, pid: u32) -> u8 {
        if pid == u32::MAX {
            return 0;
        }
        let desired = pid + 1;
        let mut mask = 0u8;
        for vt in 0..VT_COUNT {
            if self.graphics_owner[vt]
                .compare_exchange(desired, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                mask |= 1 << vt;
            }
        }
        mask
    }

    pub fn push_byte(&self, byte: u8) -> Result<(), ()> {
        self.vt_queues[self.active_vt()].push(byte)
    }

    pub fn pop_byte_from_vt(&self, vt: usize) -> Option<u8> {
        if vt >= VT_COUNT { None } else { self.vt_queues[vt].pop() }
    }

    /// Push a raw key event to VT `vt` and wake a blocked raw reader (#466).
    pub fn push_key_event_to(&self, vt: usize, ev: KeyEvent) {
        if vt >= VT_COUNT {
            return;
        }
        self.key_rings[vt].push(ev);
        crate::kwait::kwait_wake(&crate::kwait::WaitReason::Keyboard { vt: vt as u32 });
    }

    pub fn key_ring(&self, vt: usize) -> Option<&KeyEventRing> {
        if vt < VT_COUNT { Some(&self.key_rings[vt]) } else { None }
    }

    /// Push a decoded mouse event to VT `vt`.
    pub fn push_mouse_event_to(&self, vt: usize, ev: MouseEvent) {
        if vt < VT_COUNT {
            self.mouse_rings[vt].push(ev);
        }
    }

    pub fn mouse_ring(&self, vt: usize) -> Option<&MouseEventRing> {
        if vt < VT_COUNT { Some(&self.mouse_rings[vt]) } else { None }
    }

    pub fn set_raw_mode(&self, vt: usize, on: bool) {
        if vt < VT_COUNT {
            if on {
                // Start from a clean ring so cooked-mode keystrokes are not
                // replayed as raw events (#466).
                self.key_rings[vt].clear();
            }
            self.raw_mode[vt].store(on, Ordering::Release);
        }
    }

    pub fn raw_mode(&self, vt: usize) -> bool {
        vt < VT_COUNT && self.raw_mode[vt].load(Ordering::Acquire)
    }
}

pub fn init() {
    unsafe { INPUT_MANAGER.vt_states[0] = crate::console::save_state(); }
}

#[inline]
fn input_manager_ptr() -> *mut InputManager {
    core::ptr::addr_of_mut!(INPUT_MANAGER)
}

/// Reset every VT's shadow buffer and saved console state. Used once when the
/// boot splash hands off to the interactive console: boot output was emitted
/// to serial only and must not leak into any VT.
pub fn reset_vt_state() {
    crate::hal::without_interrupts(|| unsafe {
        let im = &mut *input_manager_ptr();
        for vt in 0..VT_COUNT {
            im.vt_states[vt] = ConsoleState::new();
            im.vt_shadow[vt].clear();
        }
    });
}

/// Snapshot a VT's saved console state (cursor, colors, parser, UTF-8).
/// Caller must hold the console lock.
pub fn vt_console_state(vt: usize) -> Option<ConsoleState> {
    if vt >= VT_COUNT {
        return None;
    }
    unsafe { Some((*input_manager_ptr()).vt_states[vt]) }
}

/// Replace a VT's saved console state. Caller must hold the console lock.
pub fn set_vt_console_state(vt: usize, state: ConsoleState) {
    if vt >= VT_COUNT {
        return;
    }
    unsafe { (*input_manager_ptr()).vt_states[vt] = state; }
}

/// Mutate an inactive VT's console state in place. Caller must hold the console
/// lock (this never runs concurrently with VT switch or active console writes).
pub fn modify_vt_console_state<R>(vt: usize, f: impl FnOnce(&mut ConsoleState) -> R) -> Option<R> {
    if vt >= VT_COUNT {
        return None;
    }
    unsafe {
        let im = &mut *input_manager_ptr();
        Some(f(&mut im.vt_states[vt]))
    }
}

/// Store one shadow cell (character + attribute) for VT `vt`.
/// Caller must hold the console lock.
pub fn shadow_put_cell(vt: usize, row: usize, col: usize, ch: u8, attr: VtCellAttr) {
    if vt >= VT_COUNT
        || row >= crate::input::vt::VT_CONSOLE_ROWS
        || col >= crate::input::vt::VT_CONSOLE_COLS
    {
        return;
    }
    unsafe {
        let shadow = &mut (*input_manager_ptr()).vt_shadow[vt];
        shadow.chars[row][col] = ch;
        shadow.attrs[row][col] = attr;
    }
}

/// Read one shadow cell for VT `vt`.
/// Caller must hold the console lock (or accept a snapshot while no writer runs).
pub fn shadow_cell(vt: usize, row: usize, col: usize) -> Option<(u8, VtCellAttr)> {
    if vt >= VT_COUNT
        || row >= crate::input::vt::VT_CONSOLE_ROWS
        || col >= crate::input::vt::VT_CONSOLE_COLS
    {
        return None;
    }
    unsafe {
        let shadow = &(*input_manager_ptr()).vt_shadow[vt];
        Some((shadow.chars[row][col], shadow.attrs[row][col]))
    }
}

/// Clear the active VT's shadow buffer (console clear / ED 2).
/// Caller must hold the console lock.
pub fn clear_active_shadow() {
    clear_shadow_for(active_vt());
}

/// Clear a specific VT's shadow buffer. Caller must hold the console lock.
pub fn clear_shadow_for(vt: usize) {
    if vt >= VT_COUNT {
        return;
    }
    unsafe { (*input_manager_ptr()).vt_shadow[vt].clear(); }
}

/// Erase part of a row in a specific VT's shadow. Caller holds console lock.
pub fn clear_shadow_line_for(vt: usize, row: usize, start_col: usize, end_col: usize) {
    if vt >= VT_COUNT {
        return;
    }
    unsafe {
        (*input_manager_ptr()).vt_shadow[vt].clear_line_from(row, start_col, end_col);
    }
}

/// Scroll the active VT's shadow buffer up one row and blank the last row.
/// Caller must hold the console lock.
pub fn scroll_active_shadow() {
    scroll_shadow_for(active_vt());
}

/// Scroll a specific VT's shadow buffer (chars + attrs). Caller holds console lock.
pub fn scroll_shadow_for(vt: usize) {
    if vt >= VT_COUNT {
        return;
    }
    unsafe { (*input_manager_ptr()).vt_shadow[vt].scroll_up(); }
}
pub fn active_vt() -> usize { unsafe { INPUT_MANAGER.active_vt() } }
pub fn switch_vt(vt: usize) { unsafe { INPUT_MANAGER.switch_vt(vt); } }

/// Current mode of VT `vt` (#465).
pub fn vt_mode(vt: usize) -> VtMode { unsafe { INPUT_MANAGER.vt_mode(vt) } }

/// True when VT `vt` is owned by a graphics client (#465).
pub fn vt_is_graphics(vt: usize) -> bool { vt_mode(vt).is_graphics() }

/// Claim VT `vt` for graphics PID `pid` (#465).
pub fn claim_vt_graphics(vt: usize, pid: u32) -> bool {
    unsafe { INPUT_MANAGER.claim_graphics(vt, pid) }
}

/// Release graphics ownership of VT `vt` for PID `pid` (#465).
pub fn release_vt_graphics(vt: usize, pid: u32) -> bool {
    unsafe { INPUT_MANAGER.release_graphics(vt, pid) }
}

/// Release every graphics VT owned by `pid`; returns a bitmask (#465).
pub fn release_vt_graphics_for_pid(pid: u32) -> u8 {
    unsafe { INPUT_MANAGER.release_graphics_for_pid(pid) }
}

/// Redraw VT `vt`'s text shadow into the framebuffer (caller holds the console
/// lock and the VT is no longer in graphics mode).
pub fn redraw_vt_shadow(vt: usize) {
    if vt >= VT_COUNT { return; }
    unsafe {
        let im = &*input_manager_ptr();
        crate::console::redraw_from_shadow_unlocked(&im.vt_shadow[vt]);
    }
}
pub fn push_byte(b: u8) -> Result<(), ()> { unsafe { INPUT_MANAGER.push_byte(b) } }
pub fn pop_byte_from_vt(vt: usize) -> Option<u8> { unsafe { INPUT_MANAGER.pop_byte_from_vt(vt) } }

/// Push a raw key event to the active VT (#466). Called from the scancode path.
pub fn push_key_event(ev: KeyEvent) {
    let vt = active_vt();
    unsafe { INPUT_MANAGER.push_key_event_to(vt, ev) };
}

/// Raw event ring for `vt` (None when out of range).
pub fn key_ring_for(vt: usize) -> Option<&'static KeyEventRing> {
    unsafe { INPUT_MANAGER.key_ring(vt) }
}

/// Push a normalized mouse event to the active VT.
pub fn push_mouse_event(ev: MouseEvent) {
    let vt = active_vt();
    unsafe { INPUT_MANAGER.push_mouse_event_to(vt, ev) };
}

/// Mouse event ring for `vt` (None when out of range).
pub fn mouse_ring_for(vt: usize) -> Option<&'static MouseEventRing> {
    unsafe { INPUT_MANAGER.mouse_ring(vt) }
}

/// Enable/disable raw mode for `vt` (#466). Idempotent.
pub fn set_raw_mode(vt: usize, on: bool) {
    unsafe { INPUT_MANAGER.set_raw_mode(vt, on); }
}

/// Whether `vt` is in raw mode.
pub fn raw_mode(vt: usize) -> bool {
    unsafe { INPUT_MANAGER.raw_mode(vt) }
}
pub fn input_manager_mut() -> Option<&'static mut InputManager> {
    unsafe { Some(&mut INPUT_MANAGER) }
}
pub fn foreground_pid() -> u32 { unsafe { INPUT_MANAGER.foreground_pid() } }

/// Set the foreground process for the active VT.
pub fn set_foreground_pid(pid: u32) {
    let vt = active_vt();
    unsafe { INPUT_MANAGER.set_foreground_pid_for(vt, pid); }
}

/// Clear the foreground marker for `pid` on all VTs.
pub fn clear_foreground_pid(pid: u32) {
    unsafe { INPUT_MANAGER.clear_foreground_pid(pid); }
}

/// Queue a deferred termination of the active VT's foreground process.
///
/// Called from the keyboard IRQ on Ctrl+C (0x03). Only lock-free atomics and
/// the IRQ-safe work queue are touched here; the actual process termination
/// (`kill_pid` + `wake_waiters`) runs later from syscall context via
/// `crate::syscall::interrupt_foreground_work`. Returns `true` if a foreground
/// process was scheduled for termination (the Ctrl+C byte is then consumed).
pub fn request_foreground_interrupt() -> bool {
    let pid = foreground_pid();
    if pid == 0 {
        return false;
    }
    crate::work_queue::WORK_QUEUE.push_high(
        crate::syscall::interrupt_foreground_work,
        pid as usize as *mut u8,
    )
}
/// Deferred system shutdown, queued from the keyboard IRQ (Ctrl+Alt+Del).
///
/// `power_shutdown()` flushes the registry hives, the page cache and the VFS with
/// blocking `spin::Mutex` acquisitions. Running it in the keyboard IRQ (IF=0)
/// could spin forever on a lock an interrupted thread holds with IF=1 (INV-3,
/// Rule 3.5.1), so it is executed later from the work queue (the same pattern as
/// Ctrl+C / `interrupt_foreground_work`).
fn power_shutdown_work(_: *mut u8) {
    crate::object::power::power_shutdown(); // -> ! (powers off the machine)
}

pub fn request_shutdown() {
    let _ = crate::work_queue::WORK_QUEUE.push_high(power_shutdown_work, core::ptr::null_mut());
}

pub fn vt_active_occupancy() -> usize {
    vt_active_occupancy_for(active_vt())
}

/// Number of bytes queued for a specific VT. Used by `sys_poll` to report a
/// readable stdin only when a byte is actually available.
pub fn vt_active_occupancy_for(vt: usize) -> usize {
    if vt >= VT_COUNT {
        return 0;
    }
    unsafe {
        let h = INPUT_MANAGER.vt_queues[vt].head.load(Ordering::Relaxed);
        let t = INPUT_MANAGER.vt_queues[vt].tail.load(Ordering::Relaxed);
        if t >= h { t - h } else { crate::input::vt::VT_QUEUE_SIZE - h + t }
    }
}
pub fn vt_active_head_tail() -> (usize, usize) {
    unsafe {
        let vt = INPUT_MANAGER.active_vt();
        (INPUT_MANAGER.vt_queues[vt].head.load(Ordering::Relaxed),
         INPUT_MANAGER.vt_queues[vt].tail.load(Ordering::Relaxed))
    }
}
