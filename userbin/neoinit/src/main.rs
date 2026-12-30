#![no_std]
#![no_main]
#![cfg_attr(test, feature(custom_test_frameworks))]
#![cfg_attr(test, test_runner(noop_test_runner))]
#![cfg_attr(test, reexport_test_harness_main = "test_main")]

#[cfg(test)]
fn noop_test_runner(_tests: &[&dyn Fn()]) {
    loop {}
}

use libneodos::i18n;
use libneodos::syscall;
use libneodos::tr_id;

// ── String IDs (from TOML) ──
const IDS_SHELL_SPAWN: u32 = libneodos::i18n::key_id("neoinit.shell.spawn");

const APP_NAME: &str = "neoinit";
const NEOINIT_VERSION: &str = env!("CARGO_PKG_VERSION");
const REG_KEY_PATH: &str = "\\Registry\\Machine\\System\\CurrentControlSet\\Services\\NeoInit";
const OB_FS_PREFIX: &[u8] = b"\\Global\\FileSystem\\";

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn set_vt(vt: u8) {
    if let Ok(fd) = syscall::sys_ob_open("\\Global\\Info\\VtInfo", syscall::ob_access::WRITE) {
        let _ = syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::SetProcessVt, &[vt; 1]);
        let _ = syscall::sys_close(fd);
    }
}

fn read_reg_str(key_fd: u8, name: &str, buf: &mut [u8]) -> Option<usize> {
    let mut reg_buf = [0u8; 512];
    let total = syscall::sys_cm_query_value(key_fd, name, &mut reg_buf).ok()?;
    if total < 8 {
        return None;
    }
    let data_len = u32::from_le_bytes([reg_buf[4], reg_buf[5], reg_buf[6], reg_buf[7]]) as usize;
    let raw_len = data_len.min(reg_buf.len() - 8).min(buf.len());
    let data = &reg_buf[8..8 + raw_len];
    let copy_len = data.iter().position(|&b| b == 0).unwrap_or(raw_len);
    if copy_len > 0 {
        buf[..copy_len].copy_from_slice(&data[..copy_len]);
    }
    Some(copy_len)
}

fn read_reg_dword(key_fd: u8, name: &str) -> Option<u32> {
    let mut reg_buf = [0u8; 12];
    let total = syscall::sys_cm_query_value(key_fd, name, &mut reg_buf).ok()?;
    if total < 12 {
        return None;
    }
    let value_type = u32::from_le_bytes([reg_buf[0], reg_buf[1], reg_buf[2], reg_buf[3]]);
    if value_type != syscall::REG_DWORD {
        return None;
    }
    Some(u32::from_le_bytes([reg_buf[8], reg_buf[9], reg_buf[10], reg_buf[11]]))
}

/// Write `(errno N)` in decimal for diagnostics.
fn write_errno(e: i64) {
    let mut eb = [0u8; 10];
    let mut i = 10usize;
    let mut v = (-e) as usize;
    if v == 0 {
        i = 9;
        eb[i] = b'0';
    } else {
        while v > 0 {
            i -= 1;
            eb[i] = b'0' + (v % 10) as u8;
            v /= 10;
        }
    }
    write_str(&eb[i..]);
}

fn child_attrs(as_user: bool) -> u64 {
    let mut attrs = 0xFFu64 | (0xFFu64 << 8) | (0xFFu64 << 16);
    if as_user {
        attrs |= 1u64 << 32;
    }
    attrs
}

/// Append a decimal value to `buf` at `pos`.
fn push_dec(buf: &mut [u8], pos: &mut usize, mut v: u64) {
    let mut tmp = [0u8; 20];
    let mut n = 0usize;
    if v == 0 {
        tmp[0] = b'0';
        n = 1;
    } else {
        while v > 0 {
            tmp[n] = b'0' + (v % 10) as u8;
            v /= 10;
            n += 1;
        }
    }
    for i in (0..n).rev() {
        if *pos < buf.len() {
            buf[*pos] = tmp[i];
            *pos += 1;
        }
    }
}

/// Emit `<prefix><decimal>\r\n` to a specific file descriptor.
fn write_dec_line_fd(fd: u8, prefix: &[u8], value: u64) {
    let mut buf = [0u8; 160];
    let mut n = prefix.len().min(buf.len() - 24);
    buf[..n].copy_from_slice(&prefix[..n]);
    push_dec(&mut buf, &mut n, value);
    buf[n] = b'\r';
    buf[n + 1] = b'\n';
    let _ = syscall::sys_write(fd, &buf[..n + 2]);
}

/// Emit `<prefix><decimal>\r\n` as one atomic console write.
fn write_dec_line(prefix: &[u8], value: u64) {
    write_dec_line_fd(1, prefix, value);
}

