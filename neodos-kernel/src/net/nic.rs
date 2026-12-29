use super::types::{MacAddr, Ipv4Addr, MAX_NICS};
use spin::Mutex;
use lazy_static::lazy_static;
use alloc::boxed::Box;

pub trait NetworkInterface: Send + Sync {
    fn mac_address(&self) -> MacAddr;
    fn name(&self) -> &str;
    fn send_packet(&mut self, packet: &[u8]) -> Result<(), ()>;
    fn poll_packet(&mut self, buf: &mut [u8]) -> Option<usize>;
    fn set_ip_address(&mut self, ip: Ipv4Addr);
    fn ip_address(&self) -> Ipv4Addr;
    fn subnet_mask(&self) -> Ipv4Addr { Ipv4Addr::new([255, 255, 255, 0]) }
    /// Driver-level gateway getter. The runtime source of truth is
    /// `NicSlot::gateway` (used by [`NicRegistry::next_hop_ip`]); the default is
    /// unset and must not be a hidden `10.0.1.1`.
    fn gateway(&self) -> Ipv4Addr { Ipv4Addr::unspecified() }
    fn is_link_up(&self) -> bool { true }
    fn mtu(&self) -> usize { 1500 }
    fn vendor_id(&self) -> u16 { 0 }
    fn device_id(&self) -> u16 { 0 }
    fn description(&self) -> &str { self.name() }
}

fn current_cpu_id() -> u32 {
    if crate::hal::safe::GsBase::read() == 0 { return u32::MAX; }
    unsafe { crate::arch::x64::cpu_local::this_cpu_id() }
}

struct PreemptPin;
impl PreemptPin {
    fn new() -> Self {
        crate::scheduler::preempt_disable();
        Self
    }
}
impl Drop for PreemptPin {
    fn drop(&mut self) {
        crate::scheduler::preempt_enable();
    }
}

struct NicSlot {
    interface: Option<Box<dyn NetworkInterface>>,
    /// True while a send/poll callback has temporarily removed `interface`
    /// from the registry so the callback runs without NIC_REGISTRY held.
    callback_active: bool,
    /// Set when unregister() arrives during callback_active; restore drops the
    /// interface instead of putting it back.
    callback_cancelled: bool,
    /// CPU that borrowed the interface for callback_active.
    callback_cpu: u32,
    ip: Ipv4Addr,
    mask: Ipv4Addr,
    gateway: Ipv4Addr,
    mac: MacAddr,
    name: [u8; 16],
    description: [u8; 48],
    vendor_id: u16,
    device_id: u16,
    /// Last link state polled by [`NicRegistry::poll_link_state`]. The
    /// `NicInfo` query and `netapplier` edge detection read this, so a missing NIC
    /// (interface `None`) can still report the last known state.
    link_up: bool,
}

pub struct NicRegistry {
    nics: [NicSlot; MAX_NICS],
    next_id: u32,
    active_count: usize,
}

impl NicRegistry {
    pub const fn new() -> Self {
        const EMPTY: NicSlot = NicSlot {
            interface: None,
            callback_active: false,
            callback_cancelled: false,
            callback_cpu: u32::MAX,
            ip: Ipv4Addr::new([0; 4]),
            mask: Ipv4Addr::new([0; 4]),
            gateway: Ipv4Addr::new([0; 4]),
            mac: MacAddr::new([0; 6]),
            name: [0u8; 16],
            description: [0u8; 48],
            vendor_id: 0,
            device_id: 0,
            link_up: false,
        };
        NicRegistry {
            nics: [EMPTY; MAX_NICS],
            next_id: 0,
            active_count: 0,
        }
    }

