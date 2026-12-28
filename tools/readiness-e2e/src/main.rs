//! `readiness-e2e` — E2E harness for the NeoInit interactive-UI readiness
//! contract (#1146).
//!
//! Rebuilds the boot image with a temporary `DefaultShell` override
//! (`NEODOS_DEFAULT_SHELL`), boots QEMU headless with a serial log and checks
//! the real NeoInit/kernel output for:
//!
//! * normal UI hand-off (NeoShell dismisses the splash itself, no fallback);
//! * early exit before readiness (fallback dismissal is reported);
//! * never-dismissing live UI (bounded timeout fallback, child stays alive and
//!   is not respawned);
//! * spawn failure (console revealed + bounded exponential retry backoff);
//! * no-GOP boot (no splash, no readiness timeout);
//! * verbose `boot.cfg` boot (no splash, no readiness timeout).
//!
//! Usage (from the NeoDOS repository root):
//!
//! ```text
//! cargo run --release --manifest-path tools/readiness-e2e/Cargo.toml -- \
//!     --config /tmp/opencode/neodev_qemu_smp2.toml
//! ```
//!
//! The tool leaves the production image restored at the end unless
//! `--no-restore` is passed. Serial logs are kept under
//! `target/readiness-e2e/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const ESP_OFFSET_BYTES: u64 = 2048 * 512;

struct Options {
    repo: PathBuf,
    neodev: String,
    config: Option<PathBuf>,
    ovmf_code: PathBuf,
    ovmf_vars: PathBuf,
    smp: u32,
    boot_timeout: Duration,
    scenarios: Vec<String>,
    keep_image: bool,
}

impl Options {
    fn parse() -> Result<Self, String> {
        let mut opts = Options {
            repo: std::env::current_dir().map_err(|e| e.to_string())?,
            neodev: "neodev".into(),
            config: None,
            ovmf_code: PathBuf::from("/usr/share/OVMF/OVMF_CODE.fd"),
            ovmf_vars: PathBuf::from("/usr/share/OVMF/OVMF_VARS.fd"),
            smp: 2,
            boot_timeout: Duration::from_secs(60),
            scenarios: Vec::new(),
            keep_image: false,
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .ok_or_else(|| format!("{arg} needs a value"))
            };
            match arg.as_str() {
                "--repo" => opts.repo = PathBuf::from(value()?),
                "--neodev" => opts.neodev = value()?,
                "--config" => opts.config = Some(PathBuf::from(value()?)),
                "--ovmf-code" => opts.ovmf_code = PathBuf::from(value()?),
                "--ovmf-vars" => opts.ovmf_vars = PathBuf::from(value()?),
                "--smp" => {
                    opts.smp = value()?
                        .parse()
                        .map_err(|_| "invalid --smp".to_string())?
                }
                "--boot-timeout" => {
                    opts.boot_timeout =
                        Duration::from_secs(value()?.parse().map_err(|_| "invalid --boot-timeout")?)
                }
                "--scenario" => opts.scenarios.push(value()?),
                "--no-restore" => opts.keep_image = true,
                "--help" | "-h" => {
                    println!(
                        "usage: readiness-e2e [--repo DIR] [--neodev PATH] [--config FILE] \
                         [--ovmf-code FILE] [--ovmf-vars FILE] [--smp N] \
                         [--boot-timeout SECS] [--scenario NAME]... [--no-restore]\n\
                         scenarios: ready_handoff early_exit timeout_fallback \
                         spawn_failure no_gop verbose"
                    );
                    std::process::exit(0);
                }
                other => return Err(format!("unknown option: {other}")),
            }
        }
        Ok(opts)
    }
}

