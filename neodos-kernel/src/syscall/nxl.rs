use crate::arch::x64::paging;
use crate::log::LogSubsys;
use crate::globals;
use crate::fs::vfs::{VfsNode, MODE_DIR, MODE_FILE};
use crate::memory::address_space::SegmentInfo;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;
use lazy_static::lazy_static;
use alloc::vec::Vec;

/// Export-table address of the core `libneodos.nxl` (legacy, slot 0).
pub static CORE_EXPORT_BASE: AtomicU64 = AtomicU64::new(0);

const NXL_REGION_BASE: u64 = 0x1e00_0000;
const NXL_REGION_SIZE: u64 = 0x20_0000;
const NXL_SLOT_SIZE: u64 = 0x4_0000;
const NXL_SLOT_COUNT: usize = 8;
/// Maximum NXL file size. Slots are 256 KB; the loader uses the whole slot and
/// rejects (instead of silently truncating) anything larger (#584).
const NXL_MAX_SIZE: usize = NXL_SLOT_SIZE as usize;

#[derive(Clone, Copy)]
struct NxlSlot {
    loaded: bool,
    base: u64,
    size: usize,
    name: [u8; 24],
}

/// Global module metadata used to instantiate an NXL image in each process
/// address space (immutable pages shared, writable segments copied).
#[derive(Clone)]
struct NxlModule {
    segments: Vec<SegmentInfo>,
    load_offset: u64,
    image: Vec<u8>,
}

/// ELF64 section header (64 bytes). Only the fields we need are read.
#[repr(C)]
struct Elf64Shdr {
    sh_name: u32,
    sh_type: u32,
    sh_flags: u64,
    sh_addr: u64,
    sh_offset: u64,
    sh_size: u64,
    sh_link: u32,
    sh_info: u32,
    sh_addralign: u64,
    sh_entsize: u64,
}

/// ELF64 symbol table entry (24 bytes).
#[repr(C)]
struct Elf64Sym {
    st_name: u32,
    st_info: u8,
    st_other: u8,
    st_shndx: u16,
    st_value: u64,
    st_size: u64,
}

lazy_static! {
    /// name → runtime address for symbols exported by loaded PIE NXLs (B2).
    static ref NXL_SYMBOLS: Mutex<Vec<(Vec<u8>, u64)>> = Mutex::new(Vec::new());
}

lazy_static! {
    /// Per-slot module metadata (segments, relocation base, raw bytes).
    static ref NXL_MODULES: Mutex<[Option<NxlModule>; NXL_SLOT_COUNT]> =
        Mutex::new([const { None }; NXL_SLOT_COUNT]);
}

lazy_static! {
    static ref NXL_REGISTRY: Mutex<[NxlSlot; NXL_SLOT_COUNT]> = {
        Mutex::new([
            NxlSlot { loaded: false, base: 0x1e00_0000, size: 0, name: [0u8; 24] },
            NxlSlot { loaded: false, base: 0x1e04_0000, size: 0, name: [0u8; 24] },
            NxlSlot { loaded: false, base: 0x1e08_0000, size: 0, name: [0u8; 24] },
            NxlSlot { loaded: false, base: 0x1e0c_0000, size: 0, name: [0u8; 24] },
            NxlSlot { loaded: false, base: 0x1e10_0000, size: 0, name: [0u8; 24] },
            NxlSlot { loaded: false, base: 0x1e14_0000, size: 0, name: [0u8; 24] },
            NxlSlot { loaded: false, base: 0x1e18_0000, size: 0, name: [0u8; 24] },
            NxlSlot { loaded: false, base: 0x1e1c_0000, size: 0, name: [0u8; 24] },
        ])
    };
}

pub fn init_nxl_region() -> bool {
    kinfo!(LogSubsys::Nxl, "Initializing shared library region 0x{:x}..0x{:x}",
        NXL_REGION_BASE, NXL_REGION_BASE + NXL_REGION_SIZE);

    if paging::split_2mb_page(NXL_REGION_BASE).is_err() {
        kerror!(LogSubsys::Nxl, "FAILED to split 2MB page");
        return false;
    }

    if paging::set_pd_user_accessible(NXL_REGION_BASE, true).is_err() {
        kerror!(LogSubsys::Nxl, "FAILED to set PD USER_ACCESSIBLE");
        return false;
    }

    kinfo!(LogSubsys::Nxl, "Region ready: {} x {} KB slots",
        NXL_SLOT_COUNT, NXL_SLOT_SIZE / 1024);
    true
}

pub fn load_nxl() -> bool {
    let ok = match nxl_load("C:\\NeoDOS\\Libraries\\fs.nxl") {
        Some(base) => {
            CORE_EXPORT_BASE.store(base, Ordering::Relaxed);
            kinfo!(LogSubsys::Nxl, "libneodos NXL loaded at 0x{:x}", base);
            dump_abi_table(base);
            true
        }
        None => {
            kwarn!(LogSubsys::Nxl, "libneodos.nxl not found");
            false
        }
    };

    // `math.nxl`, `console.nxl`, `net.nxl` and `libarith.nxl` are userland
    // libraries: their thin clients (libmath / console / libnet) or the NXL
    // tests load them on demand. Only the core syscall gateway (`fs.nxl`) is
    // boot-loaded by the kernel.
    ok
}

/// Read the leading `version: u32` of an NXL export table (version-first ABI).
fn nxl_abi_version(export_addr: u64) -> u32 {
    // The export table lives in a USER_ACCESSIBLE slot, so the kernel read
    // needs an SMAP allow-window (#639).
    crate::hal::safe::with_user_access(|| unsafe {
        core::ptr::read_volatile(export_addr as *const u32)
    })
}

/// Dump key entries from the NXL AbiTable at `base`.
/// The table is version-first (`version: u32`, 4 bytes padding, then function
/// pointers); see `libneodos/src/export.rs`.
fn dump_abi_table(base: u64) {
    // Pointer fields, in order (each 8 bytes).
    let names = [
        "sys_exit", "sys_write", "sys_read", "sys_getpid", "sys_yield",
        "sys_close", "sys_brk", "sys_mmap", "sys_munmap",
        "stdout_write", "stderr_write", "stdin_read", "dll_print", "dll_eprint",
        "file_open", "file_read", "file_write",
        "brk", "sbrk", "mmap", "munmap",
        "err_einval", "err_enonet", "err_enomem", "err_eacces", "err_ebadf",
        "err_efault", "err_enosys", "err_eagain", "err_epipe", "err_eenoent",
        "err_enotdir", "err_eisdir", "err_eio", "err_enodev", "err_ebusy",
        "sys_loadlib",
        "sys_ob_open", "sys_ob_create", "sys_ob_query_info",
        "sys_ob_set_info", "sys_ob_enum", "sys_ob_wait",
    ];
    let version = nxl_abi_version(base);
    crate::serial_println!("[NXL] AbiTable at 0x{:x} version={}", base, version);
    // version: u32 + 4 bytes padding precede the pointer table.
    let tbl = unsafe { (base as *const u64).add(1) };
    for (i, name) in names.iter().enumerate() {
        let val = crate::hal::safe::with_user_access(|| unsafe {
            core::ptr::read_volatile(tbl.add(i))
        });
        let in_nxl_region = (0x1e00_0000..0x1e20_0000).contains(&val);
        // `err_*` entries are i64 constants, not pointers.
        let status = if val == 0 {
            "NULL"
        } else if name.starts_with("err_") {
            "ok"
        } else if !in_nxl_region {
            "OUT_OF_RANGE"
        } else {
            "ok"
        };
        if status != "ok" {
            crate::serial_println!("[NXL]   {} [{:2}] = 0x{:016x} {}", name, i, val, status);
        }
    }
}

fn root_phys_for(root: u64, virt: u64) -> Option<u64> {
    let raw = crate::arch::x64::vmm::walk_pte_raw_in_root(root, virt)?;
    if raw & crate::arch::x64::vmm::PTE_PRESENT == 0 {
        return None;
    }
    Some(crate::arch::x64::vmm::entry_addr(raw) + (virt & 0xfff))
}

