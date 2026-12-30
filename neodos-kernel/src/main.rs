#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]
#![feature(alloc_error_handler)]
#![feature(allocator_api)]
#![feature(strict_provenance)]
#![feature(ptr_fn_addr_eq)]
#![feature(unsigned_is_multiple_of)]
#![cfg_attr(test, feature(custom_test_frameworks))]
#![cfg_attr(test, test_runner(noop_test_runner))]
#![cfg_attr(test, reexport_test_harness_main = "test_main")]
#![allow(static_mut_refs)]

#[cfg(test)]
fn noop_test_runner(_tests: &[&dyn Fn()]) {
    loop {}
}

extern crate alloc;
use core::panic::PanicInfo;

#[macro_use]
pub mod log;

// Slab/heap allocator now live under `memory/`; keep `crate::{slab, allocator}`.
pub use memory::{allocator, slab};
mod boot;
mod arch;
mod hal;
mod console;
pub mod scheduler;
mod drivers;
mod buffer;
mod fs;
mod storage;
// VFS now lives under `fs/vfs`; keep the historical `crate::vfs` path.
pub use fs::vfs;
mod input;
mod graphics;
mod font_manager;
mod display;
// Font now lives under `graphics/font`; keep the historical `crate::font`.
pub use graphics::font;
// NEM format parser now lives under `drivers/nem/format`; keep `crate::nem`.
pub use drivers::nem::format as nem;
mod eventbus;
mod dpc;
mod memory;
mod slot_table;
pub mod syscall;
mod apc;
mod irp;
mod interrupts;
mod timers;
mod testing;
mod watchdog;  // A3.3 Watchdog subsystem
mod crash;
mod security;
mod exception;  // A3.4 SEH + Exception Dispatcher
mod urn;
// Power Manager now lives under `services/power`; keep `crate::power`.
pub use services::power;
mod object;
mod kwait;
mod net;
mod cm;
mod paths;
mod random;
mod debuglog;
mod services;
// Keyboard now lives under `input/kbd`; keep the historical `crate::kbd`.
pub use input::kbd;
mod stress_spawn; // #345 Phase 2 diagnostic spawn-storm harness
mod i18n_tests;
mod id_index; // NEODOS-05 (#635): O(1) id index (Obj table + scheduler)
// Cross-cutting infrastructure now lives under `infra/`.
mod infra;
pub use infra::{
    boot_benchmark, cpu, elf, globals, handle, invariants, lock_order, nxe,
    nxe_sign, trace, work_queue,
};
pub use boot::abi_freeze;
pub use syscall::{nxl, usermode};
pub use arch::x64::idt::panic_classification;

pub use libboot_abi::BootInfo;

pub const KERNEL_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const KERNEL_GIT_REV: &str = env!("NEODOS_GIT_REV");
/// Product codename, kept separate from the exported version string.
pub const KERNEL_CODENAME: &str = "The Rusty DOS Revival";

/// Project release code (`0x00MMmmPP`). Informational only: boot compatibility
/// is enforced through `libboot_abi::BOOT_ABI_VERSION` / `struct_size`, not
/// this value.
const KERNEL_VERSION_CODE: u32 = (59) << 8 | 0; // v0.59.0

/// Kernel's required boot ABI marker. The bootloader reads this ELF section
/// (`.neodos.boot`) and rejects an incompatible kernel before jumping to it.
#[used]
#[link_section = ".neodos.boot"]
static KERNEL_BOOT_ABI_MARKER: libboot_abi::BootAbiMarker = libboot_abi::KERNEL_BOOT_MARKER;

#[cold]
fn reject_boot_abi(err: libboot_abi::BootAbiError) -> ! {
    // Too early for the logging subsystem: signal via distinct keyboard LEDs
    // and raw serial, then halt without touching any BootInfo field.
    drivers::ps2::set_leds(err.led_pattern());
    arch::x64::init_serial();
    raw_serial_println!(
        "[BOOT] FATAL: incompatible BootInfo header: {:?} (expected magic={:#010x} abi={} struct_size={})",
        err,
        libboot_abi::BOOTINFO_MAGIC,
        libboot_abi::BOOT_ABI_VERSION,
        libboot_abi::BOOTINFO_STRUCT_SIZE
    );
    hal::disable_interrupts();
    hal::halt();
}