fn emit_readiness_outcome(outcome: &ShellOutcome) {
    let line: &[u8] = match outcome {
        ShellOutcome::Handoff => b"[neoinit] readiness outcome=handoff fallback=no child_dismissed=yes\r\n",
        ShellOutcome::NoGraphicalSplash => b"[neoinit] readiness outcome=no_graphical_splash\r\n",
        ShellOutcome::EarlyExit { dismiss_err: None } => b"[neoinit] readiness outcome=early_exit fallback=ok\r\n",
        ShellOutcome::EarlyExit { dismiss_err: Some(_) } => b"[neoinit] readiness outcome=early_exit fallback=FAILED\r\n",
        ShellOutcome::FallbackDismissed => b"[neoinit] readiness outcome=timeout_fallback\r\n",
        ShellOutcome::FallbackDismissFailed(_) => b"[neoinit] readiness outcome=timeout_fallback_failed\r\n",
        ShellOutcome::QueryUnsupported(_) => b"[neoinit] readiness outcome=query_unsupported\r\n",
        ShellOutcome::QueryDenied(_) => b"[neoinit] readiness outcome=query_denied\r\n",
        ShellOutcome::QueryFailed(_) => b"[neoinit] readiness outcome=query_failed\r\n",
        ShellOutcome::QueryFailureFallbackDismissed(_) => b"[neoinit] readiness outcome=query_failure_fallback_dismissed\r\n",
    };
    write_str(line);
}

/// Spawn a boot-test probe and wait indefinitely for it to finish.
/// Propagates create and wait failures (never ignores them).
fn spawn_and_wait(path: &str, as_user: bool) -> Result<(), i64> {
    let fd = syscall::sys_ob_create(path, 1, None, child_attrs(as_user))?;
    let result = syscall::sys_ob_wait_timeout(fd, 0);
    let mut stopped = result.is_ok();
    if !stopped {
        // A probe wait failure must not leave a live orphan: retry bounded
        // stop/reap with backoff. Never close the handle while stop is
        // unconfirmed.
        let mut wait_only = false;
        let mut attempts = 0u32;
        loop {
            let step = if wait_only {
                match syscall::sys_ob_wait_timeout(fd, 500) {
                    Ok(()) => Ok(()),
                    Err(e) if e == syscall::ETIMEDOUT => {
                        Err(syscall::TerminateReapError::Timeout)
                    }
                    Err(e) => Err(syscall::TerminateReapError::Wait(e)),
                }
            } else {
                syscall::ob_terminate_and_reap(fd, 500)
            };
            match step {
                Ok(()) => { stopped = true; break; }
                Err(syscall::TerminateReapError::Timeout) |
                Err(syscall::TerminateReapError::Terminate(_)) => {
                    // Terminate accepted or permanently rejected: keep
                    // polling the child until it actually exits.
                    wait_only = true;
                }
                Err(syscall::TerminateReapError::Wait(_)) => {
                    wait_only = false;
                }
            }
            attempts += 1;
            if attempts >= 8 {
                // Still alive/unconfirmed: return the error WITHOUT closing
                // the handle so the child is never silently orphaned.
                return result;
            }
            let backoff = 50u64.saturating_mul(1u64 << attempts.min(5)).min(1_500);
            if syscall::sys_sleep_ms(backoff).is_err() {
                for _ in 0..1024 { syscall::sys_yield(); }
            }
        }
    }
    if stopped {
        if let Err(e) = syscall::sys_close(fd) {
            if result.is_ok() {
                return Err(e);
            }
        }
    }
    result
}

// Explicit interactive-UI readiness contract (#1146):
// - A spawned UI signals readiness by calling DismissBootSplash.
// - NeoInit polls BootSplash with short bounded wait slices while the splash is
//   active; it never delays a boot where the splash is inactive.
// - Query failure is NOT treated as successful handoff: unsupported, access
//   denied and generic query errors are reported distinctly and supervision
//   falls back to waiting for the child exit only.
// - If the UI exits before dismissing, NeoInit attempts the dismissal and
//   reports success/failure accurately.
// - If the UI never dismisses within the bounded deadline, NeoInit retries the
//   fallback dismissal at a bounded interval while continuing to supervise the
//   live child (never kills it and never returns early while it is alive).
const SHELL_SPLASH_SLICE_MS: u64 = 100;
const SHELL_SPLASH_FALLBACK_MS: u64 = 8_000;
const SHELL_SPLASH_RETRY_MS: u64 = 1_000;

enum ShellError {
    Spawn(i64),
    /// Child was terminated and confirmed stopped; safe to back off/respawn.
    Wait(i64),
    /// Child could not be confirmed stopped; handle stays open and the main
    /// loop must not respawn until stop is confirmed.
    StopPending { fd: u8, original: i64 },
}