fn root_read_u32(root: u64, virt: u64) -> Option<u32> {
    let phys = root_phys_for(root, virt)?;
    Some(unsafe { core::ptr::read_volatile(phys as *const u32) })
}

fn root_write_u64_checked(root: u64, virt: u64, value: u64) -> bool {
    let raw = match crate::arch::x64::vmm::walk_pte_raw_in_root(root, virt) {
        Some(r) => r,
        None => return false,
    };
    let need = crate::arch::x64::vmm::PTE_PRESENT
        | crate::arch::x64::vmm::PTE_WRITABLE
        | crate::arch::x64::vmm::PTE_SW_OWNED;
    if raw & need != need
        || raw & crate::arch::x64::vmm::PTE_SW_SHARED != 0
    {
        return false;
    }
    // The kernel template root keeps its pages supervisor-only; process roots
    // must still expose the import slot to Ring 3.
    let kroot = crate::arch::x64::paging::kernel_pml4() & crate::arch::x64::vmm::PTE_ADDR_MASK;
    if root & crate::arch::x64::vmm::PTE_ADDR_MASK != kroot
        && raw & crate::arch::x64::vmm::PTE_USER == 0
    {
        return false;
    }
    let phys = crate::arch::x64::vmm::entry_addr(raw) + (virt & 0xfff);
    unsafe { core::ptr::write_unaligned(phys as *mut u64, value); }
    true
}

/// Remove USER_ACCESSIBLE from every leaf (and the PDE) of a kernel-template
/// NXL slot.  The template lives in `KERNEL_PML4` for convenience, but must
/// never be reachable from Ring 3; process roots receive their own USER PTEs.
fn strip_kernel_template_user(root: u64, start: u64, end: u64) {
    use crate::arch::x64::vmm;
    let block = start & !(paging::HUGE_PAGE_SIZE - 1);
    if let Some(pd) = vmm::private_pd_for_2mb(root, block) {
        let idx = ((block >> 21) & 0x1ff) as usize;
        let pde = unsafe { vmm::read_raw(pd, idx) };
        if vmm::entry_present(pde) && pde & vmm::PTE_HUGE == 0 {
            unsafe { vmm::write_raw(pd, idx, pde & !vmm::PTE_USER); }
        }
    }
    let mut page = start & !(paging::PAGE_4K - 1);
    let end = (end.saturating_add(paging::PAGE_4K - 1)) & !(paging::PAGE_4K - 1);
    while page < end {
        if let Some(entry) = vmm::walk_pte_in_root(root, page) {
            let raw = unsafe {
                core::ptr::read_volatile(entry as *const _ as *const u64)
            };
            if raw & vmm::PTE_PRESENT != 0 && raw & vmm::PTE_USER != 0 {
                // Clear only the USER bit, preserving the frame/address.
                let leaf_ptr = entry as *const _ as *mut u64;
                unsafe { core::ptr::write_volatile(leaf_ptr, raw & !vmm::PTE_USER); }
                crate::hal::flush_tlb(page);
            }
        }
        page += paging::PAGE_4K;
    }
}

/// Roll back an unpublished/failed NXL template slot: free its owned frames,
/// withdraw its resolved symbols and release the registry reservation.
fn release_failed_template_slot(
    slot_idx: usize,
    slot_base: u64,
    segments: Option<&[SegmentInfo]>,
) {
    let kroot = paging::kernel_pml4();
    paging::release_owned_pages_in_root(
        kroot,
        slot_base,
        slot_base + NXL_SLOT_SIZE,
    );
    if let Some(segs) = segments {
        let mut reg = NXL_SYMBOLS.lock();
        reg.retain(|(_, addr)| !nxl_image_contains(segs, *addr, 1));
    }
    {
        let mut modules = NXL_MODULES.lock();
        if let Some(slot) = modules.get_mut(slot_idx) {
            *slot = None;
        }
    }
    {
        let mut registry = NXL_REGISTRY.lock();
        if let Some(slot) = registry.get_mut(slot_idx) {
            slot.loaded = false;
        }
    }
}

/// Root-aware import resolver: validates targets against the image segments
/// then writes through the explicit page tables (works before the root is
/// installed and for per-process private data copies).
fn resolve_nxl_imports_in_root(
    data: &[u8],
    load_offset: u64,
    segments: &[SegmentInfo],
    root: u64,
) -> Result<(), &'static str> {
    walk_nxl_imports(data, load_offset, false, |_name, slot, _value| {
        if slot & 7 != 0 || !nxl_image_contains(segments, slot, 8) {
            return Err("NXL import target outside the image");
        }
        Ok(())
    })?;
    walk_nxl_imports(data, load_offset, true, |name, slot, value| {
        if slot & 7 != 0 || !nxl_image_contains(segments, slot, 8) {
            return Err("NXL import target outside the image");
        }
        if !root_write_u64_checked(root, slot, value) {
            return Err("NXL import target is not writable in process root");
        }
        kdebug!(LogSubsys::Nxl, "resolved NXL import {:?} -> 0x{:x} (root 0x{:x})", name, value, root);
        Ok(())
    })
}

fn find_slot_by_export_base(base: u64) -> Option<usize> {
    let registry = NXL_REGISTRY.lock();
    registry.iter().position(|s| s.loaded && s.base == base)
}

fn module_slot_for_address(addr: u64) -> Option<usize> {
    let modules = NXL_MODULES.lock();
    for (i, m) in modules.iter().enumerate() {
        if let Some(module) = m {
            if nxl_image_contains(&module.segments, addr, 1) {
                return Some(i);
            }
        }
    }
    None
}

/// Map one globally-loaded NXL slot into `root`: immutable pages share the
/// kernel template frames, writable pages get a private initialized copy, and
/// dependency closures are mapped before imports are patched.
fn map_nxl_slot_into_root(root: u64, slot_idx: usize, visiting: &mut u32) -> bool {
    if root == 0 {
        return false;
    }
    let kroot = crate::arch::x64::paging::kernel_pml4();
    if root == kroot {
        return true;
    }
    let (export_addr, module) = {
        let reg = NXL_REGISTRY.lock();
        let Some(slot) = reg.get(slot_idx) else { return false; };
        if !slot.loaded { return false; }
        let base = slot.base;
        let module = match NXL_MODULES.lock()[slot_idx].as_ref() {
            Some(m) => m.clone(),
            None => return false,
        };
        (base, module)
    };
    if *visiting & (1u32 << slot_idx) != 0 {
        return true; // cycle: already being mapped in this traversal
    }
    *visiting |= 1u32 << slot_idx;

    // Map each page of each segment (union of permissions for shared pages).
    for seg in &module.segments {
        let seg_start = seg.vaddr & !(paging::PAGE_4K - 1);
        let seg_end = (seg.vaddr + seg.memsz + paging::PAGE_4K - 1) & !(paging::PAGE_4K - 1);
        let mut page = seg_start;
        while page < seg_end {
            if let Some(raw) = crate::arch::x64::vmm::walk_pte_raw_in_root(root, page) {
                if raw & crate::arch::x64::vmm::PTE_PRESENT != 0
                    && raw & crate::arch::x64::vmm::PTE_USER != 0
                {
                    page += paging::PAGE_4K;
                    continue;
                }
            }
            let mut writable = false;
            let mut executable = false;
            for s in &module.segments {
                let ps = s.vaddr & !(paging::PAGE_4K - 1);
                let pe = (s.vaddr + s.memsz + paging::PAGE_4K - 1) & !(paging::PAGE_4K - 1);
                if page >= ps && page < pe {
                    writable |= s.flags & 2 != 0;
                    executable |= s.flags & 1 != 0;
                }
            }
            let template = match crate::arch::x64::vmm::walk_pte_raw_in_root(kroot, page) {
                Some(t) if t & crate::arch::x64::vmm::PTE_PRESENT != 0 => t,
                _ => {
                    *visiting &= !(1u32 << slot_idx);
                    return false;
                }
            };
            let template_phys = crate::arch::x64::vmm::entry_addr(template);
            let nx = if (!executable || writable) && crate::arch::x64::features::nx_enabled() {
                1u64 << 63
            } else { 0 };
            if writable {
                let phys = crate::hal::alloc_page();
                if phys.is_null() {
                    *visiting &= !(1u32 << slot_idx);
                    return false;
                }
                let phys = phys as u64;
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        template_phys as *const u8, phys as *mut u8, paging::PAGE_4K as usize);
                }
                if paging::map_user_page_in_root(root, phys, page, 0x6 | nx, true, false).is_err() {
                    crate::hal::free_page(phys as *mut u8);
                    *visiting &= !(1u32 << slot_idx);
                    return false;
                }
            } else {
                if paging::map_user_page_in_root(root, template_phys, page, 0x4 | nx, false, true).is_err() {
                    *visiting &= !(1u32 << slot_idx);
                    return false;
                }
            }
            page += paging::PAGE_4K;
        }
    }

    // Dependency closure: every resolved import whose target belongs to another
    // loaded NXL must be mapped in this process before patching GOT/data.
    let mut deps: Vec<usize> = Vec::new();
    let _ = walk_nxl_imports(&module.image, module.load_offset, false, |_name, _slot, value| {
        if let Some(dep) = module_slot_for_address(value) {
            if dep != slot_idx && !deps.contains(&dep) {
                deps.push(dep);
            }
        }
        Ok(())
    });
    for dep in deps {
        if !map_nxl_slot_into_root(root, dep, visiting) {
            *visiting &= !(1u32 << slot_idx);
            return false;
        }
    }

    // Patch imports in this process's private data pages.
    if resolve_nxl_imports_in_root(&module.image, module.load_offset, &module.segments, root).is_err() {
        *visiting &= !(1u32 << slot_idx);
        return false;
    }
    // Validate the ABI version through this root's translation.
    if root_read_u32(root, export_addr) == Some(0) {
        *visiting &= !(1u32 << slot_idx);
        return false;
    }
    *visiting &= !(1u32 << slot_idx);
    true
}

