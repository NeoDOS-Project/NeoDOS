//! Object Manager (Ob) syscall wrappers, ABI enums and query helpers.

use super::{ret, ret_unit, EINVAL, sys_close};

// ═══════════════════════════════════════════════════════════════════════
// Object Manager (Ob) — RAX 60–77
// ═══════════════════════════════════════════════════════════════════════

/// ObAccess — access mask bits (matches kernel `ObAccess`)
pub mod ob_access {
    pub const READ: u32    = 1 << 0;
    pub const WRITE: u32   = 1 << 1;
    pub const EXECUTE: u32 = 1 << 2;
    pub const DELETE: u32  = 1 << 3;
    pub const ALL: u32     = READ | WRITE | EXECUTE | DELETE;
}

/// ObInfoClass — info classes for sys_ob_query_info (RAX=62).
/// Must match kernel's `ObInfoClass` in `src/object/types.rs`.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObInfoClass {
    Basic = 0,
    Name = 1,
    File = 2,
    Process = 3,
    Thread = 4,
    Pipe = 5,
    Device = 6,
    CpuInfo = 7,
    Version = 8,
    DateTime = 9,
    Memory = 10,
    Drives = 11,
    Drivers = 12,
    Cwd = 13,
    KeyboardLayout = 14,
    ReadContent = 15,
    VolumeLabel = 16,
    SocketInfo = 17,
    SocketAddr = 18,
    TcpStatus = 19,
    NicInfo = 20,
    RegistryKey = 21,
    RegistryValue = 22,
    SocketRecv = 23,
    CpuStats = 24,
    ThreadStats = 25,
    /// Phase 15-A: coherent process+thread inspection snapshot (read-only).
    ProcessSnapshot = 26,
    /// Work-stealing / SMP balancing counters (global, read-only). Fase 3 M3.2.
    SmpStats = 27,
    /// Per-interface network counters (read-only). #373: one 40-byte entry
    /// per `NicInfo` enumeration slot (physical NICs, then loopback).
    NetStats = 28,
    ServiceState = 29,
    ServiceConfig = 30,
    ServiceStatus = 31,
    FsckStatus = 33,
    ProcessId = 34,
    KeyboardInfo = 35,
    KeyboardCaps = 36,
    KeyboardLayouts = 37,
    Hostname = 38,
    ProcessArgs = 39,
    /// Timezone configuration (standard offset + DST window) — #357.
    TimeZone = 40,
    /// RTC time converted to local time by the kernel — #357.
    LocalDateTime = 41,
    /// #358: whether a graceful shutdown has been requested for the caller's
    /// service (1 byte: 0 = normal, 1 = shutdown requested).
    ProcessShutdownState = 42,
    /// Accept a pending connection from a listening TCP socket. The 4-byte
    /// output buffer receives the new connection's fd (u32). Returns EAGAIN
    /// (`-8`) when none is pending.
    SocketAccept = 43,
    /// Raw keyboard events for the caller's VT (#466).
    KeyboardRead = 44,
    KeyboardPoll = 45,
    /// Monotonic uptime: `{ uptime_ms: u64, tick_hz: u32, _pad: u32 }` (#467).
    Uptime = 46,
    /// High-resolution monotonic time: `{ tsc: u64, tsc_khz: u32, _pad: u32 }` (#467).
    HighResTime = 47,
    /// Fill the buffer from `\Device\Random` (#712/M8).
    Random = 48,
    /// Random source capabilities (`SysRandomCaps`, 4 bytes) (#712/M8).
    RandomCaps = 49,
    /// NT security descriptor metadata for a file/directory.
    FileSecurity = 50,
    /// Current process token: SID, groups, session and integrity.
    TokenInfo = 51,
    /// Login session metadata (state, identity, process count).
    SessionInfo = 52,
    /// Local SAM accounts (`ObSamUserInfo[]`); used by `NET USER` listing.
    SamUsers = 53,
    /// Active power plan snapshot (#62).
    PowerPlanInfo = 54,
    /// FSCK report with file-content CRC verification (`fsck --deep`) (#758).
    FsckStatusDeep = 55,
    /// Extended attributes (#80). Payload: `u8 op` (0 = get, 1 = list),
    /// then the xattr name for `get`. Returns the value / NUL-separated names.
    Xattr = 56,
    /// Async VFS completion (#82). Payload: `u64 request_id`.
    IoCompletion = 57,
    StorageDisks = 58,
    StoragePartitions = 59,
    StorageVolumes = 60,
    StorageMounts = 61,
    // 62 is reserved for a process exit-code query (not yet defined).
    /// Boot splash state on `\Global\Info\VtInfo`: 1 byte, 1 = splash active,
    /// 0 = dismissed/not shown (+#1146).
    BootSplash = 63,
    /// Full timezone configuration + current effective offset/DST state on
    /// `\Global\Info\DateTime`. Payload: `SysTimeZoneInfo` (84 bytes).
    TimeZoneInfo = 64,
    /// User-mode display/framebuffer info (#465): 32-byte `DisplayInfo`.
    DisplayInfo = 65,
    /// Non-blocking relative mouse event poll: array of 16-byte `MouseEvent`.
    MousePoll = 66,
    /// Font metrics on `\Font\<name>`: 24-byte `FontMetricsInfo`.
    FontMetrics = 67,
    /// Glyph bitmap lookup on `\Font\<name>`.
    FontGlyph = 68,
}

pub mod ob_type {
    pub const PROCESS: u32 = 1;
    pub const DRIVER: u32 = 2;
    pub const PIPE: u32 = 4;
    pub const DIRECTORY: u32 = 11;
    pub const EVENT: u32 = 13;
    pub const THREAD: u32 = 16;
    pub const SOCKET: u32 = 18;
    pub const SESSION: u32 = 19;
    pub const SERVICE: u32 = 20;
    pub const DISPLAY: u32 = 24;
    pub const MOUSE: u32 = 25;
    pub const FONT: u32 = 26;
}

/// Well-known kernel event types (mirror of `eventbus`).
pub const EVENT_NET_CONFIG_CHANGED: u32 = 18;

/// ob_event_create: create an Event object bound to `event_type`. `ob_wait` /
/// `sys_ob_wait_timeout` on the returned fd blocks until the kernel signals
/// that event (#364).
pub fn ob_event_create(path: &str, event_type: u32) -> Result<u8, i64> {
    sys_ob_create(path, ob_type::EVENT, None, event_type as u64)
}

