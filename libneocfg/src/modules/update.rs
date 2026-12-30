//! NeoDOS Update status panel (read-only state; the installer lives in
//! `neoupdate`). Enter launches `neoupdate /CHECK` and refreshes the view.

use alloc::{boxed::Box, format, string::String, vec, vec::Vec};

use crate::i18n_keys as k;
use crate::model::{Field, FieldValue, Intent, Text, View};
use crate::module::{CfgModule, ModuleId, ModuleSession, Transition};
use crate::platform::CfgPlatform;

/// Update status and manual check action.
pub struct UpdateModule;

impl CfgModule for UpdateModule {
    fn id(&self) -> ModuleId {
        ModuleId::Update
    }

    fn title_key(&self) -> u32 {
        k::MODULE_UPDATE_NAME
    }

    fn description_key(&self) -> u32 {
        k::MODULE_UPDATE_DESC
    }

    fn create(&self) -> Box<dyn ModuleSession> {
        Box::new(UpdateSession { notice: None })
    }
}

struct UpdateSession {
    notice: Option<u32>,
}

fn message(key: u32) -> View {
    View::Message {
        title: Text::Key(k::MODULE_UPDATE_NAME),
        body: vec![Text::Key(key), Text::Key(k::PRESS_KEY)],
    }
}

fn format_utc(secs: i64) -> String {
    match libntp::unix_secs_to_utc(secs) {
        Some(dt) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
            2000 + dt.year as u32,
            dt.month,
            dt.day,
            dt.hour,
            dt.minute,
            dt.second
        ),
        None => format!("{}", secs),
    }
}

fn result_text(result: &str) -> Text {
    match result {
        "UpToDate" => Text::Key(k::UPDATE_RESULT_UPTODATE),
        "UpdatesAvailable" => Text::Key(k::UPDATE_RESULT_AVAILABLE),
        "Updated" => Text::Key(k::UPDATE_RESULT_UPDATED),
        "RolledBack" => Text::Key(k::UPDATE_RESULT_ROLLEDBACK),
        "Failed" => Text::Key(k::UPDATE_RESULT_FAILED),
        "" | "Never" => Text::Key(k::UPDATE_NEVER),
        other => Text::Owned(String::from(other)),
    }
}

fn text_field(label: u32, value: Text) -> Field {
    Field::new(Text::Key(label), FieldValue::Text(value))
}

impl ModuleSession for UpdateSession {
    fn view(&self, env: &dyn CfgPlatform) -> View {
        let Some(ops) = env.update() else {
            return message(k::UPDATE_NOT_AVAILABLE);
        };
        if let Some(key) = self.notice {
            return message(key);
        }
        let Ok(status) = ops.status() else {
            return message(k::UPDATE_NOT_AVAILABLE);
        };
        let mut fields: Vec<Field> = Vec::new();
        fields.push(text_field(k::UPDATE_RESULT, result_text(&status.result)));
        let check = match status.last_check {
            Some(secs) if secs > 0 => Text::Owned(format_utc(secs)),
            _ => Text::Key(k::UPDATE_NEVER),
        };
        fields.push(text_field(k::UPDATE_LAST_CHECK, check));
        fields.push(Field::new(
            Text::Key(k::UPDATE_AVAILABLE),
            FieldValue::Count(status.available as u64),
        ));
        fields.push(Field::new(
            Text::Key(k::UPDATE_LAST_UPGRADED),
            FieldValue::Count(status.last_upgraded as u64),
        ));
        fields.push(Field::new(
            Text::Key(k::UPDATE_LAST_TRANSACTION),
            FieldValue::Count(status.last_transaction),
        ));
        fields.push(Field::new(
            Text::Key(k::UPDATE_INSTALLED),
            FieldValue::Count(status.installed_packages as u64),
        ));
        fields.push(Field::new(
            Text::Key(k::UPDATE_REPOSITORIES),
            FieldValue::Count(status.repositories as u64),
        ));
        fields.push(Field::new(
            Text::Key(k::UPDATE_REBOOT),
            FieldValue::Bool(status.reboot_required),
        ));
        if !status.details.is_empty() {
            fields.push(text_field(
                k::UPDATE_DETAILS,
                Text::Owned(status.details),
            ));
        }
        View::Detail {
            title: Text::Key(k::MODULE_UPDATE_NAME),
            fields,
            footer: Text::Key(k::UPDATE_FOOTER),
        }
    }

    fn update(&mut self, env: &dyn CfgPlatform, intent: Intent) -> Transition {
        match intent {
            Intent::Tick => Transition::Stay,
            Intent::Activate => {
                if self.notice.is_some() {
                    self.notice = None;
                    return Transition::Stay;
                }
                let Some(ops) = env.update() else {
                    return Transition::Back;
                };
                self.notice = Some(match ops.check_now() {
                    Ok(()) => k::UPDATE_CHECK_OK,
                    Err(_) => k::UPDATE_CHECK_FAILED,
                });
                Transition::Stay
            }
            _ => {
                if self.notice.is_some() {
                    self.notice = None;
                    Transition::Stay
                } else {
                    Transition::Back
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mocks::{MockPlatform, MockUpdate};
    use crate::platform::UpdateStatus;

    #[test]
    fn shows_persisted_update_status() {
        let update = MockUpdate::default();
        *update.status.borrow_mut() = UpdateStatus {
            last_check: Some(1_767_000_000),
            result: String::from("UpdatesAvailable"),
            available: 2,
            last_upgraded: 1,
            last_transaction: 7,
            reboot_required: true,
            installed_packages: 5,
            repositories: 1,
            details: String::from("org.neodos/neocfg 0.8.0 -> 0.9.0"),
        };
        let platform = MockPlatform::with_updates(update);
        let session = UpdateModule.create();
        match session.view(&platform) {
            View::Detail { fields, footer, .. } => {
                assert_eq!(footer, Text::Key(k::UPDATE_FOOTER));
                assert!(fields
                    .iter()
                    .any(|f| f.label == Text::Key(k::UPDATE_RESULT)));
                assert!(fields
                    .iter()
                    .any(|f| f.label == Text::Key(k::UPDATE_AVAILABLE)));
                assert!(fields
                    .iter()
                    .any(|f| f.label == Text::Key(k::UPDATE_DETAILS)));
            }
            other => panic!("expected detail, got {other:?}"),
        }
    }

    #[test]
    fn activate_runs_check_and_reports_result() {
        let mut platform = MockPlatform::default();
        let update = MockUpdate::default();
        *update.status.borrow_mut() = UpdateStatus {
            result: String::from("UpdatesAvailable"),
            available: 1,
            ..UpdateStatus::default()
        };
        platform.updates = Some(update);
        let mut session = UpdateModule.create();
        assert_eq!(session.update(&platform, Intent::Activate), Transition::Stay);
        assert_eq!(platform.updates.as_ref().unwrap().check_calls.get(), 1);
        assert!(matches!(
            session.view(&platform),
            View::Message { body, .. } if body.contains(&Text::Key(k::UPDATE_CHECK_OK))
        ));
        assert_eq!(session.update(&platform, Intent::Activate), Transition::Stay);
        assert_eq!(session.update(&platform, Intent::Back), Transition::Back);
    }

    #[test]
    fn missing_updater_reports_unavailable() {
        let platform = MockPlatform::default();
        let session = UpdateModule.create();
        assert!(matches!(
            session.view(&platform),
            View::Message { body, .. } if body.contains(&Text::Key(k::UPDATE_NOT_AVAILABLE))
        ));
    }
}
