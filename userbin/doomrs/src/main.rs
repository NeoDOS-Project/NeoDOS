//! DoomRS — a safe-Rust Doom engine port for NeoDOS, packaged as an NXP app.
//!
//! The engine modules come from the GPL-2.0 `linuxdoom-1.10` Rust port and
//! run no_std over the NeoDOS display, raw keyboard, mouse and file APIs.

#![no_std]
#![no_main]

extern crate alloc;

mod audio;
mod info;
mod math;
mod play;
mod render;
mod tables;
mod video;
mod wad;

use alloc::format;
use alloc::string::{String, ToString};
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicPtr, Ordering};
use libneodos::{args, mem, syscall};

use audio::NullSound;
use play::game::Engine;
use play::Skill;
use video::{DisplayWindow, InputState};
use wad::Wad;

/// Fixed-arena allocator: reserve the process heap once via `sbrk` and serve
/// every Rust allocation from free lists inside it. Calling `sbrk` per small
/// Vec allocation made sprite loading take tens of seconds on NeoDOS.
struct ArenaAlloc;

const ARENA_BYTES: usize = 0xB8_0000; // 11.5 MiB of the 12 MiB process heap
const CLASSES: usize = 18;
const CLASS_MIN: usize = 16;
const MAX_CLASS_SIZE: usize = CLASS_MIN << (CLASSES - 1); // 2 MiB

static ARENA_BASE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static ARENA_POS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static FREE: [AtomicPtr<u8>; CLASSES] =
    [const { AtomicPtr::new(core::ptr::null_mut()) }; CLASSES];

fn init_arena() -> bool {
    match mem::sbrk(ARENA_BYTES as i64) {
        Ok(base) => {
            ARENA_BASE.store(base as usize, Ordering::Relaxed);
            ARENA_POS.store(0, Ordering::Relaxed);
            true
        }
        Err(_) => false,
    }
}

fn class_of(size: usize) -> Option<usize> {
    let mut class = CLASS_MIN;
    let mut index = 0;
    while index < CLASSES {
        if size <= class {
            return Some(index);
        }
        class *= 2;
        index += 1;
    }
    None
}

fn class_size(index: usize) -> usize {
    CLASS_MIN << index
}

unsafe fn arena_bump(size: usize, align: usize) -> *mut u8 {
    let base = ARENA_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return core::ptr::null_mut();
    }
    let align = align.max(1);
    loop {
        let pos = ARENA_POS.load(Ordering::Relaxed);
        let start = (base + pos + align - 1) & !(align - 1);
        let end = match start.checked_add(size) {
            Some(e) if e <= base + ARENA_BYTES => e,
            _ => return core::ptr::null_mut(),
        };
        if ARENA_POS
            .compare_exchange(pos, end - base, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return start as *mut u8;
        }
    }
}

unsafe impl GlobalAlloc for ArenaAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(1);
        if layout.align() > 16 {
            return Self::bump(size, layout.align());
        }
        if let Some(index) = class_of(size) {
            let head = FREE[index].load(Ordering::Relaxed);
            if !head.is_null() {
                let next = (head as *mut *mut u8).read() as *mut u8;
                FREE[index].store(next, Ordering::Relaxed);
                return head;
            }
            return arena_bump(class_size(index), 16);
        }
        Self::bump(size, 16)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if ptr.is_null() || layout.align() > 16 {
            return;
        }
        let size = layout.size().max(1);
        if let Some(index) = class_of(size) {
            let head = FREE[index].load(Ordering::Relaxed);
            (ptr as *mut *mut u8).write(head);
            FREE[index].store(ptr, Ordering::Relaxed);
        }
    }
}

impl ArenaAlloc {
    unsafe fn bump(size: usize, align: usize) -> *mut u8 {
        arena_bump(size, align)
    }
}

#[global_allocator]
static ALLOC: ArenaAlloc = ArenaAlloc;

const USAGE: &str = "DoomRS [/IWAD:<path>] [/SKILL:<1-5>] [/WARP:<ep>:<map>] [/TICS:<n>]\r\n";

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

struct Cli {
    iwad: Option<String>,
    skill: Skill,
    warp: Option<(u8, u8)>,
    tics: Option<usize>,
    help: bool,
}

fn parse_unsigned(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 9 {
        return None;
    }
    let mut v = 0u32;
    for b in s.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(v)
}

