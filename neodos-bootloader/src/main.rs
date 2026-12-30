#![no_std]
#![no_main]

extern crate alloc;

mod splash;

use uefi::prelude::*;
use uefi::proto::loaded_image::LoadedImage;
use uefi::proto::media::file::{File, FileAttribute, FileMode, FileType};
use uefi::proto::media::fs::SimpleFileSystem;
use uefi::proto::console::gop::{GraphicsOutput, ModeInfo};
use uefi_raw::protocol::console::GraphicsOutputModeInformation;
use uefi::boot::{MemoryType, AllocateType, ScopedProtocol};
use uefi::mem::memory_map::MemoryMap;

use libboot_abi::{
    BootConfig, BootHeader, BootInfo, FramebufferInfo, BOOT_CFG_MAX_SIZE,
    FB_FLAG_SPLASH_ACTIVE, NO_GOP_FALLBACK,
};

/// Project release code (`0x00MMmmPP`), informational only (mirrors
/// `KERNEL_VERSION_CODE` in the kernel). Boot compatibility is enforced by
/// `BOOT_ABI_VERSION` / `BOOTINFO_STRUCT_SIZE`, not by this value.
const RELEASE_VERSION_CODE: u32 = (59) << 8 | 0; // v0.59.0

#[uefi::entry]
fn efi_main() -> Status {
    uefi::helpers::init().expect("Failed to initialize UEFI services");

    log::info!("========================================");
    log::info!("NeoDOS Bootloader v{} (git {})", env!("CARGO_PKG_VERSION"), env!("NEODOS_GIT_REV"));
    log::info!("========================================");

    // 1. Get GOP Framebuffer
    log::info!("[+] Initializing GOP...");
    let (mut fb_info, mut gop) = match init_gop() {
        Some((fb, gop)) => {
            log::info!("[✓] Graphics: {}x{} @ 0x{:x}", fb.width, fb.height, fb.base_address);
            (fb, Some(gop))
        }
        None => {
            log::warn!("[!] GOP unavailable, continuing without framebuffer");
            (NO_GOP_FALLBACK, None)
        }
    };

    // 2. Select the A/B kernel slot (automatic fallback on invalid/missing
    // kernel or exhausted boot attempts).
    log::info!("[+] Selecting kernel boot slot...");
    let (kernel_data, boot_slot) = match select_kernel_slot() {
        Ok(selected) => selected,
        Err(e) => {
            log::error!("[!] Failed to load a valid kernel ELF: {}", e);
            return e.status();
        }
    };
    log::info!(
        "[✓] Kernel slot {} selected (tries left {})",
        if boot_slot.active == libboot_abi::slot::SLOT_A { "A" } else { "B" },
        boot_slot.tries
    );
    if kernel_data.len() >= 4 {
        log::info!(
            "[+] Kernel ELF loaded: {} bytes, magic={:02X}{:02X}{:02X}{:02X}",
            kernel_data.len(),
            kernel_data[0], kernel_data[1], kernel_data[2], kernel_data[3]
        );
    } else {
        log::warn!("[!] Kernel ELF too short: {} bytes", kernel_data.len());
    }

    // 3. Parse and Load ELF segments
    log::info!("[+] Parsing ELF program headers...");
    let entry_point = match load_elf(&kernel_data) {
        Ok(entry) => entry,
        Err(()) => {
            log::error!("[!] Failed to load ELF segments");
            return Status::LOAD_ERROR;
        }
    };
    log::info!("[✓] Kernel loaded. Entry: 0x{:x}", entry_point);

    // 3.5. Load NeoDOS FS image from ESP into allocated pages
    log::info!("[+] Loading NeoDOS FS image...");
    let fs_image_data = load_esp_file(uefi::cstr16!("EFI\\NeoDOS\\neodos.fs"))
        .unwrap_or_else(|_| {
            log::warn!("[!] neodos.fs not found, continuing without embedded FS");
            alloc::vec::Vec::new()
        });

    let (fs_image_addr, fs_image_size) = if !fs_image_data.is_empty() {
        let fs_page_count = fs_image_data.len().div_ceil(0x1000);
        match uefi::boot::allocate_pages(
            AllocateType::AnyPages,
            MemoryType::LOADER_DATA,
            fs_page_count,
        ) {
            Ok(fs_buf) => {
                let addr = fs_buf.as_ptr() as u64;
                let size = fs_image_data.len() as u64;
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        fs_image_data.as_ptr(),
                        fs_buf.as_ptr(),
                        fs_image_data.len(),
                    );
                }
                core::mem::forget(fs_image_data);
                log::info!("[✓] FS image: {} bytes at 0x{:x}", size, addr);
                (addr, size)
            }
            Err(e) => {
                log::error!("[!] Failed to allocate pages for FS image: {:?}", e.status());
                (0, 0)
            }
        }
    } else {
        (0, 0)
    };

    // 4. Find ACPI RSDP from UEFI configuration table before ExitBootServices.
    log::info!("[+] Locating ACPI RSDP...");
    let acpi_rsdp_addr = find_acpi_rsdp();

    // 4.5. Optional splash / verbose mode. The pure text `boot.cfg` on the ESP
    // selects verbose console boot; the default normal boot renders the
    // embedded NeoDOS logo through GOP BLT and leaves a flag for the kernel to
    // preserve it until userland dismisses it.
    let boot_cfg = load_boot_config();
    if boot_cfg.splash_enabled() {
        if let Some(gop) = gop.as_mut() {
            if !splash::render(gop, &mut fb_info) {
                log::warn!("[!] Boot splash failed; continuing with graphical console boot");
            }
        }
    } else {
        log::info!("[+] Verbose/splash-off boot configured; using graphical console");
    }

    // Keep the GOP protocol open as before (forget instead of Drop after
    // ExitBootServices). Logging is silenced only when the splash is on screen
    // so UEFI ConOut cannot overwrite the logo.
    if let Some(gop) = gop.take() {
        core::mem::forget(gop);
    }
    if (fb_info.flags & FB_FLAG_SPLASH_ACTIVE) != 0 {
        log::set_max_level(log::LevelFilter::Off);
    }

    // 5. Exit boot services and capture the final UEFI memory map.
    //
    // The map buffer is allocated from UEFI pool (typically LOADER_DATA). After
    // ExitBootServices the pool allocator is unavailable, so we *leak* the map
    // (via `forget`) and pass its raw pointer + metadata to the kernel.
    log::info!("[+] Stall 2s...");
    uefi::boot::stall(core::time::Duration::from_secs(2));
    log::info!("[+] Exiting boot services...");
    let mmap = unsafe { uefi::boot::exit_boot_services(None) };
    let meta = mmap.meta();
    let mmap_buf = mmap.buffer();

    let boot_info = BootInfo {
        header: BootHeader::current(RELEASE_VERSION_CODE),
        fb_info,
        memory_map_addr: mmap_buf.as_ptr() as u64,
        memory_map_size: meta.map_size as u64,
        memory_map_desc_size: meta.desc_size as u64,
        memory_map_desc_version: meta.desc_version,
        _reserved0: 0,
        fs_image_addr,
        fs_image_size,
        acpi_rsdp_addr,
    };
    core::mem::forget(mmap);

    // 6. Jump to kernel (pointer; the kernel validates the header first).
    unsafe {
        core::arch::asm!("cli");

        let entry_fn: extern "sysv64" fn(*const BootInfo) -> ! = core::mem::transmute(entry_point);
        entry_fn(&boot_info as *const BootInfo);
    }
}

