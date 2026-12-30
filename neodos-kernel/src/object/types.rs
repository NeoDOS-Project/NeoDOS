use alloc::string::String;

pub const OB_NAME_LEN: usize = 128;

pub type ObId = u64;

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObType {
    Unknown = 0,
    Process = 1,
    Driver = 2,
    Device = 3,
    Pipe = 4,
    EventBus = 5,
    BlockDevice = 6,
    Filesystem = 7,
    MemoryRegion = 8,
    Symlink = 9,
    MountPoint = 10,
    Directory = 11,
    Key = 12,
    Event = 13,
    Semaphore = 14,
    Timer = 15,
    Thread = 16,
    Section = 17,
    Socket = 18,
    Session = 19,
    Service = 20,
    PowerManager = 21,
    KeyboardDevice = 22,
    /// Security Accounts Manager object (`\Global\Security\Sam`). Account
    /// creation is an admin-only `ObSetInfo` operation.
    Sam = 23,
    /// Singleton user-mode display/framebuffer device (`\Device\Display`, #465).
    Display = 24,
    /// Kernel-created mouse input device (`\Device\Mouse`).
    Mouse = 25,
    /// Kernel-created bitmap font resource (`\Font\<name>`).
    Font = 26,
}

impl ObType {
    pub fn to_str(self) -> &'static str {
        match self {
            ObType::Unknown => "UNKNOWN",
            ObType::Process => "PROCESS",
            ObType::Driver => "DRIVER",
            ObType::Device => "DEVICE",
            ObType::Pipe => "PIPE",
            ObType::EventBus => "EVENTBUS",
            ObType::BlockDevice => "BLOCKDEV",
            ObType::Filesystem => "FILESYSTEM",
            ObType::MemoryRegion => "MEMREGION",
            ObType::Symlink => "SYMLINK",
            ObType::MountPoint => "MOUNTPOINT",
            ObType::Directory => "DIRECTORY",
            ObType::Key => "REGKEY",
            ObType::Event => "EVENT",
            ObType::Semaphore => "SEMAPHORE",
            ObType::Timer => "TIMER",
            ObType::Thread => "THREAD",
            ObType::Section => "SECTION",
            ObType::Socket => "SOCKET",
            ObType::Session => "SESSION",
            ObType::Service => "SERVICE",
            ObType::PowerManager => "POWERMANAGER",
            ObType::KeyboardDevice => "KEYBOARD",
            ObType::Sam => "SAM",
            ObType::Display => "DISPLAY",
            ObType::Mouse => "MOUSE",
            ObType::Font => "FONT",
        }
    }
}

/// Error codes for Object Manager operations.
#[repr(i64)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObError {
    Success = 0,
    NotFound = -1,
    AlreadyExists = -2,
    InvalidParam = -3,
    RefCountHeld = -4,
    OutOfMemory = -5,
    AccessDenied = -6,
    NotSupported = -7,
    InvalidType = -8,
    TableFull = -9,
}

impl ObError {
    pub fn to_str(self) -> &'static str {
        match self {
            ObError::Success => "SUCCESS",
            ObError::NotFound => "NOT_FOUND",
            ObError::AlreadyExists => "ALREADY_EXISTS",
            ObError::InvalidParam => "INVALID_PARAM",
            ObError::RefCountHeld => "REFCOUNT_HELD",
            ObError::OutOfMemory => "OUT_OF_MEMORY",
            ObError::AccessDenied => "ACCESS_DENIED",
            ObError::NotSupported => "NOT_SUPPORTED",
            ObError::InvalidType => "INVALID_TYPE",
            ObError::TableFull => "TABLE_FULL",
        }
    }

    pub fn as_err_code(self) -> i64 {
        self as i64
    }
}

/// Snapshot of an object for enumeration (no borrow on the table).
#[derive(Debug, Clone)]
pub struct ObObjectSnapshot {
    pub id: ObId,
    pub obj_type: ObType,
    pub name: String,
    pub refcount: u32,
    pub flags: u32,
    pub native_id: u64,
}

// ═══════════════════════════════════════════════════════════════════════
// OB-012: ObQueryInfo — Info Classes
// ═══════════════════════════════════════════════════════════════════════

