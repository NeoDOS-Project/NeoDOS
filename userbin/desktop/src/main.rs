//! NeoDOS graphical desktop demo built on the Ring 3 display API (#465).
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
mod ui;
#[path = "../../ui-kit/widgets.rs"] mod widgets;
#[path = "../../ui-kit/window.rs"] mod window;
#[path = "../../ui-kit/window_proto.rs"] mod window_proto;
mod wm;

use gfx::Canvas;
use libneodos::display::{Display, DisplayInfo};
use libneodos::mouse::{Mouse, MouseEvent};
use libneodos::syscall;
use crate::window::CaptionAction;
use crate::window_proto::{WIN_H, WIN_W};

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

    let surface = match display.map(1024, 768) {
        Ok(s) => s,
        Err(e) => {
            write_str(b"[desktop] map failed errno ");
            write_dec(e);
            write_str(b"\r\n");
            syscall::sys_exit(2);
        }
    };

    // The graphics VT is claimed; dismiss the boot splash so the desktop owns
    // the framebuffer and the console suppresses text/cursor painting.
    let _ = libneodos::console::try_dismiss_boot_splash();

    let info = display.info().unwrap_or_default();
    log_info(b"ready", &info);

    let mouse = Mouse::open().ok();
    if mouse.is_none() {
        write_str(b"[desktop] mouse unavailable\r\n");
    }

    // Draw into the mapped back buffer and install the software pointer.
    let len = (surface.width as usize).saturating_mul(surface.height as usize);
    let pixels = unsafe { core::slice::from_raw_parts_mut(surface.base, len) };
    let mut canvas = Canvas::new(pixels, surface.width, surface.height);
    let mut selected_icon: Option<usize> = None;
    let mut wm = wm::WindowManager::new();
    ui::load_neotop_icon();
    ui::draw_desktop(&mut canvas, selected_icon, None);
    let mut pointer = cursor::Cursor::spawn(&mut canvas, 512, 384);

    if let Err(e) = display.present(None) {
        write_str(b"[desktop] present failed errno ");
        write_dec(e);
        write_str(b"\r\n");
        syscall::sys_exit(3);
    }

    write_str(b"[desktop] presented 1024x768 desktop\r\n");

    // Desktop event loop: poll mouse + external app pipe, coalesce pointer
    // motion, manage dragging/double-click and present damage rectangles.
    let mut events = [MouseEvent::NONE; 64];
    let mut logged_mouse = false;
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
                let mut handled_window_click = false;
                if wm.is_visible() {
                    if let Some(action) = wm.caption_at(pointer.x, pointer.y) {
                        handled_window_click = true;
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
                                if wm.is_maximized() {
                                    write_str(b"[desktop] neotop maximized\r\n");
                                } else {
                                    write_str(b"[desktop] neotop unmaximized\r\n");
                                }
                            }
                        }
                        full_redraw = true;
                        cursor_damage = None;
                    } else if wm.title_hit(pointer.x, pointer.y) {
                        handled_window_click = true;
                        wm.start_drag(pointer.x, pointer.y);
                    }
                }
                if !handled_window_click
                    && wm.is_open()
                    && taskbar::hit_task_button(&canvas, b"NeoTop", pointer.x, pointer.y)
                {
                    if wm.is_minimized() {
                        wm.restore_minimized();
                        write_str(b"[desktop] neotop restored\r\n");
                    } else {
                        wm.minimize();
                        write_str(b"[desktop] neotop minimized\r\n");
                    }
                    full_redraw = true;
                    cursor_damage = None;
                }
                if !handled_window_click
                    && !taskbar::hit_task_button(&canvas, b"NeoTop", pointer.x, pointer.y)
                {
                    if let Some(idx) = ui::hit_desktop_icon(pointer.x, pointer.y) {
                        let double = last_click_icon == Some(idx)
                            && now.saturating_sub(last_click_ms) <= 500;
                        if idx == 4 && double {
                            last_click_icon = None;
                            selected_icon = Some(idx);
                            if !wm.is_open() {
                                wm.launch();
                            } else if wm.is_minimized() {
                                wm.restore_minimized();
                            }
                            full_redraw = true;
                            cursor_damage = None;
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

            if wm.is_dragging() && (final_buttons & 1 != 0) {
                if let Some((ox, oy, nx, ny)) = wm.drag_to(pointer.x, pointer.y) {
                    full_redraw = true;
                    let ux0 = ox.min(nx);
                    let uy0 = oy.min(ny);
                    let ux1 = (ox + WIN_W).max(nx + WIN_W);
                    let uy1 = (oy + WIN_H).max(ny + WIN_H);
                    drag_damage = Some((ux0, uy0, ux1 - ux0, uy1 - uy0));
                    cursor_damage = None;
                }
            }
            if was_left && (final_buttons & 1 == 0) {
                wm.end_drag();
            }
        }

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
            redraw_scene(&mut canvas, selected_icon, &wm, &mut pointer);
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
                    redraw_scene(&mut canvas, selected_icon, &wm, &mut pointer);
                    let (wx, wy, ww, wh) = wm.rect();
                    present::present_damage(&display, &info, wx, wy, ww, wh);
                }
            }
            wm::PipeEvent::Closed => {
                redraw_scene(&mut canvas, selected_icon, &wm, &mut pointer);
                let _ = display.present(None);
            }
            wm::PipeEvent::None => {}
        }

        if syscall::sys_sleep_ms(8).is_err() {
            syscall::sys_yield();
        }
    }
}

fn redraw_scene(
    canvas: &mut Canvas,
    selected_icon: Option<usize>,
    wm: &wm::WindowManager,
    pointer: &mut cursor::Cursor,
) {
    let view = if wm.is_open() {
        let (x, y, w, h) = wm.rect();
        Some(ui::DesktopWindow {
            x,
            y,
            w,
            h,
            maximized: wm.is_maximized(),
            minimized: wm.is_minimized(),
        })
    } else {
        None
    };
    ui::draw_desktop(canvas, selected_icon, view);
    pointer.redraw_after_background_change(canvas);
}