    pub fn register(&mut self, interface: Box<dyn NetworkInterface>) -> Option<u32> {
        for i in 0..MAX_NICS {
            if self.nics[i].interface.is_none() && !self.nics[i].callback_active {
                let mac = interface.mac_address();
                let vendor = interface.vendor_id();
                let device = interface.device_id();
                let name_str = interface.name();
                let desc_str = interface.description();
                let mut name = [0u8; 16];
                let name_len = name_str.as_bytes().len().min(16);
                name[..name_len].copy_from_slice(&name_str.as_bytes()[..name_len]);
                let mut description = [0u8; 48];
                let desc_len = desc_str.as_bytes().len().min(48);
                description[..desc_len].copy_from_slice(&desc_str.as_bytes()[..desc_len]);
                // Report the driver's real link state at registration, but do not
                // call back into a driver that is still loading. NEM drivers are
                // registered before their link query is available; the netd poll
                // (`poll_link_state`) refreshes this. Default to link-down so a
                // not-yet-ready NIC is never advertised as usable.
                let link_up = false;
                self.nics[i] = NicSlot {
                    interface: Some(interface),
                    callback_active: false,
                    callback_cancelled: false,
                    callback_cpu: u32::MAX,
                    ip: Ipv4Addr::unspecified(),
                    mask: Ipv4Addr::new([255, 255, 255, 0]),
                    gateway: Ipv4Addr::unspecified(),
                    mac,
                    name,
                    description,
                    vendor_id: vendor,
                    device_id: device,
                    link_up,
                };
                self.active_count += 1;
                return Some(i as u32);
            }
        }
        None
    }

    /// Refresh `link_up` for every slot from its interface.
    pub fn poll_link_state(&mut self) {
        for i in 0..MAX_NICS {
            if let Some(ref nic) = self.nics[i].interface {
                self.nics[i].link_up = nic.is_link_up();
            }
        }
    }

    pub fn slot_present(&self, id: u32) -> bool {
        if (id as usize) >= MAX_NICS { return false; }
        let slot = &self.nics[id as usize];
        slot.interface.is_some() || (slot.callback_active && !slot.callback_cancelled)
    }

    pub fn get_mac(&self, id: u32) -> Option<MacAddr> {
        if self.slot_present(id) { Some(self.nics[id as usize].mac) } else { None }
    }

    pub fn get_vendor_id(&self, id: u32) -> Option<u16> {
        if self.slot_present(id) { Some(self.nics[id as usize].vendor_id) } else { None }
    }

    pub fn get_device_id(&self, id: u32) -> Option<u16> {
        if self.slot_present(id) { Some(self.nics[id as usize].device_id) } else { None }
    }

    pub fn get_name(&self, id: u32) -> Option<[u8; 16]> {
        if self.slot_present(id) { Some(self.nics[id as usize].name) } else { None }
    }

    pub fn get_description(&self, id: u32) -> Option<[u8; 48]> {
        if self.slot_present(id) { Some(self.nics[id as usize].description) } else { None }
    }

    pub fn link_up(&self, id: u32) -> bool {
        if (id as usize) < MAX_NICS {
            self.nics[id as usize].link_up
        } else {
            false
        }
    }

    pub fn default_link_up(&self) -> bool {
        match self.default_nic_id() {
            Some(id) => self.link_up(id),
            None => false,
        }
    }

    pub fn unregister(&mut self, id: u32) {
        if (id as usize) >= MAX_NICS { return; }
        let slot = &mut self.nics[id as usize];
        if slot.interface.is_some() {
            slot.interface = None;
            self.active_count = self.active_count.saturating_sub(1);
        } else if slot.callback_active && !slot.callback_cancelled {
            // Callback owns the interface box; mark tombstone so restore drops it.
            slot.callback_cancelled = true;
            self.active_count = self.active_count.saturating_sub(1);
        }
    }

    /// Temporarily take a NIC interface out of the registry so its callback can
    /// run without holding NIC_REGISTRY (reentrant unregister/send safe).
    pub fn take_for_callback(&mut self, id: u32) -> Option<Box<dyn NetworkInterface>> {
        if (id as usize) >= MAX_NICS { return None; }
        let slot = &mut self.nics[id as usize];
        if slot.callback_active { return None; }
        let nic = slot.interface.take()?;
        slot.callback_active = true;
        slot.callback_cancelled = false;
        slot.callback_cpu = current_cpu_id();
        Some(nic)
    }

    /// Put back (or drop if unregistered during the callback) a callback-taken NIC.
    pub fn restore_after_callback(&mut self, id: u32, nic: Box<dyn NetworkInterface>) {
        if (id as usize) >= MAX_NICS {
            drop(nic);
            return;
        }
        let slot = &mut self.nics[id as usize];
        if !slot.callback_active {
            drop(nic);
            return;
        }
        slot.callback_active = false;
        if !slot.callback_cancelled && slot.interface.is_none() {
            slot.interface = Some(nic);
        } else {
            drop(nic);
        }
        slot.callback_cancelled = false;
    }

