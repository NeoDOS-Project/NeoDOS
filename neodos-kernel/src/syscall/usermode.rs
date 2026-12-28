use crate::arch::x64::gdt;
use crate::arch::x64::gdt::get_selectors;
use crate::scheduler;
use crate::scheduler::AlignedKStack;
use crate::object;
use crate::object::ObType;
use crate::arch::x64::cpu_local::{OFFSET_EXIT_RSP, OFFSET_EXIT_RIP, OFFSET_EXIT_RBX,
    OFFSET_EXIT_R12, OFFSET_EXIT_R13, OFFSET_EXIT_R14, OFFSET_EXIT_R15, OFFSET_EXIT_RBP};
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use crate::log::LogSubsys;
use alloc::boxed::Box;
use alloc::format;

// ── Per-CPU exit trampoline ──────────────────────────────────────────────
//
// The exit context (RSP/RIP/RBX/R12-R15/RBP) is per-CPU: each CPU has its own
// IRETQ trampoline. It lives in the KPRCB at known offsets and is accessed via
// the GS segment (see `execute_usermode_asm` / `exit_to_kernel` below).
//
// The former global `EXIT_*` statics were removed (NEODOS-02 / #632): they were
// never read and the SMP path only ever uses the per-CPU KPRCB.

#[no_mangle]
static EXIT_NOW: AtomicU8 = AtomicU8::new(0);
static WAIT_PID: AtomicU32 = AtomicU32::new(0);
/// Actual PID assigned to NeoInit (kernel workers consume earlier PIDs).
static NEOINIT_PID: AtomicU32 = AtomicU32::new(0);

core::arch::global_asm!(
    ".global execute_usermode_asm",
    "execute_usermode_asm:",
    "cld",
    // Save exit context to per-CPU KPRCB via GS segment.
    // On entry: RDI = entry_point, RSI = stack_pointer, RDX = user_cs, RCX = user_ss
    // We need to save kernel RSP/RIP into KPRCB fields via GS.
    // First, save to global statics (backward compat), then also to KPRCB.

    // Save the return address (label 1f) into the KPRCB EXIT_RIP offset.
    "lea rax, [rip + 1f]",
    // Write to per-CPU KPRCB via GS segment (global statics removed for SMP safety — AUDIT-07)
    "mov gs:[{}], rsp",                     // OFFSET_EXIT_RSP
    "mov gs:[{}], rax",                     // OFFSET_EXIT_RIP
    "mov gs:[{}], rbx",                     // OFFSET_EXIT_RBX
    "mov gs:[{}], r12",                     // OFFSET_EXIT_R12
    "mov gs:[{}], r13",                     // OFFSET_EXIT_R13
    "mov gs:[{}], r14",                     // OFFSET_EXIT_R14
    "mov gs:[{}], r15",                     // OFFSET_EXIT_R15
    "mov gs:[{}], rbp",                     // OFFSET_EXIT_RBP
    // IRETQ to Ring 3
    "push rcx",                             // user SS
    "push rsi",                             // user RSP
    "push 0x200",                           // RFLAGS (IF=1)
    "push rdx",                             // user CS
    "push rdi",                             // user RIP
    "iretq",
    "1:",
    "cld",
    "sti",
    "ret",

    ".global exit_to_kernel",
    "exit_to_kernel:",
    // Restore from per-CPU KPRCB via GS segment
    "mov rsp, gs:[{}]",                     // OFFSET_EXIT_RSP
    "mov rbx, gs:[{}]",                     // OFFSET_EXIT_RBX
    "mov r12, gs:[{}]",                     // OFFSET_EXIT_R12
    "mov r13, gs:[{}]",                     // OFFSET_EXIT_R13
    "mov r14, gs:[{}]",                     // OFFSET_EXIT_R14
    "mov r15, gs:[{}]",                     // OFFSET_EXIT_R15
    "mov rbp, gs:[{}]",                     // OFFSET_EXIT_RBP
    "push gs:[{}]",                         // OFFSET_EXIT_RIP
    "ret",
    const OFFSET_EXIT_RSP as u64,
    const OFFSET_EXIT_RIP as u64,
    const OFFSET_EXIT_RBX as u64,
    const OFFSET_EXIT_R12 as u64,
    const OFFSET_EXIT_R13 as u64,
    const OFFSET_EXIT_R14 as u64,
    const OFFSET_EXIT_R15 as u64,
    const OFFSET_EXIT_RBP as u64,
    const OFFSET_EXIT_RSP as u64,
    const OFFSET_EXIT_RBX as u64,
    const OFFSET_EXIT_R12 as u64,
    const OFFSET_EXIT_R13 as u64,
    const OFFSET_EXIT_R14 as u64,
    const OFFSET_EXIT_R15 as u64,
    const OFFSET_EXIT_RBP as u64,
    const OFFSET_EXIT_RIP as u64,
);

