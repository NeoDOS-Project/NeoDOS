#![no_std]
#![no_main]

//! `neoget` — NeoDOS package manager CLI (APT-style, Ring 3 only).
//!
//! NT-style switches (`/INSTALL`, `/REMOVE`, `/VERIFY`, `/LIST`, ... `/?`).
//! All package state lives in the protected Registry subtree
//! `\Registry\Machine\Software\NeoDOS\Security\Packages`; artifacts are staged
//! and replaced via the existing VFS/Ob syscalls.

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicPtr, Ordering};

/// Recycling sbrk allocator (crypto allocates heavily during verification).
struct SbrkAlloc;
const CLASSES: usize = 12;
const CLASS_MIN: usize = 16;
const SLACK: usize = 24;
static FREE: [AtomicPtr<u8>; CLASSES] = [const { AtomicPtr::new(core::ptr::null_mut()) }; CLASSES];

fn class_of(size: usize) -> Option<usize> {
    let mut class = CLASS_MIN;
    let mut index = 0;
    while index < CLASSES {
        if size <= class {
            return Some(index);
        }
        class *= 2;
        index += 1;
    }
    None
}
fn class_size(index: usize) -> usize {
    CLASS_MIN << index
}
unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(1);
        if layout.align() > 16 {
            let total = size + layout.align() + 8;
            let base = libneodos::mem::sbrk(total as i64).ok().unwrap_or(0) as *mut u8;
            if base.is_null() {
                return core::ptr::null_mut();
            }
            let payload =
                ((base as usize + 8 + layout.align() - 1) & !(layout.align() - 1)) as *mut u8;
            (payload as *mut usize).sub(1).write(base as usize);
            return payload;
        }
        let Some(index) = class_of(size) else {
            let base = libneodos::mem::sbrk((size + 32) as i64).ok().unwrap_or(0) as *mut u8;
            if base.is_null() {
                return core::ptr::null_mut();
            }
            let payload = ((base as usize + 8 + 15) & !15) as *mut u8;
            (payload as *mut usize).sub(1).write(base as usize);
            return payload;
        };
        let head = FREE[index].load(Ordering::Relaxed);
        if !head.is_null() {
            let next = (head as *mut *mut u8).read() as *mut u8;
            FREE[index].store(next, Ordering::Relaxed);
            return head;
        }
        let total = class_size(index) + SLACK;
        let base = libneodos::mem::sbrk(total as i64).ok().unwrap_or(0) as *mut u8;
        if base.is_null() {
            return core::ptr::null_mut();
        }
        let payload = ((base as usize + 8 + 15) & !15) as *mut u8;
        (payload as *mut usize).sub(1).write(base as usize);
        payload
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let size = layout.size().max(1);
        if layout.align() > 16 {
            return;
        }
        let Some(index) = class_of(size) else {
            return;
        };
        let head = FREE[index].load(Ordering::Relaxed);
        (ptr as *mut *mut u8).write(head);
        FREE[index].store(ptr, Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;

mod cli;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    cli::entry()
}
