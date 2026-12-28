//! SMP (Symmetric Multi-Processing) initialization.
//!
//! Implements the INIT-SIPI-SIPI sequence to start Application Processors
//! (APs) and brings them into the kernel's 64-bit long mode.
//!
//! Boot flow:
//! 1. BSP allocates per-CPU KPRCB pages, stacks, and GDT/TSS pages
//! 2. BSP copies AP trampoline to physical address 0x8000 (vector 0x08)
//!    — SIPI vector = addr >> 12 = 0x08, NOT 0x80 (0x80000)
//! 3. BSP sends INIT IPI to all APs (excluding self)
//! 4. BSP waits 10 ms, then sends SIPI (vector = entry >> 12)
//! 5. APs wake in 16-bit real mode, set up PM32, jump to 64-bit entry
//! 6. Each AP sets GS base to its KPRCB, loads per-CPU IDT, signals ready
//! 7. BSP waits for all APs to signal ready, reports CPU count

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use spin::Mutex;

use crate::arch::x64::msr;
use crate::arch::x64::cpu_local as cpu_local_mod;

// ── Constants ────────────────────────────────────────────────────────────

/// Physical address for the AP trampoline code (must be < 1 MB for real mode).
/// FIX: was 0x80_0000 (8 MB) but SIPI vector 0x80 → 0x80000 (512 KB) mismatch → AP never started with -smp 2.
/// Correct: 0x8000 → vector 0x08 (0x08 * 0x1000 = 0x8000) — verified FASE 1.
const AP_TRAMPOLINE_ADDR: u64 = 0x8000;

/// SIPI vector derived from trampoline address (addr >> 12).
const AP_TRAMPOLINE_VECTOR: u8 = (AP_TRAMPOLINE_ADDR >> 12) as u8; // 0x08
const _: () = assert!(AP_TRAMPOLINE_VECTOR == 0x08);

/// Stack size per AP (16 KB).
pub const AP_STACK_SIZE: usize = 16384;

/// Max number of CPUs.
const MAX_CPUS: usize = cpu_local_mod::MAX_CPUS;

/// AP ICR (Interrupt Command Register) delivery status bit.
const ICR_DELIVERY_STATUS: u32 = 1 << 12;

/// AP ICR destination shorthand: all excluding self.
const ICR_SHORTHAND_ALL_EXCL_SELF: u32 = 3 << 18;

/// AP ICR delivery mode: INIT.
const ICR_MODE_INIT: u32 = 5 << 8;

/// AP ICR delivery mode: SIPI.
const ICR_MODE_SIPI: u32 = 6 << 8;

/// AP ICR trigger mode: edge.
const ICR_TRIGGER_EDGE: u32 = 0 << 15;

/// AP ICR level: assert.
const ICR_LEVEL_ASSERT: u32 = 1 << 14;

// ── Shared state ─────────────────────────────────────────────────────────

/// Lock for AP startup serialization.
static AP_STARTUP_LOCK: Mutex<()> = Mutex::new(());

/// Number of APs that have finished initialization.
static AP_READY_COUNT: AtomicU32 = AtomicU32::new(0);

/// Number of operational CPUs (same truth as `cpu_local::cpu_count()`).
static TOTAL_CPUS: AtomicU32 = AtomicU32::new(1); // BSP counts as 1

/// CPU count advertised by the MADT (0 when the MADT was unavailable).
static EXPECTED_CPUS: AtomicU32 = AtomicU32::new(0);

/// Physical addresses of per-CPU KPRCB pages (BSP writes, APs read).
static mut AP_KPRCB_PTRS: [u64; MAX_CPUS] = [0; MAX_CPUS];

/// Physical addresses of per-CPU stacks (BSP writes, APs read).
static mut AP_STACK_PTRS: [u64; MAX_CPUS] = [0; MAX_CPUS];

/// APIC IDs discovered during startup.
static mut AP_APIC_IDS: [u32; MAX_CPUS] = [0; MAX_CPUS];

/// Whether AP trampoline has been copied.
static TRAMPOLINE_READY: AtomicBool = AtomicBool::new(false);

/// FASE 3: Backup of original low-memory at 0x8000 before copy_trampoline.
static mut LOWMEM_BACKUP: [u8; 4096] = [0; 4096];
static LOWMEM_BACKUP_VALID: AtomicBool = AtomicBool::new(false);

/// Next CPU index for AP self-assignment (atomic, BSP pre-allocates 1..).
static NEXT_AP_CPU: AtomicUsize = AtomicUsize::new(1);

// ── AP trampoline (16-bit → 32-bit → 64-bit entry) ──────────────────────