extern "C" {
    fn execute_usermode_asm(entry: u64, stack: u64, cs: u64, ss: u64);
    fn exit_to_kernel();
}

pub fn execute_usermode(entry_point: u64, stack_pointer: u64) {
    let selectors = get_selectors();
    unsafe {
        execute_usermode_asm(
            entry_point,
            stack_pointer,
            selectors.user_code.0 as u64,
            selectors.user_data.0 as u64,
        );
    }
}

/// Maximum size of a Ring 3 image read from the VFS for process creation.
pub const MAX_PROCESS_BIN: usize = crate::arch::x64::paging::MAX_BIN_SIZE as usize;

/// Result of the shared Ring 3 process-creation path.
pub struct CreatedProcess {
    pub pid: u32,
    pub entry: u64,
    pub slot_idx: u8,
    pub code_base: u64,
    pub stack_top: u64,
}

/// Errors from the shared process-creation path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateProcessError {
    /// The image path could not be resolved/read, or the image was too short.
    NotFound,
    /// A user slot, kernel stack or scheduler slot could not be allocated.
    NoMemory,
    /// The image could not be loaded as an ELF.
    InvalidElf,
    /// The image failed NXE signature verification under the `enforce`
    /// Registry policy (#89).
    SignatureRejected,
    /// Caller token lacks traverse/execute/read access on the VFS path.
    AccessDenied,
}

/// Shared kernel process-creation path, used by both `ObCreate(Process)` and
/// the kernel Service Manager. It reads the image at `ob_path`
/// (`\Global\FileSystem\...`), allocates a user slot, loads the ELF and creates
/// the process + initial thread via [`spawn_usermode`].
///
/// The initial thread is left `Suspended`. Callers that need it schedulable
/// call [`activate_process`] (the `ObWait` hand-off does the same while holding
/// the scheduler lock). On any failure the reserved user slot is released, so
/// no slot leaks.
pub fn create_process_from_ob_path(
    ob_path: &str,
    cwd_drive: u8,
    cwd_path: &str,
    parent_pid: u32,
    name: &str,
) -> Result<CreatedProcess, CreateProcessError> {
    // Kernel-internal callers (boot, Service Manager, diagnostics) run with
    // the system token. User ObCreate must pass its creator token through
    // `create_process_from_ob_path_with_token` so image DACLs are enforced.
    let token = crate::security::DEFAULT_SYSTEM_TOKEN.clone();
    create_process_from_ob_path_with_token(
        ob_path, cwd_drive, cwd_path, parent_pid, name, &token,
    )
}

