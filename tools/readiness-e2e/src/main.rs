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
                         scenarios: ready_handoff early_exit early_exit_backoff \
                         timeout_fallback spawn_failure no_gop no_gop_live verbose"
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
    /// Serial marker proving this scenario entered its supervision path.
    trigger: &'static str,
    /// Affirmative evidence that must all be present before the observation
    /// window starts (ConsoleReady/handoff, fallback dismissal, etc.).
    evidence: &'static [&'static str],
    /// Keep observing after evidence for this long to catch unwanted
    /// respawns/exit/liveness regressions.
    observe_after: Duration,
    /// Whether the supervised UI must stay alive through the window.
    liveness: bool,
    gop: bool,
    verbose: bool,
}

const CONSOLE_READY: &str = "[console] splash state=ConsoleReady";
const SPAWN_SESSION_1: &str = "[neoinit] spawn session=1 ";

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "ready_handoff",
        default_shell: r"C:\Programs\neoshell.nxe",
        trigger: SPAWN_SESSION_1,
        evidence: &[
            CONSOLE_READY,
            "[neoshell] ready dismiss=ok",
            "[neoinit] readiness outcome=handoff fallback=no child_dismissed=yes",
        ],
        // Longer than SHELL_SPLASH_FALLBACK_MS (8 s): absence of the timeout
        // line proves NeoShell dismissed the splash itself before the deadline.
        observe_after: Duration::from_secs(10),
        liveness: true,
        gop: true,
        verbose: false,
    },
    Scenario {
        name: "early_exit",
        default_shell: r"C:\Programs\cmdtest.nxe",
        trigger: SPAWN_SESSION_1,
        evidence: &[
            "[neoinit] readiness outcome=early_exit fallback=ok",
            "shell exited before readiness; fallback dismiss ok",
        ],
        observe_after: Duration::from_millis(500),
        liveness: false,
        gop: true,
        verbose: false,
    },
    Scenario {
        name: "early_exit_backoff",
        default_shell: r"C:\Programs\cmdtest.nxe",
        trigger: SPAWN_SESSION_1,
        evidence: &[
            "[neoinit] readiness outcome=early_exit fallback=ok",
            "shell exited before readiness; fallback dismiss ok",
        ],
        // Short-session respawns must back off instead of storming the CPU.
        observe_after: Duration::from_secs(3),
        liveness: false,
        gop: true,
        verbose: false,
    },
    Scenario {
        name: "timeout_fallback",
        default_shell: r"C:\System\Tools\dhcpd.nxe",
        trigger: SPAWN_SESSION_1,
        evidence: &[
            "shell readiness timeout; fallback dismiss ok",
            "[neoinit] readiness outcome=timeout_fallback",
            CONSOLE_READY,
        ],
        // Keep observing to verify the live child is not respawned and its
        // liveness heartbeat advances across the whole window.
        observe_after: Duration::from_secs(5),
        liveness: true,
        gop: true,
        verbose: false,
    },
    Scenario {
        name: "spawn_failure",
        default_shell: r"C:\Programs\__missing_ui__.nxe",
        trigger: SPAWN_SESSION_1,
        evidence: &[
            "spawn failure fallback dismiss ok",
            "spawn FAILED",
        ],
        // Observe several exponential backoff retries (100 ms -> 2 s cap).
        observe_after: Duration::from_secs(4),
        liveness: false,
        gop: true,
        verbose: false,
    },
    Scenario {
        name: "no_gop",
        default_shell: r"C:\Programs\cmdtest.nxe",
        trigger: SPAWN_SESSION_1,
        evidence: &[
            "[neoinit] readiness outcome=no_graphical_splash",
            "shell exited (no graphical splash)",
        ],
        observe_after: Duration::from_millis(500),
        liveness: false,
        gop: false,
        verbose: false,
    },
    Scenario {
        name: "no_gop_live",
        default_shell: r"C:\System\Tools\dhcpd.nxe",
        trigger: SPAWN_SESSION_1,
        evidence: &[
            "[neoinit] readiness outcome=no_graphical_splash",
            "[dhcpd] NeoDOS DHCP Service",
        ],
        observe_after: Duration::from_secs(4),
        liveness: true,
        gop: false,
        verbose: false,
    },
    Scenario {
        name: "verbose",
        default_shell: r"C:\Programs\cmdtest.nxe",
        trigger: SPAWN_SESSION_1,
        evidence: &[
            "boot.cfg: VERBOSE=1",
            "[neoinit] readiness outcome=no_graphical_splash",
            "shell exited (no graphical splash)",
        ],
        observe_after: Duration::from_millis(500),
        liveness: false,
        gop: true,
        verbose: true,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObservationStatus {
    Success,
    Timeout,
    PrematureExit,
    MissingMarker,
}

impl ObservationStatus {
    fn as_str(self) -> &'static str {
        match self {
            ObservationStatus::Success => "success",
            ObservationStatus::Timeout => "timeout",
            ObservationStatus::PrematureExit => "premature_exit",
            ObservationStatus::MissingMarker => "missing_marker",
        }
    }
}