// The AP trampoline is a small piece of 16-bit real-mode code that:
// 1. Sets up a temporary GDT for protected mode
// 2. Enters 32-bit protected mode
// 3. Loads a 64-bit code segment selector
// 4. Jumps to the 64-bit AP entry point
//
// This is copied to physical address 0x8000 (below 1 MB).
//
// We use `.set` directives to pre-compute all runtime addresses as
// single symbols, avoiding Rust's `global_asm!` limitation of one
// symbol per memory operand.
core::arch::global_asm!(
    ".section .text.ap_trampoline, \"ax\"",
    ".code16",
    ".global ap_trampoline_start",
    "ap_trampoline_start:",
    // Early marker: 'T' to serial 0x3F8
    "mov dx, 0x3F8",
    "mov al, 0x54", // 'T'
    "out dx, al",
    // Disable interrupts
    "cli",
    // Load GDT (flat 4 GB descriptors)
    "lgdt [ap_gdt_desc_rt]",
    // Enter protected mode (set CR0.PE)
    "mov eax, cr0",
    "or  eax, 1",
    "mov cr0, eax",
    // Far jump to 32-bit code
    ".byte 0x66, 0xEA",                   // ljmpl
    ".4byte ap_pm32_entry_rt",
    ".word 0x08",                          // CS = 0x08 (32-bit code)

    ".code32",
    "ap_pm32_entry:",
    // Marker 'P' for PM32
    "mov dx, 0x3F8",
    "mov al, 0x50",
    "out dx, al",
    // Set up data segments
    "mov ax, 0x10",
    "mov ds, ax",
    "mov es, ax",
    "mov fs, ax",
    "mov gs, ax",
    "mov ss, ax",

    // Read APIC ID from LAPIC ID register (MMIO at 0xFEE00000)
    "mov edi, 0xFEE00020",
    "mov eax, [edi]",
    "shr eax, 24",
    "and eax, 0xFF",
    // EAX = APIC ID

    // Load stack pointer for THIS AP from the per-APIC-ID stack table.
    // All APs share the trampoline, so a single stack pointer would make them
    // clobber each other. Table is indexed by APIC ID (QEMU: linear 0..N-1).
    "mov ebx, [ap_stack_table_rt + eax*4]",

    // Set RSP to the per-CPU stack
    "mov esp, ebx",
    // Marker '1' after stack
    "mov dx, 0x3F8",
    "mov al, 0x31",
    "out dx, al",

    // Enable PAE (CR4.PAE = bit 5)
    "mov eax, cr4",
    "or  eax, (1 << 5)",
    "mov cr4, eax",
    // Marker '2' after PAE
    "mov dx, 0x3F8",
    "mov al, 0x32",
    "out dx, al",

    // Load PML4 base (identity-mapped, set by BSP)
    "mov eax, [ap_pml4_ptr_rt]",
    "mov cr3, eax",
    // Marker '3' after CR3
    "mov dx, 0x3F8",
    "mov al, 0x33",
    "out dx, al",

    // Enable long mode (EFER.LME = bit 8) AND no-execute (EFER.NXE = bit 11).
    // NXE MUST be enabled before paging: the kernel's page tables set the NX
    // bit (63) on non-executable leaves. If NXE is clear, bit 63 is a reserved
    // bit and any access through such a PTE raises #PF(RSVD) -> #DF -> triple
    // fault. Whether the AP stack lands on an NX leaf is allocation-order
    // dependent, which is exactly the "AP-bringup layout cliff" (#522).
    "mov ecx, 0xC0000080",                 // IA32_EFER
    "rdmsr",
    "or  eax, (1 << 8) | (1 << 11)",       // LME | NXE
    "wrmsr",
    // Marker '4' after EFER
    "mov dx, 0x3F8",
    "mov al, 0x34",
    "out dx, al",

    // Enable paging (CR0.PG = bit 31) → enters compatibility mode
    "mov eax, cr0",
    "or  eax, (1 << 31)",
    "mov cr0, eax",
    // Marker '5' after paging
    "mov dx, 0x3F8",
    "mov al, 0x35",
    "out dx, al",

    // Far jump to 64-bit code — from 32-bit compat to 64-bit long mode
    // In 32-bit mode, far jmp is EA cd (ptr16:32) without 66 prefix
    ".byte 0xEA",
    ".4byte ap_lm64_entry_rt",
    ".word 0x18",                          // CS = 0x18 (64-bit code)

    ".code64",
    "ap_lm64_entry:",
    "cld",
    // Marker 'L' for LM64
    "mov dx, 0x3F8",
    "mov al, 0x4C",
    "out dx, al",
    // Set up 64-bit data segments
    "mov ax, 0x20",
    "mov ds, ax",
    "mov es, ax",
    "mov fs, ax",
    "mov gs, ax",
    "mov ss, ax",

    // Jump to Rust AP entry point
    "mov rdi, rsp",                        // arg0 = stack pointer
    "mov rax, [ap_entry_ptr_rt]",
    "call rax",

    // Should never return
    "cli",
    "hlt",

    // ── Pre-computed runtime addresses (offset from 0x8000) ──
    ".set ap_gdt_desc_rt, ap_gdt_desc - ap_trampoline_start + 0x8000",
    ".set ap_pm32_entry_rt, ap_pm32_entry - ap_trampoline_start + 0x8000",
    ".set ap_lm64_entry_rt, ap_lm64_entry - ap_trampoline_start + 0x8000",
    ".set ap_stack_table_rt, ap_stack_table - ap_trampoline_start + 0x8000",
    ".set ap_pml4_ptr_rt, ap_pml4_ptr - ap_trampoline_start + 0x8000",
    ".set ap_entry_ptr_rt, ap_entry_ptr - ap_trampoline_start + 0x8000",

    // ── Temporary GDT ──
    ".align 4",
    "ap_gdt:",
    // Entry 0: null descriptor
    ".8byte 0",
    // Entry 1: 32-bit code (0x08): base=0, limit=4GB, execute+read
    ".4byte 0x0000FFFF",
    ".4byte 0x00CF9A00",
    // Entry 2: 32-bit data (0x10): base=0, limit=4GB, read+write
    ".4byte 0x0000FFFF",
    ".4byte 0x00CF9200",
    // Entry 3: 64-bit code (0x18): L bit set, D=0
    ".4byte 0x0000FFFF",
    ".4byte 0x00AF9A00",
    // Entry 4: 64-bit data (0x20): read+write
    ".4byte 0x0000FFFF",
    ".4byte 0x00CF9200",
    "ap_gdt_end:",

    "ap_gdt_desc:",
    ".2byte ap_gdt_end - ap_gdt - 1",     // GDT limit
    ".4byte ap_gdt - ap_trampoline_start + 0x8000", // GDT base

    // ── Shared data (filled by BSP before sending SIPI) ──
    ".align 8",
    "ap_stack_table:",
    ".zero 256 * 4",                       // 32-bit stack pointers, indexed by 8-bit APIC ID
    "ap_pml4_ptr:",
    ".8byte 0",
    "ap_entry_ptr:",
    ".8byte 0",

    ".global ap_trampoline_end",
    "ap_trampoline_end:",
);

extern "C" {
    fn ap_trampoline_start();
    fn ap_trampoline_end();
    fn ap_stack_table();
    fn ap_pml4_ptr();
    fn ap_entry_ptr();
}

// ── LAPIC ICR (Interrupt Command Register) ───────────────────────────────

/// Write to the LAPIC ICR (Interrupt Command Register) to send an IPI.
///
/// # Safety
/// Requires LAPIC MMIO to be mapped and accessible.
unsafe fn lapic_write_icr(val: u64) {
    let apic_base = msr::read_apic_base_msr();
    if apic_base == 0 { return; }
    let icr_high = (apic_base + 0x310) as usize;
    let icr_low = (apic_base + 0x300) as usize;
    // Write high dword (destination)
    crate::hal::mmio::write32(icr_high, (val >> 32) as u32);
    // Wait for delivery status to clear
    loop {
        let status = crate::hal::mmio::read32(icr_low);
        if (status & ICR_DELIVERY_STATUS) == 0 { break; }
        crate::hal::raw::raw_pause();
    }
    // Write low dword (vector + mode)
    crate::hal::mmio::write32(icr_low, val as u32);
}