/// Shared kernel process-creation path with an explicit caller token. Every
/// ancestor directory requires ACCESS_EXECUTE and the target image requires
/// ACCESS_READ|ACCESS_EXECUTE before any slot/ELF allocation happens.
pub fn create_process_from_ob_path_with_token(
    ob_path: &str,
    cwd_drive: u8,
    cwd_path: &str,
    parent_pid: u32,
    name: &str,
    token: &crate::security::token::Token,
) -> Result<CreatedProcess, CreateProcessError> {
    let vfs_path = ob_path
        .strip_prefix("\\Global\\FileSystem\\")
        .unwrap_or(ob_path);

    let mut access_denied = false;
    let bin_data = {
        let mut buf = alloc::vec![0u8; MAX_PROCESS_BIN];
        let bin_size = crate::globals::with_vfs_site(crate::scheduler::diag::VFS_SITE_CREATE_PROC, |vfs| {
            let bytes = vfs_path.as_bytes();
            if bytes.len() < 2 || bytes[1] != b':' {
                return 0;
            }
            let rest = &vfs_path[2..];
            let parts: alloc::vec::Vec<&str> = rest
                .split(['\\', '/'])
                .filter(|p| !p.is_empty())
                .collect();
            let mut prefix = alloc::string::String::from(&vfs_path[..2]);
            for part in parts.iter().take(parts.len().saturating_sub(1)) {
                if !prefix.ends_with('\\') {
                    prefix.push('\\');
                }
                prefix.push_str(part);
                let Ok((drive, node)) = vfs.resolve_path(&prefix) else {
                    return 0;
                };
                if node.mode & crate::fs::vfs::MODE_DIR == 0 {
                    return 0;
                }
                let descriptor = vfs.security_bytes(drive, node.inode);
                if !crate::security::access::vfs_access_check(
                    token,
                    descriptor.as_deref(),
                    crate::security::acl::ACCESS_EXECUTE,
                ) {
                    crate::security::access::audit_vfs_denied(
                        token,
                        crate::security::acl::ACCESS_EXECUTE,
                        &prefix,
                    );
                    access_denied = true;
                    return 0;
                }
            }
            match vfs.resolve_path(vfs_path) {
                Ok((drive_idx, node)) => {
                    if (node.mode & crate::fs::vfs::MODE_FILE) == 0 {
                        return 0;
                    }
                    let descriptor = vfs.security_bytes(drive_idx, node.inode);
                    let needed = crate::security::acl::ACCESS_READ
                        | crate::security::acl::ACCESS_EXECUTE;
                    if !crate::security::access::vfs_access_check(
                        token,
                        descriptor.as_deref(),
                        needed,
                    ) {
                        crate::security::access::audit_vfs_denied(token, needed, vfs_path);
                        access_denied = true;
                        return 0;
                    }
                    // Silently truncating produced an `InvalidElf` far from the
                    // cause: flag a binary that does not fit the slot instead.
                    if node.size as usize > MAX_PROCESS_BIN {
                        crate::serial_println!(
                            "[INIT] binary '{}' is {} bytes, over the {}-byte slot limit",
                            vfs_path,
                            node.size,
                            MAX_PROCESS_BIN
                        );
                        return usize::MAX;
                    }
                    match vfs.read(drive_idx, node.inode, 0, &mut buf) {
                        Ok(n) => n,
                        Err(_) => 0,
                    }
                }
                Err(_) => 0,
            }
        });
        if access_denied {
            return Err(CreateProcessError::AccessDenied);
        }
        if bin_size == usize::MAX {
            return Err(CreateProcessError::NoMemory);
        }
        if bin_size < 4 {
            return Err(CreateProcessError::NotFound);
        }
        buf.truncate(bin_size);
        buf
    };

    // #88: reject malformed NXE headers before allocating a slot or mapping
    // anything. Metadata is optional, so existing binaries without
    // `.note.neodos` keep loading.
    if crate::nxe::validate_nxe_and_report(&bin_data, vfs_path).is_err() {
        return Err(CreateProcessError::InvalidElf);
    }

    // #89: verify the NXE signature before allocating or mapping anything.
    // `enforce` rejects here; `off`/`warn` never block a load.
    if let Err(reason) = crate::nxe_sign::check_image(&bin_data, vfs_path) {
        kerror!(
            LogSubsys::Security,
            "NXE '{}' rejected: {}",
            vfs_path,
            reason.as_str()
        );
        return Err(CreateProcessError::SignatureRejected);
    }

    let slot = match crate::arch::x64::paging::alloc_user_slot() {
        Some(s) => s,
        None => return Err(CreateProcessError::NoMemory),
    };

    // Every Ring 3 process gets a private PML4 root.  The image and stack are
    // populated into this root before the initial thread is published.
    let root = match crate::arch::x64::paging::create_address_space() {
        Some(r) => r,
        None => {
            crate::arch::x64::paging::free_user_slot(slot.slot_idx);
            return Err(CreateProcessError::NoMemory);
        }
    };
    if !crate::arch::x64::paging::map_user_stack_in_root(root, slot.stack_top)
        || !crate::arch::x64::paging::map_user_args_page_in_root(root)
        || !crate::arch::x64::paging::setup_teb_in_root(root, 0, 0)
    {
        crate::arch::x64::paging::destroy_address_space(root);
        crate::arch::x64::paging::free_user_slot(slot.slot_idx);
        return Err(CreateProcessError::NoMemory);
    }

    // #762: the image may only occupy this process's code region. The slot
    // also carries the stack right after it, so the size bound is the code
    // part only, not `USER_SLOT_SIZE`.
    let region = crate::elf::LoadRegion::new(slot.code_base, MAX_PROCESS_BIN as u64);
    let mut addr_space = crate::memory::address_space::AddressSpace::new();
    addr_space.attach_root(root);
    let result = match crate::elf::load_elf_in_root(&bin_data, region, Some(&mut addr_space), slot.code_base, root) {
        Ok(r) => r,
        Err(_) => {
            crate::arch::x64::paging::destroy_address_space(root);
            crate::arch::x64::paging::free_user_slot(slot.slot_idx);
            return Err(CreateProcessError::InvalidElf);
        }
    };

    match spawn_usermode(
        result.entry,
        slot.stack_top,
        slot.slot_idx,
        cwd_drive,
        cwd_path,
        parent_pid,
        name,
        addr_space,
    ) {
        Ok(pid) => Ok(CreatedProcess {
            pid,
            entry: result.entry,
            slot_idx: slot.slot_idx,
            code_base: slot.code_base,
            stack_top: slot.stack_top,
        }),
        Err(_) => {
            crate::arch::x64::paging::destroy_address_space(root);
            crate::arch::x64::paging::free_user_slot(slot.slot_idx);
            Err(CreateProcessError::NoMemory)
        }
    }
}