/// ObSetInfoClass — info classes for sys_ob_set_info (RAX=63).
/// Must match kernel's `ObSetInfoClass` in `src/object/types.rs`.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObSetInfoClass {
    ProcessPriority = 0,
    ThreadPriority = 1,
    ObjectName = 2,
    Security = 3,
    ProcessTerminate = 4,
    KeyboardLayout = 5,
    VfsRename = 6,
    WriteContent = 7,
    SetCwd = 8,
    SetVolumeLabel = 9,
    TimerStart = 10,
    TimerCancel = 11,
    SemaphoreRelease = 12,
    SectionMapView = 13,
    SectionUnmapView = 14,
    FileCreate = 15,
    FileDelete = 16,
    SetProcessVt = 17,
    SocketConnect = 18,
    SocketBind = 19,
    SocketListen = 20,
    SocketSend = 21,
    SocketClose = 22,
    RegistryCreateKey = 23,
    RegistryDeleteKey = 24,
    RegistrySetValue = 25,
    RegistryDeleteValue = 26,
    SetNicIp = 27,
    SetNicGateway = 28,
    SocketBindNic = 29,
    ServiceStart = 33,
    ServiceStop = 34,
    ServiceRestart = 35,
    ServiceSetConfig = 36,
    PowerShutdown = 37,
    PowerReboot = 38,
    FsckRepair = 39,
    /// Switch the active power plan (u32 LE index; 0=Balanced, 1=Performance,
    /// 2=PowerSaver); persisted in the Registry (#62).
    PowerSetPlan = 41,
    /// Set one policy of the active plan (`PowerPolicyUpdate` payload) (#62).
    PowerSetPolicy = 42,
    KeyboardSetLayout = 43,
    KeyboardSetRepeatDelay = 44,
    KeyboardSetRepeatRate = 45,
    KeyboardSetLeds = 46,
    KeyboardSetModifier = 47,
    SetHostname = 49,
    /// Set the system (RTC) clock from a `DateTime` payload. Admin-only.
    DateTime = 50,
    /// Mark the target process object as the foreground process of the caller's
    /// VT (the Ctrl+C target). Used by the interactive shell.
    SetForegroundProcess = 51,
    /// Reposition a file handle: i64 LE offset + u8 whence.
    FileSeek = 52,
    /// Toggle raw keyboard mode for the caller's VT (#466). 1 byte: 0 = cooked,
    /// 1 = raw.
    KeyboardSetRawMode = 55,
    /// Authenticate `ObSessionCredentials` against SAM (`#37/#40`).
    SessionLogon = 56,
    /// Lock an active session.
    SessionLock = 57,
    /// Log off a session and invalidate issued tokens (`#39`).
    SessionLogoff = 58,
    /// Unlock a locked session by re-authenticating its user (`#38`).
    SessionUnlock = 59,
    /// Create a SAM account (`ObSamUser` payload, admin only; NT `NET USER
    /// <user> /ADD`).
    SamCreateUser = 60,
    /// Delete a SAM account (`ObSamUser` payload, username only; admin only).
    SamDeleteUser = 61,
    /// Modify a SAM account: password and/or administrator bit (`ObSamUser`
    /// payload, admin only).
    SamSetUser = 62,
    /// Flush a file handle's dirty data to the device (NT `FlushFileBuffers`).
    FlushFile = 63,
    /// Create/update or delete a subst drive alias (#77). Payload:
    /// `u8 letter`, `u8 flags` (bit0 = delete), then the target drive as
    /// ASCII (`C:` or `C`). Admin/SYSTEM only.
    DosDeviceMap = 64,
    /// Set/remove an extended attribute (#80). Payload:
    /// `u8 op` (0 = set, 1 = remove), `u8 name_len`, name, value.
    Xattr = 65,
    /// Queue an async read (#82): `u8 priority`, `u64 offset`, `u32 len`.
    AsyncRead = 66,
    /// Queue an async write (#82): `u8 priority`, `u64 offset`, `u32 len`,
    /// then the payload.
    AsyncWrite = 67,
    /// Storage mount operation (#497). Payload:
    /// `u8 op` (0 mount, 1 unmount, 2 assign), `u8 letter`, `u8 target`,
    /// `u32 disk`, `u32 partition`. Admin/SYSTEM only.
    StorageMount = 68,
    /// Format a GPT partition (#498). Payload:
    /// `u32 disk`, `u32 partition`, `u8 fs` (0 NE2, 1 FAT32),
    /// `u8 label_len`, `label[32]`. Admin/SYSTEM only; destructive.
    StorageFormat = 69,
    /// Create/delete a GPT partition (#499). Payload:
    /// `u8 op` (0 create, 1 delete), `u8 type`, `u8 force`, `u8 pad`,
    /// `u32 disk`, `u32 partition`, `u64 size_sectors`.
    StoragePartition = 70,
    /// Dismiss the bootloader splash and reveal the interactive console.
    /// Empty payload; target `\Global\Info\VtInfo`.
    DismissBootSplash = 71,
    /// Publish a suspended process's initial thread Ready so pipeline stages
    /// run concurrently. Empty payload; target a Process object; idempotent.
    ProcessActivate = 72,
    /// Set the validated timezone configuration (`SysTimeZoneConfig`, 84 bytes)
    /// and persist it to the Registry. Admin-only; targets
    /// `\Global\Info\DateTime`.
    TimeZone = 73,
    /// Map a writable display surface into the caller's mmap region (#465).
    /// Payload: 16-byte `DisplayMap`; returns the surface base VA in RAX.
    DisplayMapBuffer = 74,
    /// Present the caller's mapped surface to the framebuffer (#465).
    /// Payload: 24-byte `DisplayPresent`.
    DisplayPresent = 75,
    /// Release the caller's display surface and release its VT (#465).
    DisplayFreeBuffer = 76,
    /// Load a PSF font from VFS into `\Font\<name>` (admin only).
    FontLoad = 77,
    /// Select the default font object by name (admin only).
    FontSetDefault = 78,
}

