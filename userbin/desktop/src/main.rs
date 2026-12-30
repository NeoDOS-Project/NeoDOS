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
mod termwin;
mod ui;
#[path = "../../ui-kit/widgets.rs"] mod widgets;
#[path = "../../ui-kit/window.rs"] mod window;
#[path = "../../ui-kit/window_proto.rs"] mod window_proto;
mod wm;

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

fn task_titles(
    wm: &wm::WindowManager,
    term: &termwin::TerminalWindow,
) -> ([&'static [u8]; 2], usize, Option<usize>, Option<usize>) {
    let empty: &'static [u8] = b"";
    let mut titles = [empty; 2];
    let mut count = 0usize;
    let mut neotop_idx = None;
    let mut term_idx = None;
    if wm.is_open() {
        titles[count] = b"NeoTop";
        neotop_idx = Some(count);
        count += 1;
    }
    if term.is_open() {
        titles[count] = termwin::NEOSHELL_TITLE;
        term_idx = Some(count);
        count += 1;
    }
    (titles, count, neotop_idx, term_idx)
}

fn poll_keyboard(term: &mut termwin::TerminalWindow) {
    if !term.is_visible() {
        return;
    }
    for _ in 0..4 {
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
                term.send_input(&buf[..n]);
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
    wm: &wm::WindowManager,
    term: &termwin::TerminalWindow,
    pointer: &mut cursor::Cursor,
) {
    let terminal = term_view(term).map(|view| (view, &term.term));
    ui::draw_desktop(canvas, selected_icon, neotop_view(wm), terminal);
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
            redraw_scene(&mut canvas, selected_icon, &wm, &term_win, &mut pointer);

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
            let mut last_click_ms: u64 = 0;
            let mut last_clock = taskbar::current_time();
            let mut clock_poll_ticks = 0u32;

            loop {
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

                        if term_win.is_visible() {
                            if let Some(action) = term_win.caption_at(pointer.x, pointer.y) {
                                handled_click = true;
                                match action {
                                    CaptionAction::Close => {
                                        term_win.close();
                                        write_str(b"[desktop] neoshell closed\r\n");
                                    }
                                    CaptionAction::Minimize => {
                                        term_win.minimize();
                                        write_str(b"[desktop] neoshell minimized\r\n");
                                    }
                                    CaptionAction::Maximize => {
                                        term_win.toggle_maximize();
                                    }
                                }
                                full_redraw = true;
                                cursor_damage = None;
                            } else if term_win.title_hit(pointer.x, pointer.y) {
                                handled_click = true;
                                term_win.start_drag(pointer.x, pointer.y);
                            }
                        }
                        if !handled_click && wm.is_visible() {
                            if let Some(action) = wm.caption_at(pointer.x, pointer.y) {
                                handled_click = true;
                                match action {
                                    CaptionAction::Close => {
                                        wm.close();
                                        write_str(b"[desktop] neotop closed\r\n");
                                    }
                                    CaptionAction::Minimize => {
                                        wm.minimize();
                                        write_str(b"[desktop] neotop minimized\r\n");
                                    }
                                    CaptionAction::Maximize => {
                                        wm.toggle_maximize();
                                    }
                                }
                                full_redraw = true;
                                cursor_damage = None;
                            } else if wm.title_hit(pointer.x, pointer.y) {
                                handled_click = true;
                                wm.start_drag(pointer.x, pointer.y);
                            }
                        }

                        if !handled_click {
                            let (titles, count, neotop_idx, term_idx) = task_titles(&wm, &term_win);
                            if let Some(hit) = taskbar::hit_task(&canvas, &titles[..count], pointer.x, pointer.y) {
                                handled_click = true;
                                if Some(hit) == neotop_idx {
                                    if wm.is_minimized() {
                                        wm.restore_minimized();
                                    } else {
                                        wm.minimize();
                                    }
                                } else if Some(hit) == term_idx {
                                    if term_win.is_minimized() {
                                        term_win.restore_minimized();
                                    } else {
                                        term_win.minimize();
                                    }
                                }
                                full_redraw = true;
                                cursor_damage = None;
                            }
                        }

                        if !handled_click {
                            if let Some(idx) = ui::hit_desktop_icon(pointer.x, pointer.y) {
                                let double = last_click_icon == Some(idx)
                                    && now.saturating_sub(last_click_ms) <= 500;
                                if idx == ui::NEOSHELL_ICON_INDEX && double {
                                    last_click_icon = None;
                                    selected_icon = Some(idx);
                                    if !term_win.is_open() {
                                        term_win.launch();
                                    } else if term_win.is_minimized() {
                                        term_win.restore_minimized();
                                    }
                                    full_redraw = true;
                                    cursor_damage = None;
                                } else if idx == ui::NEOTOP_ICON_INDEX && double {
                                    last_click_icon = None;
                                    selected_icon = Some(idx);
                                    if !wm.is_open() {
                                        wm.launch();
                                    } else if wm.is_minimized() {
                                        wm.restore_minimized();
                                    }
                                    full_redraw = true;
                                    cursor_damage = None;
                                } else if idx == ui::DOOMRS_ICON_INDEX && double {
                                    last_click_icon = None;
                                    selected_icon = Some(idx);
                                    launch_doom = true;
                                    break;
                                } else {
                                    last_click_icon = Some(idx);
                                    last_click_ms = now;
                                    if selected_icon != Some(idx) {
                                        selected_icon = Some(idx);
                                        full_redraw = true;
                                        cursor_damage = None;
                                    }
                                }
                            }
                        }
                    }

                    if final_buttons & 1 != 0 {
                        if wm.is_dragging() {
                            if let Some((ox, oy, nx, ny)) = wm.drag_to(pointer.x, pointer.y) {
                                full_redraw = true;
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

                poll_keyboard(&mut term_win);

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
                    redraw_scene(&mut canvas, selected_icon, &wm, &term_win, &mut pointer);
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
                            redraw_scene(&mut canvas, selected_icon, &wm, &term_win, &mut pointer);
                            let (wx, wy, ww, wh) = wm.rect();
                            present::present_damage(&display, &info, wx, wy, ww, wh);
                        }
                    }
                    wm::PipeEvent::Closed => {
                        redraw_scene(&mut canvas, selected_icon, &wm, &term_win, &mut pointer);
                        let _ = display.present(None);
                    }
                    wm::PipeEvent::None => {}
                }

                let term_was_open = term_win.is_open();
                let term_changed = term_win.poll_output();
                let term_now_open = term_win.is_open();
                if term_changed || term_was_open != term_now_open {
                    if term_was_open != term_now_open {
                        redraw_scene(&mut canvas, selected_icon, &wm, &term_win, &mut pointer);
                        let _ = display.present(None);
                    } else if term_win.is_visible() {
                        redraw_scene(&mut canvas, selected_icon, &wm, &term_win, &mut pointer);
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
    }
}