/// Send INIT IPI to all APs (excluding self).
unsafe fn send_init_ipi() {
    lapic_write_icr(
        (ICR_SHORTHAND_ALL_EXCL_SELF as u64)
        | (ICR_MODE_INIT as u64)
        | (ICR_TRIGGER_EDGE as u64)
        | (ICR_LEVEL_ASSERT as u64)
    );
}

/// Send SIPI with the given vector to all APs (excluding self).
/// Vector is the page number of the entry point (entry >> 12).
unsafe fn send_sipi(vector: u8) {
    // FASE 1: vector must equal AP_TRAMPOLINE_ADDR>>12 — assert
    debug_assert_eq!(vector, AP_TRAMPOLINE_VECTOR);
    lapic_write_icr(
        (ICR_SHORTHAND_ALL_EXCL_SELF as u64)
        | (ICR_MODE_SIPI as u64)
        | (ICR_TRIGGER_EDGE as u64)
        | (ICR_LEVEL_ASSERT as u64)
        | (vector as u64)
    );
}

/// Send SIPI to a specific APIC ID (targeted, not broadcast).
unsafe fn send_sipi_to(vector: u8, apic_id: u32) {
    debug_assert_eq!(vector, AP_TRAMPOLINE_VECTOR);
    lapic_write_icr(
        ((apic_id as u64) << 56)
        | (ICR_MODE_SIPI as u64)
        | (ICR_TRIGGER_EDGE as u64)
        | (ICR_LEVEL_ASSERT as u64)
        | (vector as u64)
    );
}

/// Send INIT IPI to a specific APIC ID.
unsafe fn send_init_to(apic_id: u32) {
    lapic_write_icr(
        ((apic_id as u64) << 56)
        | (ICR_MODE_INIT as u64)
        | (ICR_TRIGGER_EDGE as u64)
        | (ICR_LEVEL_ASSERT as u64)
    );
}

// ── 64-bit AP entry point (called from trampoline) ──────────────────────

/// Entry point for APs once they are in 64-bit long mode.
/// Called from the AP trampoline with RSP = per-CPU stack top.
///
/// This function:
/// 1. Sets GS base to the AP's KPRCB
/// 2. Loads per-CPU IDT
/// 3. Signals readiness to BSP
/// 4. Enters idle loop (HLT-based)
#[no_mangle]
pub extern "sysv64" fn ap_entry(stack_top: u64) -> ! {
    // ── Early raw markers: must appear even if serial_println deadlocks ──
    unsafe { core::arch::asm!("mov dx, 0x3F8; mov al, 0x41; out dx, al", out("dx") _, out("al") _, options(nomem, nostack)); } // 'A'
    // Minimal serial println without allocation lock? Try but ignore failure
    // Use raw out sequence for "AP_ENTRY" after A.
    unsafe { core::arch::asm!("mov dx, 0x3F8; mov al, 0x42; out dx, al", out("dx") _, out("al") _, options(nomem, nostack)); } // 'B'
    unsafe { core::arch::asm!("mov dx, 0x3F8; mov al, 0x43; out dx, al", out("dx") _, out("al") _, options(nomem, nostack)); } // 'C'

    // Determine our APIC ID (xAPIC MMIO 0xFEE00020)
    let my_apic = unsafe {
        let apic_base = msr::read_apic_base_msr();
        if apic_base != 0 {
            (crate::hal::mmio::read32((apic_base + 0x020) as usize) >> 24) & 0xFF
        } else {
            0
        }
    };

    // Find our CPU index: first try AP_APIC_IDS, then atomic fallback
    let my_cpu: usize = unsafe {
        let mut found: Option<usize> = None;
        for (i, &id) in AP_APIC_IDS.iter().enumerate().take(MAX_CPUS).skip(1) {
            if id == my_apic {
                found = Some(i);
                break;
            }
        }
        if let Some(i) = found { i } else {
            // Fallback: claim next free index atomically (works for -smp 2)
            // BSP is 0, next is 1
            let idx = NEXT_AP_CPU.fetch_add(1, Ordering::SeqCst);
            if idx < MAX_CPUS {
                AP_APIC_IDS[idx] = my_apic;
                idx
            } else {
                MAX_CPUS
            }
        }
    };
    if my_cpu >= MAX_CPUS {
        loop { unsafe { crate::hal::raw::raw_hlt_once(); } }
    }

    // Marker 'D' before GS
    unsafe { core::arch::asm!("mov dx, 0x3F8; mov al, 0x44; out dx, al", out("dx") _, out("al") _, options(nomem, nostack)); } // 'D'

    // Set GS base to our KPRCB — try AP_KPRCB_PTRS first, fallback to cpu_local KPRCB_PAGES
    unsafe {
        let mut kprcb_addr = AP_KPRCB_PTRS[my_cpu];
        if kprcb_addr == 0 {
            if let Some(p) = cpu_local_mod::kprcb_page(my_cpu) {
                kprcb_addr = p;
                AP_KPRCB_PTRS[my_cpu] = p;
            }
        }
        if kprcb_addr != 0 {
            msr::write_gs_base(kprcb_addr);
            // Update APIC ID in KPRCB
            let kprcb = kprcb_addr as *mut cpu_local_mod::Kprcb;
            (*kprcb).apic_id = my_apic;
            (*kprcb).cpu_id = my_cpu as u32;
        }
        // Marker 'E' after GS
        core::arch::asm!("mov dx, 0x3F8; mov al, 0x45; out dx, al", out("dx") _, out("al") _, options(nomem, nostack)); // 'E'
    }

    // Marker 'F' before increment — proves we reached here without faulting on GS
    unsafe { core::arch::asm!("mov dx, 0x3F8; mov al, 0x46; out dx, al", out("dx") _, out("al") _, options(nomem, nostack)); } // 'F'

    // ── CRITICAL: Signal readiness as early as possible ──
    // This must happen before any heap allocation (GDT/IDT) that could fault
    // and before STI on BSP. Goal of Phase 2 is strictly AP_READY_COUNT++.
    AP_READY_COUNT.fetch_add(1, Ordering::SeqCst);

    // Marker 'G' after increment
    unsafe { core::arch::asm!("mov dx, 0x3F8; mov al, 0x47; out dx, al", out("dx") _, out("al") _, options(nomem, nostack)); } // 'G'

    // FASE 5: log estado AP via raw serial (evitar lock de serial_println antes de AP_READY)
    // Emitir datos via raw out sin tomar spinlock: usar helpers de serial raw
    // Por ahora solo marcadores G/H; el serial_println se hará después de HLT estable si es necesario
    // crate::serial_println!("[AP_READY] cpu={} apic={} stack=0x{:x} GS=0x{:x}", my_cpu, my_apic, _stack_top, crate::hal::safe::GsBase::read());

    // P0.2: per-CPU GDT/TSS for this AP (was global TSS race) — best effort after ready
    // Hacerlo después de AP_READY_COUNT para no bloquear el handshake
    crate::arch::x64::gdt::init_ap(my_cpu);

    // Load the shared kernel IDT (captured by the BSP after `idt::init`).
    // The previous code loaded a freshly zeroed per-CPU page, so the first
    // interrupt on an AP would triple fault.
    {
        let desc = crate::arch::x64::idt::kernel_idt_descriptor();
        unsafe { crate::hal::raw::raw_lidt(&desc); }
    }

    // Also emit 'H' after GDT/IDT
    unsafe { core::arch::asm!("mov dx, 0x3F8; mov al, 0x48; out dx, al", out("dx") _, out("al") _, options(nomem, nostack)); } // 'H'

    // ── Phase 13: AP activation ──────────────────────────────────────────
    // The BSP finalizes paging after APs have been started
    // (init_custom_page_tables, demand paging, TEB, ECAM). Wait for that to
    // complete, then adopt the final kernel PML4 so this CPU shares the kernel
    // address space and the user window.
    while !crate::arch::x64::paging::paging_final() {
        unsafe { crate::hal::raw::raw_pause(); }
    }
    let pml4 = crate::arch::x64::paging::kernel_pml4();
    if pml4 != 0 {
        crate::hal::write_cr3(pml4);
    }

    // NEODOS-09 (#639): enable SMEP/SMAP/NXE on this AP too (BSP detected the
    // capabilities). Must run before any user-memory access on this CPU.
    unsafe { crate::arch::x64::features::enable_on_this_cpu(); }
    crate::arch::x64::fpu::init();

    // Register this CPU's idle Kthread and install it as the KPRCB current
    // context BEFORE enabling interrupts. `stack_top` is this AP's own
    // pre-allocated stack.
    let (_idle_tid, idle_ptr) = {
        let mut sched = crate::scheduler::current_scheduler().lock();
        match sched.register_ap_idle(my_cpu as u32, stack_top) {
            Some(v) => v,
            None => {
                drop(sched);
                loop { unsafe { crate::hal::raw::raw_hlt_once(); } }
            }
        }
    };

    // Enable this CPU's local APIC and start its periodic timer, then enable
    // interrupts. Until `AP_SCHED_ACTIVE` the timer handler early-returns, so
    // the AP idles without touching the scheduler (deterministic test suite).
    apic_enable_hook();
    if !apic_timer_hook() {
        loop { unsafe { crate::hal::raw::raw_hlt_once(); } }
    }
    // Do NOT enable interrupts here: `ap_enter_idle` installs the per-CPU
    // current thread and iretqs into `idle_task` with RFLAGS.IF=1. The AP
    // marks itself online at the top of `idle_task`, after the idle frame,
    // KPRCB identity and IF=1 are live (#950 D950-4).
    unsafe { ap_enter_idle(idle_ptr) }
}

