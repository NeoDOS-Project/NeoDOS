use alloc::string::ToString;
use alloc::vec::Vec;

use crate::object::{self, ObType};
use crate::object::namespace;
use self::super::hive::Hive;
use self::super::manager::{CM_MANAGER, encode_cell};

pub fn init_cm() {
    // #398: hives live in `\NeoDOS\System\config`. Create the tree when the
    // image does not provide it (a fresh volume, or an older image).
    let _ = crate::globals::with_vfs(|vfs| -> Result<(), ()> {
        if vfs.resolve_path(crate::paths::CONFIG_DIR).is_err() {
            for dir in ["C:\\NeoDOS", crate::paths::SYSTEM_ROOT, crate::paths::CONFIG_DIR] {
                if vfs.resolve_path(dir).is_err() {
                    let _ = vfs.mkdir(dir);
                }
            }
        }
        Ok(())
    });

    let cm = CM_MANAGER.lock();

    let _ = namespace::ob_create_directory("\\Registry\\Machine");
    let _ = namespace::ob_create_directory("\\Registry\\User");
    drop(cm);

    mount_system_hive();
    // `\Registry\Machine\Software`: un hive propio para configuración de
    // aplicaciones (el almacén de CAs de usuario vive aquí). El SYSTEM hive
    // solo sirve rutas bajo su punto de montaje.
    mount_software_hive();
    // `\Registry\User`: preferencias por SID (#92).
    mount_user_hive();
}

fn mount_user_hive() {
    let name = "USER";
    let mount_path = "\\Registry\\User";

    let reservation = match CM_MANAGER.lock().reserve_mount(mount_path) {
        Some(r) => r,
        None => return,
    };
    let hive = load_hive_from_vfs(name).unwrap_or_else(|| Hive::new(name));
    let encoded = encode_cell(reservation.id, 0);
    match object::ob_create_object(ObType::Key, "User", encoded, 0, None) {
        Ok(ob_id) => {
            let _ = namespace::ob_create_directory(mount_path);
            let _ = namespace::ob_insert_object(mount_path, ob_id);
            let mut cm = CM_MANAGER.lock();
            cm.complete_mount(reservation, name, hive, ob_id);
        }
        Err(_) => CM_MANAGER.lock().cancel_mount(&reservation),
    }
}

fn mount_software_hive() {
    let name = "SOFTWARE";
    let mount_path = "\\Registry\\Machine\\Software";

    let reservation = match CM_MANAGER.lock().reserve_mount(mount_path) {
        Some(r) => r,
        None => return,
    };
    let hive = load_hive_from_vfs(name).unwrap_or_else(|| Hive::new(name));
    let encoded = encode_cell(reservation.id, 0);
    match object::ob_create_object(ObType::Key, "Software", encoded, 0, None) {
        Ok(ob_id) => {
            let _ = namespace::ob_create_directory(mount_path);
            let _ = namespace::ob_insert_object(mount_path, ob_id);
            let mut cm = CM_MANAGER.lock();
            cm.complete_mount(reservation, name, hive, ob_id);
        }
        Err(_) => CM_MANAGER.lock().cancel_mount(&reservation),
    }
}

fn mount_system_hive() {
    let name = "SYSTEM";
    let mount_path = "\\Registry\\Machine\\System";

    let reservation = match CM_MANAGER.lock().reserve_mount(mount_path) {
        Some(r) => r,
        None => return,
    };
    let hive = load_hive_from_vfs(name).unwrap_or_else(|| Hive::new(name));
    let encoded = encode_cell(reservation.id, 0);
    match object::ob_create_object(
        ObType::Key,
        "System",
        encoded,
        0,
        None,
    ) {
        Ok(ob_id) => {
            let _ = namespace::ob_create_directory("\\Registry\\Machine\\System");
            let _ = namespace::ob_insert_object("\\Registry\\Machine\\System", ob_id);

            let mut cm = CM_MANAGER.lock();
            cm.complete_mount(reservation, name, hive, ob_id);
        }
        Err(_) => CM_MANAGER.lock().cancel_mount(&reservation),
    }
}