enum ShellOutcome {
    /// UI dismissed the splash itself before exiting.
    Handoff,
    /// Kernel reported no graphical splash (GOP unavailable/verbose/splash off).
    NoGraphicalSplash,
    /// Child exited while the splash was still active; fallback dismissal result.
    EarlyExit { dismiss_err: Option<i64> },
    /// Bounded deadline elapsed; NeoInit dismissed the splash, child later exited.
    FallbackDismissed,
    /// Deadline elapsed but every fallback dismissal attempt failed; child later
    /// exited and the error is retained for reporting.
    FallbackDismissFailed(i64),
    /// Query class unsupported by the kernel (ENOSYS/EINVAL).
    QueryUnsupported(i64),
    /// Query denied (EACCES/EPERM), e.g. DACL/token/session policy.
    QueryDenied(i64),
    /// Any other open/query failure.
    QueryFailed(i64),
    /// Splash query failed, then NeoInit's bounded fallback dismissal succeeded.
    QueryFailureFallbackDismissed(i64),
}

struct ShellRun {
    outcome: ShellOutcome,
    elapsed_ms: u64,
}

/// Wait indefinitely for the child after readiness supervision has ended (or
/// was unavailable). Never returns while the child is alive.
fn wait_after_readiness(fd: u8, outcome: ShellOutcome) -> Result<ShellOutcome, i64> {
    emit_readiness_outcome(&outcome);
    // Bounded slices with periodic child_alive heartbeats while the
    // supervised app remains alive (lets readiness E2E verify liveness across
    // its observation window without blocking mute forever).
    let log = libneodos::debuglog::DebugLog::open().ok();
    let log_fd = log.as_ref().map(|l| l.fd());
    let mut elapsed: u64 = 0;
    let mut next_hb: u64 = 0;
    loop {
        if elapsed >= next_hb {
            if let Some(fd) = log_fd {
                write_dec_line_fd(
                    fd,
                    b"[neoinit] supervise child_alive=1 elapsed_ms=",
                    elapsed,
                );
            }
            next_hb = if elapsed < 30_000 { elapsed + 1_000 } else { elapsed + 30_000 };
        }
        match syscall::sys_ob_wait_timeout(fd, 250) {
            Ok(()) => return Ok(outcome),
            Err(e) if e == syscall::ETIMEDOUT => {
                elapsed = elapsed.saturating_add(250);
            }
            Err(e) => return Err(e),
        }
    }
}

fn classify_query_error(e: i64) -> ShellOutcome {
    if e == syscall::ENOSYS || e == syscall::EINVAL {
        ShellOutcome::QueryUnsupported(e)
    } else if e == syscall::EACCES || e == syscall::EPERM {
        ShellOutcome::QueryDenied(e)
    } else {
        ShellOutcome::QueryFailed(e)
    }
}

/// Readiness query failed: never treat that as a successful handoff and never
/// silently switch to an infinite wait while the splash state is unknown.
/// Retry fallback dismissal in bounded slices (so a UI that exits is still
/// reaped immediately, and a live UI is never respawned over); if dismissal
/// succeeds readiness is established by the kernel transition and we can wait
/// for the child exit. The original query error is reported when the child
/// eventually exits unless a dismissal later succeeded.
fn supervise_query_failure(fd: u8, query_err: i64) -> Result<ShellOutcome, i64> {
    let mut waited = 0u64;
    let mut next_retry = 0u64;
    loop {
        if waited >= next_retry {
            match libneodos::console::try_dismiss_boot_splash() {
                Ok(()) => {
                    write_str(b"[neoinit] splash query unavailable; fallback dismiss ok\r\n");
                    return wait_after_readiness(
                        fd,
                        ShellOutcome::QueryFailureFallbackDismissed(query_err),
                    );
                }
                Err(_) => {
                    next_retry = waited.saturating_add(SHELL_SPLASH_RETRY_MS);
                }
            }
        }
        let slice = SHELL_SPLASH_SLICE_MS
            .min(next_retry.saturating_sub(waited))
            .max(1);
        match syscall::sys_ob_wait_timeout(fd, slice) {
            Ok(()) => return Ok(classify_query_error(query_err)),
            Err(e) if e == syscall::ETIMEDOUT => {
                waited = waited.saturating_add(slice);
            }
            Err(e) => {
                match libneodos::console::try_dismiss_boot_splash() {
                    Ok(()) => write_str(b"[neoinit] wait failure fallback dismiss ok\r\n"),
                    Err(de) => {
                        write_str(b"[neoinit] wait failure fallback dismiss FAILED: errno ");
                        write_errno(de);
                        write_str(b"\r\n");
                    }
                }
                return Err(e);
            }
        }
    }
}

