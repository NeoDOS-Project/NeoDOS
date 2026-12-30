//! Regression tests for service dependency cycles and start errors (#1005).

use super::manager::{ServiceConfig, ServiceManager, ServiceRestartPolicy, ServiceStartType, SmError};
use crate::{test_case, test_eq, test_true};

fn demand_cfg() -> ServiceConfig {
    ServiceConfig {
        start_type: ServiceStartType::Demand,
        restart_policy: ServiceRestartPolicy::Never,
        max_failures: 3,
    }
}

pub fn register_dependency_tests() {
    test_case!("sm_start_self_cycle_rejected_without_recursion", {
        let mut sm = ServiceManager::new();
        let cfg = demand_cfg();
        let idx = sm
            .register("SelfCycle", "", "C:\\nonexistent.nxe", cfg, &["SelfCycle".into()])
            .unwrap();
        let err = sm.start_service(idx).unwrap_err();
        test_eq!(err, SmError::CycleDetected);
        // Must stay Stopped and not partially transition/spawn.
        test_eq!(sm.services[idx].state as u8, 0);
        test_eq!(sm.services[idx].pid, 0);
    });

    test_case!("sm_start_ab_cycle_rejected_without_recursion", {
        let mut sm = ServiceManager::new();
        let cfg = demand_cfg();
        let a = sm
            .register("CycleA", "", "C:\\a.nxe", cfg.clone(), &["CycleB".into()])
            .unwrap();
        let b = sm
            .register("CycleB", "", "C:\\b.nxe", cfg, &["CycleA".into()])
            .unwrap();
        test_eq!(sm.start_service(a).unwrap_err(), SmError::CycleDetected);
        test_eq!(sm.services[a].state as u8, 0);
        test_eq!(sm.services[b].state as u8, 0);
        // Starting from the other side must also be rejected.
        test_eq!(sm.start_service(b).unwrap_err(), SmError::CycleDetected);
    });

    test_case!("sm_start_missing_dependency_error", {
        let mut sm = ServiceManager::new();
        let cfg = demand_cfg();
        let idx = sm
            .register("NeedsGhost", "", "C:\\n.nxe", cfg, &["Ghost".into()])
            .unwrap();
        test_eq!(sm.start_service(idx).unwrap_err(), SmError::DependencyFailed);
        test_eq!(sm.services[idx].state as u8, 0);
        // Out-of-range index is a clean NotFound error.
        test_eq!(sm.start_service(99).unwrap_err(), SmError::NotFound);
    });

    test_case!("sm_start_disabled_and_spawn_error", {
        let mut sm = ServiceManager::new();
        let disabled = ServiceConfig {
            start_type: ServiceStartType::Disabled,
            restart_policy: ServiceRestartPolicy::Never,
            max_failures: 3,
        };
        let d = sm
            .register("DisabledDep", "", "C:\\d.nxe", disabled, &[])
            .unwrap();
        test_eq!(sm.start_service(d).unwrap_err(), SmError::Disabled);

        let idx = sm
            .register("NoBinary", "", "C:\\missing.nxe", demand_cfg(), &[])
            .unwrap();
        test_true!(sm.start_service(idx).is_err());
    });

    test_case!("sm_unresolved_graph_blocks_start", {
        let mut sm = ServiceManager::new();
        let cfg = demand_cfg();
        let _a = sm
            .register("GraphA", "", "C:\\a.nxe", cfg.clone(), &["GraphB".into()])
            .unwrap();
        let _b = sm
            .register("GraphB", "", "C:\\b.nxe", cfg, &["GraphA".into()])
            .unwrap();
        test_true!(!sm.dependency_resolved);
        test_eq!(sm.resolve_dependency_graph(), Err(SmError::CycleDetected));
        test_true!(!sm.dependency_resolved);
        test_true!(sm.dependency_order.is_empty());

        // A valid graph resolves and marks itself ready.
        let mut ok = ServiceManager::new();
        let cfg2 = demand_cfg();
        ok.register("GraphA", "", "C:\\a.nxe", cfg2.clone(), &[]).unwrap();
        ok.register("GraphB", "", "C:\\b.nxe", cfg2, &["GraphA".into()]).unwrap();
        test_true!(ok.resolve_dependency_graph().is_ok());
        test_true!(ok.dependency_resolved);
        test_eq!(ok.dependency_order.len(), 2);
    });
}