/// Backward-compatible constants for `ObSetInfoClass`.
pub mod ob_set_info_class {
    use super::ObSetInfoClass;
    pub const PROCESS_PRIORITY: ObSetInfoClass = ObSetInfoClass::ProcessPriority;
    pub const THREAD_PRIORITY: ObSetInfoClass = ObSetInfoClass::ThreadPriority;
    pub const OBJECT_NAME: ObSetInfoClass = ObSetInfoClass::ObjectName;
    pub const SECURITY: ObSetInfoClass = ObSetInfoClass::Security;
    pub const PROCESS_TERMINATE: ObSetInfoClass = ObSetInfoClass::ProcessTerminate;
    pub const KEYBOARD_LAYOUT: ObSetInfoClass = ObSetInfoClass::KeyboardLayout;
    pub const VFS_RENAME: ObSetInfoClass = ObSetInfoClass::VfsRename;
    pub const WRITE_CONTENT: ObSetInfoClass = ObSetInfoClass::WriteContent;
    pub const SET_CWD: ObSetInfoClass = ObSetInfoClass::SetCwd;
    pub const SET_FOREGROUND: ObSetInfoClass = ObSetInfoClass::SetForegroundProcess;
    pub const DISMISS_BOOT_SPLASH: ObSetInfoClass = ObSetInfoClass::DismissBootSplash;
    pub const PROCESS_ACTIVATE: ObSetInfoClass = ObSetInfoClass::ProcessActivate;
    pub const SET_VOLUME_LABEL: ObSetInfoClass = ObSetInfoClass::SetVolumeLabel;
    pub const TIMER_START: ObSetInfoClass = ObSetInfoClass::TimerStart;
    pub const TIMER_CANCEL: ObSetInfoClass = ObSetInfoClass::TimerCancel;
    pub const SEMAPHORE_RELEASE: ObSetInfoClass = ObSetInfoClass::SemaphoreRelease;
    pub const SECTION_MAP_VIEW: ObSetInfoClass = ObSetInfoClass::SectionMapView;
    pub const SECTION_UNMAP_VIEW: ObSetInfoClass = ObSetInfoClass::SectionUnmapView;
    pub const FILE_CREATE: ObSetInfoClass = ObSetInfoClass::FileCreate;
    pub const FILE_DELETE: ObSetInfoClass = ObSetInfoClass::FileDelete;
    pub const SET_PROCESS_VT: ObSetInfoClass = ObSetInfoClass::SetProcessVt;
    pub const SOCKET_CONNECT: ObSetInfoClass = ObSetInfoClass::SocketConnect;
    pub const SOCKET_BIND: ObSetInfoClass = ObSetInfoClass::SocketBind;
    pub const SOCKET_LISTEN: ObSetInfoClass = ObSetInfoClass::SocketListen;
    pub const SOCKET_SEND: ObSetInfoClass = ObSetInfoClass::SocketSend;
    pub const SOCKET_CLOSE: ObSetInfoClass = ObSetInfoClass::SocketClose;
    pub const REGISTRY_CREATE_KEY: ObSetInfoClass = ObSetInfoClass::RegistryCreateKey;
    pub const REGISTRY_DELETE_KEY: ObSetInfoClass = ObSetInfoClass::RegistryDeleteKey;
    pub const REGISTRY_SET_VALUE: ObSetInfoClass = ObSetInfoClass::RegistrySetValue;
    pub const REGISTRY_DELETE_VALUE: ObSetInfoClass = ObSetInfoClass::RegistryDeleteValue;
    pub const SET_NIC_IP: ObSetInfoClass = ObSetInfoClass::SetNicIp;
    pub const SET_NIC_GATEWAY: ObSetInfoClass = ObSetInfoClass::SetNicGateway;
    pub const SERVICE_START: ObSetInfoClass = ObSetInfoClass::ServiceStart;
    pub const SERVICE_STOP: ObSetInfoClass = ObSetInfoClass::ServiceStop;
    pub const SERVICE_RESTART: ObSetInfoClass = ObSetInfoClass::ServiceRestart;
    pub const SERVICE_SET_CONFIG: ObSetInfoClass = ObSetInfoClass::ServiceSetConfig;
    pub const POWER_SHUTDOWN: ObSetInfoClass = ObSetInfoClass::PowerShutdown;
    pub const POWER_REBOOT: ObSetInfoClass = ObSetInfoClass::PowerReboot;
    pub const KEYBOARD_SET_LAYOUT: ObSetInfoClass = ObSetInfoClass::KeyboardSetLayout;
    pub const KEYBOARD_SET_REPEAT_DELAY: ObSetInfoClass = ObSetInfoClass::KeyboardSetRepeatDelay;
    pub const KEYBOARD_SET_REPEAT_RATE: ObSetInfoClass = ObSetInfoClass::KeyboardSetRepeatRate;
    pub const KEYBOARD_SET_LEDS: ObSetInfoClass = ObSetInfoClass::KeyboardSetLeds;
    pub const KEYBOARD_SET_MODIFIER: ObSetInfoClass = ObSetInfoClass::KeyboardSetModifier;
}

/// ObBasicInfo — ABI-compatible with kernel's ObBasicInfo (RAX=62, class=0).
#[repr(C)]
pub struct ObBasicInfo {
    pub obj_type: u32,
    pub refcount: u32,
    pub name: [u8; 32],
}

impl ObBasicInfo {
    pub fn name_str(&self) -> &str {
        let end = self.name.iter().position(|&b| b == 0).unwrap_or(32);
        core::str::from_utf8(&self.name[..end]).unwrap_or("<?>")
    }
}

/// Current process token metadata (RAX=62, class=51).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObTokenInfo {
    pub sid_len: u8,
    pub group_count: u8,
    pub is_admin: u8,
    pub integrity: u8,
    pub session_id: u32,
    pub sid: [u8; 40],
    pub groups: [[u8; 40]; 8],
    pub group_lens: [u8; 8],
}

/// Login session metadata (`ObInfoClass::SessionInfo`, class 52).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObSessionInfo {
    pub session_id: u32,
    pub process_count: u32,
    pub login_tick: u64,
    pub state: u8,
    pub vt_num: u8,
    pub is_admin: u8,
    pub user_sid_len: u8,
    pub user_sid: [u8; 40],
    pub username: [u8; 32],
}

