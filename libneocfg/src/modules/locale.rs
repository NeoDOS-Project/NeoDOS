//! System language module.
//!
//! Lists the locales known to the i18n runtime and applies the selected one
//! through [`LocaleOps`](crate::LocaleOps). User-scoped preferences depend on
//! the per-user registry hive (#92) and are not offered yet.

use alloc::{boxed::Box, vec::Vec};

use crate::i18n_keys as k;
use crate::model::{Intent, MenuItem, Text, View};
use crate::module::{CfgModule, ModuleId, ModuleSession, Transition};
use crate::platform::CfgPlatform;

/// System language.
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
        Box::new(LocaleSession { selected: None })
    }
}

struct LocaleSession {
    selected: Option<usize>,
}

fn not_available() -> View {
    View::Message {
        title: Text::Key(k::MODULE_LOCALE_NAME),
        body: alloc::vec![Text::Key(k::LOCALE_NOT_AVAILABLE), Text::Key(k::PRESS_KEY)],
    }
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
        let active = ops.active_locale().unwrap_or_default();
        locales.iter().position(|tag| tag == &active).unwrap_or(0)
    }
}

impl ModuleSession for LocaleSession {
    fn view(&self, env: &dyn CfgPlatform) -> View {
        let Some(ops) = env.locale() else {
            return not_available();
        };
        let locales = match ops.available_locales() {
            Ok(list) if !list.is_empty() => list,
            _ => return not_available(),
        };
        let active = ops.active_locale().unwrap_or_default();
        let active_idx = locales.iter().position(|tag| tag == &active).unwrap_or(0);
        let selected = self.selected.unwrap_or(active_idx).min(locales.len() - 1);
        View::Menu {
            title: Text::Key(k::MODULE_LOCALE_NAME),
            items: locales
                .into_iter()
                .map(|tag| MenuItem::new(Text::Owned(tag)))
                .collect::<Vec<_>>(),
            selected,
            footer: Some(Text::Key(k::PRESS_KEY)),
        }
    }

    fn update(&mut self, env: &dyn CfgPlatform, intent: Intent) -> Transition {
        match intent {
            Intent::Up => {
                self.selected = Some(self.current(env).saturating_sub(1));
                Transition::Stay
            }
            Intent::Down => {
                self.selected = Some(self.current(env).saturating_add(1));
                Transition::Stay
            }
            Intent::Activate => {
                if let Some(ops) = env.locale() {
                    if let Ok(locales) = ops.available_locales() {
                        if let Some(tag) =
                            locales.get(self.current(env).min(locales.len().saturating_sub(1)))
                        {
                            let _ = ops.set_locale(tag);
                        }
                    }
                }
                Transition::Stay
            }
            Intent::Back => Transition::Back,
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
    fn degrades_to_not_available_without_locale_ops() {
        let platform = MockPlatform::default();
        let session = LocaleModule.create();
        assert!(matches!(session.view(&platform), View::Message { .. }));
    }
}
