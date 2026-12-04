//! Power management module.
//!
//! The ready path is implemented over [`PowerOps`]: plan selection (the
//! kernel/set-plan class is still pending), shutdown and reboot. Without a
//! Power Manager the module degrades to the `not available` message.

use alloc::{boxed::Box, vec, vec::Vec};

use crate::i18n_keys as k;
use crate::model::{Intent, MenuItem, Text, View};
use crate::module::{CfgModule, ModuleId, ModuleSession, Transition};
use crate::platform::{CfgPlatform, PowerPlan};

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
            .map(|p| PLANS.iter().position(|x| *x == p).unwrap_or(0))
            .unwrap_or(0)
    }

    fn apply(&mut self, env: &dyn CfgPlatform, index: usize) -> Transition {
        let Some(power) = env.power() else {
            return Transition::Back;
        };
        match index {
            0..=2 => {
                self.notice = match power.set_active_plan(PLANS[index]) {
                    Ok(()) => None,
                    Err(_) => Some(k::POWER_PLAN_FAILED),
                };
            }
            3 => {
                let _ = power.shutdown();
                return Transition::Exit;
            }
            4 => {
                let _ = power.reboot();
                return Transition::Exit;
            }
            _ => {}
        }
        Transition::Stay
    }
}

impl ModuleSession for PowerSession {
    fn view(&self, env: &dyn CfgPlatform) -> View {
        let Some(power) = env.power() else {
            return View::Message {
                title: Text::Key(k::MODULE_POWER_NAME),
                body: vec![Text::Key(k::POWER_NOT_AVAILABLE), Text::Key(k::PRESS_KEY)],
            };
        };
        if let Some(key) = self.notice {
            return View::Message {
                title: Text::Key(k::MODULE_POWER_NAME),
                body: vec![Text::Key(key), Text::Key(k::PRESS_KEY)],
            };
        }
        let current = power
            .active_plan()
            .map(|p| PLANS.iter().position(|x| *x == p).unwrap_or(0))
            .unwrap_or(0);
        let selected = self.selected.unwrap_or(current).min(4);
        let items = vec![
            MenuItem::new(Text::Key(k::POWER_PLAN_BALANCED)),
            MenuItem::new(Text::Key(k::POWER_PLAN_PERFORMANCE)),
            MenuItem::new(Text::Key(k::POWER_PLAN_POWERSAVER)),
            MenuItem::new(Text::Key(k::POWER_SHUTDOWN)),
            MenuItem::new(Text::Key(k::POWER_REBOOT)),
        ];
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
                self.selected = Some(self.current(env).saturating_add(1).min(4));
                Transition::Stay
            }
            Intent::Select(index) => {
                self.notice = None;
                self.selected = Some(index.min(4));
                let index = self.selected.unwrap();
                self.apply(env, index)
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

    #[test]
    fn missing_manager_shows_not_available() {
        let env = MockPlatform::default();
        let session = PowerModule.create();
        assert!(matches!(session.view(&env), View::Message { .. }));
    }

    #[test]
    fn selects_a_plan_and_exposes_actions() {
        let mut env = MockPlatform::default();
        env.power = Some(MockPower::new(PowerPlan::Balanced));
        let mut session = PowerModule.create();
        match session.view(&env) {
            View::Menu { items, selected, .. } => {
                assert_eq!(selected, 0);
                assert_eq!(items.len(), 5);
            }
            _ => panic!("expected power menu"),
        }
        assert_eq!(session.update(&env, Intent::Down), Transition::Stay);
        assert_eq!(session.update(&env, Intent::Activate), Transition::Stay);
        assert_eq!(env.power.as_ref().unwrap().active_plan().unwrap(), PowerPlan::Performance);
    }
}
