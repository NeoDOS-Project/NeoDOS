//! Shell command execution and built-in commands.

use super::*;

impl Shell {
    pub(super) fn execute_line(&mut self, line: &[u8]) {
        let trimmed = trim_ascii(line);
        if trimmed.is_empty() { return; }
        let mut pp = [0usize; MAX_PIPELINE];
        let np = pipeline::parse_pipeline(trimmed, &mut pp);
        if np > 0 {
            self.retry_pending();
            if self.has_pending() {
                write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
                write_err(b"\r\n");
                return;
            }
            self.execute_pipeline(trimmed, &pp[..np]); return;
        }
        if trimmed.len() == 2 && trimmed[1] == b':' {
            let dc = if trimmed[0] >= b'a' && trimmed[0] <= b'z' { trimmed[0] - 32 } else { trimmed[0] };
            let path = [dc, b':', b'\\'];
            if let Ok(fd) = syscall::sys_ob_open("\\Global\\Info\\Cwd", syscall::ob_access::WRITE) {
                let _ = syscall::sys_ob_set_info(fd, syscall::ob_set_info_class::SET_CWD, &path);
                let _ = syscall::sys_close(fd);
            } else { write_err(b"\r\n"); write_err(tr_id!(IDS_INVALID_DRIVE).as_bytes()); write_err(b"\r\n"); }
            return;
        }
        let parsed = redir::parse_line(trimmed);
        if let Some(e) = parsed.error {
            write_err(b"\r\n"); write_err(e.as_bytes()); write_err(b"\r\n");
            return;
        }
        let cmd_slice = &parsed.cmd[..parsed.cmd_len];
        let args_slice = &parsed.args[..parsed.args_len];
        let fds = parsed.fds;
        let mut cu = [0u8; 32];
        let cul = { let n = cmd_slice.len().min(31); cu[..n].copy_from_slice(&cmd_slice[..n]); make_ascii_uppercase(&mut cu[..n]); n };
        let is_builtin = matches!(&cu[..cul], b"CWD" | b"SET" | b"LOCALE" | b"LANG" | b"EXIT" | b"ECHO" | b"CALL" | b"VTDIAG");
        if !is_builtin {
            self.retry_pending();
            if self.has_pending() || !self.reserve_pending_capacity(1) {
                fds.close_all();
                write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
                write_err(b"\r\n");
                return;
            }
        }
        match &cu[..cul] {
            b"CWD" => { fds.close_all(); self.cmd_cwd(); }
            b"SET" => { fds.close_all(); self.cmd_set(trimmed); }
            b"LOCALE" | b"LANG" => { fds.close_all(); self.cmd_locale(args_slice); }
            b"EXIT" => { fds.close_all(); self.cmd_exit(); }
            // Built-in ECHO: honours stdout redirection in the shell itself.
            b"ECHO" => {
                let fd = if fds.stdout_fd != 0xFF { fds.stdout_fd } else { 1 };
                let _ = syscall::sys_write(fd, args_slice);
                let _ = syscall::sys_write(fd, b"\r\n");
                fds.close_all();
            }
            b"CALL" => { fds.close_all(); self.cmd_call(trimmed); }
            b"VTDIAG" => {
                fds.close_all();
                unsafe { core::arch::asm!("mov rax, 99", "int 0x80", options(nostack)); }
                write_str(b"\r\n[VTDIAG] dumped\r\n");
            }
            _ => {
                write_str(b"\r\n");
                // (alias, target, argument prefix). RUNAS reuses the logon
                // binary with the `runas` mode argument (#40/#67).
                const ALIASES: &[(&[u8], &[u8], &[u8])] = &[
                    (b"HELP", b"COREHELP", b""), (b"DIR", b"COREDIR", b""), (b"CLS", b"CORECLS", b""),
                    (b"MD", b"COREMD", b""), (b"RD", b"CORERD", b""), (b"DEL", b"COREDEL", b""),
                    (b"REN", b"COREREN", b""), (b"COPY", b"CORECOPY", b""), (b"TYPE", b"CORETYPE", b""),
                    (b"TIME", b"DATETIME", b""), (b"DATE", b"DATETIME", b""),
                    (b"LOGON", b"NEOLOGON", b""), (b"RUNAS", b"NEOLOGON", b"runas "),
                ];
                let cmd = &cu[..cul];
                let alias = ALIASES.iter().find(|(a,_,_)| *a == cmd).map(|(_,t,p)| (*t,*p));
                let names = if let Some((target, _)) = alias { &[cmd, target] } else { &[cmd][..] };
                let arg_prefix = alias.map(|(_, p)| p).unwrap_or(b"");
                unsafe {
                    let d = ARGS_ADDR as *mut u8;
                    d.write_bytes(0, 256);
                    let mut n = 0usize;
                    let pl = arg_prefix.len().min(255);
                    core::ptr::copy_nonoverlapping(arg_prefix.as_ptr(), d, pl);
                    n += pl;
                    let al = args_slice.len().min(255 - n);
                    core::ptr::copy_nonoverlapping(args_slice.as_ptr(), d.add(n), al);
                    n += al;
                    d.add(n).write(0);
                }
                let mut ok = false;
                for name in names {
                    if let Ok(full) = self.resolve_path(name) {
                        let fs = core::str::from_utf8(&full[..full.iter().position(|&b|b==0).unwrap_or(full.len())]).unwrap_or("");
                        let iscd = {
                            let fb = fs.as_bytes();
                            fb.len() >= 7 && fb[fb.len()-7..].eq_ignore_ascii_case(b"\\CD.NXE")
                        };
                        let pk = (fds.stdin_fd as u64) | ((fds.stdout_fd as u64) << 8) | ((fds.stderr_fd as u64) << 16);
                        let mut ob = [0u8; 512];
                        let obp = to_ob_path(fs, &mut ob);
                        match syscall::sys_ob_create(obp, syscall::ob_type::PROCESS, None, pk) {
                            Ok(fd) => {
                                fds.close_all();
                                write_str(b"[OB "); write_u64(fd as u64); write_str(b"] "); write_str(cmd_slice); write_str(b"\r\n");
                                // Explicitly declare this child as the foreground process
                                // (Ctrl+C target) for this terminal. The kernel no longer
                                // infers it from ObWait, because NeoInit also waits on
                                // NeoShell and that would make Ctrl+C kill the shell.
                                let _ = syscall::sys_ob_set_info(fd, syscall::ob_set_info_class::SET_FOREGROUND, &[]);
                                let wait_res = syscall::sys_ob_wait(fd);
                                let wait_ok = wait_res.is_ok();
                                let mut close_now = wait_ok;
                                if !wait_ok {
                                    write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
                                    write_err(b"\r\n");
                                    // Never leave a live child orphaned after a
                                    // wait failure: terminate and confirm stop
                                    // before closing the handle.
                                    match syscall::ob_terminate_and_reap(fd, 5_000) {
                                        Ok(()) => { close_now = true; }
                                        Err(_) => {
                                            self.track_pending(fd);
                                            close_now = false;
                                        }
                                    }
                                } else if iscd {
                                    let mut rb = [0u8; 256];
                                    unsafe { core::ptr::copy_nonoverlapping(ARGS_ADDR as *const u8, rb.as_mut_ptr(), 256); }
                                    // CD publishes a NUL-padded buffer: trim NULs, not
                                    // just whitespace, so an empty result is truly empty.
                                    let r = libneodos::args::trim_ascii(&rb);
                                    if args_slice.is_empty() {
                                        // `cd` with no argument: CD published the cwd to display.
                                        if !r.is_empty() { write_str(b"\r\n"); write_str(r); write_str(b"\r\n"); }
                                    } else if !r.is_empty() {
                                        // Commit the canonical path published by CD. The kernel
                                        // re-validates existence and directory type atomically, so
                                        // a failure leaves the current directory untouched.
                                        let p = core::str::from_utf8(r).unwrap_or("");
                                        let mut committed = false;
                                        if let Ok(cf) = syscall::sys_ob_open("\\Global\\Info\\Cwd", syscall::ob_access::WRITE) {
                                            committed = syscall::sys_ob_set_info(cf, syscall::ob_set_info_class::SET_CWD, p.as_bytes()).is_ok();
                                            let _ = syscall::sys_close(cf);
                                        }
                                        if !committed { write_err(tr_id!(IDS_CD_NOT_FOUND).as_bytes()); write_err(b"\r\n"); }
                                    }
                                }
                                if close_now && syscall::sys_close(fd).is_err() {
                                    self.track_pending(fd);
                                    write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
                                    write_err(b"\r\n");
                                }
                                ok = true;
                            }
                            Err(_) => {
                                fds.close_all();
                                write_err(b"\r\n");
                                write_err(tr_id!(IDS_BAD_COMMAND).as_bytes());
                                write_err(b"\r\n");
                            }
                        }
                        break;
                    }
                }
                if !ok {
                    fds.close_all();
                    write_err(tr_id!(IDS_BAD_COMMAND).as_bytes()); write_err(b"\r\n");
                }
            }
        }
    }