fn load_hive_from_vfs(name: &str) -> Option<Hive> {
    let file_path = alloc::format!("{}\\{}.hiv", crate::paths::CONFIG_DIR, name);
    crate::globals::with_vfs(|vfs| {
        let (drive_idx, node) = vfs.resolve_path(&file_path).ok()?;
        let size = node.size as usize;
        if size < 16 {
            return None;
        }
        let mut buf = alloc::vec![0u8; size];
        let read = vfs.read(drive_idx, node.inode, 0, &mut buf).ok()?;
        buf.truncate(read);
        let mut hive = Hive::deserialize(&buf).ok()?;
        hive.name = name.to_string();
        Some(hive)
    })
}

pub fn flush_hive_to_vfs(hive: &Hive) -> Result<(), ()> {
    if !hive.is_dirty() {
        return Ok(());
    }
    ktrace!(crate::log::LogSubsys::Power, "flush_hive_to_vfs: '{}' begin", hive.name);
    let data = hive.serialize();
    let file_path = alloc::format!("{}\\{}.hiv", crate::paths::CONFIG_DIR, hive.name);
    let res = crate::globals::with_vfs(|vfs| {
        // Write in place. Never delete the existing hive first: if create/write
        // failed, the system would be left with no hive and the next boot would
        // lose all registry configuration (observed with an early flush path).
        let (drive_idx, node) = match vfs.resolve_path(&file_path) {
            Ok((d, n)) => (d, n),
            Err(_) => {
                let created = vfs.create(&file_path).map_err(|_| ())?;
                let (d, _) = vfs.resolve_path(&file_path).map_err(|_| ())?;
                (d, created)
            }
        };
        vfs.write(drive_idx, node.inode, 0, &data).map_err(|_| ())?;
        // The hive is written in place: make the data durable before the
        // caller marks the hive clean (#757).
        vfs.sync(drive_idx, node.inode).map_err(|_| ())?;
        Ok(())
    });
    ktrace!(crate::log::LogSubsys::Power, "flush_hive_to_vfs: '{}' done ok={}", hive.name, res.is_ok());
    res
}

/// Ensure `Language = "en-US"` exists in the SYSTEM hive under
/// `CurrentControlSet\Control\Locale`.  Called once at boot so that
/// userspace `i18n_init()` always finds a value.
pub fn ensure_language_default() {
    let ctrl = match crate::cm::cm_open_key(0, "CurrentControlSet\\Control") {
        Ok(k) => k,
        Err(_) => return,
    };
    let locale = crate::cm::cm_open_key(ctrl, "Locale")
        .or_else(|_| crate::cm::cm_create_key(ctrl, "Locale"));
    let locale = match locale {
        Ok(k) => k,
        Err(_) => return,
    };
    // Set language default if absent (tolerance for missing registry hive)
    if crate::cm::cm_query_value(locale, "Language").is_err() {
        let _ = crate::cm::cm_set_value(locale, "Language", crate::cm::hive::REG_SZ, b"en-US");
    }
}

/// Publish the running UEFI bootloader's release/ABI in the SOFTWARE hive
/// under `\Registry\Machine\Software\NeoDOS\Boot` for userland updaters.
/// Values are refreshed only when changed so a normal boot does not dirty the
/// hive.
pub fn record_bootloader_info(release_code: u32, abi_version: u32, struct_size: u32) {
    use crate::cm::hive;
    let Some(sw) = crate::cm::cm_hive_root_native_id("\\Registry\\Machine\\Software") else {
        return;
    };
    let neo = crate::cm::cm_open_key(sw, "NeoDOS")
        .or_else(|_| crate::cm::cm_create_key(sw, "NeoDOS"));
    let Ok(neo) = neo else { return; };
    let boot = crate::cm::cm_open_key(neo, "Boot")
        .or_else(|_| crate::cm::cm_create_key(neo, "Boot"));
    let Ok(boot) = boot else { return; };

    let version = alloc::format!(
        "{}.{}.{}",
        (release_code >> 16) & 0xFF,
        (release_code >> 8) & 0xFF,
        release_code & 0xFF
    );
    set_boot_value(boot, "BootloaderVersion", hive::REG_SZ, version.as_bytes());
    set_boot_value(
        boot,
        "BootloaderReleaseCode",
        hive::REG_DWORD,
        &release_code.to_le_bytes(),
    );
    set_boot_value(
        boot,
        "BootAbiVersion",
        hive::REG_DWORD,
        &abi_version.to_le_bytes(),
    );
    set_boot_value(
        boot,
        "BootInfoStructSize",
        hive::REG_DWORD,
        &struct_size.to_le_bytes(),
    );
}

