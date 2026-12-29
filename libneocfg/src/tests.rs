//! Host tests for the UI-agnostic core, using the mock seams.

use crate::i18n_keys as k;
use crate::mocks::{MockCerts, MockPlatform, MockTranslator, MockUi};
use crate::model::{FieldValue, Intent, Text, View};
use crate::platform::{CertEntry, CertImport, CertRejection, CfgPlatform, PowerPlan};
use crate::{App, MODULES};

fn message_body(ui: &MockUi, index: usize) -> &[Text] {
    match &ui.views[index] {
        View::Message { body, .. } => body,
        other => panic!("view {index} is not a Message: {other:?}"),
    }
}

#[test]
fn registry_lists_the_modules_in_order() {
    let ids: Vec<_> = MODULES.iter().map(|m| m.id()).collect();
    assert_eq!(ids.len(), 9);
    assert_eq!(ids[0], crate::ModuleId::System);
    assert_eq!(ids[1], crate::ModuleId::Power);
    assert_eq!(ids[2], crate::ModuleId::Locale);
    assert_eq!(ids[3], crate::ModuleId::Keyboard);
    assert_eq!(ids[4], crate::ModuleId::Certificates);
    assert_eq!(ids[5], crate::ModuleId::About);
    assert_eq!(ids[6], crate::ModuleId::TimeZone);
    assert_eq!(ids[7], crate::ModuleId::Clock);
    assert_eq!(ids[8], crate::ModuleId::Update);
}

#[test]
fn main_menu_renders_all_modules() {
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![]);
    let app = App::new(MODULES, &tr, &mut ui);
    match app.main_menu_view() {
        View::Menu {
            items, selected, ..
        } => {
            assert_eq!(items.len(), 9);
            assert_eq!(selected, 0);
            assert!(items.iter().all(|i| i.enabled));
        }
        other => panic!("expected Menu, got {other:?}"),
    }
}

#[test]
fn quit_exits_with_first_view_being_the_menu() {
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![Intent::Quit]);
    let platform = MockPlatform::default();
    {
        let mut app = App::new(MODULES, &tr, &mut ui);
        app.run(&platform).expect("run is infallible for the stubs");
    }
    assert_eq!(ui.views.len(), 1);
    assert!(matches!(ui.views[0], View::Menu { .. }));
}

#[test]
fn esc_at_main_menu_exits() {
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![Intent::Back]);
    let platform = MockPlatform::default();
    let mut app = App::new(MODULES, &tr, &mut ui);
    app.run(&platform).unwrap();
    // Back at top level terminates without entering a module.
    assert_eq!(ui.views.len(), 1);
}

#[test]
fn selecting_system_runs_it_and_back_returns_to_menu() {
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![Intent::Select(0), Intent::Back]);
    let platform = MockPlatform::default();
    {
        let mut app = App::new(MODULES, &tr, &mut ui);
        app.run(&platform).unwrap();
    }
    assert_eq!(ui.views.len(), 3);
    assert!(matches!(ui.views[0], View::Menu { .. }));
    match &ui.views[1] {
        View::Detail { title, fields, .. } => {
            assert_eq!(*title, Text::Key(k::MODULE_SYSTEM_NAME));
            assert!(!fields.is_empty());
        }
        other => panic!("expected System detail, got {other:?}"),
    }
    assert!(matches!(ui.views[2], View::Menu { .. }));
}

#[test]
fn keyboard_module_is_reachable_by_letter_shortcut() {
    // Index 3 -> the fourth entry; the UI would map '4' to Select(3).
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![Intent::Select(3), Intent::Back]);
    let platform = MockPlatform::default();
    {
        let mut app = App::new(MODULES, &tr, &mut ui);
        app.run(&platform).unwrap();
    }
    match &ui.views[1] {
        View::Menu { title, items, .. } => {
            assert_eq!(*title, Text::Key(k::MODULE_KEYBOARD_NAME));
            assert_eq!(items.len(), 2);
        }
        other => panic!("expected Keyboard menu, got {other:?}"),
    }
}