    fn execute_pipeline(&mut self, line: &[u8], pp: &[usize]) {
        let nc = pp.len() + 1;
        if !self.reserve_pending_capacity(nc) {
            write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
            write_err(b"\r\n");
            return;
        }
        let mut rf = [0xFFu8; MAX_PIPELINE];
        let mut wf = [0xFFu8; MAX_PIPELINE];
        let mut cf = [0xFFu8; MAX_PIPELINE + 1];
        let mut spawned = 0usize;
        self.pipeline_seq = self.pipeline_seq.wrapping_add(1);
        let seq = self.pipeline_seq;
        let pid = self.pid;

        // Create all pipe pairs up front with names unique to this shell
        // process and pipeline (concurrent shells/pipelines must not collide
        // in the \Pipe namespace).
        let mut pipe_err = false;
        for i in 0..pp.len() {
            let mut fds = [0u64; 2];
            let mut name_buf = [0u8; 32];
            let name = make_pipe_name(&mut name_buf, pid, seq, i as u64);
            if syscall::sys_ob_create(name, 4, Some(&mut fds), 0).is_err() {
                pipe_err = true;
                break;
            }
            rf[i] = fds[0] as u8;
            wf[i] = fds[1] as u8;
        }
        if pipe_err {
            for j in 0..pp.len() {
                if rf[j] != 0xFF { let _ = syscall::sys_close(rf[j]); rf[j] = 0xFF; }
                if wf[j] != 0xFF { let _ = syscall::sys_close(wf[j]); wf[j] = 0xFF; }
            }
            write_err(b"\r\n");
            write_err(tr_id!(IDS_PIPE_ERROR).as_bytes());
            write_err(b"\r\n");
            return;
        }

        let mut err = false;
        let mut cs = 0usize;
        for ci in 0..nc {
            let ce = if ci < pp.len() { pp[ci] } else { line.len() };
            let sl = trim_ascii(&line[cs..ce]);
            cs = ce + 1;
            if sl.is_empty() {
                write_err(b"\r\n");
                write_err(tr_id!(IDS_PIPE_SYNTAX).as_bytes());
                write_err(b"\r\n");
                err = true;
                break;
            }
            let parsed = redir::parse_line(sl);
            if let Some(e) = parsed.error {
                write_err(b"\r\n");
                write_err(e.as_bytes());
                write_err(b"\r\n");
                err = true;
                break;
            }
            let cn = &parsed.cmd[..parsed.cmd_len];
            let ca = &parsed.args[..parsed.args_len];
            let pfds = parsed.fds;
            let mut cu = [0u8; 32];
            let cl = {
                let n = cn.len().min(31);
                cu[..n].copy_from_slice(&cn[..n]);
                make_ascii_uppercase(&mut cu[..n]);
                n
            };
            if BUILTINS.iter().any(|&bi| bi == &cu[..cl]) {
                pfds.close_all();
                write_err(b"\r\n");
                write_err(tr_id!(IDS_PIPE_BUILTIN).as_bytes());
                write_err(b"\r\n");
                err = true;
                break;
            }
            match self.resolve_path(&cu[..cl]) {
                Ok(full) => {
                    let fs = core::str::from_utf8(
                        &full[..full.iter().position(|&b| b == 0).unwrap_or(full.len())],
                    )
                    .unwrap_or("");
                    unsafe {
                        let d = ARGS_ADDR as *mut u8;
                        d.write_bytes(0, 256);
                        let n = ca.len().min(255);
                        core::ptr::copy_nonoverlapping(ca.as_ptr(), d, n);
                        d.add(n).write(0);
                    }
                    let si = if pfds.stdin_fd != 0xFF {
                        pfds.stdin_fd
                    } else if ci == 0 {
                        0xFF
                    } else {
                        rf[ci - 1]
                    };
                    let so = if pfds.stdout_fd != 0xFF {
                        pfds.stdout_fd
                    } else if ci == nc - 1 {
                        0xFF
                    } else {
                        wf[ci]
                    };
                    let se = if pfds.stderr_fd != 0xFF { pfds.stderr_fd } else { 0xFF };
                    let pk = (si as u64) | ((so as u64) << 8) | ((se as u64) << 16);
                    let mut ob = [0u8; 512];
                    match syscall::sys_ob_create(
                        to_ob_path(fs, &mut ob),
                        syscall::ob_type::PROCESS,
                        None,
                        pk,
                    ) {
                        Ok(fd) => {
                            pfds.close_all();
                            if spawned < cf.len() {
                                cf[spawned] = fd;
                                spawned += 1;
                            } else {
                                let _ = syscall::sys_close(fd);
                            }
                            write_str(b"\r\n[");
                            write_u64(0);
                            write_str(b"] ");
                            write_str(cn);
                            write_str(b"\r\n");
                        }
                        Err(_) => {
                            pfds.close_all();
                            write_err(b"\r\nBad command or file name\r\n");
                            err = true;
                            break;
                        }
                    }
                }
                Err(_) => {
                    pfds.close_all();
                    write_err(b"\r\nBad command or file name\r\n");
                    err = true;
                    break;
                }
            }
            // The parent must not keep any pipe end that a child now owns:
            // otherwise EOF never reaches the next stage and waits deadlock.
            if ci > 0 && rf[ci - 1] != 0xFF {
                let _ = syscall::sys_close(rf[ci - 1]);
                rf[ci - 1] = 0xFF;
            }
            if ci < pp.len() && wf[ci] != 0xFF {
                let _ = syscall::sys_close(wf[ci]);
                wf[ci] = 0xFF;
            }
        }

        // Close every remaining parent pipe end before activation/waiting so
        // readers see EOF and writers see EPIPE even on a partial spawn error.
        for j in 0..pp.len() {
            if rf[j] != 0xFF { let _ = syscall::sys_close(rf[j]); rf[j] = 0xFF; }
            if wf[j] != 0xFF { let _ = syscall::sys_close(wf[j]); wf[j] = 0xFF; }
        }

        if err {
            // Partial pipeline: terminate and reap already-created (still
            // suspended) children so nothing is left orphaned or blocked.
            let wait_failed = terminate_children(&mut cf, spawned);
            for i in 0..spawned {
                if cf[i] != 0xFF { self.track_pending(cf[i]); }
            }
            if wait_failed || self.has_pending() {
                write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
                write_err(b"\r\n");
            }
            return;
        }

        // Every stage is fully set up (args, streams, handles). Publish all
        // initial threads Ready before waiting so writers and readers run
        // concurrently: waiting sequentially would deadlock any stage that
        // fills its pipe while later stages are still Suspended.
        let mut activate_failed = false;
        for i in 0..spawned {
            let fd = cf[i];
            if fd == 0xFF { continue; }
            if syscall::sys_ob_set_info(
                fd,
                syscall::ob_set_info_class::PROCESS_ACTIVATE,
                &[],
            )
            .is_err()
            {
                activate_failed = true;
                break;
            }
        }
        if activate_failed {
            write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
            write_err(b"\r\n");
            let wait_failed = terminate_children(&mut cf, spawned);
            for i in 0..spawned {
                if cf[i] != 0xFF { self.track_pending(cf[i]); }
            }
            if wait_failed || self.has_pending() {
                write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
                write_err(b"\r\n");
            }
            return;
        }

        // Wait for ALL spawned children and close every child handle. A wait
        // failure is reported, not ignored.
        let mut wait_failed = false;
        for i in 0..spawned {
            let fd = cf[i];
            if fd == 0xFF { continue; }
            if syscall::sys_ob_wait(fd).is_err() {
                wait_failed = true;
                // A failed wait does not prove the child stopped: terminate
                // and confirm within a bound before closing/forgetting it.
                if syscall::ob_terminate_and_reap(fd, 5_000).is_err() {
                    // Keep the handle pending (not 0xFF) so the failure is
                    // visible and the child is not silently orphaned.
                    continue;
                }
            }
            if syscall::sys_close(fd).is_err() {
                wait_failed = true;
            } else {
                cf[i] = 0xFF;
            }
        }
        for i in 0..spawned {
            if cf[i] != 0xFF {
                self.track_pending(cf[i]);
            }
        }
        if wait_failed || self.has_pending() {
            write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
            write_err(b"\r\n");
        }
    }

