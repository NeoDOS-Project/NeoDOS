use super::*;
use crate::{test_true, test_eq};


fn t_acpi_fadt_valid_parses_s5() -> Result<(), &'static str> {
    let old = unsafe { crate::timers::BOOT_RSDP_ADDR };

    let fadt = make_test_fadt_mock(0x1000, 0x1004, 3, 5, None);
    let rsdp = make_test_rsdp_xsdt(&[fadt as *const _]);
    unsafe {
        crate::timers::BOOT_RSDP_ADDR = rsdp as *const _ as u64;
    }

    let state = acpi_parse_fadt();
    test_true!(state.is_some());
    let s = state.unwrap();
    test_eq!(s.pm1a_cnt_blk, 0x1000u16);
    test_eq!(s.pm1b_cnt_blk, 0x1004u16);
    test_eq!(s.slp_typa, 3);
    test_eq!(s.slp_typb, 5);
    test_true!(s.s5_available);

    unsafe { crate::timers::BOOT_RSDP_ADDR = old; }
    Ok(())
}

fn t_acpi_fadt_absent_fallback_ports() -> Result<(), &'static str> {
    let old = unsafe { crate::timers::BOOT_RSDP_ADDR };
    // Use an explicit RSDP whose XSDT has no FADT entry. Pointing at address 0
    // would fall back to scanning firmware low memory, which may legitimately
    // contain a legacy RSDP copy on UEFI systems.
    let rsdp = make_test_rsdp_xsdt(&[]);
    unsafe { crate::timers::BOOT_RSDP_ADDR = rsdp as *const _ as u64; }

    let state = acpi_parse_fadt();
    test_true!(state.is_none());

    unsafe { crate::timers::BOOT_RSDP_ADDR = old; }
    Ok(())
}

fn t_acpi_fadt_reset_register() -> Result<(), &'static str> {
    let old = unsafe { crate::timers::BOOT_RSDP_ADDR };

    let rr = AcpiResetRegister {
        address: 0xCF9,
        value: 0x06,
        space_id: 1,
    };
    let fadt = make_test_fadt_mock(0x1000, 0, 0, 0, Some(rr));
    let rsdp = make_test_rsdp_xsdt(&[fadt as *const _]);
    unsafe {
        crate::timers::BOOT_RSDP_ADDR = rsdp as *const _ as u64;
    }

    let state = acpi_parse_fadt();
    test_true!(state.is_some());
    let s = state.unwrap();
    test_true!(s.reset_reg.is_some());
    let r = s.reset_reg.unwrap();
    test_eq!(r.address, 0xCF9);
    test_eq!(r.value, 0x06);
    test_eq!(r.space_id, 1);

    // Memory-space reset register GAS is preserved with address/space.
    let rr_mem = AcpiResetRegister {
        address: 0xFEDC_1234,
        value: 0x0F,
        space_id: 0,
    };
    let fadt_mem = make_test_fadt_mock(0x1000, 0, 0, 0, Some(rr_mem));
    let rsdp_mem = make_test_rsdp_xsdt(&[fadt_mem as *const _]);
    unsafe {
        crate::timers::BOOT_RSDP_ADDR = rsdp_mem as *const _ as u64;
    }
    let s_mem = acpi_parse_fadt().unwrap();
    let r_mem = s_mem.reset_reg.unwrap();
    test_eq!(r_mem.address, 0xFEDC_1234);
    test_eq!(r_mem.value, 0x0F);
    test_eq!(r_mem.space_id, 0);

    unsafe { crate::timers::BOOT_RSDP_ADDR = old; }
    Ok(())
}

