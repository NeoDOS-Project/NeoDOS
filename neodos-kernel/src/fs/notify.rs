//! Filesystem change notifications over the Event Bus (#81).
//!
//! Namespace operations call the `created`/`deleted`/`renamed`/`dir_changed`
//! helpers, and the write syscall calls `modified`. Events are pushed only when
//! a registered watcher prefix matches, and rapid repeats of the same
//! `(kind, path)` are coalesced within `COALESCE_TICKS` so a burst of writes
//! produces one notification.
//!
//! Event payload: `data0` is an FNV-1a hash of the path, `data1` the hash of
//! the old path for renames (0 otherwise). The Event Bus struct has no room for
//! a dynamic path payload, so watchers identify the object by hash and their
//! subscription prefix gates delivery.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;

pub const FILE_CREATED: u32 = 1 << 0;
pub const FILE_MODIFIED: u32 = 1 << 1;
pub const FILE_DELETED: u32 = 1 << 2;
pub const FILE_RENAMED: u32 = 1 << 3;
pub const DIR_CHANGED: u32 = 1 << 4;
pub const ALL_EVENTS: u32 = FILE_CREATED | FILE_MODIFIED | FILE_DELETED | FILE_RENAMED | DIR_CHANGED;

const MAX_WATCHERS: usize = 32;
const MAX_RECENT: usize = 64;

#[derive(Clone)]
struct Watcher {
    prefix: String,
    mask: u32,
}

static WATCHERS: Mutex<Vec<Watcher>> = Mutex::new(Vec::new());
static RECENT: Mutex<Vec<(u32, u64, u64)>> = Mutex::new(Vec::new());
/// Same `(kind, path)` inside this many ticks is coalesced (0 = no throttling).
static COALESCE_TICKS: AtomicU64 = AtomicU64::new(2);

