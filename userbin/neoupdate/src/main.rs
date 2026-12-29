#![no_std]
#![no_main]

//! `neoupdate` — NeoDOS Update CLI (NT-style switches, Ring 3 only).
//!
//! Delegates package resolution, verification and transactions to
//! `libneopkg`, and persists a status summary under the package store config
//! for NeoCfg to display.

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicPtr, Ordering};

use libneodos::syscall;
use libneopkg::guest::{os_version, GuestDownloader, GuestFs, RegistryStore};
use libneopkg::{
    Engine, Error, InstallOptions, PendingUpgrade, UpdateResult, UpdateStatus,
};

/// Recycling sbrk allocator (mirrors `neoget`; large package buffers are
/// recycled so downloads and verification do not grow the heap permanently).
struct SbrkAlloc;
const CLASSES: usize = 12;
const CLASS_MIN: usize = 16;
const SLACK: usize = 24;
static FREE: [AtomicPtr<u8>; CLASSES] = [const { AtomicPtr::new(core::ptr::null_mut()) }; CLASSES];
const LARGE_MIN: usize = 64 * 1024;
const LARGE_CLASSES: usize = 8;
static LARGE_FREE: [AtomicPtr<u8>; LARGE_CLASSES] =
    [const { AtomicPtr::new(core::ptr::null_mut()) }; LARGE_CLASSES];

fn large_class(size: usize) -> Option<usize> {
    let max = LARGE_MIN << (LARGE_CLASSES - 1);
    if size > max {
        return None;
    }
    let rounded = size.max(LARGE_MIN).next_power_of_two();
    Some(rounded.trailing_zeros() as usize - LARGE_MIN.trailing_zeros() as usize)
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

unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(1);
        if layout.align() > 16 {
            let total = size + layout.align() + 8;
            let base = libneodos::mem::sbrk(total as i64).ok().unwrap_or(0) as *mut u8;
            if base.is_null() {
                return core::ptr::null_mut();
            }
            let payload =
                ((base as usize + 8 + layout.align() - 1) & !(layout.align() - 1)) as *mut u8;
            (payload as *mut usize).sub(1).write(base as usize);
            return payload;
        }
        let (free_list, block) = if let Some(index) = class_of(size) {
            (&FREE[index] as &AtomicPtr<u8>, class_size(index))
        } else if let Some(index) = large_class(size) {
            (&LARGE_FREE[index] as &AtomicPtr<u8>, LARGE_MIN << index)
        } else {
            let base = libneodos::mem::sbrk((size + 32) as i64).ok().unwrap_or(0) as *mut u8;
            if base.is_null() {
                return core::ptr::null_mut();
            }
            let payload = ((base as usize + 8 + 15) & !15) as *mut u8;
            (payload as *mut usize).sub(1).write(base as usize);
            return payload;
        };
        let head = free_list.load(Ordering::Relaxed);
        if !head.is_null() {
            let next = (head as *mut *mut u8).read() as *mut u8;
            free_list.store(next, Ordering::Relaxed);
            return head;
        }
        let total = block + SLACK;
        let base = libneodos::mem::sbrk(total as i64).ok().unwrap_or(0) as *mut u8;
        if base.is_null() {
            return core::ptr::null_mut();
        }
        let payload = ((base as usize + 8 + 15) & !15) as *mut u8;
        (payload as *mut usize).sub(1).write(base as usize);
        payload
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let size = layout.size().max(1);
        if layout.align() > 16 {
            return;
        }
        let free_list = if let Some(index) = class_of(size) {
            &FREE[index] as &AtomicPtr<u8>
        } else if let Some(index) = large_class(size) {
            &LARGE_FREE[index] as &AtomicPtr<u8>
        } else {
            return;
        };
        let head = free_list.load(Ordering::Relaxed);
        (ptr as *mut *mut u8).write(head);
        free_list.store(ptr, Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;

fn out(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}
fn err(s: &[u8]) {
    let _ = syscall::sys_write(2, s);
}
fn out_line(s: &str) {
    out(s.as_bytes());
    out(b"\r\n");
}
fn err_line(s: &str) {
    err(s.as_bytes());
    err(b"\r\n");
}
fn fail(msg: &str) -> ! {
    err(b"neoupdate: ");
    err_line(msg);
    syscall::sys_exit(1)
}
fn fail_err(e: Error) -> ! {
    err(b"neoupdate: ERROR: ");
    err_line(e.as_str());
    syscall::sys_exit(1)
}

fn usage() {
    out_line("NeoDOS Update - system and package updater");
    out_line("Usage: neoupdate /COMMAND [options]");
    out_line("");
    out_line("Commands:");
    out_line("  /CHECK            Sync repositories and list available updates");
    out_line("  /INSTALL          Sync repositories and install all updates");
    out_line("  /ROLLBACK         Restore the previous upgrade transaction");
    out_line("  /STATUS           Show the last update status (no network)");
    out_line("  /RECOVER          Roll back interrupted transactions");
    out_line("  /HISTORY          Show transaction history");
    out_line("  /VERSION          Show neoupdate and NeoDOS versions");
    out_line("  /?                Show this help");
    out_line("");
    out_line("Options: /LIMIT:<n>");
    out_line("Run as Administrator. Kernel/bootloader updates are not supported yet;");
    out_line("updated NXL libraries take effect after restarting NeoDOS.");
}

fn switch_name(tok: &[u8]) -> &[u8] {
    let end = tok.iter().position(|&b| b == b':').unwrap_or(tok.len());
    &tok[..end]
}
fn eq_sw(tok: &[u8], name: &[u8]) -> bool {
    libntargs::eq_switch(switch_name(tok), name)
}
fn sw_val<'a>(tokens: &[&'a [u8]], name: &[u8]) -> Option<&'a str> {
    for t in tokens {
        if let Some(v) = libntargs::switch_value(t, name) {
            return core::str::from_utf8(v).ok();
        }
    }
    None
}