#[no_mangle]
#[link_section = ".text.entry"]
/// # Safety
///
/// This function is called directly by the bootloader after exiting UEFI boot services.
/// It must only be called once, with a `BootInfo` pointer provided by the bootloader.
/// The caller must ensure the boot info structure is readable and the system is in a
/// state suitable for kernel initialization (long mode enabled, page tables set up, etc.).
/// Only the stable header is validated before any remaining field is read.
pub unsafe extern "sysv64" fn rust_start(boot_info_ptr: *const BootInfo) -> ! {
    let boot_info = match libboot_abi::validate_boot_ptr(boot_info_ptr) {
        Ok(info) => info,
        Err(err) => reject_boot_abi(err),
    };
    boot::init(boot_info)
}
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    hal::disable_interrupts();

    let rsp = unsafe { crate::hal::raw::raw_read_rsp() };
    if !crate::panic_classification::claim_panic_owner(rsp | 1) {
        // Re-entrant panic (e.g. fault inside the panic path) or a concurrent
        // panic on another CPU: never recurse into the dump/locks. Emit one
        // lock-free line and park this CPU.
        crate::raw_serial_println!(
            "\n[PANIC] re-entrant/concurrent panic; owner=0x{:x} rsp={:#x}; halting this CPU",
            crate::panic_classification::panic_owner(), rsp);
        hal::halt();
    }

    // Switch to emergency mode before any graphics/serial work: normal console
    // and SERIAL1 output are suppressed, and the panic path only uses the
    // lock-free raw serial writer and try-locked best-effort framebuffer output.
    crate::arch::x64::serial::enter_emergency_mode();
    let class = crate::panic_classification::current_panic_class();

    // Essential serial diagnostics first, before touching graphics or any lock.
    crate::raw_serial_println!(
        "\n[PANIC] class={} rsp={:#x} msg={}",
        class.to_str(), rsp, info.message());
    crate::raw_serial_println!("\r\n!!! KERNEL PANIC (CLASS: {}) !!!", class.to_str());
    if let Some(location) = info.location() {
        crate::raw_serial_println!("Location: {}:{}", location.file(), location.line());
    }
    crate::raw_serial_println!("Message: {}", info.message());

    // Best-effort graphics: sets Emergency state and clears the splash only if
    // the commit happened and RENDERER try_lock succeeds. Never blocks.
    crate::console::reveal_boot_splash_for_panic();

    // Safe approximate RIP from the return address on the stack (validated).
    let rip = crate::crash::safe_stack_word(rsp).unwrap_or(0);
    // Crash dump to serial + RAM buffer; serial path is lock-free.
    crate::crash::dump_panic(rip, rsp);

    crate::scheduler::diag::dump_raw();
    crate::scheduler::diag::sys_dump_raw();
    crate::scheduler::diag::frame_dump_raw();
    crate::scheduler::diag::ctx_dump_raw();
    crate::scheduler::diag::rsp_dump_raw();
    crate::scheduler::diag::dr_dump_raw();
    crate::scheduler::diag::kcpu_dump_raw();
    crate::scheduler::diag::st_dump_raw(); // #345 Phase 2A stress trace
    crate::scheduler::diag::kstack::dump_raw(); // #476 H1 switch-out kstack tracking
    crate::slab::free_bad_dump(); // #476 FREE_BAD allocator ownership audit
    crate::scheduler::diag::iretq::dump_raw(); // #476 iretq frame audit
    crate::raw_serial_println!(
        "[VFS_STATE] owner_cpu={} owner_tid={} owner_pid={} owner_rip=0x{:x} owner_acq={} waiter_cpu={} waiter=0x{:x} waits={}",
        crate::scheduler::diag::vfs_owner_cpu(),
        crate::scheduler::diag::vfs_owner_tid(),
        crate::scheduler::diag::vfs_owner_pid(),
        crate::scheduler::diag::vfs_owner_rip(),
        crate::scheduler::diag::vfs_owner_acq(),
        crate::scheduler::diag::vfs_waiter_cpu(),
        crate::scheduler::diag::vfs_waiter_word(),
        crate::scheduler::diag::vfs_wait_count());
    crate::raw_serial_println!("[CORRELATION] last_DOUBLE_RUNNING_seq={}", crate::scheduler::diag::dr_last_seq());

    // Forensic dump: lock-free raw serial, no allocation.
    crate::panic_classification::dump_forensic_info();

    // Best-effort panic banner on the framebuffer (no alloc, try_lock only).
    crate::console::emergency_print_args(format_args!(
        "\r\n!!! KERNEL PANIC (CLASS: {}) !!!\r\n", class.to_str()));
    if let Some(location) = info.location() {
        crate::console::emergency_print_args(format_args!(
            "Location: {}:{}\r\n", location.file(), location.line()));
    }
    crate::console::emergency_print_args(format_args!(
        "Message: {}\r\n", info.message()));

    hal::halt();
}