/// Switch the AP into its idle Kthread's saved Ring0 frame and `iretq` into
/// `idle_task`. Mirrors the `exception_do_resched` tail. Never returns.
///
/// # Safety
/// `idle` must be a registered per-CPU idle Kthread with a valid fabricated
/// frame; interrupts may be enabled.
unsafe fn ap_enter_idle(idle: *mut crate::scheduler::Kthread) -> ! {
    let rsp = (*idle).rsp;
    let ks_top = (*idle).kernel_stack_top;
    let tid = (*idle).tid;
    let pid = (*idle).pid;
    crate::arch::x64::cpu_local::this_cpu_set_current_thread_site(idle, crate::scheduler::diag::SITE_SET_AP_IDLE);
    crate::arch::x64::cpu_local::this_cpu_set_current_pid(pid);
    crate::arch::x64::cpu_local::this_cpu_set_idle(true);
    crate::arch::x64::gdt::prepare_ring3_return(ks_top, tid, pid);
    core::arch::asm!(
        "cld",
        "mov rsp, {0}",
        "call {clr}",
        "pop rax",
        "pop rbx",
        "pop rcx",
        "pop rdx",
        "pop rsi",
        "pop rdi",
        "pop r8",
        "pop r9",
        "pop r10",
        "pop r11",
        "pop r12",
        "pop r13",
        "pop r14",
        "pop r15",
        "pop rbp",
        "iretq",
        in(reg) rsp,
        clr = sym crate::scheduler::diag::kstack::switch_out_clear,
        options(noreturn)
    );
}

// ── BSP: copy trampoline ────────────────────────────────────────────────

/// Copy the AP trampoline code to the target physical address with backup.
///
/// FASE 3: must not overwrite 0x8000 without saving original bytes.
/// Saves 4096 bytes at 0x8000 into LOWMEM_BACKUP before copy.
unsafe fn copy_trampoline() {
    let src = ap_trampoline_start as *const u8;
    let dst = AP_TRAMPOLINE_ADDR as *mut u8;
    let size = ap_trampoline_end as *const () as usize - ap_trampoline_start as *const () as usize;
    crate::serial_println!("[TRAMPOLINE] src=0x{:x} dst=0x{:x} size={} vec=0x{:x}", src as u64, dst as u64, size, AP_TRAMPOLINE_VECTOR);
    if size > 4096 {
        panic!("trampoline size {} > 4096 would overflow lowmem", size);
    }
    if size == 0 {
        panic!("trampoline size is 0");
    }
    debug_assert_eq!((AP_TRAMPOLINE_ADDR & 0xFFF), 0, "trampoline must be page-aligned for SIPI");
    debug_assert_eq!(AP_TRAMPOLINE_VECTOR as u64 * 0x1000, AP_TRAMPOLINE_ADDR, "vector*4K must equal addr (FASE 1)");
    // Backup original lowmem at 0x8000 (FASE 2/3)
    let backup_dst = LOWMEM_BACKUP.as_mut_ptr();
    core::ptr::copy_nonoverlapping(dst, backup_dst, size);
    LOWMEM_BACKUP_VALID.store(true, Ordering::SeqCst);
    crate::serial_println!("[TRAMPOLINE] backup 0x{:x} size {} saved", AP_TRAMPOLINE_ADDR, size);
    // Verify 0x8000 is within first MB and not overlapping kernel image (faSE 2)
    // EBDA at 0x9FC00, trampoline 0x8000-0x9000 safe, contiguous with TEB 0x7000
    core::ptr::copy_nonoverlapping(src, dst, size);
    // Verify copy
    if core::ptr::read_volatile(dst) != core::ptr::read_volatile(src) {
        crate::serial_println!("[TRAMPOLINE] WARNING copy verification failed first byte");
    }
    TRAMPOLINE_READY.store(true, Ordering::SeqCst);
    crate::serial_println!("[TRAMPOLINE] copy done, READY=true");
}

