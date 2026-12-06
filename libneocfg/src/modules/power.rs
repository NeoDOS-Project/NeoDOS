//! Power management module.
//!
//! The ready path is implemented over [`PowerOps`]: the active plan is marked
//! in the plan menu (one of the three built-in plans), a selected plan is
//! applied, and shutdown/reboot are available. Without a Power Manager the
//! module degrades to the `not available` message.

use alloc::{boxed::Box, vec, vec::Vec};

use crate::i18n_keys as k;
use crate::model::{Intent, MenuItem, Text, View};
use crate::module::{CfgModule, ModuleId, ModuleSession, Transition};
use crate::platform::{CfgError, CfgPlatform, PowerPlan};

/// Power plans / actions.
pub struct PowerModule;

impl CfgModule for PowerModule {
    fn id(&self) -> ModuleId {
        ModuleId::Power
    }

    fn title_key(&self) -> u32 {
        k::MODULE_POWER_NAME
    }

    fn description_key(&self) -> u32 {
        k::MODULE_POWER_DESC
    }

    fn create(&self) -> Box<dyn ModuleSession> {
        Box::new(PowerSession {
            selected: None,
            notice: None,
        })
    }
}

const PLANS: [PowerPlan; 3] = [
    PowerPlan::Balanced,
    PowerPlan::Performance,
    PowerPlan::PowerSaver,
];

const PLAN_LABELS: [u32; 3] = [
    k::POWER_PLAN_BALANCED,
    k::POWER_PLAN_PERFORMANCE,
    k::POWER_PLAN_POWERSAVER,
];

const PLAN_ACTIVE_LABELS: [u32; 3] = [
    k::POWER_PLAN_BALANCED_ACTIVE,
    k::POWER_PLAN_PERFORMANCE_ACTIVE,
    k::POWER_PLAN_POWERSAVER_ACTIVE,
];

const SHUTDOWN_INDEX: usize = 3;
const REBOOT_INDEX: usize = 4;

fn plan_index(plan: PowerPlan) -> usize {
    PLANS.iter().position(|p| *p == plan).unwrap_or(0)
}

fn message(key: u32) -> View {
    View::Message {
        title: Text::Key(k::MODULE_POWER_NAME),
        body: vec![Text::Key(key), Text::Key(k::PRESS_KEY)],
    }
}

/// Message for a failed operation: a missing subsystem is reported as such,
/// everything else uses the operation-specific fallback.
fn failure_key(err: &CfgError, fallback: u32) -> u32 {
    match err {
        CfgError::ModuleUnavailable => k::POWER_NOT_AVAILABLE,
        _ => fallback,
    }
}

struct PowerSession {
    selected: Option<usize>,
    notice: Option<u32>,
}

impl PowerSession {
    fn current(&self, env: &dyn CfgPlatform) -> usize {
        if let Some(index) = self.selected {
            return index;
        }
        env.power()
            .and_then(|p| p.active_plan().ok())
            .map(plan_index)
            .unwrap_or(0)
    }

    fn action(&mut self, result: Result<(), CfgError>) -> Transition {
        match result {
            // On success the kernel does not return; a returned `Ok` means the
            // panel can exit normally.
            Ok(()) => Transition::Exit,
            Err(err) => {
                self.notice = Some(failure_key(&err, k::POWER_ACTION_FAILED));
                Transition::Stay
            }
        }
    }

    fn apply(&mut self, env: &dyn CfgPlatform, index: usize) -> Transition {
        let Some(power) = env.power() else {
            return Transition::Back;
        };
        match index {
            0..=2 => {
                self.notice = match power.set_active_plan(PLANS[index]) {
                    Ok(()) => None,
                    Err(err) => Some(failure_key(&err, k::POWER_PLAN_FAILED)),
                };
                Transition::Stay
            }
            SHUTDOWN_INDEX => {
                let result = power.shutdown();
                self.action(result)
            }
            REBOOT_INDEX => {
                let result = power.reboot();
                self.action(result)
            }
            _ => Transition::Stay,
        }
    }
}

impl ModuleSession for PowerSession {
    fn view(&self, env: &dyn CfgPlatform) -> View {
        let Some(power) = env.power() else {
            return message(k::POWER_NOT_AVAILABLE);
        };
        if let Some(key) = self.notice {
            return message(key);
        }
        let active = match power.active_plan() {
            Ok(plan) => plan_index(plan),
            Err(err) => return message(failure_key(&err, k::POWER_ACTION_FAILED)),
        };
        let selected = self.selected.unwrap_or(active).min(REBOOT_INDEX);
        let mut items: Vec<MenuItem> = PLANS
            .iter()
            .enumerate()
            .map(|(index, _)| {
                let label = if index == active {
                    PLAN_ACTIVE_LABELS[index]
                } else {
                    PLAN_LABELS[index]
                };
                MenuItem::new(Text::Key(label))
            })
            .collect();
        items.push(MenuItem::new(Text::Key(k::POWER_SHUTDOWN)));
        items.push(MenuItem::new(Text::Key(k::POWER_REBOOT)));
        View::Menu {
            title: Text::Key(k::MODULE_POWER_NAME),
            items,
            selected,
            footer: Some(Text::Key(k::PRESS_KEY)),
        }
    }

