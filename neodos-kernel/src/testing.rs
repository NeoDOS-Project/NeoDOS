use alloc::vec::Vec;
use spin::Mutex;
use lazy_static::lazy_static;
use crate::serial_print;
use crate::serial_println;

type TestFn = fn() -> Result<(), &'static str>;

struct Test {
    name: &'static str,
    func: TestFn,
}

lazy_static! {
    static ref TESTS: Mutex<Vec<Test>> = Mutex::new(Vec::new());
}

pub fn register(name: &'static str, func: TestFn) {
    TESTS.lock().push(Test { name, func });
}

pub fn run_all() -> (usize, usize) {
    let mut passed = 0;
    let mut failed = 0;
    let tests = TESTS.lock();
    for test in tests.iter() {
        serial_print!("  TEST {} ... ", test.name);
        let result = crate::hal::without_interrupts(|| (test.func)());
        // Phase 5.3: assert SCHED_TEST_MODE is never left enabled after a test
        // (RAII guard must have reset it, even on early return / Err)
        debug_assert!(
            !crate::scheduler::SCHED_TEST_MODE.load(core::sync::atomic::Ordering::SeqCst),
            "SCHED_TEST_MODE still true after test {}",
            test.name
        );
        // Also visible check for release builds
        if crate::scheduler::SCHED_TEST_MODE.load(core::sync::atomic::Ordering::Relaxed) {
            serial_println!("FAIL: SCHED_TEST_MODE leaked after {}", test.name);
            failed += 1;
            // force reset for next tests
            crate::scheduler::SCHED_TEST_MODE.store(false, core::sync::atomic::Ordering::SeqCst);
            continue;
        }
        match result {
            Ok(()) => {
                serial_println!("PASS");
                passed += 1;
            }
            Err(msg) => {
                serial_println!("FAIL: {}", msg);
                failed += 1;
            }
        }
    }
    drop(tests);
    (passed, failed)
}

#[macro_export]
macro_rules! test_case {
    ($name:expr, $body:block) => {
        $crate::testing::register($name, || { $body; Ok(()) });
    };
}

#[macro_export]
macro_rules! test_eq {
    ($left:expr, $right:expr $(,)?) => {
        if ($left) != ($right) {
            return Err(concat!(
                "assertion failed: ", stringify!($left), " == ", stringify!($right)
            ));
        }
    };
}

#[macro_export]
macro_rules! test_ne {
    ($left:expr, $right:expr $(,)?) => {
        if ($left) == ($right) {
            return Err(concat!(
                "assertion failed: ", stringify!($left), " != ", stringify!($right)
            ));
        }
    };
}

#[macro_export]
macro_rules! test_true {
    ($cond:expr $(,)?) => {
        if !($cond) {
            return Err(concat!(
                "assertion failed: expected true: ", stringify!($cond)
            ));
        }
    };
}

#[macro_export]
macro_rules! test_false {
    ($cond:expr $(,)?) => {
        if ($cond) {
            return Err(concat!(
                "assertion failed: expected false: ", stringify!($cond)
            ));
        }
    };
}

// ── IRQL tests ────────────────────────────────────────────────────