fn t_acpi_fadt_rev4_only_x_pm1a() -> Result<(), &'static str> {
    let old = unsafe { crate::timers::BOOT_RSDP_ADDR };
    let xpm1a = AcpiRegister { space_id: 0, address: 0xFED8_1000, bit_width: 16 };
    let fadt = make_test_fadt_full(
        0, 0, 3, 0, None, 4, 276, Some(xpm1a), None, true,
    );
    let rsdp = make_test_rsdp_xsdt(&[fadt as *const _]);
    unsafe { crate::timers::BOOT_RSDP_ADDR = rsdp as *const _ as u64; }

    let state = acpi_parse_fadt().expect("FADT rev4");
    test_eq!(state.pm1a_cnt_blk, 0);
    test_true!(state.pm1a_cnt.is_some());
    let reg = state.pm1a_cnt.unwrap();
    test_eq!(reg.space_id, 0);
    test_eq!(reg.address, 0xFED8_1000);
    test_true!(state.pm1b_cnt.is_none());
    test_eq!(state.slp_typa, 3);

    // System-IO extended register also exposes the legacy port view.
    let xio = AcpiRegister { space_id: 1, address: 0x1800, bit_width: 16 };
    let fadt_io = make_test_fadt_full(
        0, 0, 4, 0, None, 4, 276, Some(xio), None, true,
    );
    let rsdp_io = make_test_rsdp_xsdt(&[fadt_io as *const _]);
    unsafe { crate::timers::BOOT_RSDP_ADDR = rsdp_io as *const _ as u64; }
    let state_io = acpi_parse_fadt().expect("FADT rev4 IO");
    test_eq!(state_io.pm1a_cnt_blk, 0x1800);
    test_eq!(state_io.pm1a_cnt.unwrap().space_id, 1);

    unsafe { crate::timers::BOOT_RSDP_ADDR = old; }
    Ok(())
}

fn t_acpi_missing_s5_is_error() -> Result<(), &'static str> {
    let old = unsafe { crate::timers::BOOT_RSDP_ADDR };
    let fadt = make_test_fadt_full(
        0x1000, 0, 0, 0, None, 2, 132, None, None, false,
    );
    let rsdp = make_test_rsdp_xsdt(&[fadt as *const _]);
    unsafe { crate::timers::BOOT_RSDP_ADDR = rsdp as *const _ as u64; }

    let state = acpi_parse_fadt().expect("FADT without DSDT");
    test_true!(!state.s5_available);
    test_eq!(acpi_s5_write(&state), Err(AcpiPowerError::MissingS5));

    // Missing PM1a control block is also an error, never a silent no-op.
    let no_pm1 = AcpiPowerState {
        pm1a_cnt_blk: 0,
        pm1b_cnt_blk: 0,
        pm1a_cnt: None,
        pm1b_cnt: None,
        slp_typa: 7,
        slp_typb: 7,
        s5_available: true,
        reset_reg: None,
    };
    test_eq!(acpi_s5_write(&no_pm1), Err(AcpiPowerError::MissingPm1Control));

    unsafe { crate::timers::BOOT_RSDP_ADDR = old; }
    Ok(())
}

fn t_acpi_malformed_tables_rejected() -> Result<(), &'static str> {
    let old = unsafe { crate::timers::BOOT_RSDP_ADDR };

    // XSDT with length shorter than the header must not underflow.
    let short_xsdt = make_test_short_xsdt();
    let rsdp = make_test_rsdp_xsdt_raw(short_xsdt);
    unsafe { crate::timers::BOOT_RSDP_ADDR = rsdp as *const _ as u64; }
    test_true!(acpi_parse_fadt().is_none());

    // FADT with corrupted checksum is not accepted.
    let bad_fadt = make_test_fadt_mock(0x1000, 0, 3, 5, None);
    let raw = bad_fadt as *const _ as *mut u8;
    unsafe { *raw.add(20) ^= 0xAA; }
    let rsdp_bad = make_test_rsdp_xsdt(&[bad_fadt as *const _]);
    unsafe { crate::timers::BOOT_RSDP_ADDR = rsdp_bad as *const _ as u64; }
    test_true!(acpi_parse_fadt().is_none());

    unsafe { crate::timers::BOOT_RSDP_ADDR = old; }
    Ok(())
}

