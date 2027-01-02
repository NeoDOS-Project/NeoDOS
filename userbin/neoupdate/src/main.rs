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
use libneodos::tr_id;
use libneopkg::guest::{os_version, GuestDownloader, GuestFs, RegistryStore};
use libneopkg::{
    nxp, Engine, Error, InstallOptions, PackageKind, PendingUpgrade, UpdateResult, UpdateStatus,
};

mod text_ids;
mod messages;
mod persisted_errors;
use messages::result_text;
use text_ids::*;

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
    err(tr_id!(IDS_ERROR_PREFIX).as_bytes());
    err_line(msg);
    syscall::sys_exit(1)
}
fn fail_err(e: Error) -> ! {
    err(tr_id!(IDS_ERROR_TAG).as_bytes());
    err_line(messages::error_text(&e));
    syscall::sys_exit(1)
}

fn usage() {
    out_line(tr_id!(IDS_USAGE_TITLE));
    out_line(tr_id!(IDS_USAGE_USAGE));
    out_line("");
    out_line(tr_id!(IDS_USAGE_COMMANDS));
    out_line(tr_id!(IDS_USAGE_CMD_CHECK));
    out_line(tr_id!(IDS_USAGE_CMD_INSTALL));
    out_line(tr_id!(IDS_USAGE_CMD_BASE));
    out_line(tr_id!(IDS_USAGE_CMD_BASE_ROLLBACK));
    out_line(tr_id!(IDS_USAGE_CMD_ROLLBACK));
    out_line(tr_id!(IDS_USAGE_CMD_STATUS));
    out_line(tr_id!(IDS_USAGE_CMD_RECOVER));
    out_line(tr_id!(IDS_USAGE_CMD_HISTORY));
    out_line(tr_id!(IDS_USAGE_CMD_VERSION));
    out_line(tr_id!(IDS_USAGE_CMD_HELP));
    out_line("");
    out_line(tr_id!(IDS_USAGE_OPTIONS));
    out_line(tr_id!(IDS_USAGE_ADMIN));
    out_line(tr_id!(IDS_USAGE_FALLBACK));
    out_line(tr_id!(IDS_USAGE_RESTART_NOTE));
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
        return String::from(tr_id!(IDS_TIME_NEVER));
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
                out_line(&format!(
                    "{} {} ({} {})",
                    tr_id!(IDS_CHECK_SYNCED),
                    name,
                    count,
                    tr_id!(IDS_COMMON_PACKAGES)
                ));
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
        out_line(tr_id!(IDS_CHECK_UP_TO_DATE));
        status.result = Some(UpdateResult::UpToDate);
        status.available = 0;
        status.details = String::new();
    } else {
        out_line(&format!(
            "{} ({} {}):",
            tr_id!(IDS_CHECK_UPDATES_AVAILABLE),
            pending.len(),
            tr_id!(IDS_COMMON_PACKAGES)
        ));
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
                out_line(&format!(
                    "{} {} ({} {})",
                    tr_id!(IDS_CHECK_SYNCED),
                    name,
                    count,
                    tr_id!(IDS_COMMON_PACKAGES)
                ));
            }
        })
        .and_then(|_| eng.upgrade_all(InstallOptions::default()));
    let report = match result {
        Ok(r) => r,
        Err(e) => record_failure(eng, &mut status, e),
    };
    if report.upgraded.is_empty() {
        out_line(tr_id!(IDS_CHECK_UP_TO_DATE));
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
        "{} {} {} ({} {})",
        tr_id!(IDS_INSTALL_UPGRADED),
        report.upgraded.len(),
        tr_id!(IDS_COMMON_PACKAGES),
        tr_id!(IDS_COMMON_TRANSACTION),
        report.transaction
    ));
    for (name, old, new) in &report.upgraded {
        out_line(&format!("  {} {} -> {}", name, old, new));
    }
    if reboot_needed {
        out_line(tr_id!(IDS_INSTALL_RESTART_NXL));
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
                "{} {} ({} {}, {} {}).",
                tr_id!(IDS_ROLLBACK_ROLLED_BACK_TX),
                rb.transaction,
                rb.files_restored,
                tr_id!(IDS_COMMON_FILES),
                rb.packages_restored,
                tr_id!(IDS_COMMON_PACKAGES)
            ));
            out_line(tr_id!(IDS_ROLLBACK_RESTART_PREVIOUS));
            syscall::sys_exit(0);
        }
        Err(Error::InvalidState) => fail(tr_id!(IDS_ROLLBACK_NO_SNAPSHOT)),
        Err(e) => fail_err(e),
    }
}

