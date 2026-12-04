//! Keyboard layout module (issue #324).

use alloc::{boxed::Box, vec, vec::Vec};

use crate::i18n_keys as k;
use crate::model::{Intent, MenuItem, Text, View};
use crate::module::{CfgModule, ModuleId, ModuleSession, Transition};
use crate::platform::CfgPlatform;

/// Layouts offered by the current keymap.
const LAYOUTS: [&str; 2] = ["en-US", "es-ES"];

/// Keyboard layout selection.
pub struct KeyboardModule;

impl CfgModule for KeyboardModule {
    fn id(&self) -> ModuleId {
        ModuleId::Keyboard
    }

    fn title_key(&self) -> u32 {
        k::MODULE_KEYBOARD_NAME
    }

    fn description_key(&self) -> u32 {
        k::MODULE_KEYBOARD_DESC
    }

    fn create(&self) -> Box<dyn ModuleSession> {
        Box::new(KeyboardSession {
            selected: None,
            notice: None,
        })
    }
}

struct KeyboardSession {
    selected: Option<usize>,
    notice: Option<u32>,
}

impl KeyboardSession {
    fn current(&self, env: &dyn CfgPlatform) -> usize {
        if let Some(index) = self.selected {
            return index;
        }
        let Ok(layout) = env.keyboard_layout() else {
            return 0;
        };
        LAYOUTS.iter().position(|l| *l == layout).unwrap_or(0)
    }
}

impl ModuleSession for KeyboardSession {
    fn view(&self, env: &dyn CfgPlatform) -> View {
        if let Some(key) = self.notice {
            return View::Message {
                title: Text::Key(k::MODULE_KEYBOARD_NAME),
                body: vec![Text::Key(key), Text::Key(k::PRESS_KEY)],
            };
        }
        if env.keyboard_layout().is_err() {
            return View::Message {
                title: Text::Key(k::MODULE_KEYBOARD_NAME),
                body: vec![
                    Text::Key(k::KEYBOARD_NOT_AVAILABLE),
                    Text::Key(k::PRESS_KEY),
                ],
            };
        }
        let selected = self.current(env).min(LAYOUTS.len() - 1);
        View::Menu {
            title: Text::Key(k::MODULE_KEYBOARD_NAME),
            items: LAYOUTS
                .iter()
                .map(|l| MenuItem::new(Text::Owned(alloc::string::String::from(*l))))
                .collect::<Vec<_>>(),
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
                self.selected = Some(self.current(env).saturating_add(1));
                Transition::Stay
            }
            Intent::Select(index) => {
                self.notice = None;
                self.selected = Some(index.min(LAYOUTS.len() - 1));
                let index = self.selected.unwrap();
                self.notice = match env.set_keyboard_layout(LAYOUTS[index]) {
                    Ok(()) => None,
                    Err(_) => Some(k::KEYBOARD_CHANGE_FAILED),
                };
                Transition::Stay
            }
            Intent::Activate => {
                if self.notice.is_some() {
                    self.notice = None;
                    return Transition::Stay;
                }
                let index = self.current(env).min(LAYOUTS.len() - 1);
                self.notice = match env.set_keyboard_layout(LAYOUTS[index]) {
                    Ok(()) => None,
                    Err(_) => Some(k::KEYBOARD_CHANGE_FAILED),
                };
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
    use crate::mocks::MockPlatform;

    #[test]
    fn selects_and_applies_spanish() {
        let env = MockPlatform::default();
        let mut session = KeyboardModule.create();
        assert_eq!(session.update(&env, Intent::Down), Transition::Stay);
        assert_eq!(session.update(&env, Intent::Activate), Transition::Stay);
        assert_eq!(*env.keyboard.borrow(), "es-ES");
        match session.view(&env) {
            View::Menu { selected, .. } => assert_eq!(selected, 1),
            _ => panic!("expected keyboard menu"),
        }
    }

    #[test]
    fn current_layout_is_preselected() {
        let env = MockPlatform::default();
        *env.keyboard.borrow_mut() = "es-ES".to_owned();
        let session = KeyboardModule.create();
        match session.view(&env) {
            View::Menu { selected, .. } => assert_eq!(selected, 1),
            _ => panic!("expected keyboard menu"),
        }
    }
}
