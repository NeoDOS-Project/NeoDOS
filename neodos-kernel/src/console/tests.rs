//! ANSI console tests.

use core::sync::atomic::Ordering;
use super::*;
use super::ansi::*;
use crate::input::manager;
use crate::input::vt::VtCellAttr;

fn reset_active_for_test() {
    restore_state(&ConsoleState::new());
    with_console_lock(|| manager::clear_shadow_for(crate::input::active_vt()));
}

fn other_vt(active: usize) -> usize {
    if active == 0 { 1 } else { 0 }
}

/// Rendering-path tests (graphics lock / IRQ safety).
pub fn register_render_tests() {
    use crate::test_case;
    use crate::test_eq;

    // Regression for the VBox "freeze after network init": the BSP timer IRQ
    // calls `cursor_timer_tick` -> `draw_cursor`, which used to take the
    // graphical-console lock with a blocking `lock()`. A thread that held that
    // lock (e.g. `scroll()` during a network-service console write) would be
    // interrupted by the timer, and the handler would spin forever on the same
    // CPU with interrupts disabled, wedging the BSP and freezing the system.
    //
    // Simulate the interrupted lock holder and run the IRQ-side path. Pre-fix
    // this never returns (deadlock); post-fix `draw_cursor` `try_lock`s, skips
    // the frame, and returns.
    test_case!("cursor_blink_irq_does_not_block_on_held_renderer", {
        let saved_enabled = CURSOR_BLINK_ENABLED.load(Ordering::SeqCst);
        let saved_visible = CURSOR_VISIBLE.load(Ordering::SeqCst);
        let saved_counter = CURSOR_BLINK_COUNTER.load(Ordering::SeqCst);

        CURSOR_BLINK_ENABLED.store(true, Ordering::SeqCst);
        CURSOR_BLINK_COUNTER.store(0, Ordering::SeqCst);

        {
            // The "interrupted thread" holds the renderer lock.
            let guard = crate::graphics::RENDERER.lock();
            // First tick is a blink boundary (counter 0 % INTERVAL == 0) and
            // would render the cursor if the lock were free.
            super::cursor_timer_tick();
            drop(guard);
        }

        // The tick ran to completion (no deadlock) and advanced the counter.
        test_eq!(CURSOR_BLINK_COUNTER.load(Ordering::SeqCst), 1);

        CURSOR_BLINK_ENABLED.store(saved_enabled, Ordering::SeqCst);
        CURSOR_VISIBLE.store(saved_visible, Ordering::SeqCst);
        CURSOR_BLINK_COUNTER.store(saved_counter, Ordering::SeqCst);
    });
}