const SLOT_CFG_PATH: &str = "A:\\EFI\\NeoDOS\\slot.cfg";

fn fs_open(path: &str, access: u32) -> Result<u8, Error> {
    let mut buf = [0u8; 512];
    let ob = libneoutil::to_ob_path(path, &mut buf);
    syscall::sys_ob_open(ob, access).map_err(|_| Error::Io)
}

fn fs_read_all(path: &str, max: usize) -> Result<Vec<u8>, Error> {
    let fd = fs_open(path, syscall::ob_access::READ)?;
    let mut out = Vec::new();
    let mut chunk = [0u8; 32 * 1024];
    loop {
        match syscall::sys_ob_query_info(fd, syscall::ObInfoClass::ReadContent, &mut chunk) {
            Ok(0) => break,
            Ok(n) if n <= chunk.len() => {
                if out.len() + n > max {
                    let _ = syscall::sys_close(fd);
                    return Err(Error::TooLarge);
                }
                out.extend_from_slice(&chunk[..n]);
            }
            _ => {
                let _ = syscall::sys_close(fd);
                return Err(Error::Io);
            }
        }
    }
    let _ = syscall::sys_close(fd);
    Ok(out)
}

fn fs_write_existing(path: &str, data: &[u8]) -> Result<(), Error> {
    let fd = fs_open(path, syscall::ob_access::READ | syscall::ob_access::WRITE)?;
    let mut off = 0usize;
    let mut next_report = 1024 * 1024;
    while off < data.len() {
        let end = (off + 32 * 1024).min(data.len());
        if syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::WriteContent, &data[off..end])
            .is_err()
        {
            let _ = syscall::sys_close(fd);
            return Err(Error::Io);
        }
        off = end;
        if data.len() > 1024 * 1024 && off >= next_report {
            out_line(&format!(
                "  {} {} / {} {}",
                tr_id!(IDS_PROGRESS_WRITTEN),
                off,
                data.len(),
                tr_id!(IDS_COMMON_BYTES)
            ));
            next_report += 1024 * 1024;
        }
    }
    let flush = syscall::ob_flush_file(fd);
    let _ = syscall::sys_close(fd);
    flush.map_err(|_| Error::Io)
}

fn fs_verify_exact(path: &str, expected: &[u8]) -> Result<(), Error> {
    let fd = fs_open(path, syscall::ob_access::READ)?;
    let mut chunk = [0u8; 32 * 1024];
    let mut pos = 0usize;
    loop {
        match syscall::sys_ob_query_info(fd, syscall::ObInfoClass::ReadContent, &mut chunk) {
            Ok(0) => break,
            Ok(n) if n <= chunk.len() => {
                if pos + n > expected.len() || &chunk[..n] != &expected[pos..pos + n] {
                    let _ = syscall::sys_close(fd);
                    return Err(Error::BadHash);
                }
                pos += n;
            }
            _ => {
                let _ = syscall::sys_close(fd);
                return Err(Error::Io);
            }
        }
    }
    let _ = syscall::sys_close(fd);
    if pos != expected.len() {
        return Err(Error::BadHash);
    }
    Ok(())
}

const BOOT_REGISTRY_PATH: &str = "\\Registry\\Machine\\Software\\NeoDOS\\Boot";

#[derive(Default)]
struct RuntimeBoot {
    version: Option<String>,
    abi_version: Option<u32>,
    struct_size: Option<u32>,
}

