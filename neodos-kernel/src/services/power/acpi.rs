use core::sync::atomic::{AtomicBool, Ordering};
use core::ptr::read_volatile;
use crate::hal::acpi::{self, AcpiSdtHeader, Rsdp};

const FACP_SIGNATURE: [u8; 4] = *b"FACP";
const DSDT_SIGNATURE: [u8; 4] = *b"DSDT";

const PM1_SLP_EN: u16 = 1 << 13;

// FADT field offsets (ACPI spec, packed table).
const FADT_PM1A_CNT_BLK: usize = 0x40;
const FADT_PM1B_CNT_BLK: usize = 0x44;
const FADT_RESET_REG: usize = 0x74;
const FADT_RESET_VALUE: usize = 0x80;
const FADT_X_DSDT: usize = 0x8C;
const FADT_X_PM1A_CNT_BLK: usize = 0xAC;
const FADT_X_PM1B_CNT_BLK: usize = 0xB8;
const GAS_SIZE: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpiPowerError {
    MissingPm1Control,
    MissingS5,
    MissingResetRegister,
    InvalidRegister,
    UnsupportedAddressSpace,
    UnmappedRegister,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcpiRegister {
    pub space_id: u8,
    pub address: u64,
    pub bit_width: u8,
}

pub struct AcpiPowerState {
    pub pm1a_cnt_blk: u16,
    pub pm1b_cnt_blk: u16,
    pub pm1a_cnt: Option<AcpiRegister>,
    pub pm1b_cnt: Option<AcpiRegister>,
    pub slp_typa: u16,
    pub slp_typb: u16,
    pub s5_available: bool,
    pub reset_reg: Option<AcpiResetRegister>,
}

pub struct AcpiResetRegister {
    pub address: u64,
    pub value: u8,
    pub space_id: u8,
}

static mut ACPI_POWER: AcpiPowerState = AcpiPowerState {
    pm1a_cnt_blk: 0,
    pm1b_cnt_blk: 0,
    pm1a_cnt: None,
    pm1b_cnt: None,
    slp_typa: 0,
    slp_typb: 0,
    s5_available: false,
    reset_reg: None,
};

static INITIALIZED: AtomicBool = AtomicBool::new(false);

fn read_u32_at(ptr: *const u8, offset: usize) -> u32 {
    unsafe { read_volatile(ptr.add(offset) as *const u32) }
}

fn read_u8_at(ptr: *const u8, offset: usize) -> u8 {
    unsafe { read_volatile(ptr.add(offset) as *const u8) }
}

fn read_u64_at(ptr: *const u8, offset: usize) -> u64 {
    unsafe { read_volatile(ptr.add(offset) as *const u64) }
}

fn find_fadt_table(rsdp: &Rsdp) -> Option<&'static AcpiSdtHeader> {
    acpi::find_table_in_rsdp(rsdp, &FACP_SIGNATURE)
}

/// Parse a Generic Address Structure at `offset` into a PM1 control register.
fn parse_gas_register(ptr: *const u8, offset: usize, fadt_len: usize) -> Option<AcpiRegister> {
    if offset.checked_add(GAS_SIZE)? > fadt_len {
        return None;
    }
    let space_id = read_u8_at(ptr, offset);
    let bit_width = read_u8_at(ptr, offset + 1);
    let address = read_u64_at(ptr, offset + 4);
    if address == 0 || bit_width == 0 {
        return None;
    }
    if space_id != 0 && space_id != 1 {
        return None;
    }
    Some(AcpiRegister { space_id, address, bit_width })
}

fn parse_reset_register(
    ptr: *const u8,
    fadt: &AcpiSdtHeader,
) -> Option<AcpiResetRegister> {
    let len = fadt.length as usize;
    if fadt.revision < 2 || len < FADT_RESET_VALUE + 1 {
        return None;
    }
    let space_id = read_u8_at(ptr, FADT_RESET_REG);
    let reg_bit_width = read_u8_at(ptr, FADT_RESET_REG + 1);
    let address = read_u64_at(ptr, FADT_RESET_REG + 4);
    let reset_value = read_u8_at(ptr, FADT_RESET_VALUE);
    if address == 0 || reg_bit_width == 0 {
        return None;
    }
    Some(AcpiResetRegister { address, value: reset_value, space_id })
}

