use alloc::vec::Vec;

pub const UDP_HDR_LEN: usize = 8;

#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct UdpHeader {
    pub src_port: u16,
    pub dst_port: u16,
    pub length: u16,
    pub checksum: u16,
}

impl UdpHeader {
    pub fn new(src_port: u16, dst_port: u16, payload_len: usize) -> Self {
        UdpHeader {
            src_port: src_port.to_be(),
            dst_port: dst_port.to_be(),
            length: ((UDP_HDR_LEN + payload_len) as u16).to_be(),
            checksum: 0,
        }
    }

    pub fn src_port(&self) -> u16 { u16::from_be(self.src_port) }
    pub fn dst_port(&self) -> u16 { u16::from_be(self.dst_port) }
    pub fn len(&self) -> usize { u16::from_be(self.length) as usize }
    pub fn payload_len(&self) -> usize { self.len().saturating_sub(UDP_HDR_LEN) }
}

pub fn compute_udp_checksum(header: &UdpHeader, src_ip: [u8; 4], dst_ip: [u8; 4], payload: &[u8]) -> u16 {
    let mut sum = 0u32;

    // Pseudo-header: src_ip(4) + dst_ip(4) + zero(1) + protocol(1) + UDP length(2)
    sum = sum.wrapping_add((src_ip[0] as u32) << 8 | src_ip[1] as u32);
    sum = sum.wrapping_add((src_ip[2] as u32) << 8 | src_ip[3] as u32);
    sum = sum.wrapping_add((dst_ip[0] as u32) << 8 | dst_ip[1] as u32);
    sum = sum.wrapping_add((dst_ip[2] as u32) << 8 | dst_ip[3] as u32);
    sum = sum.wrapping_add(17u32); // UDP protocol
    let udp_len = (UDP_HDR_LEN + payload.len()) as u16;
    sum = sum.wrapping_add(udp_len as u32);

    // UDP header + payload
    let hdr_bytes = unsafe {
        core::slice::from_raw_parts(
            header as *const UdpHeader as *const u8,
            core::mem::size_of::<UdpHeader>(),
        )
    };
    let mut i = 0;
    while i + 1 < hdr_bytes.len() {
        let word = u16::from_be_bytes([hdr_bytes[i], hdr_bytes[i + 1]]);
        sum = sum.wrapping_add(word as u32);
        i += 2;
    }
    i = 0;
    while i + 1 < payload.len() {
        let word = u16::from_be_bytes([payload[i], payload[i + 1]]);
        sum = sum.wrapping_add(word as u32);
        i += 2;
    }
    if i < payload.len() {
        sum = sum.wrapping_add((payload[i] as u32) << 8);
    }

    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }

    let cs = !(sum as u16);
    if cs == 0 { 0xFFFF } else { cs }
}

/// Validate the UDP length field and return the declared datagram length
/// (header + payload). The declared length must be at least the UDP header
/// and fit within the bytes available from IPv4 (#963).
pub fn declared_datagram_len(datagram: &[u8]) -> Option<usize> {
    if datagram.len() < UDP_HDR_LEN {
        return None;
    }
    let len = u16::from_be_bytes([datagram[4], datagram[5]]) as usize;
    if len < UDP_HDR_LEN || len > datagram.len() {
        return None;
    }
    Some(len)
}

/// Verify a received UDP datagram's checksum. A zero checksum field means the
/// sender omitted it (RFC 768) and is accepted, but only after the declared
/// length has been validated. `datagram` is header+payload; the checksum and
/// pseudo-header length use the declared UDP length, ignoring any trailing
/// padding (#963).
pub fn udp_checksum_valid(src_ip: [u8; 4], dst_ip: [u8; 4], datagram: &[u8]) -> bool {
    let Some(declared) = declared_datagram_len(datagram) else {
        return false;
    };
    let datagram = &datagram[..declared];
    if datagram[6] == 0 && datagram[7] == 0 {
        return true;
    }
    let mut sum = 0u32;
    sum = sum.wrapping_add((src_ip[0] as u32) << 8 | src_ip[1] as u32);
    sum = sum.wrapping_add((src_ip[2] as u32) << 8 | src_ip[3] as u32);
    sum = sum.wrapping_add((dst_ip[0] as u32) << 8 | dst_ip[1] as u32);
    sum = sum.wrapping_add((dst_ip[2] as u32) << 8 | dst_ip[3] as u32);
    sum = sum.wrapping_add(17u32); // UDP protocol
    sum = sum.wrapping_add(declared as u32);
    let mut i = 0;
    while i + 1 < datagram.len() {
        sum = sum.wrapping_add(u16::from_be_bytes([datagram[i], datagram[i + 1]]) as u32);
        i += 2;
    }
    if i < datagram.len() {
        sum = sum.wrapping_add((datagram[i] as u32) << 8);
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    (sum as u16) == 0xFFFF
}

/// Build a complete UDP datagram (pseudo-header checksum included).
/// Returns the UDP header + payload bytes ready for IP encapsulation.
pub fn build_udp_datagram(
    src_ip: [u8; 4], dst_ip: [u8; 4],
    src_port: u16, dst_port: u16,
    payload: &[u8],
) -> Vec<u8> {
    let hdr = UdpHeader::new(src_port, dst_port, payload.len());
    let hdr_bytes = unsafe {
        core::slice::from_raw_parts(
            &hdr as *const UdpHeader as *const u8,
            UDP_HDR_LEN,
        )
    };
    let mut datagram = Vec::with_capacity(UDP_HDR_LEN + payload.len());
    datagram.extend_from_slice(hdr_bytes);
    datagram.extend_from_slice(payload);
    let cs = compute_udp_checksum(&hdr, src_ip, dst_ip, payload);
    if cs != 0 {
        datagram[6] = (cs >> 8) as u8;
        datagram[7] = (cs & 0xFF) as u8;
    }
    datagram
}
