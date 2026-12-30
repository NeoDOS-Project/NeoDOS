use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicUsize, AtomicU64, Ordering};

pub const VT_COUNT: usize = 4;
pub const VT_QUEUE_SIZE: usize = 4096;
pub const VT_CONSOLE_COLS: usize = 160;
pub const VT_CONSOLE_ROWS: usize = 50;
pub const VT_DIAG_RING_SIZE: usize = 64;

pub use crate::console::ConsoleState;

/// Per-VT display mode: normal text console or a Ring-3 graphics client that
/// owns the VT framebuffer (#465).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VtMode {
    Text,
    Graphics { owner_pid: u32 },
}

impl VtMode {
    #[inline]
    pub const fn is_graphics(self) -> bool {
        matches!(self, VtMode::Graphics { .. })
    }
}

// ── Fase 1: Ring buffer diagnóstico sin serial por push ──
#[derive(Clone, Copy)]
pub struct VtDiagEntry {
    pub seq: u64,
    pub op: u8, // 0=push ok, 1=push full/drop, 2=pop ok, 3=pop empty
    pub byte: u8,
    pub head: usize,
    pub tail: usize,
    pub occ: usize,
    pub cpu: u32,
    pub tid: u32,
}
static VT_DIAG_SEQ: AtomicU64 = AtomicU64::new(0);
static VT_DIAG_HEAD: AtomicUsize = AtomicUsize::new(0);
/// Diagnostic ring protected by a short IRQ-safe mutex: `push` can run on
/// multiple CPUs (IRQ + NEM helper) and the dump runs from deferred work, so
/// unsynchronized `static mut` writes were a data race (#994).
static VT_DIAG_RING: spin::Mutex<[VtDiagEntry; VT_DIAG_RING_SIZE]> =
    spin::Mutex::new([VtDiagEntry {
        seq: 0, op: 0xFF, byte: 0, head: 0, tail: 0, occ: 0, cpu: 0, tid: 0,
    }; VT_DIAG_RING_SIZE]);
static VT_PUSH_CNT: AtomicU64 = AtomicU64::new(0);
static VT_POP_CNT: AtomicU64 = AtomicU64::new(0);
static VT_DROP_CNT: AtomicU64 = AtomicU64::new(0);
static VT_MAX_OCC: AtomicUsize = AtomicUsize::new(0);
/// Phase 9: first-N event trace budget (reset post-boot).
static VT_EVENT_LOG: AtomicU64 = AtomicU64::new(0);
/// Phase 9: enable the per-event serial trace (post-boot only; off during boot).
static VT_EVENT_TRACE: AtomicBool = AtomicBool::new(false);

pub fn vt_event_trace_enable(v: bool) {
    VT_EVENT_TRACE.store(v, Ordering::Relaxed);
}

fn vt_diag_record(op: u8, byte: u8, head: usize, tail: usize) {
    let occ = if tail >= head { tail - head } else { VT_QUEUE_SIZE - head + tail };
    let max = VT_MAX_OCC.load(Ordering::Relaxed);
    if occ > max { VT_MAX_OCC.store(occ, Ordering::Relaxed); }
    let seq = VT_DIAG_SEQ.fetch_add(1, Ordering::Relaxed);
    let cpu = if crate::hal::safe::GsBase::read() == 0 { 0 } else { unsafe { crate::arch::x64::cpu_local::this_cpu_id() } };
    let tid = crate::scheduler::current_tid();
    let e = VtDiagEntry { seq, op, byte, head, tail, occ, cpu, tid };
    crate::hal::without_interrupts(|| {
        let mut ring = VT_DIAG_RING.lock();
        let idx = VT_DIAG_HEAD.fetch_add(1, Ordering::Relaxed) % VT_DIAG_RING_SIZE;
        ring[idx] = e;
    });
    // Phase 9: first-N event trace directly to serial (bypasses the hotkey dump
    // so E2E push/pop is observable even if the monitor hotkey is unavailable).
    if (op == 0 || op == 2)
        && VT_EVENT_TRACE.load(Ordering::Relaxed)
        && VT_EVENT_LOG.load(Ordering::Relaxed) < 200
    {
        VT_EVENT_LOG.fetch_add(1, Ordering::Relaxed);
        crate::serial_println!("[VT_EV] op={} byte=0x{:02x} cpu={} tid={} h={} t={} occ={}",
            if op == 0 { "PUSH" } else { "POP" }, byte, cpu, tid, head, tail, occ);
    }
    match op {
        0 => { VT_PUSH_CNT.fetch_add(1, Ordering::Relaxed); },
        1 => { VT_DROP_CNT.fetch_add(1, Ordering::Relaxed); },
        2 => { VT_POP_CNT.fetch_add(1, Ordering::Relaxed); },
        _ => {}
    }
}