    fn cmd_cwd(&self) {
        let mut b = [0u8; 256];
        match syscall::sys_getcwd(&mut b) { Ok(n) if n>0 => { write_str(b"\r\n"); write_str(&b[..n]); write_str(b"\r\n"); } _ => { write_str(b"\r\nC:\\\r\n"); } }
    }

    fn cmd_set(&mut self, line: &[u8]) {
        let r = after_first_token(line);
        let mut rb = [0u8; 128]; let rl = r.len().min(127); rb[..rl].copy_from_slice(&r[..rl]);
        let rs = &rb[..rl];
        if rs.is_empty() {
            write_str(b"\r\n");
            for i in 0..self.env_count { write_str(&self.env[i].key[..self.env[i].key_len]); write_str(b"="); write_str(&self.env[i].val[..self.env[i].val_len]); write_str(b"\r\n"); }
            return;
        }
        if let Some(e) = rs.iter().position(|&b| b==b'=') {
            let k = &rs[..e]; let v = &rs[e+1..];
            let mut ku = [0u8; 32]; let kl = k.len().min(31); ku[..kl].copy_from_slice(&k[..kl]); make_ascii_uppercase(&mut ku[..kl]);
            self.env_set(&ku[..kl], v); write_str(b"\r\n");
        } else {
            let mut ku = [0u8; 32]; let kl = rs.len().min(31); ku[..kl].copy_from_slice(&rs[..kl]); make_ascii_uppercase(&mut ku[..kl]);
            match self.env_get(&ku[..kl]) { Some(v) => { write_str(b"\r\n"); write_str(v); write_str(b"\r\n"); } None => { write_str(b"\r\n"); } }
        }
    }

