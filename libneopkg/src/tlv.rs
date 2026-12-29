//! Small TLV helpers: tag (4 ASCII bytes) + little-endian u32 length + value.

/// Append a TLV record into `out`.
pub fn append(out: &mut alloc::vec::Vec<u8>, tag: &[u8; 4], value: &[u8]) {
    out.extend_from_slice(tag);
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value);
}

/// TLV record length (header + value).
pub fn record_len(value_len: usize) -> usize {
    8 + value_len
}

/// One validated TLV slice.
#[derive(Clone, Copy, Debug)]
pub struct Tlv<'a> {
    pub tag: [u8; 4],
    pub value: &'a [u8],
}

/// Iterate validated TLVs. Returns `None` on a truncated stream.
pub struct TlvIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> TlvIter<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        TlvIter { data, pos: 0 }
    }
}

impl<'a> Iterator for TlvIter<'a> {
    type Item = Result<Tlv<'a>, ()>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.data.len() {
            return None;
        }
        if self.pos + 8 > self.data.len() {
            self.pos = self.data.len();
            return Some(Err(()));
        }
        let mut tag = [0u8; 4];
        tag.copy_from_slice(&self.data[self.pos..self.pos + 4]);
        let len = u32::from_le_bytes([
            self.data[self.pos + 4],
            self.data[self.pos + 5],
            self.data[self.pos + 6],
            self.data[self.pos + 7],
        ]) as usize;
        let start = self.pos + 8;
        let end = match start.checked_add(len) {
            Some(end) if end <= self.data.len() => end,
            _ => {
                self.pos = self.data.len();
                return Some(Err(()));
            }
        };
        self.pos = end;
        Some(Ok(Tlv {
            tag,
            value: &self.data[start..end],
        }))
    }
}