fn read_runtime_boot() -> RuntimeBoot {
    let mut out = RuntimeBoot::default();
    let Ok(key) = libneodos::registry::RegistryKey::open(BOOT_REGISTRY_PATH) else {
        return out;
    };
    let mut buf = [0u8; 32];
    let n = key.query_string("BootloaderVersion", &mut buf);
    if n > 0 {
        if let Ok(version) = core::str::from_utf8(&buf[..n]) {
            out.version = Some(version.to_string());
        }
    }
    out.abi_version = key.query_dword("BootAbiVersion");
    out.struct_size = key.query_dword("BootInfoStructSize");
    out
}

fn read_slot_state() -> libboot_abi::slot::SlotState {
    match fs_read_all(SLOT_CFG_PATH, libboot_abi::slot::SLOT_STATE_SIZE) {
        Ok(bytes) => libboot_abi::slot::SlotState::parse(&bytes)
            .unwrap_or_default(),
        Err(_) => libboot_abi::slot::SlotState::default(),
    }
}

fn write_slot_state(
    state: &libboot_abi::slot::SlotState,
) -> Result<(), Error> {
    let encoded = state.encode();
    fs_write_existing(SLOT_CFG_PATH, &encoded)?;
    let back = fs_read_all(SLOT_CFG_PATH, libboot_abi::slot::SLOT_STATE_SIZE)?;
    let parsed = libboot_abi::slot::SlotState::parse(&back).ok_or(Error::InvalidState)?;
    if parsed != *state {
        return Err(Error::InvalidState);
    }
    Ok(())
}

fn stage_base_package(eng: &mut Engine<'_>) -> Result<(String, u8), Error> {
    let entry = eng
        .available_entries()?
        .into_iter()
        .filter(|e| e.name == "org.neodos/base" && e.kind == PackageKind::Base)
        .max_by(|a, b| {
            a.version
                .cmp(&b.version)
                .then(a.release_counter.cmp(&b.release_counter))
        })
        .ok_or(Error::PackageNotFound)?;
    out_line(tr_id!(IDS_BASE_FETCHING));
    let data = eng.fetch_verified_entry(&entry)?;
    out_line(&format!(
        "{} ({} {}).",
        tr_id!(IDS_BASE_FETCHED),
        data.len(),
        tr_id!(IDS_COMMON_BYTES)
    ));
    let parsed = nxp::parse(&data)?;
    let file = parsed
        .files()
        .find(|f| f.path == "kernel.elf")
        .ok_or(Error::MissingField)?;
    out_line(tr_id!(IDS_BASE_CHECKING_ABI));
    let marker = libboot_abi::read_kernel_elf_marker(file.data)
        .map_err(|_| Error::Incompatible)?;
    if marker.magic != libboot_abi::KERNEL_BOOT_MARKER_MAGIC
        || libboot_abi::KernelElf::parse(file.data).is_err()
    {
        return Err(Error::Incompatible);
    }
    let runtime_boot = read_runtime_boot();
    let expected_abi = runtime_boot
        .abi_version
        .unwrap_or(libboot_abi::BOOT_ABI_VERSION);
    let expected_struct = runtime_boot
        .struct_size
        .unwrap_or(libboot_abi::BOOTINFO_STRUCT_SIZE);
    if marker.abi_version != expected_abi || marker.struct_size != expected_struct {
        return Err(Error::Incompatible);
    }
    out_line(&format!(
        "{} v{} ({} {} {}) {}.",
        tr_id!(IDS_BOOT_ABI),
        marker.abi_version,
        tr_id!(IDS_BOOT_STRUCT),
        marker.struct_size,
        tr_id!(IDS_COMMON_BYTES),
        tr_id!(IDS_BOOT_COMPATIBLE)
    ));
    if let Some(version) = runtime_boot.version.as_deref() {
        out_line(&format!(
            "{} {} {} ({} v{}) {}.",
            tr_id!(IDS_BOOT_RUNNING),
            tr_id!(IDS_COMMON_BOOTLOADER),
            version,
            tr_id!(IDS_BOOT_ABI_LOWER),
            expected_abi,
            tr_id!(IDS_BOOT_VERIFIED)
        ));
    }
    let state = read_slot_state();
    let target_slot = 1 - state.active.min(1);
    let rel = libboot_abi::slot::SlotState::path_for(target_slot);
    let mut path = String::from("A:\\");
    path.push_str(rel);
    out_line(&format!(
        "{} ({} {}) {} A:{} ...",
        tr_id!(IDS_BASE_WRITING_PAYLOAD),
        file.data.len(),
        tr_id!(IDS_COMMON_BYTES),
        tr_id!(IDS_COMMON_TO),
        rel
    ));
    fs_write_existing(&path, file.data)?;
    out_line(tr_id!(IDS_BASE_VERIFYING_SLOT));
    fs_verify_exact(&path, file.data)?;
    out_line(tr_id!(IDS_BASE_UPDATING_SLOT));
    let next = libboot_abi::slot::SlotState {
        active: target_slot,
        tries: libboot_abi::slot::SLOT_TRIES_MAX,
    };
    write_slot_state(&next)?;
    Ok((entry.version.to_string(), target_slot))
}