/// Map the core syscall-gateway NXL (`fs.nxl`) and its dependency closure into
/// a freshly created process root.
pub fn map_core_into_process_root(root: u64) -> bool {
    if root == 0 {
        return false;
    }
    let core_base = CORE_EXPORT_BASE.load(Ordering::Acquire);
    let mut idx = find_slot_by_export_base(core_base);
    if idx.is_none() {
        let reg = NXL_REGISTRY.lock();
        idx = reg.iter().position(|s| s.loaded && s.base == NXL_REGION_BASE);
    }
    match idx {
        Some(i) => {
            let mut visiting = 0u32;
            map_nxl_slot_into_root(root, i, &mut visiting)
        }
        None => false,
    }
}

fn nxl_load_global(path: &str) -> Option<u64> {
    let mut buf_vec: Vec<u8> = alloc::vec![0u8; NXL_MAX_SIZE];
    let buf = buf_vec.as_mut_slice();

    let image_size = {
        let mut size = 0usize;
        let result = globals::with_vfs(|vfs| {
            let resolved = match vfs.resolve_path(path) {
                Ok(result) => Some(result),
                Err(e) => {
                    kerror!(LogSubsys::Nxl, "resolve '{}' failed: {:?}", path, e);
                    None
                }
            }.or_else(|| resolve_nxl_fallback(vfs, path));

            match resolved {
                Some((drive_idx, node)) => {
                    // Fail closed on an oversized library instead of letting
                    // `vfs.read` truncate it into a corrupt image.
                    if node.size as usize > NXL_MAX_SIZE {
                        kerror!(LogSubsys::Nxl, "'{}' is {} bytes (> {} limit), refusing",
                            path, node.size, NXL_MAX_SIZE);
                        return Err(());
                    }
                    match vfs.read(drive_idx, node.inode, 0, buf) {
                        Ok(n) => { size = n; Ok(()) }
                        Err(e) => {
                            kerror!(LogSubsys::Nxl, "read error: {:?}", e);
                            Err(())
                        }
                    }
                }
                None => Err(()),
            }
        });
        if result.is_err() || size == 0 { return None; }
        size
    };

    let data = &buf[..image_size];

    // PIE (ET_DYN) NXLs are relocatable: place them in any free slot and let
    // the ELF loader apply R_X86_64_RELATIVE relocations at the chosen base.
    // Legacy NXLs are ET_EXEC linked at a fixed slot base and take the path
    // below (no relocation).
    if elf_is_pie(data) {
        return nxl_load_pie(data, image_size, path);
    }

    // Parse ELF to find the compiled vaddr base (first PT_LOAD vaddr aligned to slot boundary)
    let compiled_base = match elf_compiled_base(data) {
        Some(b) => b,
        None => {
            kerror!(LogSubsys::Nxl, "Cannot determine compiled base");
            return None;
        }
    };

    // Find a free slot under lock (atomic find + reserve, CB3)
    let (slot_idx, base) = {
        let mut registry = NXL_REGISTRY.lock();

        // Check if already loaded at this base, reuse
        for slot in registry.iter() {
            if slot.loaded && slot.base == compiled_base {
                kdebug!(LogSubsys::Nxl, "'{}' already loaded at 0x{:x}, reusing", path, slot.base);
                return Some(slot.base);
            }
        }

        // Find a free slot whose base matches the compiled base
        let idx = match registry.iter().position(|s| s.base == compiled_base && !s.loaded) {
            Some(i) => i,
            None => {
                kerror!(LogSubsys::Nxl, "No free slot for compiled base 0x{:x}", compiled_base);
                return None;
            }
        };

        let slot_base = registry[idx].base;
        // Mark as taken immediately — prevents TOCTOU race (CB3)
        registry[idx].loaded = true;

        (idx, slot_base)
    };

    kinfo!(LogSubsys::Nxl, "Loading '{}' @ slot {} => 0x{:x} (compiled 0x{:x})", path, slot_idx, base, compiled_base);

    let kroot = paging::kernel_pml4();
    let region = crate::elf::LoadRegion::new(base, NXL_SLOT_SIZE);
    let result = match crate::elf::load_elf_in_root(data, region, None, 0, kroot) {
        Ok(r) => {
            strip_kernel_template_user(kroot, base, base + NXL_SLOT_SIZE);
            r
        }
        Err(e) => {
            kerror!(LogSubsys::Nxl, "ELF load failed: {:?}", e);
            release_failed_template_slot(slot_idx, base, None);
            return None;
        }
    };
    kdebug!(LogSubsys::Nxl, "ELF entry=0x{:x}", result.entry);

    // Uniform version validation: every NXL export table is version-first.
    let abi_version = root_read_u32(kroot, base).unwrap_or(0);
    if abi_version == 0 {
        kerror!(LogSubsys::Nxl, "'{}' export table version is 0 (unset), refusing", path);
        release_failed_template_slot(slot_idx, base, None);
        return None;
    }
    kinfo!(LogSubsys::Nxl, "'{}' ABI version {}", path, abi_version);

    // Store the pristine template metadata for per-process instantiation.
    {
        let mut modules = NXL_MODULES.lock();
        modules[slot_idx] = Some(NxlModule {
            segments: result.segments.clone(),
            load_offset: 0,
            image: data.to_vec(),
        });
    }

    // Update slot metadata under lock
    {
        let mut registry = NXL_REGISTRY.lock();
        registry[slot_idx] = NxlSlot {
            loaded: true,
            base,
            size: image_size,
            name: nxl_slot_name(path),
        };
    }

    kinfo!(LogSubsys::Nxl, "'{}' => 0x{:x} ({} bytes)", path, base, image_size);
    Some(base)
}