pub fn register_irql_tests() {
    use crate::hal::irql;

    test_case!("irql_raise_lower_passive_dispatch", {
        unsafe {
            let initial = irql::current_irql();
            test_eq!(initial, irql::PASSIVE_LEVEL);

            let old = irql::raise_irql(irql::DISPATCH_LEVEL);
            test_eq!(old & 0x7f, irql::PASSIVE_LEVEL);
            test_eq!(irql::current_irql(), irql::DISPATCH_LEVEL);

            irql::lower_irql(old);
            test_eq!(irql::current_irql(), irql::PASSIVE_LEVEL);
        }
    });

    test_case!("irql_page_fault_at_dispatch_panics", {
        unsafe {
            let initial = irql::current_irql();
            test_eq!(initial, irql::PASSIVE_LEVEL);

            let old = irql::raise_irql(irql::DISPATCH_LEVEL);
            test_eq!(irql::current_irql(), irql::DISPATCH_LEVEL);
            test_true!(irql::at_or_above_dispatch());

            irql::lower_irql(old);
            test_true!(!irql::at_or_above_dispatch());
        }
    });

    test_case!("irql_spinlock_implicit_raise", {
        use crate::hal::irql::IrqMutex;

        let mutex = IrqMutex::new(42u64);
        test_eq!(irql::current_irql(), irql::PASSIVE_LEVEL);

        {
            let mut guard = mutex.lock();
            test_eq!(irql::current_irql(), irql::DISPATCH_LEVEL);
            test_eq!(*guard, 42u64);
            *guard = 100;
            test_eq!(*guard, 100u64);
        }
        test_eq!(irql::current_irql(), irql::PASSIVE_LEVEL);

        let guard = mutex.lock();
        test_eq!(*guard, 100u64);
        drop(guard);
    });

    test_case!("irql_nesting_stack", {
        unsafe {
            test_eq!(irql::current_irql(), irql::PASSIVE_LEVEL);

            let old1 = irql::raise_irql(irql::DISPATCH_LEVEL);
            test_eq!(old1 & 0x7f, irql::PASSIVE_LEVEL);
            test_eq!(irql::current_irql(), irql::DISPATCH_LEVEL);

            let old2 = irql::raise_irql(irql::DIRQL_BASE);
            test_eq!(old2 & 0x7f, irql::DISPATCH_LEVEL);
            test_eq!(irql::current_irql(), irql::DIRQL_BASE);

            let old3 = irql::raise_irql(irql::HIGH_LEVEL);
            test_eq!(old3 & 0x7f, irql::DIRQL_BASE);
            test_eq!(irql::current_irql(), irql::HIGH_LEVEL);

            irql::lower_irql(old3);
            test_eq!(irql::current_irql(), irql::DIRQL_BASE);

            irql::lower_irql(old2);
            test_eq!(irql::current_irql(), irql::DISPATCH_LEVEL);

            irql::lower_irql(old1);
            test_eq!(irql::current_irql(), irql::PASSIVE_LEVEL);
        }
    });

    test_case!("irql_all_sixteen_levels_functional", {
        use crate::hal::raw::raw_read_rflags;
        use crate::hal::irql::{self, current_irql, raise_irql, lower_irql};
        struct RestoreContext { was_if: bool, test_mode: bool }
        impl Drop for RestoreContext {
            fn drop(&mut self) {
                x86_64::instructions::interrupts::disable();
                crate::scheduler::SCHED_TEST_MODE.store(
                    self.test_mode, core::sync::atomic::Ordering::Relaxed);
                if self.was_if {
                    x86_64::instructions::interrupts::enable();
                }
            }
        }
        let was_if = unsafe { raw_read_rflags() } & 0x200 != 0;
        let test_mode = crate::scheduler::SCHED_TEST_MODE
            .load(core::sync::atomic::Ordering::Relaxed);
        crate::scheduler::SCHED_TEST_MODE.store(true, core::sync::atomic::Ordering::Relaxed);
        if !was_if {
            x86_64::instructions::interrupts::enable();
        }
        let _restore = RestoreContext { was_if, test_mode };
        test_eq!(current_irql(), irql::PASSIVE_LEVEL);
        for level in 0..=irql::MAX_IRQL {
            let token = unsafe { raise_irql(level) };
            test_eq!(current_irql(), level);
            let if_on = unsafe { raw_read_rflags() } & 0x200 != 0;
            if level >= irql::DISPATCH_LEVEL {
                test_true!(!if_on);
            } else {
                test_true!(if_on);
            }
            unsafe { lower_irql(token) };
            test_eq!(current_irql(), irql::PASSIVE_LEVEL);
            test_true!(unsafe { raw_read_rflags() } & 0x200 != 0);
        }
        // Out-of-range requests saturate to HIGH_LEVEL and restore cleanly.
        let token = unsafe { raise_irql(200) };
        test_eq!(current_irql(), irql::HIGH_LEVEL);
        unsafe { lower_irql(token) };
        test_eq!(current_irql(), irql::PASSIVE_LEVEL);
    });

    test_case!("irql_dirql_vector_mapping_covers_three_to_eleven", {
        use crate::hal::irql::{dirql_for_vector, DIRQL_BASE, DIRQL_HIGHEST, DIRQL_COUNT};
        let mut seen = [false; 16];
        for v in 32u8..=40 {
            let d = dirql_for_vector(v);
            test_true!(d >= DIRQL_BASE && d <= DIRQL_HIGHEST);
            seen[d as usize] = true;
        }
        // MSI-range vectors also map inside the DIRQL window.
        for v in [44u8, 48, 49, 100, 200, 255] {
            let d = dirql_for_vector(v);
            test_true!(d >= DIRQL_BASE && d <= DIRQL_HIGHEST);
        }
        let mut covered = 0u8;
        for l in DIRQL_BASE..=DIRQL_HIGHEST {
            if seen[l as usize] { covered += 1; }
        }
        test_eq!(covered, DIRQL_COUNT);
        test_eq!(DIRQL_COUNT, 9);
    });

    test_case!("irql_profile_interrupt_runs_at_profile_level", {
        use crate::hal::x64::irql::{self, current_irql};
        let (count1, rip1, observed1) = crate::arch::x64::idt::request_profile_sample();
        test_true!(rip1 != 0);
        test_eq!(observed1, irql::PROFILE_LEVEL);
        let (count2, _rip2, observed2) = crate::arch::x64::idt::request_profile_sample();
        test_eq!(count2, count1 + 1);
        test_eq!(observed2, irql::PROFILE_LEVEL);
        test_eq!(current_irql(), irql::PASSIVE_LEVEL);
    });

    test_case!("irql_preemption_threshold", {
        unsafe {
            test_eq!(irql::current_irql(), irql::PASSIVE_LEVEL);

            // Raising to same level — no-op
            let old = irql::raise_irql(irql::PASSIVE_LEVEL);
            test_eq!(old & 0x7f, irql::PASSIVE_LEVEL);
            test_eq!(irql::current_irql(), irql::PASSIVE_LEVEL);
            irql::lower_irql(old);

            // Raising to DISPATCH
            let old = irql::raise_irql(irql::DISPATCH_LEVEL);
            test_eq!(old & 0x7f, irql::PASSIVE_LEVEL);
            test_eq!(irql::current_irql(), irql::DISPATCH_LEVEL);

            // Raising again to DISPATCH — returns current level as old
            let old2 = irql::raise_irql(irql::DISPATCH_LEVEL);
            test_eq!(old2 & 0x7f, irql::DISPATCH_LEVEL);
            test_eq!(irql::current_irql(), irql::DISPATCH_LEVEL);

            irql::lower_irql(old);
            test_eq!(irql::current_irql(), irql::PASSIVE_LEVEL);
        }
    });
}

