use super::*;

// ── Tests ──

pub fn register_v3_loader_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_ne;
    use crate::test_true;

    test_case!("v3_unregister_driver_removes_handler_and_callback", {
        // #942: unloading a driver detaches both its V3_HANDLERS slot and the
        // Event Bus callback so no stale pointer survives.
        unsafe extern "C" fn dummy(_ev: *const crate::eventbus::Event) -> i32 { 0 }
        let event_type: u32 = 0x7FFE;
        let before = crate::eventbus::EVENT_BUS.count_handlers(event_type);
        test_true!(register_v3_event_bus_handler(Some(dummy), event_type, 4242).is_ok());
        test_true!(crate::eventbus::EVENT_BUS.count_handlers(event_type) > before);
        test_eq!(unregister_v3_driver(4242), 1);
        test_eq!(crate::eventbus::EVENT_BUS.count_handlers(event_type), before);
        test_eq!(unregister_v3_driver(4242), 0);
        // A fresh registration for the same driver still works (slot reusable).
        test_true!(register_v3_event_bus_handler(Some(dummy), event_type, 4242).is_ok());
        test_eq!(unregister_v3_driver(4242), 1);
    });

    test_case!("load_nem_initializes_binds_and_unloads_cycle", {
        // #951: ObCreate(Driver) path must init/activate the driver, bind the
        // isolation slot to the real id, and unload both without slot leaks.
        use crate::nem::build_valid_nem_v3;
        let path = "C:\\Temp\\WDTESTDRV.NEM";
        let raw = build_valid_nem_v3("WDTESTDRV", &[0x31, 0xC0, 0xC3], &[], &[], 0, &[]);
        crate::globals::with_vfs(|vfs| {
            let _ = vfs.mkdir("C:\\Temp");
            let _ = vfs.remove_file(path);
            vfs.create(path).map_err(|_| "create")?;
            let (drive, node) = vfs.resolve_path(path).map_err(|_| "resolve")?;
            let mut written = 0usize;
            while written < raw.len() {
                let n = vfs
                    .write(drive, node.inode, written as u64, &raw[written..])
                    .map_err(|_| "write")?;
                if n == 0 {
                    return Err("short write");
                }
                written += n;
            }
            Ok::<(), &'static str>(())
        })?;
        let before = crate::drivers::isolation::iter_isolated_regions().len();
        for _ in 0..3 {
            let id = crate::drivers::nem::load_nem_driver(path)?;
            let state = crate::drivers::driver_runtime::get_driver(id)
                .map(|d| d.state);
            test_eq!(state, Some(crate::drivers::driver_runtime::DriverState::Active));
            test_true!(crate::drivers::isolation::driver_base(id).is_some());
            test_true!(crate::drivers::hotreload::unload_driver_by_id(id, true).is_ok());
            test_true!(crate::drivers::driver_runtime::get_driver(id).is_none());
            test_true!(crate::drivers::isolation::driver_base(id).is_none());
        }
        test_eq!(crate::drivers::isolation::iter_isolated_regions().len(), before);
        // Error path: missing driver file leaves runtime and isolated slots clean.
        test_true!(crate::drivers::nem::load_nem_driver("C:\\Temp\\NO_SUCH.NEM").is_err());
        test_eq!(crate::drivers::isolation::iter_isolated_regions().len(), before);
        let _ = crate::globals::with_vfs(|vfs| vfs.remove_file(path));
    });

    test_case!("v3_kernel_exports_resolve", {
        let addr = resolve_export("hst_push_input_byte");
        test_ne!(addr, None);
        let addr2 = resolve_export("hst_log");
        test_ne!(addr2, None);
        let nonexistent = resolve_export("nonexistent_function_xyz");
        test_eq!(nonexistent, None);
    });

    test_case!("v3_kernel_export_table_size", {
        let exports = kernel_exports();
        test_true!(exports.len() >= 16);
        test_true!(exports.iter().any(|e| e.name == "hst_inb"));
        test_true!(exports.iter().any(|e| e.name == "hst_outb"));
        test_true!(exports.iter().any(|e| e.name == "hst_ecam_read_dword"));
        test_true!(exports.iter().any(|e| e.name == "hst_ecam_write_dword"));
        test_true!(exports.iter().any(|e| e.name == "hst_ecam_is_active"));
    });

    test_case!("v3_parse_valid_nem", {
        use crate::nem::{build_valid_nem_v3, NemReloc, R_NEM_PC32};
        let code = [0x90u8; 64];
        let relocs = [
            NemReloc { offset: 0x10, section: 0, r_type: R_NEM_PC32, sym_idx: 0xFF, addend: -4 },
        ];
        let raw = build_valid_nem_v3("TESTSIMPLE", &code, &[], &[], 0, &relocs);
        let parsed = crate::nem::parse_nem_v3(&raw);
        test_ne!(parsed, None);
        let p = parsed.unwrap();
        test_eq!(p.name, "TESTSIMPLE");
        test_eq!(p.text.len(), 64);
        test_eq!(p.relocs.len(), 1);
    });

    test_case!("v3_validate_abi_passes", {
        let raw = crate::nem::build_valid_nem_v3("ABITEST", &[0x90u8; 16], &[], &[], 0, &[]);
        let parsed = crate::nem::parse_nem_v3(&raw).unwrap();
        test_true!(validate_v3_abi(&parsed).is_ok());
    });

    test_case!("v3_validate_abi_rejects_zero", {
        let mut raw = crate::nem::build_valid_nem_v3("BADABI", &[0x90u8; 16], &[], &[], 0, &[]);
        raw[16..18].copy_from_slice(&[0u8; 2]); // abi_min = 0
        let parsed = crate::nem::parse_nem_v3(&raw).unwrap();
        test_true!(validate_v3_abi(&parsed).is_err());
    });

    test_case!("v3_reloc_r64_patches_correctly", {
        use crate::nem::{build_valid_nem_v3, NemReloc, R_NEM_64};
        let code = [0x00u8; 32];
        let relocs = [
            NemReloc { offset: 0, section: 0, r_type: R_NEM_64, sym_idx: 0xFF, addend: 0 },
        ];
        let raw = build_valid_nem_v3("R64TEST", &code, &[], &[], 0, &relocs);
        let result = load_nem_v3(&raw);
        test_true!(result.is_ok());
        let r = result.unwrap();
        let written = unsafe { core::ptr::read(r.text_base as *const u64) };
        test_eq!(written, r.text_base as u64);
        unsafe { unload_nem_v3(&r); }
    });

    test_case!("v3_load_minimal_driver", {
        use crate::nem::build_valid_nem_v3;
        let code = [0xC3u8; 16]; // RET
        let raw = build_valid_nem_v3("MINLOAD", &code, &[], &[], 0, &[]);
        let result = load_nem_v3(&raw);
        test_true!(result.is_ok());
        let r = result.unwrap();
        test_eq!(r.name.as_slice(), b"MINLOAD");
        test_true!(r.entry_init.is_none()); // no symbols
        unsafe { unload_nem_v3(&r); }
    });

    test_case!("v3_load_with_sections", {
        use crate::nem::build_valid_nem_v3;
        let code = [0x90u8; 32];
        let rodata = b"HELLO_DRIVER";
        let data = [0x42u8; 8];
        let raw = build_valid_nem_v3("SECTEST", &code, rodata, &data, 16, &[]);
        let result = load_nem_v3(&raw);
        test_true!(result.is_ok());
        let r = result.unwrap();
        // Verify rodata was copied correctly
        let loaded_rodata = unsafe { core::slice::from_raw_parts(r.rodata_base, rodata.len()) };
        test_eq!(loaded_rodata, rodata);
        let loaded_data = unsafe { core::slice::from_raw_parts(r.data_base, data.len()) };
        test_eq!(loaded_data, &data[..]);
        unsafe { unload_nem_v3(&r); }
    });

    test_case!("v3_reject_sections_exceed_total", {
        use crate::nem::build_valid_nem_v3;
        let code = [0x90u8; 32];
        let mut raw = build_valid_nem_v3("OVERSIZE", &code, &[], &[], 0, &[]);
        // NemHeaderV3::total_mem_size is at offset 44.
        raw[44..48].copy_from_slice(&8u32.to_le_bytes());
        test_eq!(crate::nem::parse_nem_v3(&raw), None);
        test_true!(load_nem_v3(&raw).is_err());
    });

    test_case!("v3_reject_reloc_out_of_bounds", {
        use crate::nem::{build_valid_nem_v3, NemReloc, R_NEM_64};
        let code = [0x90u8; 32];
        let relocs = [
            NemReloc { offset: 0x40, section: 0, r_type: R_NEM_64, sym_idx: 0xFF, addend: 0 },
        ];
        let raw = build_valid_nem_v3("BADRELOC", &code, &[], &[], 0, &relocs);
        test_true!(load_nem_v3(&raw).is_err());
    });

    test_case!("v3_reloc_at_section_end_ok", {
        use crate::nem::{build_valid_nem_v3, NemReloc, R_NEM_64};
        let code = [0x90u8; 32];
        let relocs = [
            NemReloc { offset: 24, section: 0, r_type: R_NEM_64, sym_idx: 0xFF, addend: 0 },
        ];
        let raw = build_valid_nem_v3("RELOCEND", &code, &[], &[], 0, &relocs);
        let result = load_nem_v3(&raw);
        test_true!(result.is_ok());
        let r = result.unwrap();
        let written = unsafe { core::ptr::read((r.text_base.add(24)) as *const u64) };
        test_eq!(written, r.text_base as u64);
        unsafe { unload_nem_v3(&r); }
    });

    test_case!("v3_reject_reloc_rodata_out_of_bounds", {
        use crate::nem::{build_valid_nem_v3, NemReloc, R_NEM_64};
        let code = [0x90u8; 16];
        let rodata = b"12345678";
        // 8-byte write at offset 4 of an 8-byte rodata section.
        let relocs = [
            NemReloc { offset: 4, section: 1, r_type: R_NEM_64, sym_idx: 0xFF, addend: 0 },
        ];
        let raw = build_valid_nem_v3("BADROD", &code, rodata, &[], 0, &relocs);
        test_true!(load_nem_v3(&raw).is_err());
    });

    test_case!("v3_reject_reloc_data_out_of_bounds", {
        use crate::nem::{build_valid_nem_v3, NemReloc, R_NEM_64};
        let code = [0x90u8; 16];
        let data = [0u8; 4];
        // 8-byte write into a 4-byte data section.
        let relocs = [
            NemReloc { offset: 0, section: 2, r_type: R_NEM_64, sym_idx: 0xFF, addend: 0 },
        ];
        let raw = build_valid_nem_v3("BADDAT", &code, &[], &data, 0, &relocs);
        test_true!(load_nem_v3(&raw).is_err());
    });

    test_case!("v3_reloc_into_bss_ok", {
        use crate::nem::{build_valid_nem_v3, NemReloc, R_NEM_64};
        let code = [0x90u8; 16];
        let relocs = [
            NemReloc { offset: 0, section: 3, r_type: R_NEM_64, sym_idx: 0xFF, addend: 0 },
        ];
        let raw = build_valid_nem_v3("BSSRELOC", &code, &[], &[], 16, &relocs);
        let result = load_nem_v3(&raw);
        test_true!(result.is_ok());
        let r = result.unwrap();
        unsafe { unload_nem_v3(&r); }
    });

    test_case!("v3_reject_symbol_out_of_bounds", {
        use crate::nem::build_nem_v3_with_symbol;
        let code = [0x90u8; 16];
        // Symbol claims to live at 0x100 in a 16-byte text section.
        let raw = build_nem_v3_with_symbol("SYMOOB", &code, 0x100);
        test_true!(load_nem_v3(&raw).is_err());
    });

    test_case!("v3_accept_symbol_in_bounds", {
        use crate::nem::build_nem_v3_with_symbol;
        let code = [0x90u8; 16];
        let raw = build_nem_v3_with_symbol("SYMOK", &code, 8);
        let result = load_nem_v3(&raw);
        test_true!(result.is_ok());
        let r = result.unwrap();
        unsafe { unload_nem_v3(&r); }
    });

    test_case!("v3_load_unaligned_total_ok", {
        use crate::nem::build_valid_nem_v3;
        let code = [0x90u8; 16];
        // total_mem_size = 16 + 1 = 17 (not page aligned).
        let raw = build_valid_nem_v3("UNALIGN", &code, &[], &[], 1, &[]);
        let result = load_nem_v3(&raw);
        test_true!(result.is_ok());
        let r = result.unwrap();
        unsafe { unload_nem_v3(&r); }
    });

    // Deterministic relocation matrix: every section/offset combination must
    // either load or be rejected without panicking (AUDIT-003 / #811).
    test_case!("v3_reject_aligned_layout_exceeding_slot", {
        use crate::nem::build_valid_nem_v3;
        let code = alloc::vec![0x90u8; 0x7FF00];
        let rodata = [1u8; 1];
        let data = [2u8; 1];
        let bss = 0x800FEu32;
        let raw = build_valid_nem_v3("ALIGNBIG", &code, &rodata, &data, bss, &[]);
        let before = crate::drivers::isolation::iter_isolated_regions().len();
        test_true!(load_nem_v3(&raw).is_err());
        test_eq!(crate::drivers::isolation::iter_isolated_regions().len(), before);
    });

    test_case!("v3_reject_out_of_text_entry_offset", {
        use crate::nem::build_valid_nem_v3;
        let code = [0xC3u8; 32];
        let mut raw = build_valid_nem_v3("BADENTRY", &code, &[], &[], 0, &[]);
        let hdr = unsafe { &mut *(raw.as_mut_ptr() as *mut crate::drivers::nem::format::NemHeaderV3) };
        hdr.entry_init = 0x200000;
        let before = crate::drivers::isolation::iter_isolated_regions().len();
        test_true!(load_nem_v3(&raw).is_err());
        test_eq!(crate::drivers::isolation::iter_isolated_regions().len(), before);
    });

    test_case!("v3_load_unload_reclaims_slot_and_enforces_wx", {
        use crate::nem::build_valid_nem_v3;
        let code = [0xC3u8; 32];
        let rodata = b"RD";
        let data = [0x42u8; 8];
        let raw = build_valid_nem_v3("WXTEST", &code, rodata, &data, 16, &[]);
        let before = crate::drivers::isolation::iter_isolated_regions().len();
        let r = load_nem_v3(&raw).expect("load");
        test_true!(r.isolated);
        test_eq!(crate::drivers::isolation::iter_isolated_regions().len(), before + 1);
        let tx = crate::hal::walk_ptes_4k(r.text_base as u64).expect("text pte");
        test_true!(!tx.flags().contains(x86_64::structures::paging::PageTableFlags::WRITABLE));
        let rx = crate::hal::walk_ptes_4k(r.rodata_base as u64).expect("rodata pte");
        test_true!(!rx.flags().contains(x86_64::structures::paging::PageTableFlags::WRITABLE));
        let dx = crate::hal::walk_ptes_4k(r.data_base as u64).expect("data pte");
        test_true!(dx.flags().contains(x86_64::structures::paging::PageTableFlags::WRITABLE));
        let text_va = r.text_base as u64;
        unsafe { unload_nem_v3(&r); }
        test_eq!(crate::drivers::isolation::iter_isolated_regions().len(), before);
        test_true!(crate::hal::walk_ptes_4k(text_va)
            .map(|e| !e.flags().contains(x86_64::structures::paging::PageTableFlags::PRESENT)).unwrap_or(true));
    });

    test_case!("v3_reloc_matrix_no_panic", {
        use crate::nem::{build_valid_nem_v3, NemReloc, R_NEM_64};
        let code = [0x90u8; 16];
        let rodata = [0u8; 8];
        let data = [0u8; 8];
        for section in 0..=3u16 {
            for offset in [0u32, 4, 8, 12, 16, 20, 24, 32] {
                let relocs = [
                    NemReloc { offset, section, r_type: R_NEM_64, sym_idx: 0xFF, addend: 0 },
                ];
                let raw = build_valid_nem_v3("FUZZREL", &code, &rodata, &data, 8, &relocs);
                if let Ok(r) = load_nem_v3(&raw) {
                    unsafe { unload_nem_v3(&r); }
                }
            }
        }
    });

    test_case!("v3_entry_symbol_driver_init_in_data_rejected", {
        use crate::nem::build_nem_v3_with_entry_symbol;
        let code = [0xC3u8; 32];
        let data = [0u8; 16];
        let raw = build_nem_v3_with_entry_symbol(
            "ENTDATA", &code, &data, "driver_init", 0, crate::nem::NEM_SECT_DATA as u16,
        );
        let before = crate::drivers::isolation::iter_isolated_regions().len();
        test_true!(load_nem_v3(&raw).is_err());
        test_eq!(crate::drivers::isolation::iter_isolated_regions().len(), before);
    });

    test_case!("v3_entry_symbol_driver_init_value_outside_text_rejected", {
        use crate::nem::build_nem_v3_with_entry_symbol;
        let code = [0xC3u8; 32];
        for value in [code.len() as u32, code.len() as u32 + 1, 0x1000] {
            let raw = build_nem_v3_with_entry_symbol(
                "ENTVAL", &code, &[], "driver_init", value, crate::nem::NEM_SECT_TEXT as u16,
            );
            let before = crate::drivers::isolation::iter_isolated_regions().len();
            test_true!(load_nem_v3(&raw).is_err());
            test_eq!(crate::drivers::isolation::iter_isolated_regions().len(), before);
        }
    });

    test_case!("v3_entry_header_offsets_at_or_past_text_rejected", {
        use crate::nem::build_valid_nem_v3;
        use crate::nem::NemHeaderV3;
        let code = [0xC3u8; 32];
        let len = code.len() as u32;
        for field in 0..3u8 {
            let mut raw = build_valid_nem_v3("ENTHDR", &code, &[], &[], 0, &[]);
            let hdr = unsafe { &mut *(raw.as_mut_ptr() as *mut NemHeaderV3) };
            match field {
                0 => hdr.entry_init = len,
                1 => hdr.entry_event = len + 1,
                _ => hdr.entry_fini = len + 2,
            }
            let before = crate::drivers::isolation::iter_isolated_regions().len();
            test_true!(load_nem_v3(&raw).is_err());
            test_eq!(crate::drivers::isolation::iter_isolated_regions().len(), before);
        }
        // Last valid text byte is accepted as an entry fallback.
        let mut raw = build_valid_nem_v3("ENTOK", &code, &[], &[], 0, &[]);
        {
            let hdr = unsafe { &mut *(raw.as_mut_ptr() as *mut NemHeaderV3) };
            hdr.entry_init = len - 1;
        }
        let r = load_nem_v3(&raw).expect("entry inside text");
        test_true!(r.entry_init.is_some());
        unsafe { unload_nem_v3(&r); }
    });
}