/// View a `ModeInfo` as the raw vendor `GraphicsOutputModeInformation`.
///
/// `uefi` 0.37 defines `ModeInfo` as `#[repr(transparent)]` over
/// `uefi_raw::protocol::console::GraphicsOutputModeInformation` (`uefi-raw`
/// 0.14, the version required by `uefi` 0.37). We need the raw `u32`
/// pixel-format field because `ModeInfo::pixel_format()` panics
/// (`invalid pixel format`) on an out-of-range firmware discriminant; the
/// compile-time size/align assertions guard the transparent cast.
fn raw_mode_info(mode: &ModeInfo) -> &GraphicsOutputModeInformation {
    const _: () = assert!(
        core::mem::size_of::<ModeInfo>() == core::mem::size_of::<GraphicsOutputModeInformation>()
    );
    const _: () = assert!(
        core::mem::align_of::<ModeInfo>()
            == core::mem::align_of::<GraphicsOutputModeInformation>()
    );
    // SAFETY: ModeInfo is a repr(transparent) wrapper around
    // GraphicsOutputModeInformation in the pinned uefi 0.37 / uefi-raw 0.14 pair.
    unsafe { &*(mode as *const ModeInfo).cast::<GraphicsOutputModeInformation>() }
}

/// Helper: read framebuffer info from an opened GOP protocol.
///
/// The pixel format, dimensions, stride and size arithmetic are validated by
/// `libboot-abi` *before* `gop.frame_buffer()` is called: that method panics on
/// `BltOnly` modes in uefi 0.37. The raw pixel-format discriminant is
/// classified without `ModeInfo::pixel_format()` so an invalid firmware value
/// is rejected as unsupported instead of panicking. Only RGB/BGR modes with a
/// non-null base and a buffer large enough for `stride * height * 4` are
/// accepted (#1024, #1140).
fn extract_fb_from_gop(gop: &mut GraphicsOutput) -> Option<FramebufferInfo> {
    let mode = gop.current_mode_info();
    let (width, height) = mode.resolution();
    let stride = mode.stride();
    let raw = raw_mode_info(&mode);
    let pixel_format = libboot_abi::gop_pixel_format_from_raw(raw.pixel_format.0);
    let validated = match libboot_abi::validate_gop_mode(width, height, stride, pixel_format) {
        Ok(v) => v,
        Err(e) => {
            log::warn!(
                "[!] GOP mode rejected ({}x{} stride {} format {:?}): {:?}; disabling framebuffer",
                width,
                height,
                stride,
                pixel_format,
                e
            );
            return None;
        }
    };

    // Safe to call now: format is Rgb/Bgr (never BltOnly) and the mode is valid.
    let mut fb = gop.frame_buffer();
    let base_address = fb.as_mut_ptr() as u64;
    let capacity = fb.size();
    if let Err(e) = libboot_abi::validate_gop_buffer(base_address, capacity, validated) {
        log::warn!("[!] GOP framebuffer rejected: {:?}; disabling framebuffer", e);
        return None;
    }
    Some(validated.framebuffer_info(base_address, capacity))
}