/// Restore lowmem backup (for debugging/shutdown).
#[allow(dead_code)]
unsafe fn restore_trampoline() {
    if !LOWMEM_BACKUP_VALID.load(Ordering::SeqCst) { return; }
    let size = ap_trampoline_end as *const () as usize - ap_trampoline_start as *const () as usize;
    let src = LOWMEM_BACKUP.as_ptr();
    let dst = AP_TRAMPOLINE_ADDR as *mut u8;
    core::ptr::copy_nonoverlapping(src, dst, size);
    crate::serial_println!("[TRAMPOLINE] restored {} bytes at 0x{:x}", size, AP_TRAMPOLINE_ADDR);
}

/// Patch the trampoline with shared data (PM L4, entry) and the per-APIC-ID
/// stack table.
///
/// # Safety
/// Must be called after copy_trampoline(). Stacks must be below 4 GiB (the
/// trampoline loads 32-bit stack pointers in protected mode).
unsafe fn patch_trampoline(pml4_ptr: u64, entry_ptr: u64) -> bool {
    let base = AP_TRAMPOLINE_ADDR;

    // Per-AP stack table, indexed by the real 8-bit APIC ID (32-bit entries;
    // stacks < 4 GiB).  IDs > 0xFF cannot be represented by the xAPIC ID
    // register read in the real-mode trampoline, so fail bring-up instead of
    // truncating/colliding stacks (#950 D950-3).
    let table_offset = (ap_stack_table as *const () as usize) - (ap_trampoline_start as *const () as usize);
    let pml4_offset = (ap_pml4_ptr as *const () as usize) - (ap_trampoline_start as *const () as usize);
    let entry_offset = (ap_entry_ptr as *const () as usize) - (ap_trampoline_start as *const () as usize);
    let mut valid = true;

    for cpu in 0..MAX_CPUS {
        let stack = AP_STACK_PTRS[cpu];
        if stack == 0 { continue; }
        let apic = AP_APIC_IDS[cpu];
        if apic == u32::MAX { continue; } // unused logical slot
        if apic > 0xFF {
            crate::serial_println!("[SMP] APIC ID {} for cpu {} exceeds xAPIC 8-bit range", apic, cpu);
            valid = false;
            continue;
        }
        let idx = apic as usize;
        let slot = (base + table_offset as u64 + (idx * core::mem::size_of::<u32>()) as u64) as *mut u32;
        core::ptr::write_volatile(slot, stack as u32);
    }
    if !valid {
        return false;
    }

    *((base + pml4_offset as u64) as *mut u64) = pml4_ptr;
    *((base + entry_offset as u64) as *mut u64) = entry_ptr;
    true
}

/// Quick check if APs might be present.
/// VirtualBox can hang on IPI delivery, so skip multi-CPU init
/// if the APIC version register suggests only 1 CPU.
unsafe fn detect_aps() -> bool {
    let apic_base = msr::read_apic_base_msr();
    crate::serial_println!("[SMP_DETECT] apic_base=0x{:x}", apic_base);
    if apic_base == 0 { crate::serial_println!("[SMP_DETECT] no apic_base → false"); return false; }
    // Check APIC version register
    let version = crate::hal::mmio::read32((apic_base + 0x030) as usize);
    crate::serial_println!("[SMP_DETECT] version=0x{:x} max_lvt={}", version, ((version>>16)&0xFF)+1);
    if version == 0xFFFFFFFF || version == 0 { crate::serial_println!("[SMP_DETECT] version 0/FFFF → false"); return false; }
    // Max LVT entries is a rough proxy; 0 or 1 means single CPU
    let max_lvt = ((version >> 16) & 0xFF) + 1;
    if max_lvt <= 1 { crate::serial_println!("[SMP_DETECT] max_lvt<=1 → false"); return false; }
    // Also check: if ICR delivery status never clears, there are no APs
    let start: u64;
    core::arch::asm!("rdtsc", out("eax") start, out("edx") _);
    let icr_low = (apic_base + 0x300) as usize;
    loop {
        let status = crate::hal::mmio::read32(icr_low);
        if (status & 0x1000) == 0 { crate::serial_println!("[SMP_DETECT] ICR clear → true"); break; } // ICR_DELIVERY_STATUS clear
        let now: u64;
        core::arch::asm!("rdtsc", out("eax") now, out("edx") _);
        if now.wrapping_sub(start) > 500_000 { // ~500 µs timeout
            crate::serial_println!("[SMP_DETECT] ICR timeout → false");
            return false;
        }
        core::hint::spin_loop();
    }
    crate::serial_println!("[SMP_DETECT] final true");
    true
}

// ── BSP: INIT-SIPI-SIPI sequence ────────────────────────────────────────

/// Wait for a specified number of milliseconds using HPET or port 0x80.
fn wait_ms(ms: u32) {
    crate::hal::sleep_hint(ms * 1000);
}

/// Detect the number of CPUs by reading the APIC version register
/// to find the maximum APIC ID.
fn detect_apic_id_count() -> u32 {
    unsafe {
        let apic_base = msr::read_apic_base_msr();
        if apic_base == 0 { return 1; }
        let version = crate::hal::mmio::read32((apic_base + 0x030) as usize);
        let max_lvt = ((version >> 16) & 0xFF) + 1;
        // Max LVT entries is a rough proxy for CPU count
        // In practice we use the APIC IDs we discover
        max_lvt.min(MAX_CPUS as u32)
    }
}

/// Read the current CPU's physical APIC ID from the xAPIC ID register.
pub fn read_current_lapic_id() -> u32 {
    unsafe {
        let base = msr::read_apic_base_msr() & !0xFFF;
        if base == 0 { return 0; }
        (crate::hal::mmio::read32((base + 0x20) as usize) >> 24) & 0xFF
    }
}

