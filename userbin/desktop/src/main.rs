//! NeoDOS graphical desktop built on the Ring 3 display API (#465).
//!
//! Maps a 1024x768 XRGB8888 surface through `\\Device\\Display`, draws a
//! complete desktop shell into it, presents it to the GOP framebuffer and
//! keeps the graphics session alive.

#![no_std]
#![no_main]
#![cfg_attr(test, feature(custom_test_frameworks))]
#![cfg_attr(test, test_runner(noop_test_runner))]
#![cfg_attr(test, reexport_test_harness_main = "test_main")]

#[cfg(test)]
fn noop_test_runner(_tests: &[&dyn Fn()]) {
    loop {}
}

#[path = "../../ui-kit/cursor.rs"] mod cursor;
#[path = "../../ui-kit/font.rs"] mod font;
#[path = "../../ui-kit/icon.rs"] mod icon;
#[path = "../../ui-kit/gfx.rs"] mod gfx;
#[path = "../../ui-kit/present.rs"] mod present;
#[path = "../../ui-kit/taskbar.rs"] mod taskbar;
#[path = "../../ui-kit/term.rs"] mod term;
mod i18n_ids;
mod termwin;
mod ui;
#[path = "../../ui-kit/widgets.rs"] mod widgets;
#[path = "../../ui-kit/window.rs"] mod window;
#[path = "../../ui-kit/window_proto.rs"] mod window_proto;
mod wm;

use desktop::focus::{FocusManager, Rect, WindowId, MAX_WINDOWS};
use gfx::Canvas;
use libneodos::display::Display;
use libneodos::mouse::{Mouse, MouseEvent};
use libneodos::syscall;
use crate::window::CaptionAction;
use crate::window_proto::{WIN_H, WIN_W};

const DOOMRS_OB_PATH: &str =
    "\\Global\\FileSystem\\C:\\NeoDOS\\System\\Tools\\doomrs.nxe";

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_dec(mut v: i64) {
    if v < 0 {
        write_str(b"-");
        v = -v;
    }
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    if v == 0 {
        write_str(b"0");
        return;
    }
    while v > 0 && i > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    write_str(&buf[i..]);
}

fn log_info(tag: &[u8], info: &libneodos::display::DisplayInfo) {
    write_str(b"[desktop] ");
    write_str(tag);
    write_str(b" fb=");
    write_dec(info.fb_width as i64);
    write_str(b"x");
    write_dec(info.fb_height as i64);
    write_str(b" surface=");
    write_dec(info.surface_width as i64);
    write_str(b"x");
    write_dec(info.surface_height as i64);
    write_str(b"\r\n");
}

fn neotop_view(wm: &wm::WindowManager) -> Option<ui::DesktopWindow> {
    if !wm.is_open() {
        return None;
    }
    let (x, y, w, h) = wm.rect();
    Some(ui::DesktopWindow {
        x,
        y,
        w,
        h,
        maximized: wm.is_maximized(),
        minimized: wm.is_minimized(),
    })
}

fn term_view(term: &termwin::TerminalWindow) -> Option<ui::DesktopWindow> {
    if !term.is_open() {
        return None;
    }
    let (x, y, w, h) = term.rect();
    Some(ui::DesktopWindow {
        x,
        y,
        w,
        h,
        maximized: term.is_maximized(),
        minimized: term.is_minimized(),
    })
}

const EMPTY_VIEW: ui::WindowView<'static> = ui::WindowView {
    id: WindowId::NONE,
    content: ui::WindowContent::NeoTop(ui::DesktopWindow {
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        maximized: false,
        minimized: false,
    }),
    active: false,
};