struct Scenario {
    name: &'static str,
    default_shell: &'static str,
    /// Serial marker that tells the harness the scenario reached its target
    /// state; after seeing it we keep observing for `observe_after` to catch
    /// unwanted respawns/fallback transitions.
    marker: &'static str,
    observe_after: Duration,
    gop: bool,
    verbose: bool,
}

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "ready_handoff",
        default_shell: r"C:\Programs\neoshell.nxe",
        marker: "[neoinit] entering spawn loop...",
        // Longer than SHELL_SPLASH_FALLBACK_MS (8 s): absence of the timeout
        // line proves NeoShell dismissed the splash itself before the deadline.
        observe_after: Duration::from_secs(10),
        gop: true,
        verbose: false,
    },
    Scenario {
        name: "early_exit",
        default_shell: r"C:\Programs\cmdtest.nxe",
        marker: "shell exited before readiness; fallback dismiss ok",
        observe_after: Duration::from_millis(500),
        gop: true,
        verbose: false,
    },
    Scenario {
        name: "timeout_fallback",
        default_shell: r"C:\System\Tools\dhcpd.nxe",
        marker: "shell readiness timeout; fallback dismiss ok",
        // Keep observing to verify the live child is not respawned.
        observe_after: Duration::from_secs(4),
        gop: true,
        verbose: false,
    },
    Scenario {
        name: "spawn_failure",
        default_shell: r"C:\Programs\__missing_ui__.nxe",
        marker: "spawn failure fallback dismiss ok",
        // Observe several exponential backoff retries (100 ms -> 2 s cap).
        observe_after: Duration::from_secs(4),
        gop: true,
        verbose: false,
    },
    Scenario {
        name: "no_gop",
        default_shell: r"C:\Programs\cmdtest.nxe",
        marker: "shell exited (no graphical splash)",
        observe_after: Duration::from_millis(500),
        gop: false,
        verbose: false,
    },
    Scenario {
        name: "no_gop_live",
        default_shell: r"C:\System\Tools\dhcpd.nxe",
        marker: "[dhcpd] NeoDOS DHCP Service",
        observe_after: Duration::from_secs(4),
        gop: false,
        verbose: false,
    },
    Scenario {
        name: "verbose",
        default_shell: r"C:\Programs\cmdtest.nxe",
        marker: "shell exited (no graphical splash)",
        observe_after: Duration::from_millis(500),
        gop: true,
        verbose: true,
    },
];

fn main() {
    let opts = match Options::parse() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("readiness-e2e: {e}");
            std::process::exit(2);
        }
    };
    match run(&opts) {
        Ok(true) => std::process::exit(0),
        Ok(false) => std::process::exit(1),
        Err(e) => {
            eprintln!("readiness-e2e: {e}");
            std::process::exit(2);
        }
    }
}

