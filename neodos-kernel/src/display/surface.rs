//! Surface allocation, user mapping and release for the display device.

use alloc::vec::Vec;
use super::{
    DisplayError, Surface, DISPLAY_MAX_DIM, DISPLAY_MAX_PIXELS, DISPLAY_STATE,
    DISPLAY_FORMAT_XRGB8888, MAP_LOCK, MAX_SURFACES, PAGE_SIZE,
};
use crate::arch::x64::paging;
use crate::scheduler::types::{MMAP_FLAG_ANON, MMAP_FLAG_DISPLAY};
use crate::scheduler::MmapRegion;

fn resolve_size(
    fb_w: u32,
    fb_h: u32,
    width: u32,
    height: u32,
) -> Result<(u32, u32, u64), DisplayError> {
    let w = if width == 0 { fb_w } else { width };
    let h = if height == 0 { fb_h } else { height };
    if w == 0 || h == 0 || w > DISPLAY_MAX_DIM || h > DISPLAY_MAX_DIM {
        return Err(DisplayError::InvalidParam);
    }
    let pixels = (w as u64).checked_mul(h as u64).ok_or(DisplayError::InvalidParam)?;
    if pixels == 0 || pixels > DISPLAY_MAX_PIXELS as u64 {
        return Err(DisplayError::NoMem);
    }
    let bytes = pixels.checked_mul(4).ok_or(DisplayError::NoMem)?;
    let aligned = bytes
        .checked_add(PAGE_SIZE - 1)
        .ok_or(DisplayError::NoMem)?
        & !(PAGE_SIZE - 1);
    Ok((w, h, aligned))
}

fn free_physical(pages: &[u64]) {
    for &p in pages {
        if p != 0 {
            crate::hal::free_page(p as *mut u8);
        }
    }
}

pub(super) fn map_surface(
    pid: u32,
    root: u64,
    vt: u8,
    width: u32,
    height: u32,
    format: u32,
) -> Result<u64, DisplayError> {
    let _map_guard = MAP_LOCK.lock();
    let fb = crate::graphics::framebuffer_info().ok_or(DisplayError::NoDev)?;
    if !fb.is_valid() {
        return Err(DisplayError::NoDev);
    }
    if format != DISPLAY_FORMAT_XRGB8888 {
        return Err(DisplayError::InvalidParam);
    }
    if vt as usize >= crate::input::vt::VT_COUNT {
        return Err(DisplayError::InvalidParam);
    }
    if root == 0 || root == paging::kernel_pml4()
        || root != crate::arch::x64::vmm::active_root()
    {
        return Err(DisplayError::InvalidParam);
    }
    let (w, h, len) = resolve_size(fb.width as u32, fb.height as u32, width, height)?;

    // Idempotent map per process. Do not allocate while holding the state lock.
    let existing = {
        let st = DISPLAY_STATE.lock();
        match st.surfaces.iter().find(|s| s.owner_pid == pid) {
            Some(s) => {
                if s.width == w && s.height == h && s.format == format {
                    return Ok(s.va);
                }
                return Err(DisplayError::InvalidParam);
            }
            None => st.surfaces.len() >= MAX_SURFACES,
        }
    };
    if existing {
        return Err(DisplayError::NoMem);
    }

    // Reserve the VT before exposing a surface so two processes cannot race
    // for the same graphics VT.
    if !crate::input::manager::claim_vt_graphics(vt as usize, pid) {
        return Err(DisplayError::Busy);
    }

    let region = MmapRegion {
        base: 0,
        len,
        prot: 3,
        flags: MMAP_FLAG_ANON | MMAP_FLAG_DISPLAY,
        drive: 0,
        inode: 0,
        file_size: 0,
    };
    let va = match crate::scheduler::add_current_mmap_region(region) {
        Some(base) => base,
        None => {
            crate::input::manager::release_vt_graphics(vt as usize, pid);
            return Err(DisplayError::NoMem);
        }
    };

    let page_count = (len / PAGE_SIZE) as usize;
    let mut pages: Vec<u64> = Vec::new();
    if pages.try_reserve(page_count).is_err() {
        let _ = crate::scheduler::free_current_mmap_region(va, true);
        crate::input::manager::release_vt_graphics(vt as usize, pid);
        return Err(DisplayError::NoMem);
    }
    for _ in 0..page_count {
        let phys = crate::hal::alloc_page();
        if phys.is_null() {
            free_physical(&pages);
            let _ = crate::scheduler::free_current_mmap_region(va, true);
            crate::input::manager::release_vt_graphics(vt as usize, pid);
            return Err(DisplayError::NoMem);
        }
        let phys = phys as u64;
        unsafe { core::ptr::write_bytes(phys as *mut u8, 0, PAGE_SIZE as usize); }
        pages.push(phys);
    }

    let nx = if crate::arch::x64::features::nx_enabled() { 1u64 << 63 } else { 0 };
    let mut mapped = 0usize;
    for (i, &phys) in pages.iter().enumerate() {
        let virt = va + i as u64 * PAGE_SIZE;
        if paging::map_user_page_in_root(root, phys, virt, 0x6 | nx, true, false).is_err() {
            // Unmap/free already-mapped frames, release the rest, drop the VMA.
            if mapped > 0 {
                let _ = paging::unmap_mmap_range_in_root(root, va, va + mapped as u64 * PAGE_SIZE);
            }
            free_physical(&pages[i..]);
            let _ = crate::scheduler::free_current_mmap_region(va, true);
            crate::input::manager::release_vt_graphics(vt as usize, pid);
            return Err(DisplayError::NoMem);
        }
        mapped += 1;
    }

    let surface = Surface {
        owner_pid: pid,
        root,
        vt,
        width: w,
        height: h,
        format,
        va,
        len,
        pages,
    };
    let inserted = {
        let mut st = DISPLAY_STATE.lock();
        if st.surfaces.len() < MAX_SURFACES {
            st.surfaces.push(surface);
            true
        } else {
            false
        }
    };
    if !inserted {
        // Reclaim through the normal free path (pages are owned by the root).
        let _ = crate::scheduler::free_current_mmap_region(va, true);
        crate::input::manager::release_vt_graphics(vt as usize, pid);
        return Err(DisplayError::NoMem);
    }
    Ok(va)
}

pub(super) fn free_surface(pid: u32, root: u64) -> Result<(), DisplayError> {
    let _map_guard = MAP_LOCK.lock();
    let removed = {
        let mut st = DISPLAY_STATE.lock();
        let idx = st
            .surfaces
            .iter()
            .position(|s| s.owner_pid == pid && (root == 0 || s.root == root));
        idx.map(|i| st.surfaces.remove(i))
    };
    let Some(surface) = removed else {
        return Ok(());
    };
    let released = crate::input::manager::release_vt_graphics(surface.vt as usize, pid);
    // Unmap the VMA and return its owned frames to the buddy allocator.
    if crate::scheduler::free_current_mmap_region(surface.va, true).is_none() {
        // Defensive fallback if VMA metadata was already detached.
        let _ = paging::unmap_mmap_range_in_root(surface.root, surface.va, surface.va + surface.len);
    }
    if released && crate::input::active_vt() == surface.vt as usize {
        crate::console::restore_text_after_graphics(surface.vt as usize);
    }
    Ok(())
}
