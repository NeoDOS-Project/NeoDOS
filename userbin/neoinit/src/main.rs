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
    let copy_len = data_len.min(buf.len());
    if copy_len > 0 {
        buf[..copy_len].copy_from_slice(&reg_buf[8..8 + copy_len]);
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
    let mut i = 9usize;
    let mut v = (-e) as usize;
    if v == 0 {
        eb[i] = b'0';
    } else {
        while v > 0 {
            eb[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if i == 0 { break; }
            i -= 1;
        }
    }
    write_str(&eb[i..=9]);
}

fn child_attrs(as_user: bool) -> u64 {
    let mut attrs = 0xFFu64 | (0xFFu64 << 8) | (0xFFu64 << 16);
    if as_user {
        attrs |= 1u64 << 32;
    }
    attrs
}

/// Spawn a boot-test probe and wait indefinitely for it to finish.
/// Propagates create and wait failures (never ignores them).
fn spawn_and_wait(path: &str, as_user: bool) -> Result<(), i64> {
    let fd = syscall::sys_ob_create(path, 1, None, child_attrs(as_user))?;
    let wait_res = syscall::sys_ob_wait_timeout(fd, 0);
    let _ = syscall::sys_close(fd);
    wait_res
}

// Explicit interactive-UI readiness contract (#1146):
// - A spawned UI signals readiness by calling DismissBootSplash.
// - NeoInit polls BootSplash with short bounded wait slices while the splash is
//   active; it never delays a boot where the splash is inactive.
// - If the UI exits before dismissing, NeoInit dismisses once so the console
//   is visible for the respawn.
// - If the UI never dismisses within the bounded deadline, NeoInit dismisses as
//   a fallback but keeps supervising the live child until it exits.
const SHELL_SPLASH_SLICE_MS: u64 = 100;
const SHELL_SPLASH_FALLBACK_MS: u64 = 8_000;

enum ShellError {
    Spawn(i64),
    Wait(i64),
}

/// Wait for the interactive shell, applying the readiness/splash fallback.
fn supervise_shell(fd: u8) -> Result<(), i64> {
    if libneodos::console::boot_splash_active() == Some(true) {
        let mut waited = 0u64;
        loop {
            match libneodos::console::boot_splash_active() {
                Some(true) => {}
                _ => break, // dismissed or query unavailable: normal hand-off
            }
            if waited >= SHELL_SPLASH_FALLBACK_MS {
                libneodos::console::dismiss_boot_splash();
                write_str(b"[neoinit] shell did not dismiss boot splash; fallback dismiss\r\n");
                break;
            }
            let slice = SHELL_SPLASH_SLICE_MS.min(SHELL_SPLASH_FALLBACK_MS - waited);
            match syscall::sys_ob_wait_timeout(fd, slice) {
                Ok(()) => {
                    // The shell exited before handing off the console.
                    libneodos::console::dismiss_boot_splash();
                    write_str(b"[neoinit] shell exited before dismissing boot splash\r\n");
                    return Ok(());
                }
                Err(e) if e == syscall::ETIMEDOUT => {
                    waited += slice;
                }
                Err(e) => {
                    libneodos::console::dismiss_boot_splash();
                    return Err(e);
                }
            }
        }
    }
    // Hand-off complete (or no splash): wait indefinitely for the child exit.
    syscall::sys_ob_wait_timeout(fd, 0)
}

fn spawn_and_supervise_shell(path: &str, as_user: bool) -> Result<(), ShellError> {
    let fd = syscall::sys_ob_create(path, 1, None, child_attrs(as_user))
        .map_err(ShellError::Spawn)?;
    let res = supervise_shell(fd).map_err(ShellError::Wait);
    let _ = syscall::sys_close(fd);
    res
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
        let started = syscall::ob_uptime_ms().unwrap_or(0);
        match spawn_and_supervise_shell(ob_path, true) {
            Ok(()) => {
                let ran = syscall::ob_uptime_ms()
                    .unwrap_or(started)
                    .saturating_sub(started);
                write_str(b"[neoinit] shell exited, respawning...\r\n");
                if ran < SHORT_SESSION_MS {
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
                libneodos::console::dismiss_boot_splash();
                write_str(b"[neoinit] spawn FAILED: errno ");
                write_errno(e);
                write_str(b"\r\n");
                if syscall::sys_sleep_ms(backoff).is_err() {
                    for _ in 0..1024 { syscall::sys_yield(); }
                }
                backoff = (backoff * 2).min(BACKOFF_MAX_MS);
            }
            Err(ShellError::Wait(e)) => {
                libneodos::console::dismiss_boot_splash();
                write_str(b"[neoinit] shell wait FAILED: errno ");
                write_errno(e);
                write_str(b"\r\n");
                if syscall::sys_sleep_ms(backoff).is_err() {
                    for _ in 0..1024 { syscall::sys_yield(); }
                }
                backoff = (backoff * 2).min(BACKOFF_MAX_MS);
            }
        }
    }
}