    fn cmd_exit(&mut self) {
        self.retry_pending();
        if self.has_pending() {
            write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
            write_err(b"\r\n");
            return;
        }
        syscall::sys_exit(0)
    }

    /// `LOCALE` built-in — inspect and change the system locale at runtime.
    ///
    /// * `LOCALE`              show the active locale
    /// * `LOCALE LIST`         list installed locales
    /// * `LOCALE SET <tag>`    change the locale and reload all tables
    fn cmd_locale(&mut self, args: &[u8]) {
        let a = trim_ascii(args);
        if a.is_empty() {
            write_str(b"\r\n");
            write_str(tr_id!(IDS_LOCALE_CURRENT).as_bytes());
            write_str(i18n::i18n_language().as_bytes());
            write_str(b"\r\n");
            return;
        }
        let (sub, rest) = match a.iter().position(|&b| b == b' ' || b == b'\t') {
            Some(p) => (&a[..p], trim_ascii(&a[p + 1..])),
            None => (a, &[][..]),
        };
        if sub.eq_ignore_ascii_case(b"list") {
            write_str(b"\r\n");
            write_str(tr_id!(IDS_LOCALE_AVAILABLE).as_bytes());
            write_str(b"\r\n");
            let locales = i18n::i18n_available_locales();
            for loc in locales.split(';') {
                if !loc.is_empty() {
                    write_str(b"  ");
                    write_str(loc.as_bytes());
                    write_str(b"\r\n");
                }
            }
            return;
        }
        if sub.eq_ignore_ascii_case(b"set") && !rest.is_empty() {
            let tag = match core::str::from_utf8(rest) {
                Ok(s) => s,
                Err(_) => { write_err(b"\r\n"); write_err(tr_id!(IDS_LOCALE_SET_ERR).as_bytes()); write_err(b"\r\n"); return; }
            };
            let key = "\\Registry\\Machine\\System\\CurrentControlSet\\Control\\Locale";
            let mut ok = false;
            if let Ok(fd) = syscall::sys_cm_open_key(key) {
                ok = syscall::sys_cm_set_value(fd, "Language", syscall::REG_SZ, tag.as_bytes()).is_ok();
                let _ = syscall::sys_close(fd);
            }
            if ok {
                i18n::i18n_set_language(tag);
                i18n::i18n_reload_all();
                write_str(b"\r\n");
                write_str(tr_id!(IDS_LOCALE_SET_OK).as_bytes());
                write_str(i18n::i18n_language().as_bytes());
                write_str(b"\r\n");
            } else {
                write_err(b"\r\n");
                write_err(tr_id!(IDS_LOCALE_SET_ERR).as_bytes());
                write_err(b"\r\n");
            }
            return;
        }
        write_str(b"\r\n");
        write_str(tr_id!(IDS_LOCALE_USAGE).as_bytes());
        write_str(b"\r\n");
    }