/// Active power plan snapshot returned by
/// `ob_query_info(PowerPlanInfo=54)` on `\System\PowerManager` (#62).
///
/// `name` is NUL-padded ASCII. Policy ids are the `POWER_POLICY_*` constants.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct PowerPlanInfo {
    pub active_index: u32,
    pub plan_count: u32,
    pub display_timeout_minutes: u32,
    pub sleep_timeout_minutes: u32,
    pub hibernate_enabled: u32,
    pub cpu_policy: u32,
    pub lid_action: u32,
    pub power_button_action: u32,
    pub name: [u8; 32],
}

/// Payload for `ob_set_info(PowerSetPolicy=42)` (#62).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PowerPolicyUpdate {
    pub policy_id: u32,
    pub value: u32,
}

/// Power policy ids for [`PowerPolicyUpdate`].
pub const POWER_POLICY_DISPLAY_TIMEOUT: u32 = 0;
pub const POWER_POLICY_SLEEP_TIMEOUT: u32 = 1;
pub const POWER_POLICY_HIBERNATE_ENABLED: u32 = 2;
pub const POWER_POLICY_CPU_POLICY: u32 = 3;
pub const POWER_POLICY_LID_ACTION: u32 = 4;
pub const POWER_POLICY_POWER_BUTTON_ACTION: u32 = 5;

/// Credentials for `ObSetInfoClass::SessionLogon`. Both fields are
/// NUL-terminated UTF-8.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObSessionCredentials {
    pub username: [u8; 32],
    pub password: [u8; 64],
}

/// Account payload for `ObSetInfoClass::SamCreateUser` (NT `NET USER /ADD`).
/// Both strings are NUL-terminated UTF-8; bit 0 of `flags` creates the account
/// in the Administrators group.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObSamUser {
    pub username: [u8; 32],
    pub password: [u8; 64],
    pub flags: u32,
    pub _pad: [u8; 4],
}

/// `ObSamUser.flags` bit 0: create the account as an administrator.
pub const SAM_USER_FLAG_ADMIN: u32 = 1;
/// `ObSamUser.flags` bit 1 (`SamSetUser`): apply the administrator bit.
pub const SAM_USER_SET_ADMIN: u32 = 2;
/// `ObSamUser.flags` bit 2 (`SamSetUser`): replace the password.
pub const SAM_USER_SET_PASSWORD: u32 = 4;

/// SAM entry flags returned by `ObInfoClass::SamUsers`.
pub const SAM_FLAG_ADMIN: u32 = 1;
pub const SAM_FLAG_DISABLED: u32 = 2;
pub const SAM_FLAG_LOCKED: u32 = 4;

/// One local account returned by `ObInfoClass::SamUsers` (NT `NET USER`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObSamUserInfo {
    pub username: [u8; 32],
    pub full_name: [u8; 48],
    pub sid: [u8; 40],
    pub flags: u32,
    pub sid_len: u8,
    pub _pad: [u8; 3],
}

/// NT security metadata for one file/directory (RAX=62, class=50).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObFileSecurity {
    pub security_id: u32,
    pub owner_len: u8,
    pub group_len: u8,
    /// bit0: default descriptor; bit1: DACL present.
    pub flags: u16,
    pub owner: [u8; 40],
    pub group: [u8; 40],
}

/// ObEnumEntry — ABI-compatible with kernel's ObEnumEntry (RAX=64).
/// Backward compatible: first 44 bytes same as v0.44, new fields mode+size at end.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObEnumEntry {
    pub id: u64,
    pub obj_type: u32,
    pub name: [u8; 32],
    pub mode: u16,
    pub _pad: [u8; 2],
    pub size: u32,
}

impl ObEnumEntry {
    pub const EMPTY: ObEnumEntry = ObEnumEntry {
        id: 0,
        obj_type: 0,
        name: [0u8; 32],
        mode: 0,
        _pad: [0u8; 2],
        size: 0,
    };

    pub fn name_str(&self) -> &str {
        let end = self.name.iter().position(|&b| b == 0).unwrap_or(32);
        core::str::from_utf8(&self.name[..end]).unwrap_or("<?>")
    }
}

/// ObProcessInfo — ABI-compatible with kernel's ObProcessInfo (RAX=62, class=3).
/// Layout: u32 + u32 + u8 + 3pad + u32 + u8 + 2pad = 20 bytes.
#[repr(C)]
pub struct ObProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub priority: u8,
    _align1: [u8; 3],
    pub thread_count: u32,
    pub state: u8,
    _align2: [u8; 2],
}

impl ObProcessInfo {
    pub fn state_str(&self) -> &'static str {
        match self.state {
            0 => "Ready",
            1 => "Running",
            2 => "Blocked",
            3 => "Terminated",
            _ => "?",
        }
    }

    pub fn priority_str(&self) -> &'static str {
        match self.priority {
            0 => "HIGH",
            1 => "ABOVE_NORMAL",
            2 => "NORMAL",
            3 => "IDLE",
            _ => "?",
        }
    }
}

/// Query per-CPU stats via an fd opened on `\Global\Info\CpuInfo`.
pub fn sys_ob_query_cpu_stats(fd: u8, buf: &mut [u8]) -> Result<usize, i64> {
    sys_ob_query_info(fd, ObInfoClass::CpuStats, buf)
}

/// Query the global work-stealing counters via an fd opened on
/// `\Global\Info\CpuInfo` (same key as `CpuStats`). Writes one [`SmpStats`].
pub fn sys_ob_query_smp_stats(fd: u8, buf: &mut [u8]) -> Result<usize, i64> {
    sys_ob_query_info(fd, ObInfoClass::SmpStats, buf)
}

/// Query the global thread snapshot via an fd opened on `\Global\Info\Threads`.
pub fn sys_ob_query_thread_stats(fd: u8, buf: &mut [u8]) -> Result<usize, i64> {
    sys_ob_query_info(fd, ObInfoClass::ThreadStats, buf)
}

/// Query the coherent process/thread snapshot via an fd opened on
/// `\Global\Info\Processes`.
pub fn sys_ob_query_process_snapshot(fd: u8, buf: &mut [u8]) -> Result<usize, i64> {
    sys_ob_query_info(fd, ObInfoClass::ProcessSnapshot, buf)
}

/// Open `\Global\Info\Processes` ready for a `ProcessSnapshot` query.
pub fn ob_open_processes() -> Result<u8, i64> {
    sys_ob_open("\\Global\\Info\\Processes", ob_access::READ)
}

