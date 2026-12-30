use alloc::string::ToString;
use crate::kbd::KbdConfig;

const REG_KEY: &str = "Keyboard";
const REG_HIVE: &str = "\\Registry\\Machine\\System";

fn open_keyboard(create: bool) -> Result<u64, ()> {
    let root = crate::cm::cm_hive_root_native_id(REG_HIVE).ok_or(())?;
    match crate::cm::cm_open_key(root, REG_KEY) {
        Ok(key) => Ok(key),
        Err(_) if create => crate::cm::cm_create_key(root, REG_KEY).map_err(|_| ()),
        Err(_) => Err(()),
    }
}

pub fn kbd_load_config() -> KbdConfig {
    let mut config = KbdConfig::default();
    let Ok(key) = open_keyboard(false) else {
        return config;
    };

    if let Ok(vc) = crate::cm::cm_query_value(key, "Layout") {
        if let Some(s) = vc.as_str() {
            if !s.is_empty() {
                config.layout_name = s.to_string();
            }
        }
    }
    if let Ok(vc) = crate::cm::cm_query_value(key, "RepeatDelay") {
        if let Some(d) = vc.as_dword() {
            config.repeat_delay = d;
        }
    }
    if let Ok(vc) = crate::cm::cm_query_value(key, "RepeatRate") {
        if let Some(r) = vc.as_dword() {
            config.repeat_rate = r;
        }
    }
    if let Ok(vc) = crate::cm::cm_query_value(key, "NumLockOnBoot") {
        if let Some(n) = vc.as_dword() {
            config.numlock_on_boot = n != 0;
        }
    }
    if let Ok(vc) = crate::cm::cm_query_value(key, "CapsLockOnBoot") {
        if let Some(c) = vc.as_dword() {
            config.capslock_on_boot = c != 0;
        }
    }
    if let Ok(vc) = crate::cm::cm_query_value(key, "ScrollLockOnBoot") {
        if let Some(s) = vc.as_dword() {
            config.scrolllock_on_boot = s != 0;
        }
    }

    config
}

pub fn kbd_save_config(config: &KbdConfig) -> Result<(), ()> {
    let key = open_keyboard(true)?;
    crate::cm::cm_set_value(
        key,
        "Layout",
        crate::cm::hive::REG_SZ,
        config.layout_name.as_bytes(),
    )?;
    crate::cm::cm_set_value(
        key,
        "RepeatDelay",
        crate::cm::hive::REG_DWORD,
        &config.repeat_delay.to_le_bytes(),
    )?;
    crate::cm::cm_set_value(
        key,
        "RepeatRate",
        crate::cm::hive::REG_DWORD,
        &config.repeat_rate.to_le_bytes(),
    )?;
    crate::cm::cm_set_value(
        key,
        "NumLockOnBoot",
        crate::cm::hive::REG_DWORD,
        &(config.numlock_on_boot as u32).to_le_bytes(),
    )?;
    crate::cm::cm_set_value(
        key,
        "CapsLockOnBoot",
        crate::cm::hive::REG_DWORD,
        &(config.capslock_on_boot as u32).to_le_bytes(),
    )?;
    crate::cm::cm_set_value(
        key,
        "ScrollLockOnBoot",
        crate::cm::hive::REG_DWORD,
        &(config.scrolllock_on_boot as u32).to_le_bytes(),
    )?;
    Ok(())
}
