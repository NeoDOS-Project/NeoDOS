use super::*;

use x509_fixtures::{fixtures, NOW};

const HOST: Host<'static> = Host::Dns("test.homelab.arpa");

macro_rules! root_rsa { () => { fixtures().ca_rsa.as_slice() } }
macro_rules! root_pss { () => { fixtures().ca_pss.as_slice() } }
macro_rules! root_p256 { () => { fixtures().ca_p256.as_slice() } }
macro_rules! root_p384 { () => { fixtures().ca_p384.as_slice() } }
macro_rules! root_other { () => { fixtures().ca_other_rsa.as_slice() } }
macro_rules! root_expired { () => { fixtures().ca_expired.as_slice() } }
macro_rules! root_bad_ku { () => { fixtures().ca_bad_key_usage.as_slice() } }
macro_rules! root_empty_ku { () => { fixtures().ca_empty_key_usage.as_slice() } }
macro_rules! leaf_rsa { () => { fixtures().leaf_rsa.as_slice() } }
macro_rules! leaf_pss { () => { fixtures().leaf_pss.as_slice() } }
macro_rules! leaf_p256 { () => { fixtures().leaf_p256.as_slice() } }
macro_rules! leaf_p384 { () => { fixtures().leaf_p384.as_slice() } }
macro_rules! leaf_wrong_host { () => { fixtures().leaf_wrong_host.as_slice() } }
macro_rules! leaf_expired { () => { fixtures().leaf_expired.as_slice() } }
macro_rules! leaf_not_yet { () => { fixtures().leaf_not_yet.as_slice() } }
macro_rules! leaf_valid_expired_root { () => { fixtures().leaf_valid_expired_root.as_slice() } }
macro_rules! leaf_other_ca { () => { fixtures().leaf_other_ca.as_slice() } }
macro_rules! leaf_bad_ku { () => { fixtures().leaf_bad_ku.as_slice() } }
macro_rules! leaf_empty_key_usage { () => { fixtures().leaf_empty_key_usage.as_slice() } }
macro_rules! leaf_empty_key_usage_ca { () => { fixtures().leaf_empty_key_usage_ca.as_slice() } }
macro_rules! leaf_ca { () => { fixtures().leaf_ca.as_slice() } }
macro_rules! leaf_must_staple { () => { fixtures().leaf_must_staple.as_slice() } }
macro_rules! leaf_via_client_eku { () => { fixtures().leaf_via_client_eku.as_slice() } }
macro_rules! int_client_eku { () => { fixtures().intermediate_client_eku.as_slice() } }
macro_rules! leaf_via_intermediate { () => { fixtures().leaf_via_intermediate.as_slice() } }
macro_rules! leaf_via_bad_ku { () => { fixtures().leaf_via_bad_ku.as_slice() } }
macro_rules! leaf_pathlen0 { () => { fixtures().leaf_pathlen0.as_slice() } }
macro_rules! leaf_pathlen300 { () => { fixtures().leaf_pathlen300.as_slice() } }
macro_rules! leaf_pathlen_violation { () => { fixtures().leaf_pathlen_violation.as_slice() } }
macro_rules! int_pathlen0 { () => { fixtures().intermediate_pathlen0.as_slice() } }
macro_rules! int_pathlen300 { () => { fixtures().intermediate_pathlen300.as_slice() } }
macro_rules! int_bad_ku { () => { fixtures().intermediate_bad_ku.as_slice() } }
macro_rules! int_layer1 { () => { fixtures().intermediate_pathlen1_layer.as_slice() } }
macro_rules! int_layer0 { () => { fixtures().intermediate_pathlen0_layer.as_slice() } }

fn roots(ders: &[&[u8]]) -> Vec<Vec<u8>> {
    ders.iter().map(|d| d.to_vec()).collect()
}

fn parse(der: &[u8]) -> Certificate<'_> {
    parse_certificate(der).expect("fixture parses")
}

fn check(
    chain: &[&[u8]],
    anchors: &[&[u8]],
    host: Host<'_>,
) -> core::result::Result<(), X509Error> {
    let certs: Vec<Certificate<'_>> = chain.iter().map(|d| parse(d)).collect();
    verify_chain(&certs, &roots(anchors), host, NOW)
}

#[test]
fn accepts_supported_signature_algorithms() {
    assert_eq!(check(&[leaf_rsa!()], &[root_rsa!()], HOST), Ok(()));
    assert_eq!(check(&[leaf_pss!()], &[root_pss!()], HOST), Ok(()));
    assert_eq!(check(&[leaf_p256!()], &[root_p256!()], HOST), Ok(()));
    assert_eq!(check(&[leaf_p384!()], &[root_p384!()], HOST), Ok(()));
}

#[test]
fn accepts_a_chain_through_an_intermediate() {
    // leaf -> intermediate(pathlen 1) -> root
    let leaf = parse(leaf_via_intermediate!());
    let intermediate = parse(fixtures().intermediate_pathlen1.as_slice());
    let chain = [leaf, intermediate];
    assert_eq!(
        verify_chain(&chain, &roots(&[root_rsa!()]), HOST, NOW),
        Ok(())
    );
}

#[test]
fn rejects_a_wrong_chain() {
    assert_eq!(
        check(&[leaf_other_ca!()], &[root_rsa!()], HOST),
        Err(X509Error::NotTrusted)
    );
    // The same leaf is valid under its real root, so the failure above is
    // about the anchor, not the leaf.
    assert_eq!(check(&[leaf_other_ca!()], &[root_other!()], HOST), Ok(()));
}