/// Open `\Global\Info\CpuInfo` ready for a `CpuStats` query.
pub fn ob_open_cpu_info() -> Result<u8, i64> {
    sys_ob_open("\\Global\\Info\\CpuInfo", ob_access::READ)
}

/// Open `\Global\Info\Threads` ready for a `ThreadStats` query.
pub fn ob_open_threads() -> Result<u8, i64> {
    sys_ob_open("\\Global\\Info\\Threads", ob_access::READ)
}

/// sys_ob_open (RAX=40): open an Ob namespace object.
pub fn sys_ob_open(path: &str, access_mask: u32) -> Result<u8, i64> {
    let bytes = path.as_bytes();
    if bytes.len() >= 255 { return Err(EINVAL); }
    let mut buf = [0u8; 256];
    buf[..bytes.len()].copy_from_slice(bytes);
    let ptr = buf.as_ptr() as u64;
    let r = unsafe { ob_syscall_2!(40, ptr, access_mask as u64) };
    ret(r).map(|v| v as u8)
}

/// sys_ob_create (RAX=41): create an object.
pub fn sys_ob_create(path: &str, obj_type: u32, fds_out: Option<&mut [u64; 2]>, attrs: u64) -> Result<u8, i64> {
    let bytes = path.as_bytes();
    if bytes.len() >= 255 { return Err(EINVAL); }
    let mut buf = [0u8; 256];
    buf[..bytes.len()].copy_from_slice(bytes);
    let ptr = buf.as_ptr() as u64;
    let fds_ptr = match fds_out {
        Some(f) => f.as_mut_ptr() as u64,
        None => 0u64,
    };
    let r = unsafe { ob_syscall_4!(41, ptr, obj_type as u64, fds_ptr, attrs) };
    ret(r).map(|v| v as u8)
}

/// sys_ob_query_info (RAX=62): query metadata for an object by fd.
pub fn sys_ob_query_info(fd: u8, info_class: ObInfoClass, buf: &mut [u8]) -> Result<usize, i64> {
    let ptr = buf.as_mut_ptr() as u64;
    let len = buf.len() as u64;
    let r = unsafe { ob_syscall_4!(42, fd as u64, info_class as u64, ptr, len) };
    ret(r).map(|v| v as usize)
}

/// sys_ob_set_info (RAX=63): set metadata for an object by fd, returning the
/// raw non-negative RAX value (used by operations such as DisplayMapBuffer that
/// return a value rather than a status).
pub fn sys_ob_set_info_raw(fd: u8, info_class: ObSetInfoClass, buf: &[u8]) -> Result<i64, i64> {
    let ptr = if buf.is_empty() { 0 } else { buf.as_ptr() as u64 };
    let len = buf.len() as u64;
    let r = unsafe { ob_syscall_4!(43, fd as u64, info_class as u32 as u64, ptr, len) };
    if r < 0 { Err(r) } else { Ok(r) }
}

/// sys_ob_set_info (RAX=63): set metadata for an object by fd.
pub fn sys_ob_set_info(fd: u8, info_class: ObSetInfoClass, buf: &[u8]) -> Result<(), i64> {
    sys_ob_set_info_raw(fd, info_class, buf).map(|_| ())
}

/// Query NT security metadata (owner/group/security_id) for a file or
/// directory handle. Returns `FileSecurity` (class 50).
pub fn ob_query_file_security(fd: u8) -> Result<ObFileSecurity, i64> {
    let mut info = ObFileSecurity {
        security_id: 0,
        owner_len: 0,
        group_len: 0,
        flags: 0,
        owner: [0u8; 40],
        group: [0u8; 40],
    };
    let len = core::mem::size_of::<ObFileSecurity>();
    let buf = unsafe {
        core::slice::from_raw_parts_mut(&mut info as *mut ObFileSecurity as *mut u8, len)
    };
    sys_ob_query_info(fd, ObInfoClass::FileSecurity, buf)?;
    Ok(info)
}

/// Query the calling process token (SID, groups, session, integrity).
pub fn ob_query_token_info() -> Result<ObTokenInfo, i64> {
    let fd = sys_ob_open("\\Global\\Info\\Process", ob_access::READ)?;
    let mut info = ObTokenInfo {
        sid_len: 0,
        group_count: 0,
        is_admin: 0,
        integrity: 0,
        session_id: 0,
        sid: [0u8; 40],
        groups: [[0u8; 40]; 8],
        group_lens: [0u8; 8],
    };
    let len = core::mem::size_of::<ObTokenInfo>();
    let buf = unsafe {
        core::slice::from_raw_parts_mut(&mut info as *mut ObTokenInfo as *mut u8, len)
    };
    let r = sys_ob_query_info(fd, ObInfoClass::TokenInfo, buf);
    let _ = sys_close(fd);
    r.map(|_| info)
}

/// Create a login session. The kernel assigns the next session id and returns
/// a handle to `\Session\{id}`.
pub fn ob_create_session() -> Result<u8, i64> {
    sys_ob_create("\\Session", ob_type::SESSION, None, 0xFF)
}

/// Authenticate `username`/`password` against SAM and bind the issued token to
/// the session handle.
pub fn ob_session_logon(fd: u8, username: &str, password: &str) -> Result<(), i64> {
    let mut creds = ObSessionCredentials {
        username: [0u8; 32],
        password: [0u8; 64],
    };
    let u = username.as_bytes();
    let ul = u.len().min(31);
    creds.username[..ul].copy_from_slice(&u[..ul]);
    let p = password.as_bytes();
    let pl = p.len().min(63);
    creds.password[..pl].copy_from_slice(&p[..pl]);
    let bytes = unsafe {
        core::slice::from_raw_parts(
            &creds as *const ObSessionCredentials as *const u8,
            core::mem::size_of::<ObSessionCredentials>(),
        )
    };
    sys_ob_set_info(fd, ObSetInfoClass::SessionLogon, bytes)
}

/// Drop the session token and invalidate every token issued for the session.
pub fn ob_session_logoff(fd: u8) -> Result<(), i64> {
    sys_ob_set_info(fd, ObSetInfoClass::SessionLogoff, &[])
}