/// Read the optional A/B slot state (`EFI\NeoDOS\slot.cfg`); defaults to
/// slot A with a full attempt budget when absent or malformed.
fn load_boot_state() -> libboot_abi::slot::SlotState {
    use libboot_abi::slot::{SlotState, SLOT_STATE_SIZE};
    match load_esp_file_limited(
        uefi::cstr16!("EFI\\NeoDOS\\slot.cfg"),
        Some(SLOT_STATE_SIZE),
    ) {
        Ok(bytes) => match SlotState::parse(&bytes) {
            Some(state) => state,
            None => {
                log::warn!("[!] slot.cfg malformed; defaulting to slot A");
                SlotState::default()
            }
        },
        Err(e) => {
            log::warn!("[!] slot.cfg unavailable ({}); defaulting to slot A", e);
            SlotState::default()
        }
    }
}

/// Persist the fixed-size 64-byte slot state back to the ESP.
fn save_boot_state(state: &libboot_abi::slot::SlotState) -> bool {
    let image_handle = uefi::boot::image_handle();
    let loaded_image = match uefi::boot::open_protocol_exclusive::<LoadedImage>(image_handle) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("[!] slot.cfg save: LoadedImage unavailable ({:?})", e.status());
            return false;
        }
    };
    let Some(device_handle) = loaded_image.device() else {
        log::warn!("[!] slot.cfg save: no device handle");
        return false;
    };
    drop(loaded_image);
    let mut fs = match uefi::boot::open_protocol_exclusive::<SimpleFileSystem>(device_handle) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("[!] slot.cfg save: SimpleFileSystem unavailable ({:?})", e.status());
            return false;
        }
    };
    let mut root = match fs.open_volume() {
        Ok(v) => v,
        Err(e) => {
            log::warn!("[!] slot.cfg save: open_volume failed ({:?})", e.status());
            return false;
        }
    };
    let opened = match root.open(
        uefi::cstr16!("EFI\\NeoDOS\\slot.cfg"),
        FileMode::ReadWrite,
        FileAttribute::empty(),
    ) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("[!] slot.cfg save: open failed ({:?})", e.status());
            return false;
        }
    };
    let mut file = match opened.into_type() {
        Ok(FileType::Regular(file)) => file,
        _ => {
            log::warn!("[!] slot.cfg save: not a regular file");
            return false;
        }
    };
    let encoded = state.encode();
    if let Err(e) = file.set_position(0) {
        log::warn!("[!] slot.cfg save: seek failed ({:?})", e.status());
        return false;
    }
    if let Err(e) = file.write(&encoded) {
        log::warn!("[!] slot.cfg save: write failed ({:?})", e.status());
        return false;
    }
    if let Err(e) = file.flush() {
        log::warn!("[!] slot.cfg save: flush failed ({:?})", e.status());
        return false;
    }
    true
}

