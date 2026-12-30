//! Regression tests for `ObCreate(Driver)` handle allocation (#1014).

use crate::eventbus::{EVENT_BUS, EVENT_DRIVER_UNLOAD, EVENT_DRIVER_UNLOAD_ACK, SOURCE_KERNEL, Event};
use crate::syscall::Registers;

const DRIVER_NAME: &str = "OB1014";
const VFS_PATH: &str = "C:\\System\\Drivers\\OB1014.NEM";
const OB_PATH: &str = "\\Global\\FileSystem\\C:\\System\\Drivers\\OB1014.NEM";

fn write_test_driver() {
    use crate::nem::build_valid_nem_v3;
    let raw = build_valid_nem_v3(DRIVER_NAME, &[0x31, 0xC0, 0xC3], &[], &[], 0, &[]);
    crate::globals::with_vfs(|vfs| {
        let _ = vfs.mkdir("C:\\System");
        let _ = vfs.mkdir("C:\\System\\Drivers");
        let _ = vfs.remove_file(VFS_PATH);
        vfs.create(VFS_PATH).map_err(|_| "create")?;
        let (drive, node) = vfs.resolve_path(VFS_PATH).map_err(|_| "resolve")?;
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
    })
    .expect("write test nem");
}

fn remove_test_driver() {
    let _ = crate::globals::with_vfs(|vfs| vfs.remove_file(VFS_PATH));
}

fn test_unload_ack_handler(ev: &Event) {
    if ev.event_type == EVENT_DRIVER_UNLOAD {
        let _ = EVENT_BUS.push_event(
            EVENT_DRIVER_UNLOAD_ACK,
            SOURCE_KERNEL,
            0,
            ev.data0,
            0,
            0,
        );
    }
}

/// Install a temporary private user root with one page at `USER_BASE`,
/// matching the syscall test fixtures.
fn with_user_page<R>(f: impl FnOnce(u64) -> R) -> R {
    use crate::arch::x64::{paging, vmm};
    let root = paging::create_address_space().expect("create test root");
    paging::map_fresh_user_page_in_root(root, paging::USER_BASE, 0x6)
        .expect("map test page");
    let saved = crate::hal::without_interrupts(|| {
        let s = crate::scheduler::current_scheduler();
        let mut lock = s.lock();
        let ep = lock.find_eprocess_mut(0).expect("boot eprocess");
        let saved = (
            ep.address_space.root,
            ep.user_slot,
            ep.heap_base,
            ep.heap_break,
        );
        ep.address_space.root = root;
        ep.user_slot = Some(0);
        ep.heap_base = 0;
        ep.heap_break = 0;
        saved
    });
    vmm::install_root(root);
    let r = f(paging::USER_BASE);
    vmm::install_root(paging::kernel_pml4());
    crate::hal::without_interrupts(|| {
        let s = crate::scheduler::current_scheduler();
        let mut lock = s.lock();
        if let Some(ep) = lock.find_eprocess_mut(0) {
            ep.address_space.root = saved.0;
            ep.user_slot = saved.1;
            ep.heap_base = saved.2;
            ep.heap_break = saved.3;
        }
    });
    assert!(paging::destroy_address_space(root));
    r
}

fn write_user_c_string(ptr: u64, s: &str) {
    let mut buf = [0u8; 256];
    let bytes = s.as_bytes();
    assert!(bytes.len() + 1 <= buf.len());
    buf[..bytes.len()].copy_from_slice(bytes);
    crate::syscall::copy_to_user(ptr, &buf[..bytes.len() + 1]).expect("copy path");
}

fn create_driver_fd(user_base: u64) -> u64 {
    write_user_c_string(user_base, OB_PATH);
    super::super::handler_ob_create(Registers::new(
        41,
        user_base,
        2, // ObType::Driver
        0,
        0,
        0,
    ))
}