/// Re-authenticate the session user and unlock the session.
pub fn ob_session_unlock(fd: u8, password: &str) -> Result<(), i64> {
    let mut creds = ObSessionCredentials {
        username: [0u8; 32],
        password: [0u8; 64],
    };
    let p = password.as_bytes();
    let pl = p.len().min(63);
    creds.password[..pl].copy_from_slice(&p[..pl]);
    let bytes = unsafe {
        core::slice::from_raw_parts(
            &creds as *const ObSessionCredentials as *const u8,
            core::mem::size_of::<ObSessionCredentials>(),
        )
    };
    sys_ob_set_info(fd, ObSetInfoClass::SessionUnlock, bytes)
}

/// Open the SAM object used to manage local accounts.
pub fn ob_open_sam() -> Result<u8, i64> {
    sys_ob_open("\\Security\\Sam", ob_access::READ)
}

fn sam_payload(username: &str, password: &[u8], flags: u32) -> Result<ObSamUser, i64> {
    let user = username.as_bytes();
    if user.is_empty() || user.len() >= 32 || password.len() > 64 {
        return Err(EINVAL);
    }
    let mut payload = ObSamUser {
        username: [0u8; 32],
        password: [0u8; 64],
        flags,
        _pad: [0u8; 4],
    };
    payload.username[..user.len()].copy_from_slice(user);
    payload.password[..password.len()].copy_from_slice(password);
    Ok(payload)
}

fn sam_send(payload: &ObSamUser, class: ObSetInfoClass) -> Result<(), i64> {
    let bytes = unsafe {
        core::slice::from_raw_parts(
            payload as *const ObSamUser as *const u8,
            core::mem::size_of::<ObSamUser>(),
        )
    };
    let fd = ob_open_sam()?;
    let result = sys_ob_set_info(fd, class, bytes);
    let _ = sys_close(fd);
    result
}

/// Create a local SAM account (NT `NET USER <user> /ADD [/ADMIN]`).
///
/// The kernel requires an administrator token and returns `EPERM` otherwise.
/// The password is copied into the fixed-size `ObSamUser` payload and hashed by
/// the kernel; it is never stored in plaintext.
pub fn ob_sam_create_user(username: &str, password: &[u8], is_admin: bool) -> Result<(), i64> {
    if password.is_empty() {
        return Err(EINVAL);
    }
    let flags = if is_admin { SAM_USER_FLAG_ADMIN } else { 0 };
    let payload = sam_payload(username, password, flags)?;
    sam_send(&payload, ObSetInfoClass::SamCreateUser)
}

/// Delete a local SAM account (NT `NET USER <user> /DELETE`).
pub fn ob_sam_delete_user(username: &str) -> Result<(), i64> {
    let payload = sam_payload(username, &[], 0)?;
    sam_send(&payload, ObSetInfoClass::SamDeleteUser)
}

/// Modify a local SAM account: optionally set a new password and/or change the
/// administrator bit (NT `NET USER <user> [<password>] [/ADMIN|/STANDARD]`).
pub fn ob_sam_set_user(
    username: &str,
    password: Option<&[u8]>,
    is_admin: Option<bool>,
) -> Result<(), i64> {
    let mut flags = 0;
    if password.is_some() {
        flags |= SAM_USER_SET_PASSWORD;
    }
    if let Some(admin) = is_admin {
        flags |= SAM_USER_SET_ADMIN;
        if admin {
            flags |= SAM_USER_FLAG_ADMIN;
        }
    }
    if flags & (SAM_USER_SET_ADMIN | SAM_USER_SET_PASSWORD) == 0 {
        return Err(EINVAL);
    }
    let payload = sam_payload(username, password.unwrap_or(&[]), flags)?;
    sam_send(&payload, ObSetInfoClass::SamSetUser)
}

/// List local SAM accounts (NT `NET USER`). Returns the number written; pass a
/// buffer of at least 64 entries to see every account (`MAX_SAM_ENTRIES`).
pub fn ob_sam_list_users(out: &mut [ObSamUserInfo]) -> Result<usize, i64> {
    let bytes = unsafe {
        core::slice::from_raw_parts_mut(
            out.as_mut_ptr() as *mut u8,
            out.len() * core::mem::size_of::<ObSamUserInfo>(),
        )
    };
    let fd = ob_open_sam()?;
    let result = sys_ob_query_info(fd, ObInfoClass::SamUsers, bytes);
    let _ = sys_close(fd);
    result.map(|written| written / core::mem::size_of::<ObSamUserInfo>())
}

/// Flush a file handle's dirty data to the device (NT `FlushFileBuffers`).
/// The handle must have write access.
pub fn ob_flush_file(fd: u8) -> Result<(), i64> {
    sys_ob_set_info(fd, ObSetInfoClass::FlushFile, &[])
}

/// Query session metadata (state, identity, process count).
pub fn ob_query_session_info(fd: u8) -> Result<ObSessionInfo, i64> {    let mut info = ObSessionInfo {
        session_id: 0,
        process_count: 0,
        login_tick: 0,
        state: 0,
        vt_num: 0,
        is_admin: 0,
        user_sid_len: 0,
        user_sid: [0u8; 40],
        username: [0u8; 32],
    };
    let len = core::mem::size_of::<ObSessionInfo>();
    let buf = unsafe {
        core::slice::from_raw_parts_mut(&mut info as *mut ObSessionInfo as *mut u8, len)
    };
    sys_ob_query_info(fd, ObInfoClass::SessionInfo, buf).map(|_| info)
}

/// Spawn `path` with the identity of an authenticated session.
///
/// `session_fd` must be a session handle in the caller, and the session must be
/// `Active` (the kernel rejects the combination with the default-user flag).
pub fn ob_spawn_in_session(path: &str, session_fd: u8) -> Result<u8, i64> {
    let attrs = 0xFFu64
        | (0xFFu64 << 8)
        | (0xFFu64 << 16)
        | (1u64 << 33)
        | ((session_fd as u64) << 40);
    sys_ob_create(path, ob_type::PROCESS, None, attrs)
}

/// sys_ob_enum (RAX=64): enumerate objects in a namespace directory by fd.
pub fn sys_ob_enum(dir_fd: u8, entries: &mut [ObEnumEntry]) -> Result<usize, i64> {
    let ptr = entries.as_mut_ptr() as *mut u8 as u64;
    let max = entries.len() as u64;
    let r = unsafe { ob_syscall_3!(44, dir_fd as u64, ptr, max) };
    ret(r).map(|v| v as usize)
}

