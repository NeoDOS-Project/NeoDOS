//! Locale module (system + per-user, design §9.2).
//!
//! Lists the locales known to the i18n runtime, shows the effective origin and
//! applies the selected locale in the chosen scope through [`LocaleOps`].
//! `s`/`u` switch scope, `c` clears the user preference.

use alloc::{boxed::Box, vec, vec::Vec};

use crate::i18n_keys as k;
use crate::model::{Intent, MenuItem, Text, View};
use crate::module::{CfgModule, ModuleId, ModuleSession, Transition};
use crate::platform::{CfgPlatform, LocaleScope};

/// Locale settings.
pub struct LocaleModule;

impl CfgModule for LocaleModule {
    fn id(&self) -> ModuleId {
        ModuleId::Locale
    }

    fn title_key(&self) -> u32 {
        k::MODULE_LOCALE_NAME
    }

    fn description_key(&self) -> u32 {
        k::MODULE_LOCALE_DESC
    }

    fn create(&self) -> Box<dyn ModuleSession> {
        Box::new(LocaleSession {
            selected: None,
            scope: LocaleScope::System,
            notice: None,
        })
    }
}

struct LocaleSession {
    selected: Option<usize>,
    scope: LocaleScope,
    notice: Option<u32>,
}

fn not_available() -> View {
    View::Message {
        title: Text::Key(k::MODULE_LOCALE_NAME),
        body: alloc::vec![Text::Key(k::LOCALE_NOT_AVAILABLE), Text::Key(k::PRESS_KEY)],
    }
}

fn footer(scope: LocaleScope) -> Option<Text> {
    Some(Text::Key(match scope {
        LocaleScope::System => k::LOCALE_FOOTER_SYSTEM,
        LocaleScope::User => k::LOCALE_FOOTER_USER,
    }))
}

impl LocaleSession {
    fn current(&self, env: &dyn CfgPlatform) -> usize {
        if let Some(index) = self.selected {
            return index;
        }
        let Some(ops) = env.locale() else {
            return 0;
        };
        let Ok(locales) = ops.available_locales() else {
            return 0;
        };
        let active = ops.active_locale_for(self.scope).unwrap_or_default();
        locales.iter().position(|tag| tag == &active).unwrap_or(0)
    }

    fn toggle_scope(&mut self) {
        self.scope = match self.scope {
            LocaleScope::System => LocaleScope::User,
            LocaleScope::User => LocaleScope::System,
        };
        self.selected = None;
        self.notice = None;
    }

    fn clear_user(&mut self, env: &dyn CfgPlatform) {
        self.selected = None;
        self.notice = Some(match env.locale() {
            Some(ops) if ops.clear_user_locale().is_ok() => k::LOCALE_CLEARED,
            _ => k::LOCALE_CLEAR_FAILED,
        });
    }
}

impl ModuleSession for LocaleSession {
    fn view(&self, env: &dyn CfgPlatform) -> View {
        let Some(ops) = env.locale() else {
            return not_available();
        };
        if let Some(key) = self.notice {
            return View::Message {
                title: Text::Key(k::MODULE_LOCALE_NAME),
                body: vec![Text::Key(key), Text::Key(k::PRESS_KEY)],
            };
        }
        let locales = match ops.available_locales() {
            Ok(list) if !list.is_empty() => list,
            _ => return not_available(),
        };
        let active = ops.active_locale_for(self.scope).unwrap_or_default();
        let active_idx = locales.iter().position(|tag| tag == &active).unwrap_or(0);
        let selected = self.selected.unwrap_or(active_idx).min(locales.len() - 1);
        View::Menu {
            title: Text::Key(k::MODULE_LOCALE_NAME),
            items: locales
                .into_iter()
                .map(|tag| MenuItem::new(Text::Owned(tag)))
                .collect::<Vec<_>>(),
            selected,
            footer: footer(self.scope),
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
            Intent::Next | Intent::Prev => {
                self.toggle_scope();
                Transition::Stay
            }
            Intent::Char('s') | Intent::Char('S') => {
                self.scope = LocaleScope::System;
                self.selected = None;
                self.notice = None;
                Transition::Stay
            }
            Intent::Char('u') | Intent::Char('U') => {
                self.scope = LocaleScope::User;
                self.selected = None;
                self.notice = None;
                Transition::Stay
            }
            Intent::Char('c') | Intent::Char('C') => {
                self.clear_user(env);
                Transition::Stay
            }
            Intent::Select(index) => {
                self.notice = None;
                self.selected = Some(index);
                let tag = env.locale().and_then(|ops| {
                    ops.available_locales()
                        .ok()
                        .and_then(|list| list.get(index).cloned())
                });
                if let (Some(ops), Some(tag)) = (env.locale(), tag) {
                    self.notice = match ops.set_locale_for(self.scope, &tag) {
                        Ok(()) => None,
                        Err(_) => Some(k::LOCALE_SET_FAILED),
                    };
                }
                Transition::Stay
            }
            Intent::Activate => {
                if self.notice.is_some() {
                    self.notice = None;
                    return Transition::Stay;
                }
                if let Some(ops) = env.locale() {
                    if let Ok(locales) = ops.available_locales() {
                        if let Some(tag) =
                            locales.get(self.current(env).min(locales.len().saturating_sub(1)))
                        {
                            self.notice = match ops.set_locale_for(self.scope, tag) {
                                Ok(()) => None,
                                Err(_) => Some(k::LOCALE_SET_FAILED),
                            };
                        }
                    }
                }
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
    use crate::mocks::{MockLocale, MockPlatform};
    use crate::platform::LocaleOps;

    #[test]
    fn lists_and_applies_the_selected_locale() {
        let mut platform = MockPlatform::default();
        platform.locale = Some(MockLocale::new("en-US", &["en-US", "es-ES"]));
        let module = LocaleModule;
        let mut session = module.create();

        match session.view(&platform) {
            View::Menu {
                items, selected, ..
            } => {
                assert_eq!(items.len(), 2);
                assert_eq!(selected, 0);
            }
            _ => panic!("expected locale menu"),
        }
        assert_eq!(session.update(&platform, Intent::Down), Transition::Stay);
        assert_eq!(
            session.update(&platform, Intent::Activate),
            Transition::Stay
        );
        let locale = platform.locale.as_ref().unwrap();
        assert_eq!(locale.writes.borrow().as_slice(), ["es-ES"]);
        assert_eq!(locale.active_locale().unwrap(), "es-ES");
    }

    #[test]
    fn user_scope_and_clear_are_explicit() {
        let mut platform = MockPlatform::default();
        platform.locale = Some(MockLocale::new("en-US", &["en-US", "es-ES"]));
        let session = LocaleModule.create();
        assert!(matches!(session.view(&platform), View::Menu { .. }));
        let mut session = session;
        assert_eq!(session.update(&platform, Intent::Char('u')), Transition::Stay);
        assert_eq!(session.update(&platform, Intent::Activate), Transition::Stay);
        let locale = platform.locale.as_ref().unwrap();
        assert_eq!(locale.user_writes.borrow().as_slice(), ["en-US"]);
        assert_eq!(session.update(&platform, Intent::Char('c')), Transition::Stay);
        assert!(matches!(session.view(&platform), View::Message { .. }));
    }

    #[test]
    fn degrades_to_not_available_without_locale_ops() {
        let platform = MockPlatform::default();
        let session = LocaleModule.create();
        assert!(matches!(session.view(&platform), View::Message { .. }));
    }
}