/// Install final token/args/stdio, attach the process DACL and publish the
/// suspended process in `\Process\<pid>`. Caller must hold no scheduler lock.
pub fn finalize_process(
    pid: u32,
    token_override: Option<crate::security::token::Token>,
    args: &[u8; 256],
    stdio: Option<&mut [crate::handle::HandleEntry; 3]>,
    creator_token: &crate::security::token::Token,
) -> Result<crate::object::ObId, crate::scheduler::lifecycle::FinalizeProcessError> {
    crate::hal::without_interrupts(|| {
        let s = crate::scheduler::current_scheduler();
        let mut lock = s.lock();
        lock.finalize_process_initialization(pid, token_override, args, stdio, creator_token)
    })
}

/// Transactional finalize for `ObCreate(Process)`: returns the already
/// allocated creator handle together with the published ObId.
pub fn finalize_process_with_handle(
    pid: u32,
    token_override: Option<crate::security::token::Token>,
    args: &[u8; 256],
    stdio: Option<&mut [crate::handle::HandleEntry; 3]>,
    creator_token: &crate::security::token::Token,
) -> Result<(crate::object::ObId, u8), crate::scheduler::lifecycle::FinalizeProcessError> {
    crate::hal::without_interrupts(|| {
        let s = crate::scheduler::current_scheduler();
        let mut lock = s.lock();
        lock.finalize_process_initialization_with_handle(
            pid, token_override, args, stdio, creator_token,
        )
    })
}

/// Finalize a kernel/boot/Service-Manager process with its inherited token,
/// empty argv, default standard streams and the current caller token as owner.
pub fn finalize_process_inherited(pid: u32) -> Result<crate::object::ObId, crate::scheduler::lifecycle::FinalizeProcessError> {
    let creator = crate::security::current_token();
    finalize_process(pid, None, &[0u8; 256], None, &creator)
}

/// Roll back a process that failed before it could be published. Repeated or
/// missing-PID calls are harmless; the normal reaper releases any deferred
/// resources if the child was already running on another CPU.
pub fn abort_process_creation(pid: u32) -> bool {
    crate::hal::without_interrupts(|| {
        let s = crate::scheduler::current_scheduler();
        let mut lock = s.lock();
        lock.kill_pid(pid)
    })
}

