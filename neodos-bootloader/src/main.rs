#![no_std]
#![no_main]

extern crate alloc;

mod splash;

use uefi::prelude::*;
use uefi::proto::loaded_image::LoadedImage;
use uefi::proto::media::file::{File, FileAttribute, FileMode, FileType};
use uefi::proto::media::fs::SimpleFileSystem;
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat};
use uefi::boot::{MemoryType, AllocateType, ScopedProtocol};
use uefi::mem::memory_map::MemoryMap;

use libboot_abi::{
    BootConfig, BootHeader, BootInfo, FramebufferInfo, GopPixelFormat, BOOT_ABI_VERSION,
    BOOT_CFG_MAX_SIZE, BOOTINFO_STRUCT_SIZE, FB_FLAG_SPLASH_ACTIVE, NO_GOP_FALLBACK,
};

/// Project release code (`0x00MMmmPP`), informational only (mirrors
/// `KERNEL_VERSION_CODE` in the kernel). Boot compatibility is enforced by
/// `BOOT_ABI_VERSION` / `BOOTINFO_STRUCT_SIZE`, not by this value.
const RELEASE_VERSION_CODE: u32 = (57) << 8 | 0; // v0.57.0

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

    // 2. Load kernel ELF
    log::info!("[+] Loading kernel ELF...");
    let kernel_data = match load_esp_file(uefi::cstr16!("EFI\\NeoDOS\\kernel.elf")) {
        Ok(data) => data,
        Err(e) => {
            log::error!("[!] Failed to load kernel ELF: {}", e);
            return e.status();
        }
    };
    if kernel_data.len() >= 4 {
        log::info!(
            "[+] Kernel ELF loaded: {} bytes, magic={:02X}{:02X}{:02X}{:02X}",
            kernel_data.len(),
            kernel_data[0], kernel_data[1], kernel_data[2], kernel_data[3]
        );
    } else {
        log::warn!("[!] Kernel ELF too short: {} bytes", kernel_data.len());
    }

    // 2.5 Validate the kernel's required boot ABI marker BEFORE loading or
    // jumping. Rejects an old/incompatible kernel safely.
    match libboot_abi::validate_kernel_elf_marker(&kernel_data) {
        Ok(marker) => log::info!(
            "[✓] Kernel boot ABI v{} (struct {} bytes)",
            marker.abi_version, marker.struct_size
        ),
        Err(e) => {
            log::error!("[!] Kernel boot ABI marker rejected: {:?}", e);
            log::error!(
                "[!] Bootloader expects boot ABI v{} (struct_size {}); refusing to jump",
                BOOT_ABI_VERSION, BOOTINFO_STRUCT_SIZE
            );
            return Status::ABORTED;
        }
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

/// Helper: read framebuffer info from an opened GOP protocol.
///
/// The pixel format, dimensions, stride and size arithmetic are validated by
/// `libboot-abi` *before* `gop.frame_buffer()` is called: that method panics on
/// `BltOnly` modes in uefi 0.37. Only RGB/BGR modes with a non-null base and a
/// buffer large enough for `stride * height * 4` are accepted (#1024, #1140).
fn extract_fb_from_gop(gop: &mut GraphicsOutput) -> Option<FramebufferInfo> {
    let mode = gop.current_mode_info();
    let (width, height) = mode.resolution();
    let stride = mode.stride();
    let pixel_format = match mode.pixel_format() {
        PixelFormat::Rgb => GopPixelFormat::Rgb,
        PixelFormat::Bgr => GopPixelFormat::Bgr,
        PixelFormat::Bitmask => GopPixelFormat::Bitmask,
        PixelFormat::BltOnly => GopPixelFormat::BltOnly,
    };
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
    if data.len() < 64 {
        log::error!("[!] ELF too short: {} bytes", data.len());
        return Err(());
    }
    if &data[0..4] != b"\x7fELF" {
        log::error!("[!] Bad ELF magic: {:02X} {:02X} {:02X} {:02X}",
            data[0], data[1], data[2], data[3]);
        return Err(());
    }

    let entry_point = u64::from_le_bytes(data[24..32].try_into().unwrap());
    let ph_offset = u64::from_le_bytes(data[32..40].try_into().unwrap());
    let ph_count = u16::from_le_bytes(data[56..58].try_into().unwrap());
    let ph_size = u16::from_le_bytes(data[54..56].try_into().unwrap());

    log::info!("[+] ELF entry=0x{:x} PH offset=0x{:x} count={} size={}",
        entry_point, ph_offset, ph_count, ph_size);

    // First pass: find required address range for all LOAD segments
    let mut min_vaddr = u64::MAX;
    let mut max_end = 0u64;
    for i in 0..ph_count {
        let offset = ph_offset as usize + i as usize * ph_size as usize;
        if offset + ph_size as usize > data.len() {
            log::error!("[!] PH {} extends past file (offset 0x{:x}, size {})", i, offset, ph_size);
            return Err(());
        }
        let ph = &data[offset..offset + ph_size as usize];
        let p_type = u32::from_le_bytes(ph[0..4].try_into().unwrap());
        if p_type == 1 {
            let p_vaddr = u64::from_le_bytes(ph[16..24].try_into().unwrap());
            let p_memsz = u64::from_le_bytes(ph[40..48].try_into().unwrap());
            let end = p_vaddr.checked_add(p_memsz).ok_or(())?;
            if p_vaddr < min_vaddr { min_vaddr = p_vaddr; }
            if end > max_end { max_end = end; }
        }
    }

    if min_vaddr == u64::MAX {
        log::error!("[!] No PT_LOAD segments in ELF");
        return Err(());
    }

    // Allocate pages covering the entire kernel range via UEFI boot services.
    // This guarantees the pages are mapped in UEFI page tables and won't fault.
    let alloc_base = min_vaddr & !0xFFF;      // page-align down
    let alloc_end  = (max_end + 0xFFF) & !0xFFF;  // page-align up
    let page_count = ((alloc_end - alloc_base) >> 12) as usize;

    log::info!("[+] Allocating {} pages @ 0x{:x} (range 0x{:x}-0x{:x})",
        page_count, alloc_base, alloc_base, alloc_end);

    match uefi::boot::allocate_pages(
        AllocateType::Address(alloc_base),
        MemoryType::LOADER_DATA,
        page_count,
    ) {
        Ok(addr) => log::info!("[✓] Allocated at 0x{:x}", addr.as_ptr() as u64),
        Err(e) => {
            log::error!("[!] Failed to allocate pages at 0x{:x}: {:?}", alloc_base, e.status());
            log::error!("[!] Falling back to AnyPages...");
            let addr = uefi::boot::allocate_pages(
                AllocateType::AnyPages,
                MemoryType::LOADER_DATA,
                page_count,
            ).map_err(|e2| {
                log::error!("[!] AnyPages also failed: {:?}", e2.status());
            })?;
            let addr_u64 = addr.as_ptr() as u64;
            log::warn!("[!] Kernel loaded at 0x{:x} instead of 0x{:x} (will likely crash!)", addr_u64, alloc_base);
        }
    }

    // Second pass: copy segment data
    for i in 0..ph_count {
        let offset = ph_offset as usize + i as usize * ph_size as usize;
        let ph = &data[offset..offset + ph_size as usize];

        let p_type = u32::from_le_bytes(ph[0..4].try_into().unwrap());
        let p_flags = u32::from_le_bytes(ph[4..8].try_into().unwrap());
        if p_type == 1 { // PT_LOAD
            let p_offset = u64::from_le_bytes(ph[8..16].try_into().unwrap());
            let p_vaddr  = u64::from_le_bytes(ph[16..24].try_into().unwrap());
            let p_paddr  = u64::from_le_bytes(ph[24..32].try_into().unwrap());
            let p_filesz = u64::from_le_bytes(ph[32..40].try_into().unwrap());
            let p_memsz  = u64::from_le_bytes(ph[40..48].try_into().unwrap());

            log::info!("[+]  PH[{}] LOAD vaddr=0x{:x} paddr=0x{:x} filesz={} memsz={} flags=0x{:x}",
                i, p_vaddr, p_paddr, p_filesz, p_memsz, p_flags);

            if p_filesz > 0 {
                unsafe {
                    core::ptr::write_bytes(p_vaddr as *mut u8, 0, p_memsz as usize);
                    core::ptr::copy_nonoverlapping(
                        data.as_ptr().add(p_offset as usize),
                        p_vaddr as *mut u8,
                        p_filesz as usize,
                    );
                }
            }
        }
    }

    Ok(entry_point)
}