struct Observation {
    status: ObservationStatus,
    trigger_seen: bool,
    evidence_seen: bool,
    marker_at_ms: Option<u128>,
    observe_ms: u128,
    liveness_samples: usize,
    liveness_max_ms: u128,
    vm_exit: Option<String>,
    serial: Vec<u8>,
}

struct ScenarioReport {
    observation: Observation,
    checks: Vec<(&'static str, bool)>,
    passed: bool,
}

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
    // runs only regenerate the SYSTEM hive + disk image (`neodev image`), which
    // keeps the suite fast without skipping real boots.
    prepare_base_image(opts, &log_dir)?;

    let mut failed = 0u32;
    for scenario in &selected {
        println!("=== readiness-e2e: {} ===", scenario.name);
        match run_scenario(opts, scenario, &work_dir, &log_dir) {
            Ok(report) => {
                let o = &report.observation;
                println!(
                    "  observation: status={} trigger_seen={} evidence_seen={} marker_ms={:?} observed_ms={} liveness_samples={} liveness_max_ms={} vm_exit={}",
                    o.status.as_str(),
                    o.trigger_seen,
                    o.evidence_seen,
                    o.marker_at_ms,
                    o.observe_ms,
                    o.liveness_samples,
                    o.liveness_max_ms,
                    o.vm_exit.as_deref().unwrap_or("none"),
                );
                for (label, ok) in &report.checks {
                    println!("  [{}] {}", if *ok { "PASS" } else { "FAIL" }, label);
                }
                if report.passed {
                    println!("[PASS] {}", scenario.name);
                } else {
                    println!("[FAIL] {}", scenario.name);
                    failed += 1;
                }
            }
            Err(e) => {
                println!("  observation: status=setup_failure reason={e}");
                println!("[FAIL] {}: setup_failure: {}", scenario.name, e);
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

    if let Err(e) = fs::remove_dir_all(&work_dir) {
        if work_dir.exists() {
            println!("[FAIL] cleanup temporary work dir {}: {e}", work_dir.display());
            failed += 1;
        }
    }
    Ok(failed == 0)
}

fn run_scenario(
    opts: &Options,
    scenario: &Scenario,
    work_dir: &Path,
    log_dir: &Path,
) -> Result<ScenarioReport, String> {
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

    let observation = observe_serial(
        &mut child,
        &serial_path,
        scenario,
        opts.boot_timeout,
    );
    let mut cleanup_errors: Vec<String> = Vec::new();
    if let Err(kill_err) = child.kill() {
        // kill() may race with already-exited child; only treat as cleanup
        // failure when the process is still alive/unreaped.
        match child.try_wait() {
            Ok(Some(_)) => {}
            Ok(None) => cleanup_errors.push(format!("kill failed: {kill_err}")),
            Err(wait_err) => cleanup_errors.push(format!(
                "kill failed: {kill_err}; state check failed: {wait_err}"
            )),
        }
    }
    // Never block indefinitely in wait() after a failed kill: reap through a
    // bounded try_wait loop and report a still-live child as cleanup failure.
    let reap_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < reap_deadline => {
                thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                cleanup_errors.push("child still alive after kill/cleanup timeout".into());
                break;
            }
            Err(wait_err) => {
                cleanup_errors.push(format!("wait/reap failed: {wait_err}"));
                break;
            }
        }
    }

    let text = String::from_utf8_lossy(&observation.serial).replace('\r', "");
    fs::write(
        log_dir.join(format!("{}.txt", scenario.name)),
        &text,
    )
    .map_err(|e| format!("write readable log: {e}"))?;

    let spawn_sessions = count(&text, "[neoinit] spawn session=");
    let process_spawns = |needle: &str| count(&text, needle);
    let mut checks: Vec<(&'static str, bool)> = Vec::new();
    checks.push((
        "structured observation succeeded",
        observation.status == ObservationStatus::Success,
    ));
    checks.push((
        "VM stayed alive through observation window",
        observation.vm_exit.is_none() && observation.status != ObservationStatus::PrematureExit,
    ));
    checks.push((
        "trigger marker observed",
        observation.trigger_seen,
    ));
    checks.push((
        "VM cleanup succeeded without ignored kill/wait errors",
        cleanup_errors.is_empty(),
    ));
    if !cleanup_errors.is_empty() {
        println!("  cleanup errors: {}", cleanup_errors.join("; "));
    }
    checks.push((
        "all affirmative evidence observed",
        observation.evidence_seen,
    ));
    if scenario.liveness {
        let min_heartbeats = 2usize;
        let required_max_ms = scenario.observe_after.as_millis().saturating_sub(1_200);
        checks.push((
            "live child heartbeat across observation window",
            observation.liveness_samples >= min_heartbeats
                && observation.liveness_max_ms >= required_max_ms,
        ));
    }
    match scenario.name {
        "ready_handoff" => {
            checks.push((
                "GOP splash rendered",
                text.contains("[+] Boot splash:"),
            ));
            checks.push((
                "NeoShell spawned exactly once",
                spawn_sessions == 1
                    && process_spawns(
                        r"handler_ob_create Process: path='\Global\FileSystem\C:\Programs\neoshell.nxe'",
                    ) == 1,
            ));
            checks.push((
                "affirmative ConsoleReady + shell handoff evidence",
                text.contains(CONSOLE_READY)
                    && text.contains("[neoshell] ready dismiss=ok")
                    && text.contains(
                        "[neoinit] readiness outcome=handoff fallback=no child_dismissed=yes",
                    ),
            ));
            checks.push((
                "no readiness timeout/fallback",
                !text.contains("shell readiness timeout")
                    && !text.contains("splash fallback dismiss FAILED"),
            ));
            checks.push((
                "no shell exit/respawn while alive",
                !text.contains("shell exited")
                    && !text.contains("shell wait FAILED")
                    && !text.contains("supervise child_alive=0"),
            ));
            checks.push((
                "no readiness query errors",
                !text.contains("splash query unavailable")
                    && !text.contains("splash query access denied")
                    && !text.contains("splash query unsupported")
                    && !text.contains("splash query FAILED"),
            ));
        }
        "early_exit" | "early_exit_backoff" => {
            checks.push((
                "GOP splash rendered",
                text.contains("[+] Boot splash:"),
            ));
            checks.push((
                "early exit reported with successful fallback dismissal",
                text.contains("shell exited before readiness; fallback dismiss ok")
                    && text.contains("[neoinit] readiness outcome=early_exit fallback=ok"),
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
            if scenario.name == "early_exit_backoff" {
                checks.push((
                    "respawn backoff is bounded (no spawn storm)",
                    (2..=8).contains(&spawn_sessions),
                ));
            }
        }
        "timeout_fallback" => {
            checks.push((
                "GOP splash rendered",
                text.contains("[+] Boot splash:"),
            ));
            checks.push((
                "bounded readiness timeout dismissed splash with ConsoleReady",
                text.contains("shell readiness timeout; fallback dismiss ok")
                    && text.contains(CONSOLE_READY)
                    && text.contains("[neoinit] readiness outcome=timeout_fallback"),
            ));
            checks.push((
                "default shell child spawned once (not respawned)",
                spawn_sessions == 1
                    && process_spawns(
                        r"handler_ob_create Process: path='\Global\FileSystem\C:\System\Tools\dhcpd.nxe'",
                    ) == 1,
            ));
            checks.push((
                "never-dismissing child kept running",
                text.contains("[dhcpd] NeoDOS DHCP Service"),
            ));
            checks.push((
                "live child not exited or replaced",
                !text.contains("shell exited")
                    && !text.contains("shell FAILED")
                    && !text.contains("supervise child_alive=0"),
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
                text.contains("[neoinit] readiness outcome=no_graphical_splash")
                    && text.contains("shell exited (no graphical splash)"),
            ));
            checks.push((
                "no ConsoleReady/timer fallback in no-GOP boot",
                !text.contains(CONSOLE_READY)
                    && !text.contains("shell readiness timeout")
                    && !text.contains("splash query"),
            ));
        }
        "no_gop_live" => {
            checks.push((
                "no graphical splash",
                !text.contains("[+] Boot splash:"),
            ));
            checks.push((
                "live child spawned exactly once without splash",
                spawn_sessions == 1
                    && process_spawns(
                        r"handler_ob_create Process: path='\Global\FileSystem\C:\System\Tools\dhcpd.nxe'",
                    ) == 1,
            ));
            checks.push((
                "live no-GOP UI not killed or respawned",
                text.contains("[dhcpd] NeoDOS DHCP Service")
                    && text.contains("[neoinit] readiness outcome=no_graphical_splash")
                    && !text.contains(CONSOLE_READY)
                    && !text.contains("shell readiness timeout")
                    && !text.contains("shell exited")
                    && !text.contains("shell FAILED")
                    && !text.contains("supervise child_alive=0"),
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
                text.contains("[neoinit] readiness outcome=no_graphical_splash")
                    && text.contains("shell exited (no graphical splash)"),
            ));
            checks.push((
                "no ConsoleReady/timer fallback in verbose boot",
                !text.contains(CONSOLE_READY)
                    && !text.contains("shell readiness timeout")
                    && !text.contains("splash query"),
            ));
        }
        _ => {}
    }
    checks.push((
        "no kernel panic/fault markers",
        !text.contains("KERNEL PANIC")
            && !text.contains("PANIC:")
            && !text.contains("[PANIC]")
            && !text.contains("DOUBLE FAULT")
            && !text.contains("GPF:")
            && !text.contains("panic!"),
    ));

    let mut all_ok = true;
    for (_, ok) in &checks {
        if !ok {
            all_ok = false;
        }
    }
    Ok(ScenarioReport {
        observation,
        checks,
        passed: all_ok,
    })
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

fn observe_serial(
    child: &mut Child,
    serial_path: &Path,
    scenario: &Scenario,
    boot_timeout: Duration,
) -> Observation {
    let started = Instant::now();
    let mut trigger_at: Option<Instant> = None;
    let mut evidence_at: Option<Instant> = None;
    let mut marker_at_ms: Option<u128> = None;
    let mut stable_serial = Vec::new();
    let mut vm_exit: Option<String> = None;
    let observe_window = scenario.observe_after;

    loop {
        let now = Instant::now();
        stable_serial = fs::read(serial_path).unwrap_or(stable_serial);
        let serial_contains = |needle: &str| {
            contains_bytes(&stable_serial, needle.as_bytes())
        };
        if trigger_at.is_none() && serial_contains(scenario.trigger) {
            trigger_at = Some(now);
            marker_at_ms = Some(started.elapsed().as_millis());
        }
        if trigger_at.is_some()
            && evidence_at.is_none()
            && scenario.evidence.iter().all(|e| serial_contains(e))
        {
            evidence_at = Some(now);
        }
        // Check VM liveness before declaring success on the observation
        // window: an exit/crash racing with the final poll must fail closed.
        match child.try_wait() {
            Ok(Some(status)) => {
                vm_exit = Some(format!("{status}"));
                let (samples, max_ms) = liveness_stats(&stable_serial);
                let status = ObservationStatus::PrematureExit;
                return Observation {
                    status,
                    trigger_seen: trigger_at.is_some(),
                    evidence_seen: evidence_at.is_some(),
                    marker_at_ms,
                    observe_ms: evidence_at
                        .map(|e| now.duration_since(e).as_millis())
                        .unwrap_or(0),
                    liveness_samples: samples,
                    liveness_max_ms: max_ms,
                    vm_exit,
                    serial: stable_serial,
                };
            }
            Ok(None) => {}
            Err(e) => {
                vm_exit = Some(format!("wait error: {e}"));
                let (samples, max_ms) = liveness_stats(&stable_serial);
                return Observation {
                    status: ObservationStatus::PrematureExit,
                    trigger_seen: trigger_at.is_some(),
                    evidence_seen: evidence_at.is_some(),
                    marker_at_ms,
                    observe_ms: 0,
                    liveness_samples: samples,
                    liveness_max_ms: max_ms,
                    vm_exit,
                    serial: stable_serial,
                };
            }
        }
        if let Some(ev_at) = evidence_at {
            if now.duration_since(ev_at) >= observe_window {
                let (samples, max_ms) = liveness_stats(&stable_serial);
                return Observation {
                    status: ObservationStatus::Success,
                    trigger_seen: true,
                    evidence_seen: true,
                    marker_at_ms,
                    observe_ms: now.duration_since(ev_at).as_millis(),
                    liveness_samples: samples,
                    liveness_max_ms: max_ms,
                    vm_exit,
                    serial: stable_serial,
                };
            }
        }
        if now.duration_since(started) >= boot_timeout {
            let (samples, max_ms) = liveness_stats(&stable_serial);
            let status = if trigger_at.is_none() {
                ObservationStatus::Timeout
            } else {
                ObservationStatus::MissingMarker
            };
            return Observation {
                status,
                trigger_seen: trigger_at.is_some(),
                evidence_seen: evidence_at.is_some(),
                marker_at_ms,
                observe_ms: evidence_at
                    .map(|e| now.duration_since(e).as_millis())
                    .unwrap_or(0),
                liveness_samples: samples,
                liveness_max_ms: max_ms,
                vm_exit,
                serial: stable_serial,
            };
        }
        thread::sleep(Duration::from_millis(150));
    }
}

fn liveness_stats(serial: &[u8]) -> (usize, u128) {
    let text = String::from_utf8_lossy(serial);
    let needle = "[neoinit] supervise child_alive=1 elapsed_ms=";
    let mut samples = 0usize;
    let mut max_ms = 0u128;
    for chunk in text.split(needle).skip(1) {
        let digits: String = chunk.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            samples += 1;
            if let Ok(v) = digits.parse::<u128>() {
                max_ms = max_ms.max(v);
            }
        }
    }
    (samples, max_ms)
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