    fn update(&mut self, env: &dyn CfgPlatform, intent: Intent) -> Transition {
        match intent {
            Intent::Up => {
                self.notice = None;
                self.selected = Some(self.current(env).saturating_sub(1));
                Transition::Stay
            }
            Intent::Down => {
                self.notice = None;
                self.selected = Some(self.current(env).saturating_add(1).min(REBOOT_INDEX));
                Transition::Stay
            }
            Intent::Select(index) => {
                self.notice = None;
                self.selected = Some(index.min(REBOOT_INDEX));
                self.apply(env, self.selected.unwrap())
            }
            Intent::Activate => {
                if self.notice.is_some() {
                    self.notice = None;
                    return Transition::Stay;
                }
                let index = self.selected.unwrap_or_else(|| self.current(env));
                self.apply(env, index)
            }
            Intent::Back => {
                if self.notice.is_some() {
                    self.notice = None;
                    Transition::Stay
                } else {
                    Transition::Back
                }
            }
            _ => Transition::Stay,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mocks::{MockPlatform, MockPower};
    use crate::platform::PowerOps;

    fn menu(env: &MockPlatform) -> (usize, Vec<u32>) {
        let session = PowerModule.create();
        match session.view(env) {
            View::Menu {
                items, selected, ..
            } => {
                let labels = items
                    .iter()
                    .map(|item| match item.label {
                        Text::Key(key) => key,
                        Text::Owned(_) => panic!("power labels are i18n keys"),
                    })
                    .collect();
                (selected, labels)
            }
            other => panic!("expected Power menu, got {other:?}"),
        }
    }

    #[test]
    fn plan_indexes_round_trip() {
        for (index, plan) in PLANS.iter().enumerate() {
            assert_eq!(plan.index() as usize, index);
            assert_eq!(PowerPlan::from_index(index as u32), *plan);
            assert_eq!(plan_index(*plan), index);
        }
        // Unknown indexes degrade to Balanced instead of panicking.
        assert_eq!(PowerPlan::from_index(99), PowerPlan::Balanced);
    }

    #[test]
    fn missing_manager_shows_not_available() {
        let env = MockPlatform::default();
        let session = PowerModule.create();
        assert!(matches!(session.view(&env), View::Message { .. }));
    }

    #[test]
    fn unavailable_manager_error_shows_not_available() {
        let mut env = MockPlatform::default();
        env.power = Some(
            MockPower::new(PowerPlan::Balanced).with_active_error(CfgError::ModuleUnavailable),
        );
        let session = PowerModule.create();
        match session.view(&env) {
            View::Message { body, .. } => {
                assert!(body.contains(&Text::Key(k::POWER_NOT_AVAILABLE)));
            }
            other => panic!("expected not-available message, got {other:?}"),
        }
    }

    #[test]
    fn active_plan_is_marked_and_preselected() {
        for (index, plan) in PLANS.iter().enumerate() {
            let env = MockPlatform::with_power(*plan);
            let (selected, labels) = menu(&env);
            assert_eq!(selected, index, "active plan must be preselected");
            assert_eq!(labels[index], PLAN_ACTIVE_LABELS[index]);
            for (other, label) in labels.iter().take(3).enumerate() {
                if other != index {
                    assert_eq!(*label, PLAN_LABELS[other]);
                }
            }
            assert_eq!(labels.len(), 5);
        }
    }

    #[test]
    fn selecting_each_plan_applies_it() {
        for (index, plan) in PLANS.iter().enumerate() {
            let env = MockPlatform::with_power(PowerPlan::Balanced);
            let mut session = PowerModule.create();
            assert_eq!(
                session.update(&env, Intent::Select(index)),
                Transition::Stay
            );
            assert_eq!(
                env.power.as_ref().unwrap().active_plan().unwrap(),
                *plan,
                "selecting entry {index} must apply {plan:?}"
            );
            let (selected, labels) = menu(&env);
            assert_eq!(selected, index);
            assert_eq!(labels[index], PLAN_ACTIVE_LABELS[index]);
        }
    }

    #[test]
    fn failed_plan_change_shows_a_notice() {
        let mut env = MockPlatform::default();
        env.power =
            Some(MockPower::new(PowerPlan::Balanced).with_set_error(CfgError::PermissionDenied));
        let mut session = PowerModule.create();
        assert_eq!(session.update(&env, Intent::Select(1)), Transition::Stay);
        match session.view(&env) {
            View::Message { body, .. } => {
                assert!(body.contains(&Text::Key(k::POWER_PLAN_FAILED)));
            }
            other => panic!("expected failure message, got {other:?}"),
        }
        // The next key returns to the menu instead of leaving the module.
        assert_eq!(session.update(&env, Intent::Activate), Transition::Stay);
        assert!(matches!(session.view(&env), View::Menu { .. }));
    }

    #[test]
    fn shutdown_and_reboot_are_dispatched() {
        let env = MockPlatform::with_power(PowerPlan::Balanced);
        let mut session = PowerModule.create();
        assert_eq!(session.update(&env, Intent::Select(3)), Transition::Exit);
        assert!(env.power.as_ref().unwrap().shutdown_called.get());
        assert!(!env.power.as_ref().unwrap().reboot_called.get());

        let mut session = PowerModule.create();
        assert_eq!(session.update(&env, Intent::Select(4)), Transition::Exit);
        assert!(env.power.as_ref().unwrap().reboot_called.get());
    }

    #[test]
    fn failed_shutdown_stays_in_the_module() {
        let mut env = MockPlatform::default();
        env.power = Some(
            MockPower::new(PowerPlan::Balanced).with_shutdown_error(CfgError::ModuleUnavailable),
        );
        let mut session = PowerModule.create();
        assert_eq!(session.update(&env, Intent::Select(3)), Transition::Stay);
        match session.view(&env) {
            View::Message { body, .. } => {
                assert!(body.contains(&Text::Key(k::POWER_NOT_AVAILABLE)));
            }
            other => panic!("expected not-available message, got {other:?}"),
        }
    }
}
