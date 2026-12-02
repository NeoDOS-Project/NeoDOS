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
use libneodos::syscall::{
    self, EEXIST, EINVAL, ENOENT, EPERM, ObSamUserInfo, SAM_FLAG_ADMIN, SAM_FLAG_DISABLED,
    SAM_FLAG_LOCKED,
};

const USAGE: &[u8] = b"Uso:\r\n\
  NET USER\r\n\
  NET USER <usuario>\r\n\
  NET USER <usuario> [<password>] /ADD [/ADMIN]\r\n\
  NET USER <usuario> [<password>] [/ADMIN|/STANDARD]\r\n\
  NET USER <usuario> /DELETE\r\n\
\r\n\
  /ADD       crea la cuenta\r\n\
  /DELETE    elimina la cuenta\r\n\
  /ADMIN     la hace administradora (o la promueve)\r\n\
  /STANDARD  la deja como usuario estandar\r\n\
  /?         muestra esta ayuda\r\n\
\r\n\
Sin <password> se solicita por teclado. /ADMIN y /STANDARD son excluyentes.\r\n\
SAM es RAM-only: los cambios desaparecen al reiniciar.\r\n";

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
    write_str(b"Password: ");
    let len = read_line(password, true);
    if len == 0 {
        return 0;
    }
    let mut confirm = [0u8; 64];
    write_str(b"Confirmar password: ");
    let clen = read_line(&mut confirm, true);
    if clen != len || confirm[..clen] != password[..len] {
        write_str(b"Error: las passwords no coinciden.\r\n");
        return 0;
    }
    len
}

fn failure(e: i64) -> ! {
    match e {
        EPERM => write_str(
            b"Error: operacion no permitida (se requiere administrador o la cuenta esta protegida).\r\n",
        ),
        ENOENT => write_str(b"Error: la cuenta no existe.\r\n"),
        EEXIST => write_str(b"Error: la cuenta ya existe.\r\n"),
        EINVAL => write_str(b"Error: nombre de usuario o password no valido.\r\n"),
        _ => {
            write_str(b"Error: la operacion fallo (errno ");
            write_dec(e);
            write_str(b").\r\n");
        }
    }
    write_str(b"El comando no se completo correctamente.\r\n");
    syscall::sys_exit(1);
}

fn success(action: &[u8], username: &str, admin: Option<bool>) {
    write_str(b"Se ha ");
    write_str(action);
    write_str(b" la cuenta de usuario '");
    write_str(username.as_bytes());
    match admin {
        Some(true) => write_str(b"' (administrador).\r\n"),
        Some(false) => write_str(b"' (usuario estandar).\r\n"),
        None => write_str(b"'.\r\n"),
    }
    write_str(b"El comando se completo correctamente.\r\n");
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
    write_str(b"Cuentas de usuario locales\r\n\r\n");
    write_str(b"-------------------------------------------------------------------------------\r\n");
    for info in entries.iter().take(count) {
        let name = field(&info.username);
        let full = field(&info.full_name);
        write_padded(name, 24);
        write_padded(full, 28);
        if info.flags & SAM_FLAG_ADMIN != 0 {
            write_str(b"Administrador");
        } else {
            write_str(b"Usuario estandar");
        }
        if info.flags & SAM_FLAG_DISABLED != 0 || info.flags & SAM_FLAG_LOCKED != 0 {
            write_str(b" (deshabilitada)");
        }
        write_str(b"\r\n");
    }
    write_str(b"\r\nEl comando se completo correctamente.\r\n");
}

fn show_user(entries: &[ObSamUserInfo], count: usize, username: &str) {
    let wanted = username.as_bytes();
    let found = entries
        .iter()
        .take(count)
        .find(|info| eq_ignore_case(field(&info.username), wanted));
    let Some(info) = found else {
        write_str(b"Error: la cuenta no existe.\r\n");
        syscall::sys_exit(1);
    };
    let mut sid = [0u8; 48];
    let sid_len = format_sid(&info.sid, info.sid_len as usize, &mut sid);
    let active = info.flags & (SAM_FLAG_DISABLED | SAM_FLAG_LOCKED) == 0;

    write_str(b"Informacion de la cuenta de usuario: ");
    write_str(field(&info.username));
    write_str(b"\r\n\r\n");
    write_str(b"Nombre de usuario            ");
    write_str(field(&info.username));
    write_str(b"\r\nNombre completo              ");
    write_str(field(&info.full_name));
    write_str(b"\r\nSID                          ");
    write_str(&sid[..sid_len]);
    write_str(b"\r\nCuenta activa                ");
    write_str(if active { b"Si" } else { b"No" });
    write_str(b"\r\nGrupo local                  ");
    write_str(if info.flags & SAM_FLAG_ADMIN != 0 {
        b"Usuarios, Administradores"
    } else {
        b"Usuarios"
    });
    write_str(b"\r\n\r\nEl comando se completo correctamente.\r\n");
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let raw = args::read_args();
    let line = args::trim_ascii(&raw);
    if line.is_empty() {
        write_str(USAGE);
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
        write_str(USAGE);
        syscall::sys_exit(0);
    }
    if ntok < 1 || !eq_ignore_case(toks[0], b"USER") {
        write_str(b"Sintaxis incorrecta. Use NET USER <usuario> /ADD [/ADMIN].\r\n");
        write_str(USAGE);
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
            write_str(b"Error: nombre de usuario no valido.\r\n");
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
                write_str(b"Error: /ADMIN y /STANDARD son excluyentes.\r\n");
                syscall::sys_exit(1);
            }
            admin_flag = Some(true);
        } else if eq_ignore_case(token, b"/STANDARD") {
            if admin_flag == Some(true) {
                write_str(b"Error: /ADMIN y /STANDARD son excluyentes.\r\n");
                syscall::sys_exit(1);
            }
            admin_flag = Some(false);
        } else if token.first() == Some(&b'/') {
            write_str(b"Error: opcion no reconocida.\r\n");
            write_str(USAGE);
            syscall::sys_exit(1);
        } else if password_arg.is_none() {
            password_arg = Some(token);
        }
    }
    if add && delete {
        write_str(b"Error: /ADD y /DELETE son excluyentes.\r\n");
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
            write_str(b"Error: /DELETE no admite password ni /ADMIN|/STANDARD.\r\n");
            syscall::sys_exit(1);
        }
        if let Err(e) = syscall::ob_sam_delete_user(username) {
            failure(e);
        }
        success(b"eliminado", username, None);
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
            write_str(b"Error: la password no puede estar vacia.\r\n");
            syscall::sys_exit(1);
        }
        if let Err(e) =
            syscall::ob_sam_create_user(username, &password_buf[..len], admin_flag.unwrap_or(false))
        {
            failure(e);
        }
        success(b"creado", username, Some(admin_flag.unwrap_or(false)));
        syscall::sys_exit(0);
    }

    // Modify: at least a password or an admin/standard flag is present.
    let change_password = password_arg.is_some();
    if change_password && password_len == 0 {
        write_str(b"Error: la password no puede estar vacia.\r\n");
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
    success(b"actualizado", username, admin_flag);
    syscall::sys_exit(0);
}