fn format_utc(secs: u64) -> String {
    if secs == 0 {
        return String::from("never");
    }
    match libntp::unix_secs_to_utc(secs as i64) {
        Some(dt) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
            2000 + dt.year as u32,
            dt.month,
            dt.day,
            dt.hour,
            dt.minute,
            dt.second
        ),
        None => format!("{}", secs),
    }
}

fn result_text(result: Option<UpdateResult>) -> &'static str {
    match result {
        Some(UpdateResult::UpToDate) => "UpToDate",
        Some(UpdateResult::UpdatesAvailable) => "UpdatesAvailable",
        Some(UpdateResult::Updated) => "Updated",
        Some(UpdateResult::RolledBack) => "RolledBack",
        Some(UpdateResult::Failed) => "Failed",
        None => "Never",
    }
}

fn fill_counts(eng: &mut Engine<'_>, status: &mut UpdateStatus) {
    status.installed_packages = eng.list_packages().map(|v| v.len() as u32).unwrap_or(0);
    status.repositories = eng.list_repos().map(|v| v.len() as u32).unwrap_or(0);
}

fn persist(eng: &mut Engine<'_>, status: &mut UpdateStatus) {
    fill_counts(eng, status);
    let _ = status.save(&mut *eng.store);
}

fn format_pending(list: &[PendingUpgrade]) -> String {
    let mut out = String::new();
    for (i, p) in list.iter().enumerate() {
        if i > 0 {
            out.push_str("; ");
        }
        out.push_str(&format!("{} {} -> {}", p.name, p.installed, p.available));
    }
    out
}

fn format_upgraded(list: &[(String, libneopkg::Version, libneopkg::Version)]) -> String {
    let mut out = String::new();
    for (i, (name, old, new)) in list.iter().enumerate() {
        if i > 0 {
            out.push_str("; ");
        }
        out.push_str(&format!("{} {} -> {}", name, old, new));
    }
    out
}

fn record_failure(eng: &mut Engine<'_>, status: &mut UpdateStatus, e: Error) -> ! {
    status.result = Some(UpdateResult::Failed);
    status.details = e.as_str().to_string();
    persist(eng, status);
    fail_err(e)
}

fn cmd_check(eng: &mut Engine<'_>) -> ! {
    let mut status = UpdateStatus::load(eng.store).unwrap_or_default();
    status.last_check = eng.fs.now_unix();
    let sync = match eng.update_all() {
        Ok(list) => {
            for (name, count) in list {
                out_line(&format!("Synced {} ({} package(s))", name, count));
            }
            Ok(())
        }
        Err(e) => Err(e),
    };
    if let Err(e) = sync {
        record_failure(eng, &mut status, e);
    }
    let pending = match eng.check_upgrades() {
        Ok(v) => v,
        Err(e) => record_failure(eng, &mut status, e),
    };
    if pending.is_empty() {
        out_line("Everything is up to date.");
        status.result = Some(UpdateResult::UpToDate);
        status.available = 0;
        status.details = String::new();
    } else {
        out_line(&format!("Updates available ({} package(s)):", pending.len()));
        for p in &pending {
            out_line(&format!("  {} {} -> {}", p.name, p.installed, p.available));
        }
        status.result = Some(UpdateResult::UpdatesAvailable);
        status.available = pending.len() as u32;
        status.details = format_pending(&pending);
    }
    persist(eng, &mut status);
    syscall::sys_exit(0)
}

fn cmd_install(eng: &mut Engine<'_>) -> ! {
    let mut status = UpdateStatus::load(eng.store).unwrap_or_default();
    status.last_check = eng.fs.now_unix();
    let result = eng
        .update_all()
        .map(|list| {
            for (name, count) in list {
                out_line(&format!("Synced {} ({} package(s))", name, count));
            }
        })
        .and_then(|_| eng.upgrade_all(InstallOptions::default()));
    let report = match result {
        Ok(r) => r,
        Err(e) => record_failure(eng, &mut status, e),
    };
    if report.upgraded.is_empty() {
        out_line("Everything is up to date.");
        status.result = Some(UpdateResult::UpToDate);
        status.available = 0;
        status.details = String::new();
        persist(eng, &mut status);
        syscall::sys_exit(0);
    }
    let reboot_needed = report
        .upgraded
        .iter()
        .any(|(name, _, _)| name.contains("/nxl-"));
    out_line(&format!(
        "Upgraded {} package(s) (transaction {})",
        report.upgraded.len(),
        report.transaction
    ));
    for (name, old, new) in &report.upgraded {
        out_line(&format!("  {} {} -> {}", name, old, new));
    }
    if reboot_needed {
        out_line("Restart NeoDOS to load the updated NXL libraries.");
    }
    status.result = Some(UpdateResult::Updated);
    status.available = 0;
    status.last_transaction = report.transaction;
    status.last_upgraded = report.upgraded.len() as u32;
    status.reboot_required = status.reboot_required || reboot_needed;
    status.details = format_upgraded(&report.upgraded);
    persist(eng, &mut status);
    syscall::sys_exit(0)
}

