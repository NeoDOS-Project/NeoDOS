const PS2_TIMEOUT: u32 = 100_000;

use crate::log::LogSubsys;

fn ps2_wait_input() -> bool {
    for _ in 0..PS2_TIMEOUT {
        let s: u8 = crate::hal::inb(0x64);
        if (s & 0x02) == 0 { return true; }
    }
    false
}

fn ps2_wait_output() -> bool {
    for _ in 0..PS2_TIMEOUT {
        let s: u8 = crate::hal::inb(0x64);
        if (s & 0x01) != 0 { return true; }
    }
    false
}

fn ps2_flush_output() {
    for _ in 0..PS2_TIMEOUT {
        let s: u8 = crate::hal::inb(0x64);
        if (s & 0x01) == 0 { break; }
        let _: u8 = crate::hal::inb(0x60);
    }
}

/// Write a command byte to the PS/2 controller (port 0x64).
fn ps2_write_cmd(cmd: u8) -> bool {
    if !ps2_wait_input() { return false; }
    crate::hal::outb(0x64, cmd);
    true
}

/// Write a data byte to the PS/2 data port (0x60).
fn ps2_write_data(data: u8) -> bool {
    if !ps2_wait_input() { return false; }
    crate::hal::outb(0x60, data);
    true
}

/// Write a data byte to the second PS/2 port (mouse) by first sending
/// 0xD4 to port 0x64, then the data byte to port 0x60.
fn ps2_write_mouse(data: u8) -> bool {
    if !ps2_write_cmd(0xD4) { return false; }
    ps2_write_data(data)
}

/// Read a byte from the PS/2 data port (0x60), waiting for output buffer full.
fn ps2_read_data() -> Option<u8> {
    if ps2_wait_output() {
        Some(crate::hal::inb(0x60))
    } else {
        None
    }
}

/// Compute the controller configuration byte used during init:
/// - bits 0/1: enable port 1 and port 2 IRQs
/// - bits 4/5: clear clock-disable for keyboard and mouse
/// - bit 6: enable translation
/// - bit 7: reserved, must be 0
fn ps2_config_byte(config: u8) -> u8 {
    ((config | 0x03) & !(0x10 | 0x20 | 0x80)) | 0x40
}

fn ps2_read_ack() -> bool {
    ps2_read_data() == Some(0xFA)
}

/// Wait for an ACK, skipping unrelated bytes left over from the other PS/2
/// port (for example keyboard command ACKs still draining).
fn ps2_wait_ack_skip_other() -> bool {
    for _ in 0..16 {
        match ps2_read_data() {
            Some(0xFA) => return true,
            Some(_) => continue,
            None => return false,
        }
    }
    false
}

pub fn init_ps2() {
    if !ps2_wait_input() { return; }
    crate::hal::outb(0x64, 0xADu8);           // Disable keyboard port
    if !ps2_wait_input() { return; }
    crate::hal::outb(0x64, 0xA7u8);           // Disable mouse port
    ps2_flush_output();

    // IRQ12 masked on PIC slave (will be unmasked if IOAPIC not available)
    let slave_mask = crate::hal::inb(0xA1) | 0x10;
    crate::hal::outb(0xA1, slave_mask);

    // Read and update config byte
    if !ps2_wait_input() { return; }
    crate::hal::outb(0x64, 0x20u8);
    if !ps2_wait_output() { return; }
    let config: u8 = crate::hal::inb(0x60);
    let new_config = ps2_config_byte(config);
    if !ps2_wait_input() { return; }
    crate::hal::outb(0x64, 0x60u8);
    if !ps2_wait_input() { return; }
    crate::hal::outb(0x60, new_config);

    // Re-read and verify the controller accepted the configuration byte.
    if !ps2_wait_input() { return; }
    crate::hal::outb(0x64, 0x20u8);
    if !ps2_wait_output() { return; }
    let readback: u8 = crate::hal::inb(0x60);
    if readback != new_config {
        kwarn!(LogSubsys::Ps2, "PS/2 config mismatch: wrote 0x{:02x}, read 0x{:02x}", new_config, readback);
        return;
    }

    // Enable mouse port
    if !ps2_wait_input() { return; }
    crate::hal::outb(0x64, 0xA8u8);

    // Enable keyboard port
    if !ps2_wait_input() { return; }
    crate::hal::outb(0x64, 0xAEu8);

    // Enable keyboard scanning
    if !ps2_wait_input() { return; }
    crate::hal::outb(0x60, 0xF4u8);
    if !ps2_read_ack() {
        kwarn!(LogSubsys::Ps2, "Keyboard enable-scanning ACK failed");
    }

    // Initialize mouse
    init_mouse();
}

