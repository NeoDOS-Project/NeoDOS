//! Date/time status panel: timezone, tzdata version, NTP state and sync action.

use alloc::{boxed::Box, format, string::String, vec, vec::Vec};

use crate::i18n_keys as k;
use crate::model::{Field, FieldValue, Intent, Text, View};
use crate::module::{CfgModule, ModuleId, ModuleSession, Transition};
use crate::platform::CfgPlatform;

/// Clock / NTP status and manual synchronization.
pub struct ClockModule;

impl CfgModule for ClockModule {
    fn id(&self) -> ModuleId {
        ModuleId::Clock
    }

    fn title_key(&self) -> u32 {
        k::MODULE_CLOCK_NAME
    }

    fn description_key(&self) -> u32 {
        k::MODULE_CLOCK_DESC
    }

    fn create(&self) -> Box<dyn ModuleSession> {
        Box::new(ClockSession { notice: None })
    }
}

struct ClockSession {
    notice: Option<u32>,
}

fn message(key: u32) -> View {
    View::Message {
        title: Text::Key(k::MODULE_CLOCK_NAME),
        body: vec![Text::Key(key), Text::Key(k::PRESS_KEY)],
    }
}

fn field_key(label: u32, value: u32) -> Field {
    Field::new(
        Text::Key(label),
        FieldValue::Text(Text::Key(value)),
    )
}

fn field_owned(label: u32, value: String) -> Field {
    Field::new(
        Text::Key(label),
        FieldValue::Text(Text::Owned(value)),
    )
}

fn format_offset(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let abs = minutes.unsigned_abs();
    format!("{}{:02}:{:02}", sign, abs / 60, abs % 60)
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

impl ModuleSession for ClockSession {
    fn view(&self, env: &dyn CfgPlatform) -> View {
        let Some(ops) = env.timezone() else {
            return message(k::CLOCK_NOT_AVAILABLE);
        };
        if let Some(key) = self.notice {
            return message(key);
        }
        let mut fields: Vec<Field> = Vec::new();
        if let Ok(status) = ops.current() {
            fields.push(field_owned(k::CLOCK_TIMEZONE, status.name));
            fields.push(field_owned(k::CLOCK_OFFSET, format_offset(status.offset_minutes)));
            fields.push(Field::new(
                Text::Key(k::CLOCK_DST),
                FieldValue::Bool(status.dst_active),
            ));
        }
        if let Some(version) = ops.tzdata_version() {
            fields.push(field_owned(k::CLOCK_TZDATA, version));
        }
        match ops.ntp_status() {
            Ok(status) => {
                fields.push(field_owned(k::CLOCK_NTP, status.state));
                if let Some(server) = status.server {
                    if !server.is_empty() {
                        fields.push(field_owned(k::CLOCK_NTP_SERVER, server));
                    }
                }
                if let Some(last) = status.last_sync {
                    fields.push(field_owned(k::CLOCK_NTP_LAST, format_utc(last)));
                }
                if let Some(err) = status.last_error {
                    if !err.is_empty() {
                        fields.push(field_owned(k::CLOCK_NTP_ERROR, err));
                    }
                }
            }
            Err(_) => fields.push(field_key(k::CLOCK_NTP, k::CLOCK_UNAVAILABLE)),
        }
        View::Detail {
            title: Text::Key(k::MODULE_CLOCK_NAME),
            fields,
            footer: Text::Key(k::CLOCK_FOOTER),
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
                let Some(ops) = env.timezone() else {
                    return Transition::Back;
                };
                self.notice = Some(match ops.sync_now() {
                    Ok(()) => k::CLOCK_SYNC_OK,
                    Err(_) => k::CLOCK_SYNC_FAILED,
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
    use crate::mocks::{MockPlatform, MockTimeZone};
    use crate::platform::NtpStatus;

    #[test]
    fn shows_timezone_tzdata_and_ntp_status() {
        let mut platform = MockPlatform::default();
        let mut tz = MockTimeZone::new("Europe/Madrid", &["UTC", "Europe/Madrid"]);
        tz.ntp = core::cell::RefCell::new(NtpStatus {
            state: String::from("Synced"),
            server: Some(String::from("pool.ntp.org")),
            last_sync: Some(1_767_000_000),
            last_error: None,
        });
        tz.tzdata_version = Some(String::from("2026f"));
        platform.timezone = Some(tz);
        let session = ClockModule.create();
        match session.view(&platform) {
            View::Detail { fields, footer, .. } => {
                assert_eq!(footer, Text::Key(k::CLOCK_FOOTER));
                assert!(fields.iter().any(|f| f.label == Text::Key(k::CLOCK_TIMEZONE)));
                assert!(fields.iter().any(|f| f.label == Text::Key(k::CLOCK_TZDATA)));
                assert!(fields.iter().any(|f| f.label == Text::Key(k::CLOCK_NTP)));
                assert!(fields.iter().any(|f| f.label == Text::Key(k::CLOCK_NTP_LAST)));
            }
            other => panic!("expected detail, got {other:?}"),
        }
    }

    #[test]
    fn activate_triggers_ntp_sync_and_reports_result() {
        let mut platform = MockPlatform::default();
        let mut tz = MockTimeZone::new("Europe/Madrid", &["UTC", "Europe/Madrid"]);
        tz.tzdata_version = Some(String::from("2026f"));
        platform.timezone = Some(tz);
        let mut session = ClockModule.create();
        assert_eq!(session.update(&platform, Intent::Activate), Transition::Stay);
        assert!(matches!(
            session.view(&platform),
            View::Message { body, .. } if body.contains(&Text::Key(k::CLOCK_SYNC_OK))
        ));
        assert_eq!(platform.timezone.as_ref().unwrap().sync_calls.get(), 1);
        assert_eq!(session.update(&platform, Intent::Activate), Transition::Stay);
        assert_eq!(session.update(&platform, Intent::Back), Transition::Back);
    }

    #[test]
    fn missing_ops_reports_unavailable() {
        let platform = MockPlatform::default();
        let session = ClockModule.create();
        assert!(matches!(session.view(&platform), View::Message { .. }));
    }
}
