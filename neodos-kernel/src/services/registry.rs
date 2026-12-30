//! Service registry — extracted from mod.rs (free functions)
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::format;
use crate::object::{self, ObType, ObId};
use crate::object::namespace;
use crate::cm::{CM_MANAGER, hive};
use crate::log::LogSubsys;
use crate::services::manager::{ServiceManager, Service, ServiceConfig, ServiceState, ServiceStartType, ServiceRestartPolicy, SmError, SERVICE_MANAGER};

fn register_default_services() {
    let mut sm = SERVICE_MANAGER.lock();
    if !sm.services.is_empty() {
        return; // already have services
    }

    // NeoInit — PID 1 init process (System start type)
    let neoinit_cfg = ServiceConfig {
        start_type: ServiceStartType::System,
        restart_policy: ServiceRestartPolicy::Always,
        max_failures: 5,
    };
    let _ = sm.register("NeoInit", "NeoDOS Init Process",
        "C:\\NeoDOS\\System\\neoinit.nxe", neoinit_cfg, &[]);
}

/// Initialize the Service Manager. Called during Phase 3.882 (after Registry init).
/// Creates \Service\ namespace directory and loads configured services from Registry.
pub fn sm_init() {
    let _ = namespace::ob_create_directory("\\Service");

    // Load services from Registry
    let loaded = sm_reg_load_all();
    if loaded == 0 {
        // Tolerance: if registry is empty/missing, register built-in defaults
        kwarn!(LogSubsys::Services, "Registry has no services — registering built-in defaults");
        register_default_services();
    }
    kinfo!(LogSubsys::Services, "Service Manager initialized ({} services loaded)", loaded);

    // Build dependency order
    let mut sm = SERVICE_MANAGER.lock();
    match sm.resolve_dependency_graph() {
        Ok(()) => {
            let len = sm.dependency_order.len();
            kinfo!(LogSubsys::Services, "Dependency order resolved ({} services)", len);
        }
        Err(e) => {
            kerror!(LogSubsys::Services, "Dependency resolution failed: {:?}; auto-start blocked", e);
        }
    }
}

/// Load all services from Registry into the ServiceManager.
fn sm_reg_load_all() -> usize {
    let service_names: Vec<String> = {
        let cm = CM_MANAGER.lock();
        if cm.hives.is_empty() { return 0; }
        let hm = &cm.hives[0];
        let root = hm.hive.root_cell();
        let svc_key = match hm.hive.open_key_by_path(root, "CurrentControlSet\\Services") {
            Some(k) => k,
            None => return 0,
        };
        let mut names = Vec::new();
        let count = hm.hive.key_count(svc_key);
        for i in 0..count {
            if let Some(n) = hm.hive.enum_key(svc_key, i) {
                if !n.is_empty() {
                    names.push(n);
                }
            }
        }
        names
    };

    let mut count = 0;
    for name in &service_names {
        if let Some((display_name, binary_path, config, deps)) =
            ServiceManager::read_registry_config(name)
        {
            if !binary_path.is_empty() {
                let mut sm = SERVICE_MANAGER.lock();
                if sm.register(name, &display_name, &binary_path, config, &deps).is_ok() {
                    count += 1;
                }
            }
        }
    }
    count
}

/// Start all auto-start and system services in dependency order.
pub fn sm_start_auto_services() {
    let (order, resolved) = {
        let sm = SERVICE_MANAGER.lock();
        (sm.dependency_order.clone(), sm.dependency_resolved)
    };
    if !resolved {
        kerror!(LogSubsys::Services, "Dependency graph unresolved; refusing to start services");
        return;
    }

    if !order.is_empty() {
        kinfo!(LogSubsys::Services, "Starting auto/system services...");
        let mut started = 0;
        let mut failed = 0;

        for &idx in &order {
            let should_start = {
                let sm = SERVICE_MANAGER.lock();
                if idx >= sm.services.len() {
                    continue;
                }
                let svc = &sm.services[idx];
                svc.start_type == ServiceStartType::System || svc.start_type == ServiceStartType::Auto
            };
            if should_start {
                crate::serial_println!("[SM] start service idx={}", idx);
                // SERVICE_MANAGER is a non-IRQ-safe spin lock and `start_service`
                // holds it across process creation (ELF load, VFS, scheduler).
                // If the timer deschedules this thread here, the boot thread can
                // be left Ready while holding the lock and the next timer
                // selection (which prefers Ring-3 work) may never resume it.
                // Keep the CPU running this critical section (INV-3 / Rule 14).
                crate::scheduler::preempt_disable();
                let result = {
                    let mut sm = SERVICE_MANAGER.lock();
                    let r = sm.start_service(idx);
                    let name = sm.services[idx].name.clone();
                    if r.is_err() {
                        sm.services[idx].state = ServiceState::Failed;
                    }
                    (r, name)
                };
                crate::scheduler::preempt_enable();
                match result {
                    (Ok(()), name) => {
                        crate::serial_println!("[SM] started: {}", name);
                        kinfo!(LogSubsys::Services, "Started: {}", name);
                        started += 1;
                    }
                    (Err(e), name) => {
                        crate::serial_println!("[SM] FAILED to start {}: {:?}", name, e);
                        kerror!(LogSubsys::Services, "Failed to start {}: {:?}", name, e);
                        failed += 1;
                    }
                }
            }
        }
        crate::serial_println!("[SM] auto-start complete: {} started, {} failed", started, failed);
        kinfo!(LogSubsys::Services, "Auto-start complete: {} started, {} failed", started, failed);
    } else {
        kwarn!(LogSubsys::Services, "No services in dependency order (dependency resolution may have failed)");
    }
}

/// Mark the NeoInit service as Running with the given PID.
/// Called by the kernel after manually spawning NeoInit as PID 1,
/// before sm_start_auto_services() tries to start it again.
pub fn sm_mark_neoinit_running(pid: u32) {
    let mut sm = SERVICE_MANAGER.lock();
    if let Some(idx) = sm.find_by_name("NeoInit") {
        sm.services[idx].state = ServiceState::Running;
        sm.services[idx].pid = pid;
        kinfo!(LogSubsys::Services, "NeoInit already running (PID {}) via manual kernel spawn", pid);
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════

