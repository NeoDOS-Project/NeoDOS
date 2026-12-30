//! Regression tests for Cm syscall buffer bounds (#1015).

use super::super::cm::{
    enum_name_len, handler_cm_enum_key, handler_cm_enum_value, write_enum_name,
};
use super::super::{copy_from_user, copy_to_user, err_to_u64, Registers, SyscallError};

struct UserRoot {
    root: u64,
    saved: (u64, Option<u8>, u64, u64),
}

impl UserRoot {
    fn install() -> Self {
        use crate::arch::x64::{paging, vmm};
        let root = paging::create_address_space().expect("create test root");
        paging::map_fresh_user_page_in_root(root, paging::USER_BASE, 0x6)
            .expect("map test user page");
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
        UserRoot { root, saved }
    }
}

impl Drop for UserRoot {
    fn drop(&mut self) {
        use crate::arch::x64::{paging, vmm};
        vmm::install_root(paging::kernel_pml4());
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(ep) = lock.find_eprocess_mut(0) {
                ep.address_space.root = self.saved.0;
                ep.user_slot = self.saved.1;
                ep.heap_base = self.saved.2;
                ep.heap_break = self.saved.3;
            }
        });
        let _ = paging::destroy_address_space(self.root);
    }
}

struct MountGuard(&'static str);

impl Drop for MountGuard {
    fn drop(&mut self) {
        let mut cm = crate::cm::CM_MANAGER.lock();
        let _ = cm.unmount(self.0);
    }
}

struct HandleGuard(u8);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        let mut entry = crate::syscall::take_current_handle(self.0);
        if entry.is_open() {
            entry.close();
        }
    }
}

pub fn register_cm_syscall_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    test_case!("cm_enum_writer_short_buffer_preserves_canary", {
        test_eq!(enum_name_len("Alpha"), 6);
        let mut buf = [0xAAu8; 8];
        test_eq!(
            write_enum_name("Alpha", &mut buf[..5]),
            Err(SyscallError::Inval)
        );
        test_true!(buf.iter().all(|&b| b == 0xAA));
        test_eq!(write_enum_name("Alpha", &mut buf[..6]), Ok(6));
        test_eq!(&buf[..6], b"Alpha\0");
        test_eq!(buf[6], 0xAA);
        test_eq!(write_enum_name("Alpha", &mut buf), Ok(6));
    });

    test_case!("cm_enum_syscalls_enforce_buf_len_with_canaries", {
        use crate::arch::x64::paging;
        use crate::cm::hive::{Hive, REG_DWORD};
        use crate::cm::manager::encode_cell;
        use crate::cm::CM_MANAGER;
        use crate::handle::{alloc_handle, HandleEntry};
        use crate::object::{ob_create_object, ObType};

        const MOUNT: &str = "\\Registry\\__TestEnumBufLen";
        let mut hive = Hive::new("EnumBufLen");
        let root = hive.root_cell();
        hive.create_key(root, "Alpha").unwrap();
        hive.set_value(root, "ValName", REG_DWORD, &1u32.to_le_bytes())
            .unwrap();

        let hive_id = {
            let mut cm = CM_MANAGER.lock();
            cm.mount("EnumBufLen", MOUNT, hive, 0).expect("mount test hive")
        };
        let _mount = MountGuard(MOUNT);

        let ob_id = ob_create_object(
            ObType::Key,
            "EnumBufLenObj",
            encode_cell(hive_id, 0),
            0,
            None,
        )
        .expect("create key object");
        let fd = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let ep = lock.current_eprocess_mut()?;
            alloc_handle(&mut ep.handle_table, HandleEntry::ob_object(ob_id, 1))
        })
        .expect("allocate handle");
        let _handle = HandleGuard(fd);

        let _user = UserRoot::install();
        let ptr = paging::USER_BASE;
        let initial = [0xAAu8; 16];
        copy_to_user(ptr, &initial).unwrap();

        let mut read_back = [0u8; 16];
        let read = |buf: &mut [u8; 16]| {
            copy_from_user(buf, ptr).unwrap();
        };

        // Short buffer: rejected and canary bytes untouched.
        let r = handler_cm_enum_key(Registers::new(54, fd as u64, 0, ptr, 5, 0));
        test_eq!(r, err_to_u64(SyscallError::Inval));
        read(&mut read_back);
        test_true!(read_back.iter().all(|&b| b == 0xAA));

        // Exact length for "Alpha\0": succeeds without overwriting canary.
        let r = handler_cm_enum_key(Registers::new(54, fd as u64, 0, ptr, 6, 0));
        test_eq!(r, 6);
        read(&mut read_back);
        test_eq!(&read_back[..6], b"Alpha\0");
        test_true!(read_back[6..].iter().all(|&b| b == 0xAA));

        // Index past the end still returns 0.
        let r = handler_cm_enum_key(Registers::new(54, fd as u64, 1, ptr, 6, 0));
        test_eq!(r, 0);

        // Same contract for enum_value.
        copy_to_user(ptr, &initial).unwrap();
        let r = handler_cm_enum_value(Registers::new(55, fd as u64, 0, ptr, 7, 0));
        test_eq!(r, err_to_u64(SyscallError::Inval));
        read(&mut read_back);
        test_true!(read_back.iter().all(|&b| b == 0xAA));

        let r = handler_cm_enum_value(Registers::new(55, fd as u64, 0, ptr, 8, 0));
        test_eq!(r, 8);
        read(&mut read_back);
        test_eq!(&read_back[..8], b"ValName\0");
        test_true!(read_back[8..].iter().all(|&b| b == 0xAA));

        // Null user buffer is rejected before any dereference.
        let r = handler_cm_enum_key(Registers::new(54, fd as u64, 0, 0, 6, 0));
        test_eq!(r, err_to_u64(SyscallError::Fault));
    });
}
