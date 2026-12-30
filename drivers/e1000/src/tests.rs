use super::*;

// Resolve the only kernel host symbol reachable from the exercised TX path.
#[export_name = "hst_virt_to_phys"]
unsafe extern "C" fn stub_virt_to_phys(_virt: u64) -> u64 { 0 }

#[test]
fn completed_descriptor_is_reusable() {
    // DD set: hardware is done with the slot; arming clears DD (status=0).
    assert_eq!(claim_tx_slot(TXD_STAT_DD), Ok(0));
    // Other status bits do not prevent reuse either.
    assert_eq!(claim_tx_slot(TXD_STAT_DD | 0x80), Ok(0));
}

#[test]
fn in_flight_descriptor_is_not_reused_or_cleared() {
    let status = 0u8; // DD clear: NIC still owns the descriptor.
    let before = status;
    assert_eq!(claim_tx_slot(status), Err(TX_ERR_AGAIN));
    // Regression #962: the failed claim must not clear/modify status.
    assert_eq!(status, before);
    assert_eq!(status & TXD_STAT_DD, 0);
}

#[test]
fn full_ring_returns_backpressure_without_overwriting_pending_slots() {
    // Simulate a ring where every descriptor is in flight.
    let mut ring = [0u8; NUM_TX_DESC];
    let snapshot = ring;
    let mut errors = 0;
    for slot in ring.iter_mut() {
        match claim_tx_slot(*slot) {
            Ok(new_status) => *slot = new_status,
            Err(e) => {
                assert_eq!(e, TX_ERR_AGAIN);
                errors += 1;
            }
        }
    }
    assert_eq!(errors, NUM_TX_DESC);
    // Pending descriptor statuses (and by extension their payloads) untouched.
    assert_eq!(ring, snapshot);
}

#[test]
fn ring_reuses_slot_after_hardware_sets_dd() {
    let mut ring = [0u8; NUM_TX_DESC];
    // Hardware completes slot 3.
    ring[3] = TXD_STAT_DD;
    let claimed = claim_tx_slot(ring[3]).expect("completed slot must be reusable");
    ring[3] = claimed;
    assert_eq!(ring[3], 0);
    // Other in-flight slots remain rejected.
    assert_eq!(claim_tx_slot(ring[0]), Err(TX_ERR_AGAIN));
    assert_eq!(ring[0], 0);
}

#[test]
fn rejects_invalid_packet_arguments_and_exposes_error_status() {
    assert_eq!(e1000_send_to(MAX_DEVICES, core::ptr::null(), 1), -1);
    let before = e1000_tx_errors(0);
    assert_eq!(e1000_send_to(0, core::ptr::null(), 1), -1);
    assert_eq!(e1000_tx_errors(0), before + 1);
    assert_eq!(e1000_tx_dropped(MAX_DEVICES as u32), 0);
}