/// Activate a process's initial thread (`Suspended -> Ready`). Idempotent.
/// Returns `true` when a `Suspended` fully-initialized process was published.
pub fn activate_process(pid: u32) -> bool {
    crate::hal::without_interrupts(|| {
        let s = crate::scheduler::current_scheduler();
        let mut lock = s.lock();
        lock.activate_suspended_process(pid)
    })
}

pub fn spawn_usermode(
    entry: u64,
    stack_top: u64,
    slot_idx: u8,
    cwd_drive: u8,
    cwd_path: &str,
    parent_pid: u32,
    name: &str,
    address_space: crate::memory::address_space::AddressSpace,
) -> Result<u32, &'static str> {
    let root = address_space.root;
    // Map the core NXL gateway before publishing the initial thread.  If this
    // fails, the caller destroys the whole root and no half-initialized process
    // becomes runnable.
    if root != 0 && !crate::nxl::map_core_into_process_root(root) {
        return Err("NoMem: core NXL mapping failed");
    }
    // F-DEV-02: zombie queue backpressure — bounded queue without loss. If storm
    // fills queue, try synchronous reclaim before allocating resources; if still
    // backpressured (all zombies still running), fail spawn with NoMem instead
    // of silently dropping PIDs (which leaked slots forever).
    if crate::scheduler::lifecycle::zombie_queue_len() >= 64 {
        let reclaimed = crate::hal::without_interrupts(|| {
            if let Some(mut s) = crate::scheduler::current_scheduler().try_lock() {
                let cur_pid = s.current_pid();
                let before = crate::scheduler::lifecycle::zombie_queue_len();
                crate::scheduler::lifecycle::reap_pending_zombies(&mut *s, cur_pid);
                crate::scheduler::lifecycle::zombie_queue_len() < before
            } else { false }
        });
        if !reclaimed && crate::scheduler::lifecycle::is_zombie_backpressured() {
            return Err("NoMem: zombie backpressure");
        }
    }
    // F-04 transactional spawn: all pid-dependent allocations now inside the lock.
    // Resources acquired outside (heap_slot, kernel stack) are tracked for rollback
    // if the critical section fails. No pid/tid is reserved before the lock,
    // eliminating the race where two concurrent spawns could guess the same pid
    // and create duplicate Ob names with mismatched native_id.
    let heap_slot = crate::arch::x64::paging::alloc_heap_slot();
    let heap_base = match heap_slot {
        Some(slot) => slot.base,
        None => {
            kwarn!(LogSubsys::User, "no free heap slots, process will have no heap");
            0
        }
    };
    let heap_idx = if heap_base != 0 {
        Some(((heap_base - crate::arch::x64::paging::PROCESS_HEAP_BASE) / crate::arch::x64::paging::PROCESS_HEAP_SIZE) as u8)
    } else { None };

    // Kernel stack allocation (Box::try_new → no panic on OOM) — pid independent
    let stack = match scheduler::AlignedKStack::try_new_boxed() {
        Some(s) => s,
        None => {
            if let Some(idx) = heap_idx {
                crate::arch::x64::paging::free_heap_slot(idx);
            }
            return Err("NoMem for kernel stack");
        }
    };
    let kernel_stack_top = stack.0.as_ptr() as u64 + scheduler::KERNEL_STACK_SIZE as u64;
    let rsp = scheduler::init_ring3_frame(kernel_stack_top, entry, stack_top);

    // Inherit parent token (quick, outside the main critical section). Never
    // silently escalate to SYSTEM when a non-root parent disappeared.
    let parent_token = match crate::hal::without_interrupts(|| {
        let lock = scheduler::current_scheduler().lock();
        if parent_pid == 0 {
            Some(crate::security::DEFAULT_SYSTEM_TOKEN.clone())
        } else {
            lock.find_eprocess(parent_pid).map(|ep| ep.token.clone())
        }
    }) {
        Some(t) => t,
        None => {
            if let Some(idx) = heap_idx {
                crate::arch::x64::paging::free_heap_slot(idx);
            }
            return Err("NoMem: parent process gone");
        }
    };

    // Single transactional critical section: pid/tid allocation, slot reservation,
    // Eprocess/Kthread creation. Ob objects are now created *inside* the lock
    // with the real pid/tid (no guess), so native_id always matches EPROCESS pid
    // and no duplicate names can occur. If this section fails, we rollback
    // heap_slot and the kernel stack is dropped (Box freed) automatically.
    let result = crate::hal::without_interrupts(|| {
        let mut s = scheduler::current_scheduler().lock();
        // Ensure Vecs have capacity — P0.2: try_reserve, return NoMem on OOM
        s.ensure_slots().map_err(|e| {
            // Ensure_slots failed, stack will be dropped by caller, heap slot freed there
            e
        })?;
        // Delegate to the existing helper but with Ob ids = None (created inside if needed).
        // The helper now handles its own Ob creation with the real pid/tid, so we pass None.
        s.add_ring3_process_with_stack(
            entry, slot_idx, cwd_drive, cwd_path,
            heap_base, parent_pid, name, rsp, kernel_stack_top, stack,
            None, None, None, parent_token, address_space,
        )
    });

    match result {
        Ok(pid) => {
            // Initial thread is Suspended until activation; finalize its TEB
            // identity and map the core NXL gateway into its private root.
            let tid = crate::hal::without_interrupts(|| {
                let lock = scheduler::current_scheduler().lock();
                lock.kthreads.iter().flatten()
                    .find(|k| k.pid == pid && k.tid > 0)
                    .map(|k| k.tid)
                    .unwrap_or(0)
            });
            if root != 0 && tid != 0 {
                crate::arch::x64::paging::set_teb_identity_in_root(root, pid, tid);
            }
            // Success: heap slot is now owned by the new Eprocess, do not free.
            crate::serial_println!("[SPAWN] pid={} heap_base=0x{:x} slot={} OK", pid, heap_base, slot_idx);
            Ok(pid)
        }
        Err(e) => {
            // Rollback heap slot (user slot is caller's responsibility)
            if let Some(idx) = heap_idx {
                crate::arch::x64::paging::free_heap_slot(idx);
                crate::serial_println!("[SPAWN] rollback heap_slot idx={} base=0x{:x} err={}", idx, heap_base, e);
            }
            // Kernel stack Box was moved into add_ring3_process_with_stack and dropped on Err
            // (its Drop frees the allocation). No Ob objects to clean because we passed None
            // and the helper didn't create any on failure (or it would have cleaned).
            Err(e)
        }
    }
}