/// Build the render list in stacking order (bottom first) from the generic
/// focus registry. Apps are looked up by opaque window id, so new window
/// types only need to add a content variant, not focus logic.
fn collect_views<'a>(
    focus: &FocusManager,
    wm: &'a wm::WindowManager,
    term: &'a termwin::TerminalWindow,
    neotop_id: Option<WindowId>,
    term_id: Option<WindowId>,
) -> ([ui::WindowView<'a>; MAX_WINDOWS], usize) {
    let mut views: [ui::WindowView<'a>; MAX_WINDOWS] = [EMPTY_VIEW; MAX_WINDOWS];
    let mut count = 0usize;
    for i in 0..focus.order_len() {
        let Some(id) = focus.order_id(i) else { continue };
        if count >= MAX_WINDOWS {
            break;
        }
        if Some(id) == term_id {
            if let Some(win) = term_view(term) {
                views[count] = ui::WindowView {
                    id,
                    content: ui::WindowContent::Terminal(win, &term.term),
                    active: focus.is_active(id),
                };
                count += 1;
            }
        } else if Some(id) == neotop_id {
            if let Some(win) = neotop_view(wm) {
                views[count] = ui::WindowView {
                    id,
                    content: ui::WindowContent::NeoTop(win),
                    active: focus.is_active(id),
                };
                count += 1;
            }
        }
    }
    (views, count)
}

fn sync_window_rects(
    focus: &mut FocusManager,
    wm: &wm::WindowManager,
    term: &termwin::TerminalWindow,
    neotop_id: Option<WindowId>,
    term_id: Option<WindowId>,
) {
    if let Some(id) = neotop_id {
        if wm.is_open() {
            let (x, y, w, h) = wm.rect();
            focus.update_rect(id, Rect { x, y, w, h });
        }
    }
    if let Some(id) = term_id {
        if term.is_open() {
            let (x, y, w, h) = term.rect();
            focus.update_rect(id, Rect { x, y, w, h });
        }
    }
}

fn set_rect(focus: &mut FocusManager, id: Option<WindowId>, rect: (i32, i32, i32, i32)) {
    if let Some(id) = id {
        focus.update_rect(
            id,
            Rect {
                x: rect.0,
                y: rect.1,
                w: rect.2,
                h: rect.3,
            },
        );
    }
}

/// Drain the VT keyboard queue every frame so keys typed while focus is on
/// the desktop (or on a minimized window) are not replayed later.
fn drain_keyboard(mut deliver: impl FnMut(&[u8])) {
    for _ in 0..16 {
        let mut fds = [syscall::PollFd {
            fd: 0,
            events: syscall::POLLIN,
            revents: 0,
        }];
        let ready = syscall::sys_poll(&mut fds, 0).unwrap_or(0);
        if ready == 0 || (fds[0].revents & syscall::POLLIN) == 0 {
            break;
        }
        let mut buf = [0u8; 32];
        match syscall::sys_read(0, &mut buf) {
            Ok(n) if n > 0 => {
                deliver(&buf[..n]);
                if n < buf.len() {
                    break;
                }
            }
            _ => break,
        }
    }
}

fn redraw_scene(
    canvas: &mut Canvas,
    selected_icon: Option<usize>,
    focus: &FocusManager,
    wm: &wm::WindowManager,
    term: &termwin::TerminalWindow,
    neotop_id: Option<WindowId>,
    term_id: Option<WindowId>,
    pointer: &mut cursor::Cursor,
) {
    let (views, count) = collect_views(focus, wm, term, neotop_id, term_id);
    ui::draw_desktop(canvas, selected_icon, &views[..count]);
    pointer.redraw_after_background_change(canvas);
}

/// Run DoomRS full-screen on this VT. The desktop releases its display
/// surface first; the child claims the same graphics VT, and when it exits the
/// outer desktop loop remaps and redraws.
fn run_doomrs() {
    write_str(b"[desktop] launching doomrs\r\n");
    let attrs = 0xFFu64 | (0xFFu64 << 8) | (0xFFu64 << 16);
    let child = match syscall::sys_ob_create(
        DOOMRS_OB_PATH,
        syscall::ob_type::PROCESS,
        None,
        attrs,
    ) {
        Ok(fd) => fd,
        Err(e) => {
            write_str(b"[desktop] doomrs spawn failed errno ");
            write_dec(e);
            write_str(b"\r\n");
            return;
        }
    };
    if let Err(e) = syscall::sys_ob_set_info(
        child,
        syscall::ObSetInfoClass::ProcessActivate,
        &[],
    ) {
        write_str(b"[desktop] doomrs activate failed errno ");
        write_dec(e);
        write_str(b"\r\n");
        let _ = syscall::ob_terminate_and_reap(child, 2_000);
        let _ = syscall::sys_close(child);
        return;
    }
    match syscall::sys_ob_wait(child) {
        Ok(()) => write_str(b"[desktop] doomrs exited\r\n"),
        Err(e) => {
            write_str(b"[desktop] doomrs wait failed errno ");
            write_dec(e);
            write_str(b"\r\n");
            let _ = syscall::ob_terminate_and_reap(child, 2_000);
        }
    }
    let _ = syscall::sys_close(child);
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    libneodos::i18n::i18n_init();
    libneodos::embed_catalogs!("desktop");
    let _ = libneodos::i18n::i18n_load("desktop");

    let display = match Display::open() {
        Ok(d) => d,
        Err(e) => {
            write_str(b"[desktop] open failed errno ");
            write_dec(e);
            write_str(b"\r\n");
            syscall::sys_exit(1);
        }
    };

    let mouse = Mouse::open().ok();
    if mouse.is_none() {
        write_str(b"[desktop] mouse unavailable\r\n");
    }

    let mut selected_icon: Option<usize> = None;
    let mut wm = wm::WindowManager::new();
    let mut term_win = termwin::TerminalWindow::new();
    let mut focus = FocusManager::new();
    let mut term_id: Option<WindowId> = None;
    let mut neotop_id: Option<WindowId> = None;
    let mut saved_focus: Option<WindowId> = None;
    ui::load_app_icons();
    let mut first_present = true;
    let mut logged_mouse = false;

    loop {
        let mut launch_doom = false;
        {
            let surface = match display.map(1024, 768) {
                Ok(s) => s,
                Err(e) => {
                    write_str(b"[desktop] map failed errno ");
                    write_dec(e);
                    write_str(b"\r\n");
                    syscall::sys_exit(2);
                }
            };

            // The graphics VT is claimed; dismiss the boot splash so the desktop
            // owns the framebuffer and the console suppresses text/cursor painting.
            let _ = libneodos::console::try_dismiss_boot_splash();

            let info = display.info().unwrap_or_default();
            log_info(if first_present { b"ready" } else { b"restored" }, &info);

            // Draw into the mapped back buffer and install the software pointer.
            let len = (surface.width as usize).saturating_mul(surface.height as usize);
            let pixels = unsafe { core::slice::from_raw_parts_mut(surface.base, len) };
            let mut canvas = Canvas::new(pixels, surface.width, surface.height);
            // VRDE converts absolute RDP pointer coordinates to relative PS/2
            // deltas starting from (0,0); spawn there so the guest cursor
            // tracks the host pointer 1:1 from the very first movement.
            let mut pointer = cursor::Cursor::spawn(&mut canvas, 0, 0);
            redraw_scene(
                &mut canvas,
                selected_icon,
                &focus,
                &wm,
                &term_win,
                neotop_id,
                term_id,
                &mut pointer,
            );

            if let Err(e) = display.present(None) {
                write_str(b"[desktop] present failed errno ");
                write_dec(e);
                write_str(b"\r\n");
                syscall::sys_exit(3);
            }

            write_str(b"[desktop] presented 1024x768 desktop\r\n");
            first_present = false;

            let mut events = [MouseEvent::NONE; 64];
            let mut last_buttons = 0u32;
            let mut last_click_icon: Option<usize> = None;
            let mut last_icon_focus: Option<WindowId> = None;
            let mut last_click_ms: u64 = 0;
            let mut last_clock = taskbar::current_time();
            let mut clock_poll_ticks = 0u32;

            loop {
                sync_window_rects(&mut focus, &wm, &term_win, neotop_id, term_id);
                let mut total_dx = 0i32;
                let mut total_dy = 0i32;
                let mut final_buttons = last_buttons;
                let mut left_press = false;
                let mut saw_event = false;
                if let Some(m) = mouse.as_ref() {
                    if let Ok(n) = m.poll(&mut events) {
                        for ev in &events[..n] {
                            saw_event = true;
                            if !logged_mouse {
                                logged_mouse = true;
                                write_str(b"[desktop] mouse event dx=");
                                write_dec(ev.dx as i64);
                                write_str(b" dy=");
                                write_dec(ev.dy as i64);
                                write_str(b" buttons=");
                                write_dec(ev.buttons as i64);
                                write_str(b"\r\n");
                            }
                            total_dx = total_dx.saturating_add(ev.dx);
                            total_dy = total_dy.saturating_add(ev.dy);
                            if ev.buttons != last_buttons {
                                if (ev.buttons & 1 != 0) && (last_buttons & 1 == 0) {
                                    left_press = true;
                                }
                                last_buttons = ev.buttons;
                                write_str(b"[desktop] mouse buttons=");
                                write_dec(ev.buttons as i64);
                                write_str(b"\r\n");
                            }
                            final_buttons = ev.buttons;
                        }
                    }
                }

                let mut full_redraw = false;
                let mut drag_damage: Option<(i32, i32, i32, i32)> = None;
                let mut cursor_damage: Option<(i32, i32, i32, i32)> = None;

                if saw_event {
                    let was_left = pointer.buttons & 1 != 0;
                    cursor_damage = pointer.apply_delta(&mut canvas, total_dx, total_dy, final_buttons);

                    if left_press {
                        let now = syscall::ob_uptime_ms().unwrap_or(0);
                        let mut handled_click = false;

                        // Any click inside the topmost window activates and
                        // raises it before dispatching caption/title actions.
                        if let Some(hit_id) = focus.hit_test(pointer.x, pointer.y) {
                            handled_click = true;
                            last_click_icon = None;
                            focus.activate(hit_id);
                            full_redraw = true;
                            cursor_damage = None;

                            if Some(hit_id) == term_id {
                                if let Some(action) = term_win.caption_at(pointer.x, pointer.y) {
                                    match action {
                                        CaptionAction::Close => {
                                            term_win.close();
                                            focus.unregister(hit_id);
                                            term_id = None;
                                            write_str(b"[desktop] neoshell closed\r\n");
                                        }
                                        CaptionAction::Minimize => {
                                            term_win.minimize();
                                            focus.set_minimized(hit_id, true);
                                            write_str(b"[desktop] neoshell minimized\r\n");
                                        }
                                        CaptionAction::Maximize => {
                                            term_win.toggle_maximize();
                                            set_rect(&mut focus, term_id, term_win.rect());
                                        }
                                    }
                                } else if term_win.title_hit(pointer.x, pointer.y) {
                                    term_win.start_drag(pointer.x, pointer.y);
                                }
                            } else if Some(hit_id) == neotop_id {
                                if let Some(action) = wm.caption_at(pointer.x, pointer.y) {
                                    match action {
                                        CaptionAction::Close => {
                                            wm.close();
                                            focus.unregister(hit_id);
                                            neotop_id = None;
                                            write_str(b"[desktop] neotop closed\r\n");
                                        }
                                        CaptionAction::Minimize => {
                                            wm.minimize();
                                            focus.set_minimized(hit_id, true);
                                            write_str(b"[desktop] neotop minimized\r\n");
                                        }
                                        CaptionAction::Maximize => {
                                            wm.toggle_maximize();
                                            set_rect(&mut focus, neotop_id, wm.rect());
                                        }
                                    }
                                } else if wm.title_hit(pointer.x, pointer.y) {
                                    wm.start_drag(pointer.x, pointer.y);
                                }
                            }
                        }

                        if !handled_click {
                            let hit_id = {
                                let (views, count) = collect_views(
                                    &focus, &wm, &term_win, neotop_id, term_id,
                                );
                                ui::task_hit(&canvas, &views[..count], pointer.x, pointer.y)
                            };
                            if let Some(id) = hit_id {
                                handled_click = true;
                                last_click_icon = None;
                                if focus.is_active(id) && !focus.is_minimized(id) {
                                    if Some(id) == term_id {
                                        term_win.minimize();
                                        write_str(b"[desktop] neoshell minimized\r\n");
                                    } else if Some(id) == neotop_id {
                                        wm.minimize();
                                        write_str(b"[desktop] neotop minimized\r\n");
                                    }
                                    focus.set_minimized(id, true);
                                } else if focus.is_minimized(id) {
                                    if Some(id) == term_id {
                                        term_win.restore_minimized();
                                        write_str(b"[desktop] neoshell restored\r\n");
                                    } else if Some(id) == neotop_id {
                                        wm.restore_minimized();
                                        write_str(b"[desktop] neotop restored\r\n");
                                    }
                                    focus.set_minimized(id, false);
                                    focus.activate(id);
                                } else {
                                    focus.activate(id);
                                }
                                full_redraw = true;
                                cursor_damage = None;
                            }
                        }

                        if !handled_click {
                            if let Some(idx) = ui::hit_desktop_icon(pointer.x, pointer.y) {
                                handled_click = true;
                                let double = last_click_icon == Some(idx)
                                    && now.saturating_sub(last_click_ms) <= 500;
                                if idx == ui::NEOSHELL_ICON_INDEX && double {
                                    last_click_icon = None;
                                    selected_icon = Some(idx);
                                    focus.clear_focus();
                                    if !term_win.is_open() {
                                        term_win.launch();
                                        if term_win.is_open() {
                                            let (x, y, w, h) = term_win.rect();
                                            if let Some(id) = focus.register(
                                                Rect { x, y, w, h },
                                                true,
                                            ) {
                                                term_id = Some(id);
                                                focus.activate(id);
                                            } else {
                                                term_win.close();
                                                write_str(b"[desktop] window table full\r\n");
                                            }
                                        }
                                    } else if term_win.is_minimized() {
                                        term_win.restore_minimized();
                                        if let Some(id) = term_id {
                                            focus.set_minimized(id, false);
                                            focus.activate(id);
                                        }
                                    } else if let Some(id) = term_id {
                                        focus.activate(id);
                                    }
                                    full_redraw = true;
                                    cursor_damage = None;
                                } else if idx == ui::NEOTOP_ICON_INDEX && double {
                                    last_click_icon = None;
                                    selected_icon = Some(idx);
                                    focus.clear_focus();
                                    if !wm.is_open() {
                                        wm.launch();
                                        if wm.is_open() {
                                            let (x, y, w, h) = wm.rect();
                                            if let Some(id) = focus.register(
                                                Rect { x, y, w, h },
                                                false,
                                            ) {
                                                neotop_id = Some(id);
                                                focus.activate(id);
                                            } else {
                                                wm.close();
                                                write_str(b"[desktop] window table full\r\n");
                                            }
                                        }
                                    } else if wm.is_minimized() {
                                        wm.restore_minimized();
                                        if let Some(id) = neotop_id {
                                            focus.set_minimized(id, false);
                                            focus.activate(id);
                                        }
                                    } else if let Some(id) = neotop_id {
                                        focus.activate(id);
                                    }
                                    full_redraw = true;
                                    cursor_damage = None;
                                } else if idx == ui::DOOMRS_ICON_INDEX && double {
                                    last_click_icon = None;
                                    selected_icon = Some(idx);
                                    saved_focus = last_icon_focus.take();
                                    focus.clear_focus();
                                    launch_doom = true;
                                    break;
                                } else {
                                    last_click_icon = Some(idx);
                                    last_click_ms = now;
                                    last_icon_focus = focus.focus_window();
                                    if selected_icon != Some(idx) {
                                        selected_icon = Some(idx);
                                        full_redraw = true;
                                        cursor_damage = None;
                                    }
                                    if focus.clear_focus() {
                                        full_redraw = true;
                                        cursor_damage = None;
                                    }
                                }
                            }
                        }

                        // Clicking the desktop/taskbar outside any window
                        // returns focus to the desktop.
                        if !handled_click {
                            last_click_icon = None;
                            if focus.clear_focus() {
                                full_redraw = true;
                                cursor_damage = None;
                            }
                        }
                    }

                    if final_buttons & 1 != 0 {
                        if wm.is_dragging() {
                            if let Some((ox, oy, nx, ny)) = wm.drag_to(pointer.x, pointer.y) {
                                full_redraw = true;
                                set_rect(&mut focus, neotop_id, wm.rect());
                                let ux0 = ox.min(nx);
                                let uy0 = oy.min(ny);
                                let ux1 = (ox + WIN_W).max(nx + WIN_W);
                                let uy1 = (oy + WIN_H).max(ny + WIN_H);
                                drag_damage = Some((ux0, uy0, ux1 - ux0, uy1 - uy0));
                                cursor_damage = None;
                            }
                        } else if term_win.is_dragging() {
                            if let Some((ox, oy, nx, ny)) = term_win.drag_to(pointer.x, pointer.y) {
                                full_redraw = true;
                                set_rect(&mut focus, term_id, term_win.rect());
                                let ux0 = ox.min(nx);
                                let uy0 = oy.min(ny);
                                let ux1 = (ox + termwin::TERM_W).max(nx + termwin::TERM_W);
                                let uy1 = (oy + termwin::TERM_H).max(ny + termwin::TERM_H);
                                drag_damage = Some((ux0, uy0, ux1 - ux0, uy1 - uy0));
                                cursor_damage = None;
                            }
                        }
                    }
                    if was_left && (final_buttons & 1 == 0) {
                        wm.end_drag();
                        term_win.end_drag();
                    }
                }

                let keyboard_target = focus.keyboard_target();
                let deliver_to_term = keyboard_target.is_some()
                    && keyboard_target == term_id
                    && term_win.is_visible();
                drain_keyboard(|bytes| {
                    if deliver_to_term {
                        term_win.send_input(bytes);
                    }
                });

                // Refresh the taskbar clock once per second even while idle.
                clock_poll_ticks = clock_poll_ticks.wrapping_add(1);
                if clock_poll_ticks >= 125 {
                    clock_poll_ticks = 0;
                    let clock = taskbar::current_time();
                    if clock != last_clock {
                        last_clock = clock;
                        full_redraw = true;
                    }
                }

                if full_redraw {
                    redraw_scene(
                        &mut canvas,
                        selected_icon,
                        &focus,
                        &wm,
                        &term_win,
                        neotop_id,
                        term_id,
                        &mut pointer,
                    );
                    if let Some((dx, dy, dw, dh)) = drag_damage {
                        present::present_damage(&display, &info, dx, dy, dw, dh);
                    } else {
                        let _ = display.present(None);
                    }
                } else if let Some((dx, dy, dw, dh)) = cursor_damage {
                    present::present_damage(&display, &info, dx, dy, dw, dh);
                }

                match wm.poll_pipe() {
                    wm::PipeEvent::Frame => {
                        if wm.is_visible() {
                            redraw_scene(
                                &mut canvas,
                                selected_icon,
                                &focus,
                                &wm,
                                &term_win,
                                neotop_id,
                                term_id,
                                &mut pointer,
                            );
                            let (wx, wy, ww, wh) = wm.rect();
                            present::present_damage(&display, &info, wx, wy, ww, wh);
                        }
                    }
                    wm::PipeEvent::Closed => {
                        if let Some(id) = neotop_id.take() {
                            focus.unregister(id);
                        }
                        redraw_scene(
                            &mut canvas,
                            selected_icon,
                            &focus,
                            &wm,
                            &term_win,
                            neotop_id,
                            term_id,
                            &mut pointer,
                        );
                        let _ = display.present(None);
                    }
                    wm::PipeEvent::None => {}
                }

                let term_was_open = term_win.is_open();
                let term_changed = term_win.poll_output();
                let term_now_open = term_win.is_open();
                if term_was_open && !term_now_open {
                    if let Some(id) = term_id.take() {
                        focus.unregister(id);
                    }
                }
                if term_changed || term_was_open != term_now_open {
                    if term_was_open != term_now_open {
                        redraw_scene(
                            &mut canvas,
                            selected_icon,
                            &focus,
                            &wm,
                            &term_win,
                            neotop_id,
                            term_id,
                            &mut pointer,
                        );
                        let _ = display.present(None);
                    } else if term_win.is_visible() {
                        redraw_scene(
                            &mut canvas,
                            selected_icon,
                            &focus,
                            &wm,
                            &term_win,
                            neotop_id,
                            term_id,
                            &mut pointer,
                        );
                        let (wx, wy, ww, wh) = term_win.rect();
                        present::present_damage(&display, &info, wx, wy, ww, wh);
                    }
                }

                if syscall::sys_sleep_ms(8).is_err() {
                    syscall::sys_yield();
                }
            }
        }

        if !launch_doom {
            syscall::sys_sleep_ms(16);
            continue;
        }
        if let Err(e) = display.free_buffer() {
            write_str(b"[desktop] free_buffer failed errno ");
            write_dec(e);
            write_str(b"\r\n");
        }
        run_doomrs();
        // Keys typed while the game owned the VT must not leak to NeoShell
        // when the desktop remaps its surface.
        drain_keyboard(|_| {});
        if let Some(id) = saved_focus.take() {
            focus.activate(id);
        }
    }
}
