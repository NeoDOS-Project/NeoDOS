//! CRC32 checksum — single shared implementation for the filesystem subsystem.

pub fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

/// Continue a running CRC32 with more data.
///
/// `crc32(data)` is `crc32_update(0, data)`. This lets callers checksum a
/// file in blocks instead of allocating a buffer as large as the file (#759).
pub fn crc32_update(crc: u32, data: &[u8]) -> u32 {
    let mut crc = !crc;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB88320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}