/// Load or instantiate an NXL for the current execution context.  The global
/// template lives in the kernel master, while a Ring-3 process receives an
/// isolated mapping in its own root (immutable pages shared, writable data
/// copied, dependency closure mapped before returning the export table).
pub fn nxl_load(path: &str) -> Option<u64> {
    let base = nxl_load_global(path)?;
    let cur = crate::arch::x64::vmm::active_root();
    let kroot = paging::kernel_pml4();
    if cur != 0 && cur != kroot {
        let idx = find_slot_by_export_base(base)?;
        let mut visiting = 0u32;
        if !map_nxl_slot_into_root(cur, idx, &mut visiting) {
            kerror!(LogSubsys::Nxl, "failed to map '{}' into process root 0x{:x}", path, cur);
            return None;
        }
    }
    Some(base)
}

/// True when `data` is a position-independent ELF (`ET_DYN`).
fn elf_is_pie(data: &[u8]) -> bool {
    if data.len() < core::mem::size_of::<crate::elf::Elf64Hdr>() {
        return false;
    }
    let hdr: &crate::elf::Elf64Hdr =
        unsafe { &*(data.as_ptr() as *const crate::elf::Elf64Hdr) };
    hdr.e_ident[..4] == [0x7f, b'E', b'L', b'F'] && hdr.e_type == 3 // ET_DYN
}

/// Lowest PT_LOAD virtual address (the library's link base; 0 for `. = 0` PIE).
fn first_load_vaddr(data: &[u8]) -> Option<u64> {
    use core::mem::size_of;

    if data.len() < size_of::<crate::elf::Elf64Hdr>() {
        return None;
    }
    let hdr: &crate::elf::Elf64Hdr =
        unsafe { &*(data.as_ptr() as *const crate::elf::Elf64Hdr) };
    if hdr.e_ident[..4] != [0x7f, b'E', b'L', b'F'] {
        return None;
    }

    let phoff = hdr.e_phoff as usize;
    let phentsize = hdr.e_phentsize as usize;
    let phnum = hdr.e_phnum as usize;
    if phentsize != size_of::<crate::elf::Elf64Phdr>() {
        return None;
    }
    if phoff + phnum * phentsize > data.len() {
        return None;
    }

    let mut min_vaddr: Option<u64> = None;
    for i in 0..phnum {
        let off = phoff + i * phentsize;
        let phdr: &crate::elf::Elf64Phdr =
            unsafe { &*(data.as_ptr().add(off) as *const crate::elf::Elf64Phdr) };
        if phdr.p_type == 1 {
            min_vaddr = Some(match min_vaddr {
                Some(m) => m.min(phdr.p_vaddr),
                None => phdr.p_vaddr,
            });
        }
    }
    min_vaddr
}

/// Stable 192-bit reuse key for an NXL path.
///
/// The path is canonicalized first (`C:\System\Libraries\x.nxl` and
/// `C:\NeoDOS\Libraries\x.nxl` are the same file) and hashed
/// case-insensitively, so the key does not depend on a truncated prefix
/// (#777). Two different basenames, even if they share the first 23 bytes,
/// produce different keys.
fn nxl_slot_name(path: &str) -> [u8; 24] {
    let canonical = crate::paths::canonicalize(path);
    let key = canonical.as_deref().unwrap_or(path);
    let mut h = [
        0xcbf2_9ce4_8422_2325u64,
        0x9e37_79b9_7f4a_7c15u64,
        0xbf58_476d_1ce4_e5b9u64,
    ];
    for byte in key.bytes() {
        let b = byte.to_ascii_lowercase() as u64;
        h[0] = (h[0] ^ b).wrapping_mul(0x0000_0100_0000_01b3);
        h[1] = h[1].rotate_left(7) ^ b.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h[2] = (h[2] ^ b.wrapping_add(0x9e37)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    }
    let mut n = [0u8; 24];
    n[..8].copy_from_slice(&h[0].to_le_bytes());
    n[8..16].copy_from_slice(&h[1].to_le_bytes());
    n[16..].copy_from_slice(&h[2].to_le_bytes());
    n
}

/// True when a slot's stored name matches `path` (prefix compare, NUL-padded).
fn slot_name_matches(slot_name: &[u8; 24], path: &str) -> bool {
    let want = nxl_slot_name(path);
    slot_name == &want
}

/// Locate a section by name: `(sh_addr, file offset, size, entry size)`.
fn find_section(data: &[u8], want: &[u8]) -> Option<(u64, usize, usize, usize)> {
    use core::mem::size_of;

    if data.len() < size_of::<crate::elf::Elf64Hdr>() {
        return None;
    }
    let hdr: &crate::elf::Elf64Hdr =
        unsafe { &*(data.as_ptr() as *const crate::elf::Elf64Hdr) };
    if hdr.e_ident[..4] != [0x7f, b'E', b'L', b'F'] {
        return None;
    }

    let shoff = hdr.e_shoff as usize;
    let shentsize = hdr.e_shentsize as usize;
    let shnum = hdr.e_shnum as usize;
    let shstrndx = hdr.e_shstrndx as usize;
    if shentsize < size_of::<Elf64Shdr>() || shnum == 0 || shstrndx >= shnum {
        return None;
    }
    if shoff.checked_add(shnum.checked_mul(shentsize)?)? > data.len() {
        return None;
    }

    let shdr_at = |i: usize| -> Option<&Elf64Shdr> {
        let off = shoff + i * shentsize;
        if off + size_of::<Elf64Shdr>() > data.len() {
            return None;
        }
        Some(unsafe { &*(data.as_ptr().add(off) as *const Elf64Shdr) })
    };

    let shstr = shdr_at(shstrndx)?;
    let st_off = shstr.sh_offset as usize;
    let st_end = st_off.checked_add(shstr.sh_size as usize)?;
    let strtab = data.get(st_off..st_end)?;

    for i in 0..shnum {
        if let Some(sh) = shdr_at(i) {
            let no = sh.sh_name as usize;
            if no < strtab.len() {
                let end = strtab[no..]
                    .iter()
                    .position(|&b| b == 0)
                    .map(|p| no + p)
                    .unwrap_or(strtab.len());
                if &strtab[no..end] == want {
                    return Some((
                        sh.sh_addr,
                        sh.sh_offset as usize,
                        sh.sh_size as usize,
                        sh.sh_entsize as usize,
                    ));
                }
            }
        }
    }
    None
}

/// NUL-terminated name at `off` in a string table.
fn strtab_name(strtab: &[u8], off: usize) -> Option<&[u8]> {
    if off >= strtab.len() {
        return None;
    }
    let end = strtab[off..]
        .iter()
        .position(|&b| b == 0)
        .map(|p| off + p)
        .unwrap_or(strtab.len());
    let name = &strtab[off..end];
    if name.is_empty() { None } else { Some(name) }
}

/// Find the virtual address (link-relative) of the `.export_table` section.
///
/// Legacy NXLs place the export table at offset 0; PIE NXLs let lld map the ELF
/// header into the first LOAD segment, so the table moves. Consumers still read
/// `returned_base + 0`, so the loader must report the table's real address.
fn nxl_export_table_offset(data: &[u8]) -> Option<u64> {
    find_section(data, b".export_table").map(|(addr, _, _, _)| addr)
}

/// Register every defined symbol exported by a PIE NXL under `load_offset`.
///
/// #964: an export whose runtime address falls outside the image segments is
/// rejected for the whole file before any symbol is published, so a malformed
/// `.dynsym` cannot leak an out-of-image function pointer into the registry.
fn register_nxl_symbols(
    data: &[u8],
    load_offset: u64,
    segments: &[SegmentInfo],
) -> Result<(), &'static str> {
    use core::mem::size_of;

    let (_, dynsym_off, dynsym_size, dynsym_ent) =
        match find_section(data, b".dynsym") { Some(s) => s, None => return Ok(()) };
    let (_, dynstr_off, dynstr_size, _) =
        match find_section(data, b".dynstr") { Some(s) => s, None => return Ok(()) };
    if dynsym_ent < size_of::<Elf64Sym>() {
        return Ok(());
    }
    let strtab = match data.get(dynstr_off..dynstr_off.saturating_add(dynstr_size)) {
        Some(s) => s,
        None => return Ok(()),
    };
    let count = dynsym_size / dynsym_ent;

    // First pass: validate every candidate export. Absolute/common symbols
    // (SHN_ABS/SHN_COMMON and above) are not image addresses and are skipped.
    for i in 1..count {
        let off = dynsym_off + i * dynsym_ent;
        if off + size_of::<Elf64Sym>() > data.len() {
            break;
        }
        let sym: &Elf64Sym = unsafe { &*(data.as_ptr().add(off) as *const Elf64Sym) };
        if sym.st_shndx == 0 || sym.st_shndx >= 0xFF00 {
            continue;
        }
        let addr = load_offset
            .checked_add(sym.st_value)
            .ok_or("NXL export address overflow")?;
        // Zero-sized markers such as `__nxl_end` legitimately sit one past
        // the last byte of a segment; sized symbols must fit entirely.
        let inside = if sym.st_size == 0 {
            nxl_image_contains(segments, addr, 0)
        } else {
            nxl_image_contains(segments, addr, sym.st_size)
        };
        if !inside {
            return Err("NXL export outside the image");
        }
    }

    // Second pass: publish only after the whole table validated.
    let mut reg = NXL_SYMBOLS.lock();
    for i in 1..count {
        let off = dynsym_off + i * dynsym_ent;
        if off + size_of::<Elf64Sym>() > data.len() {
            break;
        }
        let sym: &Elf64Sym = unsafe { &*(data.as_ptr().add(off) as *const Elf64Sym) };
        if sym.st_shndx == 0 || sym.st_shndx >= 0xFF00 {
            continue;
        }
        let name = match strtab_name(strtab, sym.st_name as usize) {
            Some(n) => n,
            None => continue,
        };
        let addr = load_offset.wrapping_add(sym.st_value);
        if let Some(entry) = reg.iter_mut().find(|(n, _)| n.as_slice() == name) {
            entry.1 = addr;
        } else {
            reg.push((name.to_vec(), addr));
        }
    }
    Ok(())
}