pub fn wait_for_process(pid: u32) {
    WAIT_PID.store(pid, Ordering::SeqCst);

    crate::serial_println!("[USERMODE] wait_for_process pid={}", pid);

    let (entry, user_stack_top, kernel_stack_top, target_root) = crate::hal::without_interrupts(|| {
        let s = scheduler::current_scheduler().lock();
        for k in s.kthreads.iter().flatten() {
            if k.pid == pid && k.tid > 0 {
                let entry_ = k.rip;
                let ks_top = k.kernel_stack_top;
                let root = s.address_space_root_for_pid(pid);
                let sp = if let Some(ep) = s.find_eprocess(pid) {
                    if let Some(slot) = ep.user_slot {
                        crate::arch::x64::paging::user_slot_stack_top(slot)
                    } else {
                        k.rsp
                    }
                } else {
                    k.rsp
                };
                return (entry_, sp, ks_top, root);
            }
        }
        (0u64, 0u64, 0u64, 0u64)
    });

    if entry == 0 {
        kdebug!(LogSubsys::User, "wait_for_process: PID {} not found", pid);
        return;
    }

    crate::serial_println!("[USERMODE] entry=0x{:x} stack=0x{:x} kernel_stack_top=0x{:x}",
        entry, user_stack_top, kernel_stack_top);

    unsafe { gdt::prepare_ring3_return(kernel_stack_top, pid as u32, pid); }

    kinfo!(LogSubsys::User, "[THREAD] wait_for_process: entering PID {} user mode (entry=0x{:x})", pid, entry);

    // Transition the boot thread (TID 0, current) to Blocked so the
    // scheduler never picks it again, then activate the target process
    // from Suspended to Running and make it current.  The boot thread's
    // real saved execution context lives in the per-CPU KPRCB EXIT_RSP/EXIT_RIP (set by
    // execute_usermode_asm) — it will be restored when the Ring 3
    // process exits via exit_to_kernel.
    // #482: capture the target for the *deferred* KPRCB publication performed
    // after interrupts are disabled, immediately before the Ring-3 iretq.
    // Publishing it here would leave `KPRCB.current_thread = target` while the
    // CPU still executes on the bootstrap stack (boot's), violating the
    // ownership invariant for an async observer (timer/IPI).
    let mut target_ptr_out: *mut scheduler::Kthread = core::ptr::null_mut();
    let mut target_pid_out: u32 = 0;
    crate::hal::without_interrupts(|| {
        let mut s = scheduler::current_scheduler().lock();
        // Phase 13-A: use THIS CPU's current thread, not the global
        // `current_tid` which an AP may have advanced while running its own
        // schedule(). Using the global value here skipped blocking the boot
        // thread (TID 0) on the BSP, leaving two threads marked Running on
        // CPU0 (SCHED_WARN) and a stale dispatchable boot context.
        let tid = s.current_tid_for_this_cpu();
        crate::serial_println!("[USERMODE] blocking TID 0, current_tid={} activating pid={}", tid, pid);
        // Block the boot thread (TID 0) if current
        if tid == scheduler::BOOT_TID {
            if let Some(k) = s.find_kthread_mut(scheduler::BOOT_TID) {
                scheduler::Scheduler::remove_from_run_queue(k);
                k.state = scheduler::ThreadState::Blocked {
                    waiting_for: pid as u64,
                };
            }
        }
        // Activate the target process
        let mut target_tid = 0;
        let mut target_ptr: *mut scheduler::Kthread = core::ptr::null_mut();
        let mut target_pid: u32 = 0;
        for k in s.kthreads.iter().flatten() {
            if k.pid == pid && k.tid > 0 {
                target_tid = k.tid;
                target_pid = k.pid;
                target_ptr = &**k as *const scheduler::Kthread as *mut scheduler::Kthread;
                s.current_tid = target_tid;
                break;
            }
        }
        // #482: capture the target; do NOT publish KPRCB here. The block's
        // `without_interrupts` restores IF on exit, so publishing now would
        // expose `KPRCB=target` while the CPU is still on the bootstrap stack.
        // The identity is published after `disable_interrupts()` below.
        target_ptr_out = target_ptr;
        target_pid_out = target_pid;
        // #476 H1 experiment: this bookkeeping switch does not abandon the boot
        // stack (execute_usermode iretqs from it), so no switch-out window.
        crate::scheduler::diag::kstack::switch_out_clear();
        crate::serial_println!("[USERMODE] activated TID={}", target_tid);
        // #501: mark the handoff *target* Running by TID. Do NOT resolve via
        // `current_kthread_mut()`: since #482 the per-CPU
        // `KPRCB.current_thread` still points at the bootstrap thread until the
        // deferred publication below, so `current_kthread_mut()` resolved to
        // boot and left the target `Suspended` — never schedulable again
        // (`schedule()` only picks `Ready`), so NeoInit never reached its first
        // syscall and the shell never started.
        s.mark_handoff_target_running(target_tid);
    });

    // RSP0 must be set atomically with the Ring-3 entry.  Between the
    // without_interrupts block above and the iretq in execute_usermode,
    // a timer can fire, netd can be scheduled, and the context-switch
    // back to TID 0 sets RSP0 to 0 (boot's kernel_stack_top).  The cli
    // here prevents that window, and the subsequent iretq restores IF.
    crate::hal::disable_interrupts();
    // #482: publish the target identity now (IF=0), immediately before the
    // Ring-3 iretq — atomically with the physical transition away from the
    // bootstrap stack. Until here `KPRCB.current_thread` stays = boot, matching
    // the stack the CPU is physically executing on.
    if !target_ptr_out.is_null() {
        // #482 regression: the deferred-publish contract. `KPRCB.current_thread`
        // must still be the physical stack owner (boot) here; publishing it
        // earlier (while the CPU runs on the bootstrap stack) is the defect.
        let pre = unsafe { crate::arch::x64::cpu_local::try_per_cpu_tid() };
        if pre != Some(scheduler::BOOT_TID) {
            crate::raw_serial_println!(
                "[WF_ORDER_VIOLATION] kprcb={:?} != boot before launch publish", pre);
        }
        unsafe { crate::arch::x64::cpu_local::sync_per_cpu_current(target_ptr_out, target_pid_out); }
    }
    unsafe {
        let current_tid = scheduler::current_tid();
        unsafe { gdt::prepare_ring3_return(kernel_stack_top, current_tid, pid); }
    }
    crate::serial_println!("[USERMODE] RSP0=0x{:x} executing execute_usermode entry=0x{:x}",
        kernel_stack_top, entry);
    kdebug!(LogSubsys::User, "[THREAD] RSP0=0x{:x}, entering Ring3", kernel_stack_top);
    // NEODOS-08 (#638): the Ring-3 hand-off requires per-CPU bring-up done; the
    // transition to the Userland phase is explicit, not implicit by timing.
    crate::scheduler::require_phase(crate::scheduler::BootPhase::SmpReady, "usermode_handoff");
    crate::scheduler::set_phase(crate::scheduler::BootPhase::Userland);
    // Install the target process root before the Ring-3 iretq.
    if target_root != 0 {
        crate::arch::x64::vmm::install_root(target_root);
    }
    execute_usermode(entry, user_stack_top);

    // When the Ring 3 process exits, exit_to_kernel restores the boot
    // context from the per-CPU KPRCB EXIT_RSP/EXIT_RIP and returns here. Restore the
    // boot thread's Running state for consistency.
    crate::serial_println!("[USERMODE] EXIT: Ring3 process pid={} terminated, returning to boot", pid);
    crate::hal::without_interrupts(|| {
        let mut s = scheduler::current_scheduler().lock();
        s.current_tid = scheduler::BOOT_TID;
        // F-01: sync KPRCB back to boot thread
        let boot_ptr = s.find_kthread(scheduler::BOOT_TID).map(|k| k as *const _ as *mut scheduler::Kthread).unwrap_or(core::ptr::null_mut());
        unsafe { crate::arch::x64::cpu_local::sync_per_cpu_current(boot_ptr, 0); }
        // #476 H1 experiment: the CPU is already back on the boot stack.
        crate::scheduler::diag::kstack::switch_out_clear();
        if let Some(k) = s.find_kthread_mut(scheduler::BOOT_TID) {
            k.state = scheduler::ThreadState::Running;
        }
    });
}