/// Wait for the interactive shell, applying the readiness/splash fallback.
fn supervise_shell(fd: u8) -> Result<ShellOutcome, i64> {
    let initial = match libneodos::console::boot_splash_active_checked() {
        Ok(v) => v,
        Err(e) => {
            return supervise_query_failure(fd, e);
        }
    };
    if !initial {
        return wait_after_readiness(fd, ShellOutcome::NoGraphicalSplash);
    }

    let mut waited = 0u64;
    let mut next_dismiss_try = SHELL_SPLASH_FALLBACK_MS;
    let mut last_dismiss_err: Option<i64> = None;
    loop {
        match libneodos::console::boot_splash_active_checked() {
            Ok(false) => {
                let outcome = match last_dismiss_err {
                    Some(e) => ShellOutcome::FallbackDismissFailed(e),
                    None => ShellOutcome::Handoff,
                };
                return wait_after_readiness(fd, outcome);
            }
            Ok(true) => {}
            Err(e) => {
                return supervise_query_failure(fd, e);
            }
        }

        if waited >= next_dismiss_try {
            match libneodos::console::try_dismiss_boot_splash() {
                Ok(()) => {
                    write_str(b"[neoinit] shell readiness timeout; fallback dismiss ok\r\n");
                    return wait_after_readiness(fd, ShellOutcome::FallbackDismissed);
                }
                Err(e) => {
                    if last_dismiss_err.is_none() {
                        write_str(b"[neoinit] splash fallback dismiss FAILED: errno ");
                        write_errno(e);
                        write_str(b"\r\n");
                    }
                    last_dismiss_err = Some(e);
                    next_dismiss_try = waited.saturating_add(SHELL_SPLASH_RETRY_MS);
                }
            }
        }

        let target = if waited < SHELL_SPLASH_FALLBACK_MS {
            SHELL_SPLASH_FALLBACK_MS
        } else {
            next_dismiss_try
        };
        let slice = SHELL_SPLASH_SLICE_MS
            .min(target.saturating_sub(waited))
            .max(1);
        match syscall::sys_ob_wait_timeout(fd, slice) {
            Ok(()) => {
                // Child exited before readiness; attempt dismissal once and
                // report the actual result to the caller.
                let dismiss_err = match libneodos::console::try_dismiss_boot_splash() {
                    Ok(()) => None,
                    Err(e) => Some(e),
                };
                let outcome = ShellOutcome::EarlyExit { dismiss_err };
                emit_readiness_outcome(&outcome);
                return Ok(outcome);
            }
            Err(e) if e == syscall::ETIMEDOUT => {
                waited = waited.saturating_add(slice);
            }
            Err(e) => {
                // Wait itself failed; attempt to reveal the console and report
                // the dismiss result accurately before returning the wait error.
                match libneodos::console::try_dismiss_boot_splash() {
                    Ok(()) => write_str(b"[neoinit] wait failure fallback dismiss ok\r\n"),
                    Err(de) => {
                        write_str(b"[neoinit] wait failure fallback dismiss FAILED: errno ");
                        write_errno(de);
                        write_str(b"\r\n");
                    }
                }
                return Err(e);
            }
        }
    }
}

static SPAWN_SESSION_SEQ: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);

fn spawn_and_supervise_shell(path: &str, as_user: bool) -> Result<ShellRun, ShellError> {
    let session = SPAWN_SESSION_SEQ.fetch_add(1, core::sync::atomic::Ordering::Relaxed) + 1;
    {
        let mut buf = [0u8; 768];
        let prefix = b"[neoinit] spawn session=";
        let mut n = prefix.len();
        buf[..n].copy_from_slice(prefix);
        push_dec(&mut buf, &mut n, session as u64);
        let mid = b" path=";
        let mid_n = mid.len().min(buf.len() - n - 2);
        buf[n..n + mid_n].copy_from_slice(&mid[..mid_n]);
        n += mid_n;
        let pb = path.as_bytes();
        let pn = pb.len().min(buf.len() - n - 2);
        buf[n..n + pn].copy_from_slice(&pb[..pn]);
        n += pn;
        buf[n] = b'\r';
        buf[n + 1] = b'\n';
        write_str(&buf[..n + 2]);
    }
    let fd = syscall::sys_ob_create(path, 1, None, child_attrs(as_user))
        .map_err(ShellError::Spawn)?;
    let started = syscall::ob_uptime_ms().unwrap_or(0);
    match supervise_shell(fd) {
        Ok(outcome) => {
            let elapsed_ms = syscall::ob_uptime_ms()
                .unwrap_or(started)
                .saturating_sub(started);
            if let Err(ce) = syscall::sys_close(fd) {
                write_str(b"[neoinit] shell close FAILED after stop: errno ");
                write_errno(ce);
                write_str(b"\r\n");
                return Err(ShellError::StopPending { fd, original: ce });
            }
            Ok(ShellRun { outcome, elapsed_ms })
        }
        Err(e) => {
            // Do not respawn while a previous instance may still be alive:
            // terminate and wait for confirmed quiescence (bounded). Close the
            // handle only after confirmed stop; otherwise return StopPending
            // so the main loop keeps waiting instead of respawning over it.
            match syscall::ob_terminate_and_reap(fd, 2_000) {
                Ok(()) => {
                    if let Err(ce) = syscall::sys_close(fd) {
                        write_str(b"[neoinit] shell close FAILED after stop: errno ");
                        write_errno(ce);
                        write_str(b"\r\n");
                        return Err(ShellError::StopPending { fd, original: e });
                    }
                    Err(ShellError::Wait(e))
                }
                Err(_) => Err(ShellError::StopPending { fd, original: e }),
            }
        }
    }
}