/// sys_ob_wait (RAX=45): wait on an Ob object (process, thread).
/// Waits indefinitely for the object to be signaled (e.g. process/thread
/// exit). Passes `timeout_ms = 0` explicitly in `R8`; returns 0 on success,
/// negative on error.
pub fn sys_ob_wait(fd: u8) -> Result<(), i64> {
    let handles = [fd as u64];
    let fd_ptr = handles.as_ptr() as u64;
    let r = unsafe { ob_syscall_4!(45, 1u64, fd_ptr, 0u64, 0u64) };
    if r < 0 { Err(r) } else { Ok(()) }
}

/// Result of [`ob_terminate_and_reap`]. A timeout is never conflated with a
/// confirmed stop; callers must keep the handle open and retry until success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminateReapError {
    /// ProcessTerminate failed (e.g. access denied or unsupported).
    Terminate(i64),
    /// Terminate succeeded but the bounded wait timed out; child may run.
    Timeout,
    /// The wait itself failed with an unexpected syscall error.
    Wait(i64),
}

/// Request termination and wait (bounded) for confirmed stop. Does not close
/// the handle; callers close it only after `Ok(())`. Exit status/NoEnt from
/// ProcessTerminate is tolerated only when the wait confirms the object is
/// already signaled.
pub fn ob_terminate_and_reap(fd: u8, timeout_ms: u64) -> Result<(), TerminateReapError> {
    // A bounded wait is mandatory: timeout_ms == 0 means "indefinite" in the
    // wait syscall and would block cleanup forever.
    if timeout_ms == 0 {
        return Err(TerminateReapError::Wait(crate::syscall::EINVAL));
    }
    let term = sys_ob_set_info(fd, ObSetInfoClass::ProcessTerminate, &[]);
    match sys_ob_wait_timeout(fd, timeout_ms) {
        Ok(()) => Ok(()),
        Err(e) if e == crate::syscall::ETIMEDOUT => match term {
            Ok(()) => Err(TerminateReapError::Timeout),
            Err(te) => Err(TerminateReapError::Terminate(te)),
        },
        Err(e) => Err(TerminateReapError::Wait(e)),
    }
}

/// sys_ob_wait with a finite timeout (milliseconds; 0 = indefinite).
/// On expiry the call returns `Err(ETIMEDOUT)` (`-17`); a `Ok(())` means the
/// object was actually ready.
pub fn sys_ob_wait_timeout(fd: u8, timeout_ms: u64) -> Result<(), i64> {
    let handles = [fd as u64];
    let fd_ptr = handles.as_ptr() as u64;
    let r = unsafe { ob_syscall_4!(45, 1u64, fd_ptr, 0u64, timeout_ms) };
    if r < 0 { Err(r) } else { Ok(()) }
}

/// Publish a suspended process's initial thread (`Suspended -> Ready`).
/// `ObCreate(Process)` returns with the child suspended until `ObWait` or this
/// explicit activation, so a parent can set up all pipeline stages/handles and
/// then start every stage concurrently. Idempotent; a no-op for an already
/// running or finished process.
pub fn ob_activate_process(fd: u8) -> Result<(), i64> {
    sys_ob_set_info(fd, ObSetInfoClass::ProcessActivate, &[])
}

/// sys_ob_wait with **write intent** (`wait_type = 2`, milliseconds; 0 =
/// indefinite): blocks until the TCP socket has space in its send buffer, the
/// connection changes state, or the timeout expires (`Err(ETIMEDOUT)`).
///
/// Use it instead of `sys_ob_wait_timeout` when a send returned `EAGAIN`
/// because the 16 KiB send buffer is full. `SocketSend` reports that case as
/// `EAGAIN`, not as an I/O error.
pub fn sys_ob_wait_write_timeout(fd: u8, timeout_ms: u64) -> Result<(), i64> {
    let handles = [fd as u64];
    let fd_ptr = handles.as_ptr() as u64;
    let r = unsafe { ob_syscall_4!(45, 1u64, fd_ptr, 2u64, timeout_ms) };
    if r < 0 { Err(r) } else { Ok(()) }
}

/// ob_thread_create: create a thread in the current process via ob_create(Thread).
/// `path` = Ob namespace path (e.g. "\\WorkerThread")
/// `entry` = entry point address for the new thread
/// Returns fd on success.
pub fn ob_thread_create(path: &str, entry: u64) -> Result<u8, i64> {
    sys_ob_create(path, ob_type::THREAD, None, entry)
}

/// ob_thread_join: wait for a thread to exit via ob_wait(Thread).
/// `thread_fd` = fd from ob_thread_create.
pub fn ob_thread_join(thread_fd: u8) -> Result<(), i64> {
    sys_ob_wait(thread_fd)
}

/// ob_set_thread_priority: set scheduling priority for a thread via ob_set_info.
/// `thread_fd` = fd from ob_thread_create (or ob_open on a Thread object).
/// `priority` = 0 (HIGH) .. 3 (IDLE).
pub fn ob_set_thread_priority(thread_fd: u8, priority: u8) -> Result<(), i64> {
    if priority > 3 { return Err(EINVAL); }
    let p = [priority as u32];
    let buf = unsafe { core::slice::from_raw_parts(p.as_ptr() as *const u8, 4) };
    sys_ob_set_info(thread_fd, ObSetInfoClass::ThreadPriority, buf)
}

/// sys_ob_destroy (RAX=66): destroy/delete an object by fd.
/// Removes namespace objects (directories, pipes, etc.) from Ob namespace.
/// For files, use ob_file_delete() instead.
pub fn sys_ob_destroy(fd: u8) -> Result<(), i64> {
    let r = unsafe { ob_syscall_2!(46, fd as u64, 0u64) };
    if r < 0 { Err(r) } else { Ok(()) }
}

/// Query the active power plan (index, count, policies and name) (#62).
pub fn ob_power_plan_info() -> Result<PowerPlanInfo, i64> {
    let fd = sys_ob_open("\\System\\PowerManager", ob_access::READ)?;
    let mut info = PowerPlanInfo::default();
    let bytes = unsafe {
        core::slice::from_raw_parts_mut(
            &mut info as *mut PowerPlanInfo as *mut u8,
            core::mem::size_of::<PowerPlanInfo>(),
        )
    };
    let result = sys_ob_query_info(fd, ObInfoClass::PowerPlanInfo, bytes);
    let _ = sys_close(fd);
    result.map(|_| info)
}

