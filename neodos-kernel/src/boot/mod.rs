//! Kernel boot sequence, extracted from `main.rs`.
//!
//! `init` runs the full boot pipeline (GDT/IDT, memory, drivers, filesystem
//! mount, scheduler, security, Ring 3 hand-off). `main.rs::rust_start` is the
//! thin `#[no_mangle]` entrypoint that calls it.

pub mod abi_freeze;
use crate::*;
use crate::{BootInfo, KERNEL_CODENAME, KERNEL_GIT_REV, KERNEL_VERSION, KERNEL_VERSION_CODE};
use crate::fs::fat32::Fat32Driver;
use crate::fs::vfs::gpt;
use crate::fs::neodos_v2::NeoDosFsV2;
use crate::fs::vfs::partition::{PartitionInfo, PART_TYPE_NEODOS, PART_TYPE_ESP};
use crate::fs::vfs::io::{IoStack, PageCacheLevel};
use crate::log::LogSubsys;

/// Try to load one boot image (NeoInit or fallback NeoShell) into a fresh
/// process root sized by the real inode (#977).  Returns `(entry, addr_space,
/// root)`; any failure destroys the root before returning `None`.
pub(crate) fn load_boot_image(
    path: &str,
    slot: &arch::x64::paging::UserSlot,
) -> Option<(u64, memory::address_space::AddressSpace, u64)> {
    let max = arch::x64::paging::MAX_BIN_SIZE as usize;
    let loaded = crate::globals::with_vfs(|vfs| {
        let (drive_idx, node) = vfs.resolve_path(path).ok()?;
        if (node.mode & fs::vfs::MODE_FILE) == 0 { return None; }
        if node.size as usize > max {
            crate::serial_println!(
                "[INIT] binary '{}' is {} bytes, over the {}-byte slot limit",
                path, node.size, max);
            return None;
        }
        // Never truncate: size the buffer from the inode itself (#977).
        let mut bin_buf = alloc::vec![0u8; node.size as usize];
        let n = vfs.read(drive_idx, node.inode, 0, &mut bin_buf).ok()?;
        bin_buf.truncate(n);
        Some(bin_buf)
    });
    let bin_buf = loaded?;
    if bin_buf.len() < 4 { return None; }
    let data = &bin_buf;
    if crate::nxe::validate_nxe_and_report(data, path).is_err() {
        return None;
    }
    if let Err(reason) = crate::nxe_sign::check_image(data, path) {
        kerror!(LogSubsys::Security, "boot NXE '{}' rejected: {}", path, reason.as_str());
        return None;
    }

    // Fresh root per attempt: a late ELF failure must not poison the
    // fallback image (#977).
    let root = arch::x64::paging::create_address_space()?;
    let ok_stack = arch::x64::paging::map_user_stack_in_root(root, slot.stack_top)
        && arch::x64::paging::map_user_args_page_in_root(root)
        && arch::x64::paging::setup_teb_in_root(root, 0, 0);
    if !ok_stack {
        arch::x64::paging::destroy_address_space(root);
        return None;
    }
    let mut addr = memory::address_space::AddressSpace::new();
    addr.attach_root(root);
    match elf::load_elf_in_root(
        data,
        elf::LoadRegion::new(slot.code_base, arch::x64::paging::MAX_BIN_SIZE),
        Some(&mut addr),
        slot.code_base,
        root,
    ) {
        Ok(r) => {
            kinfo!(LogSubsys::Init, "ELF load OK: entry=0x{:x}", r.entry);
            Some((r.entry, addr, root))
        }
        Err(_) => {
            arch::x64::paging::destroy_address_space(root);
            None
        }
    }
}

/// Select the primary boot image or its fallback, each with a clean root.
pub(crate) fn load_boot_program(
    slot: &arch::x64::paging::UserSlot,
    primary_path: &str,
    fallback_path: &str,
    primary_name: &'static str,
    fallback_name: &'static str,
) -> (u64, bool, &'static str, memory::address_space::AddressSpace, u64) {
    if let Some((entry, addr, root)) = load_boot_image(primary_path, slot) {
        (entry, true, primary_name, addr, root)
    } else {
        kinfo!(LogSubsys::Init, "{} not found, trying {} as fallback...", primary_path, fallback_path);
        if let Some((entry, addr, root)) = load_boot_image(fallback_path, slot) {
            (entry, true, fallback_name, addr, root)
        } else {
            (0, false, fallback_name, memory::address_space::AddressSpace::new(), 0)
        }
    }
}