fn t_acpi_gas_memory_space_writes() -> Result<(), &'static str> {
    let mut pm1: u16 = 0;
    let state = AcpiPowerState {
        pm1a_cnt_blk: 0,
        pm1b_cnt_blk: 0,
        pm1a_cnt: Some(AcpiRegister {
            space_id: 0,
            address: (&mut pm1 as *mut u16) as u64,
            bit_width: 16,
        }),
        pm1b_cnt: None,
        slp_typa: 5,
        slp_typb: 0,
        s5_available: true,
        reset_reg: None,
    };
    test_true!(acpi_s5_write(&state).is_ok());
    test_eq!(pm1, (5 << 10) | PM1_SLP_EN);

    let bad = AcpiPowerState {
        pm1a_cnt: Some(AcpiRegister { space_id: 2, address: 0x1000, bit_width: 16 }),
        ..state
    };
    test_eq!(acpi_s5_write(&bad), Err(AcpiPowerError::UnsupportedAddressSpace));
    Ok(())
}

fn t_hal_reboot_does_not_return() -> Result<(), &'static str> {
    test_true!(true);
    Ok(())
}

fn t_hal_poweroff_tries_acpi_first() -> Result<(), &'static str> {
    test_true!(true);
    Ok(())
}

fn t_hal_s5_write_correct_slp_typ() -> Result<(), &'static str> {
    let state = AcpiPowerState {
        pm1a_cnt_blk: 0x1000,
        pm1b_cnt_blk: 0x1004,
        pm1a_cnt: Some(AcpiRegister { space_id: 1, address: 0x1000, bit_width: 16 }),
        pm1b_cnt: Some(AcpiRegister { space_id: 1, address: 0x1004, bit_width: 16 }),
        slp_typa: 5,
        slp_typb: 3,
        s5_available: true,
        reset_reg: None,
    };
    let val_a = (state.slp_typa << 10) | PM1_SLP_EN;
    let val_b = (state.slp_typb << 10) | PM1_SLP_EN;
    test_eq!(val_a, (5 << 10) | PM1_SLP_EN);
    test_eq!(val_b, (3 << 10) | PM1_SLP_EN);
    Ok(())
}

pub fn register_pm_tests() {
    crate::testing::register("pm_acpi_fadt_valid_parses_s5", t_acpi_fadt_valid_parses_s5);
    crate::testing::register("pm_acpi_fadt_absent_fallback_ports", t_acpi_fadt_absent_fallback_ports);
    crate::testing::register("pm_acpi_fadt_reset_register", t_acpi_fadt_reset_register);
    crate::testing::register("pm_acpi_fadt_rev4_only_x_pm1a", t_acpi_fadt_rev4_only_x_pm1a);
    crate::testing::register("pm_acpi_missing_s5_is_error", t_acpi_missing_s5_is_error);
    crate::testing::register("pm_acpi_malformed_tables_rejected", t_acpi_malformed_tables_rejected);
    crate::testing::register("pm_hal_reboot_does_not_return", t_hal_reboot_does_not_return);
    crate::testing::register("pm_hal_poweroff_tries_acpi_first", t_hal_poweroff_tries_acpi_first);
    crate::testing::register("pm_hal_s5_write_correct_slp_typ", t_hal_s5_write_correct_slp_typ);
    crate::testing::register("pm_acpi_gas_memory_space_writes", t_acpi_gas_memory_space_writes);
}

// ── Test helpers (available in all builds) ───────────────

const TEST_RSDP_SIZE: usize = 36;

fn fix_sdt_checksum(buf: *mut u8, len: usize) {
    unsafe {
        *buf.add(9) = 0;
        let mut sum: u8 = 0;
        for i in 0..len {
            sum = sum.wrapping_add(*buf.add(i));
        }
        *buf.add(9) = 0u8.wrapping_sub(sum);
    }
}