/// Look up an exported NXL symbol by name.
pub fn nxl_lookup_symbol(name: &str) -> Option<u64> {
    nxl_lookup_symbol_bytes(name.as_bytes())
}

fn nxl_lookup_symbol_bytes(name: &[u8]) -> Option<u64> {
    let reg = NXL_SYMBOLS.lock();
    reg.iter().find(|(n, _)| n.as_slice() == name).map(|(_, a)| *a)
}

/// True when `[addr, addr + len)` fits inside one loaded image segment.
fn nxl_image_contains(segments: &[SegmentInfo], addr: u64, len: u64) -> bool {
    let Some(end) = addr.checked_add(len) else { return false };
    segments.iter().any(|seg| {
        let seg_end = seg.vaddr.saturating_add(seg.memsz);
        addr >= seg.vaddr && end <= seg_end
    })
}

/// Walk every resolved import relocation, calling `emit(name, slot, value)`.
/// Shared by the validation and write passes so both see the same table.
fn walk_nxl_imports<F>(
    data: &[u8],
    load_offset: u64,
    log_unresolved: bool,
    mut emit: F,
) -> Result<(), &'static str>
where
    F: FnMut(&[u8], u64, u64) -> Result<(), &'static str>,
{
    use core::mem::size_of;

    let (_, dynstr_off, dynstr_size, _) =
        match find_section(data, b".dynstr") { Some(s) => s, None => return Ok(()) };
    let (_, dynsym_off, dynsym_size, dynsym_ent) =
        match find_section(data, b".dynsym") { Some(s) => s, None => return Ok(()) };
    if dynsym_ent < size_of::<Elf64Sym>() {
        return Ok(());
    }
    let strtab = match data.get(dynstr_off..dynstr_off.saturating_add(dynstr_size)) {
        Some(s) => s,
        None => return Ok(()),
    };
    let sym_count = dynsym_size / dynsym_ent;

    for rela_name in [b".rela.dyn".as_slice(), b".rela.plt".as_slice()] {
        let (_, rela_off, rela_size, rela_ent) =
            match find_section(data, rela_name) { Some(s) => s, None => continue };
        if rela_ent < size_of::<crate::elf::Elf64Rela>() {
            continue;
        }
        let count = rela_size / rela_ent;
        for i in 0..count {
            let off = rela_off + i * rela_ent;
            if off + size_of::<crate::elf::Elf64Rela>() > data.len() {
                break;
            }
            let rela: &crate::elf::Elf64Rela =
                unsafe { &*(data.as_ptr().add(off) as *const crate::elf::Elf64Rela) };
            let r_type = (rela.r_info & 0xFFFF_FFFF) as u32;
            // R_X86_64_64 = 1, R_X86_64_GLOB_DAT = 6, R_X86_64_JUMP_SLOT = 7
            if !matches!(r_type, 1 | 6 | 7) {
                continue;
            }
            let sym_idx = (rela.r_info >> 32) as usize;
            if sym_idx >= sym_count {
                continue;
            }
            let sym_off = dynsym_off + sym_idx * dynsym_ent;
            if sym_off + size_of::<Elf64Sym>() > data.len() {
                continue;
            }
            let sym: &Elf64Sym = unsafe { &*(data.as_ptr().add(sym_off) as *const Elf64Sym) };
            let name = match strtab_name(strtab, sym.st_name as usize) {
                Some(n) => n,
                None => continue,
            };
            match nxl_lookup_symbol_bytes(name) {
                Some(target) => {
                    // S + A for R_X86_64_64; A is normally 0 for GLOB_DAT/JUMP_SLOT.
                    let value = target.wrapping_add(rela.r_addend as u64);
                    let slot = load_offset
                        .checked_add(rela.r_offset)
                        .ok_or("NXL import offset overflow")?;
                    emit(name, slot, value)?;
                }
                None => {
                    if log_unresolved {
                        kwarn!(LogSubsys::Nxl, "unresolved NXL import {:?}", name);
                    }
                }
            }
        }
    }
    Ok(())
}

/// Resolve `R_X86_64_64/GLOB_DAT/JUMP_SLOT` imports of a PIE NXL against the
/// registry of already-loaded NXEs, patching the target slots in place.
///
/// #964: every destination is validated against the loaded segments before
/// anything is written; an out-of-image or misaligned slot rejects the load
/// instead of becoming an arbitrary Ring-0 write.
fn resolve_nxl_imports(
    data: &[u8],
    load_offset: u64,
    segments: &[SegmentInfo],
) -> Result<(), &'static str> {
    // Pass 1: validate without writing.
    walk_nxl_imports(data, load_offset, false, |_name, slot, _value| {
        if slot & 7 != 0 || !nxl_image_contains(segments, slot, 8) {
            return Err("NXL import target outside the image");
        }
        Ok(())
    })?;

    // Pass 2: apply. Re-check defensively even though pass 1 validated.
    walk_nxl_imports(data, load_offset, true, |name, slot, value| {
        if slot & 7 != 0 || !nxl_image_contains(segments, slot, 8) {
            return Err("NXL import target outside the image");
        }
        // GOT slots are in the USER_ACCESSIBLE NXL image (#639).
        crate::hal::safe::with_user_access(|| unsafe {
            core::ptr::write_volatile(slot as *mut u64, value)
        });
        kdebug!(LogSubsys::Nxl, "resolved NXL import {:?} -> 0x{:x}", name, value);
        Ok(())
    })
}