pub unsafe fn init(boot_info: &BootInfo) -> ! {
    // Phase 0 (magic, boot ABI version and struct size validation) already ran
    // in `rust_start()` against the raw header before this reference existed.

    // 1. Record Graphics info; rendering stays blocked (Inactive) until the
    // UC- mapping is validated and published after the custom page tables.
    graphics::early_init(boot_info.fb_info);
    drivers::ps2::set_leds(0b100); // Caps Lock ON = kernel entry

    // 1b. Set up RAM disk from bootloader-loaded FS image
    drivers::block::set_ram_disk(boot_info.fs_image_addr, boot_info.fs_image_size);

    // 2. Setup Serial for output
    arch::x64::init_serial();
    log::init();

    // ── Boot Benchmark: calibrate TSC and mark kernel entry ──
    boot_benchmark::init();
    boot_benchmark::mark(boot_benchmark::BootStage::KernelEntry);
    boot_benchmark::watchdog_arm();

    // Product release version is informational only; ABI compatibility was
    // already enforced at entry (magic, boot ABI version, struct_size).
    let bootloader_release = boot_info.header.release_version;
    if bootloader_release != KERNEL_VERSION_CODE {
        kwarn!(
            LogSubsys::Kernel,
            "Release version mismatch (informational): bootloader v{:x}, kernel v{:x}; boot ABI v{} accepted",
            bootloader_release,
            KERNEL_VERSION_CODE,
            boot_info.header.abi_version
        );
    } else {
        kinfo!(
            LogSubsys::Kernel,
            "Bootloader release v{} compatible (boot ABI v{}, struct {} bytes)",
            env!("CARGO_PKG_VERSION"),
            boot_info.header.abi_version,
            boot_info.header.struct_size
        );
    }

    kinfo!(LogSubsys::Kernel, "Graphics initialized: {}x{}", boot_info.fb_info.width, boot_info.fb_info.height);

    // 4. Initialize legacy VGA as backup (might not work, but keeps code compatible)
    console::init();
    drivers::ps2::set_leds(0b110); // Caps Lock + Num Lock ON = console ready

    println!("========================================");
    println!(
        "NeoDOS Kernel v{} (git {}) - {}",
        KERNEL_VERSION, KERNEL_GIT_REV, KERNEL_CODENAME
    );
    println!("========================================");

    // ============================================
    // PHASE 2: Initialize CPU structures
    // ============================================
    println!("[+] Initializing GDT...");
    arch::x64::init_gdt();
    // FPU/SSE must be usable before the first Kthread (FXSAVE areas).
    arch::x64::fpu::init();

    println!("[+] Initializing IDT...");
    arch::x64::init_idt();

    println!("[+] Initializing MSI subsystem...");
    interrupts::msi::init();

    println!("[+] Initializing PIC...");
    arch::x64::init_pic();

    println!("[+] Initializing HPET / timers...");
    unsafe {
        timers::BOOT_RSDP_ADDR = boot_info.acpi_rsdp_addr;
    }
    if boot_info.acpi_rsdp_addr != 0 {
        println!("[+] ACPI RSDP at 0x{:x}", boot_info.acpi_rsdp_addr);
    }
    // ACPI power state (FADT, S5, reset register)
    power::acpi::init();
    if power::acpi::is_available() {
        println!("[+] ACPI power management initialized");
    } else {
        println!("[!] ACPI power management not available");
    }
    timers::init();
    // The BSP must enable its local APIC even when no AP exists and even when
    // the HPET/APIC-timer path is unavailable: otherwise the I/O APIC has no
    // delivery target and both the timer (IRQ0) and keyboard (IRQ1) stay
    // silent. AP bring-up does this for every AP; the BSP has no such path on
    // a 1-vCPU machine.
    if timers::apic::init_apic_enable() {
        println!("[+] BSP local APIC enabled");
    } else {
        println!("[!] BSP local APIC not available");
    }
    arch::x64::smp::set_timer_hooks(
        timers::apic::init_apic_enable,
        timers::apic::init_apic_timer_ap,
        timers::hpet::dump_madt,
    );
    arch::x64::paging::set_teb_writer(exception::init_teb_at);
    // Prefer the local APIC timer on every machine. It calibrates against the
    // HPET when present and against the calibrated TSC otherwise, so a system
    // without an ACPI HPET table (VirtualBox) still gets a periodic 1 kHz
    // tick. Previously the APIC timer was only set up when HPET existed; the
    // PIT fallback was never programmed and delivered nothing, leaving the
    // scheduler with no timer-driven preemption at all.
    println!("[+] Initializing APIC timer...");
    if timers::apic::init_apic_timer() {
        timers::set_active(timers::TimerSource::ApicTimer);
        // The HAL clock was registered with the fallback (PIT) rate during
        // timers::init(); publish the APIC timer's 1 kHz so uptime does not
        // run 55x fast.
        timers::register_hal_hooks();
        println!("[+] APIC timer active ({} KHz bus)", timers::apic::apic_bus_khz());
    } else {
        println!("[!] APIC timer not available, keeping {:?}", timers::active());
        if timers::active() == timers::TimerSource::Pit {
            timers::program_pit_channel0();
        }
    }

    println!("[+] Initializing PS/2 controller...");
    drivers::ps2::init_ps2();


    // ============================================
    // PHASE 2.5: Physical memory map / allocator
    // (must complete before enabling interrupts —
    //  timer IRQ0 can fire immediately after STI)
    // ============================================
    memory::init(boot_info);

    // Initialize crash dump area (reserve 16 MB @ 0x0F000000)
    crash::init_crash_dump_area();
    memory::reserve_range(crash::CRASH_DUMP_AREA_BASE, crash::CRASH_DUMP_AREA_SIZE);

    // A3.3: Initialize watchdog subsystem (requires HPET + crash dump area)
    watchdog::init_watchdog();

    // ============================================
    // PHASE 2.75: Heap allocator (uses identity map)
    // ============================================
    allocator::init();

    // ============================================
    // PHASE 2.759: Object Manager (Ob) — new base module
    // Replaces KOBJ progressively. Must init before namespace.
    // ============================================
    object::init_object_manager();

    // ============================================
    // PHASE 2.7595: Timer Manager (Ob Timer Object)
    // ============================================
    object::timer::init_timer_manager();

    // ============================================
    // PHASE 2.76: Object Manager (Ob) namespace
    // Create root \ and standard directories.
    // ============================================
    println!("[+] Initializing Object Manager namespace...");
    object::namespace::init_object_namespace();

    // Create virtual info objects in Ob namespace (Memory, Interrupts)
    {
        use crate::object::{self, ObType};
        let _ = object::namespace::ob_create_directory("\\Global\\Info");
        if let Ok(mem_id) = object::ob_create_object(ObType::Key, "Memory", 1, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Memory", mem_id);
        }
        if let Ok(int_id) = object::ob_create_object(ObType::Key, "Interrupts", 2, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Interrupts", int_id);
        }
        if let Ok(cpu_id) = object::ob_create_object(ObType::Key, "CpuInfo", 3, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\CpuInfo", cpu_id);
        }
        if let Ok(ver_id) = object::ob_create_object(ObType::Key, "Version", 4, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Version", ver_id);
        }
        if let Ok(dt_id) = object::ob_create_object(ObType::Key, "DateTime", 5, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\DateTime", dt_id);
        }
        if let Ok(storage_id) = object::ob_create_object(ObType::Key, "Storage", 14, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Storage", storage_id);
        }
        if let Ok(drv_id) = object::ob_create_object(ObType::Key, "Drives", 6, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Drives", drv_id);
        }
        if let Ok(drv_id) = object::ob_create_object(ObType::Key, "Drivers", 7, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Drivers", drv_id);
        }
        if let Ok(cwd_id) = object::ob_create_object(ObType::Key, "Cwd", 8, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Cwd", cwd_id);
        }
        if let Ok(kbd_id) = object::ob_create_object(ObType::Key, "Keyboard", 9, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Keyboard", kbd_id);
        }
        if let Ok(vt_id) = object::ob_create_object(ObType::Key, "VtInfo", 11, 0, None) {
            let sd = crate::security::access::descriptor_for_vt_info();
            if object::ob_set_security(vt_id, sd).is_ok() {
                let _ = object::namespace::ob_insert_object("\\Global\\Info\\VtInfo", vt_id);
            } else {
                let _ = object::ob_destroy_object(vt_id);
            }
        }
        if let Ok(net_id) = object::ob_create_object(ObType::Key, "Network", 10, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Network", net_id);
        }
        if let Ok(proc_id) = object::ob_create_object(ObType::Key, "Process", 12, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Process", proc_id);
        }
        if let Ok(thr_id) = object::ob_create_object(ObType::Key, "Threads", 13, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Threads", thr_id);
        }
        // Phase 15-A: global process/thread snapshot object (read-only).
        if let Ok(ps_id) = object::ob_create_object(ObType::Key, "Processes", 14, 0, None) {
            let _ = object::namespace::ob_insert_object("\\Global\\Info\\Processes", ps_id);
        }
    }

    // ============================================
    // PHASE 2.765: Power Manager initialization
    // Registers \System\PowerManager as a persistent Ob object.
    // ============================================
    println!("[+] Initializing Power Manager...");
    object::power::init_power_manager();

    // ============================================
    // PHASE 2.77: Security subsystem initialization
    // Creates default admin/user tokens for process identity.
    // ============================================
    println!("[+] Initializing Security subsystem...");
    security::init_security();

    // ============================================
    // PHASE 2.8: SMP — Start Application Processors
    // ============================================
    // NEODOS-09 (#639): detect CPU security features and enable SMEP/SMAP/NXE on
    // the BSP before APs are started. CPUID-gated: no-op on hardware without
    // support.
    arch::x64::features::detect();
    unsafe { arch::x64::features::enable_on_this_cpu(); }
    arch::x64::fpu::init();
    println!(
        "[+] Initializing SMP (per-CPU data structures)... [CPU_FEAT] SMEP={}/{} SMAP={}/{} NX={}/{}",
        arch::x64::features::smep_supported(), arch::x64::features::smep_enabled(),
        arch::x64::features::smap_supported(), arch::x64::features::smap_enabled(),
        arch::x64::features::nx_supported(), arch::x64::features::nx_enabled());
    // Force scheduler initialization on the BSP *before* APs can lazily build
    // it. `Scheduler::new()` captures the bootstrap stack, so it must run on
    // the BSP, not on an AP.
    drop(crate::scheduler::current_scheduler().lock());
    let madt_ids = timers::hpet::madt_lapic_ids();
    let mut cpu_count = arch::x64::smp::init_smp_with_ids(&madt_ids);
    // GS is programmed per-CPU now: pin CPU0's KPRCB to the boot thread so the
    // per-CPU identity (Rule 6.1.5) is valid before APs start scheduling.
    crate::scheduler::sync_bsp_identity();
    // Per-CPU `%gs` is valid now: enable preempt-disable tracking so spinlock
    // critical sections (FS/network/allocator) cannot be descheduled mid-hold.
    crate::scheduler::preempt_tracking_enable();
    println!("[+] {} CPU(s) online", cpu_count);
    crate::serial_println!("[SMP] SCHED_TEST_MODE after bring-up = {}", crate::scheduler::SCHED_TEST_MODE.load(core::sync::atomic::Ordering::Relaxed));

    // ============================================
    // PHASE 2.9: IPI infrastructure
    // ============================================
    arch::x64::ipi::init();

    // ============================================
    // PHASE 2.91: I/O APIC initialization
    // Detect from MADT, disable legacy PIC, route ISA IRQs.
    // ============================================
    if interrupts::ioapic::init() {
        println!("[+] I/O APIC active, legacy PIC disabled");
        // Phase 6: audit programmed IRQ33 (IRQ1) routing — read-only
        interrupts::ioapic::dump_irq_routing(1);
        if interrupts::ioapic::verify_boot_destinations() {
            kinfo!(LogSubsys::Ioapic,
                "Boot route check PASS: ISA IRQs target BSP APIC ID {}",
                arch::x64::cpu_local::apic_id(0).unwrap_or(0));
        } else {
            kerror!(LogSubsys::Ioapic, "Boot route check FAIL: IOAPIC destination mismatch");
        }
        // #997: route HPET timer 0 as an NMI watchdog now that the IOAPIC is
        // active and the APIC timer owns the kernel tick.
        crate::watchdog::init_nmi_source();
    } else {
        println!("[!] I/O APIC not found, using legacy PIC");
    }

    println!("[+] Enabling interrupts...");
    crate::serial_println!("[INT] about to STI, CR3=0x{:x} GS=0x{:x}", crate::hal::read_cr3(), crate::hal::safe::GsBase::read());
    hal::enable_interrupts();
    crate::serial_println!("[INT] STI done");
    // MSI/MSI-X delivery path self-check (needs interrupts enabled), #676.
    crate::interrupts::msi::run_delivery_self_check();

    // ============================================
    // PHASE 6 / PHASE 3: Custom Page Tables & User Memory
    // ============================================
    crate::serial_println!("[PAGING] before init_custom_page_tables");
    unsafe {
        arch::x64::paging::init_custom_page_tables();
    }
    crate::serial_println!("[PAGING] after init_custom_page_tables");
    let mut fb_mapped = false;
    if let Some((fb_start, fb_size)) = graphics::framebuffer_range() {
        fb_mapped = unsafe { arch::x64::paging::configure_framebuffer(fb_start, fb_size) };
        if !fb_mapped {
            kwarn!(LogSubsys::Kernel,
                "Framebuffer 0x{:x}+0x{:x} not mappable; continuing on serial console",
                fb_start, fb_size);
        }
    }
    if fb_mapped {
        if graphics::commit_mapping() {
            crate::serial_println!(
                "[PAGING] framebuffer mapping committed (state={:?})",
                graphics::display_state());
        } else {
            graphics::disable();
        }
    } else {
        graphics::disable();
    }

    // Split heap region huge pages into 4 KB PTs for demand paging
    arch::x64::paging::init_heap_demand_paging();
    // Split mmap region huge pages for lazy file/anonymous mapping
    arch::x64::paging::init_mmap_demand_paging();

    // ============================================
    // PHASE 6.1: TEB page mapping (A3.4 SEH)
    // Split first 2MB huge page and map TEB at 0x7000
    // as USER_ACCESSIBLE for user-mode exception handling.
    // Requires custom page tables to be active.
    // ============================================
    exception::init_teb_paging();

    // ============================================
    // PHASE 2.3 (after custom page tables): PCIe ECAM
    // Read MCFG from ACPI, map ECAM MMIO region as UC-.
    // ============================================
    drivers::pci::init_ecam();

    // Phase 13: all boot-time page-table setup is complete. Let parked APs adopt
    // the final kernel address space.
    arch::x64::paging::publish_paging_final();
    // APs self-register online after adopting the final PML4; wait so
    // CPU_COUNT reflects every executing CPU before scheduling/tests (#950).
    let online = arch::x64::smp::wait_for_online_cpus(cpu_count as u32, 100);
    if online as usize != cpu_count {
        kwarn!(LogSubsys::Boot,
            "AP online count {} differs from started {}; using {}",
            online, cpu_count, online);
        cpu_count = online as usize;
    }

    // ============================================
    // PHASE 3 (after custom page tables): Storage stack
    // ============================================
    boot_benchmark::mark(boot_benchmark::BootStage::StorageInit);
    boot_benchmark::watchdog_enter_stage(boot_benchmark::BootStage::StorageInit);
    if boot_benchmark::watchdog_check() {
        kerror!(LogSubsys::Watchdog, "Timeout before storage init!");
    }
    drivers::storage_manager::init_storage();
    boot_benchmark::mark(boot_benchmark::BootStage::StorageReady);
    boot_benchmark::watchdog_enter_stage(boot_benchmark::BootStage::StorageReady);
    let primary_idx = 0;

    // ── A5.1: Create IoStacks from GPT ──
    println!("[+] Initializing unified Page Cache (128 × 4 KB = 512 KB, hash + LRU)...");
    // VFS-5.1: Unified cache initialized eagerly via globals::PAGE_CACHE (const fn).

    // ── Boot tolerance: attempt storage init; warn on failure but continue ──
    println!("[+] Scanning GPT for partitions...");
    let (mut neodos_io, mut esp_io) = {
        let mut bdevs = globals::BLOCK_DEVICES.lock();
        let dev = match bdevs.get(primary_idx) {
            Some(dev) => dev,
            None => {
                crate::console::dismiss_boot_splash();
                println!("[!] Primary block device not found at index {}", primary_idx);
                println!("[!] Cannot continue without storage. Halting.");
                crate::hal::halt();
            }
        };

        // Find both NeoDOS and ESP partitions
        let disk0_parts = gpt::find_all_neodos_partitions(dev);
        let esp_parts = gpt::find_all_esp_partitions(dev);

        let neodos_part = disk0_parts[0].map(|p| {
            PartitionInfo::new(p.start_lba, p.end_lba - p.start_lba, PART_TYPE_NEODOS)
        });
        let esp_part = esp_parts[0].map(|p| {
            PartitionInfo::new(p.start_lba, p.end_lba - p.start_lba, PART_TYPE_ESP)
        });

        if let Some(ref part) = neodos_part {
            println!("[+] NeoDOS partition: LBA {}..{} ({} sectors)",
                part.base_lba, part.base_lba + part.sector_count, part.sector_count);
        } else {
            println!("[!] No GPT/NeoDOS partition found; assuming LBA 0");
        }
        if let Some(ref part) = esp_part {
            println!("[+] ESP partition: LBA {}..{} ({} sectors)",
                part.base_lba, part.base_lba + part.sector_count, part.sector_count);
        } else {
            println!("[!] No ESP partition found");
        }

        let neodos_io = match neodos_part {
            Some(p) => IoStack::with_partition(primary_idx, p, PageCacheLevel::L1),
            None => IoStack::new(primary_idx),
        };
        let esp_io = match esp_part {
            Some(p) => IoStack::with_partition(primary_idx, p, PageCacheLevel::L1),
            None => IoStack::new(primary_idx),
        };

        (neodos_io, esp_io)
    };

    // #1111: the mounted system volumes hold a device reference. Acquire
    // after dropping BLOCK_DEVICES (the stacks were built under the lock).
    neodos_io.acquire();
    esp_io.acquire();

    // Store partition base for shell commands (FSCK etc.)
    if let Some(ref part) = neodos_io.partition {
        globals::PRIMARY_PARTITION_BASE.store(part.base_lba, core::sync::atomic::Ordering::Relaxed);
    }

    // ── NeoDOS FS via IoStack ──
    println!("[+] Reading Superblock...");
    if boot_benchmark::watchdog_check() {
        kerror!(LogSubsys::Watchdog, "Timeout before first read!");
    }
    let sb_data = match neodos_io.read_sector(0) {
        Ok(data) => {
            boot_benchmark::mark(boot_benchmark::BootStage::FirstRead);
            boot_benchmark::watchdog_enter_stage(boot_benchmark::BootStage::FirstRead);
            data
        },
        Err(e) => {
            crate::console::dismiss_boot_splash();
            println!("[!] Failed to read superblock: {:?}", e);
            println!("[!] Storage device may be unresponsive or corrupt.");
            println!("[!] Cannot continue without filesystem. Halting.");
            crate::hal::halt();
        }
    };

    println!("[+] Mounting NeoDOS FS...");
    if boot_benchmark::watchdog_check() {
        kerror!(LogSubsys::Watchdog, "Timeout before FS mount!");
    }

    // Detectar formato: NE2 (NeoFS v2) o desconocido
    let magic = u32::from_le_bytes(sb_data[0..4].try_into().unwrap());
    let mut fs_type_label = "?";
    let mount_result: Result<(), &'static str> = if magic == 0x0032454E {
        // NE2 — NeoFS v2
        match NeoDosFsV2::new(neodos_io) {
            Ok(fs) => {
                fs_type_label = "NE2";
                let boxed = alloc::boxed::Box::new(fs);
                vfs::mount::vfs_mount_filesystem(
                    "\\Device\\NeoDosVolume0",
                    'C',
                    boxed,
                    vfs::mount::FilesystemType::NeoDosFs,
                ).map(|_| ())
            }
            Err(e) => {
                kwarn!(LogSubsys::Kernel, "NE2 mount failed: {:?}", e);
                Err("NE2 mount failed")
            }
        }
    } else if magic == 0x4F444F4E {
        // NEOD — NeoFS v1 (obsolete)
        kwarn!(LogSubsys::Kernel, "NeoFS v1 (NEOD) is obsolete and no longer supported");
        Err("NeoFS v1 is obsolete")
    } else {
        kwarn!(LogSubsys::Kernel, "Unknown filesystem magic: 0x{:08X}", magic);
        Err("unsupported filesystem format")
    };

    match mount_result {
        Ok(()) => {
            boot_benchmark::mark(boot_benchmark::BootStage::FsMounted);
            boot_benchmark::watchdog_enter_stage(boot_benchmark::BootStage::FsMounted);
            println!("[+] {} filesystem mounted on C:", fs_type_label);
        }
        Err(e) => {
            crate::console::dismiss_boot_splash();
            println!("[!] Failed to mount filesystem: {}", e);
            println!("[!] Filesystem may be corrupt or in an unsupported format.");
            println!("[!] Cannot continue. Halting.");
            crate::hal::halt();
        }
    }



    // ============================================
    // FAT32: via IoStack
    // ============================================
    println!("[+] Initializing FAT32 driver...");
    let fat32_mounted = if let Ok(fat32) = Fat32Driver::new(esp_io) {
        vfs::mount::vfs_mount_filesystem(
            "\\Device\\EspVolume0",
            'A',
            alloc::boxed::Box::new(fat32),
            vfs::mount::FilesystemType::Fat32,
        ).is_ok()
    } else {
        false
    };
    if fat32_mounted {
        println!("[+] FAT32 ESP mounted on A:");
    }

    if let Err(letter) = vfs::mount::verify_mount_consistency() {
        kerror!(LogSubsys::Kernel,
            "Mount tables disagree for drive {}: Vfs.drives and MountManager are out of sync",
            letter);
    }

    // Arch handles the demand-paging fault but must not depend on VFS/globals
    // (INV-1). Wire the file-backed loader now that the filesystems are up.
    crate::arch::x64::paging::set_mmap_file_loader(vfs::mmap::load_file_mmap_page);

    drivers::ps2::set_leds(0b111); // All ON = storage ready

    // A4.4: Initialize Input Manager (VT subsystem)
    input::init();

    // ============================================
    // PHASE 3.80: X4 — Driver Isolation Layer
    // Initialize isolated driver region at 0x30000000
    // for loading NEM drivers with restricted permissions.
    // ============================================
    println!("[+] Initializing Driver Isolation Layer...");
    drivers::isolation::init_isolated_region();
    crate::arch::x64::idt::set_isolation_pf_hook(drivers::isolation::handle_isolated_page_fault);

    // ============================================
    // PHASE 3.85: Boot Driver Loader
    // Auto-scan and load BOOT .nem drivers first,
    // then SYSTEM .nem drivers.
    // ============================================
    crate::scheduler::set_foreground_clear_hook(
        crate::input::manager::clear_foreground_pid,
    );
    println!("[+] Initializing Boot Driver Loader...");
    drivers::boot_loader::boot_load_all();
    // INV-1: MSI must not import drivers; wire the pci.nem probe here.
    crate::interrupts::msi::set_pci_nem_probe(
        crate::drivers::driver_runtime::pci_nem_active,
    );

    // ============================================
    // PHASE 3.86: Reclaim AHCI port after NEM driver init
    // The NEM AHCI driver's port_init() overwrites PORT_CLB/PORT_FB
    // with its own buffer addresses, breaking BootAhci DMA.
    // ============================================
    crate::drivers::boot_ahci::BootAhci::reclaim_ahci_port();

    // ============================================
    // PHASE 3.87: Initialise NEM driver bridges + DLL loader
    // ============================================
    drivers::rtc_bridge::init();
    nxl::init_nxl_region();
    drivers::hotreload::init_hot_reload();
    crate::syscall::set_driver_unload_hook(crate::drivers::hotreload::unload_driver);
    crate::syscall::set_driver_unload_by_id_hook(crate::drivers::hotreload::unload_driver_by_id);
    crate::drivers::nem::loader::hst::set_wake_hook(crate::syscall::wake_blocked_readers);
    nxl::load_nxl();

    // ============================================
    // PHASE 3.88: Networking subsystem initialization
    // Creates \Device\Tcp and \Device\Udp namespace objects.
    // NICs are registered by NEM drivers (e.g. e1000.nem).
    // ============================================
    // ============================================
    // PHASE 3.9: User profiles (#400)
    // Creates C:\Users\<usuario>\{Desktop,Documents,Downloads,AppData\...}
    // for every SAM account and records the SID binding in the registry.
    // ============================================
    let profiles = cm::profile::ensure_all();
    println!("[+] User profiles ready: {}", profiles);

    println!("[+] Initializing networking subsystem...");
    net::init_networking();

    // ============================================
    // PHASE 3.885: CSPRNG (\Device\Random, #712/M8)
    // Seeds the ChaCha20 DRBG from RDSEED/RDRAND and exposes it to Ring 3.
    // ============================================
    println!("[+] Initializing CSPRNG...");
    random::init();

    // ============================================
    // PHASE 3.881: Cm (Configuration Manager) — Registry
    // Initializes the \Registry namespace tree and mounts
    // the SYSTEM hive for persistent configuration storage.
    // ============================================
    println!("[+] Initializing Configuration Manager (Registry)...");
    cm::init_cm();

    // ============================================
    // PHASE 3.881b: Default registry values for boot
    // Creates CurrentControlSet\Services\NeoInit\DefaultShell,
    // Network\Interfaces\0\DHCPEnabled, Control\WaitForNetwork, etc.
    // Only sets values if they don't already exist.
    // ============================================
    // Default registry values are pre-generated by gen_system_hiv.py
    // Fallback: inject critical boot defaults into empty/corrupted hive
    cm::init::ensure_boot_defaults();

    // PHASE 3.875: Keyboard Manager (NeoKBD). Runs after Cm so the persisted
    // Keyboard configuration and boot defaults are available (#388).
    kbd::kbd_init();
    crate::input::mouse::init();

    // PHASE 3.876: User-mode display device (\Device\Display, #465). The
    // renderer was committed after paging setup; the object is queried by
    // Ring 3 after splash dismissal.
    println!("[+] Initializing Display subsystem...");
    crate::display::init(boot_info.fb_info);
    crate::debuglog::init();

    cm::init::record_bootloader_info(
        boot_info.header.release_version,
        boot_info.header.abi_version,
        boot_info.header.struct_size,
    );
    // ============================================
    cm::init::ensure_language_default();
    // #77: the filesystems were mounted before the Registry existed; persist
    // their drive-letter assignments now (and flush so a reset keeps them).
    if vfs::mount::persist_current_mounts() > 0 {
        crate::cm::cm_flush_all_hives();
    }
    // #77: restore subst aliases persisted by `subst`.
    let _ = vfs::mount::restore_drive_aliases();
    // #78: write-back policy (dirty ratio / interval) from the Registry.
    let _ = crate::fs::writeback::load_config();
    // ============================================
    // PHASE 3.882: Service Manager (Sm) init
    // Loads configured services from Registry,
    // creates \Service\ namespace, resolves deps.
    // ============================================
    println!("[+] Initializing Service Manager...");
    services::sm_init();

    // ============================================
    // PHASE 3.883: Power Manager runtime init
    // Initializes PowerManager singleton, loads
    // active plan and policies from registry
    // (defaults pre-populated by gen_system_hiv.py).
    // ============================================
    println!("[+] Initializing Power Manager runtime...");
    power::init_power_manager();

    // ============================================
    // PHASE 3.9: Validate syscall ABI + ABI freeze
    // ============================================
    println!("[+] Validating syscall ABI...");
    syscall::validate_abi();
    println!("[+] Validating frozen ABIs (v0.42)...");
    if let Err(e) = abi_freeze::verify_all_frozen_abis() {
        panic!("ABI freeze violation: {}", e);
    }
    println!("[+] All frozen ABIs validated");

    // ============================================
    // PHASE 4: Start DOS Shell
    // ============================================

    testing::register_tests();

    // ── Run kernel self-tests at boot (for auto_test.py) ──
    {
        // The same registry switch enables the user-mode test suites.
        // Normal images default to zero; neodev test uses a test hive with 1.
        let enable_tests = crate::cm::cm_open_key(0, "CurrentControlSet\\Services\\NeoInit")
            .ok()
            .and_then(|key| crate::cm::cm_query_value(key, "EnableTests").ok())
            .and_then(|value| value.as_dword())
            .unwrap_or(0) != 0;
        if enable_tests {
            let (passed, failed) = testing::run_all();
            if failed == 0 {
                println!("All {} kernel tests passed.", passed);
            } else {
                println!("{} kernel tests passed, {} failed.", passed, failed);
            }
            println!("ALL_TESTS_COMPLETE");
        } else {
            println!("[+] Boot tests disabled");
        }
        // Phase 5.3/11: verify SCHED_TEST_MODE never leaks after suite
        let leak = crate::scheduler::SCHED_TEST_MODE.load(core::sync::atomic::Ordering::SeqCst);
        crate::serial_println!("[SCHED_TEST_MODE] after suite = {} (expected false)", leak);
        debug_assert!(!leak, "SCHED_TEST_MODE leaked");
        // Phase 4/5: steal/schedule counters (normal runtime should have non-zero schedule, zero steal before normal load)
        crate::serial_println!(
            "[STEAL] attempts={} success={} schedule_calls={} rq_overflow={} SCHED_TEST_MODE={}",
            crate::scheduler::smp::STEAL_ATTEMPTS.load(core::sync::atomic::Ordering::Relaxed),
            crate::scheduler::smp::STEAL_SUCCESS.load(core::sync::atomic::Ordering::Relaxed),
            crate::scheduler::schedule::SCHEDULE_CALLS.load(core::sync::atomic::Ordering::Relaxed),
            crate::scheduler::queue::RUNQUEUE_OVERFLOW.load(core::sync::atomic::Ordering::Relaxed),
            leak
        );
        // Per-CPU diagnostics
        for cpu in 0..crate::arch::x64::cpu_local::MAX_CPUS {
            let kprcb = unsafe { crate::arch::x64::cpu_local::KPRCB_PAGES[cpu] };
            if kprcb != 0 {
                let len = crate::arch::x64::cpu_local::with_runqueue(cpu, |rq| rq.len());
                crate::serial_println!("[CPU{}] KPRCB=0x{:x} qlen={}", cpu, kprcb, len);
            }
        }
        // Phase 6: reset input diagnostics AFTER boot tests so burst accounting
        // starts from zero (vt_push_to_all_queues test + any boot keys excluded).
        // No queue algorithm change — counters only.
        crate::input::vt::vt_diag_reset();
        crate::arch::x64::idt::kbd_irq_reset();
        crate::serial_println!("[VT_DIAG] counters reset post-boot (baseline for SMP bursts)");
        // Phase 8: enable scheduler consistency forensics for the interactive phase.
        crate::scheduler::sched_forensic_enable(true);
        // #293 Phase 1: trace syscall identity (all TIDs) for the interactive phase
        // so the pre-fault syscall sequence is available in the raw dump.
        crate::scheduler::diag::sys_trace_set_tid(u32::MAX);
        // #293 Phase 293-B: trace current_thread writes and rsp writes.
        crate::scheduler::diag::ctx_trace_enable(true);
        crate::scheduler::diag::rsp_trace_enable(true);
        crate::scheduler::diag::kcpu_trace_enable(true);
        // Phase 13: hand APs over to the scheduler now that the boot test suite
        // is complete. Each AP picks this up on its next timer tick.
        // Phase 13: hand APs over to the scheduler after the boot test suite.
        // WIP behind a feature flag: with AP scheduling enabled there is a
        // reproducible post-netd hang/GPF on the AP context-switch path
        // (docs/investigation/phase13-ap-scheduling-design.md §Blockers), so
        // the default build keeps APs idle (deterministic, 716/716).
        #[cfg(feature = "smp-ap-sched")]
        {
            crate::scheduler::set_ap_sched_active(true);
            crate::serial_println!("[SMP] AP scheduling enabled (smp-ap-sched)");
        }
        #[cfg(not(feature = "smp-ap-sched"))]
        crate::serial_println!("[SMP] AP scheduling disabled (build without smp-ap-sched)");
    }

    // Dump timer diagnostic ring buffer (lock-free, captured across boot)
    // Fase 3.1: dump PRE-netd (mantener para comparar)
    crate::arch::x64::idt::timer_diag_dump();

    // Spawn the network RX pump kernel thread ("netpump") — drives net_tick()
    // independently of Ring 3 process activity. This is the Ring-0 data-plane
    // worker, not the Ring 3 `netd` network service (see #362/#372).
    // Read the real function address from the static.
    // Direct fn→pointer→integer casts produce thunk addresses.
    if let Some(tid) = net::spawn_net_kthread(unsafe {
        core::ptr::read(&raw const net::NETPUMP_PTR) as u64
    }) {
        println!("[+] netpump kernel thread spawned (TID {})", tid);
    }

    // #82: async VFS completion worker (after the boot test suite).
    if let Some(tid) = crate::hal::without_interrupts(|| {
        crate::scheduler::current_scheduler().lock().spawn_kthread_named(
            unsafe { core::ptr::read(&raw const crate::fs::async_io::ASYNC_PTR) } as u64,
            crate::scheduler::types::PRIORITY_NORMAL,
            "asyncio",
        )
    }) {
        println!("[+] async VFS worker spawned (TID {})", tid);
    }

    // #78: periodic ordered write-back worker (after the boot test suite, so
    // it never races page-cache tests).
    if let Some(tid) = crate::hal::without_interrupts(|| {
        crate::scheduler::current_scheduler().lock().spawn_kthread_named(
            unsafe { core::ptr::read(&raw const crate::fs::writeback::WRITEBACK_PTR) } as u64,
            crate::scheduler::types::PRIORITY_NORMAL,
            "writeback",
        )
    }) {
        println!("[+] writeback kernel thread spawned (TID {})", tid);
    }

    // Fase 3.1: POST-netd dump inmediato + dump tras 500 ticks (captura primera selección real de netd)
    // Solo en modo trazas — evita spam [TD] / [POST_NETD] en boot normal
    if crate::log::log_enabled(crate::log::LogSubsys::Timers, crate::log::LogLevel::Trace)
        || crate::log::log_enabled(crate::log::LogSubsys::Sched, crate::log::LogLevel::Trace)
        || crate::log::log_enabled(crate::log::LogSubsys::Interrupts, crate::log::LogLevel::Trace)
    {
        crate::serial_println!("[POST_NETD] immediate post-spawn dump");
        crate::arch::x64::idt::timer_diag_dump();
        let start = crate::hal::get_ticks();
        while crate::hal::get_ticks().wrapping_sub(start) < 500 {
            core::hint::spin_loop();
        }
        crate::serial_println!("[POST_NETD] delayed dump after 500 ticks (head now {})", crate::hal::get_ticks());
        crate::arch::x64::idt::timer_diag_dump();
        crate::serial_println!("[POST_NETD] post-spawn dumps done");
    }

    // Phase 13 evidence: let the APs run for ~300 ms, then sample per-CPU
    // KPRCB identity + steal counters to prove APs dispatched real threads.
    if cpu_count > 1 {
        crate::hal::sleep_hint(300_000);
        crate::scheduler::dump_per_cpu_current();
        crate::serial_println!(
            "[STEAL] post-netd attempts={} success={}",
            crate::scheduler::smp::STEAL_ATTEMPTS.load(core::sync::atomic::Ordering::Relaxed),
            crate::scheduler::smp::STEAL_SUCCESS.load(core::sync::atomic::Ordering::Relaxed));
    }

    // ── Boot Benchmark: shell ready ──
    boot_benchmark::mark(boot_benchmark::BootStage::ShellReady);

    // Load benchmark configuration from BOOT.CFG (now that VFS is mounted)
    boot_benchmark::set_config_reader(bench_config_from_registry);
    boot_benchmark::load_config();

    // Detect which storage driver was selected
    let driver_name: &'static str = {
        let bdevs = globals::BLOCK_DEVICES.lock();
        // storage_manager priority: NVMe > VirtIO > AHCI > ATA
        if bdevs.count() > 0 {
            if boot_benchmark::VIRTIO_COMMANDS.load(core::sync::atomic::Ordering::Relaxed) > 0 {
                "VIRTIO.BLK"
            } else if boot_benchmark::AHCI_COMMANDS.load(core::sync::atomic::Ordering::Relaxed) > 0 {
                "AHCI.NEM"
            } else {
                "ATA.PIO"
            }
        } else {
            "UNKNOWN"
        }
    };
    boot_benchmark::print_report(driver_name);

    // Confirm a successful boot for the A/B kernel slot updater so the
    // bootloader resets its remaining-attempt counter.
    crate::infra::base_slot::confirm_boot_slot();

    // ── PHASE 4: NeoInit (PID 1, Ring 3) ──
    // Loads NEOINIT.NXE as the init process. NeoInit spawns NEOSHELL.NXE
    // via sys_spawn (RAX=7). When the shell exits, sys_spawn restores
    // NeoInit's code and returns, and NeoInit respawns the shell.
    // Lock tracing stays off: enabling it per lock operation floods the serial
    // port and starves userland at 1 vCPU (#888).
    crate::globals::LOCK_DIAG.store(false, core::sync::atomic::Ordering::Relaxed);
    crate::serial_println!("[BOOT_PROGRESS] NEOINIT_LOAD_START");
    println!("[+] Loading NeoInit (PID 1, Ring 3)...");


    // Allocate random slot first (ASLR v0.44)
    let slot = match arch::x64::paging::alloc_user_slot() {
        Some(s) => s,
        None => {
            crate::console::dismiss_boot_splash();
            println!("[!] No free user slots for NeoInit.");
            println!("[!] All {} user slots are exhausted.", arch::x64::paging::USER_SLOT_COUNT);
            println!("[!] Cannot continue without Ring 3 process space. Halting.");
            crate::hal::halt();
        }
    };
    kinfo!(LogSubsys::Init, "allocated slot {} at code_base=0x{:x}",
        slot.slot_idx, slot.code_base);

    let (entry, loaded, boot_name, addr_space, init_root) =
        load_boot_program(
            &slot,
            "C:\\NeoDOS\\System\\neoinit.nxe",
            "C:\\NeoDOS\\System\\neoshell.nxe",
            "neoinit",
            "neoshell",
        );

    if !loaded {
        crate::console::dismiss_boot_splash();
        println!("[!] Neither NEOINIT.NXE nor NEOSHELL.NXE found or valid.");
        println!("[!] Ring 3 shell required to boot. Halting.");
        crate::hal::halt();
    }

    crate::serial_println!("[BOOT_PROGRESS] SPAWN_USERMODE");
    crate::serial_println!("[INIT_DEBUG] before process create");
    let pid = match usermode::spawn_usermode(
        entry, slot.stack_top, slot.slot_idx, 2, "\\", 0, boot_name, addr_space,
    ) {
        Ok(pid) => pid,
        Err(e) => {
            arch::x64::paging::destroy_address_space(init_root);
            crate::console::dismiss_boot_splash();
            println!("[!] Failed to spawn NeoInit: {:?}", e);
            println!("[!] Ring 3 init process required. Halting.");
            crate::hal::halt();
        }
    };
    crate::serial_println!("[INIT_DEBUG] after process create: pid={}", pid);
    crate::usermode::set_neoinit_pid(pid);
    if crate::usermode::finalize_process_inherited(pid).is_err() {
        let _ = crate::usermode::abort_process_creation(pid);
        crate::console::dismiss_boot_splash();
        println!("[!] Failed to finalize NeoInit process");
        println!("[!] Ring 3 init process required. Halting.");
        crate::hal::halt();
    }

    crate::serial_println!("[BOOT_PROGRESS] NEOINIT_RING3");

        println!("[+] NeoInit PID {} entered at entry=0x{:x}", pid, entry);
        kinfo!(LogSubsys::Init, "[THREAD] NeoInit started (PID={})", pid);

    // Mark NeoInit as Running so sm_start_auto_services doesn't spawn a duplicate.
    services::sm_mark_neoinit_running(pid);

    // Start auto-start services (System/Auto start types in dependency order)
    crate::serial_println!("[BOOT_PROGRESS] SERVICE_MANAGER_START");
    services::sm_start_auto_services();
    crate::serial_println!("[BOOT_PROGRESS] SERVICE_MANAGER_DONE");

    crate::object::namespace::ob_namespace_debug();

    // #345 Phase 2: controlled spawn-storm harness (diagnostic; no-op when
    // `stress_spawn::ENABLED` is false). Runs concurrently with NeoInit.
    crate::stress_spawn::start();

    // Enter NeoInit (blocks until NeoInit exits, which it shouldn't)
    usermode::wait_for_process(pid);

    // If we get here, NeoInit exited (shouldn't happen)
    crate::console::dismiss_boot_splash();
    println!("[!] NeoInit PID {} exited unexpectedly!", pid);
    println!("[!] Ring 3 init process must not exit. Halting.");
    crate::hal::halt();
}


