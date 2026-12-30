//! Console input key helpers shared with NeoShell's readline.

pub use libneoutil::input::{
    history_step, parse_input_key, HistoryAction, HistoryStep, InputKey, KeyParse,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_history_up_down_sequences() {
        // Up/Down emitted by the kernel (#391) navigate shell history and Down
        // past the newest entry restores the pending line.
        let mut browse = -1i16;
        let mut pending = b"typing".to_vec();
        let mut shown = pending.clone();

        for seq in [&b"\x1b[A"[..], &b"\x1b[A"[..], &b"\x1b[B"[..], &b"\x1b[B"[..]] {
            let key = match parse_input_key(seq) {
                KeyParse::Key(k, used) => {
                    assert_eq!(used, seq.len());
                    k
                }
                _ => panic!("incomplete key sequence"),
            };
            match key.history_action() {
                Some(HistoryAction::Previous) => {
                    match history_step(browse, 2, HistoryAction::Previous) {
                        HistoryStep::Entry(pos) => {
                            if browse == -1 {
                                pending = shown.clone();
                            }
                            browse = pos;
                            shown = if pos == 1 { b"second".to_vec() } else { b"first".to_vec() };
                        }
                        _ => {}
                    }
                }
                Some(HistoryAction::Next) => {
                    match history_step(browse, 2, HistoryAction::Next) {
                        HistoryStep::Entry(pos) => {
                            browse = pos;
                            shown = if pos == 1 { b"second".to_vec() } else { b"first".to_vec() };
                        }
                        HistoryStep::RestorePending => {
                            browse = -1;
                            shown = pending.clone();
                        }
                        HistoryStep::Ignore => {}
                    }
                }
                None => panic!("not a history key"),
            }
        }
        assert_eq!(browse, -1);
        assert_eq!(shown, b"typing");
    }

    #[test]
    fn shell_accepts_legacy_history_bytes() {
        assert_eq!(parse_input_key(&[0x01]), KeyParse::Key(InputKey::Up, 1));
        assert_eq!(parse_input_key(&[0x02]), KeyParse::Key(InputKey::Down, 1));
    }
}