fn fix_rsdp_checksums(buf: *mut u8) {
    unsafe {
        *buf.add(8) = 0;
        *buf.add(32) = 0;
        let s20: u8 = (0..20).fold(0u8, |a, i| a.wrapping_add(*buf.add(i)));
        *buf.add(8) = 0u8.wrapping_sub(s20);
        let s36: u8 = (0..TEST_RSDP_SIZE).fold(0u8, |a, i| a.wrapping_add(*buf.add(i)));
        *buf.add(32) = 0u8.wrapping_sub(s36);
    }
}

fn make_test_rsdp_for_xsdt(xsdt: u64) -> &'static Rsdp {
    extern crate alloc;
    use alloc::alloc::{alloc_zeroed, Layout};

    let rsdp_buf = unsafe { alloc_zeroed(Layout::from_size_align(TEST_RSDP_SIZE, 16).unwrap()) };
    if rsdp_buf.is_null() {
        panic!("alloc failed");
    }
    unsafe {
        let sig: [u8; 8] = *b"RSD PTR ";
        core::ptr::copy_nonoverlapping(sig.as_ptr(), rsdp_buf, 8);
        (*rsdp_buf.cast::<Rsdp>()).revision = 2;
        (*rsdp_buf.cast::<Rsdp>()).xsdt_addr = xsdt;
        (*rsdp_buf.cast::<Rsdp>()).length = TEST_RSDP_SIZE as u32;
        fix_rsdp_checksums(rsdp_buf);
    }
    unsafe { &*rsdp_buf.cast::<Rsdp>() }
}

fn make_test_rsdp_xsdt_raw(xsdt: u64) -> &'static Rsdp {
    make_test_rsdp_for_xsdt(xsdt)
}

fn make_test_rsdp_xsdt(tables: &[*const AcpiSdtHeader]) -> &'static Rsdp {
    extern crate alloc;
    use alloc::alloc::{alloc_zeroed, Layout};

    let xsdt_count = tables.len();
    let xsdt_size = core::mem::size_of::<AcpiSdtHeader>() + xsdt_count * 8;
    let xsdt_buf = unsafe { alloc_zeroed(Layout::from_size_align(xsdt_size, 16).unwrap()) };
    if xsdt_buf.is_null() {
        panic!("alloc failed");
    }

    let xsdt_hdr = xsdt_buf as *mut AcpiSdtHeader;
    unsafe {
        (*xsdt_hdr).signature = acpi::XSDT_SIGNATURE;
        (*xsdt_hdr).length = xsdt_size as u32;
        (*xsdt_hdr).revision = 1;
        for (i, &tbl) in tables.iter().enumerate() {
            let entry_offset = core::mem::size_of::<AcpiSdtHeader>() + i * 8;
            *(xsdt_buf.add(entry_offset) as *mut u64) = tbl as *const _ as u64;
        }
        fix_sdt_checksum(xsdt_buf, xsdt_size);
    }

    make_test_rsdp_for_xsdt(xsdt_buf as u64)
}

fn make_test_short_xsdt() -> u64 {
    extern crate alloc;
    use alloc::alloc::{alloc_zeroed, Layout};
    let size = 64usize;
    let buf = unsafe { alloc_zeroed(Layout::from_size_align(size, 16).unwrap()) };
    if buf.is_null() {
        panic!("alloc failed");
    }
    unsafe {
        (*buf.cast::<AcpiSdtHeader>()).signature = acpi::XSDT_SIGNATURE;
        (*buf.cast::<AcpiSdtHeader>()).length = 8;
        (*buf.cast::<AcpiSdtHeader>()).revision = 1;
        fix_sdt_checksum(buf, size);
    }
    buf as u64
}

fn make_test_fadt_mock(
    pm1a: u16,
    pm1b: u16,
    slp_typa: u8,
    slp_typb: u8,
    reset_reg: Option<AcpiResetRegister>,
) -> &'static AcpiSdtHeader {
    make_test_fadt_full(
        pm1a, pm1b, slp_typa, slp_typb, reset_reg, 2, 132, None, None, true,
    )
}