fn path_hash(path: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for b in path.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn parent_of(path: &str) -> &str {
    match path.rfind(['\\', '/']) {
        Some(0) => &path[..1],
        Some(i) => &path[..i],
        None => path,
    }
}

/// Register (or update) a watcher for every event under `prefix`.
pub fn subscribe(prefix: &str, mask: u32) -> bool {
    if prefix.is_empty() || mask == 0 {
        return false;
    }
    let mut watchers = WATCHERS.lock();
    if let Some(w) = watchers.iter_mut().find(|w| w.prefix == prefix) {
        w.mask = mask;
        return true;
    }
    if watchers.len() >= MAX_WATCHERS {
        return false;
    }
    watchers.push(Watcher { prefix: prefix.to_string(), mask });
    true
}

pub fn unsubscribe(prefix: &str) -> bool {
    let mut watchers = WATCHERS.lock();
    let before = watchers.len();
    watchers.retain(|w| w.prefix != prefix);
    watchers.len() != before
}

pub fn watcher_count() -> usize {
    WATCHERS.lock().len()
}

pub fn set_coalesce_ticks(ticks: u64) {
    COALESCE_TICKS.store(ticks, Ordering::Relaxed);
}

fn wanted(path: &str, kind: u32) -> bool {
    WATCHERS
        .lock()
        .iter()
        .any(|w| kind & w.mask != 0 && path.starts_with(w.prefix.as_str()))
}

fn emit(kind: u32, path: &str, old_path: Option<&str>) -> bool {
    if !wanted(path, kind) {
        return false;
    }
    let hash = path_hash(path);
    let now = crate::hal::get_ticks();
    let window = COALESCE_TICKS.load(Ordering::Relaxed);
    if window != 0 {
        let mut recent = RECENT.lock();
        if let Some(entry) = recent.iter_mut().find(|(k, h, _)| *k == kind && *h == hash) {
            if now.saturating_sub(entry.2) < window {
                entry.2 = now;
                return false;
            }
            entry.2 = now;
        } else {
            if recent.len() >= MAX_RECENT {
                recent.remove(0);
            }
            recent.push((kind, hash, now));
        }
    }

    let event_type = match kind {
        FILE_CREATED => crate::eventbus::EVENT_FILE_CREATED,
        FILE_MODIFIED => crate::eventbus::EVENT_FILE_MODIFIED,
        FILE_DELETED => crate::eventbus::EVENT_FILE_DELETED,
        FILE_RENAMED => crate::eventbus::EVENT_FILE_RENAMED,
        _ => crate::eventbus::EVENT_DIR_CHANGED,
    };
    let old_hash = old_path.map(path_hash).unwrap_or(0);
    let _ = crate::eventbus::push_event(
        event_type,
        crate::eventbus::SOURCE_KERNEL,
        0,
        hash,
        old_hash,
        crate::eventbus::EVENT_FLAG_NONE,
    );
    true
}

pub fn created(path: &str) {
    let _ = emit(FILE_CREATED, path, None);
    let _ = emit(DIR_CHANGED, parent_of(path), None);
}

pub fn modified(path: &str) {
    let _ = emit(FILE_MODIFIED, path, None);
}

pub fn deleted(path: &str) {
    let _ = emit(FILE_DELETED, path, None);
    let _ = emit(DIR_CHANGED, parent_of(path), None);
}

pub fn renamed(old_path: &str, new_path: &str) {
    let _ = emit(FILE_RENAMED, new_path, Some(old_path));
    let _ = emit(DIR_CHANGED, parent_of(old_path), None);
    if parent_of(old_path) != parent_of(new_path) {
        let _ = emit(DIR_CHANGED, parent_of(new_path), None);
    }
}

pub fn dir_changed(path: &str) {
    let _ = emit(DIR_CHANGED, path, None);
}

pub fn register_tests() {
    use crate::eventbus::{
        Event, EVENT_BUS, EVENT_DIR_CHANGED, EVENT_FILE_CREATED, EVENT_FILE_DELETED,
        EVENT_FILE_MODIFIED, EVENT_FILE_RENAMED,
    };

    static SEEN_CREATED: AtomicU64 = AtomicU64::new(0);
    static SEEN_MODIFIED: AtomicU64 = AtomicU64::new(0);
    static SEEN_RENAMED: AtomicU64 = AtomicU64::new(0);
    static SEEN_DELETED: AtomicU64 = AtomicU64::new(0);
    static SEEN_DIR: AtomicU64 = AtomicU64::new(0);
    static LAST_HASH: AtomicU64 = AtomicU64::new(0);
    static LAST_OLD: AtomicU64 = AtomicU64::new(0);

    fn capture(e: &Event) {
        match e.event_type {
            EVENT_FILE_CREATED => { SEEN_CREATED.fetch_add(1, Ordering::SeqCst); }
            EVENT_FILE_MODIFIED => { SEEN_MODIFIED.fetch_add(1, Ordering::SeqCst); }
            EVENT_FILE_RENAMED => {
                SEEN_RENAMED.fetch_add(1, Ordering::SeqCst);
                LAST_OLD.store(e.data1, Ordering::SeqCst);
            }
            EVENT_FILE_DELETED => { SEEN_DELETED.fetch_add(1, Ordering::SeqCst); }
            EVENT_DIR_CHANGED => { SEEN_DIR.fetch_add(1, Ordering::SeqCst); }
            _ => {}
        }
        LAST_HASH.store(e.data0, Ordering::SeqCst);
    }

    crate::test_case!("fs_notify_prefix_and_rename_payload", {
        let prefix = "C:\\\\NotifyA";
        crate::test_true!(subscribe(prefix, ALL_EVENTS));
        crate::test_true!(watcher_count() >= 1);
        set_coalesce_ticks(0);
        let _ = EVENT_BUS.dispatch_pending();
        SEEN_CREATED.store(0, Ordering::SeqCst);
        SEEN_RENAMED.store(0, Ordering::SeqCst);
        for t in [EVENT_FILE_CREATED, EVENT_FILE_MODIFIED, EVENT_FILE_RENAMED] {
            let _ = EVENT_BUS.register_handler(t, capture, "fs-notify-test");
        }

        created("C:\\\\NotifyA\\\\A.TXT");
        created("D:\\\\Other\\\\B.TXT"); // outside the prefix
        renamed("C:\\\\NotifyA\\\\A.TXT", "C:\\\\NotifyA\\\\B.TXT");
        let _ = EVENT_BUS.dispatch_pending();

        crate::test_eq!(SEEN_CREATED.load(Ordering::SeqCst), 1);
        crate::test_eq!(SEEN_RENAMED.load(Ordering::SeqCst), 1);
        crate::test_eq!(LAST_HASH.load(Ordering::SeqCst), path_hash("C:\\\\NotifyA\\\\B.TXT"));
        crate::test_eq!(LAST_OLD.load(Ordering::SeqCst), path_hash("C:\\\\NotifyA\\\\A.TXT"));

        for t in [EVENT_FILE_CREATED, EVENT_FILE_MODIFIED, EVENT_FILE_RENAMED] {
            let _ = EVENT_BUS.unregister_handler(capture);
            let _ = t;
        }
        let _ = unsubscribe(prefix);
        crate::test_eq!(watcher_count(), 0);
    });

    crate::test_case!("fs_notify_coalesces_rapid_modified", {
        let prefix = "C:\\\\NotifyB";
        crate::test_true!(subscribe(prefix, FILE_MODIFIED));
        let _ = EVENT_BUS.dispatch_pending();
        SEEN_MODIFIED.store(0, Ordering::SeqCst);
        let _ = EVENT_BUS.register_handler(EVENT_FILE_MODIFIED, capture, "fs-notify-mod");

        set_coalesce_ticks(1000);
        modified("C:\\\\NotifyB\\\\F.TXT");
        modified("C:\\\\NotifyB\\\\F.TXT");
        modified("C:\\\\NotifyB\\\\F.TXT");
        let _ = EVENT_BUS.dispatch_pending();
        crate::test_eq!(SEEN_MODIFIED.load(Ordering::SeqCst), 1);

        // A different path is not coalesced with the first one.
        modified("C:\\\\NotifyB\\\\G.TXT");
        let _ = EVENT_BUS.dispatch_pending();
        crate::test_eq!(SEEN_MODIFIED.load(Ordering::SeqCst), 2);

        set_coalesce_ticks(2);
        let _ = EVENT_BUS.unregister_handler(capture);
        let _ = unsubscribe(prefix);
    });

    crate::test_case!("fs_notify_vfs_namespace_events", {
        use crate::fs::neodos_v2::{mkfs_ne2, NeoDosFsV2};
        use crate::fs::vfs::io::IoStack;
        use crate::fs::vfs::Vfs;

        let prefix = "C:\\NotifyC";
        crate::test_true!(subscribe(prefix, ALL_EVENTS));
        set_coalesce_ticks(0);
        let _ = EVENT_BUS.dispatch_pending();
        for c in [&SEEN_CREATED, &SEEN_DELETED, &SEEN_RENAMED, &SEEN_DIR] {
            c.store(0, Ordering::SeqCst);
        }
        for t in [EVENT_FILE_CREATED, EVENT_FILE_DELETED, EVENT_FILE_RENAMED, EVENT_DIR_CHANGED] {
            let _ = EVENT_BUS.register_handler(t, capture, "fs-notify-vfs");
        }

        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "NOTIFY").unwrap();
        let mut vfs = Vfs::new_test();
        vfs.mount('C', alloc::boxed::Box::new(NeoDosFsV2::new(io).unwrap())).unwrap();
        vfs.mkdir("C:\\NotifyC").unwrap();
        vfs.create("C:\\NotifyC\\A.TXT").unwrap();
        vfs.rename("C:\\NotifyC\\A.TXT", "B.TXT").unwrap();
        vfs.remove_file("C:\\NotifyC\\B.TXT").unwrap();
        let _ = EVENT_BUS.dispatch_pending();

        crate::test_true!(SEEN_CREATED.load(Ordering::SeqCst) >= 2);
        crate::test_eq!(SEEN_RENAMED.load(Ordering::SeqCst), 1);
        crate::test_eq!(SEEN_DELETED.load(Ordering::SeqCst), 1);
        crate::test_true!(SEEN_DIR.load(Ordering::SeqCst) >= 2);

        for t in [EVENT_FILE_CREATED, EVENT_FILE_DELETED, EVENT_FILE_RENAMED, EVENT_DIR_CHANGED] {
            let _ = EVENT_BUS.unregister_handler(capture);
            let _ = t;
        }
        let _ = unsubscribe(prefix);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });
}
