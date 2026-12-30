//! Mouse input ring and device object (`\Device\Mouse`).
//!
//! NEM input drivers decode device packets and inject normalized relative
//! events through the HST bridge (`hst_push_mouse_event`). A bounded lock-free
//! per-VT ring delivers them to Ring 3 via `ObInfoClass::MousePoll`.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// Ring capacity (events). A full ring overwrites the oldest sample.
pub const MOUSE_RING_CAP: usize = 256;

pub const MOUSE_BTN_LEFT: u32 = 1 << 0;
pub const MOUSE_BTN_RIGHT: u32 = 1 << 1;
pub const MOUSE_BTN_MIDDLE: u32 = 1 << 2;
pub const MOUSE_BTN_MASK: u32 = MOUSE_BTN_LEFT | MOUSE_BTN_RIGHT | MOUSE_BTN_MIDDLE;

/// A normalized relative mouse event (16 bytes, `#[repr(C)]` — Ring 3 ABI).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseEvent {
    /// Relative horizontal movement in screen pixels (positive = right).
    pub dx: i32,
    /// Relative vertical movement in screen pixels (positive = down).
    pub dy: i32,
    /// Button bitmask at the time of the event.
    pub buttons: u32,
    /// Reserved for future flags (currently 0).
    pub flags: u32,
}

impl MouseEvent {
    pub const NONE: MouseEvent = MouseEvent { dx: 0, dy: 0, buttons: 0, flags: 0 };
}

/// Bounded lock-free SPSC ring of [`MouseEvent`]s.
pub struct MouseEventRing {
    buf: UnsafeCell<[MouseEvent; MOUSE_RING_CAP]>,
    head: AtomicUsize,
    tail: AtomicUsize,
    dropped: AtomicU64,
}

// SAFETY: single producer (input driver path) and single consumer (Ring 3);
// indices are atomic and slot publication/consumption uses Release/Acquire.
unsafe impl Sync for MouseEventRing {}