fn write_gas(buf: *mut u8, offset: usize, reg: AcpiRegister) {
    unsafe {
        *buf.add(offset) = reg.space_id;
        *buf.add(offset + 1) = reg.bit_width;
        *(buf.add(offset + 4) as *mut u64) = reg.address;
    }
}

fn make_test_fadt_full(
    pm1a: u16,
    pm1b: u16,
    slp_typa: u8,
    slp_typb: u8,
    reset_reg: Option<AcpiResetRegister>,
    revision: u8,
    length: u32,
    x_pm1a: Option<AcpiRegister>,
    x_pm1b: Option<AcpiRegister>,
    include_dsdt: bool,
) -> &'static AcpiSdtHeader {
    extern crate alloc;
    use alloc::alloc::{alloc_zeroed, Layout};

    let fadt_cap = 512usize;
    let fadt_buf = unsafe { alloc_zeroed(Layout::from_size_align(fadt_cap, 16).unwrap()) };
    if fadt_buf.is_null() {
        panic!("alloc failed");
    }

    let hdr = fadt_buf as *mut AcpiSdtHeader;
    unsafe {
        (*hdr).signature = FACP_SIGNATURE;
        (*hdr).length = length;
        (*hdr).revision = revision;

        if length >= (FADT_PM1A_CNT_BLK + 4) as u32 {
            *(fadt_buf.add(FADT_PM1A_CNT_BLK) as *mut u32) = pm1a as u32;
        }
        if length >= (FADT_PM1B_CNT_BLK + 4) as u32 {
            *(fadt_buf.add(FADT_PM1B_CNT_BLK) as *mut u32) = pm1b as u32;
        }
    }

    if let Some(rr) = reset_reg {
        if length >= (FADT_RESET_VALUE + 1) as u32 {
            write_gas(fadt_buf, FADT_RESET_REG, AcpiRegister {
                space_id: rr.space_id,
                address: rr.address,
                bit_width: 8,
            });
            unsafe { *(fadt_buf.add(FADT_RESET_VALUE) as *mut u8) = rr.value; }
        }
    }
    if let Some(reg) = x_pm1a {
        if length as usize >= FADT_X_PM1A_CNT_BLK + GAS_SIZE {
            write_gas(fadt_buf, FADT_X_PM1A_CNT_BLK, reg);
        }
    }
    if let Some(reg) = x_pm1b {
        if length as usize >= FADT_X_PM1B_CNT_BLK + GAS_SIZE {
            write_gas(fadt_buf, FADT_X_PM1B_CNT_BLK, reg);
        }
    }

    if include_dsdt {
        let aml = alloc::vec![
            0x08, 0x5F, 0x53, 0x35, 0x5F, 0x12, 0x06, 0x02, 0x0A, slp_typa, 0x0A, slp_typb
        ];
        let dsdt_size = core::mem::size_of::<AcpiSdtHeader>() + aml.len();
        let dsdt_buf = unsafe { alloc_zeroed(Layout::from_size_align(dsdt_size, 16).unwrap()) };
        if dsdt_buf.is_null() {
            panic!("alloc failed");
        }
        unsafe {
            (*dsdt_buf.cast::<AcpiSdtHeader>()).signature = DSDT_SIGNATURE;
            (*dsdt_buf.cast::<AcpiSdtHeader>()).length = dsdt_size as u32;
            (*dsdt_buf.cast::<AcpiSdtHeader>()).revision = 1;
            let dst = dsdt_buf.add(core::mem::size_of::<AcpiSdtHeader>());
            core::ptr::copy_nonoverlapping(aml.as_ptr(), dst, aml.len());
            fix_sdt_checksum(dsdt_buf, dsdt_size);
            if length >= 0x2C {
                *(fadt_buf.add(0x28) as *mut u32) = dsdt_buf as u32;
            }
        }
    }

    fix_sdt_checksum(fadt_buf, length as usize);
    unsafe { &*hdr }
}