fn cmd_base(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let rollback = tokens.iter().any(|t| eq_sw(t, b"/ROLLBACK"));
    if rollback {
        let state = read_slot_state();
        let target = 1 - state.active.min(1);
        let next = libboot_abi::slot::SlotState {
            active: target,
            tries: libboot_abi::slot::SLOT_TRIES_MAX,
        };
        if let Err(e) = write_slot_state(&next) {
            fail_err(e);
        }
        let mut status = UpdateStatus::load(eng.store).unwrap_or_default();
        status.result = Some(UpdateResult::RolledBack);
        status.available = 0;
        status.reboot_required = true;
        let label = if target == libboot_abi::slot::SLOT_A { "A" } else { "B" };
        status.details = format!("base boot slot {} selected", label);
        persist(eng, &mut status);
        out_line(&format!(
            "{} {} {} ({}).",
            tr_id!(IDS_BASE_ROLLBACK_SCHEDULED),
            tr_id!(IDS_COMMON_SLOT),
            label,
            tr_id!(IDS_COMMON_RESTART_REQUIRED)
        ));
        syscall::sys_exit(0);
    }
    let mut status = UpdateStatus::load(eng.store).unwrap_or_default();
    status.last_check = eng.fs.now_unix();
    let result = eng.update_all().and_then(|list| {
        for (name, count) in list {
            out_line(&format!("{} {} ({} {})", tr_id!(IDS_CHECK_SYNCED), name, count, tr_id!(IDS_COMMON_PACKAGES)));
        }
        stage_base_package(eng)
    });
    match result {
        Ok((version, slot)) => {
            let label = if slot == libboot_abi::slot::SLOT_A { "A" } else { "B" };
            status.result = Some(UpdateResult::Updated);
            status.available = 0;
            status.reboot_required = true;
            status.details = format!("base org.neodos/base {} -> slot {}", version, label);
            persist(eng, &mut status);
            out_line(&format!(
                "{} org.neodos/base {} -> {} {} ({}).",
                tr_id!(IDS_BASE_STAGED), version, tr_id!(IDS_COMMON_SLOT), label, tr_id!(IDS_COMMON_RESTART_REQUIRED)
            ));
            syscall::sys_exit(0);
        }
        Err(e) => record_failure(eng, &mut status, e),
    }
}