    pub fn callback_ids(&self) -> alloc::vec::Vec<u32> {
        let mut out = alloc::vec::Vec::new();
        for i in 0..MAX_NICS {
            if self.nics[i].interface.is_some() && !self.nics[i].callback_active {
                out.push(i as u32);
            }
        }
        out
    }

    pub fn count(&self) -> usize { self.active_count }

    pub fn get_ip(&self, id: u32) -> Option<Ipv4Addr> {
        if self.slot_present(id) {
            return Some(self.nics[id as usize].ip);
        }
        None
    }

    pub fn set_ip(&mut self, id: u32, ip: Ipv4Addr) {
        if (id as usize) < MAX_NICS {
            if let Some(ref mut nic) = self.nics[id as usize].interface {
                nic.set_ip_address(ip);
                self.nics[id as usize].ip = ip;
            }
        }
    }

    pub fn get_mask(&self, id: u32) -> Option<Ipv4Addr> {
        if self.slot_present(id) {
            return Some(self.nics[id as usize].mask);
        }
        None
    }

    pub fn set_mask(&mut self, id: u32, mask: Ipv4Addr) {
        if self.slot_present(id) {
            self.nics[id as usize].mask = mask;
        }
    }

    pub fn get_gateway(&self, id: u32) -> Option<Ipv4Addr> {
        if self.slot_present(id) {
            return Some(self.nics[id as usize].gateway);
        }
        None
    }

    pub fn set_gateway(&mut self, id: u32, gateway: Ipv4Addr) {
        if self.slot_present(id) {
            self.nics[id as usize].gateway = gateway;
        }
    }

    /// IPv4 next hop for `dest_ip` on a specific NIC (#317):
    /// - on-link                     -> `dest_ip`
    /// - off-link with a gateway     -> configured gateway
    /// - off-link with gateway unset -> `None` (no valid next hop)
    /// - broadcast                   -> `dest_ip`
    pub fn next_hop_ip_for(&self, nic_id: u32, dest_ip: Ipv4Addr) -> Option<Ipv4Addr> {
        if (nic_id as usize) >= MAX_NICS {
            return None;
        }
        let slot = &self.nics[nic_id as usize];
        if !self.slot_present(nic_id) {
            return None;
        }
        if dest_ip.is_broadcast() {
            return Some(dest_ip);
        }
        let same_subnet = (dest_ip.to_u32() & slot.mask.to_u32())
            == (slot.ip.to_u32() & slot.mask.to_u32());
        if same_subnet {
            Some(dest_ip)
        } else if slot.gateway.is_unspecified() {
            None
        } else {
            Some(slot.gateway)
        }
    }

    /// IPv4 next hop for `dest_ip` on the default NIC.
    pub fn next_hop_ip(&self, dest_ip: Ipv4Addr) -> Option<Ipv4Addr> {
        let id = self.default_nic_id()?;
        self.next_hop_ip_for(id, dest_ip)
    }

    pub fn default_nic_id(&self) -> Option<u32> {
        // Return the LAST registered NIC (prefers most recently registered NIC)
        for i in (0..MAX_NICS).rev() {
            if self.nics[i].interface.is_some()
                || (self.nics[i].callback_active && !self.nics[i].callback_cancelled)
            {
                return Some(i as u32);
            }
        }
        None
    }
}

lazy_static! {
    pub static ref NIC_REGISTRY: Mutex<NicRegistry> = Mutex::new(NicRegistry::new());
}

/// Preemption-safe handle to [`NIC_REGISTRY`].
///
/// The registry spin lock is not IRQ-safe, so a thread that holds it must not
/// be descheduled: netpump acquires the registry with preemption disabled, and
/// if a holder were preempted the pump would spin on the lock while unable to
/// yield, wedging a single-CPU boot (#902, TCP loopback probe). Every registry
/// acquisition therefore pins the current thread until the guard is dropped.
pub struct NicRegistryGuard {
    guard: Option<spin::MutexGuard<'static, NicRegistry, spin::Spin>>,
}

impl core::ops::Deref for NicRegistryGuard {
    type Target = NicRegistry;
    fn deref(&self) -> &NicRegistry {
        self.guard.as_deref().expect("registry guard released")
    }
}

impl core::ops::DerefMut for NicRegistryGuard {
    fn deref_mut(&mut self) -> &mut NicRegistry {
        self.guard.as_deref_mut().expect("registry guard released")
    }
}