/// Load a slot candidate and validate the kernel boot ABI marker plus ELF
/// structure without allocating/loading segments yet.
fn load_valid_kernel(
    slot: u8,
) -> Result<alloc::vec::Vec<u8>, FileLoadError> {
    use libboot_abi::slot::SLOT_A;
    let path = if slot == SLOT_A {
        uefi::cstr16!("EFI\\NeoDOS\\kernel.elf")
    } else {
        uefi::cstr16!("EFI\\NeoDOS\\kernelb.elf")
    };
    let data = load_esp_file(path)?;
    match libboot_abi::validate_kernel_elf_marker(&data) {
        Ok(marker) => log::info!(
            "[✓] Slot {} kernel boot ABI v{} (struct {} bytes)",
            if slot == SLOT_A { "A" } else { "B" },
            marker.abi_version,
            marker.struct_size
        ),
        Err(e) => {
            log::error!("[!] Slot {} kernel boot ABI marker rejected: {:?}", if slot == SLOT_A { "A" } else { "B" }, e);
            return Err(FileLoadError::NotRegular);
        }
    }
    if let Err(e) = libboot_abi::KernelElf::parse(&data) {
        log::error!("[!] Slot {} kernel ELF invalid: {:?}", if slot == SLOT_A { "A" } else { "B" }, e);
        return Err(FileLoadError::NotRegular);
    }
    Ok(data)
}

/// Choose a valid kernel slot, consuming one boot attempt and persisting the
/// state. Falls back to the other slot on any validation/read error.
fn select_kernel_slot() -> Result<(alloc::vec::Vec<u8>, libboot_abi::slot::SlotState), FileLoadError> {
    use libboot_abi::slot::SLOT_A;
    let state = load_boot_state();
    let (attempt, switched) = state.next_boot();
    if switched {
        log::warn!(
            "[!] Slot {} exhausted its boot attempts; switching to slot {}",
            if state.active == SLOT_A { "A" } else { "B" },
            if attempt.active == SLOT_A { "A" } else { "B" }
        );
    }
    if let Ok(data) = load_valid_kernel(attempt.active) {
        let _ = save_boot_state(&attempt);
        return Ok((data, attempt));
    }
    log::warn!(
        "[!] Kernel slot {} is invalid or missing; falling back to slot {}",
        if attempt.active == SLOT_A { "A" } else { "B" },
        if attempt.active == SLOT_A { "B" } else { "A" }
    );
    let fallback = attempt.fallback();
    match load_valid_kernel(fallback.active) {
        Ok(data) => {
            let _ = save_boot_state(&fallback);
            log::info!(
                "[✓] Bootloader recovery: using fallback slot {} (state persisted)",
                if fallback.active == SLOT_A { "A" } else { "B" }
            );
            Ok((data, fallback))
        }
        Err(e) => {
            log::error!("[!] Fallback kernel slot is also invalid: {}", e);
            Err(e)
        }
    }
}