pub fn register_driver_create_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    test_case!("ob_create_driver_returns_handle_query_info_and_destroy", {
        write_test_driver();
        let regions_before = crate::drivers::isolation::iter_isolated_regions().len();
        let _ = EVENT_BUS.register_handler(
            EVENT_DRIVER_UNLOAD,
            test_unload_ack_handler,
            "ob1014_unload_ack",
        );

        let fd = with_user_page(|user_base| -> Result<u8, &'static str> {
            let r = create_driver_fd(user_base);
            test_true!((r as i64) > 0);
            let fd = r as u8;
            test_eq!(r, fd as u64);

            // The returned value is a real process handle pointing at a
            // Driver Ob object whose native id is the runtime driver id.
            let entry = crate::syscall::current_handle_entry(fd);
            test_true!(entry.is_open());
            let obj = crate::object::ob_lookup(entry.object_id).expect("driver ob");
            test_eq!(obj.obj_type, crate::object::ObType::Driver);
            let driver_id = obj.native_id as u32;
            test_true!(driver_id != 0);
            let drv = crate::drivers::driver_runtime::get_driver_by_name(DRIVER_NAME)
                .expect("runtime driver");
            test_eq!(drv.id, driver_id);
            test_eq!(drv.state, crate::drivers::driver_runtime::DriverState::Active);

            // ObQueryInfo(Drivers) on the fd must report this driver.
            let info_ptr = user_base + 0x200;
            let size = core::mem::size_of::<crate::syscall::ob::types::DriverInfoRaw>();
            let q = super::super::super::query::handler_ob_query_info(Registers::new(
                42,
                fd as u64,
                crate::object::types::ObInfoClass::Drivers as u64,
                info_ptr,
                size as u64,
                0,
            ));
            test_eq!(q, size as u64);
            let mut info_bytes = [0u8; 128];
            test_true!(size <= info_bytes.len());
            crate::syscall::copy_from_user(&mut info_bytes[..size], info_ptr)
                .expect("read query info");
            let info = unsafe {
                core::ptr::read_unaligned(info_bytes.as_ptr() as *const crate::syscall::ob::types::DriverInfoRaw)
            };
            test_eq!(info.id, driver_id);
            let name_len = info.name.iter().position(|&b| b == 0).unwrap_or(8);
            test_eq!(&info.name[..name_len], DRIVER_NAME.as_bytes());
            Ok(fd)
        })?;

        // ObDestroy unloads the driver and closes the handle.
        let r = crate::syscall::syscall_dispatch(46, fd as u64, 0, 0, 0, 0);
        test_eq!(r, 0);
        test_true!(!crate::syscall::current_handle_entry(fd).is_open());
        test_true!(crate::drivers::driver_runtime::get_driver_by_name(DRIVER_NAME).is_none());
        test_eq!(
            crate::drivers::isolation::iter_isolated_regions().len(),
            regions_before
        );

        let _ = EVENT_BUS.unregister_handler(test_unload_ack_handler);
        remove_test_driver();
    });

    test_case!("ob_create_driver_handle_close_closes_only_the_fd", {
        write_test_driver();
        with_user_page(|user_base| -> Result<(), &'static str> {
            let r = create_driver_fd(user_base);
            test_true!((r as i64) > 0);
            let fd = r as u8;
            test_eq!(r, fd as u64);
            let entry = crate::syscall::current_handle_entry(fd);
            test_true!(entry.is_open());
            test_true!(crate::object::ob_lookup(entry.object_id).is_some());
            // SysClose (RAX 23) releases the handle/object reference.
            test_eq!(crate::syscall::syscall_dispatch(23, fd as u64, 0, 0, 0, 0), 0);
            test_true!(!crate::syscall::current_handle_entry(fd).is_open());
            test_true!(crate::object::ob_lookup(entry.object_id).is_none());
            // The loaded driver remains in the runtime until explicitly unloaded.
            test_true!(crate::drivers::driver_runtime::get_driver_by_name(DRIVER_NAME).is_some());
            Ok(())
        })?;
        // Clean up the still-loaded driver (forced: no unload ACK expected).
        test_true!(crate::syscall::unload_driver(DRIVER_NAME, true).is_ok());
        remove_test_driver();
    });
}