/// Signal the current CPU to exit to kernel mode on next syscall return.
/// Writes to both the global EXIT_NOW and the per-CPU KPRCB exit_now flag.
/// Restore the kernel address space before the Boot/NeoInit handoff returns
/// through `exit_to_kernel` (called from the exit_now syscall return path).
#[no_mangle]
pub extern "C" fn exit_restore_kernel_root() {
    let kroot = crate::arch::x64::paging::kernel_pml4();
    if kroot != 0 {
        crate::arch::x64::vmm::install_root(kroot);
    }
}

pub fn request_exit_to_kernel() {
    EXIT_NOW.store(1, Ordering::SeqCst);
    // Also set per-CPU flag via GS segment (write directly, not via pointer)
    unsafe {
        crate::arch::x64::cpu_local::gs_write_u8(
            crate::arch::x64::cpu_local::OFFSET_EXIT_NOW, 1);
    }
}

pub fn current_wait_pid() -> u32 {
    WAIT_PID.load(Ordering::SeqCst)
}

pub fn set_neoinit_pid(pid: u32) {
    NEOINIT_PID.store(pid, Ordering::SeqCst);
}

pub fn neoinit_pid() -> u32 {
    NEOINIT_PID.load(Ordering::SeqCst)
}

pub fn set_wait_pid(pid: u32) {
    WAIT_PID.store(pid, Ordering::SeqCst);
}

pub fn clear_wait_pid() {
    WAIT_PID.store(0, Ordering::SeqCst);
}