/// Load a position-independent (PIE/ET_DYN) NXL into any free slot.
///
/// The library is linked at virtual 0 and `load_elf` is given a non-zero
/// `load_offset`, which makes it apply the `R_X86_64_RELATIVE` relocations from
/// `.rela.dyn`. The result is identical in shape to the legacy fixed-base path
/// (base returned is the export-table address).
fn nxl_load_pie(data: &[u8], image_size: usize, path: &str) -> Option<u64> {
    // Reuse an already-loaded PIE by file name (base is not fixed any more).
    {
        let registry = NXL_REGISTRY.lock();
        for slot in registry.iter() {
            if slot.loaded && slot_name_matches(&slot.name, path) {
                kdebug!(LogSubsys::Nxl, "PIE '{}' already loaded at 0x{:x}, reusing", path, slot.base);
                return Some(slot.base);
            }
        }
    }

    // Reserve any free slot: a PIE does not care which base it lands on.
    let (slot_idx, base) = {
        let mut registry = NXL_REGISTRY.lock();
        match registry.iter().position(|s| !s.loaded) {
            Some(i) => {
                // Mark taken immediately (same TOCTOU guard as the legacy path).
                registry[i].loaded = true;
                (i, registry[i].base)
            }
            None => {
                kerror!(LogSubsys::Nxl, "No free NXL slot for PIE '{}'", path);
                return None;
            }
        }
    };

    let min_vaddr = first_load_vaddr(data).unwrap_or(0);
    let load_offset = base.wrapping_sub(min_vaddr);

    kinfo!(LogSubsys::Nxl, "Loading PIE '{}' @ slot {} => 0x{:x} (link 0x{:x}, offset 0x{:x})",
        path, slot_idx, base, min_vaddr, load_offset);

    let kroot = paging::kernel_pml4();
    let region = crate::elf::LoadRegion::new(base, NXL_SLOT_SIZE);
    let result = match crate::elf::load_elf_in_root(data, region, None, load_offset, kroot) {
        Ok(r) => {
            strip_kernel_template_user(kroot, base, base + NXL_SLOT_SIZE);
            r
        }
        Err(e) => {
            kerror!(LogSubsys::Nxl, "PIE ELF load failed for '{}': {:?}", path, e);
            release_failed_template_slot(slot_idx, base, None);
            return None;
        }
    };
    kdebug!(LogSubsys::Nxl, "PIE entry=0x{:x}", result.entry);

    // B2: publish exports and resolve imports in the global template.
    if let Err(e) = register_nxl_symbols(data, load_offset, &result.segments) {
        kerror!(LogSubsys::Nxl, "PIE '{}' export validation failed: {}", path, e);
        release_failed_template_slot(slot_idx, base, None);
        return None;
    }
    if let Err(e) = resolve_nxl_imports_in_root(data, load_offset, &result.segments, kroot) {
        kerror!(LogSubsys::Nxl, "PIE '{}' import validation failed: {}", path, e);
        release_failed_template_slot(slot_idx, base, Some(&result.segments));
        return None;
    }

    // Consumers read `returned_base + 0` as the export table. Find the real
    // section address (PIE moves it past the mapped ELF header) and report
    // that absolute address, matching the legacy fixed-base contract.
    let export_off = nxl_export_table_offset(data).unwrap_or(0);
    let export_addr = load_offset.wrapping_add(export_off);
    if export_off != 0 {
        kdebug!(LogSubsys::Nxl, "PIE '{}' export table at load+0x{:x}", path, export_off);
    }

    // ABI convention for relocatable (PIE) NXLs: the export table starts with
    // `version: u32`. Reject an unset version (0) so an incompatible library
    // fails closed instead of being used blindly (#584).
    let abi_version = root_read_u32(kroot, export_addr).unwrap_or(0);
    if abi_version == 0 {
        kerror!(LogSubsys::Nxl, "PIE '{}' export table version is 0 (unset), refusing", path);
        release_failed_template_slot(slot_idx, base, Some(&result.segments));
        return None;
    }
    kinfo!(LogSubsys::Nxl, "PIE '{}' ABI version {}", path, abi_version);

    {
        let mut modules = NXL_MODULES.lock();
        modules[slot_idx] = Some(NxlModule {
            segments: result.segments.clone(),
            load_offset,
            image: data.to_vec(),
        });
    }
    {
        let mut registry = NXL_REGISTRY.lock();
        registry[slot_idx] = NxlSlot {
            loaded: true,
            base: export_addr,
            size: image_size,
            name: nxl_slot_name(path),
        };
    }

    kinfo!(LogSubsys::Nxl, "PIE '{}' => export table 0x{:x} (load 0x{:x}, {} bytes)",
        path, export_addr, base, image_size);
    Some(export_addr)
}

/// Peek at the ELF header to find the first PT_LOAD virtual address, aligned to slot size.
fn elf_compiled_base(data: &[u8]) -> Option<u64> {
    use core::mem::size_of;

    if data.len() < size_of::<crate::elf::Elf64Hdr>() {
        return None;
    }

    let hdr: &crate::elf::Elf64Hdr = unsafe { &*(data.as_ptr() as *const crate::elf::Elf64Hdr) };
    if hdr.e_ident[..4] != [0x7f, b'E', b'L', b'F'] {
        return None;
    }

    let phoff = hdr.e_phoff as usize;
    let phentsize = hdr.e_phentsize as usize;
    let phnum = hdr.e_phnum as usize;

    if phentsize != size_of::<crate::elf::Elf64Phdr>() {
        return None;
    }
    if phoff + phnum * phentsize > data.len() {
        return None;
    }

    for i in 0..phnum {
        let off = phoff + i * phentsize;
        let phdr: &crate::elf::Elf64Phdr = unsafe { &*(data.as_ptr().add(off) as *const crate::elf::Elf64Phdr) };
        if phdr.p_type == 1 {
            // Align base to slot boundary
            return Some(phdr.p_vaddr & !(NXL_SLOT_SIZE - 1));
        }
    }

    None
}

fn resolve_nxl_fallback(vfs: &mut crate::fs::vfs::Vfs, path: &str) -> Option<(usize, VfsNode)> {
    let file_name = path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(path);

    for drive_idx in 0..vfs.drives.len() {
        if vfs.drives[drive_idx].is_none() {
            continue;
        }

        if let Some(found) = search_directory(vfs, drive_idx, 0, file_name, 0) {
            return Some(found);
        }
    }

    None
}

fn search_directory(
    vfs: &mut crate::fs::vfs::Vfs,
    drive_idx: usize,
    inode: u32,
    file_name: &str,
    depth: usize,
) -> Option<(usize, VfsNode)> {
    if depth > 16 {
        return None;
    }

    let mut index = 0usize;
    loop {
        match vfs.readdir(drive_idx, inode, index) {
            Ok(Some(entry)) => {
                if entry.name.eq_ignore_ascii_case(file_name) && (entry.node.mode & MODE_FILE) != 0 {
                    return Some((drive_idx, entry.node));
                }

                if (entry.node.mode & MODE_DIR) != 0 {
                    if let Some(found) = search_directory(vfs, drive_idx, entry.node.inode, file_name, depth + 1) {
                        return Some(found);
                    }
                }

                index += 1;
            }
            Ok(None) => break,
            Err(_) => {
                index += 1;
            }
        }
    }

    None
}

/// Build a minimal PIE ELF (in memory) with one undefined symbol referenced by
/// a `R_X86_64_GLOB_DAT` relocation at `r_offset = 0`. Used to exercise
/// `resolve_nxl_imports` deterministically without shipping a second NXL.
///
/// Sections: null, `.dynsym`, `.dynstr`, `.rela.dyn`, `.shstrtab`.
fn build_synthetic_import_elf(sym_name: &[u8]) -> alloc::vec::Vec<u8> {
    build_synthetic_import_elf_at(sym_name, 0, 0, 0)
}