#[test]
fn power_stub_reports_not_available_without_power_manager() {
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![Intent::Select(1), Intent::Char('x')]);
    let platform = MockPlatform::default(); // power() == None
    {
        let mut app = App::new(MODULES, &tr, &mut ui);
        app.run(&platform).unwrap();
    }
    let body = message_body(&ui, 1);
    assert!(body.contains(&Text::Key(k::POWER_NOT_AVAILABLE)));
    assert!(!body.contains(&Text::Key(k::MODULE_PENDING)));
}

#[test]
fn power_module_opens_plan_menu_when_manager_exists() {
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![Intent::Select(1), Intent::Back]);
    let platform = MockPlatform::with_power(PowerPlan::Performance);
    {
        let mut app = App::new(MODULES, &tr, &mut ui);
        app.run(&platform).unwrap();
    }
    match &ui.views[1] {
        View::Menu {
            title,
            items,
            selected,
            ..
        } => {
            assert_eq!(*title, Text::Key(k::MODULE_POWER_NAME));
            assert_eq!(items.len(), 5);
            // Active plan (Performance) is marked and preselected.
            assert_eq!(items[1].label, Text::Key(k::POWER_PLAN_PERFORMANCE_ACTIVE));
            assert_eq!(*selected, 1);
        }
        other => panic!("expected Power menu, got {other:?}"),
    }
}

#[test]
fn locale_stub_reports_not_available_without_i18n_runtime() {
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![Intent::Select(2), Intent::Char('x')]);
    let platform = MockPlatform::default(); // locale() == None
    {
        let mut app = App::new(MODULES, &tr, &mut ui);
        app.run(&platform).unwrap();
    }
    let body = message_body(&ui, 1);
    assert!(body.contains(&Text::Key(k::LOCALE_NOT_AVAILABLE)));
}

#[test]
fn locale_module_lists_locales_when_runtime_exists() {
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![Intent::Select(2), Intent::Char('x')]);
    let platform = MockPlatform::with_locale("es-ES", &["en-US", "es-ES"]);
    {
        let mut app = App::new(MODULES, &tr, &mut ui);
        app.run(&platform).unwrap();
    }
    match &ui.views[1] {
        View::Menu {
            items, selected, ..
        } => {
            assert_eq!(items.len(), 2);
            assert_eq!(*selected, 1);
        }
        other => panic!("expected locale menu, got {other:?}"),
    }
}

#[test]
fn about_is_reachable_by_activate_after_navigation() {
    // Down x5 moves the highlight to About, then Enter activates it.
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![
        Intent::Down,
        Intent::Down,
        Intent::Down,
        Intent::Down,
        Intent::Down,
        Intent::Activate,
        Intent::Char('x'),
    ]);
    let platform = MockPlatform::default();
    {
        let mut app = App::new(MODULES, &tr, &mut ui);
        app.run(&platform).unwrap();
    }
    // views: Menu x6, About(detail), Menu
    match &ui.views[6] {
        View::Detail { title, .. } => assert_eq!(*title, Text::Key(k::ABOUT_TITLE)),
        other => panic!("expected About detail, got {other:?}"),
    }
}

