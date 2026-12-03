const ARGS_ADDR: u64 = 0x41F000;

/// Read command-line arguments using the kernel's per-process storage.
/// Tries ProcessArgs via Ob (fix for 0x41F000 data race in pipelines);
/// falls back to the legacy shared buffer for backward compatibility.
pub fn read_args() -> [u8; 256] {
    // Try kernel per-process args (introduced to fix ARGS_ADDR race)
    // Query via \Global\Info\Process handle using ObInfoClass::ProcessArgs
    if let Ok(fd) = crate::syscall::sys_ob_open("\\Global\\Info\\Process", crate::syscall::ob_access::READ) {
        let mut buf = [0u8; 256];
        let res = crate::syscall::sys_ob_query_info(fd, crate::syscall::ObInfoClass::ProcessArgs, &mut buf);
        let _ = crate::syscall::sys_close(fd);
        if let Ok(n) = res {
            // Ensure null-terminated and zero-padded beyond n
            if n < 256 {
                buf[n as usize] = 0;
                // zero remainder already zeroed by init, but ensure
            }
            return buf;
        }
    }
    // Fallback: legacy shared buffer at 0x41F000 (single-threaded / old kernel)
    let mut buf = [0u8; 256];
    let mut i = 0usize;
    unsafe {
        let ptr = ARGS_ADDR as *const u8;
        while i < 255 {
            let b = ptr.add(i).read();
            if b == 0 { break; }
            buf[i] = b;
            i += 1;
        }
    }
    buf
}

/// Write the argument string a child process will receive through the shared
/// per-VT buffer (`ObCreate(Process)` copies it into the child's `Eprocess`).
pub fn write_args(args: &[u8]) {
    unsafe {
        let dst = ARGS_ADDR as *mut u8;
        dst.write_bytes(0, 256);
        let n = args.len().min(255);
        core::ptr::copy_nonoverlapping(args.as_ptr(), dst, n);
        dst.add(n).write(0);
    }
}

/// Check whether any argument is the NT help switch (`/?`).
///
/// Tokens are matched individually, so `DIR /W /?` prints help. GNU aliases
/// (`-h`, `--help`) are intentionally not accepted (AGENTS.md rule 17).
pub fn is_help_flag(args: &[u8]) -> bool {
    let trimmed = trim_ascii(args);
    match core::str::from_utf8(trimmed) {
        Ok(s) => s.split_ascii_whitespace().any(|token| token == "/?"),
        Err(_) => false,
    }
}

/// Trim leading/trailing whitespace and null bytes from a byte slice.
pub fn trim_ascii(s: &[u8]) -> &[u8] {
    let mut start = 0;
    while start < s.len() && matches!(s[start], b' ' | b'\t' | b'\r' | b'\n' | 0) {
        start += 1;
    }
    let mut end = s.len();
    while end > start && matches!(s[end - 1], b' ' | b'\t' | b'\r' | b'\n' | 0) {
        end -= 1;
    }
    &s[start..end]
}
