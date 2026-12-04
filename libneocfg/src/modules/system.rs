//! System information module (issue #323).
//!
//! Read-only view over the platform's version, CPU, memory, drives, process
//! count, services and uptime. All data comes from [`CfgPlatform`]; the module
//! never opens Ob objects itself.

use alloc::{boxed::Box, format, vec, vec::Vec};

use crate::i18n_keys as k;
use crate::model::{Field, FieldValue, Intent, Text, View};
use crate::module::{CfgModule, ModuleId, ModuleSession, Transition};
use crate::platform::CfgPlatform;

/// Read-only system information.
pub struct SystemModule;

impl CfgModule for SystemModule {
    fn id(&self) -> ModuleId {
        ModuleId::System
    }

    fn title_key(&self) -> u32 {
        k::MODULE_SYSTEM_NAME
    }

    fn description_key(&self) -> u32 {
        k::MODULE_SYSTEM_DESC
    }

    fn create(&self) -> Box<dyn ModuleSession> {
        Box::new(SystemSession)
    }
}

struct SystemSession;

fn text(value: alloc::string::String) -> FieldValue {
    FieldValue::Text(Text::Owned(value))
}

fn field(key: u32, value: alloc::string::String) -> Field {
    Field::new(Text::Key(key), text(value))
}

fn mib(kib: u64) -> alloc::string::String {
    format!("{} MB", kib / 1024)
}

fn uptime(ms: u64) -> alloc::string::String {
    let total = ms / 1000;
    let days = total / 86_400;
    let hours = (total % 86_400) / 3_600;
    let minutes = (total % 3_600) / 60;
    if days > 0 {
        format!("{}d {}h {}m", days, hours, minutes)
    } else if hours > 0 {
        format!("{}h {}m", hours, minutes)
    } else {
        format!("{}m", minutes)
    }
}

impl ModuleSession for SystemSession {
    fn view(&self, env: &dyn CfgPlatform) -> View {
        let mut fields: Vec<Field> = Vec::new();

        match env.version() {
            Ok(v) => fields.push(field(k::SYSTEM_KERNEL_VERSION, v.version)),
            Err(_) => {
                return View::Message {
                    title: Text::Key(k::MODULE_SYSTEM_NAME),
                    body: vec![Text::Key(k::SYSTEM_NOT_AVAILABLE), Text::Key(k::PRESS_KEY)],
                };
            }
        }

        if let Ok(ms) = env.uptime_ms() {
            fields.push(field(k::SYSTEM_UPTIME, uptime(ms)));
        }
        if let Ok(cpu) = env.cpu() {
            fields.push(field(
                k::SYSTEM_CPU,
                format!("{} {} (fam {}, model {})", cpu.vendor, cpu.brand, cpu.family, cpu.model),
            ));
            fields.push(field(k::SYSTEM_CORES, format!("{}", cpu.cores)));
        }
        if let Ok(mem) = env.memory() {
            fields.push(field(k::SYSTEM_MEMORY_TOTAL, mib(mem.total_kib)));
            fields.push(field(k::SYSTEM_MEMORY_USED, mib(mem.used_kib)));
            fields.push(field(k::SYSTEM_MEMORY_FREE, mib(mem.free_kib)));
        }
        if let Ok(drives) = env.drives() {
            for d in drives {
                fields.push(Field::new(
                    Text::Owned(format!("{}:", d.letter as char)),
                    text(format!("{} {} — {}", d.fs_type, d.label, mib(d.total_kib))),
                ));
            }
        }
        if let Ok(processes) = env.process_count() {
            fields.push(field(k::SYSTEM_PROCESSES, format!("{}", processes)));
        }
        if let Ok(services) = env.services() {
            let running = services.iter().filter(|s| s.running).count();
            fields.push(field(
                k::SYSTEM_SERVICES,
                format!("{} ({} running)", services.len(), running),
            ));
        }

        View::Detail {
            title: Text::Key(k::MODULE_SYSTEM_NAME),
            fields,
            footer: Text::Key(k::NEOCFG_BACK),
        }
    }

    fn update(&mut self, _env: &dyn CfgPlatform, intent: Intent) -> Transition {
        match intent {
            Intent::Tick => Transition::Stay,
            _ => Transition::Back,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mocks::MockPlatform;

    #[test]
    fn shows_system_fields() {
        let env = MockPlatform::default();
        let session = SystemModule.create();
        match session.view(&env) {
            View::Detail { fields, .. } => {
                assert!(fields.iter().any(|f| f.label == Text::Key(k::SYSTEM_KERNEL_VERSION)));
                assert!(fields.iter().any(|f| f.label == Text::Key(k::SYSTEM_MEMORY_TOTAL)));
                assert!(fields.iter().any(|f| f.label == Text::Key(k::SYSTEM_UPTIME)));
                assert!(fields.iter().any(|f| f.label == Text::Key(k::SYSTEM_SERVICES)));
            }
            _ => panic!("expected detail view"),
        }
    }

    #[test]
    fn missing_version_degrades_to_message() {
        let mut env = MockPlatform::default();
        env.version_error = Some(crate::CfgError::ModuleUnavailable);
        let session = SystemModule.create();
        assert!(matches!(session.view(&env), View::Message { .. }));
    }
}
