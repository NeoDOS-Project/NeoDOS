use core::fmt;

/// Maximum poll iterations for one UART status bit, shared by normal and
/// panic/emergency writers so a missing or wedged COM port cannot hang.
const UART_POLL_LIMIT: u32 = 1_000_000;

/// Global diagnostic spin budget across every UART wait. Once exhausted, all
/// subsequent status polls fail immediately (the unresponsive UART is disabled)
/// so a crash dump cannot burn an unbounded amount of time on a dead port.
const UART_GLOBAL_SPIN_BUDGET: u32 = 50_000_000;
static UART_SPIN_BUDGET: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(UART_GLOBAL_SPIN_BUDGET);

fn wait_uart_status_with_budget(
    mut status: impl FnMut() -> u8,
    mask: u8,
    limit: u32,
    budget: &core::sync::atomic::AtomicU32,
) -> bool {
    use core::sync::atomic::Ordering;
    let mut spins = 0u32;
    loop {
        // Never touch the UART once the global diagnostic budget is exhausted.
        let remaining = budget.load(Ordering::Relaxed);
        if remaining == 0 {
            return false;
        }
        if (status() & mask) != 0 {
            return true;
        }
        spins = spins.wrapping_add(1);
        if spins >= limit {
            return false;
        }
        // Atomic decrement so concurrent CPUs cannot lose decrements or
        // resurrect an exhausted global budget.
        if budget
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                if v == 0 { None } else { Some(v - 1) }
            })
            .is_err()
        {
            return false;
        }
        core::hint::spin_loop();
    }
}

fn wait_uart_status(
    mut status: impl FnMut() -> u8,
    mask: u8,
    limit: u32,
) -> bool {
    // Normal output is bounded per status wait only. The shared emergency
    // budget below applies to raw panic diagnostics so an absent COM port
    // cannot consume unbounded time in a crash dump, without ever truncating
    // normal boot/console output.
    let mut spins = 0u32;
    loop {
        if (status() & mask) != 0 {
            return true;
        }
        spins = spins.wrapping_add(1);
        if spins >= limit {
            return false;
        }
        core::hint::spin_loop();
    }
}

pub struct SerialPort {
    port: u16,
}

impl SerialPort {
    pub const fn new(port: u16) -> Self {
        SerialPort { port }
    }

    pub unsafe fn init(&self) {
        self.write_reg(1, 0x00);    // Disable interrupts
        self.write_reg(3, 0x80);    // Enable DLAB (set baud rate divisor)
        self.write_reg(0, 0x03);    // Set divisor to 3 (38400 baud)
        self.write_reg(1, 0x00);    // (hi byte)
        self.write_reg(3, 0x03);    // 8 bits, no parity, one stop bit
        self.write_reg(2, 0x06);    // Disable FIFO, clear TX+RX (no buffering)
        self.write_reg(4, 0x0B);    // IRQs enabled, RTS/DSR set
    }

    unsafe fn write_reg(&self, reg: u16, value: u8) {
        crate::hal::outb(self.port + reg, value);
    }

    unsafe fn read_reg(&self, reg: u16) -> u8 {
        crate::hal::inb(self.port + reg)
    }

    fn line_status(&self) -> u8 {
        unsafe { self.read_reg(5) }
    }

    pub fn send(&self, data: u8) {
        // Bounded poll: an absent/stuck UART must never hang the panic path
        // (or normal boot) indefinitely. THRE (bit 5) clears briefly while a
        // byte is shifting; 1M spin_loop iterations is far above a 38400-baud
        // byte time yet still bounded if the port never responds.
        if !wait_uart_status(|| self.line_status(), 0x20, UART_POLL_LIMIT) {
            return;
        }
        crate::hal::outb(self.port, data);
    }

    pub fn flush(&self) {
        // Wait until transmitter is completely empty, bounded.
        let _ = wait_uart_status(|| self.line_status(), 0x40, UART_POLL_LIMIT);
    }

    fn send_budgeted(&self, data: u8) {
        if !wait_uart_status_with_budget(
            || self.line_status(), 0x20, UART_POLL_LIMIT, &UART_SPIN_BUDGET,
        ) {
            return;
        }
        crate::hal::outb(self.port, data);
    }

    
}

impl fmt::Write for SerialPort {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            self.send(byte);
        }
        // Ensure all bytes are transmitted before releasing the lock
        self.flush();
        Ok(())
    }
}

use spin::Mutex;
use lazy_static::lazy_static;
use core::sync::atomic::{AtomicBool, Ordering};

/// Once set by the panic handler, normal serial output is suppressed so other
/// CPUs cannot block on `SERIAL1` or tear the panic dump. Only the lock-free
/// raw writer is allowed through.
static SERIAL_EMERGENCY: AtomicBool = AtomicBool::new(false);

pub fn enter_emergency_mode() {
    SERIAL_EMERGENCY.store(true, Ordering::SeqCst);
}