impl MouseEventRing {
    pub const fn new() -> Self {
        MouseEventRing {
            buf: UnsafeCell::new([MouseEvent::NONE; MOUSE_RING_CAP]),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    pub fn push(&self, ev: MouseEvent) {
        let t = self.tail.load(Ordering::Relaxed);
        let h = self.head.load(Ordering::Acquire);
        if t.wrapping_sub(h) >= MOUSE_RING_CAP {
            self.head.store(h.wrapping_add(1), Ordering::Release);
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: `t % CAP` is in bounds; the producer owns `tail`.
        unsafe { (*self.buf.get())[t % MOUSE_RING_CAP] = ev; }
        self.tail.store(t.wrapping_add(1), Ordering::Release);
    }

    pub fn pop(&self) -> Option<MouseEvent> {
        let h = self.head.load(Ordering::Relaxed);
        let t = self.tail.load(Ordering::Acquire);
        if h == t {
            return None;
        }
        // SAFETY: `h % CAP` is in bounds; the consumer owns `head`.
        let ev = unsafe { (*self.buf.get())[h % MOUSE_RING_CAP] };
        self.head.store(h.wrapping_add(1), Ordering::Release);
        Some(ev)
    }

    pub fn is_empty(&self) -> bool {
        self.head.load(Ordering::Acquire) == self.tail.load(Ordering::Acquire)
    }

    pub fn len(&self) -> usize {
        self.tail.load(Ordering::Acquire).wrapping_sub(self.head.load(Ordering::Acquire))
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn clear(&self) {
        let t = self.tail.load(Ordering::Acquire);
        self.head.store(t, Ordering::Release);
    }
}

// ── Direct PS/2 mouse packet decoder (IRQ12) ──
//
// Like the keyboard IRQ path, PS/2 mouse bytes are decoded directly from the
// interrupt handler into the lock-free event ring. This bypasses the small
// EventBus queue, which could overflow and desynchronize the 3-byte framing
// during fast pointer motion.

static PACKET_STATE: AtomicU8 = AtomicU8::new(0);
static PACKET_B0: AtomicU8 = AtomicU8::new(0);
static PACKET_B1: AtomicU8 = AtomicU8::new(0);

/// Convert a complete standard PS/2 mouse packet into a normalized event.
/// Returns `None` when the overflow bits flag a corrupt packet.
pub fn decode_packet(b0: u8, b1: u8, b2: u8) -> Option<MouseEvent> {
    if b0 & 0xC0 != 0 {
        return None;
    }
    let mut dx = b1 as i32;
    if b0 & 0x10 != 0 {
        dx -= 256;
    }
    let mut dy = b2 as i32;
    if b0 & 0x20 != 0 {
        dy -= 256;
    }
    // PS/2 +Y is up; screen coordinates grow down.
    Some(MouseEvent {
        dx,
        dy: -dy,
        buttons: (b0 & 0x07) as u32,
        flags: 0,
    })
}

/// Feed one PS/2 mouse byte from IRQ12. IRQ-safe: atomics + lock-free ring only.
pub fn ps2_byte(byte: u8) {
    match PACKET_STATE.load(Ordering::Relaxed) {
        0 => {
            // A valid first byte has bit 3 set and overflow bits 6/7 clear;
            // ignore stray ACK (0xFA) and resync noise.
            if byte & 0x08 == 0 || byte & 0xC0 != 0 {
                return;
            }
            PACKET_B0.store(byte, Ordering::Relaxed);
            PACKET_STATE.store(1, Ordering::Relaxed);
        }
        1 => {
            PACKET_B1.store(byte, Ordering::Relaxed);
            PACKET_STATE.store(2, Ordering::Relaxed);
        }
        _ => {
            PACKET_STATE.store(0, Ordering::Relaxed);
            let b0 = PACKET_B0.load(Ordering::Relaxed);
            let b1 = PACKET_B1.load(Ordering::Relaxed);
            if let Some(ev) = decode_packet(b0, b1, byte) {
                // Always enqueue, including dx=dy=buttons=0: releasing the
                // last button produces an all-zero packet that is still a
                // required state transition for Ring 3.
                crate::input::manager::push_mouse_event(ev);
            }
        }
    }
}

/// Test helper: reset the PS/2 packet framing state.
pub fn reset_parser() {
    PACKET_STATE.store(0, Ordering::Relaxed);
}

/// Create the kernel-owned `\Device\Mouse` object. Idempotent.
pub fn init() {
    let _ = crate::object::namespace::ob_create_directory("\\Device");
    if crate::object::namespace::ob_lookup_path("\\Device\\Mouse").is_ok() {
        return;
    }
    if let Ok(id) = crate::object::ob_create_object(
        crate::object::ObType::Mouse,
        "Mouse",
        0,
        0,
        None,
    ) {
        let _ = crate::object::namespace::ob_insert_object("\\Device\\Mouse", id);
        kinfo!(crate::log::LogSubsys::Kbd, "Mouse device created at \\Device\\Mouse");
    }
}

pub fn register_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("mouse_ring_push_pop_fifo", {
        let r = MouseEventRing::new();
        test_true!(r.is_empty());
        for i in 0..10i32 {
            r.push(MouseEvent { dx: i, dy: -i, buttons: i as u32 & 7, flags: 0 });
        }
        test_eq!(r.len(), 10);
        for i in 0..10i32 {
            let ev = r.pop().unwrap();
            test_eq!(ev.dx, i);
            test_eq!(ev.dy, -i);
        }
        test_true!(r.pop().is_none());
    });

    test_case!("mouse_ring_overflow_drops_oldest", {
        let r = MouseEventRing::new();
        for i in 0..(MOUSE_RING_CAP as i32 + 1) {
            r.push(MouseEvent { dx: i, dy: 0, buttons: 0, flags: 0 });
        }
        test_eq!(r.len(), MOUSE_RING_CAP);
        test_eq!(r.dropped(), 1);
        test_eq!(r.pop().unwrap().dx, 1);
    });

    test_case!("mouse_event_abi_size", {
        test_eq!(core::mem::size_of::<MouseEvent>(), 16);
    });

    test_case!("mouse_abi_ids_and_handled_class", {
        test_eq!(crate::object::ObType::Mouse as u32, 25);
        test_eq!(crate::object::ObType::Mouse.to_str(), "MOUSE");
        test_eq!(crate::object::types::ObInfoClass::MousePoll as u32, 66);
    });

    test_case!("mouse_object_created_at_boot", {
        let id = crate::object::namespace::ob_lookup_path("\\Device\\Mouse")
            .map_err(|_| "mouse object missing")?;
        let obj = crate::object::ob_lookup(id).ok_or("mouse object not in table")?;
        test_eq!(obj.obj_type, crate::object::ObType::Mouse);
    });

    test_case!("mouse_ps2_packet_decoding", {
        // Positive dx/dy, left button pressed.
        let ev = decode_packet(0x09, 20, 10).unwrap();
        test_eq!(ev.dx, 20);
        test_eq!(ev.dy, -10);
        test_eq!(ev.buttons, MOUSE_BTN_LEFT);
        // Negative dx (sign bit 0x10), negative dy (0x20), right button.
        let ev = decode_packet(0x32, 0xFE, 0xFC).unwrap();
        test_eq!(ev.dx, -2);
        test_eq!(ev.dy, 4);
        test_eq!(ev.buttons, MOUSE_BTN_RIGHT);
        // Overflow bits reject the packet.
        test_true!(decode_packet(0x49, 1, 1).is_none());
    });

    test_case!("mouse_ps2_byte_framing", {
        reset_parser();
        let vt = crate::input::manager::active_vt();
        let ring = crate::input::manager::mouse_ring_for(vt).unwrap();
        while ring.pop().is_some() {}
        // Stray non-header bytes are ignored, then one valid packet is queued.
        ps2_byte(0xFA);
        ps2_byte(0x08);
        ps2_byte(12);
        ps2_byte(7);
        let ev = ring.pop().ok_or("missing mouse event")?;
        test_eq!(ev.dx, 12);
        test_eq!(ev.dy, -7);
        test_eq!(ev.buttons, 0);
        // Button release is an all-zero movement packet with buttons=0; it
        // must still be delivered so Ring 3 clears the pressed state.
        ps2_byte(0x08);
        ps2_byte(0);
        ps2_byte(0);
        let rel = ring.pop().ok_or("missing release event")?;
        test_eq!(rel.dx, 0);
        test_eq!(rel.dy, 0);
        test_eq!(rel.buttons, 0);
    });
}