/// Info classes for sys_ob_query_info (RAX=42).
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
    PowerState = 32,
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
    /// #358: query whether a graceful shutdown has been requested for the
    /// caller's service. Returns a single byte: 0 = normal, 1 = shutdown
    /// requested. Read on the caller's own Process object.
    ProcessShutdownState = 42,
    /// Accept a completed incoming connection from a listening TCP socket.
    /// The 4-byte output buffer receives the new connection's object handle
    /// (u32) as a direct fd. Returns `Again` (EAGAIN) when no connection is
    /// pending. Read on the listener's Socket object.
    SocketAccept = 43,
    /// Read raw keyboard events for the caller's VT (#466).
    /// in: `{ count: u32, timeout_ms: u32 }`; out: `count` × `KeyEvent`.
    KeyboardRead = 44,
    /// Non-blocking raw keyboard event poll (#466). out: `KeyEvent` array.
    KeyboardPoll = 45,
    /// Monotonic system uptime: `{ uptime_ms: u64, tick_hz: u32, _pad: u32 }`
    /// (16 bytes). Never decreases; SMP-safe (single BSP tick source) (#467).
    Uptime = 46,
    /// High-resolution monotonic time: `{ tsc: u64, tsc_khz: u32, _pad: u32 }`
    /// (16 bytes), from the calibrated TSC (#467).
    HighResTime = 47,
    /// Fill the buffer with CSPRNG bytes (`\Device\Random`). The whole buffer
    /// is written; the return value is the byte count (#712/M8).
    Random = 48,
    /// Random source capabilities: `SysRandomCaps` (4 bytes) (#712/M8).
    RandomCaps = 49,
    /// NT security descriptor metadata for a file/directory (owner/group).
    FileSecurity = 50,
    /// Current process token: SID, groups, session and integrity.
    TokenInfo = 51,
    /// Login session state, identity and process count (#37).
    SessionInfo = 52,
    /// Local SAM accounts (`ObSamUserInfo[]`) for `NET USER` listing.
    SamUsers = 53,
    /// Active power plan: index, count, policies and name (#62).
    PowerPlanInfo = 54,
    /// FSCK report with data verification (`fsck --deep`): same
    /// `FsckStatsRaw` payload as `FsckStatus`, but reads file content and
    /// compares the stored CRC32 (#758).
    FsckStatusDeep = 55,
    /// Extended attributes (#80). Payload: `u8 op` (0 = get, 1 = list),
    /// then the xattr name for `get`. Returns the value / NUL-separated names.
    Xattr = 56,
    /// Async VFS completion (#82). Payload: `u64 request_id`. Writes
    /// `{id u64, status i32, bytes u32}` followed by read data.
    IoCompletion = 57,
    /// Storage read model (#493/#494): disk entries.
    StorageDisks = 58,
    /// Storage partitions. Input: `u32 disk`; output: partition entries.
    StoragePartitions = 59,
    /// Mounted volumes (letter, fs type, label, total sectors).
    StorageVolumes = 60,
    /// Mount table projection (letter, fs type, device path).
    StorageMounts = 61,
    // 62 is reserved for a process exit-code query (not yet defined).
    /// Boot splash state on `\Global\Info\VtInfo` (Key native_id 11).
    /// One output byte: 1 while the bootloader splash owns the framebuffer,
    /// 0 once it has been dismissed (or was never shown). Read-only query;
    /// requires a READ handle (#1146).
    BootSplash = 63,
    /// Full timezone configuration + current effective offset/DST state on
    /// `\Global\Info\DateTime` (Key native_id 5). Payload: `SysTimeZoneInfo`
    /// (84 bytes). Read-only; the legacy `TimeZone=40` and `LocalDateTime=41`
    /// classes remain unchanged.
    TimeZoneInfo = 64,
    /// User-mode display/framebuffer info (#465): 32-byte `DisplayInfo`.
    DisplayInfo = 65,
    /// Non-blocking relative mouse event poll: out array of 16-byte `MouseEvent`.
    MousePoll = 66,
    /// Font metrics (`FontMetricsInfo`, 24 bytes) — `\Font\<name>`.
    FontMetrics = 67,
    /// Font glyph lookup (`FontGlyphQuery` in -> `FontGlyphResult` + bitmap).
    FontGlyph = 68,
}

