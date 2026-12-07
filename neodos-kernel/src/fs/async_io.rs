//! Asynchronous VFS I/O via a bounded completion table (#82).
//!
//! `enqueue_read`/`enqueue_write` validate and copy the user payload, then
//! return a request id immediately. A Ring-0 worker (`async worker`) picks the
//! highest-priority request, performs the VFS read/write, stores the completion
//! (status, bytes, read data) and publishes `EVENT_ASYNC_IO_COMPLETE`.
//! Ring 3 polls `take_completion(id)` through `ObInfoClass::IoCompletion`.
//!
//! This is the IOCP core without a per-process port object: one bounded table
//! (16 requests) still allows several outstanding overlapped requests per
//! descriptor, which is what the VFS async path needs.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;

pub const KIND_READ: u8 = 0;
pub const KIND_WRITE: u8 = 1;
const MAX_REQUESTS: usize = 16;
const MAX_IO: usize = 64 * 1024;

struct Request {
    id: u64,
    drive: usize,
    inode: u32,
    offset: u64,
    kind: u8,
    priority: u8,
    data: Vec<u8>,
    queued: bool,
    completed: bool,
    status: i32,
    bytes: u32,
}

static REQUESTS: Mutex<Vec<Request>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsyncError {
    /// Unknown request id.
    NotFound,
    /// Request exists but the worker has not completed it yet.
    Pending,
}

fn vfs_status(e: crate::fs::vfs::VfsError) -> i32 {
    use crate::fs::vfs::VfsError;
    match e {
        VfsError::NotFound => -2,
        VfsError::PermissionDenied => -4,
        VfsError::NoSpace => -3,
        VfsError::InvalidPath | VfsError::NameTooLong => -1,
        _ => -13,
    }
}

#[derive(Clone)]
pub struct Completion {
    pub id: u64,
    pub status: i32,
    pub bytes: u32,
    pub data: Vec<u8>,
}

fn enqueue(req: Request) -> Result<u64, ()> {
    let mut requests = REQUESTS.lock();
    if requests.len() >= MAX_REQUESTS {
        return Err(());
    }
    let id = req.id;
    requests.push(req);
    Ok(id)
}

/// Queue an async read. Returns the request id.
pub fn enqueue_read(drive: usize, inode: u32, offset: u64, len: usize, priority: u8) -> Result<u64, ()> {
    if len == 0 || len > MAX_IO {
        return Err(());
    }
    enqueue(Request {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        drive,
        inode,
        offset,
        kind: KIND_READ,
        priority,
        data: alloc::vec![0u8; len],
        queued: true,
        completed: false,
        status: 0,
        bytes: 0,
    })
}

/// Queue an async write (the payload is copied now).
pub fn enqueue_write(drive: usize, inode: u32, offset: u64, data: &[u8], priority: u8) -> Result<u64, ()> {
    if data.is_empty() || data.len() > MAX_IO {
        return Err(());
    }
    enqueue(Request {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        drive,
        inode,
        offset,
        kind: KIND_WRITE,
        priority,
        data: data.to_vec(),
        queued: true,
        completed: false,
        status: 0,
        bytes: 0,
    })
}

pub fn pending_count() -> usize {
    REQUESTS.lock().iter().filter(|r| r.queued).count()
}

pub fn outstanding_count() -> usize {
    REQUESTS.lock().len()
}

/// Process up to `budget` queued requests, highest priority first.
pub fn process_pending(budget: usize) -> usize {
    let mut processed = 0usize;
    while processed < budget {
        let index = {
            let requests = REQUESTS.lock();
            let mut chosen: Option<(usize, u8)> = None;
            for (i, r) in requests.iter().enumerate() {
                if r.queued && chosen.map(|(_, p)| r.priority < p).unwrap_or(true) {
                    chosen = Some((i, r.priority));
                }
            }
            match chosen {
                Some((i, _)) => i,
                None => break,
            }
        };

        let (id, drive, inode, offset, kind, mut data) = {
            let mut requests = REQUESTS.lock();
            let r = &mut requests[index];
            r.queued = false;
            (r.id, r.drive, r.inode, r.offset, r.kind, core::mem::take(&mut r.data))
        };

        let (status, bytes) = if kind == KIND_READ {
            let result = crate::globals::with_vfs(|vfs| vfs.read(drive, inode, offset, &mut data));
            match result {
                Ok(n) => (0i32, n as u32),
                Err(e) => (vfs_status(e), 0),
            }
        } else {
            let result = crate::globals::with_vfs(|vfs| vfs.write(drive, inode, offset, &data));
            match result {
                Ok(n) => (0i32, n as u32),
                Err(e) => (vfs_status(e), 0),
            }
        };

        {
            let mut requests = REQUESTS.lock();
            if let Some(r) = requests.iter_mut().find(|r| r.id == id) {
                r.completed = true;
                r.status = status;
                r.bytes = bytes;
                if kind == KIND_READ {
                    data.truncate(bytes as usize);
                    r.data = data;
                } else {
                    r.data = Vec::new();
                }
                r.data.shrink_to_fit();
            }
        }
        let _ = crate::eventbus::push_event(
            crate::eventbus::EVENT_ASYNC_IO_COMPLETE,
            crate::eventbus::SOURCE_KERNEL,
            drive as u32,
            id,
            bytes as u64,
            crate::eventbus::EVENT_FLAG_NONE,
        );
        processed += 1;
    }
    processed
}