/// Load the optional ESP boot configuration (`\EFI\NeoDOS\boot.cfg`).
///
/// Missing, unreadable, non-regular, oversized, empty, malformed or non-UTF-8
/// files emit a warning and fall back to default splash boot. Never panics for
/// this optional resource.
fn load_boot_config() -> BootConfig {
    match load_esp_file_limited(uefi::cstr16!("EFI\\NeoDOS\\boot.cfg"), Some(BOOT_CFG_MAX_SIZE)) {
        Ok(bytes) => {
            if bytes.is_empty() {
                log::warn!("[!] boot.cfg is empty; using default boot configuration");
                return BootConfig::default();
            }
            match libboot_abi::parse_boot_config(&bytes) {
                Ok(parsed) => {
                    if parsed.warnings != 0 {
                        log::warn!(
                            "[!] boot.cfg: {} malformed/unknown line(s) ignored",
                            parsed.warnings
                        );
                    }
                    let cfg = parsed.config;
                    log::info!(
                        "[+] boot.cfg: VERBOSE={} SPLASH={}",
                        if cfg.verbose { 1 } else { 0 },
                        if cfg.splash { 1 } else { 0 }
                    );
                    cfg
                }
                Err(e) => {
                    log::warn!("[!] boot.cfg invalid ({:?}); using default configuration", e);
                    BootConfig::default()
                }
            }
        }
        Err(e) => {
            log::warn!("[!] boot.cfg unavailable ({}); using default configuration", e);
            BootConfig::default()
        }
    }
}

/// Try to initialise the UEFI Graphics Output Protocol.
///
/// Uses ONLY `GetProtocol` (shared open) — exclusive open is avoided
/// because some firmware (e.g. ThinkPad X270) crashes when trying to
/// open GOP exclusively while ConOut already holds it.
///
/// Tries `get_handle_for_protocol` first, then always falls back to
/// `find_handles` enumeration (including when handle lookup itself fails).
/// Returns `None` when no usable GOP could be obtained.
fn init_gop() -> Option<(FramebufferInfo, ScopedProtocol<GraphicsOutput>)> {
    let image_handle = uefi::boot::image_handle();

    // Helper: try a single handle with GetProtocol (safe, shared open).
    let try_get_protocol = |handle| -> Option<(FramebufferInfo, ScopedProtocol<GraphicsOutput>)> {
        let mut s = unsafe {
            uefi::boot::open_protocol::<GraphicsOutput>(
                uefi::boot::OpenProtocolParams { handle, agent: image_handle, controller: None },
                uefi::boot::OpenProtocolAttributes::GetProtocol,
            )
        }
        .ok()?;
        let fb = extract_fb_from_gop(&mut s)?;
        Some((fb, s))
    };

    // Try the first handle when discoverable.
    match uefi::boot::get_handle_for_protocol::<GraphicsOutput>() {
        Ok(handle) => {
            if let Some(found) = try_get_protocol(handle) {
                return Some(found);
            }
            log::warn!("[!] GetProtocol on first handle failed, trying all handles...");
        }
        Err(_) => {
            log::warn!("[!] get_handle_for_protocol failed, trying all GOP handles...");
        }
    }

    // Fallback: enumerate ALL GOP handles via find_handles.
    if let Ok(handles) = uefi::boot::find_handles::<GraphicsOutput>() {
        for handle in &handles {
            if let Some(found) = try_get_protocol(*handle) {
                return Some(found);
            }
        }
    }

    log::warn!("[!] GOP not available");
    None
}

/// Find the ACPI 2.0 RSDP address from UEFI configuration tables.
/// Returns 0 if not found.
fn find_acpi_rsdp() -> u64 {
    use uefi::table::cfg::ConfigTableEntry;
    use uefi::table::system_table_raw;

    let st = match system_table_raw() {
        Some(st) => st,
        None => {
            log::warn!("[!] UEFI system table not available");
            return 0;
        }
    };

    unsafe {
        let st_ref = st.as_ref();
        let count = st_ref.number_of_configuration_table_entries;
        let entries = st_ref.configuration_table;

        if entries.is_null() || count == 0 {
            log::warn!("[!] No UEFI configuration tables");
            return 0;
        }

        // Compare GUID via uguid (both uefi::Guid and uefi_raw::Guid are uguid::Guid)
        let acpi2_guid: uefi::Guid = ConfigTableEntry::ACPI2_GUID;
        let acpi1_guid: uefi::Guid = ConfigTableEntry::ACPI_GUID;

        for i in 0..count {
            let entry = &*entries.add(i);
            // Both uefi::Guid and uefi_raw::Guid are uguid::Guid, so direct comparison works
            if entry.vendor_guid == acpi2_guid {
                let addr = entry.vendor_table as u64;
                log::info!("[✓] ACPI 2.0 RSDP found at 0x{:x}", addr);
                return addr;
            }
        }

        // Fallback: try ACPI 1.0 RSDP if ACPI 2.0 not found
        for i in 0..count {
            let entry = &*entries.add(i);
            if entry.vendor_guid == acpi1_guid {
                let addr = entry.vendor_table as u64;
                log::info!("[✓] ACPI 1.0 RSDP found at 0x{:x}", addr);
                return addr;
            }
        }

        log::warn!("[!] ACPI RSDP not found in UEFI configuration tables");
    }

    0
}

