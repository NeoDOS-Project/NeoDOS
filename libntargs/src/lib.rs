//! NT-style command switch parsing (AGENTS.md rule 17).
//!
//! NeoDOS userland commands use `/FLAG`, `/OPTION:value` and `/?`. This crate
//! is `no_std` and free of syscalls so the rules can be unit-tested on the
//! host, which the `.NXE` crates themselves cannot (`test = false`).

#![no_std]

/// True when `token` is a `/...` switch (including `/?`).
pub fn is_switch(token: &[u8]) -> bool {
    token.first() == Some(&b'/')
}

/// True when `token` is the GNU-style flag spelling we no longer accept.
pub fn is_gnu_flag(token: &[u8]) -> bool {
    token.first() == Some(&b'-')
}

/// Case-insensitive comparison of a switch token with `name` (`/HEAD`).
pub fn eq_switch(token: &[u8], name: &[u8]) -> bool {
    token.eq_ignore_ascii_case(name)
}

/// Value of a `/NAME:value` token, case-insensitive on the name.
///
/// Returns `None` when the token is a different switch or has no value. The
/// value keeps any further colons (`/DATA:https://...`).
pub fn switch_value<'a>(token: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    if token.len() > name.len()
        && token[name.len()] == b':'
        && token[..name.len()].eq_ignore_ascii_case(name)
    {
        Some(&token[name.len() + 1..])
    } else {
        None
    }
}

/// True when any whitespace-separated token is `/?`.
pub fn has_help(args: &[u8]) -> bool {
    match core::str::from_utf8(args) {
        Ok(text) => text.split_ascii_whitespace().any(|t| t == "/?"),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_is_only_the_nt_switch() {
        assert!(has_help(b"/?"));
        assert!(has_help(b"DIR /W /?"));
        assert!(has_help(b"  /?  "));
        assert!(!has_help(b"-h"));
        assert!(!has_help(b"--help"));
        assert!(!has_help(b"DIR -h"));
        assert!(!has_help(b""));
    }

    #[test]
    fn switches_are_case_insensitive() {
        assert!(eq_switch(b"/HEAD", b"/HEAD"));
        assert!(eq_switch(b"/head", b"/HEAD"));
        assert!(!eq_switch(b"-HEAD", b"/HEAD"));
        assert!(!eq_switch(b"/HEA", b"/HEAD"));
    }

    #[test]
    fn switch_values_stop_at_the_first_colon() {
        assert_eq!(switch_value(b"/MAX-TIME:2500", b"/max-time"), Some(&b"2500"[..]));
        assert_eq!(
            switch_value(b"/DATA:https://example.test/a", b"/DATA"),
            Some(&b"https://example.test/a"[..])
        );
        assert_eq!(switch_value(b"/DATA:", b"/DATA"), Some(&b""[..]));
        assert_eq!(switch_value(b"/DATA", b"/DATA"), None);
        assert_eq!(switch_value(b"/OUT:x", b"/DATA"), None);
    }

    #[test]
    fn per_command_switch_sets_are_nt() {
        // One positive and one negative per refactored command.
        let commands: &[(&str, &[&str])] = &[
            ("neocurl", &["/HEAD", "/INCLUDE", "/SILENT", "/DATA", "/OUT", "/MAX-TIME", "/MAX-BYTES", "/CA"]),
            ("uptime", &["/RAW", "/VERBOSE"]),
            ("ntpd", &["/ONCE"]),
            ("nxlocale", &["/LIST", "/SET", "/REGION"]),
            ("nxres", &["/LOCALES"]),
            ("nxverify", &["/ALL"]),
            ("neokey", &["/LIST"]),
            ("powercfg", &["/QUERY", "/SET", "/POLICY"]),
        ];
        for (command, flags) in commands {
            for flag in *flags {
                assert!(is_switch(flag.as_bytes()), "{command}: {flag}");
                assert!(!is_gnu_flag(flag.as_bytes()), "{command}: {flag}");
                let mut nt = [0u8; 64];
                nt[..2].copy_from_slice(b"/?");
                nt[2] = b' ';
                let n = flag.len();
                nt[3..3 + n].copy_from_slice(flag.as_bytes());
                assert!(has_help(&nt[..3 + n]));
                let mut gnu = [0u8; 64];
                gnu[..3].copy_from_slice(b"-h ");
                gnu[3..3 + n].copy_from_slice(flag.as_bytes());
                assert!(!has_help(&gnu[..3 + n]));
            }
        }
        assert_eq!(switch_value(b"/DATA:abc", b"/DATA"), Some(&b"abc"[..]));
        assert_eq!(switch_value(b"--data:abc", b"/DATA"), None);
    }

    #[test]
    fn switch_and_gnu_classification() {
        assert!(is_switch(b"/?"));
        assert!(is_switch(b"/ALL"));
        assert!(!is_switch(b"--all"));
        assert!(!is_switch(b"value"));
        assert!(is_gnu_flag(b"-h"));
        assert!(is_gnu_flag(b"--help"));
        assert!(!is_gnu_flag(b"/?"));
    }
}