/// Same as [`build_synthetic_import_elf`] but lets the test choose the
/// relocation offset and the symbol's section/value (to build defined exports
/// and out-of-image targets).
fn build_synthetic_import_elf_at(
    sym_name: &[u8],
    r_offset: u64,
    st_shndx: u16,
    st_value: u64,
) -> alloc::vec::Vec<u8> {
    fn put16(b: &mut [u8], o: usize, v: u16) { b[o..o + 2].copy_from_slice(&v.to_le_bytes()); }
    fn put32(b: &mut [u8], o: usize, v: u32) { b[o..o + 4].copy_from_slice(&v.to_le_bytes()); }
    fn put64(b: &mut [u8], o: usize, v: u64) { b[o..o + 8].copy_from_slice(&v.to_le_bytes()); }

    const DYNSTR_OFF: usize = 64;
    let mut dynstr: alloc::vec::Vec<u8> = alloc::vec![0u8];
    dynstr.extend_from_slice(sym_name);
    dynstr.push(0);

    let dynsym_off = (DYNSTR_OFF + dynstr.len() + 7) & !7;
    const DYNSYM_SIZE: usize = 48; // 2 entries × 24
    let rela_off = dynsym_off + DYNSYM_SIZE;
    const RELA_SIZE: usize = 24;
    let shstr_off = rela_off + RELA_SIZE;

    let mut shstr: alloc::vec::Vec<u8> = alloc::vec![0u8];
    shstr.extend_from_slice(b".dynsym\0");   // name off 1
    shstr.extend_from_slice(b".dynstr\0");   // name off 9
    shstr.extend_from_slice(b".rela.dyn\0"); // name off 17
    shstr.extend_from_slice(b".shstrtab\0"); // name off 27

    let shoff = (shstr_off + shstr.len() + 7) & !7;
    const SHNUM: usize = 5;
    let mut b = alloc::vec![0u8; shoff + SHNUM * 64];

    // ELF header (ET_DYN, little-endian, 64-bit).
    b[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    b[4] = 2; // ELFCLASS64
    b[5] = 1; // ELFDATA2LSB
    b[6] = 1; // EV_CURRENT
    put16(&mut b, 16, 3);  // e_type = ET_DYN
    put16(&mut b, 18, 62); // e_machine = EM_X86_64
    put32(&mut b, 20, 1);  // e_version
    put64(&mut b, 40, shoff as u64); // e_shoff
    put16(&mut b, 52, 64); // e_ehsize
    put16(&mut b, 54, 56); // e_phentsize
    put16(&mut b, 56, 0);  // e_phnum
    put16(&mut b, 58, 64); // e_shentsize
    put16(&mut b, 60, SHNUM as u16);
    put16(&mut b, 62, 4);  // e_shstrndx = .shstrtab

    // .dynstr
    b[DYNSTR_OFF..DYNSTR_OFF + dynstr.len()].copy_from_slice(&dynstr);

    // .dynsym[1]: "sym_name" (undefined by default; callers can define it)
    let e1 = dynsym_off + 24;
    put32(&mut b, e1, 1);        // st_name -> dynstr offset 1
    b[e1 + 4] = 0x10;            // st_info = GLOBAL NOTYPE
    put16(&mut b, e1 + 6, st_shndx);
    put64(&mut b, e1 + 8, st_value);

    // .rela.dyn[0]: GLOB_DAT on symbol 1, at `r_offset`
    put64(&mut b, rela_off, r_offset);          // r_offset
    put64(&mut b, rela_off + 8, (1u64 << 32) | 6); // r_info = sym 1, type 6
    put64(&mut b, rela_off + 16, 0);            // r_addend

    // .shstrtab
    b[shstr_off..shstr_off + shstr.len()].copy_from_slice(&shstr);

    // Section headers.
    let mut wsh = |i: usize, name: u32, typ: u32, flags: u64, off: usize, size: u64,
                   link: u32, info: u32, align: u64, entsize: u64| {
        let o = shoff + i * 64;
        put32(&mut b, o, name);
        put32(&mut b, o + 4, typ);
        put64(&mut b, o + 8, flags);
        put64(&mut b, o + 24, off as u64);
        put64(&mut b, o + 32, size);
        put32(&mut b, o + 40, link);
        put32(&mut b, o + 44, info);
        put64(&mut b, o + 48, align);
        put64(&mut b, o + 56, entsize);
    };
    // index 0 = null (zeroed)
    wsh(1, 1, 11, 2, dynsym_off, DYNSYM_SIZE as u64, 2, 1, 8, 24); // .dynsym
    wsh(2, 9, 3, 2, DYNSTR_OFF, dynstr.len() as u64, 0, 0, 1, 0);  // .dynstr
    wsh(3, 17, 4, 2, rela_off, RELA_SIZE as u64, 1, 0, 8, 24);     // .rela.dyn
    wsh(4, 27, 3, 0, shstr_off, shstr.len() as u64, 0, 0, 1, 0);   // .shstrtab

    b
}

/// Register NXL loader tests with the kernel test framework.
pub fn register_nxl_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_ne;
    use crate::test_true;

    test_case!("nxl_reuse_key_is_canonical_and_not_a_prefix", {
        // Both spellings resolve to the same file and must share the key.
        test_eq!(
            nxl_slot_name("C:\\NeoDOS\\Libraries\\math.nxl"),
            nxl_slot_name("C:\\System\\Libraries\\math.nxl")
        );
        // Differing after byte 23 of the old truncated name: different keys.
        test_ne!(
            nxl_slot_name("C:\\NeoDOS\\Libraries\\aaaaaaaaaaaaaaaaaaaaaaa1.nxl"),
            nxl_slot_name("C:\\NeoDOS\\Libraries\\aaaaaaaaaaaaaaaaaaaaaaa2.nxl")
        );
    });

    test_case!("nxl_same_library_two_spellings_reuses_the_base", {
        let Some(first) = nxl_load("C:\\System\\Libraries\\math.nxl") else {
            return Err("math.nxl not loaded");
        };
        let Some(second) = nxl_load("C:\\NeoDOS\\Libraries\\math.nxl") else {
            return Err("math.nxl legacy path not loaded");
        };
        test_eq!(first, second);
    });

    // `math.nxl` is a userland (PIE) library; tests load it on demand.
    test_case!("nxl_pie_math_export_table", {
        let base = match nxl_load("C:\\System\\Libraries\\math.nxl") {
            Some(b) => b,
            None => return Err("math.nxl not loaded"),
        };

        // MathAbiTable: version: u32 @ 0, add: fn(i64,i64)->i64 @ 8.
        let add: extern "C" fn(i64, i64) -> i64 = unsafe {
            core::mem::transmute(crate::hal::safe::with_user_access(|| {
                core::ptr::read_volatile(base.wrapping_add(8) as *const u64)
            }))
        };
        // The test executes user-mapped NXL code from Ring 0 on purpose.
        let (r1, r2) = crate::arch::x64::features::without_smep(|| {
            crate::hal::safe::with_user_access(|| (add(2, 3), add(-4, 1)))
        });
        test_eq!(r1, 5);
        test_eq!(r2, -3);
    });

    // B2: named symbol resolution from the library's `.dynsym`.
    test_case!("nxl_symbol_lookup_math_add", {
        let base = match nxl_load("C:\\System\\Libraries\\math.nxl") {
            Some(b) => b,
            None => return Err("math.nxl not loaded"),
        };
        let addr = match nxl_lookup_symbol("math_add") {
            Some(a) => a,
            None => return Err("math_add not exported in .dynsym"),
        };
        let add: extern "C" fn(i64, i64) -> i64 = unsafe { core::mem::transmute(addr) };
        let (r1, r2) = crate::arch::x64::features::without_smep(|| {
            crate::hal::safe::with_user_access(|| (add(2, 3), add(40, 2)))
        });
        test_eq!(r1, 5);
        test_eq!(r2, 42);

        // The exported object symbol must match the export-table address.
        test_eq!(nxl_lookup_symbol("MATH_EXPORT_TABLE"), Some(base));
    });

    // B2: import resolution writes the registry address into the target slot.
    test_case!("nxl_resolve_import_glob_dat", {
        use crate::memory::address_space::SegmentInfo;
        NXL_SYMBOLS.lock().push((b"fake_target".to_vec(), 0x1234_5678_9ABC_DEF0));
        let blob = build_synthetic_import_elf(b"fake_target");
        let mut slot: u64 = 0;
        let base = &mut slot as *mut u64 as u64;
        let segs = [SegmentInfo { vaddr: base, memsz: 8, flags: 6 }];
        test_true!(resolve_nxl_imports(&blob, base, &segs).is_ok());
        test_eq!(slot, 0x1234_5678_9ABC_DEF0);
    });

    // B2: an unresolved import leaves the slot untouched (and only warns).
    test_case!("nxl_resolve_import_unresolved", {
        use crate::memory::address_space::SegmentInfo;
        let blob = build_synthetic_import_elf(b"missing_symbol_xyz");
        let mut slot: u64 = 0xAAAA_AAAA_AAAA_AAAA;
        let base = &mut slot as *mut u64 as u64;
        let segs = [SegmentInfo { vaddr: base, memsz: 8, flags: 6 }];
        test_true!(resolve_nxl_imports(&blob, base, &segs).is_ok());
        test_eq!(slot, 0xAAAA_AAAA_AAAA_AAAA);
    });

    // #964: an import whose r_offset lands outside the image must be rejected
    // before the write, leaving the target variable untouched.
    test_case!("nxl_resolve_import_rejects_out_of_image", {
        use crate::memory::address_space::SegmentInfo;
        NXL_SYMBOLS.lock().push((b"fake_oob".to_vec(), 0x1234));
        let blob = build_synthetic_import_elf_at(b"fake_oob", 0x1000, 0, 0);
        let mut slot: u64 = 0xAAAA_AAAA_AAAA_AAAA;
        let base = &mut slot as *mut u64 as u64;
        let segs = [SegmentInfo { vaddr: base, memsz: 8, flags: 6 }];
        test_true!(resolve_nxl_imports(&blob, base, &segs).is_err());
        test_eq!(slot, 0xAAAA_AAAA_AAAA_AAAA);
    });

    // #964: a misaligned r_offset is rejected too (write_volatile<u64> needs
    // an aligned destination).
    test_case!("nxl_resolve_import_rejects_misaligned_target", {
        use crate::memory::address_space::SegmentInfo;
        NXL_SYMBOLS.lock().push((b"fake_unaligned".to_vec(), 0x1234));
        let blob = build_synthetic_import_elf_at(b"fake_unaligned", 1, 0, 0);
        let mut slot: u64 = 0xAAAA_AAAA_AAAA_AAAA;
        let base = &mut slot as *mut u64 as u64;
        let segs = [SegmentInfo { vaddr: base, memsz: 16, flags: 6 }];
        test_true!(resolve_nxl_imports(&blob, base, &segs).is_err());
        test_eq!(slot, 0xAAAA_AAAA_AAAA_AAAA);
    });

    // #964: an export whose address falls outside the image is rejected for
    // the whole table and never reaches NXL_SYMBOLS.
    test_case!("nxl_register_export_rejects_out_of_image", {
        use crate::memory::address_space::SegmentInfo;
        let blob = build_synthetic_import_elf_at(b"evil_export_964", 0, 1, 0x1000);
        let mut slot: u64 = 0;
        let base = &mut slot as *mut u64 as u64;
        let segs = [SegmentInfo { vaddr: base, memsz: 8, flags: 6 }];
        test_true!(register_nxl_symbols(&blob, base, &segs).is_err());
        test_eq!(nxl_lookup_symbol("evil_export_964"), None);
    });

    // B2 end-to-end: load a real PIE NXL that imports `math_add` from
    // `math.nxl` and call it. The loader must resolve the cross-library
    // GLOB_DAT + the R_X86_64_64 export-table pointer from the registry.
    test_case!("nxl_cross_library_import_end_to_end", {
        // Provider must be loaded so `math_add` is in the registry.
        if nxl_load("C:\\System\\Libraries\\math.nxl").is_none() {
            return Err("math.nxl not loaded");
        }
        static ARITH: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/arith_nxl_fixture.dat"
        ));
        let base = match nxl_load_pie(ARITH, ARITH.len(), "arith.test") {
            Some(b) => b,
            None => return Err("failed to load arith fixture"),
        };
        // ArithAbiTable: version: u32 @ 0, sum3: fn(i64,i64,i64)->i64 @ 8.
        let sum3: extern "C" fn(i64, i64, i64) -> i64 = unsafe {
            core::mem::transmute(crate::hal::safe::with_user_access(|| {
                core::ptr::read_volatile(base.wrapping_add(8) as *const u64)
            }))
        };
        let (r1, r2) = crate::arch::x64::features::without_smep(|| {
            crate::hal::safe::with_user_access(|| (sum3(1, 2, 3), sum3(10, -4, 1)))
        });
        test_eq!(r1, 6);
        test_eq!(r2, 7);
    });

    // ABI freeze: the core `libneodos.nxl` AbiTable must keep its version and
    // field order. `version: u32` is index 43 (43 u64 fields precede it).
    test_case!("nxl_core_abi_table_frozen", {
        let base = CORE_EXPORT_BASE.load(Ordering::Relaxed);
        test_true!(base != 0);
        // Version is the first field now (uniform version-first convention).
        let version = crate::hal::safe::with_user_access(|| unsafe {
            core::ptr::read_volatile(base as *const u32)
        });
        test_eq!(version, 8);
        // Pointer table follows `version: u32` + 4 bytes padding; sys_exit is
        // first (offset 8), sys_write second (offset 16).
        let sys_exit = crate::hal::safe::with_user_access(|| unsafe {
            core::ptr::read_volatile((base + 8) as *const u64)
        });
        test_true!(sys_exit >= 0x1e00_0000 && sys_exit < 0x1e20_0000);
        let sys_write = crate::hal::safe::with_user_access(|| unsafe {
            core::ptr::read_volatile((base + 16) as *const u64)
        });
        test_true!(sys_write >= 0x1e00_0000 && sys_write < 0x1e20_0000);
    });

    // console.nxl / net.nxl are PIE now: they must load into any free slot
    // (previously fixed bases 0x1e080000/0x1e0c0000 collided with dynamically
    // placed PIE libraries).
    test_case!("nxl_console_pie_load", {
        let base = match nxl_load("C:\\System\\Libraries\\console.nxl") {
            Some(b) => b,
            None => return Err("console.nxl not loaded"),
        };
        let v = crate::hal::safe::with_user_access(|| unsafe {
            core::ptr::read_volatile(base as *const u32)
        });
        test_eq!(v, 3);
    });

    test_case!("nxl_net_pie_load", {
        let base = match nxl_load("C:\\System\\Libraries\\net.nxl") {
            Some(b) => b,
            None => return Err("net.nxl not loaded"),
        };
        let v = crate::hal::safe::with_user_access(|| unsafe {
            core::ptr::read_volatile(base as *const u32)
        });
        test_eq!(v, 1);
    });

    // Units service exported by math.nxl and reused at runtime via `libmath`
    // (neomem et al.). 12.75 GiB == 13_690_208_256 bytes.
    test_case!("nxl_math_units_service", {
        if nxl_load("C:\\System\\Libraries\\math.nxl").is_none() {
            return Err("math.nxl not loaded");
        }
        let kib_to_bytes: extern "C" fn(u64) -> u64 = unsafe {
            core::mem::transmute(
                nxl_lookup_symbol("math_kib_to_bytes").ok_or("math_kib_to_bytes missing")?,
            )
        };
        let (r1, r2) = crate::arch::x64::features::without_smep(|| {
            crate::hal::safe::with_user_access(|| (kib_to_bytes(2), kib_to_bytes(0)))
        });
        test_eq!(r1, 2048);
        test_eq!(r2, 0);

        let bytes = 13_690_208_256u64;
        let scale: extern "C" fn(u64) -> u64 = unsafe {
            core::mem::transmute(
                nxl_lookup_symbol("math_scale_size").ok_or("math_scale_size missing")?,
            )
        };
        let packed = crate::arch::x64::features::without_smep(|| {
            crate::hal::safe::with_user_access(|| scale(bytes))
        });
        test_eq!(packed >> 32, 3); // GB
        test_eq!(packed & 0xFFFF_FFFF, 1275); // 12.75 * 100

        let fmt: extern "C" fn(u64, *mut u8, usize) -> usize = unsafe {
            core::mem::transmute(
                nxl_lookup_symbol("math_format_size").ok_or("math_format_size missing")?,
            )
        };
        let mut buf = [0u8; 16];
        let n = crate::arch::x64::features::without_smep(|| {
            crate::hal::safe::with_user_access(|| fmt(bytes, buf.as_mut_ptr(), buf.len()))
        });
        test_eq!(&buf[..n], &b"12.75 GB"[..]);
    });
}