impl Drop for NicRegistryGuard {
    fn drop(&mut self) {
        // Release the spin lock before re-enabling preemption so a waiter on
        // another CPU can take it while this CPU is still pinned.
        drop(self.guard.take());
        crate::scheduler::preempt_enable();
    }
}

/// Acquire [`NIC_REGISTRY`] with preemption disabled for the guard's lifetime.
pub fn nic_registry() -> NicRegistryGuard {
    crate::scheduler::preempt_disable();
    let guard = NIC_REGISTRY.lock();
    NicRegistryGuard { guard: Some(guard) }
}

pub fn nic_register(interface: Box<dyn NetworkInterface>) -> Option<u32> {
    nic_registry().register(interface)
}

pub fn nic_unregister(id: u32) {
    let (active, owner_cpu) = {
        let mut reg = nic_registry();
        let active = (id as usize) < MAX_NICS && reg.nics[id as usize].callback_active;
        let owner = if active { reg.nics[id as usize].callback_cpu } else { u32::MAX };
        reg.unregister(id);
        (active, owner)
    };
    // External unload must wait for an in-flight callback on another CPU to
    // finish before driver code can be freed. Self-unregister from inside the
    // callback returns immediately (the callback itself is about to return).
    if active && owner_cpu != current_cpu_id() {
        loop {
            let still_active = {
                let reg = nic_registry();
                (id as usize) < MAX_NICS && reg.nics[id as usize].callback_active
            };
            if !still_active { break; }
            core::hint::spin_loop();
        }
    }
}

/// Wait until no NIC callback is active on another CPU. Returns false when
/// the current CPU itself is inside a NIC callback (waiting would self-deadlock).
/// Driver unload calls this before freeing code so an untracked/self-unregistered
/// NIC cannot leave an in-flight callback executing unmapped driver memory.
pub fn nic_wait_for_callbacks() -> bool {
    loop {
        let mut other_active = false;
        {
            let reg = nic_registry();
            for slot in reg.nics.iter() {
                if slot.callback_active {
                    if slot.callback_cpu == current_cpu_id() {
                        return false;
                    }
                    other_active = true;
                }
            }
        }
        if !other_active {
            return true;
        }
        core::hint::spin_loop();
    }
}

/// Poll the driver-reported link state of every registered NIC and store it in
/// the registry.
///
/// Called from `network_poll_all` (netd) — the one place allowed to invoke the
/// driver's `is_link_up` without holding `NIC_REGISTRY`. Lock order is
/// `NIC_REGISTRY → driver (no locks)`; the driver must not take the registry
/// lock from `is_link_up`. This is what keeps the `NicInfo` link state and
/// `netapplier`'s link-up edge detection live even though the NEM bridge bootstrap
/// object has no pollable vtable at registration time.
pub fn nic_poll_link_state() {
    let mut reg = nic_registry();
    for i in 0..MAX_NICS {
        if let Some(ref nic) = reg.nics[i].interface {
            let up = nic.is_link_up();
            reg.nics[i].link_up = up;
        }
    }
}

/// Cached link state of a NIC as last polled by [`nic_poll_link_state`].
pub fn nic_is_link_up(id: u32) -> bool {
    nic_registry().link_up(id)
}

/// Link state of the default NIC as last polled by [`nic_poll_link_state`].
pub fn nic_default_link_up() -> bool {
    nic_registry().default_link_up()
}

pub fn nic_send_packet(nic_id: u32, packet: &[u8]) -> Result<(), ()> {
    // Keep the CPU pinned across the driver callback: NEM publishes the
    // per-CPU active driver id while send/poll runs, and callback ownership
    // must not migrate to another thread/CPU mid-send.
    let _preempt = PreemptPin::new();
    let mut nic = loop {
        let mut reg = nic_registry();
        if !reg.slot_present(nic_id) {
            return Err(());
        }
        if (nic_id as usize) < MAX_NICS && reg.nics[nic_id as usize].callback_active {
            if reg.nics[nic_id as usize].callback_cpu == current_cpu_id() {
                return Err(());
            }
            drop(reg);
            core::hint::spin_loop();
            continue;
        }
        match reg.take_for_callback(nic_id) {
            Some(nic) => break nic,
            None => { drop(reg); core::hint::spin_loop(); }
        }
    };
    let r = nic.send_packet(packet);
    nic_registry().restore_after_callback(nic_id, nic);
    // Per-interface accounting (#373); unknown ids are never counted.
    if let Some(slot) = crate::net::counters::stats_slot_for_nic(nic_id) {
        match r {
            Ok(()) => crate::net::counters::note_tx(slot, packet.len()),
            Err(()) => crate::net::counters::note_tx_err(slot),
        }
    }
    r
}