/// Snapshot one diagnostic entry without racing a concurrent producer.
fn vt_diag_entry(idx: usize) -> VtDiagEntry {
    crate::hal::without_interrupts(|| VT_DIAG_RING.lock()[idx])
}

pub fn vt_diag_dump() {
    crate::println!("[VT_DIAG] push={} pop={} drop={} max_occ={} capacity={} (usable={})",
        VT_PUSH_CNT.load(Ordering::Relaxed),
        VT_POP_CNT.load(Ordering::Relaxed),
        VT_DROP_CNT.load(Ordering::Relaxed),
        VT_MAX_OCC.load(Ordering::Relaxed),
        VT_QUEUE_SIZE, VT_QUEUE_SIZE-1);
    let head = VT_DIAG_HEAD.load(Ordering::Relaxed);
    let n = head.min(VT_DIAG_RING_SIZE);
    let start = if head < VT_DIAG_RING_SIZE { 0 } else { head % VT_DIAG_RING_SIZE };
    for i in 0..n {
        let idx = (start + i) % VT_DIAG_RING_SIZE;
        let e = vt_diag_entry(idx);
        if e.op == 0xFF { continue; }
        let op_s = match e.op { 0 => "PUSH", 1 => "DROP", 2 => "POP ", 3 => "EMPTY", _ => "?" };
        crate::println!("[VT_DIAG][{}] seq={} {} byte=0x{:02x} '{}' h={} t={} occ={} cpu={} tid={}",
            i, e.seq, op_s, e.byte, if e.byte>=0x20 && e.byte<0x7f {e.byte as char} else {'.'}, e.head, e.tail, e.occ, e.cpu, e.tid);
    }
    let (h, t) = crate::input::manager::vt_active_head_tail();
    let occ = crate::input::manager::vt_active_occupancy();
    crate::println!("[VT_DIAG] head={} tail={} occ={} (live)", h, t, occ);
    // Phase 6: serial mirror (framebuffer println is not captured in serial log).
    // Accounting + distinct push/pop CPUs prove multi-producer correlation.
    {
        let mut push_cpus = [0xFFFFFFFFu32; 16];
        let mut npush = 0usize;
        let mut pop_cpus = [0xFFFFFFFFu32; 16];
        let mut npop = 0usize;
        for i in 0..n {
            let idx = (start + i) % VT_DIAG_RING_SIZE;
            let e = vt_diag_entry(idx);
            if e.op == 0xFF { continue; }
            if e.op == 0 {
                let mut found = false;
                for j in 0..npush { if push_cpus[j] == e.cpu { found = true; break; } }
                if !found && npush < 16 { push_cpus[npush] = e.cpu; npush += 1; }
            } else if e.op == 2 {
                let mut found = false;
                for j in 0..npop { if pop_cpus[j] == e.cpu { found = true; break; } }
                if !found && npop < 16 { pop_cpus[npop] = e.cpu; npop += 1; }
            }
        }
        crate::serial_println!("[VT_DIAG] push={} pop={} drop={} max_occ={} push_cpus={} pop_cpus={} h={} t={} occ={}",
            VT_PUSH_CNT.load(Ordering::Relaxed), VT_POP_CNT.load(Ordering::Relaxed),
            VT_DROP_CNT.load(Ordering::Relaxed), VT_MAX_OCC.load(Ordering::Relaxed),
            npush, npop, h, t, occ);
        for j in 0..npush { crate::serial_println!("[VT_DIAG] push_cpu={}", push_cpus[j]); }
        for j in 0..npop { crate::serial_println!("[VT_DIAG] pop_cpu={}", pop_cpus[j]); }
    }
}

/// Phase 9: lightweight counters for the periodic auto-dump.
pub fn vt_counts() -> (u64, u64, u64) {
    (VT_PUSH_CNT.load(Ordering::Relaxed),
     VT_POP_CNT.load(Ordering::Relaxed),
     VT_DROP_CNT.load(Ordering::Relaxed))
}

