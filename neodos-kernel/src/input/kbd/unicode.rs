/// Encode a Unicode codepoint as UTF-8 in a zero-padded 4-byte buffer.
///
/// The returned array always has at most 4 used bytes (Unicode's maximum);
/// callers write bytes until the first zero, so encoding U+0000 itself is not
/// meaningful (it is never produced by a layout). Surrogates and codepoints
/// above U+10FFFF are not valid Unicode and are encoded as U+FFFD (replacement
/// character) instead of emitting an invalid sequence.
pub fn unicode_to_utf8(codepoint: u32) -> [u8; 4] {
    let mut buf = [0u8; 4];
    let valid = codepoint <= 0x10FFFF && !(0xD800..=0xDFFF).contains(&codepoint);
    let cp = if valid { codepoint } else { 0xFFFD };
    if cp < 0x80 {
        buf[0] = cp as u8;
    } else if cp < 0x800 {
        buf[0] = 0xC0 | (cp >> 6) as u8;
        buf[1] = 0x80 | (cp & 0x3F) as u8;
    } else if cp < 0x10000 {
        buf[0] = 0xE0 | (cp >> 12) as u8;
        buf[1] = 0x80 | ((cp >> 6) & 0x3F) as u8;
        buf[2] = 0x80 | (cp & 0x3F) as u8;
    } else {
        buf[0] = 0xF0 | (cp >> 18) as u8;
        buf[1] = 0x80 | ((cp >> 12) & 0x3F) as u8;
        buf[2] = 0x80 | ((cp >> 6) & 0x3F) as u8;
        buf[3] = 0x80 | (cp & 0x3F) as u8;
    }
    buf
}