/// Initialize the PS/2 mouse (port 2):
///   - Reset
///   - Set defaults
///   - Enable data reporting
fn init_mouse() {
    // Discard any leftover keyboard ACKs before talking to the mouse. Early
    // boot LED commands (sent before controller init) can still be draining,
    // and a stray 0xFA would otherwise be mistaken for the mouse's response.
    ps2_flush_output();

    // Reset mouse: ACK (0xFA), self-test pass (0xAA), device ID (0x00/0x03).
    // Tolerate interleaved stray 0xFA bytes from the keyboard port.
    if !ps2_write_mouse(0xFF) {
        kwarn!(LogSubsys::Ps2, "Mouse reset write failed");
        return;
    }
    let mut saw_ack = false;
    let mut saw_selftest = false;
    let mut id_ok = false;
    for _ in 0..16 {
        let Some(byte) = ps2_read_data() else { break; };
        match byte {
            0xFA => saw_ack = true,
            0xAA => saw_selftest = true,
            0x00 | 0x03 if saw_selftest => {
                id_ok = true;
                break;
            }
            _ => {}
        }
    }
    if !saw_ack {
        kwarn!(LogSubsys::Ps2, "Mouse reset ACK failed");
        return;
    }
    if !saw_selftest {
        kwarn!(LogSubsys::Ps2, "Mouse self-test failed");
        return;
    }
    if !id_ok {
        kwarn!(LogSubsys::Ps2, "Mouse device ID not supported");
        return;
    }

    // Set default parameters
    ps2_flush_output();
    if !ps2_write_mouse(0xF6) {
        kwarn!(LogSubsys::Ps2, "Mouse set-defaults write failed");
        return;
    }
    if !ps2_wait_ack_skip_other() {
        kwarn!(LogSubsys::Ps2, "Mouse set-defaults ACK failed");
        return;
    }

    // Enable data reporting (stream mode)
    ps2_flush_output();
    if !ps2_write_mouse(0xF4) {
        kwarn!(LogSubsys::Ps2, "Mouse enable-reporting write failed");
        return;
    }
    if !ps2_wait_ack_skip_other() {
        kwarn!(LogSubsys::Ps2, "Mouse enable-reporting ACK failed");
        return;
    }

    kinfo!(LogSubsys::Ps2, "Mouse initialized on port 2");
}

pub fn set_leds(leds: u8) -> bool {
    if !ps2_wait_input() { return false; }
    crate::hal::outb(0x60, 0xEDu8);
    if !ps2_wait_input() { return false; }
    crate::hal::outb(0x60, leds & 0x07);
    true
}

pub fn wait_for_key() {
    loop {
        let status: u8 = crate::hal::inb(0x64);
        if (status & 0x01) != 0 {
            let _: u8 = crate::hal::inb(0x60);
            break;
        }
    }
}

pub fn read_scancode() -> Option<u8> {
    let status: u8 = crate::hal::inb(0x64);
    if (status & 0x01) != 0 {
        Some(crate::hal::inb(0x60))
    } else {
        None
    }
}

pub fn register_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("ps2_config_byte_enables_mouse_clock_and_translation", {
        let cfg = ps2_config_byte(0x00);
        test_eq!(cfg & 0x03, 0x03);
        // Keyboard (bit4) and mouse (bit5) clocks enabled; translation (bit6) on.
        test_eq!(cfg & 0x10, 0);
        test_eq!(cfg & 0x20, 0);
        test_eq!(cfg & 0x40, 0x40);
        test_eq!(cfg & 0x80, 0);

        // Starts from a byte with mouse clock disabled, no translation, and
        // preserves the system flag (bit2).
        let fixed = ps2_config_byte(0x24);
        test_eq!(fixed, 0x47);
        test_true!(fixed & 0x20 == 0);
        test_true!(fixed & 0x40 != 0);

        // Reserved bit7 is always cleared.
        test_eq!(ps2_config_byte(0xC3) & 0x80, 0);
    });
}