fn cmd_rollback(eng: &mut Engine<'_>) -> ! {
    match eng.rollback_last_upgrade() {
        Ok(rb) => {
            let mut status = UpdateStatus::load(eng.store).unwrap_or_default();
            status.result = Some(UpdateResult::RolledBack);
            status.available = 0;
            status.last_transaction = rb.transaction;
            status.last_upgraded = rb.packages_restored as u32;
            status.reboot_required = true;
            status.details = format!("Rolled back transaction {}", rb.transaction);
            persist(eng, &mut status);
            out_line(&format!(
                "Rolled back transaction {} ({} file(s), {} package(s)).",
                rb.transaction, rb.files_restored, rb.packages_restored
            ));
            out_line("Restart NeoDOS to use the previous versions.");
            syscall::sys_exit(0);
        }
        Err(Error::InvalidState) => fail("no rollback snapshot available"),
        Err(e) => fail_err(e),
    }
}

fn cmd_status(eng: &mut Engine<'_>) -> ! {
    let status = UpdateStatus::load(&*eng.store).unwrap_or_default();
    out_line("NeoDOS Update status");
    out_line(&format!("  OS version:        {}", os_version()));
    out_line(&format!("  Last check:        {}", format_utc(status.last_check)));
    out_line(&format!("  Result:            {}", result_text(status.result)));
    out_line(&format!("  Available updates: {}", status.available));
    out_line(&format!(
        "  Last upgrade:      {} package(s) (transaction {})",
        status.last_upgraded, status.last_transaction
    ));
    out_line(&format!("  Installed packages: {}", status.installed_packages));
    out_line(&format!("  Repositories:      {}", status.repositories));
    out_line(&format!(
        "  Reboot required:   {}",
        if status.reboot_required { "yes" } else { "no" }
    ));
    if !status.details.is_empty() {
        out_line(&format!("  Details:           {}", status.details));
    }
    syscall::sys_exit(0)
}

fn cmd_recover(eng: &mut Engine<'_>) -> ! {
    match eng.recover() {
        Ok(n) => {
            out_line(&format!("Recovered {} transaction(s).", n));
            syscall::sys_exit(0);
        }
        Err(e) => fail_err(e),
    }
}

fn cmd_history(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let limit = sw_val(tokens, b"/LIMIT")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(20);
    match eng.get_history(limit) {
        Ok(list) => {
            if list.is_empty() {
                out_line("No transactions recorded.");
            }
            for h in list {
                out_line(&format!(
                    "{} {} {} {} {} {}",
                    h.id, h.action, h.name, h.version, h.status, h.timestamp
                ));
            }
            syscall::sys_exit(0);
        }
        Err(e) => fail_err(e),
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let raw = libneodos::args::read_args();
    let args = libneodos::args::trim_ascii(&raw);
    if args.is_empty() || libneodos::args::is_help_flag(args) {
        usage();
        syscall::sys_exit(if args.is_empty() { 1 } else { 0 });
    }
    let tokens: Vec<&[u8]> = args
        .split(|&b| b == b' ' || b == b'\t')
        .filter(|t| !t.is_empty())
        .collect();
    let first = tokens[0];
    if !libntargs::is_switch(first) {
        usage();
        fail("commands use NT switches, e.g. /CHECK or /INSTALL");
    }
    let mut store = RegistryStore::new();
    let mut fs = GuestFs::new();
    let mut dl = GuestDownloader::new();
    let version = os_version();
    let mut eng = Engine::new(&mut store, &mut fs, &mut dl, version.clone());
    let _ = eng.recover();

    if eq_sw(first, b"/CHECK") {
        cmd_check(&mut eng);
    } else if eq_sw(first, b"/INSTALL") {
        cmd_install(&mut eng);
    } else if eq_sw(first, b"/ROLLBACK") {
        cmd_rollback(&mut eng);
    } else if eq_sw(first, b"/STATUS") {
        cmd_status(&mut eng);
    } else if eq_sw(first, b"/RECOVER") {
        cmd_recover(&mut eng);
    } else if eq_sw(first, b"/HISTORY") {
        cmd_history(&mut eng, &tokens);
    } else if eq_sw(first, b"/VERSION") {
        out_line(&format!("neoupdate {} (NeoDOS {})", env!("CARGO_PKG_VERSION"), version));
        syscall::sys_exit(0);
    } else {
        usage();
        fail("unknown command (use /? for help)");
    }
}