fn set_boot_value(key: u64, name: &str, value_type: u32, data: &[u8]) {
    if let Ok(existing) = crate::cm::cm_query_value(key, name) {
        if existing.value_type == value_type && existing.data.as_slice() == data {
            return;
        }
    }
    let _ = crate::cm::cm_set_value(key, name, value_type, data);
}

/// Ensure critical boot defaults exist in the SYSTEM hive.
/// Called at boot to guarantee the system can start even with
/// an empty or corrupted registry hive (tolerance policy).
pub fn ensure_boot_defaults() {
    use crate::cm::hive;

    // ── Keyboard — persisted NeoKBD configuration (#388) ──
    let keyboard = crate::cm::cm_open_key(0, "Keyboard")
        .or_else(|_| crate::cm::cm_create_key(0, "Keyboard"));
    if let Ok(keyboard) = keyboard {
        let dwords: [(&str, u32); 5] = [
            ("RepeatDelay", 500),
            ("RepeatRate", 30),
            ("NumLockOnBoot", 1),
            ("CapsLockOnBoot", 0),
            ("ScrollLockOnBoot", 0),
        ];
        if crate::cm::cm_query_value(keyboard, "Layout").is_err() {
            let _ = crate::cm::cm_set_value(keyboard, "Layout", hive::REG_SZ, b"en-US");
        }
        for (name, value) in dwords {
            if crate::cm::cm_query_value(keyboard, name).is_err() {
                let _ = crate::cm::cm_set_value(
                    keyboard, name, hive::REG_DWORD, &value.to_le_bytes(),
                );
            }
        }
    }

    // ── CurrentControlSet\Control\Locale — language ──
    let ctrl = crate::cm::cm_open_key(0, "CurrentControlSet\\Control")
        .or_else(|_| crate::cm::cm_create_key(0, "CurrentControlSet\\Control"));
    let ctrl = match ctrl {
        Ok(k) => k,
        Err(_) => return,
    };

    // ── CurrentControlSet\Control\Library — NXL paths (KnownDlls-style) ──
    // Userland clients (libmath / libnet / console) resolve these; the kernel
    // does not read them (it boot-loads only the fs.nxl syscall gateway).
    let library = crate::cm::cm_open_key(ctrl, "Library")
        .or_else(|_| crate::cm::cm_create_key(ctrl, "Library"));
    if let Ok(library) = library {
        let defaults: [(&str, &[u8]); 3] = [
            ("math", &b"C:\\NeoDOS\\Libraries\\math.nxl"[..]),
            ("net", &b"C:\\NeoDOS\\Libraries\\net.nxl"[..]),
            ("console", &b"C:\\NeoDOS\\Libraries\\console.nxl"[..]),
        ];
        for (name, path) in defaults {
            if crate::cm::cm_query_value(library, name).is_err() {
                let _ = crate::cm::cm_set_value(library, name, hive::REG_SZ, path);
            }
        }
    }

    let locale = crate::cm::cm_open_key(ctrl, "Locale")
        .or_else(|_| crate::cm::cm_create_key(ctrl, "Locale"));
    if let Ok(locale) = locale {
        if crate::cm::cm_query_value(locale, "Language").is_err() {
            let _ = crate::cm::cm_set_value(locale, "Language", hive::REG_SZ, b"en-US");
        }
    }

    // ── CurrentControlSet\Control\TimeZoneInformation — timezone/DST (#357) ──
    // Defaults: UTC, DST disabled. Configurable via the Registry; the
    // kernel derives local time from the authoritative UTC RTC.
    let tz = crate::cm::cm_open_key(ctrl, "TimeZoneInformation")
        .or_else(|_| crate::cm::cm_create_key(ctrl, "TimeZoneInformation"));
    if let Ok(tz) = tz {
        let defaults: [(&str, i32); 9] = [
            ("UtcOffsetMinutes", 0),
            ("DaylightOffsetMinutes", 0),
            ("DaylightEnabled", 0),
            ("DaylightStartMonth", 3),
            ("DaylightStartDay", 1),
            ("DaylightStartHour", 2),
            ("DaylightEndMonth", 10),
            ("DaylightEndDay", 1),
            ("DaylightEndHour", 3),
        ];
        for (name, value) in defaults {
            if crate::cm::cm_query_value(tz, name).is_err() {
                let _ = crate::cm::cm_set_value(tz, name, hive::REG_DWORD, &value.to_le_bytes());
            }
        }
        if crate::cm::cm_query_value(tz, "TimeZoneKeyName").is_err() {
            let _ = crate::cm::cm_set_value(tz, "TimeZoneKeyName", hive::REG_SZ, b"");
        }
    }

    // ── CurrentControlSet\Services\NeoInit — init process config ──
    let svc = crate::cm::cm_open_key(0, "CurrentControlSet\\Services\\NeoInit")
        .or_else(|_| crate::cm::cm_create_key(0, "CurrentControlSet\\Services\\NeoInit"));
    let svc = match svc {
        Ok(k) => k,
        Err(_) => return,
    };
    if crate::cm::cm_query_value(svc, "DefaultShell").is_err() {
        let _ = crate::cm::cm_set_value(svc, "DefaultShell", hive::REG_SZ,
            b"C:\\NeoDOS\\System\\neoshell.nxe");
    }
    if crate::cm::cm_query_value(svc, "EnableVT").is_err() {
        let _ = crate::cm::cm_set_value(svc, "EnableVT", hive::REG_DWORD,
            &1u32.to_le_bytes());
    }
    if crate::cm::cm_query_value(svc, "WaitForNetwork").is_err() {
        let _ = crate::cm::cm_set_value(svc, "WaitForNetwork", hive::REG_DWORD,
            &0u32.to_le_bytes());
    }

    // ── CurrentControlSet\Services\FontManager — system fonts config ──
    // The kernel Font Manager loads every `.psf` under FontPath and selects
    // DefaultFont. Both values are seeded by gen-hiv; these defaults only
    // cover an empty or older hive.
    let fontmgr = crate::cm::cm_open_key(0, "CurrentControlSet\\Services")
        .ok()
        .and_then(|services| {
            crate::cm::cm_open_key(services, "FontManager")
                .or_else(|_| crate::cm::cm_create_key(services, "FontManager"))
                .ok()
        });
    if let Some(fontmgr) = fontmgr {
        if crate::cm::cm_query_value(fontmgr, "FontPath").is_err() {
            let _ = crate::cm::cm_set_value(
                fontmgr, "FontPath", hive::REG_SZ, b"C:\\NeoDOS\\System\\Fonts",
            );
        }
        if crate::cm::cm_query_value(fontmgr, "DefaultFont").is_err() {
            let _ = crate::cm::cm_set_value(
                fontmgr, "DefaultFont", hive::REG_SZ, b"Vga8x16",
            );
        }
    }

    // ── CurrentControlSet\Services\Network\Interfaces\0 — network defaults ──
    let if0 = crate::cm::cm_open_key(0, "CurrentControlSet\\Services\\Network\\Interfaces\\0")
        .or_else(|_| crate::cm::cm_create_key(0, "CurrentControlSet\\Services\\Network\\Interfaces\\0"));
    if let Ok(if0) = if0 {
        if crate::cm::cm_query_value(if0, "DHCPEnabled").is_err() {
            let _ = crate::cm::cm_set_value(if0, "DHCPEnabled", hive::REG_DWORD,
                &1u32.to_le_bytes());
        }
        // 0.0.0.0 = unset/automatic. The DHCP client overwrites DnsServer with
        // the leased value; a static setup uses `netcfg /setdns`.
        for name in ["DnsServer", "DnsServer2", "DnsServer3"] {
            if crate::cm::cm_query_value(if0, name).is_err() {
                let _ = crate::cm::cm_set_value(if0, name, hive::REG_DWORD,
                    &0u32.to_le_bytes());
            }
        }
        // Canonical static-config values (0 = unset). Only consulted when
        // DHCPEnabled = 0. Shared by dhcpd, ipconfig and netcfg. See #314.
        for name in ["IPAddress", "SubnetMask", "Gateway"] {
            if crate::cm::cm_query_value(if0, name).is_err() {
                let _ = crate::cm::cm_set_value(if0, name, hive::REG_DWORD,
                    &0u32.to_le_bytes());
            }
        }
    }
}

pub fn ensure_key_path(hive: &mut Hive, start: u32, path: &str) -> Option<u32> {
    let parts: Vec<&str> = path.split('\\').filter(|p| !p.is_empty()).collect();
    let mut curr = start;
    for part in &parts {
        curr = match hive.find_key(curr, part) {
            Some(found) => found,
            None => hive.create_key(curr, part)?,
        };
    }
    Some(curr)
}
