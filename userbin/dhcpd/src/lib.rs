//! Pure DHCP reply validation shared by the `dhcpd` client and host tests.
#![cfg_attr(not(test), no_std)]

pub const DHCP_OP_REPLY: u8 = 2;

/// Validate the fixed reply header fields against the active transaction and
/// client identity (RFC 2131 §4.3.1): Ethernet/6-byte chaddr and transaction
/// id must match the request, otherwise the datagram could be spoofed.
pub fn valid_reply_header(
    op: u8,
    htype: u8,
    hlen: u8,
    pkt_xid: u32,
    expected_xid: u32,
    mac: &[u8; 6],
    chaddr: &[u8],
) -> bool {
    op == DHCP_OP_REPLY
        && pkt_xid == expected_xid
        && htype == 1
        && hlen == 6
        && chaddr.len() >= 6
        && chaddr[..6] == mac[..]
}

/// Validate a DHCPOFFER: it must assign a non-zero address and identify a
/// non-zero server.
pub fn valid_offer(yiaddr: u32, server_id: u32) -> bool {
    yiaddr != 0 && server_id != 0
}

/// Validate a DHCPACK against the lease state. `offered_ip` is the expected
/// address (or 0 before any offer), `server_ip` the selected server and
/// `enforce_server` is true while selecting/renewing the same server.
pub fn valid_ack(
    offered_ip: u32,
    yiaddr: u32,
    server_id: u32,
    expected_server: u32,
    enforce_server: bool,
) -> bool {
    if yiaddr == 0 && offered_ip == 0 {
        return false;
    }
    if yiaddr != 0 && offered_ip != 0 && yiaddr != offered_ip {
        return false;
    }
    if server_id == 0 {
        return false;
    }
    if enforce_server && expected_server != 0 && server_id != expected_server {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_requires_matching_chaddr_and_xid() {
        let mac = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
        let mut chaddr = [0u8; 16];
        chaddr[..6].copy_from_slice(&mac);
        assert!(valid_reply_header(2, 1, 6, 0xAABBCCDD, 0xAABBCCDD, &mac, &chaddr));
        assert!(!valid_reply_header(1, 1, 6, 0xAABBCCDD, 0xAABBCCDD, &mac, &chaddr));
        assert!(!valid_reply_header(2, 1, 6, 0x11223344, 0xAABBCCDD, &mac, &chaddr));
        assert!(!valid_reply_header(2, 1, 6, 0xAABBCCDD, 0xAABBCCDD, &[0; 6], &chaddr));
        chaddr[0] ^= 1;
        assert!(!valid_reply_header(2, 1, 6, 0xAABBCCDD, 0xAABBCCDD, &mac, &chaddr));
        assert!(!valid_reply_header(2, 1, 6, 0xAABBCCDD, 0xAABBCCDD, &mac, &chaddr[..5]));
    }

    #[test]
    fn offer_requires_address_and_server_id() {
        assert!(valid_offer(0x0A000002, 0x0A000001));
        assert!(!valid_offer(0, 0x0A000001));
        assert!(!valid_offer(0x0A000002, 0));
    }

    #[test]
    fn ack_rejects_injected_or_mismatched_replies() {
        // Normal select ACK.
        assert!(valid_ack(0x0A000002, 0x0A000002, 0x0A000001, 0, false));
        // Different address than offered.
        assert!(!valid_ack(0x0A000002, 0x0A000003, 0x0A000001, 0, false));
        // Zero yiaddr and no expected address.
        assert!(!valid_ack(0, 0, 0x0A000001, 0, false));
        // Missing server id.
        assert!(!valid_ack(0x0A000002, 0x0A000002, 0, 0x0A000001, true));
        // Wrong server while requesting/renewing.
        assert!(!valid_ack(0x0A000002, 0x0A000002, 0x0A000009, 0x0A000001, true));
        // Rebind legitimately accepts a different server for the same address.
        assert!(valid_ack(0x0A000002, 0x0A000002, 0x0A000009, 0x0A000001, false));
    }
}