fn parse_fadt(
    fadt: &AcpiSdtHeader,
) -> (Option<AcpiRegister>, Option<AcpiRegister>, Option<AcpiResetRegister>) {
    let fadt_ptr = fadt as *const AcpiSdtHeader as *const u8;
    let len = fadt.length as usize;

    let legacy_a = if len >= FADT_PM1A_CNT_BLK + 4 {
        read_u32_at(fadt_ptr, FADT_PM1A_CNT_BLK) as u16
    } else {
        0
    };
    let legacy_b = if len >= FADT_PM1B_CNT_BLK + 4 {
        read_u32_at(fadt_ptr, FADT_PM1B_CNT_BLK) as u16
    } else {
        0
    };
    let ext_a = if fadt.revision >= 2 {
        parse_gas_register(fadt_ptr, FADT_X_PM1A_CNT_BLK, len)
    } else {
        None
    };
    let ext_b = if fadt.revision >= 2 {
        parse_gas_register(fadt_ptr, FADT_X_PM1B_CNT_BLK, len)
    } else {
        None
    };

    // Legacy IO fields take precedence when present; extended GAS registers
    // are the fallback (and the only source for memory-mapped control blocks).
    let pm1a = if legacy_a != 0 {
        Some(AcpiRegister { space_id: 1, address: legacy_a as u64, bit_width: 16 })
    } else {
        ext_a
    };
    let pm1b = if legacy_b != 0 {
        Some(AcpiRegister { space_id: 1, address: legacy_b as u64, bit_width: 16 })
    } else {
        ext_b
    };
    let reset_reg = parse_reset_register(fadt_ptr, fadt);
    (pm1a, pm1b, reset_reg)
}

fn io_port_view(reg: &Option<AcpiRegister>) -> u16 {
    match reg {
        Some(r) if r.space_id == 1 && r.address <= u16::MAX as u64 => r.address as u16,
        _ => 0,
    }
}

fn parse_s5_from_dsdt(dsdt_addr: u64) -> Option<(u16, u16)> {
    let header = acpi::validate_sdt_header(dsdt_addr)?;
    if header.signature != DSDT_SIGNATURE {
        return None;
    }
    let dsdt_len = header.length as usize;
    if dsdt_len <= core::mem::size_of::<AcpiSdtHeader>() {
        return None;
    }
    let data = unsafe {
        core::slice::from_raw_parts(
            (dsdt_addr + core::mem::size_of::<AcpiSdtHeader>() as u64) as *const u8,
            dsdt_len - core::mem::size_of::<AcpiSdtHeader>(),
        )
    };
    let pattern: [u8; 5] = [0x08, 0x5F, 0x53, 0x35, 0x5F];
    let mut i = 0;
    while i + pattern.len() <= data.len() {
        if data[i..i + pattern.len()] == pattern {
            let after_name = i + pattern.len();
            if let Some((v0, v1)) = parse_s5_package(data, after_name) {
                return Some((v0, v1));
            }
            break;
        }
        i += 1;
    }
    None
}

fn parse_s5_package(data: &[u8], offset: usize) -> Option<(u16, u16)> {
    if offset >= data.len() {
        return None;
    }
    if data[offset] != 0x12 {
        return None;
    }
    let (_, header_size) = decode_pkg_length(data, offset + 1)?;
    let num_elements_offset = offset.checked_add(1)?.checked_add(header_size)?;
    if num_elements_offset >= data.len() {
        return None;
    }
    let num_elements = data[num_elements_offset] as usize;
    if num_elements < 2 {
        return None;
    }
    let mut cursor = num_elements_offset + 1;
    let val0 = decode_aml_integer(data, &mut cursor)?;
    let val1 = decode_aml_integer(data, &mut cursor)?;
    Some((val0, val1))
}