/// Physical APIC ID assigned to logical CPU 0 (the BSP).
pub fn bsp_apic_id() -> u32 {
    unsafe { AP_APIC_IDS[0] }
}

/// Wait until `ready` reaches the expected AP count (or exceeds zero when the
/// expected count is unknown).  Returns `(last_count, reached)`; the poll
/// callback is injectable so the late-AP and missing-AP paths can be unit
/// tested without rebooting.
fn wait_for_ready_count<F: FnMut()>(
    ready: &AtomicU32,
    expected_known: bool,
    expected_aps: u32,
    max_attempts: u32,
    mut wait_tick: F,
) -> (u32, bool) {
    let mut attempts = 0u32;
    loop {
        let count = ready.load(Ordering::SeqCst);
        let done = if expected_known { count >= expected_aps } else { count > 0 };
        if done || attempts >= max_attempts {
            return (count, done);
        }
        wait_tick();
        attempts += 1;
    }
}

/// Record the operational online CPU count in TOTAL_CPUS (monotonic; the
/// bitmap `ONLINE_MASK` is the source of truth).
pub fn note_cpu_online_count(count: u32) {
    TOTAL_CPUS.fetch_max(count, Ordering::SeqCst);
}

/// Pure highest online logical CPU id + 1 for an online bitmap (distinct from
/// the operational count when a middle CPU is missing).
pub fn online_index_bound(mask: u64) -> u32 {
    if mask == 0 { 0 } else { 64 - mask.leading_zeros() }
}

/// Pure operational count for an online bitmap.
pub fn total_cpus_for_mask(mask: u64) -> u32 {
    mask.count_ones()
}

/// Wait until `cpu_local::cpu_count()` reaches `target` or the timeout expires
/// (10 ms per attempt).  Returns the final online count.
pub fn wait_for_online_cpus(target: u32, max_attempts: u32) -> u32 {
    let mut attempts = 0u32;
    loop {
        let count = crate::arch::x64::cpu_local::cpu_count();
        if count >= target || attempts >= max_attempts {
            return count;
        }
        wait_ms(10);
        attempts += 1;
    }
}



