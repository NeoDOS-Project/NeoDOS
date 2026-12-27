//! `nxesig` — apply and check the Ed25519 signature of an NXE binary (#89).
//!
//! The signature lives in the `.note.neodos` ELF note as TLV tag `0x0011`
//! (`NEM_SIGNATURE`, 64 bytes). The signed message is the domain separator
//! followed by the whole file with those 64 bytes removed; see
//! `docs/userland/nxe-format.md` and `docs/security/nxe-signatures.md`.
//!
//! The tool appends the note (or rewrites the existing one) at the end of the
//! file and then signs, so offsets do not move after signing. Ed25519 is
//! deterministic: the same input and seed always yield the same bytes.
//!
//! Verification is implemented by the kernel (`neodos-kernel/src/infra/nxe_sign.rs`)
//! against the same primitive (`libcrypto::ed25519`), so the host check and the
//! loader cannot diverge.

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

const SIGNATURE_TAG: u16 = 0x0011;
const SIGNATURE_LEN: usize = 64;
const SIGNATURE_DOMAIN: &[u8] = b"NeoDOS-NXE-Signature-v1\0";
const NOTE_NAME: &[u8; 8] = b"NeoDOS\0\0";
const NOTE_SECTION_NAME: &str = ".note.neodos";

const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const SHT_NOTE: u32 = 7;
const SHT_STRTAB: u32 = 3;
const SHDR_SIZE: usize = 64;
/// Maximum NXE size accepted by the loader (`MAX_BIN_SIZE`).
const MAX_NXE_BYTES: usize = 192 * 1024;

/// Development seed (must match `NXE_DEV_SEED` in the kernel module).
const DEV_SEED: [u8; 32] = *b"NeoDOS-NXE-dev-seed-000000000001";
/// Public half of [`DEV_SEED`]; `keygen` and the unit tests keep it honest.
const DEV_PUBLIC_KEY: [u8; 32] = [
    0xAD, 0xA5, 0x3E, 0x67, 0x24, 0x3E, 0x94, 0x6B, 0x44, 0x26, 0x3D, 0xAD, 0xF6, 0x53, 0x58, 0xFE,
    0xBC, 0xB1, 0x91, 0x3F, 0x43, 0x52, 0xAD, 0x28, 0xE5, 0x37, 0xD7, 0x86, 0x82, 0x29, 0xB0, 0xFC,
];

const USAGE: &str = "\
NXESIG — Ed25519 signatures for .NXE binaries

USAGE:
    nxesig sign   <file.nxe> [--output <file>] (--key <hex-seed> | --key-file <path> | --dev-key)
    nxesig verify <file.nxe> [--key <hex-pubkey>]...
    nxesig info   <file.nxe>
    nxesig keygen [--seed <hex-seed>]

  sign      Append/refresh the signature TLV and sign the file in place
            (`--output` writes a new file instead). A key is mandatory;
            `--dev-key` explicitly opts into the public development seed.
  verify    Check the signature against the given public keys; without
            `--key` the development public key is used.
  info      Show the metadata tags and whether a signature is present.
  keygen    Print a seed and its public key. Without `--seed`, the seed is
            fresh OS randomness (never the public development seed).

The development seed is built in, so unsigned development images stay
loadable; production images set NXE_PUBLIC_KEY at build time and provision
their public key under the Registry. See docs/security/nxe-signatures.md.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("nxesig: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let Some(command) = args.first().map(String::as_str) else {
        print!("{USAGE}");
        return Ok(());
    };
    let rest = &args[1..];
    match command {
        "sign" => cmd_sign(rest),
        "verify" => cmd_verify(rest),
        "info" => cmd_info(rest),
        "keygen" => cmd_keygen(rest),
        "-h" | "--help" | "/?" | "help" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(format!("unknown command '{other}' (try --help)")),
    }
}

// ── Argument parsing ───────────────────────────────────────────────────