/// Switch the active power plan (0 = Balanced, 1 = Performance, 2 = PowerSaver)
/// and persist it in the Registry (#62).
pub fn ob_power_set_plan(index: u32) -> Result<(), i64> {
    let fd = sys_ob_open("\\System\\PowerManager", ob_access::WRITE)?;
    let result = sys_ob_set_info(fd, ObSetInfoClass::PowerSetPlan, &index.to_le_bytes());
    let _ = sys_close(fd);
    result
}

/// Set one policy of the active plan and persist it in the Registry (#62).
///
/// Policy ids are the `POWER_POLICY_*` constants.
pub fn ob_power_set_policy(policy_id: u32, value: u32) -> Result<(), i64> {
    let fd = sys_ob_open("\\System\\PowerManager", ob_access::WRITE)?;
    let update = PowerPolicyUpdate { policy_id, value };
    let bytes = unsafe {
        core::slice::from_raw_parts(
            &update as *const PowerPolicyUpdate as *const u8,
            core::mem::size_of::<PowerPolicyUpdate>(),
        )
    };
    let result = sys_ob_set_info(fd, ObSetInfoClass::PowerSetPolicy, bytes);
    let _ = sys_close(fd);
    result
}

/// Open the PowerManager object and perform a shutdown.
///
/// The kernel shutdown path never returns. If the open/set fails, exit with an
/// error instead of spinning: a persistent loop would leave the shell blocked
/// waiting on this child forever.
pub fn ob_power_shutdown() -> ! {
    if let Ok(fd) = sys_ob_open("\\System\\PowerManager", ob_access::WRITE) {
        let _ = sys_ob_set_info(fd, ObSetInfoClass::PowerShutdown, &[]);
        let _ = sys_close(fd);
    }
    crate::syscall::sys_exit(1)
}

/// Open the PowerManager object and perform a reboot.
///
/// See [`ob_power_shutdown`] for the error path.
pub fn ob_power_reboot() -> ! {
    if let Ok(fd) = sys_ob_open("\\System\\PowerManager", ob_access::WRITE) {
        let _ = sys_ob_set_info(fd, ObSetInfoClass::PowerReboot, &[]);
        let _ = sys_close(fd);
    }
    crate::syscall::sys_exit(1)
}

// Service Manager syscall (RAX=77)
pub const SERVICE_CONTROL_START: u32 = 0;
pub const SERVICE_CONTROL_STOP: u32 = 1;
pub const SERVICE_CONTROL_RESTART: u32 = 2;
pub const SERVICE_CONTROL_QUERY_STATUS: u32 = 3;
pub const SERVICE_CONTROL_SET_CONFIG: u32 = 4;

pub fn sys_ob_service(fd: u8, control: u32, buf: &mut [u8]) -> Result<usize, i64> {
    let buf_ptr = buf.as_mut_ptr() as u64;
    let buf_len = buf.len() as u64;
    let r = unsafe { ob_syscall_4!(47, fd as u64, control as u64, buf_ptr, buf_len) };
    if r < 0 { Err(r as i64) } else { Ok(r as usize) }
}

// ── Snapshots (RAX=48) ──────────────────────────────────────────────

pub mod snapshot_op {
    pub const CREATE: u32 = 0;
    pub const RESTORE: u32 = 1;
    pub const LIST: u32 = 2;
    pub const PURGE: u32 = 3;
    pub const DELETE: u32 = 4;
    pub const EXTRACT: u32 = 5;
}

/// ABI-stable snapshot entry returned by `LIST` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SnapshotEntry {
    pub id: u64,
    pub root_lba: u64,
    pub timestamp: u64,
}

pub fn sys_ob_snapshot_create(fd: u8) -> Result<u64, i64> {
    let r = unsafe { ob_syscall_4!(48, fd as u64, snapshot_op::CREATE as u64, 0u64, 0u64) };
    ret(r)
}

pub fn sys_ob_snapshot_purge(fd: u8) -> Result<(), i64> {
    let r = unsafe { ob_syscall_4!(48, fd as u64, snapshot_op::PURGE as u64, 0u64, 0u64) };
    ret_unit(r)
}

pub fn sys_ob_snapshot_list(fd: u8, buf: &mut [u8]) -> Result<usize, i64> {
    let r = unsafe { ob_syscall_4!(48, fd as u64, snapshot_op::LIST as u64, buf.as_mut_ptr() as u64, buf.len() as u64) };
    ret(r).map(|n| n as usize)
}

pub fn sys_ob_snapshot_restore(fd: u8, id: u64) -> Result<(), i64> {
    let r = unsafe { ob_syscall_4!(48, fd as u64, snapshot_op::RESTORE as u64, &id as *const u64 as u64, 8u64) };
    ret_unit(r)
}

pub fn sys_ob_snapshot_delete(fd: u8, id: u64) -> Result<(), i64> {
    let r = unsafe { ob_syscall_4!(48, fd as u64, snapshot_op::DELETE as u64, &id as *const u64 as u64, 8u64) };
    ret_unit(r)
}

/// Copiar `src` (tal como estaba en el snapshot `id`) a `dst` (árbol actual).
pub fn sys_ob_snapshot_extract(fd: u8, id: u64, src: &str, dst: &str) -> Result<u64, i64> {
    let sb = src.as_bytes();
    let db = dst.as_bytes();
    if sb.len() > 255 || db.len() > 255 { return Err(EINVAL); }
    let mut buf = [0u8; 16 + 255 + 255];
    buf[0..8].copy_from_slice(&id.to_le_bytes());
    buf[8..12].copy_from_slice(&(sb.len() as u32).to_le_bytes());
    buf[12..16].copy_from_slice(&(db.len() as u32).to_le_bytes());
    buf[16..16 + sb.len()].copy_from_slice(sb);
    buf[16 + sb.len()..16 + sb.len() + db.len()].copy_from_slice(db);
    let total = 16 + sb.len() + db.len();
    let r = unsafe { ob_syscall_4!(48, fd as u64, snapshot_op::EXTRACT as u64, buf.as_ptr() as u64, total as u64) };
    ret(r)
}