#[test]
fn rejects_a_hostname_mismatch() {
    assert_eq!(
        check(&[leaf_wrong_host!()], &[root_rsa!()], HOST),
        Err(X509Error::HostnameMismatch)
    );
}

#[test]
fn rejects_expired_and_not_yet_valid_leaves() {
    assert_eq!(
        check(&[leaf_expired!()], &[root_rsa!()], HOST),
        Err(X509Error::Expired)
    );
    assert_eq!(
        check(&[leaf_not_yet!()], &[root_rsa!()], HOST),
        Err(X509Error::NotYetValid)
    );
}

#[test]
fn rejects_an_expired_anchor_even_if_the_leaf_is_valid() {
    assert_eq!(
        check(&[leaf_valid_expired_root!()], &[root_expired!()], HOST),
        Err(X509Error::Expired)
    );
}

#[test]
fn rejects_a_non_ca_anchor() {
    assert_eq!(
        check(&[leaf_rsa!()], &[leaf_rsa!()], HOST),
        Err(X509Error::NotACa)
    );
}

#[test]
fn parses_normal_and_absent_key_usage_bits() {
    let root = parse(root_rsa!());
    assert!(root.is_ca);
    assert!(root.key_cert_sign);
    assert!(!root.digital_signature);
    let leaf = parse(leaf_rsa!());
    assert!(leaf.digital_signature);
    assert!(!leaf.key_cert_sign);
    // Absent keyUsage keeps the permissive defaults.
    let no_ku = parse(fixtures().ca_no_key_usage.as_slice());
    assert!(no_ku.key_cert_sign);
    assert!(no_ku.digital_signature);
}

#[test]
fn rejects_present_empty_key_usage_in_leaf_and_anchor() {
    let root = parse(root_empty_ku!());
    assert!(root.is_ca);
    assert!(!root.key_cert_sign);
    assert!(!root.digital_signature);

    let leaf = parse(leaf_empty_key_usage!());
    assert!(!leaf.digital_signature);
    assert!(!leaf.key_cert_sign);
    // A leaf whose present keyUsage is empty lacks digitalSignature.
    assert_eq!(
        check(&[leaf_empty_key_usage!()], &[root_rsa!()], HOST),
        Err(X509Error::BadCertificate)
    );
    // A CA whose present keyUsage is empty lacks keyCertSign.
    assert_eq!(
        check(&[leaf_empty_key_usage_ca!()], &[root_empty_ku!()], HOST),
        Err(X509Error::KeyUsageNotCertSign)
    );
}

#[test]
fn rejects_an_anchor_without_key_cert_sign() {
    assert_eq!(
        check(&[leaf_bad_ku!()], &[root_bad_ku!()], HOST),
        Err(X509Error::KeyUsageNotCertSign)
    );
}

#[test]
fn rejects_an_intermediate_without_key_cert_sign() {
    let leaf = parse(leaf_via_bad_ku!());
    let intermediate = parse(int_bad_ku!());
    let chain = [leaf, intermediate];
    assert_eq!(
        verify_chain(&chain, &roots(&[root_rsa!()]), HOST, NOW),
        Err(X509Error::KeyUsageNotCertSign)
    );
}

#[test]
fn rejects_a_pathlen_violation() {
    // leaf -> int2(pathlen 1) -> int1(pathlen 0) -> root.
    let leaf = parse(leaf_pathlen_violation!());
    let int2 = parse(int_layer1!());
    let int1 = parse(int_layer0!());
    let chain = [leaf, int2, int1];
    assert_eq!(
        verify_chain(&chain, &roots(&[root_rsa!()]), HOST, NOW),
        Err(X509Error::PathLenExceeded)
    );
}

#[test]
fn accepts_pathlen_zero_and_large_values() {
    // pathLen 0 is valid when the intermediate signs an end entity.
    let leaf0 = parse(leaf_pathlen0!());
    let int0 = parse(int_pathlen0!());
    assert_eq!(
        verify_chain(&[leaf0, int0], &roots(&[root_rsa!()]), HOST, NOW),
        Ok(())
    );

    // pathLen 300 must be parsed as a real integer, not decimal bytes.
    let leaf300 = parse(leaf_pathlen300!());
    let int300 = parse(int_pathlen300!());
    assert_eq!(int300.path_len, Some(300));
    assert_eq!(
        verify_chain(&[leaf300, int300], &roots(&[root_rsa!()]), HOST, NOW),
        Ok(())
    );
}

#[test]
fn rejects_a_leaf_with_ca_true() {
    assert_eq!(
        check(&[leaf_ca!()], &[root_rsa!()], HOST),
        Err(X509Error::BadCertificate)
    );
}

#[test]
fn rejects_must_staple_without_ocsp_validation() {
    assert_eq!(
        check(&[leaf_must_staple!()], &[root_rsa!()], HOST),
        Err(X509Error::UnsupportedFeature)
    );
}

#[test]
fn rejects_an_intermediate_restricted_to_client_auth() {
    let leaf = parse(leaf_via_client_eku!());
    let intermediate = parse(int_client_eku!());
    let chain = [leaf, intermediate];
    assert_eq!(
        verify_chain(&chain, &roots(&[root_rsa!()]), HOST, NOW),
        Err(X509Error::BadCertificate)
    );
}

#[test]
fn rejects_trailing_bytes_and_truncated_der() {
    let mut padded = root_rsa!().to_vec();
    padded.push(0);
    assert_eq!(
        parse_certificate(&padded).unwrap_err(),
        X509Error::BadCertificate
    );

    let truncated = &root_rsa!()[..root_rsa!().len() - 1];
    assert!(parse_certificate(truncated).is_err());
}