#[derive(Debug)]
enum FileLoadError {
    Uefi(uefi::Error),
    NotRegular,
    TooLarge { limit: usize },
    AllocFailed,
}

impl FileLoadError {
    fn status(&self) -> Status {
        match self {
            FileLoadError::Uefi(e) => e.status(),
            FileLoadError::NotRegular => Status::LOAD_ERROR,
            FileLoadError::TooLarge { .. } => Status::LOAD_ERROR,
            FileLoadError::AllocFailed => Status::OUT_OF_RESOURCES,
        }
    }
}

impl From<uefi::Error> for FileLoadError {
    fn from(e: uefi::Error) -> Self {
        FileLoadError::Uefi(e)
    }
}

impl core::fmt::Display for FileLoadError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            FileLoadError::Uefi(e) => write!(f, "UEFI error ({:?})", e.status()),
            FileLoadError::NotRegular => write!(f, "path is not a regular file"),
            FileLoadError::TooLarge { limit } => write!(f, "file exceeds {} byte limit", limit),
            FileLoadError::AllocFailed => write!(f, "out of memory"),
        }
    }
}

/// Read an ESP file as a regular file with fallible allocation. Directories
/// and other non-regular entries are rejected without panicking.
fn load_esp_file(path: &uefi::CStr16) -> Result<alloc::vec::Vec<u8>, FileLoadError> {
    load_esp_file_limited(path, None)
}

/// Bounded variant of [`load_esp_file`] for optional configuration files.
fn load_esp_file_limited(
    path: &uefi::CStr16,
    limit: Option<usize>,
) -> Result<alloc::vec::Vec<u8>, FileLoadError> {
    let image_handle = uefi::boot::image_handle();
    let loaded_image = uefi::boot::open_protocol_exclusive::<LoadedImage>(image_handle)?;
    let device_handle = loaded_image
        .device()
        .ok_or(FileLoadError::Uefi(uefi::Status::NOT_FOUND.into()))?;
    drop(loaded_image);
    let mut fs = uefi::boot::open_protocol_exclusive::<SimpleFileSystem>(device_handle)?;
    let mut root = fs.open_volume()?;
    let opened = root.open(path, FileMode::Read, FileAttribute::empty())?;
    let mut file = match opened.into_type()? {
        FileType::Regular(file) => file,
        FileType::Dir(_) => return Err(FileLoadError::NotRegular),
    };

    let mut buffer = alloc::vec::Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let bytes_read = file.read(&mut chunk)?;
        if bytes_read == 0 {
            break;
        }
        let new_len = buffer
            .len()
            .checked_add(bytes_read)
            .ok_or(FileLoadError::TooLarge {
                limit: limit.unwrap_or(usize::MAX),
            })?;
        if let Some(max) = limit {
            if new_len > max {
                return Err(FileLoadError::TooLarge { limit: max });
            }
        }
        buffer
            .try_reserve(bytes_read)
            .map_err(|_| FileLoadError::AllocFailed)?;
        buffer.extend_from_slice(&chunk[..bytes_read]);
    }
    Ok(buffer)
}