// ── Test registration (all suites) ─────────────────────────────────

pub fn register_tests() {
    crate::crash::register_crash_tests();
    crate::arch::x64::paging::register_slot_tests();
    crate::input::register_tests();
    crate::input::vt::register_tests();
    crate::scheduler::register_tests();
    crate::id_index::register_tests();
    crate::syscall::register_syscall_table_tests();
    crate::syscall::register_path_tests();
    crate::syscall::register_sync_tests();
    crate::syscall::register_cm_syscall_tests();
    crate::syscall::util::register_util_tests();
    crate::syscall::register_ob_stats_tests();
    crate::cm::profile::register_profile_service_tests();
    crate::paths::register_tests();
    crate::random::register_tests();
    crate::syscall::register_ob_set_tests();
    crate::syscall::register_ob_query_tests();
    crate::syscall::register_destroy_tests();
    crate::syscall::register_driver_create_tests();
    crate::syscall::register_ob_boundary_tests();
    crate::syscall::register_ob_wait_tests();
    crate::syscall::register_mmap_tests();
    crate::nem::register_nem_tests();
    crate::elf::register_elf_tests();
    crate::nxe::register_nxe_tests();
    crate::nxe_sign::register_nxe_sign_tests();
    crate::nxl::register_nxl_tests();
    crate::eventbus::register_tests();
    crate::drivers::caps::register_cap_tests();
    crate::drivers::isolation::register_isolation_tests();
    crate::drivers::driver_runtime::register_driver_certification_tests();
    crate::drivers::boot_loader::register_boot_loader_tests();
    crate::drivers::nem::v3loader::register_v3_loader_tests();
    crate::drivers::nem::net_bridge::register_net_bridge_tests();
    crate::drivers::abi::register_abi_tests();
    crate::drivers::dependency::register_dependency_tests();
    crate::drivers::pci::register_tests();
    crate::drivers::register_registry_tests();
    crate::fs::btree::register_btree_tests();
    crate::fs::vfs::gpt::register_gpt_tests();
    crate::fs::vfs::partition::register_partition_tests();
    crate::fs::vfs::register_lookup_cache_tests();
    crate::fs::crash_dump::register_crash_dump_tests();
    crate::fs::writeback::register_tests();
    crate::fs::overlay::register_tests();
    crate::fs::notify::register_tests();
    crate::fs::async_io::register_tests();
    crate::storage::register_tests();
    crate::fs::freelist::register_freelist_tests();
    crate::fs::snapshot::register_snapshot_tests();
    crate::fs::neodos_dir::register_dir_tests();
    crate::fs::neodos_v2::register_neodos_v2_tests();
    crate::fs::fsck::register_fsck_tests();
    crate::object::register_object_tests();
    crate::object::pipe::register_tests();
    crate::object::timer::register_timer_tests();
    crate::object::semaphore::register_semaphore_tests();
    crate::object::section::register_section_tests();
    crate::slot_table::register_tests();
    crate::vfs::mount::register_mount_tests();
    crate::vfs::io::register_tests();
    crate::work_queue::register_tests();
    crate::dpc::register_tests();
    crate::irp::register_tests();
    crate::apc::register_tests();
    crate::drivers::hotreload::register_hotreload_tests();
    crate::handle::register_tests();
    crate::buffer::page_cache::register_tests();
    // Per-CPU data structure tests (A1.1)
    crate::arch::x64::cpu_local::register_cpu_local_tests();
    // SMP tests (A1.5)
    crate::arch::x64::smp::register_smp_tests();
    // IPI infrastructure tests (A1.4)
    crate::arch::x64::ipi::register_ipi_tests();
    // Paging / TLB shootdown tests (#331)
    crate::arch::x64::paging::register_paging_tests();
    // Filesystem lock-order invariant tests (#343)
    crate::lock_order::register_tests();
    // HAL v0.4 raw/safe split tests (A2.3)
    crate::hal::tests::register_hal_tests();
    // IRQL framework tests (A2.4)
    register_irql_tests();
    // B4.4 B2 ANSI terminal tests
    crate::console::register_ansi_tests();
    // Console rendering / graphics-lock IRQ-safety regression tests
    crate::console::register_render_tests();
    // NT6 Security Reference Monitor tests
    crate::security::register_security_tests();
    // A2.1: PCIe ECAM tests
    crate::hal::pci::register_tests();
    // Bounded UART polling (panic/emergency serial reliability)
    crate::arch::x64::serial::register_tests();
    // HPET/MCFG ownership tests
    crate::timers::hpet::register_tests();
    // Timer source / HAL clock-rate consistency
    crate::timers::register_tests();
    // APIC timer calibration math + PIT reference divisor
    crate::timers::apic::register_tests();
    // A2.2: I/O APIC tests
    crate::interrupts::ioapic::register_tests();
    // MSI / MSI-X delivery tests (#676)
    crate::interrupts::msi::register_msi_tests();
    // NT5.5: Unified resource namespace (URN) tests
    crate::urn::register_urn_tests();
    // A3.3: Watchdog subsystem tests
    crate::watchdog::register_watchdog_tests();
    // A3.4: SEH + Exception Dispatcher tests
    crate::exception::dispatcher::register_exception_tests();
    // Exceptions/IST self-tests (#996, #998, #999, #1000)
    crate::arch::x64::idt::selftest::register_tests();
    // v0.42: KWait Unified Wait Engine tests
    crate::kwait::register_kwait_tests();
    // v0.42: ABI Freeze verification tests
    crate::abi_freeze::register_abi_freeze_tests();
    // B3.1/B3.2: Networking tests
    crate::net::register_net_tests();
    // A5.2: VirtIO Block driver tests
    crate::drivers::virtio_blk::register_tests();
    // AHCI DMA length guard (#965)
    crate::drivers::hw::ahci::register_tests();
    crate::drivers::hw::ps2::register_tests();
    crate::drivers::hw::nvme::register_tests();
    crate::graphics::register_tests();
    crate::graphics::font::register_tests();
    crate::font_manager::register_tests();
    crate::display::register_display_tests();
    // B2.1 Z6: Registry hive database (Cm) tests
    crate::cm::register_cm_tests();
    crate::cm::timezone::register_timezone_tests();
    // SM-001: Service Manager tests
    crate::services::register_service_tests();
    // PM-PHASE1: HAL ACPI reboot/FADT/S5 primitives
    crate::power::acpi::register_pm_tests();
    // PM-PHASE2: Power Manager kernel core
    crate::power::register_tests();
    // Memory stress tests
    crate::memory::register_stress_tests();
    // UTF-8 tests
    register_utf8_tests();
    // Allocator basic tests
    register_alloc_tests();
    // Slab allocator tests
    register_slab_tests();
    // #476 allocator FREE_BAD ownership detector tests
    crate::memory::register_free_bad_tests();
    crate::memory::buddy::register_buddy_tests();
    crate::boot::register_boot_tests();
    // NLT i18n format tests (shared libnlt)
    crate::i18n_tests::register_i18n_tests();
}

