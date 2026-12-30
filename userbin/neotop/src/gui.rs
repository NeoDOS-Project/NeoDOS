//! Graphical NeoTop window-content provider.
//!
//! Launched automatically by the desktop shell when `neotop.nxe` is started
//! with stdout connected to a pipe (double-click on the NeoTop icon). The
//! provider renders a Win95-style client area into a local buffer and streams
//! RLE frames to the desktop window manager; the desktop owns frame, title bar
//! and dragging.

use core::cell::UnsafeCell;
use core::mem::size_of;
use libneodos::syscall::{
    self, CpuStatsEntry, ProcessInfoRaw, ProcSnapshotHeader, StatsHeader, PROC_SNAPSHOT_VERSION,
};
use libneodos::tr_id;

use crate::gfx::Canvas;
use crate::logic;
use crate::widgets::{bevel_raised, bevel_sunken};
const IDS_COL_THR: u32 = libneodos::i18n::key_id("neotop.col.thr");

use crate::window_proto::{
    pack_header, pack_run, CLIENT_H, CLIENT_PIXELS, CLIENT_W, HEADER_LEN, RUN_LEN,
};

struct ClientBuf(UnsafeCell<[u32; CLIENT_PIXELS]>);
// SAFETY: only the single provider thread accesses the buffer.
unsafe impl Sync for ClientBuf {}
static CLIENT: ClientBuf = ClientBuf(UnsafeCell::new([0u32; CLIENT_PIXELS]));

const MAX_ROWS: usize = 64;
const MAX_HISTORY: usize = logic::MAX_HISTORY;

#[derive(Clone, Copy)]
struct Row {
    pid: u32,
    name: [u8; syscall::PROC_NAME_MAX],
    threads: u32,
    pct: Option<u64>,
    wss: u64,
    commit: u64,
}

impl Row {
    const ZERO: Row = Row {
        pid: 0,
        name: [0; syscall::PROC_NAME_MAX],
        threads: 0,
        pct: None,
        wss: 0,
        commit: 0,
    };
}

struct FrameSummary {
    process_total: u32,
    thread_total: u32,
    truncated: bool,
    ok: bool,
    steal_success: u64,
    steal_attempts: u64,
    has_steal: bool,
}

