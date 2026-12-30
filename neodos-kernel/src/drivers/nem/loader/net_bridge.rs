use core::sync::atomic::{AtomicU32, Ordering};
use alloc::boxed::Box;
use crate::net::nic::{NetworkInterface, nic_register, nic_unregister};
use crate::net::types::{MacAddr, Ipv4Addr};
use crate::log::LogSubsys;
static NEXT_NEM_NIC_ID: AtomicU32 = AtomicU32::new(0x8000_0000);
/// Cached link state reported by the driver for the currently active NEM NIC.
/// Set through `hst_set_network_link_state` (see `driver_link_up`), which only
/// reads a register and an atomic, so it is safe from both the netd poll path
/// and the `SetNicIp` syscall path.
static NEM_NIC_LINK_UP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn valid_callback_for_driver(ptr: *const u8, driver_id: u32) -> bool {
    crate::drivers::isolation::validate_driver_exec_ptr(ptr, driver_id)
}

fn valid_network_arg_ptr(ptr: *const u8, len: usize, driver_id: u32) -> bool {
    if len == 0 {
        return false;
    }
    if crate::drivers::isolation::validate_driver_local_ptr(ptr, len, driver_id, false).is_ok() {
        return true;
    }
    // Drivers may pass short-lived stack buffers during init (e.g. e1000 name/
    // MAC). Permit only the current thread's live stack window (bounded by
    // kernel_stack_top/16 KiB), never arbitrary kernel/user memory.
    let addr = ptr as u64;
    let Some(end) = addr.checked_add(len as u64) else { return false; };
    let rsp = unsafe { crate::hal::raw::raw_read_rsp() };
    let max_span = crate::scheduler::types::KERNEL_STACK_SIZE as u64;
    let mut stack_top = rsp.saturating_add(max_span);
    if crate::hal::safe::GsBase::read() != 0 {
        let cur = unsafe { crate::arch::x64::cpu_local::this_cpu_current_thread() };
        if !cur.is_null() {
            let top = unsafe { (*cur).kernel_stack_top };
            if top > rsp && top - rsp <= max_span {
                stack_top = top;
            }
        }
    }
    addr >= rsp && end <= stack_top
}

#[repr(C)]
pub struct NemNetworkDevice {
    device_id: u32,
    driver_id: u32,
    mac: MacAddr,
    ip: Ipv4Addr,
    name: [u8; 24],
    vendor_id: u16,
    device_pci_id: u16,
    description: [u8; 48],
    send_fn: unsafe extern "C" fn(u32, *const u8, u32) -> i32,
    poll_fn: unsafe extern "C" fn(u32, *mut u8, *mut u32) -> i32,
}

impl NetworkInterface for NemNetworkDevice {
    fn mac_address(&self) -> MacAddr { self.mac }
    fn name(&self) -> &str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(24);
        core::str::from_utf8(&self.name[..len]).unwrap_or("nem_nic")
    }
    fn description(&self) -> &str {
        let len = self.description.iter().position(|&b| b == 0).unwrap_or(48);
        core::str::from_utf8(&self.description[..len]).unwrap_or("")
    }
    fn ip_address(&self) -> Ipv4Addr { self.ip }
    fn set_ip_address(&mut self, ip: Ipv4Addr) { self.ip = ip; }
    fn vendor_id(&self) -> u16 { self.vendor_id }
    fn device_id(&self) -> u16 { self.device_pci_id }
    fn is_link_up(&self) -> bool { NEM_NIC_LINK_UP.load(Ordering::Acquire) }

    fn send_packet(&mut self, packet: &[u8]) -> Result<(), ()> {
        if !valid_callback_for_driver(self.send_fn as *const u8, self.driver_id) {
            return Err(());
        }
        let len = packet.len().min(2048) as u32;
        crate::net::counters::COUNTERS.tx_packets.fetch_add(1, Ordering::Relaxed);
        crate::net::counters::COUNTERS.tx_bytes.fetch_add(len as u64, Ordering::Relaxed);
        let prev = crate::drivers::nem::driver::current_driver_id();
        unsafe { crate::drivers::nem::driver::set_current_driver(self.driver_id); }
        let rc = unsafe { (self.send_fn)(self.device_id, packet.as_ptr(), len) };
        unsafe { crate::drivers::nem::driver::set_current_driver(prev); }
        if rc == 0 { Ok(()) } else { Err(()) }
    }

    fn poll_packet(&mut self, buf: &mut [u8]) -> Option<usize> {
        if !valid_callback_for_driver(self.poll_fn as *const u8, self.driver_id) {
            return None;
        }
        let mut len: u32 = buf.len() as u32;
        let prev = crate::drivers::nem::driver::current_driver_id();
        unsafe { crate::drivers::nem::driver::set_current_driver(self.driver_id); }
        let rc = unsafe { (self.poll_fn)(self.device_id, buf.as_mut_ptr(), &mut len as *mut u32) };
        unsafe { crate::drivers::nem::driver::set_current_driver(prev); }
        if rc == 0 { poll_len_within(buf.len(), len) } else { None }
    }
}

/// Validate the length reported by a driver `poll` against the caller's
/// capacity. A buggy driver must never make the kernel read past its buffer
/// (#821).
pub(crate) fn poll_len_within(capacity: usize, reported: u32) -> Option<usize> {
    let len = reported as usize;
    if len > 0 && len <= capacity { Some(len) } else { None }
}

fn check_net_cap() -> bool {
    super::hst::check_cap(crate::drivers::nem::management::caps::CAP_MMIO)
}