    fn cmd_call(&mut self, line: &[u8]) {
        let r = after_first_token(line);
        if r.is_empty() { write_str(b"\r\n"); write_str(tr_id!(IDS_CALL_USAGE).as_bytes()); write_str(b"\r\n"); return; }
        let dr = self.get_drive();
        let mut fp = [0u8; 260]; let mut pos = 0;
        fp[pos]=dr; pos+=1; fp[pos]=b':'; pos+=1;
        if r[0]!=b'\\'&&r[0]!=b'/' {
            let mut cb = [0u8; 256];
            if let Ok(n) = syscall::sys_getcwd(&mut cb) {
                if n>0 { let cwd=&cb[..n]; if cwd.len()>2 { for &b in cwd.iter().skip(2) { if pos<255 { fp[pos]=b; pos+=1; } } } if pos>2&&fp[pos-1]!=b'\\'&&pos<255 { fp[pos]=b'\\'; pos+=1; } }
            }
        }
        for &b in r { if pos<255 { fp[pos]=b; pos+=1; } }
        let fs = core::str::from_utf8(&fp[..pos]).unwrap_or("");
        let mut ob = [0u8; 512];
        let fd = match syscall::sys_ob_open(to_ob_path(fs,&mut ob), syscall::ob_access::READ) {
            Ok(f) => f, Err(_) => { write_err(b"\r\n"); write_err(tr_id!(IDS_CALL_NOT_FOUND).as_bytes()); write_err(b"\r\n"); return; }
        };
        let mut ct = [0u8; 4096];
        let rl = match syscall::sys_ob_query_info(fd, syscall::ObInfoClass::ReadContent, &mut ct) {
            Ok(n) => n, Err(_) => { let _=syscall::sys_close(fd); write_err(b"\r\n"); write_err(tr_id!(IDS_CALL_READ_ERROR).as_bytes()); write_err(b"\r\n"); return; }
        };
        let _ = syscall::sys_close(fd);
        let mut ls = 0usize;
        while ls < rl {
            let mut le = ls; while le < rl && ct[le]!=b'\n' { le+=1; }
            let rl2 = trim_ascii(&ct[ls..le]); ls = le+1;
            if rl2.is_empty() || rl2[0]==b':' || rl2[0]==b'@' { continue; }
            if rl2.eq_ignore_ascii_case(b"pause") { write_str(tr_id!(IDS_PROMPT_PAUSE).as_bytes()); write_str(b"\r\n"); let _ = syscall::sys_read(0, &mut [0;1]); continue; }
            self.execute_line(rl2);
        }
    }
}
