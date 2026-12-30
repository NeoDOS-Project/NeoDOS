//! Shared console input key decoding and line-history navigation helpers.
//!
//! The kernel encodes E0-prefixed keys as ANSI CSI sequences on the cooked VT
//! input stream (#391); legacy 0x01/0x02 up/down bytes remain accepted.

/// Decoded console input keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKey {
    /// Printable or other single-byte key.
    Byte(u8),
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Delete,
    PageUp,
    PageDown,
    Insert,
    Unknown,
}

/// Result of trying to decode one key from a byte prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyParse {
    /// A complete key and the number of bytes it consumed.
    Key(InputKey, usize),
    /// More bytes are required to finish an escape sequence.
    Incomplete,
}

/// Line-history navigation direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryAction {
    Previous,
    Next,
}

/// Result of applying a history navigation action to a browse cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryStep {
    /// Display the history entry at this (zero-based) logical index.
    Entry(i16),
    /// Leaving history browsing: restore the pending input line.
    RestorePending,
    /// Nothing to do (no history / already at the boundary).
    Ignore,
}

/// Decode one console key from `bytes`.
///
/// Supports ANSI CSI arrows (`ESC [ A..D`), Home/End (`ESC [ H/F`), editing
/// keys (`ESC [ 2~/3~/5~/6~`), SS3 Home/End, and legacy 0x01/0x02 history
/// bytes. Returns [`KeyParse::Incomplete`] when an escape sequence prefix is
/// not complete yet.
pub fn parse_input_key(bytes: &[u8]) -> KeyParse {
    if bytes.is_empty() {
        return KeyParse::Incomplete;
    }
    let b = bytes[0];
    let key = match b {
        0x01 => return KeyParse::Key(InputKey::Up, 1),
        0x02 => return KeyParse::Key(InputKey::Down, 1),
        0x0D | 0x0A => InputKey::Enter,
        0x08 | 0x7F => InputKey::Backspace,
        0x09 => InputKey::Tab,
        0x1B => return parse_escape(bytes),
        _ => InputKey::Byte(b),
    };
    KeyParse::Key(key, 1)
}

fn parse_escape(bytes: &[u8]) -> KeyParse {
    if bytes.len() < 2 {
        return KeyParse::Incomplete;
    }
    match bytes[1] {
        b'[' => parse_csi(bytes),
        b'O' => {
            if bytes.len() < 3 {
                return KeyParse::Incomplete;
            }
            let key = match bytes[2] {
                b'H' => InputKey::Home,
                b'F' => InputKey::End,
                b'A' => InputKey::Up,
                b'B' => InputKey::Down,
                b'C' => InputKey::Right,
                b'D' => InputKey::Left,
                _ => InputKey::Unknown,
            };
            KeyParse::Key(key, 3)
        }
        _ => KeyParse::Key(InputKey::Escape, 1),
    }
}

fn parse_csi(bytes: &[u8]) -> KeyParse {
    // ESC [ <params 0x30..=0x3F>* <final 0x40..=0x7E>
    let mut i = 2usize;
    while i < bytes.len() && (0x30..=0x3F).contains(&bytes[i]) {
        i += 1;
    }
    if i >= bytes.len() {
        return if bytes.len() < 8 { KeyParse::Incomplete } else { KeyParse::Key(InputKey::Unknown, bytes.len()) };
    }
    let params = &bytes[2..i];
    let final_byte = bytes[i];
    let key = match final_byte {
        b'A' => InputKey::Up,
        b'B' => InputKey::Down,
        b'C' => InputKey::Right,
        b'D' => InputKey::Left,
        b'H' => InputKey::Home,
        b'F' => InputKey::End,
        b'~' => match params {
            b"2" => InputKey::Insert,
            b"3" => InputKey::Delete,
            b"5" => InputKey::PageUp,
            b"6" => InputKey::PageDown,
            _ => InputKey::Unknown,
        },
        _ => InputKey::Unknown,
    };
    KeyParse::Key(key, i + 1)
}

impl InputKey {
    /// History navigation direction for Up/Down keys.
    pub fn history_action(self) -> Option<HistoryAction> {
        match self {
            InputKey::Up => Some(HistoryAction::Previous),
            InputKey::Down => Some(HistoryAction::Next),
            _ => None,
        }
    }
}