struct Parsed {
    path: PathBuf,
    output: Option<PathBuf>,
    keys: Vec<String>,
    dev_key: bool,
}

fn parse_sign_args(args: &[String]) -> Result<Parsed, String> {
    let mut path: Option<PathBuf> = None;
    let mut output = None;
    let mut keys = Vec::new();
    let mut dev_key = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--output" | "-o" => {
                let value = iter.next().ok_or("--output needs a path")?;
                output = Some(PathBuf::from(value));
            }
            "--key" | "-k" => {
                let value = iter.next().ok_or("--key needs a value")?;
                keys.push(value.clone());
            }
            "--key-file" => {
                let value = iter.next().ok_or("--key-file needs a path")?;
                let raw = fs::read(value).map_err(|e| format!("{value}: {e}"))?;
                keys.push(parse_key_material(&raw)?);
            }
            "--dev-key" => dev_key = true,
            flag if flag.starts_with('-') => return Err(format!("unknown option '{flag}'")),
            value => {
                if path.is_some() {
                    return Err("only one input file is accepted".into());
                }
                path = Some(PathBuf::from(value));
            }
        }
    }
    if dev_key && !keys.is_empty() {
        return Err("--dev-key cannot be combined with --key/--key-file".into());
    }
    Ok(Parsed {
        path: path.ok_or("missing <file.nxe>")?,
        output,
        keys,
        dev_key,
    })
}

fn parse_verify_args(args: &[String]) -> Result<Parsed, String> {
    let mut path: Option<PathBuf> = None;
    let mut keys = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--key" | "-k" => {
                let value = iter.next().ok_or("--key needs a value")?;
                keys.push(value.clone());
            }
            flag if flag.starts_with('-') => return Err(format!("unknown option '{flag}'")),
            value => {
                if path.is_some() {
                    return Err("only one input file is accepted".into());
                }
                path = Some(PathBuf::from(value));
            }
        }
    }
    Ok(Parsed {
        path: path.ok_or("missing <file.nxe>")?,
        output: None,
        keys,
        dev_key: false,
    })
}

fn parse_key_material(raw: &[u8]) -> Result<String, String> {
    match std::str::from_utf8(raw) {
        Ok(text) => Ok(text.trim().to_string()),
        // A binary key file is exactly 32 raw bytes for seeds/keys.
        Err(_) => Ok(hex(raw)),
    }
}

// ── Hex helpers ────────────────────────────────────────────────────────

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn unhex(value: &str) -> Result<Vec<u8>, String> {
    let value = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    let value: String = value.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if value.len() % 2 != 0 {
        return Err("hex value has an odd number of digits".into());
    }
    let mut out = Vec::with_capacity(value.len() / 2);
    let bytes = value.as_bytes();
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16).ok_or("invalid hex digit")? as u8;
        let lo = (pair[1] as char).to_digit(16).ok_or("invalid hex digit")? as u8;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn parse_seed(value: &str) -> Result<[u8; 32], String> {
    let bytes = unhex(value)?;
    if bytes.len() != 32 {
        return Err(format!("seed must be 32 bytes, got {}", bytes.len()));
    }
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&bytes);
    Ok(seed)
}

fn parse_public_key(value: &str) -> Result<[u8; 32], String> {
    let bytes = unhex(value)?;
    if bytes.len() != 32 {
        return Err(format!("public key must be 32 bytes, got {}", bytes.len()));
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes);
    Ok(key)
}

// ── ELF layout ─────────────────────────────────────────────────────────

struct ElfInfo {
    shoff: usize,
    shnum: usize,
    shstrndx: usize,
    strtab: Vec<u8>,
}