#[test]
fn about_shows_version_arch_and_neofs() {
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![Intent::Select(5), Intent::Char('x')]);
    let platform = MockPlatform::default();
    {
        let mut app = App::new(MODULES, &tr, &mut ui);
        app.run(&platform).unwrap();
    }

    let fields = match &ui.views[1] {
        View::Detail { title, fields, .. } => {
            assert_eq!(*title, Text::Key(k::ABOUT_TITLE));
            fields
        }
        other => panic!("expected About detail, got {other:?}"),
    };

    let text_of = |key: u32| -> &str {
        fields
            .iter()
            .find(|f| f.label == Text::Key(key))
            .and_then(|f| match &f.value {
                FieldValue::Text(Text::Owned(v)) => Some(v.as_str()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing field {key}"))
    };

    assert_eq!(text_of(k::ABOUT_NEOCFG), "v0.0.0-mock");
    assert!(text_of(k::ABOUT_NEODOS).contains("v0."));
    assert_eq!(text_of(k::ABOUT_ARCH), "x86_64");
    assert!(text_of(k::ABOUT_NEOFS).contains("NE2"));
    assert!(text_of(k::ABOUT_ABI).contains('8'));
    assert!(text_of(k::ABOUT_LIBNEODOS).contains('7'));
}

#[test]
fn about_is_read_only() {
    // About must not mutate platform state: a second view is identical.
    let platform = MockPlatform::default();
    let session = {
        let m = MODULES[5];
        assert_eq!(m.id(), crate::ModuleId::About);
        m.create()
    };
    let first = session.view(&platform);
    let second = session.view(&platform);
    assert_eq!(first, second);
}

#[test]
fn keyboard_layout_roundtrips_through_the_platform_seam() {
    let platform = MockPlatform::default();
    assert_eq!(platform.keyboard_layout().unwrap(), "us");
    platform.set_keyboard_layout("es").unwrap();
    assert_eq!(platform.keyboard_layout().unwrap(), "es");
}

#[test]
fn version_error_is_propagated_by_the_mock() {
    let mut platform = MockPlatform::default();
    platform.version_error = Some(crate::CfgError::ModuleUnavailable);
    assert_eq!(
        platform.version().unwrap_err(),
        crate::CfgError::ModuleUnavailable
    );
}

fn cert(fingerprint: &str, subject: &str, system: bool) -> CertEntry {
    CertEntry {
        fingerprint: fingerprint.to_owned(),
        subject: subject.to_owned(),
        issuer: subject.to_owned(),
        not_before: 1_700_000_000,
        not_after: 1_800_000_000,
        system,
    }
}

#[test]
fn certificates_lists_and_deletes_only_user_cas() {
    let system = cert("aa", "CN=system-root", true);
    let user = cert("bb", "CN=user-root", false);
    let platform = MockPlatform::with_certs(MockCerts::new(vec![system, user]));

    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![
        Intent::Select(4), // main menu -> Certificates
        Intent::Select(0), // -> user CAs
        Intent::Select(0), // -> detail of the only user CA
        Intent::Char('d'),
        Intent::Activate, // confirm deletion
        Intent::Back,     // result -> back
        Intent::Back,     // module -> main menu
        Intent::Quit,
    ]);
    let mut app = App::new(MODULES, &tr, &mut ui);
    app.run(&platform).unwrap();

    // The detail screen showed the user CA's subject.
    assert!(ui.views.iter().any(|v| matches!(
        v,
        View::Detail { fields, .. } if fields.iter().any(|f| f.value == FieldValue::Text(Text::Owned("CN=user-root".into())))
    )));

    // Only the imported CA was removed, and the list no longer offers it.
    let certs = platform.certs.as_ref().unwrap();
    assert_eq!(*certs.removed.borrow(), vec!["bb".to_owned()]);
    let left = certs.entries.borrow();
    assert_eq!(left.len(), 1);
    assert!(left[0].system);
}

#[test]
fn certificates_import_reports_a_rejected_server_certificate() {
    let mut certs = MockCerts::new(vec![]);
    certs.import_result =
        core::cell::RefCell::new(vec![CertImport::Rejected(CertRejection::NotCa)]);
    let platform = MockPlatform::with_certs(certs);

    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![
        Intent::Select(4),                   // main menu -> Certificates
        Intent::Select(2),                   // -> import
        Intent::Text("C:\\LEAF.PEM".into()), // path
        Intent::Back,
        Intent::Quit,
    ]);
    let mut app = App::new(MODULES, &tr, &mut ui);
    app.run(&platform).unwrap();

    let rejected = ui.views.iter().any(|v| match v {
        View::Message { body, .. } => body.contains(&Text::Key(k::CERT_REJ_NOT_CA)),
        _ => false,
    });
    assert!(rejected, "the rejection reason must be shown");
}

#[test]
fn certificates_without_the_store_says_so() {
    let platform = MockPlatform::default(); // no certificates()
    let tr = MockTranslator::new();
    let mut ui = MockUi::new(vec![Intent::Select(4), Intent::Back, Intent::Quit]);
    let mut app = App::new(MODULES, &tr, &mut ui);
    app.run(&platform).unwrap();
    assert!(ui.views.iter().any(|v| match v {
        View::Message { body, .. } => body.contains(&Text::Key(k::CERT_UNAVAILABLE)),
        _ => false,
    }));
}
