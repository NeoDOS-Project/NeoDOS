#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};

struct SbrkAlloc;

unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(8) as i64;
        let ptr = libneodos::mem::sbrk(size).ok().unwrap_or(0) as *mut u8;
        if ptr.is_null() { core::ptr::null_mut() } else { ptr }
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;
use libneodos::{i18n, syscall, tr_id};

const APP_NAME: &str = "neoget";
const IDS_USAGE: u32 = i18n::key_id("neoget.usage");
const IDS_VERIFY_OK: u32 = i18n::key_id("neoget.verify.ok");
const IDS_INSTALL_OK: u32 = i18n::key_id("neoget.install.ok");
const IDS_ERR_READ: u32 = i18n::key_id("neoget.err.read");
const IDS_ERR_PARSE: u32 = i18n::key_id("neoget.err.parse");
const IDS_ERR_VERIFY: u32 = i18n::key_id("neoget.err.verify");
const IDS_ERR_NAME: u32 = i18n::key_id("neoget.err.name");
const IDS_ERR_WRITE: u32 = i18n::key_id("neoget.err.write");
const IDS_LIST: u32 = i18n::key_id("neoget.list");

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}
fn write_err(s: &[u8]) {
    let _ = syscall::sys_write(2, s);
}
fn write_id(id: u32) {
    write_str(tr_id!(id).as_bytes());
}

fn read_file(path: &str) -> Result<Vec<u8>, i64> {
    let mut ob_buf = [0u8; 512];
    let ob = libneoutil::to_ob_path(path, &mut ob_buf);
    let fd = syscall::sys_ob_open(ob, syscall::ob_access::READ)?;
    let mut buf = alloc::vec![0u8; 256 * 1024];
    let n = match syscall::sys_ob_query_info(fd, syscall::ObInfoClass::ReadContent, &mut buf) {
        Ok(n) => n,
        Err(e) => {
            let _ = syscall::sys_close(fd);
            return Err(e);
        }
    };
    let _ = syscall::sys_close(fd);
    buf.truncate(n);
    Ok(buf)
}

fn ensure_dir(path: &str) {
    // Create every component after the drive. Existing components are ignored.
    let bytes = path.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' || bytes[i] == b'/' {
            if i > 2 {
                let part = core::str::from_utf8(&bytes[..i]).unwrap_or("");
                let ob = alloc::format!("\\Global\\FileSystem\\{}", part);
                let _ = syscall::sys_ob_create(&ob, syscall::ob_type::DIRECTORY, None, 0);
            }
        }
        i += 1;
    }
    let ob = alloc::format!("\\Global\\FileSystem\\{}", path);
    let _ = syscall::sys_ob_create(&ob, syscall::ob_type::DIRECTORY, None, 0);
}

fn write_file(path: &str, data: &[u8]) -> Result<(), i64> {
    let fd = syscall::ob_file_create(path)?;
    let r = syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::WriteContent, data);
    let _ = syscall::sys_close(fd);
    r.map_err(|_| -1)
}

fn cmd_verify(data: &[u8]) -> Result<libneopkg::Nxp<'_>, ()> {
    let nxp = match libneopkg::parse(data) {
        Ok(n) => n,
        Err(_) => {
            write_err(tr_id!(IDS_ERR_PARSE).as_bytes());
            write_err(b"\r\n");
            return Err(());
        }
    };
    if nxp.verify().is_err() {
        write_err(tr_id!(IDS_ERR_VERIFY).as_bytes());
        write_err(b"\r\n");
        return Err(());
    }
    Ok(nxp)
}

fn install(nxp: &libneopkg::Nxp<'_>) -> u32 {
    let name = nxp.manifest_str(b"NAME").unwrap_or("");
    let base = if let Some(app) = name.strip_prefix("app.") {
        alloc::format!("C:\\Programs\\{}", app)
    } else if name.starts_with("locale.") {
        alloc::string::String::from("C:\\NeoDOS\\System\\Globalization")
    } else {
        write_err(tr_id!(IDS_ERR_NAME).as_bytes());
        write_err(b"\r\n");
        return 1;
    };
    ensure_dir(&base);
    let mut count = 0u32;
    for file in nxp.files() {
        let dst = alloc::format!("{}\\{}", base, file.path.replace('/', "\\"));
        if let Some(pos) = dst.rfind('\\') {
            ensure_dir(&dst[..pos]);
        }
        if write_file(&dst, file.data).is_err() {
            write_err(tr_id!(IDS_ERR_WRITE).as_bytes());
            write_err(b" ");
            write_err(dst.as_bytes());
            write_err(b"\r\n");
            return 1;
        }
        count += 1;
    }
    write_id(IDS_INSTALL_OK);
    write_str(b" ");
    write_str(name.as_bytes());
    write_str(b" (");
    write_str(itoa(count).as_bytes());
    write_str(b" files)\r\n");
    0
}

fn itoa(mut v: u32) -> alloc::string::String {
    let mut b = [0u8; 10];
    let mut i = b.len();
    if v == 0 {
        return alloc::string::String::from("0");
    }
    while v > 0 {
        i -= 1;
        b[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    core::str::from_utf8(&b[i..]).unwrap_or("0").into()
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("neoget");
    let _ = i18n::i18n_load(APP_NAME);

    let raw = libneodos::args::read_args();
    let args = libneodos::args::trim_ascii(&raw);
    let mut parts = args.split(|&b| b == b' ' || b == b'\t').filter(|p| !p.is_empty());
    let cmd = parts.next().unwrap_or(b"");
    let path = core::str::from_utf8(parts.next().unwrap_or(b"")).unwrap_or("");
    if path.is_empty() {
        write_id(IDS_USAGE);
        write_str(b"\r\n");
        syscall::sys_exit(1);
    }
    let data = match read_file(path) {
        Ok(d) => d,
        Err(_) => {
            write_err(tr_id!(IDS_ERR_READ).as_bytes());
            write_err(b"\r\n");
            syscall::sys_exit(1);
        }
    };
    let nxp = match cmd_verify(&data) {
        Ok(n) => n,
        Err(_) => syscall::sys_exit(1),
    };
    if cmd.eq_ignore_ascii_case(b"list") {
        write_id(IDS_LIST);
        write_str(b"\r\n");
        for f in nxp.files() {
            write_str(b"  ");
            write_str(f.path.as_bytes());
            write_str(b"\r\n");
        }
        syscall::sys_exit(0);
    }
    if cmd.eq_ignore_ascii_case(b"verify") {
        write_id(IDS_VERIFY_OK);
        write_str(b"\r\n");
        syscall::sys_exit(0);
    }
    if cmd.eq_ignore_ascii_case(b"install") {
        syscall::sys_exit(install(&nxp));
    }
    write_id(IDS_USAGE);
    write_str(b"\r\n");
    syscall::sys_exit(1)
}