fn decode_pkg_length(data: &[u8], offset: usize) -> Option<(usize, usize)> {
    if offset >= data.len() {
        return None;
    }
    let lead = data[offset];
    let extra = (lead >> 6) as usize;
    if offset.checked_add(extra)? >= data.len() {
        return None;
    }
    let mut len = (lead & 0x3F) as usize;
    for i in 0..extra {
        len |= (data[offset + 1 + i] as usize) << (6 + 8 * i);
    }
    Some((len, extra + 1))
}

fn decode_aml_integer(data: &[u8], cursor: &mut usize) -> Option<u16> {
    if *cursor >= data.len() {
        return None;
    }
    match data[*cursor] {
        0x00 | 0x01 => {
            let val = data[*cursor] as u16;
            *cursor += 1;
            Some(val)
        }
        0x0A => {
            if *cursor + 1 >= data.len() {
                return None;
            }
            let val = data[*cursor + 1] as u16;
            *cursor += 2;
            Some(val)
        }
        0x0B => {
            if *cursor + 2 >= data.len() {
                return None;
            }
            let val = u16::from_le_bytes([data[*cursor + 1], data[*cursor + 2]]);
            *cursor += 3;
            Some(val)
        }
        0x0C => {
            if *cursor + 4 >= data.len() {
                return None;
            }
            let val = u32::from_le_bytes([
                data[*cursor + 1],
                data[*cursor + 2],
                data[*cursor + 3],
                data[*cursor + 4],
            ]);
            *cursor += 5;
            Some(val as u16)
        }
        _ => {
            *cursor += 1;
            None
        }
    }
}

pub fn acpi_parse_fadt() -> Option<AcpiPowerState> {
    let rsdp = acpi::find_rsdp(unsafe { crate::timers::BOOT_RSDP_ADDR })?;
    let fadt_hdr = find_fadt_table(rsdp)?;
    let (pm1a_reg, pm1b_reg, reset_reg) = parse_fadt(fadt_hdr);
    let fadt_ptr = fadt_hdr as *const AcpiSdtHeader as *const u8;
    let fadt_len = fadt_hdr.length as usize;
    let mut dsdt_addr = if fadt_len >= 0x2C {
        read_u32_at(fadt_ptr, 0x28) as u64
    } else {
        0
    };
    if dsdt_addr == 0 && fadt_hdr.revision >= 2 && fadt_len >= FADT_X_DSDT + 8 {
        dsdt_addr = read_u64_at(fadt_ptr, FADT_X_DSDT);
    }
    let s5 = if dsdt_addr != 0 {
        parse_s5_from_dsdt(dsdt_addr)
    } else {
        None
    };
    let (slp_typa, slp_typb) = s5.unwrap_or((0, 0));
    let pm1a_cnt_blk = io_port_view(&pm1a_reg);
    let pm1b_cnt_blk = io_port_view(&pm1b_reg);
    Some(AcpiPowerState {
        pm1a_cnt_blk,
        pm1b_cnt_blk,
        pm1a_cnt: pm1a_reg,
        pm1b_cnt: pm1b_reg,
        slp_typa,
        slp_typb,
        s5_available: s5.is_some(),
        reset_reg,
    })
}

/// Convert an ACPI memory-space physical register address into a mapped kernel
/// virtual address. The kernel identity-maps the first 4 GiB of physical space
/// and firmware RAM above it; anything else is rejected instead of blindly
/// dereferencing a physical address as a virtual pointer.
fn phys_to_virt(phys: u64, size: u64) -> Result<u64, AcpiPowerError> {
    let end = phys.checked_add(size).ok_or(AcpiPowerError::UnmappedRegister)?;
    if phys < 0x1000 {
        return Err(AcpiPowerError::UnmappedRegister);
    }
    if end <= 0x1_0000_0000 {
        return Ok(phys);
    }
    if crate::arch::x64::paging::kernel_identity_range_mapped(phys, size) {
        return Ok(phys);
    }
    Err(AcpiPowerError::UnmappedRegister)
}