fn try_spawn_test_as(path: &str, tag: &str, as_user: bool) {
    let mut ob_path_buf = [0u8; 512];
    let bytes = path.as_bytes();
    let total = OB_FS_PREFIX.len() + bytes.len();
    if total > ob_path_buf.len() { return; }
    ob_path_buf[..OB_FS_PREFIX.len()].copy_from_slice(OB_FS_PREFIX);
    ob_path_buf[OB_FS_PREFIX.len()..total].copy_from_slice(bytes);
    let ob_path = match core::str::from_utf8(&ob_path_buf[..total]) {
        Ok(s) => s,
        Err(_) => return,
    };
    match spawn_and_wait(ob_path, as_user) {
        Ok(()) => write_str(b"[neoinit] test completed: "),
        Err(e) => {
            write_str(b"[neoinit] test not found or failed: ");
            write_str(tag.as_bytes());
            write_str(b" (errno ");
            write_errno(e);
            write_str(b")\r\n");
            return;
        }
    }
    write_str(tag.as_bytes());
    write_str(b"\r\n");
}

fn try_spawn_test(path: &str, tag: &str) {
    try_spawn_test_as(path, tag, false);
}

/// Spawn a test binary with argv through the shared args buffer. The kernel
/// copies it into the child's EPROCESS before the parent continues.
fn try_spawn_test_with_args(path: &str, tag: &str, as_user: bool, args: &[u8]) {
    libneodos::args::write_args(args);
    try_spawn_test_as(path, tag, as_user);
    libneodos::args::write_args(b"");
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("neoinit");
    let _ = i18n::i18n_load(APP_NAME);

    write_str(b"\r\n");
    write_str(b"NeoInit v");
    write_str(NEOINIT_VERSION.as_bytes());
    write_str(b" (PID 1)\r\n");
    write_str(b"----------------------------------------\r\n");
    write_str(b"[neoinit] services managed by kernel Service Manager\r\n");

    // ── Open registry ──
    let reg_key = syscall::sys_cm_open_key(REG_KEY_PATH);
    let mut key_fd = 0xFFu8;
    match reg_key {
        Ok(fd) => {
            key_fd = fd;
            write_str(b"[neoinit] opened registry key\r\n");
        }
        Err(_) => {
            write_str(b"[neoinit] WARNING: registry key not found, using defaults\r\n");
        }
    }

    // ── Read DefaultShell ──
    let mut shell_buf = [0u8; 260];
    let shell_name = if key_fd != 0xFF {
        match read_reg_str(key_fd, "DefaultShell", &mut shell_buf) {
            Some(len) if len > 0 => {
                core::str::from_utf8(&shell_buf[..len]).unwrap_or("C:\\NeoDOS\\System\\neoshell.nxe")
            }
            _ => "C:\\NeoDOS\\System\\neoshell.nxe",
        }
    } else {
        "C:\\NeoDOS\\System\\neoshell.nxe"
    };

    // ── Read EnableVT ──
    let enable_vt = if key_fd != 0xFF {
        read_reg_dword(key_fd, "EnableVT").unwrap_or(1)
    } else {
        1
    };

    // ── Read WaitForNetwork ──
    let wait_for_network = if key_fd != 0xFF {
        read_reg_dword(key_fd, "WaitForNetwork").unwrap_or(0)
    } else {
        0
    };

    // ── Read EnableTests ──
    let enable_tests = if key_fd != 0xFF {
        read_reg_dword(key_fd, "EnableTests").unwrap_or(0)
    } else {
        0
    };

    // ── Read EnableDurabilityTest ──
    let enable_durability = if key_fd != 0xFF {
        read_reg_dword(key_fd, "EnableDurabilityTest").unwrap_or(0) != 0
    } else {
        false
    };

    // ── Read EnableNeodiskTest ──
    let enable_neodisk_test = if key_fd != 0xFF {
        read_reg_dword(key_fd, "EnableNeodiskTest").unwrap_or(0) != 0
    } else {
        false
    };

    // ── Read EnableNetworkTest ──
    let enable_net_test = if key_fd != 0xFF {
        read_reg_dword(key_fd, "EnableNetworkTest").unwrap_or(0)
    } else {
        0
    };

    // ── Close registry key ──
    if key_fd != 0xFF {
        let _ = syscall::sys_close(key_fd);
    }
    if enable_durability {
        write_str(b"[neoinit] durability test enabled\r\n");
    }

    // ── Wait for network if configured ──
    if wait_for_network != 0 {
        write_str(b"[neoinit] waiting for network...\r\n");
        for _ in 0..100_000 {
            syscall::sys_yield();
        }
    }
    if enable_tests != 0 {
        // AUDIT-001 / #809 end-to-end probe: cmdtest runs once with the
        // unprivileged account (must be denied) and once as SYSTEM (must not be
        // blocked by the authorization gate).
        if enable_neodisk_test {
            try_spawn_test_with_args(
                "C:\\Programs\\neodisk.nxe",
                "NEODISK-FORMATTEST",
                false,
                b"/FORMATTEST",
            );
        }
        if enable_durability {
            write_str(b"[neoinit] spawning durability probe\r\n");
            try_spawn_test_with_args(
                "C:\\NeoDOS\\System\\Tools\\durability.nxe",
                "DURABILITY",
                false,
                b"DURABILITY",
            );
        }
        if !enable_durability {
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "NEMAUTH-USER", true, b"NEMAUTH");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "NEMAUTH-ADMIN", false, b"NEMAUTH");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "NEMLOAD", false, b"NEMLOAD");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "USERWIN", true, b"USERWIN");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "PRIVSET", true, b"PRIVSET");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "PATHSLASH", true, b"PATHSLASH");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "FILETEST", true, b"FILETEST");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "SUBSTTEST", false, b"SUBSTTEST");
        // #945: remote Ring-3 termination on SMP (victim spinning on another CPU).
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "SMPKILL", false, b"SMPKILL");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "ASYNCTEST", false, b"ASYNCTEST");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "STORAGETEST", false, b"STORAGETEST");
        try_spawn_test_with_args("C:\\Programs\\neodisk.nxe", "NEODISKTEST", false, b"/SELFTEST");
        // #500: CLI contract (destructive gate + documented exit codes) runs
        // without touching any device.
        try_spawn_test_with_args("C:\\Programs\\neodisk.nxe", "NEODISK-CONTRACT", false, b"/CONTRACTTEST");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "TRUSTAUTH-ADMIN", false, b"TRUSTAUTH-ADMIN");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "TRUSTPERSIST", false, b"TRUSTPERSIST");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "TRUSTCORRUPT", false, b"TRUSTCORRUPT");
        try_spawn_test_with_args("C:\\System\\Tools\\certctl.nxe", "CERTREPAIR", false, b"repair");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "TRUSTREPAIRCHECK", false, b"TRUSTREPAIRCHECK");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "TRUSTAUTH-USER", true, b"TRUSTAUTH-USER");
        // #42/#43/#786: VFS DACL enforcement seen from Ring 3 as a user.
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "ACLTEST", true, b"ACLTEST");
        // #786: HTTPS with a private CA from the system bundle, as a
        // non-privileged user. Skips cleanly when no test server is running.
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "HTTPS-CA", true, b"HTTPS-CA");
        // #882 phase 1: Ring 3 load + translate through i18n.nxl.
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "I18NTEST", false, b"I18NTEST");
        // #883 phase 2a: system locale is readable but user-write denied.
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "LOCALEAUTH-USER", true, b"LOCALEAUTH-USER");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "LOCALEAUTH-ADMIN", false, b"LOCALEAUTH-ADMIN");
        try_spawn_test_with_args("C:\\Programs\\nxlocale.nxe", "NXLOCALE", true, b"/SELFTEST");
        try_spawn_test_with_args("C:\\Programs\\nxlocale.nxe", "NXLOCALE-ADMIN", false, b"/SELFTEST:ADMIN");
        // #886: graphical-free regional data and datetime integration.
        try_spawn_test_with_args("C:\\Programs\\nxlocale.nxe", "NXLOCALE-REGION", true, b"region");
        try_spawn_test_with_args("C:\\Programs\\datetime.nxe", "DATETIME", true, b"/SELFTEST");
        // #885 pilot: ver translates through libi18n directly.
        try_spawn_test_with_args("C:\\System\\Tools\\ver.nxe", "VER-I18N", true, b"/?");
        try_spawn_test_with_args("C:\\NeoDOS\\System\\Tools\\nxptest.nxe", "NXPTEST", false, b"/SELFTEST");
        try_spawn_test_with_args("C:\\NeoDOS\\System\\Tools\\nxptest.nxe", "NXPTEST-E2E", false, b"/E2E");
        try_spawn_test("C:\\Programs\\cmdtest.nxe", "CMDTEST");
        // #468: seek/read-at-offset before the Doom port.
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "SEEKTEST", false, b"SEEKTEST");
        // #92: per-user locale preference (SID-scoped registry).
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "USERLOCALE", true, b"USERLOCALE");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "PACKTEST", false, b"PACKTEST");
        try_spawn_test("C:\\System\\Tools\\tcptest.nxe", "TCPTEST");
        try_spawn_test("C:\\System\\Tools\\netcli.nxe", "NETCLI");
        try_spawn_test("C:\\System\\Tools\\netsrv.nxe", "NETSRV");
        try_spawn_test("C:\\System\\Tools\\stresscmd.nxe", "STRESSCMD");
        try_spawn_test_with_args("C:\\Programs\\cmdtest.nxe", "WAITTEST", false, b"WAITTEST");
        try_spawn_test("C:\\System\\Tools\\shtest.nxe", "SHTEST");
        }

    }

    // ── Run network test if enabled (requires bridged networking) ──
    if enable_net_test != 0 {
        write_str(b"[neoinit] starting network test...\r\n");
        try_spawn_test("C:\\System\\Tools\\dhcptest.nxe", "DHCPTEST");
    }

    // ── Build Ob path for shell ──
    let mut ob_path_buf = [0u8; 512];
    let shell_bytes = shell_name.as_bytes();
    let total = OB_FS_PREFIX.len() + shell_bytes.len();
    if total > ob_path_buf.len() {
        write_str(b"[neoinit] ERROR: shell path too long\r\n");
        loop { syscall::sys_yield(); }
    }
    ob_path_buf[..OB_FS_PREFIX.len()].copy_from_slice(OB_FS_PREFIX);
    ob_path_buf[OB_FS_PREFIX.len()..total].copy_from_slice(shell_bytes);
    let ob_path = core::str::from_utf8(&ob_path_buf[..total]).unwrap();

    // ── Spawn loop ──
    write_str(b"[neoinit] entering spawn loop...\r\n");
    const BACKOFF_MIN_MS: u64 = 100;
    const BACKOFF_MAX_MS: u64 = 2_000;
    const SHORT_SESSION_MS: u64 = 1_000;
    let mut backoff = BACKOFF_MIN_MS;
    loop {
        write_str(b"[neoinit] ");
        write_str(tr_id!(IDS_SHELL_SPAWN).as_bytes());
        write_str(b"\r\n");
        if enable_vt != 0 {
            set_vt(0);
        }
        match spawn_and_supervise_shell(ob_path, true) {
            Ok(run) => {
                let ran = run.elapsed_ms;
                let mut session_failure = false;
                match run.outcome {
                    ShellOutcome::Handoff => {
                        write_str(b"[neoinit] shell exited after UI readiness; respawning...\r\n");
                    }
                    ShellOutcome::NoGraphicalSplash => {
                        write_str(b"[neoinit] shell exited (no graphical splash); respawning...\r\n");
                    }
                    ShellOutcome::EarlyExit { dismiss_err: None } => {
                        write_str(b"[neoinit] shell exited before readiness; fallback dismiss ok\r\n");
                    }
                    ShellOutcome::EarlyExit { dismiss_err: Some(e) } => {
                        session_failure = true;
                        write_str(b"[neoinit] shell exited before readiness; dismiss FAILED: errno ");
                        write_errno(e);
                        write_str(b"\r\n");
                    }
                    ShellOutcome::FallbackDismissed => {
                        write_str(b"[neoinit] shell exited after timeout fallback dismiss\r\n");
                    }
                    ShellOutcome::QueryFailureFallbackDismissed(e) => {
                        session_failure = true;
                        write_str(b"[neoinit] shell exited after query failure fallback dismiss: errno ");
                        write_errno(e);
                        write_str(b"\r\n");
                    }
                    ShellOutcome::FallbackDismissFailed(e) => {
                        session_failure = true;
                        write_str(b"[neoinit] shell exited; fallback dismiss FAILED: errno ");
                        write_errno(e);
                        write_str(b"\r\n");
                    }
                    ShellOutcome::QueryUnsupported(e) => {
                        session_failure = true;
                        write_str(b"[neoinit] splash query unsupported: errno ");
                        write_errno(e);
                        write_str(b"\r\n");
                    }
                    ShellOutcome::QueryDenied(e) => {
                        session_failure = true;
                        write_str(b"[neoinit] splash query access denied: errno ");
                        write_errno(e);
                        write_str(b"\r\n");
                    }
                    ShellOutcome::QueryFailed(e) => {
                        session_failure = true;
                        write_str(b"[neoinit] splash query FAILED: errno ");
                        write_errno(e);
                        write_str(b"\r\n");
                    }
                }
                if ran < SHORT_SESSION_MS || session_failure {
                    if syscall::sys_sleep_ms(backoff).is_err() {
                        for _ in 0..1024 { syscall::sys_yield(); }
                    }
                    backoff = (backoff * 2).min(BACKOFF_MAX_MS);
                } else {
                    backoff = BACKOFF_MIN_MS;
                }
            }
            Err(ShellError::Spawn(e)) => {
                // No interactive UI will appear; reveal the console so the
                // failure diagnostics are visible instead of a stuck splash.
                match libneodos::console::try_dismiss_boot_splash() {
                    Ok(()) => {
                        write_str(b"[neoinit] spawn failure fallback dismiss ok\r\n");
                    }
                    Err(de) => {
                        write_str(b"[neoinit] spawn failure fallback dismiss FAILED: errno ");
                        write_errno(de);
                        write_str(b"\r\n");
                    }
                }
                write_str(b"[neoinit] spawn FAILED: errno ");
                write_errno(e);
                write_str(b"\r\n");
                if syscall::sys_sleep_ms(backoff).is_err() {
                    for _ in 0..1024 { syscall::sys_yield(); }
                }
                backoff = (backoff * 2).min(BACKOFF_MAX_MS);
            }
            Err(ShellError::Wait(e)) => {
                match libneodos::console::try_dismiss_boot_splash() {
                    Ok(()) => {
                        write_str(b"[neoinit] wait failure fallback dismiss ok\r\n");
                    }
                    Err(de) => {
                        write_str(b"[neoinit] wait failure fallback dismiss FAILED: errno ");
                        write_errno(de);
                        write_str(b"\r\n");
                    }
                }
                write_str(b"[neoinit] shell wait FAILED: errno ");
                write_errno(e);
                write_str(b"\r\n");
                if syscall::sys_sleep_ms(backoff).is_err() {
                    for _ in 0..1024 { syscall::sys_yield(); }
                }
                backoff = (backoff * 2).min(BACKOFF_MAX_MS);
            }
            Err(ShellError::StopPending { fd, original }) => {
                write_str(b"[neoinit] shell wait FAILED: errno ");
                write_errno(original);
                write_str(b"; stop unconfirmed, holding respawn\r\n");
                let mut pending_backoff = backoff.max(50);
                let mut wait_only = false;
                let mut attempts = 0u32;
                loop {
                    let step = if wait_only {
                        match syscall::sys_ob_wait_timeout(fd, 2_000) {
                            Ok(()) => Ok(()),
                            Err(e) if e == syscall::ETIMEDOUT => {
                                Err(syscall::TerminateReapError::Timeout)
                            }
                            Err(e) => Err(syscall::TerminateReapError::Wait(e)),
                        }
                    } else {
                        syscall::ob_terminate_and_reap(fd, 2_000)
                    };
                    match step {
                        Ok(()) => {
                            if let Err(ce) = syscall::sys_close(fd) {
                                if attempts % 10 == 0 {
                                    write_str(b"[neoinit] shell close FAILED after stop: errno ");
                                    write_errno(ce);
                                    write_str(b"\r\n");
                                }
                                attempts += 1;
                            } else {
                                write_str(b"[neoinit] shell stop confirmed; respawn allowed\r\n");
                                break;
                            }
                        }
                        Err(syscall::TerminateReapError::Timeout) => {
                            wait_only = true;
                            if attempts == 0 || attempts % 10 == 0 {
                                write_str(b"[neoinit] shell stop still unconfirmed (timeout)\r\n");
                            }
                            attempts += 1;
                        }
                        Err(syscall::TerminateReapError::Terminate(te)) => {
                            wait_only = true;
                            if attempts == 0 || attempts % 10 == 0 {
                                write_str(b"[neoinit] shell terminate FAILED: errno ");
                                write_errno(te);
                                write_str(b"\r\n");
                            }
                            attempts += 1;
                        }
                        Err(syscall::TerminateReapError::Wait(we)) => {
                            wait_only = false;
                            if attempts == 0 || attempts % 10 == 0 {
                                write_str(b"[neoinit] shell reap wait FAILED: errno ");
                                write_errno(we);
                                write_str(b"\r\n");
                            }
                            attempts += 1;
                        }
                    }
                    if syscall::sys_sleep_ms(pending_backoff).is_err() {
                        for _ in 0..1024 { syscall::sys_yield(); }
                    }
                    pending_backoff = (pending_backoff * 2).min(BACKOFF_MAX_MS);
                }
                backoff = (backoff * 2).min(BACKOFF_MAX_MS);
            }
        }
    }
}