fn push_dec(buf: &mut [u8], n: &mut usize, mut v: u64) {
    let mut tmp = [0u8; 20];
    let mut i = tmp.len();
    if v == 0 {
        tmp[0] = b'0';
        i = tmp.len() - 1;
    }
    while v > 0 && i > 0 {
        i -= 1;
        tmp[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    for &b in &tmp[i..] {
        if *n < buf.len() {
            buf[*n] = b;
            *n += 1;
        }
    }
}

fn push_str(buf: &mut [u8], n: &mut usize, s: &[u8]) {
    for &b in s {
        if *n < buf.len() {
            buf[*n] = b;
            *n += 1;
        }
    }
}

fn draw_right(c: &mut Canvas, x_right: i32, y: i32, text: &[u8], color: u32) {
    let x = x_right - text.len() as i32 * 8;
    c.draw_text(x, y, text, color, 1, false);
}

fn draw_u64(c: &mut Canvas, x_right: i32, y: i32, v: u64, color: u32) {
    let mut b = [0u8; 20];
    let n = libmath::format_u64(v, &mut b);
    draw_right(c, x_right, y, &b[..n], color);
}

fn draw_percent(c: &mut Canvas, x_right: i32, y: i32, pct: Option<u64>, color: u32) {
    let mut b = [0u8; 24];
    match pct {
        None => draw_right(c, x_right, y, tr_id!(crate::IDS_NA).as_bytes(), color),
        Some(v) => {
            let n = libmath::format_percent_x10(v, &mut b);
            if n < b.len() {
                b[n] = b'%';
                draw_right(c, x_right, y, &b[..n + 1], color);
            }
        }
    }
}

fn draw_client(pixels: &mut [u32], rows: &[Row], summary: &FrameSummary) {
    let mut c = Canvas::new(pixels, CLIENT_W as u32, CLIENT_H as u32);
    c.fill(0, 0, CLIENT_W, CLIENT_H, 0xC0C0C0);

    // Menu bar.
    c.draw_text(8, 2, b"File", 0x000000, 1, false);
    c.draw_text(48, 2, b"View", 0x000000, 1, false);
    c.draw_text(92, 2, b"Help", 0x000000, 1, false);
    c.hline(0, 20, CLIENT_W, 0x808080);
    c.hline(0, 21, CLIENT_W, 0xFFFFFF);

    // White list panel.
    let cx = 4;
    let cy = 24;
    let cw = CLIENT_W - 8;
    let ch = CLIENT_H - 24 - 24;
    bevel_sunken(&mut c, cx, cy, cw, ch);
    c.fill(cx + 3, cy + 3, cw - 6, ch - 6, 0xFFFFFF);

    let hx = cx + 4;
    let hy = cy + 4;
    let hw = cw - 8;
    bevel_raised(&mut c, hx, hy, hw, 20);
    c.draw_text(hx + 8, hy + 2, tr_id!(crate::IDS_COL_PID).as_bytes(), 0x000000, 1, false);
    c.draw_text(hx + 54, hy + 2, tr_id!(crate::IDS_COL_PROCESS).as_bytes(), 0x000000, 1, false);
    c.draw_text(hx + 286, hy + 2, tr_id!(IDS_COL_THR).as_bytes(), 0x000000, 1, false);
    c.draw_text(hx + 340, hy + 2, tr_id!(crate::IDS_COL_CPUPCT).as_bytes(), 0x000000, 1, false);
    c.draw_text(hx + 418, hy + 2, tr_id!(crate::IDS_COL_WSS).as_bytes(), 0x000000, 1, false);
    c.draw_text(hx + 492, hy + 2, tr_id!(crate::IDS_COL_COMMIT).as_bytes(), 0x000000, 1, false);

    if !summary.ok {
        c.draw_text(hx + 10, hy + 32, tr_id!(crate::IDS_ERR_STATS).as_bytes(), 0x800000, 1, false);
    } else {
        let rows_y = hy + 26;
        let max_rows = ((cy + ch - 8 - rows_y) / 18).max(0) as usize;
        for (i, row) in rows.iter().take(max_rows.min(15)).enumerate() {
            let ry = rows_y + i as i32 * 18;
            let selected = i == 0;
            let color = if selected { 0xFFFFFF } else { 0x000000 };
            if selected {
                c.fill(hx + 2, ry - 1, hw - 4, 17, 0x000080);
            }
            draw_u64(&mut c, hx + 42, ry, row.pid as u64, color);
            let mut name = [0u8; 32];
            let end = row.name.iter().position(|&b| b == 0).unwrap_or(row.name.len());
            let n = end.min(28);
            name[..n].copy_from_slice(&row.name[..n]);
            c.draw_text(hx + 54, ry, &name[..n], color, 1, false);
            draw_u64(&mut c, hx + 326, ry, row.threads as u64, color);
            draw_percent(&mut c, hx + 396, ry, row.pct, color);
            {
                let mut b = [0u8; 8];
                let s = logic::format_bytes(&mut b, row.wss);
                draw_right(&mut c, hx + 486, ry, s, color);
            }
            {
                let mut b = [0u8; 8];
                let s = logic::format_bytes(&mut b, row.commit);
                draw_right(&mut c, hx + 552, ry, s, color);
            }
        }
    }

    // Status bar.
    let sy = CLIENT_H - 22;
    bevel_sunken(&mut c, 4, sy, 330, 20);
    let mut line = [0u8; 64];
    let mut n = 0usize;
    if summary.ok {
        push_str(&mut line, &mut n, b"Processes: ");
        push_dec(&mut line, &mut n, summary.process_total as u64);
        push_str(&mut line, &mut n, b"  Threads: ");
        push_dec(&mut line, &mut n, summary.thread_total as u64);
        if summary.truncated {
            push_str(&mut line, &mut n, tr_id!(crate::IDS_TRUNCATED).as_bytes());
        }
    } else {
        push_str(&mut line, &mut n, tr_id!(crate::IDS_ERR_STATS).as_bytes());
    }
    c.draw_text(10, sy + 2, &line[..n], 0x000000, 1, false);

    bevel_sunken(&mut c, 338, sy, CLIENT_W - 342, 20);
    if summary.has_steal {
        let mut b = [0u8; 64];
        let mut bn = 0usize;
        push_str(&mut b, &mut bn, tr_id!(crate::IDS_STEAL).as_bytes());
        push_str(&mut b, &mut bn, b": ");
        push_dec(&mut b, &mut bn, summary.steal_success);
        push_str(&mut b, &mut bn, b"/");
        push_dec(&mut b, &mut bn, summary.steal_attempts);
        c.draw_text(344, sy + 2, &b[..bn], 0x000000, 1, false);
    }
}

fn write_all(data: &[u8]) -> bool {
    match syscall::sys_write(1, data) {
        Ok(n) => n == data.len(),
        Err(_) => false,
    }
}

fn send_frame(pixels: &[u32], frame_id: u32) -> bool {
    let mut out = [0u8; 256];
    let mut out_len = 0usize;
    let mut hdr = [0u8; HEADER_LEN];
    pack_header(&mut hdr, frame_id, CLIENT_W as u16, CLIENT_H as u16);
    out[..HEADER_LEN].copy_from_slice(&hdr);
    out_len += HEADER_LEN;
    let total = CLIENT_PIXELS;
    let mut idx = 0usize;
    let mut run = [0u8; RUN_LEN];
    while idx < total {
        let color = pixels[idx];
        let mut count = 1usize;
        while idx + count < total && count < 65535 && pixels[idx + count] == color {
            count += 1;
        }
        if out_len + RUN_LEN > out.len() {
            if !write_all(&out[..out_len]) {
                return false;
            }
            out_len = 0;
        }
        pack_run(&mut run, color, count as u16);
        out[out_len..out_len + RUN_LEN].copy_from_slice(&run);
        out_len += RUN_LEN;
        idx += count;
    }
    if out_len > 0 && !write_all(&out[..out_len]) {
        return false;
    }
    true
}

fn row_before(a: &Row, b: &Row) -> bool {
    let pa = a.pct.unwrap_or(0);
    let pb = b.pct.unwrap_or(0);
    if pa != pb {
        pa > pb
    } else {
        a.pid < b.pid
    }
}

fn sort_rows(rows: &mut [Row]) {
    for i in 1..rows.len() {
        let mut j = i;
        while j > 0 && row_before(&rows[j], &rows[j - 1]) {
            rows.swap(j, j - 1);
            j -= 1;
        }
    }
}

/// Render and stream NeoTop frames until the desktop closes the pipe.
pub fn run_provider() -> ! {
    let Some(fd) = syscall::ob_open_processes().ok() else {
        syscall::sys_exit(1);
    };
    let cpu_fd = syscall::ob_open_cpu_info().ok();

    let mut cpu_buf = [0u8; crate::CPU_BUF_LEN];
    let mut proc_buf = [0u8; crate::PROC_BUF_LEN];
    let mut history = logic::CpuHistory::new();
    let mut prev_wall: Option<u64> = None;
    let mut frame_id = 0u32;

    loop {
        let frame_wall = cpu_fd.and_then(|cfd| crate::read_wall_tick(cfd, &mut cpu_buf));
        let smp = cpu_fd.and_then(|cfd| crate::read_smp_stats(cfd, &mut cpu_buf));
        let wall_delta = match (prev_wall, frame_wall) {
            (Some(p), Some(c)) if c >= p => c - p,
            _ => 0,
        };

        let mut rows = [Row::ZERO; MAX_ROWS];
        let mut n_rows = 0usize;
        let mut cpu_times = [(0u32, 0u64); MAX_HISTORY];
        let mut n_cpu = 0usize;
        let mut summary = FrameSummary {
            process_total: 0,
            thread_total: 0,
            truncated: false,
            ok: false,
            steal_success: 0,
            steal_attempts: 0,
            has_steal: false,
        };
        if let Some(s) = smp {
            summary.has_steal = true;
            summary.steal_success = s.steal_success;
            summary.steal_attempts = s.steal_attempts;
        }

        if let Ok(n) = syscall::sys_ob_query_process_snapshot(fd, &mut proc_buf) {
            if n >= size_of::<ProcSnapshotHeader>() {
                if let Some(view) = crate::SnapshotView::parse(&proc_buf[..n]) {
                    summary.ok = true;
                    summary.process_total = view.hdr.process_total;
                    summary.thread_total = view.hdr.thread_total;
                    summary.truncated = view.hdr.truncated();
                    for i in 0..view.hdr.process_returned as usize {
                        let Some(p) = view.process(i) else { break };
                        if n_rows < MAX_ROWS {
                            rows[n_rows] = Row {
                                pid: p.pid,
                                name: p.name,
                                threads: p.thread_count,
                                pct: logic::cpu_percent_x10(history.prev(p.pid), p.cpu_time, wall_delta),
                                wss: p.working_set_bytes,
                                commit: p.committed_bytes,
                            };
                            n_rows += 1;
                        }
                        if n_cpu < MAX_HISTORY {
                            cpu_times[n_cpu] = (p.pid, p.cpu_time);
                            n_cpu += 1;
                        }
                    }
                    sort_rows(&mut rows[..n_rows]);
                }
            }
        }

        let pixels = unsafe {
            core::slice::from_raw_parts_mut(CLIENT.0.get() as *mut u32, CLIENT_PIXELS)
        };
        draw_client(pixels, &rows[..n_rows], &summary);
        if !send_frame(pixels, frame_id) {
            break;
        }
        frame_id = frame_id.wrapping_add(1);
        history.store(&cpu_times[..n_cpu]);
        prev_wall = frame_wall;

        if syscall::sys_sleep_ms(1000).is_err() {
            for _ in 0..1000 {
                syscall::sys_yield();
            }
        }
    }

    let _ = syscall::sys_close(fd);
    if let Some(cfd) = cpu_fd {
        let _ = syscall::sys_close(cfd);
    }
    syscall::sys_exit(0)
}