// ── UTF-8 tests ────────────────────────────────────────────────────

pub fn register_utf8_tests() {
    test_case!("utf8_valid_ascii", {
        let data = b"Hello World!";
        test_eq!(core::str::from_utf8(data), Ok("Hello World!"));
    });

    test_case!("utf8_valid_2byte", {
        let data = [0xC3, 0xA1];
        test_eq!(core::str::from_utf8(&data), Ok("á"));
    });

    test_case!("utf8_valid_3byte", {
        let data = [0xE2, 0x82, 0xAC];
        test_eq!(core::str::from_utf8(&data), Ok("€"));
    });

    test_case!("utf8_invalid_incomplete_seq", {
        let data = &[0xC3][..];
        test_true!(core::str::from_utf8(data).is_err());
    });

    test_case!("utf8_invalid_continuation", {
        let data = &[0xC3, 0x00][..];
        test_true!(core::str::from_utf8(data).is_err());
    });

    test_case!("utf8_empty", {
        test_eq!(core::str::from_utf8(b""), Ok(""));
    });
}

// ── Allocator basic tests ──────────────────────────────────────────

pub fn register_alloc_tests() {
    extern crate alloc;
    use alloc::boxed::Box;
    use alloc::vec::Vec;
    use alloc::string::String;

    test_case!("alloc_box_u64", {
        let b = Box::new(42u64);
        test_eq!(*b, 42);
    });

    test_case!("alloc_box_mutation", {
        let mut b = Box::new(100i32);
        *b = 200;
        test_eq!(*b, 200);
    });

    test_case!("alloc_vec_push", {
        let v = alloc::vec![1, 2, 3];
        test_eq!(v.len(), 3);
        test_eq!(v[0], 1);
        test_eq!(v[1], 2);
        test_eq!(v[2], 3);
    });

    test_case!("alloc_vec_with_capacity", {
        let v: Vec<u8> = Vec::with_capacity(100);
        test_eq!(v.capacity(), 100);
        test_eq!(v.len(), 0);
    });

    test_case!("alloc_string_from", {
        let s = String::from("hello");
        test_eq!(s.as_str(), "hello");
        test_eq!(s.len(), 5);
    });

    test_case!("alloc_string_push_str", {
        let mut s = String::from("foo");
        s.push_str("bar");
        test_eq!(s.as_str(), "foobar");
    });

    test_case!("alloc_string_format", {
        let s = alloc::format!("Answer: {}", 42);
        test_eq!(s.as_str(), "Answer: 42");
    });

    test_case!("alloc_vec_iter", {
        let v = alloc::vec![10, 20, 30];
        let mut sum = 0;
        for &n in &v {
            sum += n;
        }
        test_eq!(sum, 60);
    });
}