pub fn vt_diag_reset() {
    VT_PUSH_CNT.store(0, Ordering::Relaxed);
    VT_POP_CNT.store(0, Ordering::Relaxed);
    VT_DROP_CNT.store(0, Ordering::Relaxed);
    VT_MAX_OCC.store(0, Ordering::Relaxed);
    VT_DIAG_SEQ.store(0, Ordering::Relaxed);
    VT_DIAG_HEAD.store(0, Ordering::Relaxed);
    VT_EVENT_LOG.store(0, Ordering::Relaxed);
    crate::hal::without_interrupts(|| {
        let mut ring = VT_DIAG_RING.lock();
        for e in ring.iter_mut() { *e = VtDiagEntry {
            seq: 0, op: 0xFF, byte: 0, head: 0, tail: 0, occ: 0, cpu: 0, tid: 0,
        }; }
    });
}

/// MPSC ring buffer of input bytes per VT, serialized by an IRQ-safe spinlock.
///
/// Historically this was a lock-free SPSC ring, but `hst_push_input_byte()`
/// (a NEM driver helper) can push concurrently with the keyboard IRQ path, so
/// multiple producers can target the same VT (#994). Every push/pop disables
/// interrupts before taking the queue lock (INV-3) so an IRQ can never spin on
/// a lock held by the interrupted thread on the same CPU.
pub struct VtInputQueue {
    lock: spin::Mutex<()>,
    buffer: UnsafeCell<[u8; VT_QUEUE_SIZE]>,
    pub(crate) head: AtomicUsize,
    pub(crate) tail: AtomicUsize,
}

// The buffer is only accessed while `lock` is held; `head`/`tail` are atomics
// used lock-free for occupancy queries.
unsafe impl Sync for VtInputQueue {}

impl VtInputQueue {
    pub const fn new() -> Self {
        VtInputQueue {
            lock: spin::Mutex::new(()),
            buffer: UnsafeCell::new([0; VT_QUEUE_SIZE]),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    pub fn push(&self, byte: u8) -> Result<(), ()> {
        crate::hal::without_interrupts(|| {
            let (ok, head, tail) = {
                let _guard = self.lock.lock();
                let head = self.head.load(Ordering::Relaxed);
                let tail = self.tail.load(Ordering::Relaxed);
                let next = (tail + 1) % VT_QUEUE_SIZE;
                if next == head {
                    (false, head, tail)
                } else {
                    unsafe {
                        (*self.buffer.get())[tail] = byte;
                    }
                    self.tail.store(next, Ordering::Release);
                    (true, head, next)
                }
            };
            if ok {
                vt_diag_record(0, byte, head, tail);
                Ok(())
            } else {
                vt_diag_record(1, byte, head, tail);
                Err(())
            }
        })
    }

    pub fn pop(&self) -> Option<u8> {
        crate::hal::without_interrupts(|| {
            let (byte, head, tail) = {
                let _guard = self.lock.lock();
                let tail = self.tail.load(Ordering::Relaxed);
                let head = self.head.load(Ordering::Relaxed);
                if head == tail {
                    (None, head, tail)
                } else {
                    let byte = unsafe { (*self.buffer.get())[head] };
                    let next = (head + 1) % VT_QUEUE_SIZE;
                    self.head.store(next, Ordering::Release);
                    (Some(byte), next, tail)
                }
            };
            match byte {
                Some(b) => {
                    vt_diag_record(2, b, head, tail);
                    Some(b)
                }
                None => {
                    vt_diag_record(3, 0, head, tail);
                    None
                }
            }
        })
    }

    pub fn has_data(&self) -> bool {
        self.head.load(Ordering::Relaxed) != self.tail.load(Ordering::Acquire)
    }
}

/// Per-cell console attributes stored in the VT shadow (#1027).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct VtCellAttr {
    pub fg: u32,
    pub bg: u32,
    pub bold: bool,
}

impl VtCellAttr {
    pub const DEFAULT: Self = Self { fg: 0xAAAAAA, bg: 0x000000, bold: false };
}

pub struct VtShadowBuffer {
    pub chars: [[u8; VT_CONSOLE_COLS]; VT_CONSOLE_ROWS],
    pub attrs: [[VtCellAttr; VT_CONSOLE_COLS]; VT_CONSOLE_ROWS],
}

impl VtShadowBuffer {
    pub const fn new() -> Self {
        VtShadowBuffer {
            chars: [[0u8; VT_CONSOLE_COLS]; VT_CONSOLE_ROWS],
            attrs: [[VtCellAttr::DEFAULT; VT_CONSOLE_COLS]; VT_CONSOLE_ROWS],
        }
    }

