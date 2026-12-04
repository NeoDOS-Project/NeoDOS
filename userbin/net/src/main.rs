//! `net` — NT-style local account management.
//!
//! `NET USER` lists accounts, `NET USER <usuario>` shows one account, and the
//! `/ADD`, `/DELETE`, password and `/ADMIN`|`/STANDARD` forms create, delete
//! and modify SAM accounts. Mutations are admin-only in the kernel
//! (`SamCreateUser`/`SamSetUser`/`SamDeleteUser` on `\Security\Sam`).
//!
//! SAM is RAM-only: account changes are lost on reboot.

#![no_std]
#![no_main]

use libneodos::args;
use libneodos::i18n;
use libneodos::syscall::{
    self, EEXIST, EINVAL, ENOENT, EPERM, ObSamUserInfo, SAM_FLAG_ADMIN, SAM_FLAG_DISABLED,
    SAM_FLAG_LOCKED,
};
use libneodos::tr_id;

const APP_NAME: &str = "net";
const IDS_MSG_USAGE: u32 = i18n::key_id("net.msg.usage");
const IDS_PROMPT_PASSWORD: u32 = i18n::key_id("net.prompt.password");
const IDS_PROMPT_CONFIRM: u32 = i18n::key_id("net.prompt.confirm");
const IDS_ERR_PASSWORD_MISMATCH: u32 = i18n::key_id("net.err.password.mismatch");
const IDS_ERR_PERMISSION: u32 = i18n::key_id("net.err.permission");
const IDS_ERR_NO_SUCH_USER: u32 = i18n::key_id("net.err.no.such.user");
const IDS_ERR_USER_EXISTS: u32 = i18n::key_id("net.err.user.exists");
const IDS_ERR_INVALID_CREDENTIALS: u32 = i18n::key_id("net.err.invalid.credentials");
const IDS_ERR_GENERIC: u32 = i18n::key_id("net.err.generic");
const IDS_MSG_COMMAND_FAILED: u32 = i18n::key_id("net.msg.command.failed");
const IDS_MSG_SUCCESS_PREFIX: u32 = i18n::key_id("net.msg.success.prefix");
const IDS_MSG_ACTION_DELETED: u32 = i18n::key_id("net.msg.action.deleted");
const IDS_MSG_ACTION_CREATED: u32 = i18n::key_id("net.msg.action.created");
const IDS_MSG_ACTION_UPDATED: u32 = i18n::key_id("net.msg.action.updated");
const IDS_MSG_SUCCESS_MID: u32 = i18n::key_id("net.msg.success.mid");
const IDS_MSG_SUCCESS_ADMIN: u32 = i18n::key_id("net.msg.success.admin");
const IDS_MSG_SUCCESS_STANDARD: u32 = i18n::key_id("net.msg.success.standard");
const IDS_MSG_SUCCESS_PLAIN: u32 = i18n::key_id("net.msg.success.plain");
const IDS_MSG_COMMAND_OK: u32 = i18n::key_id("net.msg.command.ok");
const IDS_MSG_LIST_HEADER: u32 = i18n::key_id("net.msg.list.header");
const IDS_MSG_GROUP_ADMIN: u32 = i18n::key_id("net.msg.group.admin");
const IDS_MSG_GROUP_STANDARD: u32 = i18n::key_id("net.msg.group.standard");
const IDS_MSG_DISABLED_SUFFIX: u32 = i18n::key_id("net.msg.disabled.suffix");
const IDS_MSG_SHOW_HEADER: u32 = i18n::key_id("net.msg.show.header");
const IDS_FIELD_USERNAME: u32 = i18n::key_id("net.field.username");
const IDS_FIELD_FULLNAME: u32 = i18n::key_id("net.field.fullname");
const IDS_FIELD_SID: u32 = i18n::key_id("net.field.sid");
const IDS_FIELD_ACTIVE: u32 = i18n::key_id("net.field.active");
const IDS_MSG_YES: u32 = i18n::key_id("net.msg.yes");
const IDS_MSG_NO: u32 = i18n::key_id("net.msg.no");
const IDS_FIELD_GROUP: u32 = i18n::key_id("net.field.group");
const IDS_MSG_GROUP_USERS_ADMINS: u32 = i18n::key_id("net.msg.group.users.admins");
const IDS_MSG_GROUP_USERS: u32 = i18n::key_id("net.msg.group.users");
const IDS_ERR_BAD_SYNTAX: u32 = i18n::key_id("net.err.bad.syntax");
const IDS_ERR_INVALID_USERNAME: u32 = i18n::key_id("net.err.invalid.username");
const IDS_ERR_EXCLUSIVE_ADMIN_STANDARD: u32 = i18n::key_id("net.err.exclusive.admin.standard");
const IDS_ERR_UNKNOWN_OPTION: u32 = i18n::key_id("net.err.unknown.option");
const IDS_ERR_EXCLUSIVE_ADD_DELETE: u32 = i18n::key_id("net.err.exclusive.add.delete");
const IDS_ERR_DELETE_NO_EXTRA: u32 = i18n::key_id("net.err.delete.no.extra");
const IDS_ERR_PASSWORD_EMPTY: u32 = i18n::key_id("net.err.password.empty");

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_dec(v: i64) {
    let mut buf = [0u8; 24];
    let mut i = buf.len();
    let mut n = v.unsigned_abs();
    if n == 0 {
        i -= 1;
        buf[i] = b'0';
    }
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    if v < 0 {
        i -= 1;
        buf[i] = b'-';
    }
    write_str(&buf[i..]);
}