fn load_elf(data: &[u8]) -> Result<u64, ()> {
    let elf = match libboot_abi::KernelElf::parse(data) {
        Ok(elf) => elf,
        Err(e) => {
            log::error!("[!] Invalid kernel ELF: {:?}", e);
            return Err(());
        }
    };
    let entry_point = elf.entry();
    log::info!("[+] ELF entry=0x{:x}", entry_point);

    // First pass: find required address range for all LOAD segments.
    let mut min_vaddr = u64::MAX;
    let mut max_end = 0u64;
    for segment in elf.pt_load_segments() {
        let end = segment.vaddr.checked_add(segment.memsz).ok_or(())?;
        if segment.vaddr < min_vaddr {
            min_vaddr = segment.vaddr;
        }
        if end > max_end {
            max_end = end;
        }
    }

    if min_vaddr == u64::MAX {
        log::error!("[!] No PT_LOAD segments in ELF");
        return Err(());
    }
    if let Err(e) = libboot_abi::validate_kernel_load_range(min_vaddr, max_end) {
        log::error!("[!] Kernel load range rejected: {:?}", e);
        return Err(());
    }

    // Allocate pages covering the entire kernel range via UEFI boot services.
    // This guarantees the pages are mapped in UEFI page tables and won't fault.
    let alloc_base = min_vaddr & !0xFFF;
    let alloc_end = max_end.checked_add(0xFFF).ok_or(())? & !0xFFF;
    let range_bytes = alloc_end.checked_sub(alloc_base).ok_or(())?;
    let page_count = usize::try_from(range_bytes >> 12).map_err(|_| ())?;
    if page_count == 0 {
        log::error!("[!] Kernel ELF has an empty load range");
        return Err(());
    }

    log::info!(
        "[+] Allocating {} pages @ 0x{:x} (range 0x{:x}-0x{:x})",
        page_count,
        alloc_base,
        alloc_base,
        alloc_end
    );

    let allocated = match uefi::boot::allocate_pages(
        AllocateType::Address(alloc_base),
        MemoryType::LOADER_DATA,
        page_count,
    ) {
        Ok(addr) => addr,
        Err(e) => {
            log::error!("[!] Failed to allocate pages at 0x{:x}: {:?}", alloc_base, e.status());
            log::error!("[!] Falling back to AnyPages...");
            uefi::boot::allocate_pages(
                AllocateType::AnyPages,
                MemoryType::LOADER_DATA,
                page_count,
            )
            .map_err(|e2| {
                log::error!("[!] AnyPages also failed: {:?}", e2.status());
            })?
        }
    };
    let allocated_base = allocated.as_ptr() as u64;
    if allocated_base != alloc_base {
        // The kernel is linked at fixed virtual/physical addresses; loading it
        // anywhere else would make the segment copy below write unmapped memory.
        log::error!(
            "[!] Kernel allocated at 0x{:x}, expected 0x{:x}; refusing to copy segments",
            allocated_base,
            alloc_base
        );
        return Err(());
    }
    log::info!("[✓] Allocated at 0x{:x}", allocated_base);

    // Second pass: zero each segment's full memory image (including BSS) and
    // copy its file-backed bytes. All bounds were validated by KernelElf::parse;
    // re-check conversions/ranges defensively and stay inside the allocation.
    for segment in elf.pt_load_segments() {
        log::info!(
            "[+]  LOAD vaddr=0x{:x} paddr=0x{:x} offset=0x{:x} filesz={} memsz={} flags=0x{:x}",
            segment.vaddr,
            segment.paddr,
            segment.offset,
            segment.filesz,
            segment.memsz,
            segment.flags
        );
        if segment.memsz == 0 {
            continue;
        }
        let vaddr = usize::try_from(segment.vaddr).map_err(|_| ())?;
        let memsz = usize::try_from(segment.memsz).map_err(|_| ())?;
        let filesz = usize::try_from(segment.filesz).map_err(|_| ())?;
        let offset = usize::try_from(segment.offset).map_err(|_| ())?;
        let end = segment.vaddr.checked_add(segment.memsz).ok_or(())?;
        if segment.vaddr < alloc_base || end > alloc_end {
            log::error!("[!] Segment outside allocated kernel range");
            return Err(());
        }
        let file_end = offset.checked_add(filesz).ok_or(())?;
        if filesz > memsz || file_end > data.len() {
            log::error!("[!] Segment file bounds invalid");
            return Err(());
        }
        unsafe {
            core::ptr::write_bytes(vaddr as *mut u8, 0, memsz);
            if filesz > 0 {
                core::ptr::copy_nonoverlapping(
                    data.as_ptr().add(offset),
                    vaddr as *mut u8,
                    filesz,
                );
            }
        }
    }

    Ok(entry_point)
}
