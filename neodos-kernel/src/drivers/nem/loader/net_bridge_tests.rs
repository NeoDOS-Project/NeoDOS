//! Regression tests for HST network export capability/pointer/ownership
//! enforcement (#1007).

use super::*;
use crate::drivers::driver_runtime;
use crate::drivers::hotreload::{ResourceType, RESOURCE_REGISTRY};

unsafe extern "C" fn dummy_send(_id: u32, _data: *const u8, _len: u32) -> i32 { 0 }

struct TestDriver {
    id: u32,
    base: u64,
    buf: u64,
}

impl TestDriver {
    fn new(name: &str, category: crate::nem::DriverCategory) -> Self {
        let id = driver_runtime::register_driver_ext(
            name,
            crate::nem::NemDriverType::Null,
            1, 0, 1, 1, 1,
            category,
        ).expect("register test driver");
        let base = crate::drivers::isolation::allocate_driver_slot(id, 0x4000).expect("slot");
        assert!(crate::drivers::isolation::set_driver_layout_at(
            base, 0x1000, 0x1000, 0x2000, 0,
        ));
        let buf = base + 0x2000;
        assert!(crate::drivers::isolation::alloc_isolated_page(buf, 0x2).is_some());
        unsafe {
            core::ptr::write_bytes(buf as *mut u8, 0, 0x1000);
        }
        TestDriver { id, base, buf }
    }

    fn source(&self) -> u32 {
        self.id
    }

    fn name_ptr(&self) -> *const u8 { (self.buf + 0x10) as *const u8 }
    fn mac_ptr(&self) -> *const u8 { (self.buf + 0x40) as *const u8 }
    fn desc_ptr(&self) -> *const u8 { (self.buf + 0x80) as *const u8 }

    fn prepare_args(&self) {
        unsafe {
            core::ptr::copy_nonoverlapping(b"TESTNIC\0".as_ptr(), self.name_ptr() as *mut u8, 8);
            core::ptr::copy_nonoverlapping([0x02u8, 0, 0, 0, 0, 1].as_ptr(), self.mac_ptr() as *mut u8, 6);
            core::ptr::copy_nonoverlapping(b"testdesc\0".as_ptr(), self.desc_ptr() as *mut u8, 9);
        }
    }

    // Callback pointers must lie inside the driver's executable text region;
    // the tests only validate/register, they never invoke them.
    fn send_cb(&self) -> unsafe extern "C" fn(u32, *const u8, u32) -> i32 {
        unsafe { core::mem::transmute(self.base as usize) }
    }
    fn poll_cb(&self) -> unsafe extern "C" fn(u32, *mut u8, *mut u32) -> i32 {
        unsafe { core::mem::transmute((self.base + 0x10) as usize) }
    }

    fn activate(&self) {
        unsafe { crate::drivers::nem::driver::set_current_driver(self.id); }
    }
}

impl Drop for TestDriver {
    fn drop(&mut self) {
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        let _ = crate::drivers::isolation::free_driver_slot_at(self.base);
        driver_runtime::DRIVER_RUNTIME.lock().remove(self.id);
    }
}

pub fn register_net_bridge_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    test_case!("net_bridge_denies_missing_capability", {
        let drv = TestDriver::new("NETCAP", crate::nem::DriverCategory::Demand);
        drv.prepare_args();
        drv.activate();
        NEM_NIC_LINK_UP.store(false, Ordering::Release);

        let rc = unsafe {
            hst_register_network_device(
                drv.name_ptr(), 7,
                drv.mac_ptr(), 0x1234, 0x5678,
                drv.desc_ptr(), 8,
                drv.send_cb(), drv.poll_cb(),
            )
        };
        test_eq!(rc, -1);
        test_eq!(unsafe { hst_unregister_network_device(0) }, -1);
        hst_set_network_link_state(1);
        test_true!(!NEM_NIC_LINK_UP.load(Ordering::Acquire));
        test_eq!(RESOURCE_REGISTRY.lock().resources_for(drv.source()).len(), 0);
    });

    test_case!("net_bridge_rejects_kernel_pointer", {
        use crate::nem::DriverCategory;
        let drv = TestDriver::new("NETPTR", DriverCategory::System);
        drv.prepare_args();
        drv.activate();
        static KERNEL_SECRET: [u8; 16] = *b"KERNEL-SECRET!!\0";
        let bad_ptrs = [
            KERNEL_SECRET.as_ptr(),
            0x0240_0000usize as *const u8,
        ];
        for bad in bad_ptrs {
            let rc = unsafe {
                hst_register_network_device(
                    drv.name_ptr(), 7,
                    drv.mac_ptr(), 0x1234, 0x5678,
                    bad, 15,
                    drv.send_cb(), drv.poll_cb(),
                )
            };
            test_eq!(rc, -1);
        }
        // Invalid callback pointer is also rejected.
        let rc = unsafe {
            hst_register_network_device(
                drv.name_ptr(), 7,
                drv.mac_ptr(), 0x1234, 0x5678,
                drv.desc_ptr(), 8,
                dummy_send, drv.poll_cb(),
            )
        };
        test_eq!(rc, -1);
        test_eq!(RESOURCE_REGISTRY.lock().resources_for(drv.source()).len(), 0);
    });

    test_case!("net_bridge_cross_driver_unregister_and_link_state_denied", {
        use crate::nem::DriverCategory;
        let a = TestDriver::new("NETA", DriverCategory::System);
        let b = TestDriver::new("NETB", DriverCategory::System);
        a.prepare_args();
        b.prepare_args();

        a.activate();
        let nic_id = unsafe {
            hst_register_network_device(
                a.name_ptr(), 7,
                a.mac_ptr(), 0x1234, 0x5678,
                a.desc_ptr(), 8,
                a.send_cb(), a.poll_cb(),
            )
        };
        test_true!(nic_id >= 0);
        let owned = RESOURCE_REGISTRY.lock().resources_for(a.source());
        test_true!(owned.iter().any(|r| {
            r.resource_type == ResourceType::NetworkDevice && r.resource_id == nic_id as u32
        }));
        hst_set_network_link_state(1);
        test_true!(NEM_NIC_LINK_UP.load(Ordering::Acquire));

        // A different driver cannot unregister A's NIC or change its link state.
        b.activate();
        test_eq!(unsafe { hst_unregister_network_device(nic_id) }, -1);
        hst_set_network_link_state(0);
        test_true!(NEM_NIC_LINK_UP.load(Ordering::Acquire));
        let owned = RESOURCE_REGISTRY.lock().resources_for(a.source());
        test_true!(owned.iter().any(|r| {
            r.resource_type == ResourceType::NetworkDevice && r.resource_id == nic_id as u32
        }));

        // The owner can clear the link state and unregister.
        a.activate();
        hst_set_network_link_state(0);
        test_true!(!NEM_NIC_LINK_UP.load(Ordering::Acquire));
        test_eq!(unsafe { hst_unregister_network_device(nic_id) }, 0);
        test_true!(!RESOURCE_REGISTRY.lock().resources_for(a.source()).iter().any(|r| {
            r.resource_type == ResourceType::NetworkDevice && r.resource_id == nic_id as u32
        }));
    });
}