fn eq_ignore_case(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| x.eq_ignore_ascii_case(y))
}

fn field(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

/// Write `value` padded to `width` columns (truncating when longer).
fn write_padded(value: &[u8], width: usize) {
    let len = value.len().min(width.saturating_sub(1));
    write_str(&value[..len]);
    for _ in len..width {
        write_str(b" ");
    }
}

/// Format a binary SID (`rev, count, authority[6], sub[4]...`) into `out`.
fn format_sid(bytes: &[u8], len: usize, out: &mut [u8; 48]) -> usize {
    if len < 8 {
        return 0;
    }
    let mut p = 0usize;
    let push = |s: &[u8], out: &mut [u8; 48], p: &mut usize| {
        for &b in s {
            if *p < out.len() {
                out[*p] = b;
                *p += 1;
            }
        }
    };
    push(b"S-", out, &mut p);
    let mut rev = [0u8; 4];
    let mut rn = rev.len();
    let mut rv = bytes[0] as u64;
    if rv == 0 {
        rn -= 1;
        rev[rn] = b'0';
    }
    while rv > 0 {
        rn -= 1;
        rev[rn] = b'0' + (rv % 10) as u8;
        rv /= 10;
    }
    push(&rev[rn..], out, &mut p);
    push(b"-", out, &mut p);
    let authority = u64::from_be_bytes([
        0, 0, bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let mut num = [0u8; 20];
    let mut n = num.len();
    let mut v = authority;
    if v == 0 {
        n -= 1;
        num[n] = b'0';
    }
    while v > 0 {
        n -= 1;
        num[n] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    push(&num[n..], out, &mut p);
    let count = (bytes[1] as usize).min((len.saturating_sub(8)) / 4);
    for i in 0..count {
        push(b"-", out, &mut p);
        let mut sub = [0u8; 20];
        let mut sn = sub.len();
        let mut sv = u32::from_le_bytes([
            bytes[8 + i * 4],
            bytes[9 + i * 4],
            bytes[10 + i * 4],
            bytes[11 + i * 4],
        ]) as u64;
        if sv == 0 {
            sn -= 1;
            sub[sn] = b'0';
        }
        while sv > 0 {
            sn -= 1;
            sub[sn] = b'0' + (sv % 10) as u8;
            sv /= 10;
        }
        push(&sub[sn..], out, &mut p);
    }
    p
}

fn read_line(buf: &mut [u8], mask: bool) -> usize {
    let mut len = 0usize;
    loop {
        let mut byte = [0u8; 1];
        match syscall::sys_read(0, &mut byte) {
            Ok(1) => {}
            _ => continue,
        }
        match byte[0] {
            b'\r' | b'\n' => {
                write_str(b"\r\n");
                return len;
            }
            0x08 | 0x7F => {
                if len > 0 {
                    len -= 1;
                    write_str(b"\x08 \x08");
                }
            }
            c if c >= 0x20 => {
                if len + 1 < buf.len() {
                    buf[len] = c;
                    len += 1;
                    if mask {
                        write_str(b"*");
                    } else {
                        write_str(&[c]);
                    }
                }
            }
            _ => {}
        }
    }
}

fn prompt_password(password: &mut [u8]) -> usize {
    write_str(tr_id!(IDS_PROMPT_PASSWORD).as_bytes());
    let len = read_line(password, true);
    if len == 0 {
        return 0;
    }
    let mut confirm = [0u8; 64];
    write_str(tr_id!(IDS_PROMPT_CONFIRM).as_bytes());
    let clen = read_line(&mut confirm, true);
    if clen != len || confirm[..clen] != password[..len] {
        write_str(tr_id!(IDS_ERR_PASSWORD_MISMATCH).as_bytes());
        return 0;
    }
    len
}

fn failure(e: i64) -> ! {
    match e {
        EPERM => write_str(tr_id!(IDS_ERR_PERMISSION).as_bytes()),
        ENOENT => write_str(tr_id!(IDS_ERR_NO_SUCH_USER).as_bytes()),
        EEXIST => write_str(tr_id!(IDS_ERR_USER_EXISTS).as_bytes()),
        EINVAL => write_str(tr_id!(IDS_ERR_INVALID_CREDENTIALS).as_bytes()),
        _ => {
            write_str(tr_id!(IDS_ERR_GENERIC).as_bytes());
            write_dec(e);
            write_str(b").\r\n");
        }
    }
    write_str(tr_id!(IDS_MSG_COMMAND_FAILED).as_bytes());
    syscall::sys_exit(1);
}

fn success(action: &[u8], username: &str, admin: Option<bool>) {
    write_str(tr_id!(IDS_MSG_SUCCESS_PREFIX).as_bytes());
    write_str(action);
    write_str(tr_id!(IDS_MSG_SUCCESS_MID).as_bytes());
    write_str(username.as_bytes());
    match admin {
        Some(true) => write_str(tr_id!(IDS_MSG_SUCCESS_ADMIN).as_bytes()),
        Some(false) => write_str(tr_id!(IDS_MSG_SUCCESS_STANDARD).as_bytes()),
        None => write_str(tr_id!(IDS_MSG_SUCCESS_PLAIN).as_bytes()),
    }
    write_str(tr_id!(IDS_MSG_COMMAND_OK).as_bytes());
}

fn empty_info() -> ObSamUserInfo {
    ObSamUserInfo {
        username: [0u8; 32],
        full_name: [0u8; 48],
        sid: [0u8; 40],
        flags: 0,
        sid_len: 0,
        _pad: [0u8; 3],
    }
}

fn list_users(entries: &[ObSamUserInfo], count: usize) {
    write_str(tr_id!(IDS_MSG_LIST_HEADER).as_bytes());
    write_str(b"-------------------------------------------------------------------------------\r\n");
    for info in entries.iter().take(count) {
        let name = field(&info.username);
        let full = field(&info.full_name);
        write_padded(name, 24);
        write_padded(full, 28);
        if info.flags & SAM_FLAG_ADMIN != 0 {
            write_str(tr_id!(IDS_MSG_GROUP_ADMIN).as_bytes());
        } else {
            write_str(tr_id!(IDS_MSG_GROUP_STANDARD).as_bytes());
        }
        if info.flags & SAM_FLAG_DISABLED != 0 || info.flags & SAM_FLAG_LOCKED != 0 {
            write_str(tr_id!(IDS_MSG_DISABLED_SUFFIX).as_bytes());
        }
        write_str(b"\r\n");
    }
    write_str(b"\r\n");
    write_str(tr_id!(IDS_MSG_COMMAND_OK).as_bytes());
}

fn show_user(entries: &[ObSamUserInfo], count: usize, username: &str) {
    let wanted = username.as_bytes();
    let found = entries
        .iter()
        .take(count)
        .find(|info| eq_ignore_case(field(&info.username), wanted));
    let Some(info) = found else {
        write_str(tr_id!(IDS_ERR_NO_SUCH_USER).as_bytes());
        syscall::sys_exit(1);
    };
    let mut sid = [0u8; 48];
    let sid_len = format_sid(&info.sid, info.sid_len as usize, &mut sid);
    let active = info.flags & (SAM_FLAG_DISABLED | SAM_FLAG_LOCKED) == 0;

    write_str(tr_id!(IDS_MSG_SHOW_HEADER).as_bytes());
    write_str(field(&info.username));
    write_str(b"\r\n\r\n");
    write_str(tr_id!(IDS_FIELD_USERNAME).as_bytes());
    write_str(field(&info.username));
    write_str(tr_id!(IDS_FIELD_FULLNAME).as_bytes());
    write_str(field(&info.full_name));
    write_str(tr_id!(IDS_FIELD_SID).as_bytes());
    write_str(&sid[..sid_len]);
    write_str(tr_id!(IDS_FIELD_ACTIVE).as_bytes());
    let state = if active {
        tr_id!(IDS_MSG_YES)
    } else {
        tr_id!(IDS_MSG_NO)
    };
    write_str(state.as_bytes());
    write_str(tr_id!(IDS_FIELD_GROUP).as_bytes());
    let group = if info.flags & SAM_FLAG_ADMIN != 0 {
        tr_id!(IDS_MSG_GROUP_USERS_ADMINS)
    } else {
        tr_id!(IDS_MSG_GROUP_USERS)
    };
    write_str(group.as_bytes());
    write_str(b"\r\n\r\n");
    write_str(tr_id!(IDS_MSG_COMMAND_OK).as_bytes());
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("net");
    let _ = i18n::i18n_load(APP_NAME);
    let raw = args::read_args();
    let line = args::trim_ascii(&raw);
    if line.is_empty() {
        write_str(tr_id!(IDS_MSG_USAGE).as_bytes());
        syscall::sys_exit(1);
    }

    let mut toks: [&[u8]; 8] = [&[]; 8];
    let mut ntok = 0usize;
    for word in line.split(|b| *b == b' ' || *b == b'\t') {
        if word.is_empty() {
            continue;
        }
        if ntok == toks.len() {
            break;
        }
        toks[ntok] = word;
        ntok += 1;
    }

    // The shell passes the arguments after the command name (`USER ...`).
    if args::is_help_flag(toks[0])
        || (ntok >= 2 && args::is_help_flag(toks[1]))
    {
        write_str(tr_id!(IDS_MSG_USAGE).as_bytes());
        syscall::sys_exit(0);
    }
    if ntok < 1 || !eq_ignore_case(toks[0], b"USER") {
        write_str(tr_id!(IDS_ERR_BAD_SYNTAX).as_bytes());
        write_str(tr_id!(IDS_MSG_USAGE).as_bytes());
        syscall::sys_exit(1);
    }

    if ntok == 1 {
        let mut entries = [empty_info(); 64];
        match syscall::ob_sam_list_users(&mut entries) {
            Ok(count) => list_users(&entries, count),
            Err(e) => failure(e),
        }
        syscall::sys_exit(0);
    }

    let username = match core::str::from_utf8(toks[1]) {
        Ok(name) if !name.is_empty() => name,
        _ => {
            write_str(tr_id!(IDS_ERR_INVALID_USERNAME).as_bytes());
            syscall::sys_exit(1);
        }
    };

    let mut add = false;
    let mut delete = false;
    let mut admin_flag: Option<bool> = None;
    let mut password_arg: Option<&[u8]> = None;
    for token in &toks[2..ntok] {
        if eq_ignore_case(token, b"/ADD") {
            add = true;
        } else if eq_ignore_case(token, b"/DELETE") {
            delete = true;
        } else if eq_ignore_case(token, b"/ADMIN") {
            if admin_flag == Some(false) {
                write_str(tr_id!(IDS_ERR_EXCLUSIVE_ADMIN_STANDARD).as_bytes());
                syscall::sys_exit(1);
            }
            admin_flag = Some(true);
        } else if eq_ignore_case(token, b"/STANDARD") {
            if admin_flag == Some(true) {
                write_str(tr_id!(IDS_ERR_EXCLUSIVE_ADMIN_STANDARD).as_bytes());
                syscall::sys_exit(1);
            }
            admin_flag = Some(false);
        } else if token.first() == Some(&b'/') {
            write_str(tr_id!(IDS_ERR_UNKNOWN_OPTION).as_bytes());
            write_str(tr_id!(IDS_MSG_USAGE).as_bytes());
            syscall::sys_exit(1);
        } else if password_arg.is_none() {
            password_arg = Some(token);
        }
    }
    if add && delete {
        write_str(tr_id!(IDS_ERR_EXCLUSIVE_ADD_DELETE).as_bytes());
        syscall::sys_exit(1);
    }

    // `NET USER <usuario>`: account details.
    if !add && !delete && admin_flag.is_none() && password_arg.is_none() {
        let mut entries = [empty_info(); 64];
        match syscall::ob_sam_list_users(&mut entries) {
            Ok(count) => show_user(&entries, count, username),
            Err(e) => failure(e),
        }
        syscall::sys_exit(0);
    }

    // Check the caller before asking for a password: non-admin sessions must
    // fail fast (the kernel enforces it again for every operation).
    if let Ok(token) = syscall::ob_query_token_info() {
        if token.is_admin == 0 {
            failure(EPERM);
        }
    }

    if delete {
        if password_arg.is_some() || admin_flag.is_some() {
            write_str(tr_id!(IDS_ERR_DELETE_NO_EXTRA).as_bytes());
            syscall::sys_exit(1);
        }
        if let Err(e) = syscall::ob_sam_delete_user(username) {
            failure(e);
        }
        success(tr_id!(IDS_MSG_ACTION_DELETED).as_bytes(), username, None);
        syscall::sys_exit(0);
    }

    let mut password_buf = [0u8; 64];
    let password_len = match password_arg {
        Some(p) => {
            let len = p.len().min(password_buf.len());
            password_buf[..len].copy_from_slice(&p[..len]);
            len
        }
        None => 0,
    };

    if add {
        let len = if password_len > 0 {
            password_len
        } else {
            prompt_password(&mut password_buf)
        };
        if len == 0 {
            write_str(tr_id!(IDS_ERR_PASSWORD_EMPTY).as_bytes());
            syscall::sys_exit(1);
        }
        if let Err(e) =
            syscall::ob_sam_create_user(username, &password_buf[..len], admin_flag.unwrap_or(false))
        {
            failure(e);
        }
        success(
            tr_id!(IDS_MSG_ACTION_CREATED).as_bytes(),
            username,
            Some(admin_flag.unwrap_or(false)),
        );
        syscall::sys_exit(0);
    }

    // Modify: at least a password or an admin/standard flag is present.
    let change_password = password_arg.is_some();
    if change_password && password_len == 0 {
        write_str(tr_id!(IDS_ERR_PASSWORD_EMPTY).as_bytes());
        syscall::sys_exit(1);
    }
    let new_password = if change_password {
        Some(&password_buf[..password_len])
    } else {
        None
    };
    if let Err(e) = syscall::ob_sam_set_user(username, new_password, admin_flag) {
        failure(e);
    }
    success(
        tr_id!(IDS_MSG_ACTION_UPDATED).as_bytes(),
        username,
        admin_flag,
    );
    syscall::sys_exit(0);
}