/// Apply a history navigation action to a mutable browse cursor (`-1` = not
/// browsing). Returns the history entry index to display, or a restore/ignore
/// directive when crossing the boundaries.
pub fn history_step(browse_pos: i16, count: u16, action: HistoryAction) -> HistoryStep {
    if count == 0 {
        return HistoryStep::Ignore;
    }
    let last = count as i16 - 1;
    match action {
        HistoryAction::Previous => {
            if browse_pos == -1 {
                HistoryStep::Entry(last)
            } else if browse_pos > 0 {
                HistoryStep::Entry(browse_pos - 1)
            } else {
                HistoryStep::Ignore
            }
        }
        HistoryAction::Next => {
            if browse_pos == -1 {
                HistoryStep::Ignore
            } else if browse_pos < last {
                HistoryStep::Entry(browse_pos + 1)
            } else {
                HistoryStep::RestorePending
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ansi_extended_sequences() {
        assert_eq!(parse_input_key(b"\x1b[A"), KeyParse::Key(InputKey::Up, 3));
        assert_eq!(parse_input_key(b"\x1b[B"), KeyParse::Key(InputKey::Down, 3));
        assert_eq!(parse_input_key(b"\x1b[C"), KeyParse::Key(InputKey::Right, 3));
        assert_eq!(parse_input_key(b"\x1b[D"), KeyParse::Key(InputKey::Left, 3));
        assert_eq!(parse_input_key(b"\x1b[H"), KeyParse::Key(InputKey::Home, 3));
        assert_eq!(parse_input_key(b"\x1b[F"), KeyParse::Key(InputKey::End, 3));
        assert_eq!(parse_input_key(b"\x1b[2~"), KeyParse::Key(InputKey::Insert, 4));
        assert_eq!(parse_input_key(b"\x1b[3~"), KeyParse::Key(InputKey::Delete, 4));
        assert_eq!(parse_input_key(b"\x1b[5~"), KeyParse::Key(InputKey::PageUp, 4));
        assert_eq!(parse_input_key(b"\x1b[6~"), KeyParse::Key(InputKey::PageDown, 4));
    }

    #[test]
    fn parse_legacy_and_plain_bytes() {
        assert_eq!(parse_input_key(&[0x01]), KeyParse::Key(InputKey::Up, 1));
        assert_eq!(parse_input_key(&[0x02]), KeyParse::Key(InputKey::Down, 1));
        assert_eq!(parse_input_key(b"a"), KeyParse::Key(InputKey::Byte(b'a'), 1));
        assert_eq!(parse_input_key(b"\r"), KeyParse::Key(InputKey::Enter, 1));
        assert_eq!(parse_input_key(b"\x7f"), KeyParse::Key(InputKey::Backspace, 1));
    }

    #[test]
    fn parse_escape_is_incremental() {
        assert_eq!(parse_input_key(b"\x1b"), KeyParse::Incomplete);
        assert_eq!(parse_input_key(b"\x1b["), KeyParse::Incomplete);
        assert_eq!(parse_input_key(b"\x1b[3"), KeyParse::Incomplete);
        assert_eq!(parse_input_key(b"\x1b[3~x"), KeyParse::Key(InputKey::Delete, 4));
    }

    #[test]
    fn history_navigation_up_down_restores_pending() {
        // Shell/readline history cursor model: -1 = editing the current line.
        let mut pos: i16 = -1;

        let up = parse_input_key(b"\x1b[A");
        assert_eq!(up, KeyParse::Key(InputKey::Up, 3));
        match up {
            KeyParse::Key(k, _) => match k.history_action() {
                Some(HistoryAction::Previous) => match history_step(pos, 2, HistoryAction::Previous) {
                    HistoryStep::Entry(idx) => pos = idx,
                    other => panic!("unexpected {other:?}"),
                },
                other => panic!("unexpected {other:?}"),
            },
            _ => panic!("expected key"),
        }
        assert_eq!(pos, 1);

        // Older entry, then stop at the oldest without wrapping.
        assert_eq!(history_step(pos, 2, HistoryAction::Previous), HistoryStep::Entry(0));
        assert_eq!(history_step(0, 2, HistoryAction::Previous), HistoryStep::Ignore);

        // Newer entry, then down past the newest restores the pending input.
        assert_eq!(history_step(0, 2, HistoryAction::Next), HistoryStep::Entry(1));
        assert_eq!(history_step(1, 2, HistoryAction::Next), HistoryStep::RestorePending);
        assert_eq!(history_step(-1, 2, HistoryAction::Next), HistoryStep::Ignore);
        assert_eq!(history_step(-1, 0, HistoryAction::Previous), HistoryStep::Ignore);

        // Legacy 0x01/0x02 map to the same actions.
        match parse_input_key(&[0x01]) {
            KeyParse::Key(InputKey::Up, 1) => {}
            other => panic!("unexpected {other:?}"),
        }
        match parse_input_key(&[0x02]) {
            KeyParse::Key(InputKey::Down, 1) => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}