fn parse_cli(raw: &str) -> Result<Cli, String> {
    let mut cli = Cli { iwad: None, skill: Skill::Medium, warp: None, tics: None, help: false };
    for token in raw.split_ascii_whitespace() {
        if token.eq_ignore_ascii_case("/?") || token.eq_ignore_ascii_case("/HELP") {
            cli.help = true;
        } else if let Some(v) = token.strip_prefix("/IWAD:").or_else(|| token.strip_prefix("/iwad:")) {
            if v.is_empty() { return Err("/IWAD requires a path".into()); }
            cli.iwad = Some(v.to_string());
        } else if let Some(v) = token.strip_prefix("/SKILL:").or_else(|| token.strip_prefix("/skill:")) {
            cli.skill = match parse_unsigned(v) {
                Some(1) => Skill::Baby,
                Some(2) => Skill::Easy,
                Some(3) => Skill::Medium,
                Some(4) => Skill::Hard,
                Some(5) => Skill::Nightmare,
                _ => return Err("/SKILL must be 1..5".into()),
            };
        } else if let Some(v) = token.strip_prefix("/WARP:").or_else(|| token.strip_prefix("/warp:")) {
            let mut parts = v.split(':');
            let ep = parse_unsigned(parts.next().unwrap_or(""));
            let map = parse_unsigned(parts.next().unwrap_or(""));
            match (ep, map) {
                (Some(e), Some(m)) if e >= 1 && e <= 9 && m >= 1 && m <= 99 => {
                    cli.warp = Some((e as u8, m as u8));
                }
                _ => return Err("/WARP expects /WARP:<ep>:<map>".into()),
            }
        } else if let Some(v) = token.strip_prefix("/TICS:").or_else(|| token.strip_prefix("/tics:")) {
            let n = parse_unsigned(v).ok_or_else(|| "/TICS expects a number".to_string())?;
            cli.tics = Some(n as usize);
        } else {
            return Err(format!("unknown argument: {token}"));
        }
    }
    Ok(cli)
}

fn load_wad(cli: &Cli) -> Result<Wad, String> {
    if let Some(path) = &cli.iwad {
        return Wad::load(path).map_err(|e| format!("{path}: {e}"));
    }
    const CANDIDATES: [&str; 7] = [
        "C:\\Programs\\doomrs\\resources\\doom1.wad",
        "C:\\Programs\\doomrs\\doom1.wad",
        "C:\\ProgramData\\doomrs\\doom1.wad",
        "C:\\NeoDOS\\System\\Tools\\doomrs\\resources\\doom1.wad",
        "C:\\NeoDOS\\System\\Tools\\resources\\doom1.wad",
        "C:\\NeoDOS\\System\\doom1.wad",
        "C:\\doom1.wad",
    ];
    let mut last_err = String::from("no IWAD found");
    for path in CANDIDATES {
        match Wad::load(path) {
            Ok(w) => return Ok(w),
            Err(e) => last_err = format!("{path}: {e}"),
        }
    }
    Err(last_err)
}

fn run() -> Result<(), String> {
    let raw = args::read_args();
    let text = core::str::from_utf8(args::trim_ascii(&raw)).unwrap_or("");
    let cli = parse_cli(text)?;
    if cli.help {
        write_str(USAGE.as_bytes());
        return Ok(());
    }
    let wad = load_wad(&cli)?;
    let mut engine = Engine::new(wad).map_err(|e| format!("{e}"))?;
    let mut sound = NullSound;

    if let Some((ep, map)) = cli.warp {
        engine.start_new_game(cli.skill, ep, map).map_err(|e| format!("{e}"))?;
    }
    if let Some(tics) = cli.tics {
        let input = InputState::default();
        for _ in 0..tics {
            engine.tick(&input, &mut sound);
        }
        let msg = format!("DoomRS: simulated {tics} headless tics (palette={})\r\n", engine.active_palette_index());
        write_str(msg.as_bytes());
        return Ok(());
    }

    write_str(b"[doomrs] opening display\r\n");
    let mut window = DisplayWindow::open().map_err(|e| format!("display error {e}"))?;
    let mut input = InputState::default();
    let tic_us: u64 = 1_000_000 / 35;
    let mut accum_us: u64 = 0;
    let mut last_ms = syscall::ob_uptime_ms().unwrap_or(0);
    while window.is_open() && !engine.is_quit_requested() {
        let now = syscall::ob_uptime_ms().unwrap_or(last_ms);
        let elapsed = now.saturating_sub(last_ms);
        last_ms = now;
        accum_us = accum_us.saturating_add(elapsed.saturating_mul(1000)).min(tic_us * 4);
        let mut steps = 0;
        while accum_us >= tic_us && steps < 4 {
            let in_game = engine.is_in_gameplay();
            window.poll_input(&mut input, in_game);
            engine.tick(&input, &mut sound);
            accum_us -= tic_us;
            steps += 1;
            if engine.is_quit_requested() {
                break;
            }
        }
        engine.render_frame();
        window.present(engine.framebuffer(), engine.active_palette()).map_err(|e| format!("present error {e}"))?;
        let wait_ms = if accum_us < tic_us {
            ((tic_us - accum_us) / 1000).clamp(1, 5)
        } else {
            1
        };
        let _ = syscall::sys_sleep_ms(wait_ms);
    }
    Ok(())
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    if !init_arena() {
        write_str(b"[doomrs] heap reservation failed\r\n");
        syscall::sys_exit(1);
    }
    let code = match run() {
        Ok(()) => 0,
        Err(err) => {
            write_str(b"[doomrs] ");
            write_str(err.as_bytes());
            write_str(b"\r\n");
            1
        }
    };
    syscall::sys_exit(code);
}