fn write_register_u16(reg: &AcpiRegister, value: u16) -> Result<(), AcpiPowerError> {
    match reg.space_id {
        1 => {
            if reg.address > u16::MAX as u64 {
                return Err(AcpiPowerError::InvalidRegister);
            }
            unsafe {
                crate::hal::raw::raw_outw(reg.address as u16, value);
            }
            Ok(())
        }
        0 => {
            let virt = phys_to_virt(reg.address, 2)?;
            unsafe {
                core::sync::atomic::compiler_fence(Ordering::SeqCst);
                core::ptr::write_volatile(virt as *mut u16, value);
                core::sync::atomic::compiler_fence(Ordering::SeqCst);
            }
            Ok(())
        }
        _ => Err(AcpiPowerError::UnsupportedAddressSpace),
    }
}

fn write_reset_u8(reg: &AcpiResetRegister) -> Result<(), AcpiPowerError> {
    match reg.space_id {
        1 => {
            if reg.address > u16::MAX as u64 {
                return Err(AcpiPowerError::InvalidRegister);
            }
            unsafe {
                crate::hal::raw::raw_outb(reg.address as u16, reg.value);
            }
            Ok(())
        }
        0 => {
            let virt = phys_to_virt(reg.address, 1)?;
            unsafe {
                crate::hal::mmio::write8(virt as usize, reg.value);
            }
            Ok(())
        }
        _ => Err(AcpiPowerError::UnsupportedAddressSpace),
    }
}

pub fn acpi_s5_write(state: &AcpiPowerState) -> Result<(), AcpiPowerError> {
    if !state.s5_available {
        return Err(AcpiPowerError::MissingS5);
    }
    let pm1a = state.pm1a_cnt.ok_or(AcpiPowerError::MissingPm1Control)?;
    let val_a = (state.slp_typa << 10) | PM1_SLP_EN;
    write_register_u16(&pm1a, val_a)?;
    if let Some(pm1b) = state.pm1b_cnt {
        let val_b = (state.slp_typb << 10) | PM1_SLP_EN;
        write_register_u16(&pm1b, val_b)?;
    }
    Ok(())
}

pub fn acpi_reset(state: &AcpiPowerState) -> Result<(), AcpiPowerError> {
    let reg = state.reset_reg.as_ref().ok_or(AcpiPowerError::MissingResetRegister)?;
    write_reset_u8(reg)
}

pub fn is_available() -> bool {
    INITIALIZED.load(Ordering::Relaxed)
}

pub fn init() {
    if INITIALIZED.load(Ordering::Relaxed) {
        return;
    }
    if let Some(state) = acpi_parse_fadt() {
        crate::serial_println!(
            "[ACPI] power: PM1a_CNT=0x{:x} SLP_TYPa={} PM1b_CNT=0x{:x} SLP_TYPb={} S5={}",
            state.pm1a_cnt_blk, state.slp_typa, state.pm1b_cnt_blk, state.slp_typb,
            state.s5_available
        );
        unsafe {
            ACPI_POWER = state;
        }
        INITIALIZED.store(true, Ordering::Relaxed);
    } else {
        crate::serial_println!("[ACPI] power: FADT not found; shutdown falls back to legacy paths");
    }

    // Publish the ACPI reset/S5 handlers to the HAL (the HAL must not depend
    // on `power`). The adapters no-op when ACPI is unavailable.
    crate::hal::set_power_hooks(Some(acpi_reset_hook), Some(acpi_s5_hook));
}

fn acpi_reset_hook() {
    if let Some(state) = get_state() {
        if let Err(e) = acpi_reset(state) {
            kerror!(crate::log::LogSubsys::Power, "ACPI reset failed: {:?}", e);
        }
    }
}

fn acpi_s5_hook() {
    if let Some(state) = get_state() {
        if let Err(e) = acpi_s5_write(state) {
            kerror!(crate::log::LogSubsys::Power, "ACPI S5 poweroff failed: {:?}", e);
        }
    }
}

pub fn get_state() -> Option<&'static AcpiPowerState> {
    if !is_available() {
        return None;
    }
    Some(unsafe { &ACPI_POWER })
}

#[path = "acpi_tests.rs"]
mod tests;
pub use tests::register_pm_tests;