#[no_mangle]
pub unsafe extern "C" fn hst_register_network_device(
    name: *const u8, name_len: u32,
    mac_addr: *const u8,
    vendor_id: u32,
    device_id: u32,
    desc: *const u8,
    desc_len: u32,
    send_fn: unsafe extern "C" fn(u32, *const u8, u32) -> i32,
    poll_fn: unsafe extern "C" fn(u32, *mut u8, *mut u32) -> i32,
) -> i32 {
    let driver_id = crate::drivers::nem::driver::current_driver_id();
    if driver_id == 0 { return -1; }
    if !check_net_cap() { return -1; }
    if !valid_callback_for_driver(send_fn as *const u8, driver_id)
        || !valid_callback_for_driver(poll_fn as *const u8, driver_id)
    {
        kerror!(LogSubsys::Isolation, "DENIED: hst_register_network_device invalid callback from driver {}", driver_id);
        return -1;
    }
    let name_read = (name_len as usize).min(23);
    let desc_read = (desc_len as usize).min(47);
    if !valid_network_arg_ptr(name, name_read, driver_id)
        || !valid_network_arg_ptr(mac_addr, 6, driver_id)
        || (desc_read > 0 && !valid_network_arg_ptr(desc, desc_read, driver_id))
    {
        kerror!(LogSubsys::Isolation, "DENIED: hst_register_network_device invalid pointer from driver {}", driver_id);
        return -1;
    }

    let name_slice = unsafe { core::slice::from_raw_parts(name, name_read) };
    let mac_slice = unsafe { core::slice::from_raw_parts(mac_addr, 6) };
    let desc_slice = if desc_read > 0 {
        unsafe { core::slice::from_raw_parts(desc, desc_read) }
    } else {
        &[]
    };
    let mut mac = [0u8; 6];
    mac.copy_from_slice(&mac_slice[..6]);

    let mut name_buf = [0u8; 24];
    let len = (name_len as usize).min(23);
    name_buf[..len].copy_from_slice(&name_slice[..len]);

    let mut desc_buf = [0u8; 48];
    let dlen = desc_slice.len().min(47);
    if dlen > 0 {
        desc_buf[..dlen].copy_from_slice(&desc_slice[..dlen]);
    }

    let inner_device_id = NEXT_NEM_NIC_ID.fetch_add(1, Ordering::Relaxed);

    let nic = NemNetworkDevice {
        device_id: inner_device_id,
        driver_id,
        mac: MacAddr(mac),
        ip: Ipv4Addr::unspecified(),
        name: name_buf,
        vendor_id: vendor_id as u16,
        device_pci_id: device_id as u16,
        description: desc_buf,
        send_fn,
        poll_fn,
    };

    crate::serial_println!(
        "[NET] NEM callbacks: send=0x{:x} poll=0x{:x}",
        send_fn as usize, poll_fn as usize);

    match nic_register(Box::new(nic)) {
        Some(nic_id) => {
            crate::drivers::hotreload::track_resource(
                driver_id,
                crate::drivers::hotreload::ResourceType::NetworkDevice,
                nic_id,
            );
            kinfo!(LogSubsys::Net, "Registered NEM NIC {} as id {}", inner_device_id, nic_id);
            nic_id as i32
        }
        None => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn hst_unregister_network_device(nic_id: i32) -> i32 {
    if !check_net_cap() { return -1; }
    if nic_id < 0 { return -1; }
    let driver_id = crate::drivers::nem::driver::current_driver_id();
    if driver_id != 0 {
        let owned = crate::drivers::hotreload::RESOURCE_REGISTRY.lock()
            .resources_for(driver_id)
            .iter()
            .any(|r| r.resource_type == crate::drivers::hotreload::ResourceType::NetworkDevice
                && r.resource_id == nic_id as u32);
        if !owned {
            return -1;
        }
        // Unregister the NIC first: an external driver unload that observes
        // the resource record will wait on any in-flight callback. Then drop
        // the record; unload still performs the global callback barrier.
        NEM_NIC_LINK_UP.store(false, Ordering::Release);
        nic_unregister(nic_id as u32);
        crate::drivers::hotreload::untrack_resource(
            driver_id,
            crate::drivers::hotreload::ResourceType::NetworkDevice,
            nic_id as u32,
        );
    } else {
        NEM_NIC_LINK_UP.store(false, Ordering::Release);
        nic_unregister(nic_id as u32);
    }
    kinfo!(LogSubsys::Net, "Unregistered NEM NIC id={}", nic_id);
    0
}

/// Store the driver-reported link state for NEM NICs.
///
/// The e1000 driver calls this from `driver_link_up`, which is reachable both
/// from `network_poll_all` (netd, no locks held) and from the `SetNicIp`
/// syscall path (which calls `arp::send_gratuitous_arp` while holding
/// `NIC_REGISTRY`). Only an atomic store happens here, so it never takes a lock
/// and cannot deadlock with `NIC_REGISTRY`.
#[no_mangle]
pub extern "C" fn hst_set_network_link_state(link_up: u32) {
    if !check_net_cap() { return; }
    let driver_id = crate::drivers::nem::driver::current_driver_id();
    if driver_id != 0 {
        let owns_nic = crate::drivers::hotreload::RESOURCE_REGISTRY.lock()
            .resources_for(driver_id)
            .iter()
            .any(|r| r.resource_type == crate::drivers::hotreload::ResourceType::NetworkDevice);
        if !owns_nic {
            return;
        }
    }
    NEM_NIC_LINK_UP.store(link_up != 0, Ordering::Release);
}

#[path = "net_bridge_tests.rs"]
mod tests;
pub use tests::register_net_bridge_tests;