    pub fn clear(&mut self) {
        for row in 0..VT_CONSOLE_ROWS {
            self.chars[row].fill(0);
            self.attrs[row].fill(VtCellAttr::DEFAULT);
        }
    }

    pub fn clear_line_from(&mut self, row: usize, start_col: usize, end_col: usize) {
        if row >= VT_CONSOLE_ROWS {
            return;
        }
        let end = end_col.min(VT_CONSOLE_COLS);
        let start = start_col.min(end);
        for col in start..end {
            self.chars[row][col] = 0;
            self.attrs[row][col] = VtCellAttr::DEFAULT;
        }
    }

    pub fn scroll_up(&mut self) {
        for row in 1..VT_CONSOLE_ROWS {
            self.chars[row - 1] = self.chars[row];
            self.attrs[row - 1] = self.attrs[row];
        }
        self.chars[VT_CONSOLE_ROWS - 1].fill(0);
        self.attrs[VT_CONSOLE_ROWS - 1].fill(VtCellAttr::DEFAULT);
    }
}

// ── Tests ──────────────────────────────────────────────────────────

static VT_TEST_MP_QUEUE: VtInputQueue = VtInputQueue::new();
const VT_TEST_MP_REMOTE_BASE: u8 = 0x80;
const VT_TEST_MP_LOCAL_BASE: u8 = 0x00;
const VT_TEST_MP_PER_PRODUCER: usize = 64;

unsafe extern "C" fn vt_test_remote_producer(_: u64) {
    for i in 0..VT_TEST_MP_PER_PRODUCER {
        while VT_TEST_MP_QUEUE.push(VT_TEST_MP_REMOTE_BASE.wrapping_add(i as u8)).is_err() {
            core::hint::spin_loop();
        }
    }
}

pub fn register_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    test_case!("vt_queue_create", {
        let q = VtInputQueue::new();
        test_eq!(q.pop(), None);
    });

    test_case!("vt_queue_push_pop", {
        let q = VtInputQueue::new();
        test_eq!(q.push(0x41), Ok(()));
        test_eq!(q.pop(), Some(0x41));
        test_eq!(q.pop(), None);
    });

    test_case!("vt_queue_capacity", {
        let q = VtInputQueue::new();
        let mut count = 0;
        while q.push(count as u8).is_ok() {
            count += 1;
        }
        test_true!(count > 0);
        test_eq!(count, VT_QUEUE_SIZE - 1);
    });

    test_case!("vt_queue_wrap_around", {
        let q = VtInputQueue::new();
        for i in 0..(VT_QUEUE_SIZE - 1) { let _ = q.push(i as u8); }
        for i in 0..50 { test_eq!(q.pop(), Some(i as u8)); }
        for i in (VT_QUEUE_SIZE - 1)..(VT_QUEUE_SIZE - 1 + 50) { let _ = q.push(i as u8); }
        for i in 50..(VT_QUEUE_SIZE - 1) { test_eq!(q.pop(), Some(i as u8)); }
        for i in (VT_QUEUE_SIZE - 1)..(VT_QUEUE_SIZE - 1 + 50) { test_eq!(q.pop(), Some(i as u8)); }
        test_eq!(q.pop(), None);
    });

    // #994: second producer (remote CPU, like hst_push_input_byte racing IRQ1)
    // must not lose or corrupt bytes; diagnostic ring writes are serialized too.
    test_case!("vt_queue_multi_producer_no_lost_bytes", {
        while VT_TEST_MP_QUEUE.pop().is_some() {}
        let mask = crate::arch::x64::cpu_local::online_mask();
        let remotes = mask & !1u64;
        let mut expected = 0usize;
        let mut remote_token = None;
        let mut expected_remote = 0usize;
        if remotes != 0 {
            let remote = 1u64 << remotes.trailing_zeros();
            if let Ok(token) =
                crate::arch::x64::ipi::call_function_async_start(vt_test_remote_producer, 0, remote)
            {
                expected_remote = token.expected_acks() as usize;
                if expected_remote > 0 {
                    remote_token = Some(token);
                }
            }
        }
        if remote_token.is_some() {
            expected += VT_TEST_MP_PER_PRODUCER;
        }
        // Push from this CPU while the remote CPU is concurrently pushing.
        for i in 0..VT_TEST_MP_PER_PRODUCER {
            VT_TEST_MP_QUEUE
                .push(VT_TEST_MP_LOCAL_BASE.wrapping_add(i as u8))
                .map_err(|_| "local push failed")?;
            expected += 1;
        }
        if let Some(token) = remote_token {
            crate::arch::x64::ipi::call_function_async_wait(token)
                .map_err(|_| "remote producer did not ack")?;
        }
        let mut seen = [false; 256];
        let mut popped = 0usize;
        while let Some(b) = VT_TEST_MP_QUEUE.pop() {
            let idx = b as usize;
            test_true!(!seen[idx]);
            seen[idx] = true;
            popped += 1;
        }
        test_eq!(popped, expected);
        let mut remote_seen = 0usize;
        for i in 0..VT_TEST_MP_PER_PRODUCER {
            if seen[VT_TEST_MP_REMOTE_BASE.wrapping_add(i as u8) as usize] {
                remote_seen += 1;
            }
        }
        test_eq!(remote_seen, if expected_remote > 0 { VT_TEST_MP_PER_PRODUCER } else { 0 });
        // The concurrent diagnostic records must all be well-formed.
        let ring_valid = crate::hal::without_interrupts(|| {
            let ring = VT_DIAG_RING.lock();
            ring.iter().all(|e| matches!(e.op, 0 | 1 | 2 | 3 | 0xFF))
        });
        test_true!(ring_valid);
    });

