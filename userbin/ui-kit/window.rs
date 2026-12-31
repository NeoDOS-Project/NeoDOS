//! Shared Win95 window frame, caption buttons and geometry state.

use crate::gfx::Canvas;
use crate::widgets::{bevel_raised, caption_button};

pub const FRAME_BORDER: i32 = 4;
pub const TITLE_BAR_H: i32 = 22;
pub const CLIENT_TOP: i32 = 28;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionAction {
    Minimize,
    Maximize,
    Close,
}

pub fn client_rect(x: i32, y: i32, w: i32, h: i32) -> (i32, i32, i32, i32) {
    (x + FRAME_BORDER, y + CLIENT_TOP, w - 8, h - 32)
}

pub fn draw_frame(
    c: &mut Canvas,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    title: &[u8],
    icon_kind: u8,
    icon_pixels: Option<&[u32]>,
    maximized: bool,
    active: bool,
) {
    bevel_raised(c, x, y, w, h);
    if active {
        c.fill_hgrad(x + FRAME_BORDER, y + FRAME_BORDER, w - 8, TITLE_BAR_H, 0x000080, 0x1084D0);
    } else {
        c.fill_hgrad(x + FRAME_BORDER, y + FRAME_BORDER, w - 8, TITLE_BAR_H, 0x808080, 0xB8B8B8);
    }
    if let Some(pixels) = icon_pixels {
        c.draw_argb_icon(x + 8, y + 7, 16, pixels);
    } else {
        c.draw_icon(x + 8, y + 7, 16, icon_kind);
    }
    c.draw_text(x + 28, y + 8, title, if active { 0xFFFFFF } else { 0xE0E0E0 }, 1, true);

    let bx = x + w - 22;
    caption_button(c, bx, y + 7, 2); // close
    caption_button(c, bx - 20, y + 7, if maximized { 3 } else { 1 }); // maximize / restore
    caption_button(c, bx - 40, y + 7, 0); // minimize
}

pub struct WindowState {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub minimized: bool,
    pub maximized: bool,
    dragging: bool,
    drag_off_x: i32,
    drag_off_y: i32,
    screen_w: i32,
    screen_h: i32,
    taskbar_h: i32,
}

impl WindowState {
    pub fn new(
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        screen_w: i32,
        screen_h: i32,
        taskbar_h: i32,
    ) -> Self {
        WindowState {
            x,
            y,
            w,
            h,
            minimized: false,
            maximized: false,
            dragging: false,
            drag_off_x: 0,
            drag_off_y: 0,
            screen_w,
            screen_h,
            taskbar_h,
        }
    }

    pub fn reset(&mut self, x: i32, y: i32) {
        self.x = x;
        self.y = y;
        self.minimized = false;
        self.maximized = false;
        self.dragging = false;
    }

    pub fn visible(&self) -> bool {
        !self.minimized
    }

    pub fn rect(&self) -> (i32, i32, i32, i32) {
        if self.maximized {
            (0, 0, self.screen_w, self.screen_h - self.taskbar_h)
        } else {
            (self.x, self.y, self.w, self.h)
        }
    }

    pub fn client_rect(&self) -> (i32, i32, i32, i32) {
        let (x, y, w, h) = self.rect();
        (x + FRAME_BORDER, y + CLIENT_TOP, w - 8, h - 32)
    }

    pub fn minimize(&mut self) {
        self.minimized = true;
        self.dragging = false;
    }

    pub fn restore_minimized(&mut self) {
        self.minimized = false;
    }

    pub fn toggle_maximize(&mut self) {
        self.maximized = !self.maximized;
        self.dragging = false;
    }

    pub fn caption_at(&self, px: i32, py: i32) -> Option<CaptionAction> {
        if !self.visible() {
            return None;
        }
        let (x, y, w, _h) = self.rect();
        let by = y + 7;
        if py < by || py >= by + 16 {
            return None;
        }
        let bx = x + w - 22;
        let hit = |x0: i32, action: CaptionAction| -> Option<CaptionAction> {
            if px >= x0 && px < x0 + 18 { Some(action) } else { None }
        };
        hit(bx, CaptionAction::Close)
            .or_else(|| hit(bx - 20, CaptionAction::Maximize))
            .or_else(|| hit(bx - 40, CaptionAction::Minimize))
    }

    pub fn title_hit(&self, px: i32, py: i32) -> bool {
        if !self.visible() {
            return false;
        }
        let (x, y, w, _h) = self.rect();
        if px < x + FRAME_BORDER
            || px >= x + w - FRAME_BORDER
            || py < y + FRAME_BORDER
            || py >= y + FRAME_BORDER + TITLE_BAR_H
        {
            return false;
        }
        self.caption_at(px, py).is_none()
    }

    pub fn start_drag(&mut self, px: i32, py: i32) {
        if !self.visible() || self.maximized {
            return;
        }
        self.dragging = true;
        self.drag_off_x = px - self.x;
        self.drag_off_y = py - self.y;
    }

    pub fn end_drag(&mut self) {
        self.dragging = false;
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    pub fn drag_to(&mut self, px: i32, py: i32) -> Option<(i32, i32, i32, i32)> {
        if !self.dragging || self.minimized || self.maximized {
            return None;
        }
        let old_x = self.x;
        let old_y = self.y;
        let max_x = (self.screen_w - self.w).max(0);
        let max_y = (self.screen_h - self.taskbar_h - self.h).max(0);
        let nx = (px - self.drag_off_x).clamp(0, max_x);
        let ny = (py - self.drag_off_y).clamp(0, max_y);
        if nx == old_x && ny == old_y {
            return None;
        }
        self.x = nx;
        self.y = ny;
        Some((old_x, old_y, nx, ny))
    }
}