// ── Slab allocator tests ───────────────────────────────────────────

pub fn register_slab_tests() {
    extern crate alloc;
    use alloc::boxed::Box;
    use alloc::vec::Vec;
    use alloc::string::String;

    test_case!("slab_box_u8", {
        let b = Box::new(42u8);
        test_eq!(*b, 42);
    });

    test_case!("slab_box_u64", {
        let b = Box::new(0xDEAD_BEEFu64);
        test_eq!(*b, 0xDEAD_BEEF);
    });

    test_case!("slab_box_many_small", {
        for _ in 0..512 {
            let b = Box::new(0u8);
            test_eq!(*b, 0);
        }
    });

    test_case!("slab_box_many_64", {
        let mut vec = Vec::new();
        for i in 0..200 {
            vec.push(Box::new(i as u64));
        }
        for (i, b) in vec.iter().enumerate() {
            test_eq!(**b, i as u64);
        }
    });

    test_case!("slab_box_large_fallback", {
        let mut b = Box::new([0u8; 4096]);
        b[0] = 0xAA;
        b[4095] = 0xBB;
        test_eq!(b[0], 0xAA);
        test_eq!(b[4095], 0xBB);
    });

    test_case!("slab_string_heap", {
        let mut s = String::with_capacity(64);
        s.push_str("slab allocator test");
        test_eq!(s.as_str(), "slab allocator test");
    });

    test_case!("slab_vec_u32", {
        let mut v = Vec::new();
        for i in 0..500 {
            v.push(i as u32);
        }
        test_eq!(v.len(), 500);
        test_eq!(v[0], 0);
        test_eq!(v[499], 499);
    });

    test_case!("slab_mix_sizes", {
        let a = Box::new(1u8);
        let b = Box::new(2u16);
        let c = Box::new(3u32);
        let d = Box::new(4u64);
        let e = Box::new([5u8; 128]);
        test_eq!(*a, 1);
        test_eq!(*b, 2);
        test_eq!(*c, 3);
        test_eq!(*d, 4);
        test_eq!(e[0], 5);
        test_eq!(e[127], 5);
    });

    test_case!("slab_free_reuse", {
        let mut v: Vec<Box<u32>> = Vec::new();
        for i in 0..100 {
            v.push(Box::new(i));
        }
        core::mem::drop(v);
        let mut v2: Vec<Box<u32>> = Vec::new();
        for i in 0..100 {
            v2.push(Box::new(i * 10));
        }
        for (i, b) in v2.iter().enumerate() {
            test_eq!(**b, (i as u32) * 10);
        }
    });

    // #383: a large fallback allocation whose contents happen to contain the
    // bytes "SLAB" at a 4 KiB-aligned offset must still free correctly. Under
    // the old payload-magic heuristic the free was misrouted into a slab cache,
    // injecting a foreign pointer and corrupting the heap. With range routing
    // this must round-trip without corruption.
    test_case!("slab_383_fallback_with_slab_magic_bytes", {
        // 16 KiB is served by the fallback heap (larger than MAX_SLAB_SIZE).
        let mut b = Box::new([0u8; 16384]);
        // Plant "SLAB" at a 4 KiB-aligned offset inside the buffer.
        for page in 0..4 {
            let off = page * 4096;
            b[off] = b'S';
            b[off + 1] = b'L';
            b[off + 2] = b'A';
            b[off + 3] = b'B';
        }
        test_eq!(b[0], b'S');
        core::mem::drop(b);
        // Heap must still be usable and consistent after the free.
        let mut v: Vec<Box<u64>> = Vec::new();
        for i in 0..64 {
            v.push(Box::new(i));
        }
        for (i, x) in v.iter().enumerate() {
            test_eq!(**x, i as u64);
        }
    });
}