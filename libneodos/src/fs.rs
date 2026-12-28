use crate::export;
use crate::syscall;

const OB_FS_PREFIX: &[u8] = b"\\Global\\FileSystem\\";

pub struct File {
    fd: u8,
    closed: bool,
}

impl File {
    /// Open a file by VFS path (e.g. `C:\\NeoDOS\\System\\Globalization\\en-US\\app.nlt`).
    /// Internally converts to an Ob namespace path `\Global\FileSystem\...`.
    pub fn open(path: &str) -> Result<File, i64> {
        let bytes = path.as_bytes();
        let total = OB_FS_PREFIX.len() + bytes.len();
        if total >= 255 { return Err(syscall::EINVAL); }
        let mut buf = [0u8; 256];
        buf[..OB_FS_PREFIX.len()].copy_from_slice(OB_FS_PREFIX);
        buf[OB_FS_PREFIX.len()..total].copy_from_slice(bytes);
        let ret = (export::get_table().file_open)(buf.as_ptr());
        if ret < 0 { Err(ret) } else { Ok(File { fd: ret as u8, closed: false }) }
    }

    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, i64> {
        // The kernel copies at most 4 KiB per call (#774).
        let mut total = 0usize;
        while total < buf.len() {
            let end = (total + 4096).min(buf.len());
            let want = end - total;
            let ret = (export::get_table().file_read)(
                self.fd,
                buf[total..end].as_mut_ptr(),
                want,
            );
            if ret < 0 {
                if ret == syscall::EAGAIN { continue; }
                return if total > 0 { Ok(total) } else { Err(ret) };
            }
            let n = ret as usize;
            total += n;
            if n < want {
                break;
            }
        }
        Ok(total)
    }

    pub fn write(&mut self, buf: &[u8]) -> Result<usize, i64> {
        // Partial writes: loop until the kernel accepts the whole buffer.
        let mut total = 0usize;
        while total < buf.len() {
            let end = (total + 4096).min(buf.len());
            let want = end - total;
            let ret = (export::get_table().file_write)(
                self.fd,
                buf[total..end].as_ptr(),
                want,
            );
            if ret < 0 {
                if ret == syscall::EAGAIN { continue; }
                return if total > 0 { Ok(total) } else { Err(ret) };
            }
            let n = ret as usize;
            total += n;
            if n == 0 {
                break;
            }
        }
        Ok(total)
    }

    /// Reposition the handle (#468): `whence` 0 = set, 1 = current, 2 = end.
    pub fn seek(&mut self, offset: i64, whence: u8) -> Result<u64, i64> {
        let mut payload = [0u8; 9];
        payload[..8].copy_from_slice(&offset.to_le_bytes());
        payload[8] = whence;
        syscall::sys_ob_set_info(
            self.fd,
            syscall::ObSetInfoClass::FileSeek,
            &payload,
        )?;
        Ok(0)
    }

    pub fn fd(&self) -> u8 { self.fd }

    /// Close the file handle. Consumes `File`; `Drop` will not close it twice.
    pub fn close(mut self) {
        self.close_inner();
    }

    fn close_inner(&mut self) {
        if !self.closed {
            let _ = syscall::sys_close(self.fd);
            self.closed = true;
        }
    }
}

impl Drop for File {
    fn drop(&mut self) {
        self.close_inner();
    }
}