fn run(opts: &Options) -> Result<bool, String> {
    let log_dir = opts.repo.join("target").join("readiness-e2e");
    fs::create_dir_all(&log_dir).map_err(|e| format!("create log dir: {e}"))?;
    let work_dir = std::env::temp_dir().join(format!("neodos-readiness-e2e-{}", std::process::id()));
    fs::create_dir_all(&work_dir).map_err(|e| format!("create work dir: {e}"))?;

    let selected: Vec<&Scenario> = SCENARIOS
        .iter()
        .filter(|s| opts.scenarios.is_empty() || opts.scenarios.iter().any(|n| n == s.name))
        .collect();
    if selected.is_empty() {
        return Err(format!(
            "no matching scenario (available: {})",
            SCENARIOS
                .iter()
                .map(|s| s.name)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    // Build all artifacts once and create the production image. Per-scenario
    // runs only regenerate the SYSTEM hive + disk image (`neodev image
    // --no-build`), which keeps the suite fast without skipping real boots.
    prepare_base_image(opts, &log_dir)?;

    let mut failed = 0u32;
    for scenario in &selected {
        println!("=== readiness-e2e: {} ===", scenario.name);
        match run_scenario(opts, scenario, &work_dir, &log_dir) {
            Ok(true) => println!("[PASS] {}", scenario.name),
            Ok(false) => {
                println!("[FAIL] {}", scenario.name);
                failed += 1;
            }
            Err(e) => {
                println!("[FAIL] {}: {}", scenario.name, e);
                failed += 1;
            }
        }
    }

    // Restore the production image/hive so the worktree is left bootable with
    // the default NeoShell.
    if !opts.keep_image {
        let restore_log = log_dir.join("restore_image.log");
        match run_neodev_image(opts, None, &restore_log) {
            Ok(()) => println!("restored default image (log: {})", restore_log.display()),
            Err(e) => {
                println!("[FAIL] restore production image: {e}");
                failed += 1;
            }
        }
    }

    let _ = fs::remove_dir_all(&work_dir);
    Ok(failed == 0)
}

fn run_scenario(
    opts: &Options,
    scenario: &Scenario,
    work_dir: &Path,
    log_dir: &Path,
) -> Result<bool, String> {
    let build_log = log_dir.join(format!("{}_image.log", scenario.name));
    run_neodev_image(opts, Some(scenario.default_shell), &build_log)?;

    let serial_path = log_dir.join(format!("{}.serial.log", scenario.name));
    let _ = fs::remove_file(&serial_path);
    let vars_path = work_dir.join(format!("{}_OVMF_VARS.fd", scenario.name));
    fs::copy(&opts.ovmf_vars, &vars_path)
        .map_err(|e| format!("copy OVMF vars: {e}"))?;

    let disk_path = if scenario.verbose {
        let copy = work_dir.join(format!("{}_disk.img", scenario.name));
        fs::copy(opts.repo.join("disk_image.img"), &copy)
            .map_err(|e| format!("copy disk image for verbose boot.cfg: {e}"))?;
        let boot_cfg = work_dir.join("boot.cfg");
        fs::write(&boot_cfg, b"VERBOSE=1\nSPLASH=1\n")
            .map_err(|e| format!("write boot.cfg: {e}"))?;
        let spec = format!("{}@@{}", copy.display(), ESP_OFFSET_BYTES);
        let status = Command::new("mcopy")
            .args(["-i", &spec, "-o"])
            .arg(&boot_cfg)
            .arg("::/EFI/NeoDOS/boot.cfg")
            .status()
            .map_err(|e| format!("run mcopy (install mtools): {e}"))?;
        if !status.success() {
            return Err("mcopy failed to place /EFI/NeoDOS/boot.cfg".into());
        }
        copy
    } else {
        opts.repo.join("disk_image.img")
    };

    let mut qemu = Command::new("qemu-system-x86_64");
    qemu.args([
        "-machine",
        "q35,accel=kvm",
        "-smp",
        &opts.smp.to_string(),
        "-cpu",
        "host",
        "-display",
        "none",
        "-no-reboot",
        "-m",
        "512M",
    ]);
    if scenario.gop {
        qemu.args(["-vga", "std"]);
    } else {
        qemu.args(["-vga", "none"]);
    }
    qemu.arg("-drive")
        .arg(format!(
            "if=pflash,format=raw,readonly=on,file={}",
            opts.ovmf_code.display()
        ))
        .arg("-drive")
        .arg(format!("if=pflash,format=raw,file={}", vars_path.display()))
        .args(["-device", "ahci,id=ahci", "-drive"])
        .arg(format!(
            "if=none,format=raw,file={},id=mydisk",
            disk_path.display()
        ))
        .args(["-device", "ide-hd,drive=mydisk,bus=ahci.0"])
        .args([
            "-netdev",
            "user,id=net0,net=10.0.1.0/24,dhcpstart=10.0.1.80,host=10.0.1.1",
            "-device",
            "e1000,netdev=net0",
        ])
        .arg("-serial")
        .arg(format!("file:{}", serial_path.display()))
        .args(["-monitor", "none"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = qemu
        .spawn()
        .map_err(|e| format!("failed to start qemu-system-x86_64: {e}"))?;

    let log = wait_for_marker(
        &mut child,
        &serial_path,
        scenario.marker.as_bytes(),
        scenario.observe_after,
        opts.boot_timeout,
    );
    let _ = child.kill();
    let _ = child.wait();

    let text = String::from_utf8_lossy(&log).replace('\r', "");
    fs::write(
        log_dir.join(format!("{}.txt", scenario.name)),
        &text,
    )
    .map_err(|e| format!("write readable log: {e}"))?;

    let mut checks: Vec<(&str, bool)> = Vec::new();
    match scenario.name {
        "ready_handoff" => {
            checks.push((
                "GOP splash rendered",
                text.contains("[+] Boot splash:"),
            ));
            checks.push((
                "NeoShell spawned once",
                count(&text, r"handler_ob_create Process: path='\Global\FileSystem\C:\Programs\neoshell.nxe'") == 1,
            ));
            checks.push((
                "no readiness timeout/fallback",
                !text.contains("shell readiness timeout")
                    && !text.contains("splash fallback dismiss FAILED"),
            ));
            checks.push((
                "no shell exit/respawn while alive",
                !text.contains("shell exited") && !text.contains("shell wait FAILED"),
            ));
            checks.push((
                "no readiness query errors",
                !text.contains("splash query unavailable")
                    && !text.contains("splash query access denied")
                    && !text.contains("splash query unsupported")
                    && !text.contains("splash query FAILED"),
            ));
        }
        "early_exit" => {
            checks.push((
                "GOP splash rendered",
                text.contains("[+] Boot splash:"),
            ));
            checks.push((
                "early exit reported with successful fallback dismissal",
                text.contains("shell exited before readiness; fallback dismiss ok"),
            ));
            checks.push((
                "no readiness timeout fallback",
                !text.contains("shell readiness timeout"),
            ));
            checks.push((
                "no dismiss failure",
                !text.contains("fallback dismiss FAILED")
                    && !text.contains("spawn failure fallback dismiss FAILED"),
            ));
        }
        "timeout_fallback" => {
            checks.push((
                "GOP splash rendered",
                text.contains("[+] Boot splash:"),
            ));
            checks.push((
                "bounded readiness timeout dismissed splash",
                text.contains("shell readiness timeout; fallback dismiss ok"),
            ));
            checks.push((
                "default shell child spawned once (not respawned)",
                count(
                    &text,
                    r"handler_ob_create Process: path='\Global\FileSystem\C:\System\Tools\dhcpd.nxe'",
                ) == 1,
            ));
            checks.push((
                "never-dismissing child kept running",
                text.contains("[dhcpd] NeoDOS DHCP Service"),
            ));
            checks.push((
                "live child not exited or replaced",
                !text.contains("shell exited") && !text.contains("shell FAILED"),
            ));
            checks.push((
                "no dismiss failure",
                !text.contains("fallback dismiss FAILED"),
            ));
        }
        "spawn_failure" => {
            checks.push((
                "spawn failure revealed console",
                text.contains("spawn failure fallback dismiss ok"),
            ));
            let failed_count = count(&text, "spawn FAILED");
            checks.push((
                "spawn failures reported",
                failed_count >= 2,
            ));
            checks.push((
                "bounded backoff (no respawn storm)",
                failed_count <= 12,
            ));
            checks.push((
                "no dismiss failure",
                !text.contains("fallback dismiss FAILED"),
            ));
        }
        "no_gop" => {
            checks.push((
                "no graphical splash",
                !text.contains("[+] Boot splash:"),
            ));
            checks.push((
                "no-splash readiness path reported",
                text.contains("shell exited (no graphical splash)"),
            ));
            checks.push((
                "no readiness timeout/failure",
                !text.contains("shell readiness timeout")
                    && !text.contains("splash query"),
            ));
        }
        "no_gop_live" => {
            checks.push((
                "no graphical splash",
                !text.contains("[+] Boot splash:"),
            ));
            checks.push((
                "live child spawned once without splash",
                count(
                    &text,
                    r"handler_ob_create Process: path='\Global\FileSystem\C:\System\Tools\dhcpd.nxe'",
                ) == 1,
            ));
            checks.push((
                "live no-GOP UI not killed or respawned",
                text.contains("[dhcpd] NeoDOS DHCP Service")
                    && !text.contains("shell readiness timeout")
                    && !text.contains("shell exited")
                    && !text.contains("shell FAILED"),
            ));
        }
        "verbose" => {
            checks.push((
                "boot.cfg verbose parsed",
                text.contains("boot.cfg: VERBOSE=1"),
            ));
            checks.push((
                "no graphical splash in verbose boot",
                !text.contains("[+] Boot splash:"),
            ));
            checks.push((
                "no-splash readiness path reported",
                text.contains("shell exited (no graphical splash)"),
            ));
            checks.push((
                "no readiness timeout/failure",
                !text.contains("shell readiness timeout")
                    && !text.contains("splash query"),
            ));
        }
        _ => {}
    }
    checks.push((
        "no kernel panic",
        !text.contains("KERNEL PANIC") && !text.contains("PANIC:"),
    ));
    checks.push((
        "marker observed before timeout",
        text.contains(scenario.marker),
    ));

    let mut all_ok = true;
    for (label, ok) in &checks {
        println!("  [{}] {}", if *ok { "PASS" } else { "FAIL" }, label);
        if !ok {
            all_ok = false;
        }
    }
    println!("  log: {} (serial: {})", log_dir.join(format!("{}.txt", scenario.name)).display(), serial_path.display());
    Ok(all_ok)
}

fn prepare_base_image(opts: &Options, log_dir: &Path) -> Result<(), String> {
    let log_path = log_dir.join("base_build.log");
    let out = fs::File::create(&log_path).map_err(|e| format!("create base build log: {e}"))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&opts.neodev);
    cmd.args(["build", "--image"])
        .current_dir(&opts.repo)
        .env_remove("NEODOS_DEFAULT_SHELL")
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    if let Some(cfg) = &opts.config {
        cmd.args(["--config"]).arg(cfg);
    }
    let status = cmd
        .status()
        .map_err(|e| format!("neodev build --image failed to start: {e}"))?;
    if !status.success() {
        return Err(format!(
            "neodev build --image failed (see {})",
            log_path.display()
        ));
    }
    Ok(())
}

/// Regenerate the SYSTEM hive (optionally with a temporary DefaultShell
/// override) and the disk image from the already-built kernel/userland.
/// `neodev image` (without `--no-build`) is required so NEM drivers are built
/// fresh instead of falling back to the stale `data/nem_bin` copies.
fn run_neodev_image(opts: &Options, default_shell: Option<&str>, log_path: &Path) -> Result<(), String> {
    let out = fs::File::create(log_path).map_err(|e| format!("create image log: {e}"))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&opts.neodev);
    cmd.args(["image"])
        .current_dir(&opts.repo)
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    match default_shell {
        Some(shell) => {
            cmd.env("NEODOS_DEFAULT_SHELL", shell);
        }
        None => {
            cmd.env_remove("NEODOS_DEFAULT_SHELL");
        }
    }
    if let Some(cfg) = &opts.config {
        cmd.args(["--config"]).arg(cfg);
    }
    let status = cmd
        .status()
        .map_err(|e| format!("neodev image failed to start: {e}"))?;
    if !status.success() {
        return Err(format!(
            "neodev image failed (see {})",
            log_path.display()
        ));
    }
    Ok(())
}

fn wait_for_marker(
    child: &mut Child,
    serial_path: &Path,
    marker: &[u8],
    observe_after: Duration,
    boot_timeout: Duration,
) -> Vec<u8> {
    let started = Instant::now();
    let mut seen_at: Option<Instant> = None;
    loop {
        if let Ok(Some(_status)) = child.try_wait() {
            // VM died before the marker: fail fast instead of waiting the
            // full boot timeout; the marker check below reports the failure.
            thread::sleep(Duration::from_millis(200));
            return fs::read(serial_path).unwrap_or_default();
        }
        let data = fs::read(serial_path).unwrap_or_default();
        if seen_at.is_none() && contains_bytes(&data, marker) {
            seen_at = Some(Instant::now());
        }
        if let Some(t) = seen_at {
            if t.elapsed() >= observe_after {
                return data;
            }
        }
        if started.elapsed() >= boot_timeout {
            return data;
        }
        thread::sleep(Duration::from_millis(150));
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}
