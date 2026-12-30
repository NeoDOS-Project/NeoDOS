# TLS 1.3 and X.509 validation

`libtls` uses TLS 1.3 only, with `TLS_CHACHA20_POLY1305_SHA256`, X25519 key
exchange and a fail-closed X.509 profile. The trust anchors come from the
system trust bundle (or `certctl`/`--ca` for tests).

## What is enforced

- **Chain**: leaf first, then intermediates; the walk ends at a trust anchor
  from the store (or a self-signed certificate supplied as an anchor).
- **Signatures**: RSA PKCS#1 v1.5/PSS-SHA256 and ECDSA P-256/P-384 with SHA-256
  (P-384 with SHA-384).
- **CA constraints**: anchors and intermediates must have
  `basicConstraints CA:TRUE` and `keyUsage.keyCertSign`; an intermediate with
  an `extKeyUsage` that excludes `serverAuth` is rejected.
- **Leaf**: `CA:FALSE` (a leaf with `CA:TRUE` is rejected),
  `digitalSignature`, `serverAuth` and a SAN matching the requested host.
  A present-but-empty `keyUsage` grants no bits (fail-closed); only an absent
  extension keeps the permissive defaults.
- **X25519 / KeyUpdate**: all-zero X25519 shared secrets are rejected
  (RFC 8446 §7.4.2), and KeyUpdate responses are sealed with the current write
  keys before rotating the send secret (RFC 8446 §4.6.3).
- **`pathLenConstraint`** is parsed as a real unsigned integer and enforced on
  every intermediate (0, 300, >255 supported).
- **Validity** of the whole chain against the trusted clock.
- **DER**: strict, trailing bytes and unknown *critical* extensions are
  rejected.
- **Bounds**: at most 8 certificates, 48 KiB per certificate and 128 KiB for
  the whole chain.
- **must-staple** (`TLS Feature: status_request`) is rejected because OCSP
  stapling is not implemented.

## Not implemented (known limitations)

- **Revocation**: no OCSP or CRL fetching/checking. A revoked but otherwise
  valid certificate is accepted. This is a documented gap, not a silent pass.
- **Name constraints**: not evaluated.
- **Certificate Transparency**: embedded SCTs are accepted as informational but
  are not verified against CT logs.
- **Certificate policies / trust anchor constraints**: not evaluated.

These limitations are tracked in the security backlog. Until revocation lands,
the profile protects against untrusted issuers and malformed chains, not
against revocation.