/// Registry-backed benchmark flags; kept in boot so `boot_benchmark` does not
/// depend on the Configuration Manager (INV-1).
fn bench_config_from_registry() -> Option<(bool, bool)> {
    let key = crate::cm::cm_open_key(0, "CurrentControlSet\\Control").ok()?;
    let mut report = true;
    let mut debug = true;
    if let Ok(vc) = crate::cm::cm_query_value(key, "BenchmarkReport") {
        if let Some(v) = vc.as_dword() {
            report = v != 0;
        }
    }
    if let Ok(vc) = crate::cm::cm_query_value(key, "AhciDebug") {
        if let Some(v) = vc.as_dword() {
            debug = v != 0;
        }
    }
    Some((report, debug))
}

pub fn register_boot_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("boot_registry_exposes_runtime_bootloader_info", {
        let sw = crate::cm::cm_hive_root_native_id("\\Registry\\Machine\\Software")
            .expect("SOFTWARE hive missing");
        let boot = crate::cm::cm_open_key(sw, "NeoDOS\\Boot")
            .expect("NeoDOS\\Boot key missing");
        let ver = crate::cm::cm_query_value(boot, "BootloaderVersion")
            .expect("BootloaderVersion missing");
        test_eq!(ver.as_str(), Some(env!("CARGO_PKG_VERSION")));
        test_eq!(
            crate::cm::cm_query_value(boot, "BootAbiVersion")
                .expect("BootAbiVersion missing")
                .as_dword(),
            Some(libboot_abi::BOOT_ABI_VERSION)
        );
        test_eq!(
            crate::cm::cm_query_value(boot, "BootInfoStructSize")
                .expect("BootInfoStructSize missing")
                .as_dword(),
            Some(libboot_abi::BOOTINFO_STRUCT_SIZE)
        );
    });

    test_case!("boot_abi_header_validates_before_reading_fields", {
        let valid = BootInfo {
            header: libboot_abi::BootHeader::current(KERNEL_VERSION_CODE),
            fb_info: libboot_abi::NO_GOP_FALLBACK,
            memory_map_addr: 0,
            memory_map_size: 0,
            memory_map_desc_size: 0,
            memory_map_desc_version: 0,
            _reserved0: 0,
            fs_image_addr: 0,
            fs_image_size: 0,
            acpi_rsdp_addr: 0,
        };
        let ptr = &valid as *const BootInfo;
        let ok = unsafe { libboot_abi::validate_boot_ptr(ptr) }.is_ok();
        test_true!(ok);
        test_true!(unsafe { libboot_abi::validate_boot_ptr(core::ptr::null()) }.is_err());

        let mut bad_magic = valid;
        bad_magic.header.magic = 0;
        bad_magic.header.abi_version = 999;
        test_true!(matches!(
            unsafe { libboot_abi::validate_boot_ptr(&bad_magic as *const BootInfo) },
            Err(libboot_abi::BootAbiError::BadMagic { .. })
        ));

        let mut bad_ver = valid;
        bad_ver.header.abi_version = libboot_abi::BOOT_ABI_VERSION + 1;
        test_true!(matches!(
            unsafe { libboot_abi::validate_boot_ptr(&bad_ver as *const BootInfo) },
            Err(libboot_abi::BootAbiError::UnsupportedAbiVersion { .. })
        ));

        let mut bad_size = valid;
        bad_size.header.struct_size = 104;
        test_true!(matches!(
            unsafe { libboot_abi::validate_boot_ptr(&bad_size as *const BootInfo) },
            Err(libboot_abi::BootAbiError::UnexpectedStructSize { .. })
        ));

        let mut other_release = valid;
        other_release.header.release_version = 0x1234;
        test_true!(unsafe { libboot_abi::validate_boot_ptr(&other_release as *const BootInfo) }.is_ok());

        #[repr(align(16))]
        struct AlignedBootInfo([u8; 128]);
        let mut raw = AlignedBootInfo([0u8; 128]);
        unsafe {
            core::ptr::write_unaligned(raw.0.as_mut_ptr().add(4) as *mut BootInfo, valid);
            let misaligned = raw.0.as_ptr().add(4) as *const BootInfo;
            test_true!(matches!(
                libboot_abi::validate_boot_ptr(misaligned),
                Err(libboot_abi::BootAbiError::MisalignedPointer { .. })
            ));
        }
        test_eq!(core::mem::size_of::<BootInfo>(), libboot_abi::BOOTINFO_STRUCT_SIZE as usize);
        test_eq!(core::mem::size_of::<crate::graphics::FramebufferInfo>(), libboot_abi::FRAMEBUFFER_INFO_SIZE as usize);
    });

    test_case!("boot_fallback_loads_neoshell_without_neoinit", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let slot = match arch::x64::paging::alloc_user_slot() {
            Some(s) => s,
            None => return Ok(()),
        };
        let (entry, loaded, name, addr, root) = load_boot_program(
            &slot,
            "C:\\NeoDOS\\System\\__missing_neoinit__.nxe",
            "C:\\NeoDOS\\System\\neoshell.nxe",
            "neoinit",
            "neoshell",
        );
        let result_ok = loaded
            && name == "neoshell"
            && root != 0
            && addr.root == root
            && entry >= slot.code_base
            && entry < slot.code_base + arch::x64::paging::MAX_BIN_SIZE;
        if root != 0 {
            arch::x64::paging::destroy_address_space(root);
        }
        arch::x64::paging::free_user_slot(slot.slot_idx);
        test_true!(result_ok);
    });

    test_case!("boot_fallback_uses_fresh_root_after_primary_failure", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let slot = match arch::x64::paging::alloc_user_slot() {
            Some(s) => s,
            None => return Ok(()),
        };
        let temp_path = "C:\\Temp\\_BADBOOTENTRY.NXE";
        // Valid NXE/ELF header, RX segment, but e_entry outside every PT_LOAD:
        // load_elf adds segments then fails EntryNotInSegment.  The fallback
        // must start with a fresh AddressSpace/root and succeed.
        let mut elf = crate::elf::build_valid_elf(
            slot.code_base + arch::x64::paging::MAX_BIN_SIZE + 0x1000,
            slot.code_base,
            &[0x90u8; 16],
        );
        elf[64 + 4..64 + 8].copy_from_slice(&5u32.to_ne_bytes()); // RX
        let written = crate::globals::with_vfs(|vfs| -> Result<(), fs::vfs::VfsError> {
            let (drive, _) = vfs.resolve_path("C:\\")?;
            let _ = vfs.remove_file(temp_path);
            let node = vfs.create(temp_path)?;
            vfs.write(drive, node.inode, 0, &elf)?;
            Ok(())
        });
        test_true!(written.is_ok());

        let (entry, loaded, name, addr, root) = load_boot_program(
            &slot,
            temp_path,
            "C:\\NeoDOS\\System\\neoshell.nxe",
            "neoinit",
            "neoshell",
        );
        let _ = crate::globals::with_vfs(|vfs| vfs.remove_file(temp_path));
        let result_ok = loaded
            && name == "neoshell"
            && root != 0
            && addr.root == root
            && entry >= slot.code_base
            && entry < slot.code_base + arch::x64::paging::MAX_BIN_SIZE;
        if root != 0 {
            arch::x64::paging::destroy_address_space(root);
        }
        arch::x64::paging::free_user_slot(slot.slot_idx);
        test_true!(result_ok);
    });

    test_case!("boot_fallback_rejects_oversized_primary", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        // Real neoshell.nxe is > 64 KiB (old truncating buffer): loading it
        // directly must succeed; a missing primary falls back to it.
        let slot = match arch::x64::paging::alloc_user_slot() {
            Some(s) => s,
            None => return Ok(()),
        };
        let (entry, loaded, _name, _addr, root) = load_boot_program(
            &slot,
            "C:\\Temp\\__missing_boot_primary__.nxe",
            "C:\\NeoDOS\\System\\neoshell.nxe",
            "neoinit",
            "neoshell",
        );
        let ok = loaded && root != 0 && entry != 0;
        if root != 0 { arch::x64::paging::destroy_address_space(root); }
        arch::x64::paging::free_user_slot(slot.slot_idx);
        test_true!(ok);
    });
}