// ── ANSI tests ────────────────────────────────────────────────────────────
pub fn register_ansi_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    test_case!("ansi_color_foreground", {
        let saved = save_state();

        // ESC[31m — red foreground
        print_str("\x1b[31m");
        test_eq!(ANSI_FG.load(Ordering::Relaxed), 1);

        // ESC[41m — red background
        print_str("\x1b[41m");
        test_eq!(ANSI_BG.load(Ordering::Relaxed), 1);

        // ESC[1m — bold
        print_str("\x1b[1m");
        test_true!(ANSI_BOLD.load(Ordering::Relaxed));

        // ESC[0m — reset
        print_str("\x1b[0m");
        test_eq!(ANSI_FG.load(Ordering::Relaxed), 7);
        test_eq!(ANSI_BG.load(Ordering::Relaxed), 0);
        test_eq!(ANSI_BOLD.load(Ordering::Relaxed), false);

        // ESC[91m — bright red foreground
        print_str("\x1b[91m");
        test_eq!(ANSI_FG.load(Ordering::Relaxed), 9);

        // ESC[107m — bright white background
        print_str("\x1b[107m");
        test_eq!(ANSI_BG.load(Ordering::Relaxed), 15);

        // ESC[1;32m — bold + green
        print_str("\x1b[0m");
        print_str("\x1b[1;32m");
        test_true!(ANSI_BOLD.load(Ordering::Relaxed));
        test_eq!(ANSI_FG.load(Ordering::Relaxed), 2);

        // ESC[39m — default fg
        print_str("\x1b[39m");
        test_eq!(ANSI_FG.load(Ordering::Relaxed), 7);

        // ESC[49m — default bg
        print_str("\x1b[49m");
        test_eq!(ANSI_BG.load(Ordering::Relaxed), 0);

        restore_state(&saved);
    });

    test_case!("ansi_cursor_position", {
        let saved = save_state();

        // ESC[10;20H — cursor to row 10, col 20
        print_str("\x1b[10;20H");
        test_eq!(ROW.load(Ordering::SeqCst), 9);
        test_eq!(COL.load(Ordering::SeqCst), 19);

        // ESC[H — cursor home
        print_str("\x1b[H");
        test_eq!(ROW.load(Ordering::SeqCst), 0);
        test_eq!(COL.load(Ordering::SeqCst), 0);

        // ESC[1;1H — explicit home
        print_str("\x1b[1;1H");
        test_eq!(ROW.load(Ordering::SeqCst), 0);
        test_eq!(COL.load(Ordering::SeqCst), 0);

        // ESC[f — alternative home
        print_str("\x1b[5;15f");
        test_eq!(ROW.load(Ordering::SeqCst), 4);
        test_eq!(COL.load(Ordering::SeqCst), 14);

        restore_state(&saved);
    });

    test_case!("ansi_clear_screen", {
        let saved = save_state();

        // Move cursor to known position
        print_str("\x1b[5;10H");
        test_eq!(ROW.load(Ordering::SeqCst), 4);
        test_eq!(COL.load(Ordering::SeqCst), 9);

        // ESC[2J — clear entire screen (resets cursor to home)
        print_str("\x1b[2J");
        test_eq!(ROW.load(Ordering::SeqCst), 0);
        test_eq!(COL.load(Ordering::SeqCst), 0);

        restore_state(&saved);
    });

    test_case!("ansi_256_color", {
        let saved = save_state();

        // ESC[38;5;82m — 256-color fg (green: index 82 = cube 1,3,4)
        print_str("\x1b[38;5;82m");
        let fg = ANSI_FG.load(Ordering::Relaxed);
        test_eq!(dec_mode(fg), CM_256);
        test_eq!(dec_val(fg), 82);
        test_eq!(xterm_256_to_rgb(82), 0x005FFF00);

        // ESC[48;5;196m — 256-color bg (bright red)
        print_str("\x1b[48;5;196m");
        let bg = ANSI_BG.load(Ordering::Relaxed);
        test_eq!(dec_mode(bg), CM_256);
        test_eq!(dec_val(bg), 196);
        test_eq!(xterm_256_to_rgb(196), 0xFF0000);

        // Reset clears extended colors
        print_str("\x1b[0m");
        test_eq!(ANSI_FG.load(Ordering::Relaxed), enc_color(CM_ANSI, 7));
        test_eq!(ANSI_BG.load(Ordering::Relaxed), enc_color(CM_ANSI, 0));

        restore_state(&saved);
    });

    test_case!("ansi_truecolor", {
        let saved = save_state();

        // ESC[38;2;100;200;50m — truecolor fg
        print_str("\x1b[38;2;100;200;50m");
        let fg = ANSI_FG.load(Ordering::Relaxed);
        test_eq!(dec_mode(fg), CM_TRUECOLOR);
        test_eq!(dec_val(fg), 0x64C832);

        // ESC[48;2;10;20;30m — truecolor bg
        print_str("\x1b[48;2;10;20;30m");
        let bg = ANSI_BG.load(Ordering::Relaxed);
        test_eq!(dec_mode(bg), CM_TRUECOLOR);
        test_eq!(dec_val(bg), 0x0A141E);

        // Reset clears truecolor
        print_str("\x1b[0m");
        test_eq!(ANSI_FG.load(Ordering::Relaxed), enc_color(CM_ANSI, 7));
        test_eq!(ANSI_BG.load(Ordering::Relaxed), enc_color(CM_ANSI, 0));

        restore_state(&saved);
    });

    // #1028: huge CSI parameters saturate and CUP/HVP clamps to console bounds.
    test_case!("ansi_huge_csi_params_clamped_no_scroll_panic", {
        let saved = save_state();
        let active = crate::input::active_vt();
        reset_active_for_test();
        print_str("A");
        test_eq!(manager::shadow_cell(active, 0, 0).unwrap().0, b'A');

        print_str("\x1b[99999999999999999999;99999999999999999999H");
        let max_row = console_max_row();
        let max_col = console_width();
        test_eq!(ROW.load(Ordering::SeqCst), max_row - 1);
        test_eq!(COL.load(Ordering::SeqCst), max_col - 1);

        // Huge relative moves and CHA also clamp instead of wrapping/panicking.
        print_str("\x1b[99999999999999A\x1b[99999999999999D");
        test_eq!(ROW.load(Ordering::SeqCst), 0);
        test_eq!(COL.load(Ordering::SeqCst), 0);
        print_str("\x1b[99999999999999B\x1b[99999999999999C\x1b[99999999999999G");
        test_eq!(ROW.load(Ordering::SeqCst), max_row - 1);
        test_eq!(COL.load(Ordering::SeqCst), max_col - 1);

        // Oversized numeric SGR parameter must not overflow/debug-panic.
        print_str("\x1b[1;999999999999999999999999m");
        test_true!(ANSI_BOLD.load(Ordering::Relaxed));

        // No scroll occurred: the 'A' written on row 0 is still there.
        test_eq!(manager::shadow_cell(active, 0, 0).unwrap().0, b'A');

        reset_active_for_test();
        restore_state(&saved);
    });

    // #1026: invalid UTF-8 is replaced, not dropped; return count stays exact.
    test_case!("stdout_invalid_utf8_replaced", {
        let saved = save_state();
        let active = crate::input::active_vt();
        reset_active_for_test();

        let n = write_bytes_for_vt(active, &[b'A', 0xFF, 0x80, b'B']);
        test_eq!(n, 4);
        test_eq!(manager::shadow_cell(active, 0, 0).unwrap().0, b'A');
        test_eq!(manager::shadow_cell(active, 0, 1).unwrap().0, b'?');
        test_eq!(manager::shadow_cell(active, 0, 2).unwrap().0, b'?');
        test_eq!(manager::shadow_cell(active, 0, 3).unwrap().0, b'B');
        test_eq!(COL.load(Ordering::SeqCst), 4);

        // Truncated sequence followed by ASCII: replacement then the ASCII byte.
        let n2 = write_bytes_for_vt(active, &[0xE2, 0x28]);
        test_eq!(n2, 2);
        test_eq!(manager::shadow_cell(active, 0, 4).unwrap().0, b'?');
        test_eq!(manager::shadow_cell(active, 0, 5).unwrap().0, b'(');
        test_eq!(COL.load(Ordering::SeqCst), 6);

        reset_active_for_test();
        restore_state(&saved);
    });

    // #1026: a multibyte UTF-8 char split across writes is reassembled per VT.
    test_case!("stdout_split_utf8_per_vt", {
        let saved = save_state();
        let active = crate::input::active_vt();
        let target = other_vt(active);
        let saved_target = manager::vt_console_state(target).unwrap();
        reset_active_for_test();
        with_console_lock(|| {
            manager::set_vt_console_state(target, ConsoleState::new());
            manager::clear_shadow_for(target);
        });

        // 'é' = C3 A9 split across two writes to the same VT.
        test_eq!(write_bytes_for_vt(active, &[0xC3]), 1);
        test_eq!(manager::shadow_cell(active, 0, 0).unwrap().0, 0);
        test_eq!(write_bytes_for_vt(active, &[0xA9]), 1);
        test_eq!(manager::shadow_cell(active, 0, 0).unwrap().0, 0xE9);
        test_eq!(COL.load(Ordering::SeqCst), 1);

        // '€' = E2 82 AC split 2 + 1.
        test_eq!(write_bytes_for_vt(active, &[0xE2, 0x82]), 2);
        test_eq!(write_bytes_for_vt(active, &[0xAC]), 1);
        test_eq!(manager::shadow_cell(active, 0, 1).unwrap().0, 0x80);
        test_eq!(COL.load(Ordering::SeqCst), 2);

        // Pending lead byte on active VT must not combine with another VT's byte.
        write_bytes_for_vt(active, &[0xC3]);
        write_bytes_for_vt(target, &[0xA9]);
        test_eq!(manager::shadow_cell(target, 0, 0).unwrap().0, b'?');
        test_eq!(manager::shadow_cell(active, 0, 2).unwrap().0, 0);
        write_bytes_for_vt(active, &[0xA9]);
        test_eq!(manager::shadow_cell(active, 0, 2).unwrap().0, 0xE9);
        test_eq!(COL.load(Ordering::SeqCst), 3);

        with_console_lock(|| {
            manager::clear_shadow_for(target);
            manager::set_vt_console_state(target, saved_target);
        });
        reset_active_for_test();
        restore_state(&saved);
    });

    // #1027: per-cell fg/bg/bold stored in shadow and kept per VT.
    test_case!("console_shadow_cell_attrs_per_vt", {
        let saved = save_state();
        let active = crate::input::active_vt();
        let target = other_vt(active);
        let saved_target = manager::vt_console_state(target).unwrap();
        reset_active_for_test();
        with_console_lock(|| {
            manager::set_vt_console_state(target, ConsoleState::new());
            manager::clear_shadow_for(target);
        });

        print_str("\x1b[1;31;44mX");
        let (ch, attr) = manager::shadow_cell(active, 0, 0).unwrap();
        test_eq!(ch, b'X');
        test_eq!(attr.fg, ANSI_COLORS[9]); // bold red -> bright red
        test_eq!(attr.bg, ANSI_COLORS[4]);
        test_true!(attr.bold);

        print_str("\x1b[0mY");
        let (ch_y, attr_y) = manager::shadow_cell(active, 0, 1).unwrap();
        test_eq!(ch_y, b'Y');
        test_eq!(attr_y, VtCellAttr::DEFAULT);

        // Colored write to another VT lands only on its own shadow.
        write_bytes_for_vt(target, b"\x1b[32;41mZ");
        let (ch_z, attr_z) = manager::shadow_cell(target, 0, 0).unwrap();
        test_eq!(ch_z, b'Z');
        test_eq!(attr_z.fg, ANSI_COLORS[2]);
        test_eq!(attr_z.bg, ANSI_COLORS[1]);
        test_true!(!attr_z.bold);
        test_eq!(manager::shadow_cell(active, 0, 0).unwrap().1, attr);

        // Clearing resets attributes too.
        with_console_lock(|| manager::clear_shadow_for(active));
        test_eq!(manager::shadow_cell(active, 0, 0).unwrap().1, VtCellAttr::DEFAULT);

        with_console_lock(|| {
            manager::clear_shadow_for(target);
            manager::set_vt_console_state(target, saved_target);
        });
        reset_active_for_test();
        restore_state(&saved);
    });

    // #992: writing to an inactive process VT updates its shadow/state but not
    // the active VT's shadow or cursor.
    test_case!("console_inactive_vt_write_updates_only_target_shadow", {
        let saved = save_state();
        let active = crate::input::active_vt();
        let target = other_vt(active);
        let saved_target = manager::vt_console_state(target).unwrap();
        reset_active_for_test();
        with_console_lock(|| {
            manager::set_vt_console_state(target, ConsoleState::new());
            manager::clear_shadow_for(target);
        });
        let active_row = ROW.load(Ordering::SeqCst);
        let active_col = COL.load(Ordering::SeqCst);

        let n = write_bytes_for_vt(target, b"HI");
        test_eq!(n, 2);
        test_eq!(manager::shadow_cell(target, 0, 0).unwrap().0, b'H');
        test_eq!(manager::shadow_cell(target, 0, 1).unwrap().0, b'I');
        let target_state = manager::vt_console_state(target).unwrap();
        test_eq!(target_state.row, 0);
        test_eq!(target_state.col, 2);
        // Active VT untouched.
        test_eq!(manager::shadow_cell(active, 0, 0).unwrap().0, 0);
        test_eq!(ROW.load(Ordering::SeqCst), active_row);
        test_eq!(COL.load(Ordering::SeqCst), active_col);

        with_console_lock(|| {
            manager::clear_shadow_for(target);
            manager::set_vt_console_state(target, saved_target);
        });
        reset_active_for_test();
        restore_state(&saved);
    });

    // #993: parser state is per VT; a partial escape on one VT is isolated.
    test_case!("ansi_parser_state_isolated_between_vts", {
        let saved = save_state();
        let active = crate::input::active_vt();
        let target = other_vt(active);
        let saved_target = manager::vt_console_state(target).unwrap();
        reset_active_for_test();
        with_console_lock(|| {
            manager::set_vt_console_state(target, ConsoleState::new());
            manager::clear_shadow_for(target);
        });

        // Incomplete CSI on active VT.
        write_bytes_for_vt(active, b"\x1b[");
        // Output to target VT must be interpreted as normal text, not CSI final.
        write_bytes_for_vt(target, b"AX");
        test_eq!(manager::shadow_cell(target, 0, 0).unwrap().0, b'A');
        test_eq!(manager::shadow_cell(target, 0, 1).unwrap().0, b'X');
        test_eq!(manager::vt_console_state(target).unwrap().col, 2);

        // Complete the active VT sequence: "31m" sets red, "Z" uses it.
        write_bytes_for_vt(active, b"31mZ");
        let (ch, attr) = manager::shadow_cell(active, 0, 0).unwrap();
        test_eq!(ch, b'Z');
        test_eq!(attr.fg, ANSI_COLORS[1]);

        with_console_lock(|| {
            manager::clear_shadow_for(target);
            manager::set_vt_console_state(target, saved_target);
        });
        reset_active_for_test();
        restore_state(&saved);
    });

    // #993: switch_vt saves/restores parser state along with cursor/colors.
    test_case!("vt_switch_preserves_partial_ansi_parser_state", {
        let old_active = crate::input::active_vt();
        let target = other_vt(old_active);
        let saved_active = save_state();
        let saved_target = manager::vt_console_state(target).unwrap();
        reset_active_for_test();
        with_console_lock(|| {
            manager::set_vt_console_state(target, ConsoleState::new());
            manager::clear_shadow_for(target);
        });

        // Leave the original VT mid-CSI.
        write_bytes_for_vt(old_active, b"\x1b[");
        crate::input::switch_vt(target);
        // The new active VT starts with a clean parser.
        write_bytes_for_vt(target, b"X");
        test_eq!(manager::shadow_cell(target, 0, 0).unwrap().0, b'X');
        // Leave target mid-CSI with parameter 31.
        write_bytes_for_vt(target, b"\x1b[31");

        crate::input::switch_vt(old_active);
        // Completing the old VT's sequence gives red "A".
        write_bytes_for_vt(old_active, b"31mA");
        let (ch, attr) = manager::shadow_cell(old_active, 0, 0).unwrap();
        test_eq!(ch, b'A');
        test_eq!(attr.fg, ANSI_COLORS[1]);

        // Target's partial sequence survived its VT switch too.
        crate::input::switch_vt(target);
        write_bytes_for_vt(target, b"mB");
        let (ch_b, attr_b) = manager::shadow_cell(target, 0, 1).unwrap();
        test_eq!(ch_b, b'B');
        test_eq!(attr_b.fg, ANSI_COLORS[1]);

        crate::input::switch_vt(old_active);
        with_console_lock(|| {
            manager::clear_shadow_for(old_active);
            manager::clear_shadow_for(target);
            manager::set_vt_console_state(target, saved_target);
        });
        restore_state(&saved_active);
    });

    // #1027: redraw_from_shadow_unlocked must honor each cell's stored
    // fg/bg attributes instead of the fixed ANSI_COLORS[7]/[0] pair.
    test_case!("console_redraw_uses_per_cell_shadow_attrs", {
        use crate::input::vt::{VtCellAttr, VtShadowBuffer};
        #[repr(align(64))]
        struct RedrawFb([u32; 16 * 16]);
        static mut REDRAW_FB: RedrawFb = RedrawFb([0; 16 * 16]);
        let frame = unsafe { core::ptr::addr_of_mut!(REDRAW_FB.0) as u64 };
        unsafe { core::ptr::write_bytes(frame as *mut u8, 0, 16 * 16 * 4); }
        let fb = crate::graphics::FramebufferInfo {
            base_address: frame, size: 16 * 16 * 4, width: 16, height: 16,
            stride: 16, bpp: 32, format: crate::graphics::FB_FORMAT_BGR,
            flags: 0, _reserved: [0; 5],
        };
        crate::graphics::with_test_console_renderer(fb, || {
            let mut shadow = VtShadowBuffer::new();
            shadow.chars[0][0] = b'A';
            shadow.attrs[0][0] = VtCellAttr { fg: 0xFF0000, bg: 0x0000FF, bold: true };
            shadow.chars[0][1] = b'B';
            shadow.attrs[0][1] = VtCellAttr { fg: 0x00FF00, bg: 0x000001, bold: false };
            crate::console::with_console_lock(|| {
                crate::console::redraw_from_shadow_unlocked(&shadow);
            });
        });

        let mut saw_fg_a = false;
        let mut saw_bg_a = false;
        let mut saw_fg_b = false;
        let mut saw_bg_b = false;
        for y in 0..16 {
            for x in 0..16 {
                let pixel = unsafe { *((frame as *const u32).add(y * 16 + x)) };
                if x < 8 {
                    if pixel == 0xFF0000 { saw_fg_a = true; }
                    if pixel == 0x0000FF { saw_bg_a = true; }
                } else if x < 16 {
                    if pixel == 0x00FF00 { saw_fg_b = true; }
                    if pixel == 0x000001 { saw_bg_b = true; }
                }
            }
        }
        test_true!(saw_fg_a && saw_bg_a && saw_fg_b && saw_bg_b);
    });
}