/// Info classes for sys_ob_set_info (RAX=43).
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
    /// Pin a socket to a NIC for send-interface selection (u32 LE nic_id).
    SocketBindNic = 29,
    ServiceStart = 33,
    ServiceStop = 34,
    ServiceRestart = 35,
    ServiceSetConfig = 36,
    PowerShutdown = 37,
    PowerReboot = 38,
    FsckRepair = 39,
    /// Switch the active power plan (u32 index; Balanced=0, Performance=1,
    /// PowerSaver=2). Persisted under `CurrentControlSet\Control\Power` (#62).
    PowerSetPlan = 41,
    /// Set one policy of the active plan (`ObPowerPolicyUpdate` payload).
    PowerSetPolicy = 42,
    KeyboardSetLayout = 43,
    KeyboardSetRepeatDelay = 44,
    KeyboardSetRepeatRate = 45,
    KeyboardSetLeds = 46,
    KeyboardSetModifier = 47,
    SetHostname = 49,
    /// Set the system (RTC) clock from a `SysDateTime` payload. Admin-only.
    DateTime = 50,
    /// Mark the target process object as the foreground process of the caller's
    /// VT, i.e. the Ctrl+C target. Declared explicitly by the interactive shell
    /// for the child it is about to wait on; ignored for other callers.
    SetForegroundProcess = 51,
    /// Reposition a file handle: i64 LE offset + u8 whence (0 set, 1 cur, 2 end).
    FileSeek = 52,
    /// Toggle raw keyboard mode for the caller's VT (#466). 1 byte: 0 = cooked,
    /// 1 = raw. Idempotent; cleared when the VT's foreground process exits.
    KeyboardSetRawMode = 55,
    /// Authenticate `ObSessionCredentials` against SAM and bind the issued
    /// token to the session (#37/#40).
    SessionLogon = 56,
    /// Lock an active session (`Active -> Locked`).
    SessionLock = 57,
    /// Log off a session: drop the token and invalidate issued copies (#39).
    SessionLogoff = 58,
    /// Unlock a locked session by re-authenticating its user (#38).
    SessionUnlock = 59,
    /// Create a SAM account (`ObSamUser` payload). Admin-only; targets the
    /// `\Security\Sam` object.
    SamCreateUser = 60,
    /// Delete a SAM account (`ObSamUser` payload, username only). Admin-only.
    SamDeleteUser = 61,
    /// Modify a SAM account: password and/or administrator bit (`ObSamUser`
    /// payload). Admin-only.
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
    /// Queue an async read (#82): `u8 priority`, `u64 offset`, `u32 len`;
    /// returns the request id.
    AsyncRead = 66,
    /// Queue an async write (#82): `u8 priority`, `u64 offset`, `u32 len`,
    /// then the payload; returns the request id.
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
    /// `u32 disk`, `u32 partition`, `u64 size_sectors`. Admin/SYSTEM only.
    StoragePartition = 70,
    /// Dismiss the bootloader splash and reveal the interactive console.
    /// Empty payload; target `\Global\Info\VtInfo`. Used by NeoShell,
    /// NeoLogon and future NeoUI once the interactive UI is ready.
    DismissBootSplash = 71,
    /// Publish a freshly created `Suspended` process's initial thread Ready
    /// (`Suspended -> Ready`). Empty payload; target a Process object. Used by
    /// NeoShell to start all pipeline stages concurrently after setup; also
    /// idempotent (already-active/terminated processes are a no-op success).
    ProcessActivate = 72,
    /// Set the validated timezone configuration (`SysTimeZoneConfig`, 84 bytes)
    /// and persist it to the Registry. Admin-only; targets
    /// `\Global\Info\DateTime` (Key native_id 5).
    TimeZone = 73,
    /// Map a writable display surface into the caller's mmap region (#465).
    /// Payload: 16-byte `DisplayMap`; returns the surface base VA in RAX.
    DisplayMapBuffer = 74,
    /// Present the caller's mapped surface to the framebuffer (#465).
    /// Payload: 24-byte `DisplayPresent`; no-op when the VT is inactive.
    DisplayPresent = 75,
    /// Release the caller's display surface and release its VT (#465).
    DisplayFreeBuffer = 76,
    /// Load a PSF font file from VFS into `\Font\<name>` (admin only).
    FontLoad = 77,
    /// Select the default font object by name from `\Font\` (admin only).
    FontSetDefault = 78,
}

// ═══════════════════════════════════════════════════════════════════════
// OB-014: ObEnum — Directory Entry
// ═══════════════════════════════════════════════════════════════════════

/// ABI-stable entry written by sys_ob_enum (RAX=44).
/// Compatible extension: old code can read id+obj_type+name (first 44 bytes),
/// new code additionally reads mode+size (52 bytes total).
#[repr(C)]
pub struct ObEnumEntry {
    pub id: ObId,
    pub obj_type: u32,
    pub name: [u8; 32],
    pub mode: u16,
    pub _pad: [u8; 2],
    pub size: u32,
}

/// ABI-stable active-plan snapshot written by
/// `ob_query_info(PowerPlanInfo=54)` on `\System\PowerManager` (#62).
///
/// `name` is NUL-padded ASCII. Policy ids: 0 display timeout, 1 sleep timeout,
/// 2 hibernate enabled, 3 CPU policy, 4 lid action, 5 power-button action.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ObPowerPlanInfo {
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObPowerPolicyUpdate {
    pub policy_id: u32,
    pub value: u32,
}