pub fn emergency_mode() -> bool {
    SERIAL_EMERGENCY.load(Ordering::SeqCst)
}

lazy_static! {
    pub static ref SERIAL1: Mutex<SerialPort> = Mutex::new(SerialPort::new(0x3F8));
}

pub fn init() {
    // Initialize COM1 directly without touching the lazy SERIAL1 static: this
    // runs during early boot and from reject_boot_abi() before any subsystem
    // or allocator is ready.
    let port = SerialPort::new(0x3F8);
    unsafe {
        port.init();
    }
}

/// Lock-free `fmt::Write` adapter that writes straight to COM1. Used by
/// crash/panic diagnostics and emergency paths; never touches `SERIAL1`.
pub struct RawSerialWriter;

impl fmt::Write for RawSerialWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let port = SerialPort::new(0x3F8);
        for byte in s.bytes() {
            port.send_budgeted(byte);
        }
        Ok(())
    }
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    use core::fmt::Write;
    if emergency_mode() {
        return;
    }
    // #376: `SERIAL1` is a non-IRQ-safe spin lock. Without disabling interrupts
    // a printing thread can be preempted mid-`write_fmt` while holding it; the
    // lock then stays held and *all* serial output on every CPU blocks (which
    // also hides the stall watchdog). Disable interrupts across the write.
    crate::hal::without_interrupts(|| {
        let _ = SERIAL1.lock().write_fmt(args);
    });
}

/// Lock-free raw serial writer for fault/panic paths.
///
/// `SERIAL1` is a non-reentrant `spin::Mutex`: if a CPU faults while it still
/// holds the port (for example inside the exception logger itself), the fault
/// handler would spin forever on the same lock and hide the original fault.
/// This writer never touches `SERIAL1`; it writes straight to the UART, so a
/// fault can always be reported.
struct RawSerial;

impl fmt::Write for RawSerial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let port = SerialPort::new(0x3F8);
        for byte in s.bytes() {
            port.send_budgeted(byte);
        }
        Ok(())
    }
}

#[doc(hidden)]
pub fn _raw_print(args: fmt::Arguments) {
    use core::fmt::Write;
    use core::sync::atomic::{AtomicBool, Ordering};
    // Best-effort serialization: keeps concurrent fault reports from tearing
    // each other, but never blocks forever if a CPU dies holding the flag.
    static RAW_BUSY: AtomicBool = AtomicBool::new(false);
    let mut spins = 0u32;
    let mut acquired = false;
    while spins <= 2_000_000 {
        if RAW_BUSY
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            acquired = true;
            break;
        }
        spins += 1;
        if UART_SPIN_BUDGET.load(Ordering::Relaxed) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    let _ = RawSerial.write_fmt(args);
    if acquired {
        RAW_BUSY.store(false, Ordering::Release);
    }
}

#[macro_export]
macro_rules! serial_print {
    ($($arg:tt)*) => ($crate::arch::x64::serial::_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! serial_println {
    () => ($crate::serial_print!("\n"));
    ($($arg:tt)*) => ($crate::serial_print!("{}\n", format_args!($($arg)*)));
}

/// Regression tests for bounded UART polling.
pub fn register_tests() {
    use crate::test_case;
    use crate::test_true;
    test_case!("uart_poll_is_bounded_without_hardware", {
        let mut calls = 0u32;
        let ok = wait_uart_status(
            || {
                calls += 1;
                0
            },
            0x20,
            16,
        );
        test_true!(!ok);
        test_true!(calls == 16);
        let mut calls2 = 0u32;
        let ok2 = wait_uart_status(
            || {
                calls2 += 1;
                0x20
            },
            0x20,
            16,
        );
        test_true!(ok2);
        test_true!(calls2 == 1);

        // Global budget exhaustion: a permanently unavailable UART stops being
        // polled once the shared budget is gone, with no phantom success.
        let budget = core::sync::atomic::AtomicU32::new(5);
        let mut polls = 0u32;
        let ok3 = wait_uart_status_with_budget(
            || { polls += 1; 0 },
            0x20,
            100,
            &budget,
        );
        test_true!(!ok3);
        test_true!(polls == 5); // exactly the global budget, no extra poll
        test_true!(budget.load(core::sync::atomic::Ordering::Relaxed) == 0);
        let ok4 = wait_uart_status_with_budget(
            || { polls += 1; 0 },
            0x80,
            100,
            &budget,
        );
        test_true!(!ok4);
        test_true!(polls == 5); // no further status reads after exhaustion
    });
}

/// Lock-free serial print. Safe to call from exception/panic handlers even if
/// `SERIAL1` is already held by this or another CPU.
#[macro_export]
macro_rules! raw_serial_print {
    ($($arg:tt)*) => ($crate::arch::x64::serial::_raw_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! raw_serial_println {
    () => ($crate::raw_serial_print!("\n"));
    ($($arg:tt)*) => ($crate::raw_serial_print!("{}\n", format_args!($($arg)*)));
}