fn u16_at(data: &[u8], off: usize) -> Result<u16, String> {
    let bytes = data.get(off..off + 2).ok_or("truncated ELF header")?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(data: &[u8], off: usize) -> Result<u32, String> {
    let bytes = data.get(off..off + 4).ok_or("truncated ELF header")?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn u64_at(data: &[u8], off: usize) -> Result<u64, String> {
    let bytes = data.get(off..off + 8).ok_or("truncated ELF header")?;
    let mut raw = [0u8; 8];
    raw.copy_from_slice(bytes);
    Ok(u64::from_le_bytes(raw))
}

fn put_u16(data: &mut [u8], off: usize, value: u16) {
    data[off..off + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(data: &mut [u8], off: usize, value: u32) {
    data[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(data: &mut [u8], off: usize, value: u64) {
    data[off..off + 8].copy_from_slice(&value.to_le_bytes());
}

fn parse_elf(data: &[u8]) -> Result<ElfInfo, String> {
    if data.len() < 64 || data[0..4] != ELF_MAGIC {
        return Err("not an ELF64 file".into());
    }
    if data[4] != ELFCLASS64 || data[5] != ELFDATA2LSB {
        return Err("only little-endian ELF64 NXE images are supported".into());
    }
    let shoff = usize::try_from(u64_at(data, 0x28)?).map_err(|_| "e_shoff overflow")?;
    let shentsize = u16_at(data, 0x3A)? as usize;
    let shnum = u16_at(data, 0x3C)? as usize;
    let shstrndx = u16_at(data, 0x3E)? as usize;
    if shoff == 0 || shnum == 0 {
        return Err(
            "NXE has no section table; rebuild it without stripping sections to sign it".into(),
        );
    }
    if shentsize != SHDR_SIZE {
        return Err(format!("unsupported section-header size {shentsize}"));
    }
    if shstrndx >= shnum {
        return Err("invalid section-name string table index".into());
    }
    let table_end = shoff
        .checked_add(shnum * SHDR_SIZE)
        .ok_or("section table overflow")?;
    if table_end > data.len() {
        return Err("section table is out of bounds".into());
    }
    let str_hdr = shoff + shstrndx * SHDR_SIZE;
    if u32_at(data, str_hdr + 4)? != SHT_STRTAB {
        return Err("section-name table is not a string table".into());
    }
    let str_off = usize::try_from(u64_at(data, str_hdr + 24)?).map_err(|_| "shstrtab overflow")?;
    let str_size = usize::try_from(u64_at(data, str_hdr + 32)?).map_err(|_| "shstrtab overflow")?;
    let strtab = data
        .get(str_off..str_off + str_size)
        .ok_or("section-name string table is out of bounds")?
        .to_vec();
    Ok(ElfInfo {
        shoff,
        shnum,
        shstrndx,
        strtab,
    })
}

fn section_name(strtab: &[u8], name_off: u32) -> Option<&[u8]> {
    let rest = strtab.get(name_off as usize..)?;
    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    Some(&rest[..end])
}

/// Index and bytes of the existing `.note.neodos` section, if any.
fn find_note(data: &[u8], elf: &ElfInfo) -> Result<Option<(usize, Vec<u8>)>, String> {
    for index in 0..elf.shnum {
        let hdr = elf.shoff + index * SHDR_SIZE;
        let sh_type = u32_at(data, hdr + 4)?;
        if sh_type != SHT_NOTE {
            continue;
        }
        let name_off = u32_at(data, hdr)?;
        if section_name(&elf.strtab, name_off) != Some(NOTE_SECTION_NAME.as_bytes()) {
            continue;
        }
        let off =
            usize::try_from(u64_at(data, hdr + 24)?).map_err(|_| "section offset overflow")?;
        let size = usize::try_from(u64_at(data, hdr + 32)?).map_err(|_| "section size overflow")?;
        let bytes = data
            .get(off..off + size)
            .ok_or(".note.neodos is out of bounds")?
            .to_vec();
        return Ok(Some((index, bytes)));
    }
    Ok(None)
}

fn align4(value: usize) -> usize {
    (value + 3) & !3
}

/// Extract the TLV descriptor from a `.note.neodos` section, dropping any
/// previous signature tag.
fn existing_descriptor(note: &[u8]) -> Result<Vec<u8>, String> {
    if note.len() < 20 {
        return Err(".note.neodos is too short".into());
    }
    let namesz = u32_at(note, 0)? as usize;
    let descsz = u32_at(note, 4)? as usize;
    let note_type = u32_at(note, 8)?;
    if note_type != 1 || namesz != NOTE_NAME.len() {
        return Err(".note.neodos is not a NeoDOS metadata note".into());
    }
    if note.get(12..12 + namesz) != Some(NOTE_NAME.as_slice()) {
        return Err(".note.neodos has the wrong note name".into());
    }
    let desc_start = 12 + namesz;
    let desc = note
        .get(desc_start..desc_start + descsz)
        .ok_or("metadata descriptor is truncated")?;
    let mut out = Vec::with_capacity(desc.len());
    let mut pos = 0usize;
    while pos < desc.len() {
        if desc.len() - pos < 4 {
            return Err("truncated TLV header".into());
        }
        let tag = u16_at(desc, pos)?;
        let len = u16_at(desc, pos + 2)? as usize;
        let _value = desc
            .get(pos + 4..pos + 4 + len)
            .ok_or("truncated TLV value")?;
        if tag != SIGNATURE_TAG {
            out.extend_from_slice(&desc[pos..pos + 4 + len]);
        }
        pos += 4 + len;
    }
    Ok(out)
}

fn build_note(desc: &[u8]) -> Vec<u8> {
    let mut note = Vec::with_capacity(20 + desc.len());
    note.extend_from_slice(&(NOTE_NAME.len() as u32).to_le_bytes());
    note.extend_from_slice(&(desc.len() as u32).to_le_bytes());
    note.extend_from_slice(&1u32.to_le_bytes());
    note.extend_from_slice(NOTE_NAME);
    note.extend_from_slice(desc);
    note
}

/// Offset of `name` as a complete NUL-terminated string in a string table.
fn strtab_offset(strtab: &[u8], name: &[u8]) -> Option<u32> {
    let mut pos = 0usize;
    while pos < strtab.len() {
        let end = strtab[pos..]
            .iter()
            .position(|&b| b == 0)
            .map(|end| pos + end)
            .unwrap_or(strtab.len());
        if &strtab[pos..end] == name {
            return Some(pos as u32);
        }
        pos = end + 1;
    }
    None
}

/// Sign `data`, returning the rebuilt image.
fn sign_image(data: &[u8], seed: &[u8; 32]) -> Result<Vec<u8>, String> {
    let elf = parse_elf(data)?;
    if data.len() > 64 * 1024 * 1024 {
        return Err("input is too large".into());
    }

    let (note_index, old_desc) = match find_note(data, &elf)? {
        Some((index, note)) => (Some(index), existing_descriptor(&note)?),
        None => (None, Vec::new()),
    };

    let mut desc = old_desc;
    desc.try_reserve(4 + SIGNATURE_LEN)
        .map_err(|_| "out of memory")?;
    desc.extend_from_slice(&SIGNATURE_TAG.to_le_bytes());
    desc.extend_from_slice(&(SIGNATURE_LEN as u16).to_le_bytes());
    let signature_value = desc.len();
    desc.extend_from_slice(&[0u8; SIGNATURE_LEN]);

    let mut out = data.to_vec();
    let note_off = align4(out.len());
    out.resize(note_off, 0);
    let note = build_note(&desc);
    out.extend_from_slice(&note);
    let sig_off = note_off + 20 + signature_value;

    match note_index {
        Some(index) => {
            // Rewrite the existing section header; the old bytes stay behind
            // as unreferenced padding and the signature covers them.
            let hdr = elf.shoff + index * SHDR_SIZE;
            put_u64(&mut out, hdr + 24, note_off as u64);
            put_u64(&mut out, hdr + 32, note.len() as u64);
            put_u64(&mut out, hdr + 16, 0);
            put_u64(&mut out, hdr + 48, 4);
        }
        None => {
            let mut strtab = elf.strtab.clone();
            let name_off = match strtab_offset(&strtab, NOTE_SECTION_NAME.as_bytes()) {
                Some(off) => off,
                None => {
                    let off = strtab.len() as u32;
                    strtab.extend_from_slice(NOTE_SECTION_NAME.as_bytes());
                    strtab.push(0);
                    off
                }
            };
            let str_off = align4(out.len());
            out.resize(str_off, 0);
            out.extend_from_slice(&strtab);

            let str_hdr = elf.shoff + elf.shstrndx * SHDR_SIZE;
            put_u64(&mut out, str_hdr + 24, str_off as u64);
            put_u64(&mut out, str_hdr + 32, strtab.len() as u64);

            let shnum = elf.shnum + 1;
            let new_shoff = ((out.len() + 7) & !7) as u64;
            out.resize(new_shoff as usize, 0);
            let headers = out[elf.shoff..elf.shoff + elf.shnum * SHDR_SIZE].to_vec();
            out.extend_from_slice(&headers);
            out.resize((new_shoff as usize) + shnum * SHDR_SIZE, 0);

            let hdr = (new_shoff as usize) + elf.shnum * SHDR_SIZE;
            put_u32(&mut out, hdr, name_off);
            put_u32(&mut out, hdr + 4, SHT_NOTE);
            put_u64(&mut out, hdr + 16, 0);
            put_u64(&mut out, hdr + 24, note_off as u64);
            put_u64(&mut out, hdr + 32, note.len() as u64);
            put_u64(&mut out, hdr + 48, 4);

            put_u64(&mut out, 0x28, new_shoff);
            put_u16(&mut out, 0x3C, shnum as u16);
        }
    }

    let mut message = Vec::with_capacity(SIGNATURE_DOMAIN.len() + out.len() - SIGNATURE_LEN);
    message.extend_from_slice(SIGNATURE_DOMAIN);
    message.extend_from_slice(&out[..sig_off]);
    message.extend_from_slice(&out[sig_off + SIGNATURE_LEN..]);
    let mut signature = [0u8; SIGNATURE_LEN];
    if !libcrypto::ed25519::sign(seed, &message, &mut signature) {
        return Err("invalid signing seed".into());
    }
    out[sig_off..sig_off + SIGNATURE_LEN].copy_from_slice(&signature);
    if out.len() > MAX_NXE_BYTES {
        return Err(format!(
            "signed image is {} bytes, over the {MAX_NXE_BYTES}-byte NXE slot limit",
            out.len()
        ));
    }
    Ok(out)
}

fn verify_image(data: &[u8], keys: &[[u8; 32]]) -> Result<usize, String> {
    let elf = parse_elf(data)?;
    let (index, note) = find_note(data, &elf)?.ok_or("image has no .note.neodos section")?;

    if note.len() < 20 {
        return Err(".note.neodos is too short".into());
    }
    let namesz = u32_at(&note, 0)? as usize;
    let descsz = u32_at(&note, 4)? as usize;
    if u32_at(&note, 8)? != 1 || namesz != NOTE_NAME.len() {
        return Err(".note.neodos is not a NeoDOS metadata note".into());
    }
    if note.get(12..12 + namesz) != Some(NOTE_NAME.as_slice()) {
        return Err(".note.neodos has the wrong note name".into());
    }
    let desc_start = 12 + namesz;
    let desc = note
        .get(desc_start..desc_start + descsz)
        .ok_or("metadata descriptor is truncated")?;

    let note_hdr = elf.shoff + index * SHDR_SIZE;
    let section_off =
        usize::try_from(u64_at(data, note_hdr + 24)?).map_err(|_| "section offset overflow")?;

    let mut pos = 0usize;
    let mut signature: Option<([u8; SIGNATURE_LEN], usize)> = None;
    while pos < desc.len() {
        if desc.len() - pos < 4 {
            return Err("truncated TLV header".into());
        }
        let tag = u16_at(desc, pos)?;
        let len = u16_at(desc, pos + 2)? as usize;
        let value = desc
            .get(pos + 4..pos + 4 + len)
            .ok_or("truncated TLV value")?;
        if tag == SIGNATURE_TAG {
            if len != SIGNATURE_LEN {
                return Err(format!(
                    "malformed signature tag: {len} bytes (expected {SIGNATURE_LEN})"
                ));
            }
            if signature.is_some() {
                return Err("duplicate signature tag".into());
            }
            let mut bytes = [0u8; SIGNATURE_LEN];
            bytes.copy_from_slice(value);
            signature = Some((bytes, section_off + desc_start + pos + 4));
        }
        pos += 4 + len;
    }

    let (signature, sig_off) = signature.ok_or("image is not signed")?;
    let sig_end = sig_off
        .checked_add(SIGNATURE_LEN)
        .filter(|end| *end <= data.len())
        .ok_or("signature offset is out of bounds")?;
    let mut message = Vec::with_capacity(SIGNATURE_DOMAIN.len() + data.len() - SIGNATURE_LEN);
    message.extend_from_slice(SIGNATURE_DOMAIN);
    message.extend_from_slice(&data[..sig_off]);
    message.extend_from_slice(&data[sig_end..]);

    for (index, key) in keys.iter().enumerate() {
        if libcrypto::ed25519::verify(key, &message, &signature) {
            return Ok(index);
        }
    }
    Err("signature does not match any supplied key".into())
}

// ── Commands ───────────────────────────────────────────────────────────

fn cmd_sign(args: &[String]) -> Result<(), String> {
    let parsed = parse_sign_args(args)?;
    let seed = if let Some(value) = parsed.keys.first() {
        if parsed.keys.len() > 1 {
            return Err("sign accepts only one key".into());
        }
        parse_seed(value)?
    } else if parsed.dev_key {
        DEV_SEED
    } else {
        return Err(
            "signing requires a key: use --key <hex-seed>, --key-file <path>, or              --dev-key to explicitly opt into the public development seed"
                .into(),
        );
    };
    let data = fs::read(&parsed.path).map_err(|e| format!("{}: {e}", parsed.path.display()))?;
    let signed = sign_image(&data, &seed)?;
    let output = parsed.output.unwrap_or_else(|| parsed.path.clone());
    fs::write(&output, &signed).map_err(|e| format!("{}: {e}", output.display()))?;
    let public = libcrypto::ed25519::public_from_seed(&seed).ok_or("invalid seed")?;
    println!(
        "signed {} ({} -> {} bytes, key {})",
        output.display(),
        data.len(),
        signed.len(),
        hex(&public)
    );
    Ok(())
}

fn cmd_verify(args: &[String]) -> Result<(), String> {
    let parsed = parse_verify_args(args)?;
    let keys = if parsed.keys.is_empty() {
        vec![DEV_PUBLIC_KEY]
    } else {
        parsed
            .keys
            .iter()
            .map(|value| parse_public_key(value))
            .collect::<Result<Vec<_>, _>>()?
    };
    let data = fs::read(&parsed.path).map_err(|e| format!("{}: {e}", parsed.path.display()))?;
    match verify_image(&data, &keys) {
        Ok(index) => {
            println!(
                "OK {}: signature matches key {}",
                parsed.path.display(),
                hex(&keys[index])
            );
            Ok(())
        }
        Err(message) => Err(format!("{}: {message}", parsed.path.display())),
    }
}

fn cmd_info(args: &[String]) -> Result<(), String> {
    let path = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .ok_or("missing <file.nxe>")?;
    let data = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let elf = parse_elf(&data)?;
    println!("file: {path} ({} bytes)", data.len());
    let (index, note) = match find_note(&data, &elf)? {
        Some(found) => found,
        None => {
            println!("metadata: no .note.neodos section (unsigned)");
            return Ok(());
        }
    };
    let descsz = u32_at(&note, 4)? as usize;
    let namesz = u32_at(&note, 0)? as usize;
    let desc = note
        .get(12 + namesz..12 + namesz + descsz)
        .ok_or("metadata descriptor is truncated")?;
    let mut pos = 0usize;
    let mut signed = false;
    println!("metadata: .note.neodos (section {index})");
    while pos < desc.len() {
        if desc.len() - pos < 4 {
            return Err("truncated TLV header".into());
        }
        let tag = u16_at(desc, pos)?;
        let len = u16_at(desc, pos + 2)? as usize;
        let _value = desc
            .get(pos + 4..pos + 4 + len)
            .ok_or("truncated TLV value")?;
        if tag == SIGNATURE_TAG {
            signed = true;
            println!("  tag 0x{tag:04x}: signature ({len} bytes)");
        } else {
            println!("  tag 0x{tag:04x}: {len} bytes");
        }
        pos += 4 + len;
    }
    if !signed {
        println!("signature: absent");
    }
    Ok(())
}

fn read_random_seed() -> Result<[u8; 32], String> {
    use std::io::Read;
    let mut seed = [0u8; 32];
    let mut file = fs::File::open("/dev/urandom")
        .map_err(|e| format!("cannot open /dev/urandom for random keygen: {e}"))?;
    file.read_exact(&mut seed)
        .map_err(|e| format!("cannot read /dev/urandom for random keygen: {e}"))?;
    Ok(seed)
}

fn keygen_seed(args: &[String]) -> Result<[u8; 32], String> {
    match args.first().map(String::as_str) {
        Some("--seed") | Some("-s") => {
            let value = args.get(1).ok_or("--seed needs a value")?;
            if args.len() > 2 {
                return Err("keygen accepts only --seed <hex>".into());
            }
            parse_seed(value)
        }
        Some(flag) if flag.starts_with('-') => Err(format!("unknown option '{flag}'")),
        Some(_) => Err("keygen accepts only --seed <hex>".into()),
        None => read_random_seed(),
    }
}

fn cmd_keygen(args: &[String]) -> Result<(), String> {
    let seed = keygen_seed(args)?;
    let public = libcrypto::ed25519::public_from_seed(&seed).ok_or("invalid seed")?;
    println!("seed:   {}", hex(&seed));
    println!("public: {}", hex(&public));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_elf() -> Vec<u8> {
        // Minimal ELF64 with only a .shstrtab section; enough for the tool's
        // section-table handling.
        let shstrtab = b"\0.shstrtab\0";
        let shoff = 64;
        let mut out = vec![0u8; shoff + 2 * SHDR_SIZE + shstrtab.len()];
        out[0..4].copy_from_slice(&ELF_MAGIC);
        out[4] = ELFCLASS64;
        out[5] = ELFDATA2LSB;
        out[16..18].copy_from_slice(&3u16.to_le_bytes());
        out[18..20].copy_from_slice(&62u16.to_le_bytes());
        let str_off = shoff + 2 * SHDR_SIZE;
        out[str_off..str_off + shstrtab.len()].copy_from_slice(shstrtab);
        put_u64(&mut out, 0x28, shoff as u64);
        put_u16(&mut out, 0x3A, SHDR_SIZE as u16);
        put_u16(&mut out, 0x3C, 2);
        put_u16(&mut out, 0x3E, 1);
        let hdr = shoff + SHDR_SIZE;
        put_u32(&mut out, hdr, 1);
        put_u32(&mut out, hdr + 4, SHT_STRTAB);
        put_u64(&mut out, hdr + 24, str_off as u64);
        put_u64(&mut out, hdr + 32, shstrtab.len() as u64);
        out
    }

    #[test]
    fn keygen_without_seed_is_random_and_not_dev_seed() {
        // #1038: no-args keygen must draw fresh entropy, never DEV_SEED.
        let a = keygen_seed(&[]).unwrap();
        let b = keygen_seed(&[]).unwrap();
        assert_ne!(a, DEV_SEED);
        assert_ne!(b, DEV_SEED);
        assert_ne!(a, b);
    }

    #[test]
    fn sign_without_key_is_rejected() {
        // #1038: implicit dev signing is no longer accepted.
        let tmp = std::env::temp_dir().join("nxesig_nokey_test.nxe");
        fs::write(&tmp, base_elf()).unwrap();
        let err = cmd_sign(&[tmp.to_string_lossy().into_owned()]).unwrap_err();
        assert!(err.contains("requires a key"));
        let err2 = cmd_sign(&[tmp.to_string_lossy().into_owned(), "--dev-key".into()]);
        assert!(err2.is_ok());
        let _ = fs::remove_file(&tmp);
        // Explicit --seed still works.
        let seed = parse_seed(&hex(&[0x11u8; 32])).unwrap();
        assert_eq!(seed, [0x11u8; 32]);
    }

    #[test]
    fn dev_key_matches_embedded_constant() {
        let derived = libcrypto::ed25519::public_from_seed(&DEV_SEED).unwrap();
        assert_eq!(derived, DEV_PUBLIC_KEY);
    }

    #[test]
    fn sign_and_verify_roundtrip() {
        let signed = sign_image(&base_elf(), &DEV_SEED).unwrap();
        assert_eq!(verify_image(&signed, &[DEV_PUBLIC_KEY]).unwrap(), 0);
    }

    #[test]
    fn signing_is_deterministic() {
        let a = sign_image(&base_elf(), &DEV_SEED).unwrap();
        let b = sign_image(&base_elf(), &DEV_SEED).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn tampered_image_is_rejected() {
        let mut signed = sign_image(&base_elf(), &DEV_SEED).unwrap();
        signed[0x30] ^= 0xFF;
        assert!(verify_image(&signed, &[DEV_PUBLIC_KEY]).is_err());
    }

    #[test]
    fn re_signing_replaces_the_signature() {
        let once = sign_image(&base_elf(), &DEV_SEED).unwrap();
        let twice = sign_image(&once, &DEV_SEED).unwrap();
        assert_eq!(verify_image(&twice, &[DEV_PUBLIC_KEY]).unwrap(), 0);
        // Still exactly one signature tag.
        let elf = parse_elf(&twice).unwrap();
        let (_, note) = find_note(&twice, &elf).unwrap().unwrap();
        let descsz = u32_at(&note, 4).unwrap() as usize;
        let desc = &note[20..20 + descsz];
        let mut tags = 0usize;
        let mut pos = 0usize;
        while pos < desc.len() {
            let tag = u16_at(desc, pos).unwrap();
            let len = u16_at(desc, pos + 2).unwrap() as usize;
            if tag == SIGNATURE_TAG {
                tags += 1;
            }
            pos += 4 + len;
        }
        assert_eq!(tags, 1);
    }

    #[test]
    fn malformed_length_is_rejected() {
        let mut signed = sign_image(&base_elf(), &DEV_SEED).unwrap();
        let elf = parse_elf(&signed).unwrap();
        let (index, _) = find_note(&signed, &elf).unwrap().unwrap();
        let hdr = elf.shoff + index * SHDR_SIZE;
        let section_off = u64_at(&signed, hdr + 24).unwrap() as usize;
        // Length field of the first TLV is at note + 20 + 2.
        put_u16(&mut signed, section_off + 22, 63);
        assert!(verify_image(&signed, &[DEV_PUBLIC_KEY]).is_err());
    }
}
