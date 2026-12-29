//! Time zone module: list available IANA zones and apply the selected one.

use alloc::{boxed::Box, string::String, vec, vec::Vec};

use crate::i18n_keys as k;
use crate::model::{Intent, MenuItem, Text, View};
use crate::module::{CfgModule, ModuleId, ModuleSession, Transition};
use crate::platform::CfgPlatform;

/// System timezone configuration.
pub struct TimeZoneModule;

impl CfgModule for TimeZoneModule {
    fn id(&self) -> ModuleId {
        ModuleId::TimeZone
    }

    fn title_key(&self) -> u32 {
        k::MODULE_TIMEZONE_NAME
    }

    fn description_key(&self) -> u32 {
        k::MODULE_TIMEZONE_DESC
    }

    fn create(&self) -> Box<dyn ModuleSession> {
        Box::new(TimeZoneSession {
            selected: None,
            notice: None,
        })
    }
}

struct TimeZoneSession {
    selected: Option<usize>,
    notice: Option<u32>,
}

fn not_available() -> View {
    View::Message {
        title: Text::Key(k::MODULE_TIMEZONE_NAME),
        body: vec![
            Text::Key(k::TIMEZONE_NOT_AVAILABLE),
            Text::Key(k::PRESS_KEY),
        ],
    }
}

impl TimeZoneSession {
    fn zones(env: &dyn CfgPlatform) -> Result<Vec<String>, ()> {
        let ops = env.timezone().ok_or(())?;
        let list = ops.available().map_err(|_| ())?;
        if list.is_empty() {
            return Err(());
        }
        Ok(list)
    }

    fn current_idx(&self, env: &dyn CfgPlatform) -> usize {
        if let Some(index) = self.selected {
            return index;
        }
        let Some(ops) = env.timezone() else {
            return 0;
        };
        let Ok(list) = Self::zones(env) else {
            return 0;
        };
        let status = ops.current().ok();
        let active = status.map(|s| s.name).unwrap_or_default();
        list.iter()
            .position(|z| z == &active || (active.is_empty() && z == "UTC"))
            .unwrap_or(0)
    }

    fn apply(&mut self, env: &dyn CfgPlatform, zone: &str) {
        self.notice = Some(match env.timezone().map(|ops| ops.set_zone(zone)) {
            Some(Ok(())) => {
                self.selected = None;
                return;
            }
            _ => k::TIMEZONE_SET_FAILED,
        });
    }
}

impl ModuleSession for TimeZoneSession {
    fn view(&self, env: &dyn CfgPlatform) -> View {
        let Some(ops) = env.timezone() else {
            return not_available();
        };
        if let Some(key) = self.notice {
            return View::Message {
                title: Text::Key(k::MODULE_TIMEZONE_NAME),
                body: vec![Text::Key(key), Text::Key(k::PRESS_KEY)],
            };
        }
        let Ok(zones) = Self::zones(env) else {
            return not_available();
        };
        let active = ops.current().map(|s| s.name).unwrap_or_default();
        let active_idx = zones
            .iter()
            .position(|z| z == &active || (active.is_empty() && z == "UTC"))
            .unwrap_or(0);
        let selected = self.selected.unwrap_or(active_idx).min(zones.len() - 1);
        View::Menu {
            title: Text::Key(k::MODULE_TIMEZONE_NAME),
            items: zones.into_iter().map(|z| MenuItem::new(Text::Owned(z))).collect(),
            selected,
            footer: Some(Text::Key(k::TIMEZONE_FOOTER)),
        }
    }

    fn update(&mut self, env: &dyn CfgPlatform, intent: Intent) -> Transition {
        let Ok(zones) = Self::zones(env) else {
            return match intent {
                Intent::Tick => Transition::Stay,
                _ => Transition::Back,
            };
        };
        let len = zones.len();
        let cur = self.current_idx(env).min(len - 1);
        match intent {
            Intent::Up => {
                self.notice = None;
                self.selected = Some(cur.saturating_sub(1));
                Transition::Stay
            }
            Intent::Down => {
                self.notice = None;
                self.selected = Some((cur + 1).min(len - 1));
                Transition::Stay
            }
            Intent::Select(index) => {
                self.notice = None;
                if index < len {
                    self.selected = Some(index);
                    self.apply(env, &zones[index]);
                }
                Transition::Stay
            }
            Intent::Activate => {
                if self.notice.is_some() {
                    self.notice = None;
                    return Transition::Stay;
                }
                let zone = zones.get(cur).cloned().unwrap_or_default();
                self.apply(env, &zone);
                Transition::Stay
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
    use crate::mocks::{MockPlatform, MockTimeZone};

    #[test]
    fn lists_zones_and_applies_selection() {
        let mut platform = MockPlatform::default();
        platform.timezone = Some(MockTimeZone::new("UTC", &["UTC", "Europe/Madrid"]));
        let mut session = TimeZoneModule.create();
        assert!(matches!(session.view(&platform), View::Menu { .. }));
        assert_eq!(session.update(&platform, Intent::Down), Transition::Stay);
        assert_eq!(session.update(&platform, Intent::Activate), Transition::Stay);
        let tz = platform.timezone.as_ref().unwrap();
        assert_eq!(tz.active.borrow().as_str(), "Europe/Madrid");
        assert_eq!(tz.writes.borrow().as_slice(), ["Europe/Madrid"]);
        assert!(matches!(session.view(&platform), View::Menu { .. }));
    }

    #[test]
    fn missing_ops_reports_unavailable() {
        let platform = MockPlatform::default();
        let session = TimeZoneModule.create();
        assert!(matches!(session.view(&platform), View::Message { .. }));
    }
}
