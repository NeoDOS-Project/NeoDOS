//! A/B kernel boot-slot state shared by the bootloader, kernel and updater.
//!
//! Stored as a fixed 64-byte ASCII file at `EFI\NeoDOS\slot.cfg`. The fixed
//! size lets FAT32 overwrite it in place without allocating clusters. Unknown
//! lines are ignored so the format can grow compatibly.

use core::fmt::Write;

/// Maximum size of `slot.cfg`; always stored padded to exactly this length.
pub const SLOT_STATE_SIZE: usize = 64;
/// Maximum boot attempts before the bootloader reverts to the other slot.
pub const SLOT_TRIES_MAX: u8 = 3;
/// ESP path of the slot state file.
pub const SLOT_STATE_PATH: &str = "EFI\\NeoDOS\\slot.cfg";
/// Slot A kernel path (also the historical single-slot path).
pub const SLOT_A_PATH: &str = "EFI\\NeoDOS\\kernel.elf";
/// Slot B kernel path (preallocated fixed-size update slot).
pub const SLOT_B_PATH: &str = "EFI\\NeoDOS\\kernelb.elf";
/// Slot A index.
pub const SLOT_A: u8 = 0;
/// Slot B index.
pub const SLOT_B: u8 = 1;

/// Persistent A/B boot state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotState {
    /// Active slot (`SLOT_A` or `SLOT_B`).
    pub active: u8,
    /// Remaining boot attempts for the active slot (0 means exhausted).
    pub tries: u8,
}

impl Default for SlotState {
    fn default() -> Self {
        SlotState {
            active: SLOT_A,
            tries: SLOT_TRIES_MAX,
        }
    }
}

impl SlotState {
    /// Other slot (`A <-> B`).
    pub fn other(&self) -> u8 {
        1 - self.active.min(1)
    }

    /// Kernel file path for the active slot.
    pub fn kernel_path(&self) -> &'static str {
        if self.active == SLOT_A {
            SLOT_A_PATH
        } else {
            SLOT_B_PATH
        }
    }

    /// Path of a specific slot.
    pub fn path_for(slot: u8) -> &'static str {
        if slot == SLOT_A {
            SLOT_A_PATH
        } else {
            SLOT_B_PATH
        }
    }

    /// State to persist before jumping to a valid kernel: if `tries` is
    /// already zero switch slots first, then consume one attempt.
    pub fn next_boot(&self) -> (SlotState, bool) {
        let mut active = self.active.min(1);
        let mut tries = self.tries.min(SLOT_TRIES_MAX);
        let mut switched = false;
        if tries == 0 {
            active = 1 - active;
            tries = SLOT_TRIES_MAX;
            switched = true;
        }
        (
            SlotState {
                active,
                tries: tries.saturating_sub(1),
            },
            switched,
        )
    }

    /// State after falling back to the other slot because the selected kernel
    /// is missing or invalid (one attempt consumed immediately).
    pub fn fallback(&self) -> SlotState {
        SlotState {
            active: self.other(),
            tries: SLOT_TRIES_MAX.saturating_sub(1),
        }
    }

    /// State after a successful boot confirmation: reset the attempt budget.
    pub fn confirmed(&self) -> SlotState {
        SlotState {
            active: self.active.min(1),
            tries: SLOT_TRIES_MAX,
        }
    }

    /// Format as a fixed 64-byte `slot.cfg` image.
    pub fn encode(&self) -> [u8; SLOT_STATE_SIZE] {
        let mut out = [b'\n'; SLOT_STATE_SIZE];
        let text = if self.active == SLOT_A {
            "ACTIVE=A\nTRIES="
        } else {
            "ACTIVE=B\nTRIES="
        };
        let mut cursor = FixedCursor::new(&mut out);
        let _ = cursor.write_str(text);
        let tries = self.tries.min(SLOT_TRIES_MAX);
        let _ = cursor.write_fmt(format_args!("{}\n", tries));
        out
    }

    /// Parse a fixed-size or shorter `slot.cfg`; defaults for missing fields.
    /// Returns `None` only on malformed `ACTIVE`/`TRIES` values.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let text = core::str::from_utf8(bytes).ok()?;
        let mut state = SlotState::default();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            if key.eq_ignore_ascii_case("ACTIVE") {
                if value.eq_ignore_ascii_case("A") {
                    state.active = SLOT_A;
                } else if value.eq_ignore_ascii_case("B") {
                    state.active = SLOT_B;
                } else {
                    return None;
                }
            } else if key.eq_ignore_ascii_case("TRIES") {
                let tries = value.parse::<u8>().ok()?;
                if tries > SLOT_TRIES_MAX {
                    return None;
                }
                state.tries = tries;
            }
        }
        Some(state)
    }
}

struct FixedCursor<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> FixedCursor<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }
}

impl core::fmt::Write for FixedCursor<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() {
            if self.pos >= self.buf.len() {
                return Err(core::fmt::Error);
            }
            self.buf[self.pos] = b;
            self.pos += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_slot_a_with_full_tries() {
        let s = SlotState::default();
        assert_eq!(s.active, SLOT_A);
        assert_eq!(s.tries, SLOT_TRIES_MAX);
        assert_eq!(s.kernel_path(), SLOT_A_PATH);
        assert_eq!(SlotState::path_for(SLOT_B), SLOT_B_PATH);
    }

    #[test]
    fn encode_parse_roundtrip_fixed_64_bytes() {
        for state in [
            SlotState { active: SLOT_A, tries: 3 },
            SlotState { active: SLOT_B, tries: 2 },
            SlotState { active: SLOT_B, tries: 0 },
        ] {
            let encoded = state.encode();
            assert_eq!(encoded.len(), SLOT_STATE_SIZE);
            assert_eq!(SlotState::parse(&encoded), Some(state));
        }
    }

    #[test]
    fn parse_rejects_bad_values_and_ignores_unknown_lines() {
        assert_eq!(SlotState::parse(b"ACTIVE=C\nTRIES=1\n"), None);
        assert_eq!(SlotState::parse(b"ACTIVE=A\nTRIES=9\n"), None);
        let parsed = SlotState::parse(b"# comment\nACTIVE=b\nFOO=1\nTRIES=1\n").unwrap();
        assert_eq!(parsed, SlotState { active: SLOT_B, tries: 1 });
    }

    #[test]
    fn boot_attempts_decrement_then_switch() {
        let s = SlotState { active: SLOT_A, tries: 3 };
        let (s, sw) = s.next_boot();
        assert_eq!((s.active, s.tries, sw), (SLOT_A, 2, false));
        let (s, sw) = s.next_boot();
        assert_eq!((s.active, s.tries, sw), (SLOT_A, 1, false));
        let (s, sw) = s.next_boot();
        assert_eq!((s.active, s.tries, sw), (SLOT_A, 0, false));
        let (s, sw) = s.next_boot();
        assert_eq!((s.active, s.tries, sw), (SLOT_B, 2, true));
        assert_eq!(s.confirmed(), SlotState { active: SLOT_B, tries: 3 });
    }

    #[test]
    fn fallback_switches_slot_with_fresh_budget() {
        let s = SlotState { active: SLOT_B, tries: 0 };
        assert_eq!(s.fallback(), SlotState { active: SLOT_A, tries: 2 });
        assert_eq!(s.other(), SLOT_A);
    }
}