/// Like [`init_smp`] but seeds logical-CPU APIC IDs from the MADT list.  This
/// removes the QEMU-specific assumption that APIC IDs are linear and BSP=0.
pub fn init_smp_with_ids(madt_ids: &[u32]) -> usize {
    let _lock = AP_STARTUP_LOCK.lock();

    kinfo!(crate::log::LogSubsys::Boot, "Starting SMP initialization...");

    // Step 1: Allocate per-CPU KPRCB pages
    cpu_local_mod::init_kprcb_pages();

    let bsp_apic = read_current_lapic_id();
    let mut ordered = [0u32; MAX_CPUS];
    let mut ordered_count = 0usize;
    ordered[ordered_count] = bsp_apic;
    ordered_count += 1;
    let mut expected_aps = 0u32;
    for &id in madt_ids {
        if id != bsp_apic && ordered_count < MAX_CPUS {
            ordered[ordered_count] = id;
            ordered_count += 1;
            expected_aps += 1;
        }
    }
    let expected_known = !madt_ids.is_empty();
    if expected_known {
        EXPECTED_CPUS.store((1 + expected_aps).min(MAX_CPUS as u32), Ordering::SeqCst);
    }

    // Fill AP_KPRCB_PTRS for all CPUs from cpu_local KPRCB_PAGES (FASE: was only BSP)
    unsafe {
        for cpu in 0..MAX_CPUS {
            if let Some(p) = cpu_local_mod::kprcb_page(cpu) {
                AP_KPRCB_PTRS[cpu] = p;
                AP_APIC_IDS[cpu] = if cpu < ordered_count {
                    ordered[cpu]
                } else if expected_known {
                    u32::MAX // not advertised by MADT; never launch a stack
                } else {
                    bsp_apic.wrapping_add(cpu as u32)
                };
            }
        }
    }

    // Get BSP's KPRCB page and set GS base
    if let Some(bsp_kprcb) = cpu_local_mod::kprcb_page(0) {
        unsafe {
            AP_KPRCB_PTRS[0] = bsp_kprcb;
            AP_APIC_IDS[0] = bsp_apic;
            (*((bsp_kprcb + 4) as *mut u32)) = bsp_apic;
            msr::write_gs_base(bsp_kprcb);
            cpu_local_mod::mark_cpu_online(0);
        }
        kinfo!(crate::log::LogSubsys::Boot, "BSP KPRCB at 0x{:x}, APIC id {}, GS base set", bsp_kprcb, bsp_apic);
    }
    crate::serial_println!("[SMP] KPRCB PTRS filled: [0]=0x{:x} [1]=0x{:x}", unsafe { AP_KPRCB_PTRS[0] }, unsafe { AP_KPRCB_PTRS[1] });

    crate::serial_println!("[SMP] calling dump_madt");
    madt_dump_hook();
    crate::serial_println!("[SMP] dump_madt done");

    // Trust the MADT when it is present: if only the BSP is enabled there is
    // no need to send INIT/SIPI broadcasts to non-existent APs.
    if expected_known && expected_aps == 0 {
        kinfo!(crate::log::LogSubsys::Boot, "MADT lists only the BSP; single CPU mode");
        TOTAL_CPUS.store(1, Ordering::SeqCst);
        return 1;
    }

    // Step 2: Detect AP count by checking if we have any APs
    // Send INIT IPI briefly and check ICR — in VirtualBox IPIs to non-existent APs
    // can hang, so we detect this early and skip AP startup.
    let has_aps = unsafe { detect_aps() };
    crate::serial_println!("[SMP] has_aps={}", has_aps);

    if !has_aps {
        kwarn!(crate::log::LogSubsys::Boot, "No APs detected (single CPU mode)");
        TOTAL_CPUS.store(1, Ordering::SeqCst);
        return 1;
    }

    // Step 3: Allocate stacks for APs
    let mut ap_stack_count = 0usize;
    unsafe {
        for (cpu, slot) in AP_STACK_PTRS.iter_mut().enumerate().take(MAX_CPUS).skip(1) {
            // AP_STACK_SIZE (16 KB) needs an order-2 contiguous buddy allocation.
            // The previous code used a single 4 KB `alloc_page()`, so `top` was
            // 12 KB past the allocated frame and the AP clobbered foreign memory
            // (KPRCBs/heap) — fatal once APs actually use the stack to schedule.
            match crate::memory::alloc_frames(2) {
                Some(base) => {
                    *slot = base + AP_STACK_SIZE as u64;
                    if !crate::scheduler::stack::register_live_stack(
                        base, *slot,
                    ) {
                        crate::memory::free_frames(base, 2);
                        *slot = 0;
                        break;
                    }
                    ap_stack_count += 1;
                    crate::serial_println!("[SMP] AP{} stack 0x{:x}..0x{:x}", cpu, base, *slot);
                }
                None => {
                    kerror!(crate::log::LogSubsys::Boot, "Failed to allocate stack for AP {}", cpu);
                    break;
                }
            }
        }
    }
    crate::serial_println!("[SMP] allocated {} AP stacks", ap_stack_count);

    // Step 4: Copy trampoline to low memory (FASE 3 backup)
    unsafe { copy_trampoline(); }

    // Step 5: Get PML4 physical address and AP entry pointer
    let pml4_phys = crate::hal::read_cr3() & !0xFFF;
    let ap_entry_ptr = ap_entry as *const () as u64;
    crate::serial_println!("[SMP] PML4=0x{:x} ap_entry=0x{:x} vec=0x{:x} addr=0x{:x}", pml4_phys, ap_entry_ptr, AP_TRAMPOLINE_VECTOR, AP_TRAMPOLINE_ADDR);

    // Step 5b: Patch trampoline with PML4 + entry + per-APIC-ID stack table.
    unsafe {
        let stack_for_ap1 = AP_STACK_PTRS[1];
        if stack_for_ap1 != 0 {
            if patch_trampoline(pml4_phys, ap_entry_ptr) {
                crate::serial_println!("[SMP] patch_trampoline pml4=0x{:x} entry=0x{:x} (per-AP stacks)", pml4_phys, ap_entry_ptr);
            } else {
                kerror!(crate::log::LogSubsys::Boot,
                    "Unsupported APIC topology for xAPIC trampoline; continuing single CPU");
                for slot in AP_STACK_PTRS.iter_mut() {
                    if *slot != 0 {
                        crate::scheduler::stack::unregister_live_stack(*slot - AP_STACK_SIZE as u64);
                        crate::memory::free_frames(*slot - AP_STACK_SIZE as u64, 2);
                        *slot = 0;
                    }
                }
                TOTAL_CPUS.store(1, Ordering::SeqCst);
                return 1;
            }
        } else {
            crate::serial_println!("[SMP] ERROR no stack for AP1");
        }
    }

    // Step 6: Send INIT IPI (broadcast)
    kdebug!(crate::log::LogSubsys::Boot, "Sending INIT IPI...");
    crate::serial_println!("[SMP] Sending INIT IPI (broadcast)...");
    unsafe { send_init_ipi(); }
    wait_ms(10);

    // Step 7: Send SIPI (vector = 0x08 for 0x8000) — broadcast
    // FASE 1: verified vector = AP_TRAMPOLINE_ADDR>>12 = 0x08
    let sipi_vector = AP_TRAMPOLINE_VECTOR;
    kinfo!(crate::log::LogSubsys::Boot, "Sending SIPI (vector=0x{:x} addr=0x{:x})...", sipi_vector, AP_TRAMPOLINE_ADDR);
    crate::serial_println!("[SMP] Sending SIPI vector=0x{:x} addr=0x{:x}...", sipi_vector, AP_TRAMPOLINE_ADDR);
    unsafe { send_sipi(sipi_vector); }
    // FASE 3-4 raw marker: 'S' after SIPI sent
    unsafe { core::arch::asm!("mov dx,0x3F8; mov al,0x53; out dx,al", out("dx")_, out("al")_, options(nomem,nostack)); } // 'S'
    wait_ms(200); // longer per Intel: need 200ms after SIPI
    unsafe { core::arch::asm!("mov dx,0x3F8; mov al,0x57; out dx,al", out("dx")_, out("al")_, options(nomem,nostack)); } // 'W' wait start

    // Step 8: Wait for all MADT-advertised APs to reach the early ready
    // handshake.  The old loop stopped at the first AP_READY_COUNT > 0, so a
    // late AP was invisible to IPI/TLB masks (#950).  When the MADT is absent
    // we keep the legacy "at least one AP" behaviour.
    let (mut ap_count, reached) = wait_for_ready_count(
        &AP_READY_COUNT,
        expected_known,
        expected_aps,
        100, // 100 x 10 ms = 1 s
        || wait_ms(10),
    );
    if reached {
        crate::serial_println!(
            "[SMP] AP_READY_COUNT={} (expected {})",
            ap_count,
            if expected_known { expected_aps } else { 1 }
        );
        unsafe { core::arch::asm!("mov dx,0x3F8; mov al,0x52; out dx,al", out("dx")_, out("al")_, options(nomem,nostack)); } // 'R' ready
    } else if ap_count > 0 {
        kwarn!(crate::log::LogSubsys::Boot,
            "Only {}/{} APs ready after timeout; continuing with the started APs",
            ap_count, expected_aps);
    } else {
        kwarn!(crate::log::LogSubsys::Boot, "No APs found (single CPU mode)");
        crate::serial_println!("[SMP] TIMEOUT AP_READY_COUNT still 0 after 1s — will retry SIPI");
    }

    // Step 9: Second SIPI if needed (no AP answered at all)
    if ap_count == 0 {
        crate::serial_println!("[SMP] Retrying SIPI vector=0x{:x}...", sipi_vector);
        kinfo!(crate::log::LogSubsys::Boot, "Retrying SIPI...");
        unsafe { send_sipi(sipi_vector); }
        wait_ms(200);
        let (count, _) = wait_for_ready_count(
            &AP_READY_COUNT,
            expected_known,
            expected_aps,
            20, // 200 ms after the retry SIPI
            || wait_ms(10),
        );
        ap_count = count;
        crate::serial_println!("[SMP] after retry AP_READY_COUNT={}", ap_count);
    }

    if ap_count == 0 {
        kwarn!(crate::log::LogSubsys::Boot, "No APs found after retry (single CPU mode)");
        TOTAL_CPUS.store(1, Ordering::SeqCst);
        return 1;
    }

    // APs self-register in `ap_entry` once GDT/IDT/PML4/idle/APIC are ready
    // (`mark_cpu_online` is monotonic), so only report how many were started.
    let total = 1 + ap_count.min((MAX_CPUS - 1) as u32);
    kinfo!(crate::log::LogSubsys::Boot,
        "{} CPU(s) started (1 BSP + {} AP(s)); awaiting AP online registration",
        total, ap_count);
    total as usize
}