    test_case!("vt_push_to_all_queues", {
        use crate::input::manager::{push_byte, pop_byte_from_vt};
        for _vt in 0..VT_COUNT {
            let _ = push_byte(b'X');
            let active = crate::input::active_vt();
            test_eq!(pop_byte_from_vt(active), Some(b'X'));
        }
    });

    test_case!("vt_count_at_least_2", {
        test_true!(VT_COUNT >= 2);
    });

    test_case!("vt_scroll_and_clear_shadow", {
        use crate::input::manager::{
            input_manager_mut, scroll_active_shadow, clear_active_shadow,
        };
        let vt = crate::input::active_vt();
        if let Some(im) = input_manager_mut() {
            im.vt_shadow[vt].chars[0][0] = b'A';
            im.vt_shadow[vt].attrs[0][0] = VtCellAttr { fg: 0x112233, bg: 0x445566, bold: true };
            im.vt_shadow[vt].chars[1][0] = b'B';
            im.vt_shadow[vt].attrs[1][0] = VtCellAttr { fg: 0xAABBCC, bg: 0x010203, bold: false };
            im.vt_shadow[vt].chars[VT_CONSOLE_ROWS - 1][0] = b'Z';
            im.vt_shadow[vt].attrs[VT_CONSOLE_ROWS - 1][0] = VtCellAttr { fg: 0xFFFFFF, bg: 0, bold: true };
        }
        scroll_active_shadow();
        if let Some(im) = input_manager_mut() {
            test_eq!(im.vt_shadow[vt].chars[0][0], b'B');
            test_eq!(im.vt_shadow[vt].attrs[0][0], VtCellAttr { fg: 0xAABBCC, bg: 0x010203, bold: false });
            test_eq!(im.vt_shadow[vt].chars[VT_CONSOLE_ROWS - 2][0], b'Z');
            test_eq!(im.vt_shadow[vt].attrs[VT_CONSOLE_ROWS - 2][0], VtCellAttr { fg: 0xFFFFFF, bg: 0, bold: true });
            test_eq!(im.vt_shadow[vt].chars[VT_CONSOLE_ROWS - 1][0], 0);
            test_eq!(im.vt_shadow[vt].attrs[VT_CONSOLE_ROWS - 1][0], VtCellAttr::DEFAULT);
        }
        clear_active_shadow();
        if let Some(im) = input_manager_mut() {
            test_eq!(im.vt_shadow[vt].chars[0][0], 0);
            test_eq!(im.vt_shadow[vt].attrs[0][0], VtCellAttr::DEFAULT);
            test_eq!(im.vt_shadow[vt].chars[VT_CONSOLE_ROWS - 2][0], 0);
            test_eq!(im.vt_shadow[vt].attrs[VT_CONSOLE_ROWS - 2][0], VtCellAttr::DEFAULT);
        }
    });

    test_case!("vt_foreground_pid_set_clear", {
        use crate::input::manager::{foreground_pid, set_foreground_pid, clear_foreground_pid};
        let saved = foreground_pid();
        set_foreground_pid(4242);
        test_eq!(foreground_pid(), 4242);
        // Clearing a different pid must not touch the current marker.
        clear_foreground_pid(1111);
        test_eq!(foreground_pid(), 4242);
        clear_foreground_pid(4242);
        test_eq!(foreground_pid(), 0);
        set_foreground_pid(saved);
    });
}