pub fn nic_count() -> usize {
    nic_registry().count()
}

pub fn nic_get_vendor_id(nic_id: u32) -> Option<u16> {
    nic_registry().get_vendor_id(nic_id)
}

pub fn nic_get_device_id(nic_id: u32) -> Option<u16> {
    nic_registry().get_device_id(nic_id)
}

pub fn nic_get_name(nic_id: u32) -> Option<[u8; 16]> {
    nic_registry().get_name(nic_id)
}

pub fn nic_get_description(nic_id: u32) -> Option<[u8; 48]> {
    nic_registry().get_description(nic_id)
}

pub fn nic_get_ip(nic_id: u32) -> Option<Ipv4Addr> {
    nic_registry().get_ip(nic_id)
}

pub fn nic_set_ip(nic_id: u32, ip: Ipv4Addr) {
    // No cross-slot propagation: each NIC owns its address (multi-NIC).
    // Registry-per-interface + per-iface apply are the source of truth.
    let send_gratuitous = !ip.is_unspecified();
    // The driver callback borrows the interface outside the registry lock.
    // Wait for that callback (unless re-entered from it) before applying.
    loop {
        let mut reg = nic_registry();
        if (nic_id as usize) < MAX_NICS && reg.nics[nic_id as usize].callback_active {
            if reg.nics[nic_id as usize].callback_cpu == current_cpu_id() {
                return;
            }
            drop(reg);
            core::hint::spin_loop();
            continue;
        }
        reg.set_ip(nic_id, ip);
        break;
    }
    if send_gratuitous {
        crate::net::arp::send_gratuitous_arp(nic_id);
    }
}

pub fn nic_get_mask(nic_id: u32) -> Option<Ipv4Addr> {
    nic_registry().get_mask(nic_id)
}

pub fn nic_set_mask(nic_id: u32, mask: Ipv4Addr) {
    nic_registry().set_mask(nic_id, mask);
}

pub fn nic_get_gateway(nic_id: u32) -> Option<Ipv4Addr> {
    nic_registry().get_gateway(nic_id)
}

pub fn nic_set_gateway(nic_id: u32, gateway: Ipv4Addr) {
    nic_registry().set_gateway(nic_id, gateway);
}

/// Resolve the IPv4 next hop for `dest_ip` on the default NIC (see
/// [`NicRegistry::next_hop_ip`]). `None` means "no valid next hop" (off-link
/// without a configured gateway).
pub fn nic_next_hop(dest_ip: Ipv4Addr) -> Option<Ipv4Addr> {
    nic_registry().next_hop_ip(dest_ip)
}

/// IPv4 next hop for `dest_ip` on a specific NIC (#317).
pub fn nic_next_hop_for(nic_id: u32, dest_ip: Ipv4Addr) -> Option<Ipv4Addr> {
    nic_registry().next_hop_ip_for(nic_id, dest_ip)
}

/// MAC address of a specific NIC (source MAC for bound-interface sends).
pub fn nic_mac(nic_id: u32) -> Option<MacAddr> {
    nic_registry().get_mac(nic_id)
}

/// Local routing decision for `dest_ip` (#484).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// 127.0.0.0/8: delivered via the loopback queue, no NIC, no ARP.
    Loopback,
    /// On-link (or broadcast): next hop is the destination itself.
    OnLink(Ipv4Addr),
    /// Off-link with a configured gateway.
    ViaGateway(Ipv4Addr),
    /// Off-link without a gateway, or no NIC registered.
    Unreachable,
}

/// Classify `dest_ip` without sending anything. Loopback and broadcast are
/// resolved without touching `NIC_REGISTRY`, so this works with 0 NICs.
pub fn nic_route(dest_ip: Ipv4Addr) -> Route {
    if dest_ip.is_loopback() {
        return Route::Loopback;
    }
    if dest_ip.is_broadcast() {
        return Route::OnLink(dest_ip);
    }
    match nic_registry().next_hop_ip(dest_ip) {
        Some(nh) if nh == dest_ip => Route::OnLink(nh),
        Some(gw) => Route::ViaGateway(gw),
        None => Route::Unreachable,
    }
}

pub fn nic_default_id() -> Option<u32> {
    nic_registry().default_nic_id()
}
