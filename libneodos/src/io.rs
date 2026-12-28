use crate::export;
use core::fmt;

pub const STDIN_FD: u8 = 0;
pub const STDOUT_FD: u8 = 1;
pub const STDERR_FD: u8 = 2;

pub struct Stdout;
pub struct Stdin;
pub struct Stderr;

const MAX_IO_BYTES: usize = 4096;

impl Stdout {
    pub fn write(&self, buf: &[u8]) -> Result<usize, i64> {
        let mut total = 0usize;
        while total < buf.len() {
            let end = (total + MAX_IO_BYTES).min(buf.len());
            let ret = (export::get_table().stdout_write)(buf[total..end].as_ptr(), end - total);
            if ret < 0 {
                if ret == crate::syscall::EAGAIN { continue; }
                return if total > 0 { Ok(total) } else { Err(ret) };
            }
            let n = ret as usize;
            total += n;
            if n == 0 { break; }
        }
        Ok(total)
    }

    pub fn write_str(&self, s: &str) -> Result<usize, i64> {
        self.write(s.as_bytes())
    }

    pub fn flush(&self) {}
}

impl Stdin {
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, i64> {
        let mut total = 0usize;
        while total < buf.len() {
            let end = (total + MAX_IO_BYTES).min(buf.len());
            let want = end - total;
            let ret = (export::get_table().stdin_read)(buf[total..end].as_mut_ptr(), want);
            if ret < 0 {
                if ret == crate::syscall::EAGAIN { continue; }
                return if total > 0 { Ok(total) } else { Err(ret) };
            }
            let n = ret as usize;
            total += n;
            if n < want { break; }
        }
        Ok(total)
    }
}

impl Stderr {
    pub fn write(&self, buf: &[u8]) -> Result<usize, i64> {
        let mut total = 0usize;
        while total < buf.len() {
            let end = (total + MAX_IO_BYTES).min(buf.len());
            let ret = (export::get_table().stderr_write)(buf[total..end].as_ptr(), end - total);
            if ret < 0 {
                if ret == crate::syscall::EAGAIN { continue; }
                return if total > 0 { Ok(total) } else { Err(ret) };
            }
            let n = ret as usize;
            total += n;
            if n == 0 { break; }
        }
        Ok(total)
    }

    pub fn write_str(&self, s: &str) -> Result<usize, i64> {
        self.write(s.as_bytes())
    }

    pub fn flush(&self) {}
}

impl fmt::Write for Stdout {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        Stdout::write_str(self, s).map(|_| ()).map_err(|_| fmt::Error)
    }
}

impl fmt::Write for Stderr {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        Stderr::write_str(self, s).map(|_| ()).map_err(|_| fmt::Error)
    }
}

pub fn stdout() -> Stdout { Stdout }
pub fn stdin() -> Stdin { Stdin }
pub fn stderr() -> Stderr { Stderr }

struct StackBuf<const N: usize> {
    buf: [u8; N],
    pos: usize,
}

impl<const N: usize> fmt::Write for StackBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let remaining = N.saturating_sub(self.pos);
        let to_copy = core::cmp::min(bytes.len(), remaining);
        self.buf[self.pos..self.pos + to_copy].copy_from_slice(&bytes[..to_copy]);
        self.pos += to_copy;
        Ok(())
    }
}

const PRINT_BUF_SIZE: usize = 1024;

pub fn _print(args: fmt::Arguments) {
    use fmt::Write;
    let mut buf = StackBuf::<PRINT_BUF_SIZE> { buf: [0u8; PRINT_BUF_SIZE], pos: 0 };
    let _ = buf.write_fmt(args);
    let ptr = &buf.buf[..buf.pos];
    let _ = crate::syscall::sys_write(1, ptr);
}

pub fn _eprint(args: fmt::Arguments) {
    use fmt::Write;
    let mut buf = StackBuf::<PRINT_BUF_SIZE> { buf: [0u8; PRINT_BUF_SIZE], pos: 0 };
    let _ = buf.write_fmt(args);
    let ptr = &buf.buf[..buf.pos];
    let _ = crate::syscall::sys_write(2, ptr);
}