/// Get the total number of CPUs.
pub fn total_cpus() -> usize {
    TOTAL_CPUS.load(Ordering::SeqCst) as usize
}

/// CPU count expected from the MADT at boot (0 if the MADT was unavailable).
pub fn expected_cpus() -> u32 {
    EXPECTED_CPUS.load(Ordering::SeqCst)
}

/// Get the BSP's CPU ID (always 0).
pub fn bsp_id() -> usize {
    0
}

/// Check if the current CPU is the BSP.
pub fn is_bsp() -> bool {
    msr::is_bsp()
}

// ── Tests ────────────────────────────────────────────────────────────────

pub fn register_smp_tests() {
    crate::testing::register("smp_constants", || {
        crate::test_eq!(AP_TRAMPOLINE_ADDR, 0x8000u64);
        crate::test_eq!(AP_STACK_SIZE, 16384usize);
        Ok(())
    });

    crate::testing::register("smp_trampoline_size", || {
        let size = ap_trampoline_end as *const () as usize - ap_trampoline_start as *const () as usize;
        crate::test_true!(size > 0);
        crate::test_true!(size < 4096);
        Ok(())
    });

    crate::testing::register("smp_bsp_is_cpu0", || {
        let bsp = crate::arch::x64::msr::is_bsp();
        if bsp {
            crate::test_eq!(cpu_local_mod::kprcb_page(0).is_some(), true);
        }
        Ok(())
    });

    crate::testing::register("smp_bsp_apic_id_matches_hardware", || {
        let hw = read_current_lapic_id();
        crate::test_eq!(bsp_apic_id(), hw);
        crate::test_eq!(cpu_local_mod::apic_id(0), Some(hw));
        Ok(())
    });

    crate::testing::register("smp_online_count_is_monotonic", || {
        // Monotonic id helper and bitmap-derived counts must stay distinct:
        // online {0,2,3} has count=3 but logical id bound=4.
        crate::test_eq!(cpu_local_mod::next_online_count(1, 3), 4);
        crate::test_eq!(cpu_local_mod::next_online_count(4, 1), 4);
        crate::test_eq!(cpu_local_mod::count_online(0b1011), 3);
        crate::test_eq!(total_cpus_for_mask(0b1011), 3);
        crate::test_eq!(cpu_local_mod::index_bound(0b1011), 4);
        crate::test_eq!(online_index_bound(0b1011), 4);
        crate::test_eq!(online_index_bound(0), 0);
        crate::test_eq!(cpu_local_mod::cpu_count(), cpu_local_mod::online_mask().count_ones());
        crate::test_eq!(total_cpus() as u32, cpu_local_mod::cpu_count());
        Ok(())
    });

    crate::testing::register("smp_wait_for_late_and_missing_aps", || {
        // Simulated artificial AP delay via the injectable wait callback: the
        // counter only reaches the MADT target after 3 poll ticks.  The old
        // `> 0` logic returned after the first tick and lost late APs.
        let ready = AtomicU32::new(0);
        let mut ticks = 0u32;
        let res = {
            let mut tick = || {
                ticks += 1;
                ready.fetch_add(1, Ordering::SeqCst);
            };
            wait_for_ready_count(&ready, true, 3, 10, &mut tick)
        };
        crate::test_eq!(res.0, 3);
        crate::test_true!(res.1);
        crate::test_eq!(ticks, 3);

        // Missing AP: timeout with partial count, never hang, never pretend
        // the missing CPU came online.
        let partial = AtomicU32::new(1);
        let (count, reached) = wait_for_ready_count(&partial, true, 3, 5, || {});
        crate::test_eq!(count, 1);
        crate::test_true!(!reached);

        // Unknown expected count (no MADT): at least one AP is enough.
        let unknown = AtomicU32::new(0);
        let res = {
            let mut tick = || { unknown.fetch_add(1, Ordering::SeqCst); };
            wait_for_ready_count(&unknown, false, 7, 10, &mut tick)
        };
        crate::test_eq!(res.0, 1);
        crate::test_true!(res.1);
        Ok(())
    });

    crate::testing::register("smp_cpu_count_matches_madt", || {
        let expected = expected_cpus();
        if expected != 0 {
            crate::test_eq!(cpu_local_mod::cpu_count(), expected);
            crate::test_eq!(cpu_local_mod::online_mask(), (1u64 << expected) - 1);
            crate::test_eq!(total_cpus() as u32, expected);
            crate::test_eq!(cpu_local_mod::online_index_bound(), expected);
            for cpu in 0..expected as usize {
                crate::test_true!(cpu_local_mod::cpu_is_online(cpu));
                crate::test_true!(cpu_local_mod::kprcb_page(cpu).is_some());
                crate::test_true!(cpu_local_mod::apic_id(cpu).is_some());
            }
            crate::test_true!(!cpu_local_mod::cpu_is_online(expected as usize));
        }
        Ok(())
    });
}

// Timer hooks: arch must not depend on timers (INV-1). Boot registers these.
static APIC_ENABLE_HOOK: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static APIC_TIMER_HOOK: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static MADT_DUMP_HOOK: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

pub fn set_timer_hooks(enable: fn() -> bool, timer: fn() -> bool, dump: fn()) {
    APIC_ENABLE_HOOK.store(enable as usize, core::sync::atomic::Ordering::Release);
    APIC_TIMER_HOOK.store(timer as usize, core::sync::atomic::Ordering::Release);
    MADT_DUMP_HOOK.store(dump as usize, core::sync::atomic::Ordering::Release);
}

fn apic_enable_hook() {
    let raw = APIC_ENABLE_HOOK.load(core::sync::atomic::Ordering::Acquire);
    if raw != 0 { let f: fn() -> bool = unsafe { core::mem::transmute(raw) }; let _ = f(); }
}
fn apic_timer_hook() -> bool {
    let raw = APIC_TIMER_HOOK.load(core::sync::atomic::Ordering::Acquire);
    if raw != 0 { let f: fn() -> bool = unsafe { core::mem::transmute(raw) }; f() } else { false }
}
fn madt_dump_hook() {
    let raw = MADT_DUMP_HOOK.load(core::sync::atomic::Ordering::Acquire);
    if raw != 0 { let f: fn() = unsafe { core::mem::transmute(raw) }; f(); }
}