/// Take a completed request (removes it from the table). `Err(Again)` when the
/// request exists but has not completed yet.
pub fn take_completion(id: u64) -> Result<Completion, AsyncError> {
    let mut requests = REQUESTS.lock();
    let Some(index) = requests.iter().position(|r| r.id == id) else {
        return Err(AsyncError::NotFound);
    };
    if !requests[index].completed {
        return Err(AsyncError::Pending);
    }
    let r = requests.remove(index);
    Ok(Completion { id: r.id, status: r.status, bytes: r.bytes, data: r.data })
}

/// Put an untaken completion back (caller buffer was too small).
pub fn requeue_completion(done: Completion) {
    let mut requests = REQUESTS.lock();
    if requests.len() >= MAX_REQUESTS {
        return;
    }
    requests.push(Request {
        id: done.id,
        drive: 0,
        inode: 0,
        offset: 0,
        kind: KIND_READ,
        priority: 1,
        data: done.data,
        queued: false,
        completed: true,
        status: done.status,
        bytes: done.bytes,
    });
}

pub extern "C" fn async_entry_wrapper() {
    async_entry();
}

pub static ASYNC_PTR: unsafe extern "C" fn() = async_entry_wrapper;

/// Ring-0 completion worker.
pub fn async_entry() -> ! {
    kinfo!(crate::log::LogSubsys::Fs, "[AIO] async VFS worker running");
    loop {
        if process_pending(8) == 0 {
            crate::scheduler::yield_current_thread();
            for _ in 0..32 {
                core::hint::spin_loop();
            }
        }
    }
}

pub fn register_tests() {
    crate::test_case!("async_io_write_then_read_completes", {
        // Uses the boot C: volume (async requests run against the global VFS).
        let path = "C:\\\\Temp\\\\AIO.TXT";
        crate::globals::with_vfs(|vfs| {
            let _ = vfs.mkdir("C:\\\\Temp");
            let _ = vfs.create(path);
        });
        let (drive, node) = crate::globals::with_vfs(|vfs| vfs.resolve_path(path)).unwrap();
        let inode = node.inode;

        let id = enqueue_write(drive, inode, 0, b"async", 1).unwrap();
        crate::test_eq!(process_pending(1), 1);
        let done = take_completion(id).unwrap();
        crate::test_eq!(done.status, 0);
        crate::test_eq!(done.bytes, 5);

        let id = enqueue_read(drive, inode, 0, 5, 1).unwrap();
        crate::test_eq!(process_pending(1), 1);
        let done = take_completion(id).unwrap();
        crate::test_eq!(done.status, 0);
        crate::test_eq!(done.bytes, 5);
        crate::test_eq!(&done.data[..5], b"async");

        // Taking it twice is NotFound; an unknown id too.
        crate::test_eq!(take_completion(id).err(), Some(AsyncError::NotFound));
        crate::globals::with_vfs(|vfs| { let _ = vfs.remove_file(path); });
    });

    crate::test_case!("async_io_priority_and_pending", {
        let path = "C:\\\\Temp\\\\AIO2.TXT";
        crate::globals::with_vfs(|vfs| {
            let _ = vfs.mkdir("C:\\\\Temp");
            let _ = vfs.create(path);
        });
        let (drive, node) = crate::globals::with_vfs(|vfs| vfs.resolve_path(path)).unwrap();
        let inode = node.inode;

        let low = enqueue_write(drive, inode, 0, b"low", 2).unwrap();
        let high = enqueue_write(drive, inode, 0, b"high", 0).unwrap();
        crate::test_eq!(pending_count(), 2);
        crate::test_eq!(process_pending(1), 1);
        // High priority completed first; low is still queued.
        crate::test_true!(take_completion(high).is_ok());
        crate::test_eq!(take_completion(low).err(), Some(AsyncError::Pending));
        crate::test_eq!(pending_count(), 1);
        crate::test_eq!(process_pending(1), 1);
        crate::test_true!(take_completion(low).is_ok());
        crate::test_eq!(outstanding_count(), 0);

        crate::globals::with_vfs(|vfs| { let _ = vfs.remove_file(path); });
    });
}