fn cmd_status(eng: &mut Engine<'_>) -> ! {
    let status = UpdateStatus::load(&*eng.store).unwrap_or_default();
    out_line(tr_id!(IDS_STATUS_TITLE));
    out_line(&format!("  {:<18} {}", tr_id!(IDS_STATUS_OS_VERSION), os_version()));
    let boot = read_runtime_boot();
    match (boot.version.as_deref(), boot.abi_version, boot.struct_size) {
        (Some(version), Some(abi), Some(size)) => out_line(&format!(
            "  {:<18} {} ({} v{}, {} {} {})",
            tr_id!(IDS_STATUS_BOOTLOADER), version, tr_id!(IDS_STATUS_BOOT_ABI), abi, tr_id!(IDS_BOOT_STRUCT), size, tr_id!(IDS_COMMON_BYTES)
        )),
        (Some(version), _, _) => out_line(&format!("  {:<18} {}", tr_id!(IDS_STATUS_BOOTLOADER), version)),
        _ => out_line(&format!("  {:<18} {}", tr_id!(IDS_STATUS_BOOTLOADER), tr_id!(IDS_COMMON_UNKNOWN))),
    }
    out_line(&format!("  {:<18} {}", tr_id!(IDS_STATUS_LAST_CHECK), format_utc(status.last_check)));
    out_line(&format!("  {:<18} {}", tr_id!(IDS_STATUS_RESULT), result_text(status.result)));
    out_line(&format!("  {:<18} {}", tr_id!(IDS_STATUS_AVAILABLE), status.available));
    out_line(&format!(
        "  {:<18} {} {} ({} {})",
        tr_id!(IDS_STATUS_LAST_UPGRADE), status.last_upgraded, tr_id!(IDS_COMMON_PACKAGES), tr_id!(IDS_COMMON_TRANSACTION), status.last_transaction
    ));
    out_line(&format!("  {:<18} {}", tr_id!(IDS_STATUS_INSTALLED), status.installed_packages));
    out_line(&format!("  {:<18} {}", tr_id!(IDS_STATUS_REPOSITORIES), status.repositories));
    out_line(&format!(
        "  {:<18} {}",
        tr_id!(IDS_STATUS_REBOOT), if status.reboot_required { tr_id!(IDS_COMMON_YES) } else { tr_id!(IDS_COMMON_NO) }
    ));
    let slot = read_slot_state();
    out_line(&format!(
        "  {:<18} {} ({} {})",
        tr_id!(IDS_STATUS_BASE_SLOT), if slot.active == libboot_abi::slot::SLOT_A { "A" } else { "B" },
        tr_id!(IDS_STATUS_TRIES), slot.tries
    ));
    if !status.details.is_empty() {
        let detail = if status.result == Some(UpdateResult::Failed) {
            persisted_errors::error_id(&status.details)
                .map(libneodos::i18n::i18n_get_id)
                .unwrap_or(&status.details)
        } else {
            &status.details
        };
        out_line(&format!("  {:<18} {}", tr_id!(IDS_STATUS_DETAILS), detail));
    }
    syscall::sys_exit(0)
}

fn cmd_recover(eng: &mut Engine<'_>) -> ! {
    match eng.recover() {
        Ok(n) => {
            out_line(&format!("{} {} {}.", tr_id!(IDS_RECOVER_RECOVERED), n, tr_id!(IDS_COMMON_TRANSACTIONS)));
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
                out_line(tr_id!(IDS_HISTORY_EMPTY));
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
    libneodos::i18n::i18n_init();
    libneodos::embed_catalogs!("neoupdate");
    let _ = libneodos::i18n::i18n_load("neoupdate");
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
        fail(tr_id!(IDS_CLI_NOT_SWITCHES));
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
    } else if eq_sw(first, b"/BASE") {
        cmd_base(&mut eng, &tokens);
    } else if eq_sw(first, b"/STATUS") {
        cmd_status(&mut eng);
    } else if eq_sw(first, b"/RECOVER") {
        cmd_recover(&mut eng);
    } else if eq_sw(first, b"/HISTORY") {
        cmd_history(&mut eng, &tokens);
    } else if eq_sw(first, b"/VERSION") {
        let boot = read_runtime_boot();
        out_line(&format!(
            "neoupdate {} (NeoDOS {}, bootloader {})",
            env!("CARGO_PKG_VERSION"),
            version,
            boot.version.as_deref().unwrap_or(tr_id!(IDS_COMMON_UNKNOWN))
        ));
        syscall::sys_exit(0);
    } else {
        usage();
        fail(tr_id!(IDS_CLI_UNKNOWN));
    }
}
