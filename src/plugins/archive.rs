//! Pure-Rust FIPS 180-4 SHA-256 and safe streaming POSIX ustar/PAX tar extractor
//! for pinned remote plugin installation (Section 4.4).
//!
//! Security invariants:
//! - Zero external crate dependencies (`--locked` / `--frozen` compatible).
//! - Constant-time 32-byte digest comparison (`ct_eq_32`).
//! - Pre-allocation bounds on PAX headers and file payload sizes so crafted
//!   headers cannot OOM or write beyond configured caps.
//! - Strict allowlist of tar entry types: regular files (`0` / `\0`), directories
//!   (`5`), PAX local extended headers (`x`), and bounded PAX global headers (`g`).
//!   Symlinks (`2`), hardlinks (`1`), FIFOs (`6`), char/block devices (`3`/`4`),
//!   GNU sparse/longname extensions, and unknown types fail closed.
//! - Rejects `GNU.sparse.*` keys, `linkpath` in PAX `x`/`g`, and `path`/`size` in
//!   PAX `g`; resolves PAX `path` before UTF-8 checking truncated ustar headers.
//! - Rejects absolute paths, `..`/`.`/empty/`.git` components, backslashes,
//!   Windows drive prefixes, NUL/control/bidi/zero-width characters, duplicate
//!   colliding entries, file/directory collisions, and trailing data after EOF.
//! - Component-by-component `0o700` directory creation (`O_NOFOLLOW` + `fchmod`)
//!   and `O_CREAT | O_EXCL | O_NOFOLLOW` file writes with owner-only modes
//!   (`0o700` when owner-exec `0o100` is set, else `0o600`), stripping setuid,
//!   setgid, sticky, and all group/world bits.

use super::DISABLED_MARKER;
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Maximum total unpacked payload size (64 MiB), matching local `cli::install`.
pub(crate) const MAX_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum number of regular files in a package, matching local `cli::install`.
pub(crate) const MAX_PACKAGE_FILES: usize = 4_096;
/// Maximum number of directories (explicit + implicit) created during extraction.
pub(crate) const MAX_PACKAGE_DIRS: usize = 4_096;
/// Maximum directory nesting depth, matching local `cli::install`.
pub(crate) const MAX_TREE_DEPTH: usize = 16;
/// Maximum raw tar stream size accepted from `git archive` (80 MiB).
pub(crate) const MAX_ARCHIVE_STREAM_BYTES: u64 = 80 * 1024 * 1024;
/// Maximum size of a single PAX `x` or `g` extended header payload (16 KiB).
pub(crate) const MAX_PAX_HEADER_BYTES: usize = 16 * 1024;
/// Maximum records parsed inside one PAX `x` or `g` extended header.
pub(crate) const MAX_PAX_RECORDS: usize = 64;
/// Maximum PAX global (`g`) headers allowed in one archive.
pub(crate) const MAX_PAX_GLOBAL_HEADERS: usize = 16;
/// Maximum normalized relative path length in bytes.
pub(crate) const MAX_TAR_PATH_BYTES: usize = 4_096;
/// Maximum single path component length in bytes (Linux `NAME_MAX`).
const MAX_COMPONENT_BYTES: usize = 255;
const TAR_BLOCK: usize = 512;
const COPY_BUF_BYTES: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Pure-Rust FIPS 180-4 SHA-256
// ---------------------------------------------------------------------------

const SHA256_INIT: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Streaming FIPS 180-4 SHA-256 hasher.
#[derive(Clone)]
pub(crate) struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    pub(crate) fn new() -> Self {
        Self {
            state: SHA256_INIT,
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub(crate) fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub(crate) fn finalize(mut self) -> [u8; 32] {
        let bit_len = (self.total_len as u128).wrapping_mul(8) as u64;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut out = [0u8; 32];
        for (idx, word) in self.state.iter().enumerate() {
            out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
}

/// Encode a 32-byte digest as 64 lowercase ASCII hexadecimal characters.
pub(crate) fn hex_encode_32(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parse a strict 64-character ASCII hexadecimal SHA-256 digest (case-insensitive,
/// normalized to lowercase). Rejects wrong lengths, whitespace, signs, and non-hex.
pub(crate) fn parse_sha256_hex(raw: &str) -> Result<([u8; 32], String), &'static str> {
    let bytes = raw.as_bytes();
    if bytes.len() != 64 {
        return Err("--sha256 must be a 64-character hexadecimal SHA-256 digest");
    }
    let mut out = [0u8; 32];
    for (idx, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0])
            .ok_or("--sha256 must be a 64-character hexadecimal SHA-256 digest")?;
        let lo = hex_nibble(chunk[1])
            .ok_or("--sha256 must be a 64-character hexadecimal SHA-256 digest")?;
        out[idx] = (hi << 4) | lo;
    }
    let normalized = hex_encode_32(&out);
    Ok((out, normalized))
}

/// Constant-time 32-byte digest equality check.
pub(crate) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    std::hint::black_box(diff) == 0
}

// ---------------------------------------------------------------------------
// Safe Streaming POSIX ustar / PAX Tar Extractor
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExtractLimits {
    pub max_bytes: u64,
    pub max_files: usize,
    pub max_dirs: usize,
    pub max_depth: usize,
    pub max_archive_stream_bytes: u64,
}

impl ExtractLimits {
    pub(crate) const DEFAULT: Self = Self {
        max_bytes: MAX_PACKAGE_BYTES,
        max_files: MAX_PACKAGE_FILES,
        max_dirs: MAX_PACKAGE_DIRS,
        max_depth: MAX_TREE_DEPTH,
        max_archive_stream_bytes: MAX_ARCHIVE_STREAM_BYTES,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExtractStats {
    pub files: usize,
    pub dirs: usize,
    pub unpacked_bytes: u64,
    pub stream_bytes: u64,
}

struct BoundedStream<R> {
    inner: R,
    read_bytes: u64,
    max_bytes: u64,
}

impl<R: Read> BoundedStream<R> {
    fn new(inner: R, max_bytes: u64) -> Self {
        Self {
            inner,
            read_bytes: 0,
            max_bytes,
        }
    }

    fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        let n = loop {
            match self.inner.read(buf) {
                Ok(n) => break n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err("failed to read archive stream".into()),
            }
        };
        let next = self
            .read_bytes
            .checked_add(n as u64)
            .ok_or_else(|| "archive stream exceeds size limit".to_string())?;
        if next > self.max_bytes {
            return Err("archive stream exceeds maximum allowed size".into());
        }
        self.read_bytes = next;
        Ok(n)
    }

    fn read_block(&mut self, block: &mut [u8; TAR_BLOCK]) -> Result<bool, String> {
        let mut filled = 0usize;
        while filled < TAR_BLOCK {
            let n = self.read_some(&mut block[filled..])?;
            if n == 0 {
                if filled == 0 {
                    return Ok(false);
                }
                return Err("archive is truncated mid-block".into());
            }
            filled += n;
        }
        Ok(true)
    }

    fn read_exact_bounded(&mut self, mut buf: &mut [u8]) -> Result<(), String> {
        while !buf.is_empty() {
            let n = self.read_some(buf)?;
            if n == 0 {
                return Err("archive ended unexpectedly inside entry payload".into());
            }
            buf = &mut buf[n..];
        }
        Ok(())
    }

    fn skip_exact(&mut self, mut remaining: u64, scratch: &mut [u8]) -> Result<(), String> {
        while remaining > 0 {
            let chunk = (remaining as usize).min(scratch.len());
            let n = self.read_some(&mut scratch[..chunk])?;
            if n == 0 {
                return Err("archive ended unexpectedly inside padding or payload".into());
            }
            remaining -= n as u64;
        }
        Ok(())
    }
}

/// Strict ASCII octal parser: allows leading spaces, requires >= 1 octal digit
/// `0..=7`, and allows only trailing NUL (`\0`) or space (` `) bytes.
/// Rejects negative signs, GNU base-256 high-bit encoding, and trailing garbage.
fn parse_octal_field(field: &[u8]) -> Result<u64, String> {
    let mut idx = 0usize;
    while idx < field.len() && field[idx] == b' ' {
        idx += 1;
    }
    let start = idx;
    let mut value = 0u64;
    while idx < field.len() && matches!(field[idx], b'0'..=b'7') {
        value = value
            .checked_mul(8)
            .and_then(|v| v.checked_add((field[idx] - b'0') as u64))
            .ok_or_else(|| "archive header octal field overflowed".to_string())?;
        idx += 1;
    }
    if idx == start {
        return Err("archive header has malformed octal field".into());
    }
    for &b in &field[idx..] {
        if b != 0 && b != b' ' {
            return Err("archive header has trailing garbage in octal field".into());
        }
    }
    Ok(value)
}

fn verify_header_checksum(header: &[u8; TAR_BLOCK]) -> Result<(), String> {
    let expected = parse_octal_field(&header[148..156])?;
    let mut sum = 0u64;
    for (idx, &b) in header.iter().enumerate() {
        if (148..156).contains(&idx) {
            sum += b' ' as u64;
        } else {
            sum += b as u64;
        }
    }
    if sum != expected {
        return Err("archive header checksum mismatch".into());
    }
    Ok(())
}

fn cstr_bytes(field: &[u8]) -> &[u8] {
    match field.iter().position(|&b| b == 0) {
        Some(pos) => &field[..pos],
        None => field,
    }
}

#[derive(Debug, Default)]
struct PaxOverrides {
    path: Option<String>,
    size: Option<u64>,
}

fn parse_pax_size(raw: &[u8]) -> Result<u64, String> {
    if raw.is_empty() || !raw.iter().all(|b| b.is_ascii_digit()) {
        return Err("PAX size record is not a valid unsigned integer".into());
    }
    let text = std::str::from_utf8(raw).map_err(|_| "PAX size record is not UTF-8".to_string())?;
    text.parse::<u64>()
        .map_err(|_| "PAX size record overflowed".to_string())
}

/// Strictly parse POSIX PAX extended header records (`<len> <key>=<val>\n`).
///
/// Advances strictly by `<len>` (never splitting on `\n`), enforces bounded record
/// count, rejects `GNU.sparse.*` keys, `linkpath`, and (for global `g` headers)
/// `path` / `size`.
fn parse_pax_records(
    payload: &[u8],
    is_global: bool,
    max_file_bytes: u64,
) -> Result<PaxOverrides, String> {
    let mut out = PaxOverrides::default();
    let mut pos = 0usize;
    let mut records = 0usize;

    while pos < payload.len() {
        records += 1;
        if records > MAX_PAX_RECORDS {
            return Err("PAX extended header exceeds maximum record count".into());
        }
        let rest = &payload[pos..];
        let space = rest
            .iter()
            .position(|&b| b == b' ')
            .ok_or_else(|| "malformed PAX record (missing length separator)".to_string())?;
        let len_bytes = &rest[..space];
        if len_bytes.is_empty()
            || len_bytes[0] == b'0'
            || !len_bytes.iter().all(|b| b.is_ascii_digit())
        {
            return Err("malformed PAX record length".into());
        }
        let len_str = std::str::from_utf8(len_bytes)
            .map_err(|_| "malformed PAX record length".to_string())?;
        let rec_len: usize = len_str
            .parse()
            .map_err(|_| "PAX record length overflowed".to_string())?;
        // Minimum valid record: `<digits> <1-char-key>=\n` => digits + 4 bytes.
        let min_len = space
            .checked_add(4)
            .ok_or_else(|| "PAX record length overflowed".to_string())?;
        if rec_len < min_len {
            return Err("malformed PAX record (length too short)".into());
        }
        let end = pos
            .checked_add(rec_len)
            .ok_or_else(|| "PAX record length overflowed".to_string())?;
        if end > payload.len() {
            return Err("PAX record extends past header payload".into());
        }
        let record = &payload[pos..end];
        if !record.ends_with(b"\n") {
            return Err("PAX record is missing trailing newline".into());
        }
        let body = &record[space + 1..record.len() - 1];
        let eq = body
            .iter()
            .position(|&b| b == b'=')
            .ok_or_else(|| "PAX record is missing '=' separator".to_string())?;
        let key = &body[..eq];
        let val = &body[eq + 1..];
        if key.is_empty() || key.contains(&0) {
            return Err("PAX record has invalid keyword".into());
        }
        let key_str =
            std::str::from_utf8(key).map_err(|_| "PAX record keyword is not UTF-8".to_string())?;

        if key_str.starts_with("GNU.sparse.") {
            return Err("archive contains unsupported GNU sparse PAX attributes".into());
        }
        if key_str == "linkpath" {
            return Err("archive contains linkpath PAX attribute; links are not allowed".into());
        }

        if is_global {
            if matches!(key_str, "path" | "size") {
                return Err("archive global PAX header must not override path or size".into());
            }
        } else {
            match key_str {
                "path" => {
                    if out.path.is_some() {
                        return Err("PAX extended header contains duplicate path record".into());
                    }
                    if val.is_empty() || val.len() > MAX_TAR_PATH_BYTES || val.contains(&0) {
                        return Err("PAX path record is invalid or exceeds path limit".into());
                    }
                    let path_str = std::str::from_utf8(val)
                        .map_err(|_| "PAX path record is not valid UTF-8".to_string())?;
                    out.path = Some(path_str.to_string());
                }
                "size" => {
                    if out.size.is_some() {
                        return Err("PAX extended header contains duplicate size record".into());
                    }
                    let parsed = parse_pax_size(val)?;
                    if parsed > max_file_bytes {
                        return Err("package is larger than 64 MiB".into());
                    }
                    out.size = Some(parsed);
                }
                _ => {}
            }
        }
        pos = end;
    }

    Ok(out)
}

fn resolve_entry_path(
    header: &[u8; TAR_BLOCK],
    is_ustar: bool,
    pax_path: Option<String>,
) -> Result<String, String> {
    if let Some(path) = pax_path {
        return Ok(path);
    }
    let name_bytes = cstr_bytes(&header[0..100]);
    if is_ustar {
        let prefix_bytes = cstr_bytes(&header[345..500]);
        if !prefix_bytes.is_empty() {
            if name_bytes.is_empty() {
                return Err("archive entry has ustar prefix without filename".into());
            }
            let prefix = std::str::from_utf8(prefix_bytes)
                .map_err(|_| "archive entry path is not valid UTF-8".to_string())?;
            let name = std::str::from_utf8(name_bytes)
                .map_err(|_| "archive entry path is not valid UTF-8".to_string())?;
            return Ok(format!("{prefix}/{name}"));
        }
    }
    let name = std::str::from_utf8(name_bytes)
        .map_err(|_| "archive entry path is not valid UTF-8".to_string())?;
    Ok(name.to_string())
}

fn validate_tar_path_components(
    raw: &str,
    max_depth: usize,
    is_dir: bool,
) -> Result<Vec<String>, String> {
    let path = if is_dir {
        raw.strip_suffix('/').unwrap_or(raw)
    } else {
        if raw.ends_with('/') {
            return Err("archive regular file path must not end with '/'".into());
        }
        raw
    };
    if path.is_empty() || path.len() > MAX_TAR_PATH_BYTES {
        return Err("archive entry path is empty or exceeds maximum path length".into());
    }
    if path.starts_with('/') {
        return Err("archive contains an absolute path".into());
    }
    if path.contains('\\') {
        return Err("archive path contains disallowed backslash".into());
    }
    if path
        .chars()
        .any(|c| c == '\0' || c.is_control() || super::protocol::is_bidi_or_zero_width(c))
    {
        return Err("archive path contains disallowed control or bidi characters".into());
    }

    let mut components = Vec::new();
    for part in path.split('/') {
        if part.is_empty() {
            return Err("archive path contains empty path segment".into());
        }
        if part.len() > MAX_COMPONENT_BYTES {
            return Err("archive path component exceeds 255 bytes".into());
        }
        if part == "." || part == ".." {
            return Err("archive path contains disallowed '.' or '..' traversal".into());
        }
        if part == ".git" {
            return Err("archive path contains disallowed '.git' component".into());
        }
        components.push(part.to_string());
    }
    if components.is_empty() {
        return Err("archive entry path is empty".into());
    }
    let first = components[0].as_bytes();
    if first.len() >= 2 && first[0].is_ascii_alphabetic() && first[1] == b':' {
        return Err("archive path contains disallowed Windows drive prefix".into());
    }

    let dir_depth = if is_dir {
        components.len()
    } else {
        components.len() - 1
    };
    if dir_depth > max_depth {
        return Err(format!(
            "package directory nesting exceeds {max_depth} levels"
        ));
    }

    Ok(components)
}

fn validate_dest_root(dest: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(dest)
        .map_err(|_| "extraction destination directory cannot be inspected".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("extraction destination must be a real directory".into());
    }
    if meta.uid() != crate::util::current_uid() || meta.mode() & 0o022 != 0 {
        return Err("extraction destination has unsafe ownership or permissions".into());
    }
    Ok(())
}

fn ensure_dir_chain(
    dest: &Path,
    dir_components: &[String],
    skip_disk: bool,
    seen_files: &HashSet<PathBuf>,
    created_dirs: &mut HashSet<PathBuf>,
    max_dirs: usize,
) -> Result<(), String> {
    let mut rel = PathBuf::new();
    let mut abs = dest.to_path_buf();
    let my_uid = crate::util::current_uid();

    for comp in dir_components {
        rel.push(comp);
        if seen_files.contains(&rel) {
            return Err("archive contains colliding file and directory paths".into());
        }
        if created_dirs.contains(&rel) {
            abs.push(comp);
            continue;
        }
        if created_dirs.len() >= max_dirs {
            return Err(format!("package exceeds {max_dirs} directories"));
        }
        abs.push(comp);
        if !skip_disk {
            match std::fs::DirBuilder::new().mode(0o700).create(&abs) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err("failed to create directory during archive extraction".into()),
            }
            let dir_fd = OpenOptions::new()
                .read(true)
                .custom_flags(crate::util::O_NOFOLLOW | crate::util::O_NONBLOCK)
                .open(&abs)
                .map_err(|_| {
                    "failed to verify directory safely during archive extraction".to_string()
                })?;
            let meta = dir_fd
                .metadata()
                .map_err(|_| "failed to inspect extracted directory".to_string())?;
            if !meta.is_dir() || meta.uid() != my_uid {
                return Err("extracted directory failed ownership or type verification".into());
            }
            dir_fd
                .set_permissions(std::fs::Permissions::from_mode(0o700))
                .map_err(|_| "failed to tighten extracted directory permissions".to_string())?;
        }
        created_dirs.insert(rel.clone());
    }
    Ok(())
}

fn padding_for(size: u64) -> u64 {
    let rem = size % (TAR_BLOCK as u64);
    if rem == 0 {
        0
    } else {
        (TAR_BLOCK as u64) - rem
    }
}

/// Safely extract a POSIX ustar/PAX tar stream into `dest` using production limits.
#[cfg(test)]
pub(crate) fn unpack_tar_safe<R: Read>(reader: R, dest: &Path) -> Result<ExtractStats, String> {
    unpack_tar_with_limits(reader, dest, ExtractLimits::DEFAULT)
}

/// Safely extract a POSIX ustar/PAX tar stream into `dest` under explicit bounds.
pub(crate) fn unpack_tar_with_limits<R: Read>(
    reader: R,
    dest: &Path,
    limits: ExtractLimits,
) -> Result<ExtractStats, String> {
    validate_dest_root(dest)?;

    let mut stream = BoundedStream::new(reader, limits.max_archive_stream_bytes);
    let mut header = [0u8; TAR_BLOCK];
    let mut copy_buf = vec![0u8; COPY_BUF_BYTES];

    let mut pending_pax: Option<PaxOverrides> = None;
    let mut pax_global_count = 0usize;
    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    let mut created_dirs: HashSet<PathBuf> = HashSet::new();
    let mut explicit_dirs: HashSet<PathBuf> = HashSet::new();
    let mut unpacked_bytes = 0u64;
    let mut files = 0usize;
    let my_uid = crate::util::current_uid();

    loop {
        if !stream.read_block(&mut header)? {
            return Err("archive ended without end-of-archive zero blocks".into());
        }
        if header.iter().all(|&b| b == 0) {
            if pending_pax.is_some() {
                return Err(
                    "archive has dangling PAX extended header before end of archive".into(),
                );
            }
            // POSIX tar requires at least 2 consecutive all-zero 512-byte blocks.
            let mut second = [0u8; TAR_BLOCK];
            if !stream.read_block(&mut second)? || !second.iter().all(|&b| b == 0) {
                return Err(
                    "archive end-of-archive marker is incomplete or followed by non-zero data"
                        .into(),
                );
            }
            // Drain any remaining trailing zero padding blocks (e.g. git archive 10 KiB padding).
            loop {
                let n = stream.read_some(&mut copy_buf)?;
                if n == 0 {
                    break;
                }
                if copy_buf[..n].iter().any(|&b| b != 0) {
                    return Err("archive contains trailing non-zero data after end marker".into());
                }
            }
            if !stream.read_bytes.is_multiple_of(TAR_BLOCK as u64) {
                return Err("archive trailing padding is not aligned to 512-byte blocks".into());
            }
            return Ok(ExtractStats {
                files,
                dirs: created_dirs.len(),
                unpacked_bytes,
                stream_bytes: stream.read_bytes,
            });
        }

        verify_header_checksum(&header)?;

        let magic = &header[257..263];
        let version = &header[263..265];
        let is_ustar = if magic == b"ustar\0" && version == b"00" {
            true
        } else if magic == b"\0\0\0\0\0\0"
            && version == b"\0\0"
            && header[345..500].iter().all(|&b| b == 0)
        {
            false
        } else {
            return Err("archive header uses unsupported tar format".into());
        };

        let header_size = parse_octal_field(&header[124..136])?;
        let typeflag = header[156];

        match typeflag {
            b'g' => {
                if pending_pax.is_some() {
                    return Err(
                        "archive contains PAX global header after pending PAX header".into(),
                    );
                }
                pax_global_count += 1;
                if pax_global_count > MAX_PAX_GLOBAL_HEADERS {
                    return Err("archive exceeds maximum PAX global header count".into());
                }
                if header_size > MAX_PAX_HEADER_BYTES as u64 {
                    return Err("PAX global header exceeds 16 KiB limit".into());
                }
                let mut payload = vec![0u8; header_size as usize];
                stream.read_exact_bounded(&mut payload)?;
                stream.skip_exact(padding_for(header_size), &mut copy_buf)?;
                parse_pax_records(&payload, true, limits.max_bytes)?;
            }
            b'x' => {
                if pending_pax.is_some() {
                    return Err("archive contains consecutive PAX extended headers".into());
                }
                if header_size > MAX_PAX_HEADER_BYTES as u64 {
                    return Err("PAX extended header exceeds 16 KiB limit".into());
                }
                let mut payload = vec![0u8; header_size as usize];
                stream.read_exact_bounded(&mut payload)?;
                stream.skip_exact(padding_for(header_size), &mut copy_buf)?;
                pending_pax = Some(parse_pax_records(&payload, false, limits.max_bytes)?);
            }
            b'1' => {
                return Err(
                    "archive contains a hardlink; links are not allowed in plugin packages".into(),
                );
            }
            b'2' => {
                return Err(
                    "archive contains a symlink; links are not allowed in plugin packages".into(),
                );
            }
            b'3' => {
                return Err(
                    "archive contains a character device; special files are not allowed".into(),
                );
            }
            b'4' => {
                return Err(
                    "archive contains a block device; special files are not allowed".into(),
                );
            }
            b'6' => {
                return Err("archive contains a FIFO; special files are not allowed".into());
            }
            b'5' => {
                let pax = pending_pax.take();
                let _raw_mode = parse_octal_field(&header[100..108])?;
                let effective_size = pax.as_ref().and_then(|p| p.size).unwrap_or(header_size);
                if effective_size != 0 {
                    return Err("archive directory entry must have zero size".into());
                }
                let raw_path = resolve_entry_path(&header, is_ustar, pax.and_then(|p| p.path))?;
                let components = validate_tar_path_components(&raw_path, limits.max_depth, true)?;
                let rel_path: PathBuf = components.iter().collect();
                if explicit_dirs.contains(&rel_path) {
                    return Err("archive contains duplicate directory path".into());
                }
                let skip_disk = components[0] == DISABLED_MARKER;
                ensure_dir_chain(
                    dest,
                    &components,
                    skip_disk,
                    &seen_files,
                    &mut created_dirs,
                    limits.max_dirs,
                )?;
                explicit_dirs.insert(rel_path);
            }
            b'0' | b'\0' => {
                let pax = pending_pax.take();
                let raw_mode = parse_octal_field(&header[100..108])?;
                let effective_size = pax.as_ref().and_then(|p| p.size).unwrap_or(header_size);
                if effective_size > limits.max_bytes
                    || unpacked_bytes
                        .checked_add(effective_size)
                        .is_none_or(|total| total > limits.max_bytes)
                {
                    return Err("package is larger than 64 MiB".into());
                }
                files += 1;
                if files > limits.max_files {
                    return Err(format!("package exceeds {} files", limits.max_files));
                }

                let raw_path = resolve_entry_path(&header, is_ustar, pax.and_then(|p| p.path))?;
                let components = validate_tar_path_components(&raw_path, limits.max_depth, false)?;
                let rel_path: PathBuf = components.iter().collect();
                if seen_files.contains(&rel_path) || created_dirs.contains(&rel_path) {
                    return Err("archive contains duplicate or colliding file path".into());
                }

                let skip_disk = components[0] == DISABLED_MARKER;
                let parent_components = &components[..components.len() - 1];
                ensure_dir_chain(
                    dest,
                    parent_components,
                    skip_disk,
                    &seen_files,
                    &mut created_dirs,
                    limits.max_dirs,
                )?;

                if skip_disk {
                    let mut remaining = effective_size;
                    while remaining > 0 {
                        let chunk = (remaining as usize).min(copy_buf.len());
                        let n = stream.read_some(&mut copy_buf[..chunk])?;
                        if n == 0 {
                            return Err("archive ended unexpectedly inside file payload".into());
                        }
                        unpacked_bytes = unpacked_bytes
                            .checked_add(n as u64)
                            .filter(|&v| v <= limits.max_bytes)
                            .ok_or_else(|| "package is larger than 64 MiB".to_string())?;
                        remaining -= n as u64;
                    }
                    stream.skip_exact(padding_for(effective_size), &mut copy_buf)?;
                } else {
                    // Preserve owner-exec bit (`0o100`) as owner-only `0o700`, else `0o600`.
                    // Strips setuid, setgid, sticky, and all group/world bits.
                    let file_mode = if raw_mode & 0o100 != 0 { 0o700 } else { 0o600 };
                    let target_path = dest.join(&rel_path);
                    let mut dst_file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(file_mode)
                        .custom_flags(crate::util::O_NOFOLLOW)
                        .open(&target_path)
                        .map_err(|_| {
                            "failed to create extracted file safely (possible collision)"
                                .to_string()
                        })?;
                    let fd_meta = dst_file
                        .metadata()
                        .map_err(|_| "failed to inspect extracted file".to_string())?;
                    if !fd_meta.is_file() || fd_meta.uid() != my_uid {
                        return Err("extracted file failed ownership or type verification".into());
                    }

                    let mut remaining = effective_size;
                    let mut written = 0u64;
                    while remaining > 0 {
                        let chunk = (remaining as usize).min(copy_buf.len());
                        let n = stream.read_some(&mut copy_buf[..chunk])?;
                        if n == 0 {
                            return Err("archive ended unexpectedly inside file payload".into());
                        }
                        unpacked_bytes = unpacked_bytes
                            .checked_add(n as u64)
                            .filter(|&v| v <= limits.max_bytes)
                            .ok_or_else(|| "package is larger than 64 MiB".to_string())?;
                        dst_file
                            .write_all(&copy_buf[..n])
                            .map_err(|_| "failed to write extracted file".to_string())?;
                        written += n as u64;
                        remaining -= n as u64;
                    }
                    if written != effective_size {
                        return Err("extracted file byte count mismatch".into());
                    }
                    dst_file
                        .set_permissions(std::fs::Permissions::from_mode(file_mode))
                        .map_err(|_| "failed to tighten extracted file permissions".to_string())?;
                    stream.skip_exact(padding_for(effective_size), &mut copy_buf)?;
                }

                seen_files.insert(rel_path);
            }
            _ => {
                return Err("archive contains unsupported entry type".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "naarchy-arch-{tag}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
                .unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sha256_hex(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        hex_encode_32(&h.finalize())
    }

    fn make_ustar_header(
        name: &[u8],
        prefix: &[u8],
        mode: u32,
        size: u64,
        typeflag: u8,
        linkname: &[u8],
    ) -> [u8; TAR_BLOCK] {
        let mut hdr = [0u8; TAR_BLOCK];
        hdr[..name.len()].copy_from_slice(name);
        let mode_s = format!("{mode:07o}\0");
        hdr[100..108].copy_from_slice(mode_s.as_bytes());
        hdr[108..116].copy_from_slice(b"0000000\0");
        hdr[116..124].copy_from_slice(b"0000000\0");
        let size_s = format!("{size:011o}\0");
        hdr[124..136].copy_from_slice(size_s.as_bytes());
        hdr[136..148].copy_from_slice(b"00000000000\0");
        hdr[148..156].fill(b' ');
        hdr[156] = typeflag;
        hdr[157..157 + linkname.len()].copy_from_slice(linkname);
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        hdr[345..345 + prefix.len()].copy_from_slice(prefix);

        let sum: u64 = hdr.iter().map(|&b| b as u64).sum();
        let chk = format!("{sum:06o}\0 ");
        hdr[148..156].copy_from_slice(chk.as_bytes());
        hdr
    }

    fn push_entry(tar: &mut Vec<u8>, hdr: [u8; TAR_BLOCK], payload: &[u8]) {
        tar.extend_from_slice(&hdr);
        tar.extend_from_slice(payload);
        let pad = padding_for(payload.len() as u64) as usize;
        tar.extend(std::iter::repeat_n(0u8, pad));
    }

    fn finish_tar(tar: &mut Vec<u8>) {
        tar.extend(std::iter::repeat_n(0u8, TAR_BLOCK * 2));
    }

    fn pax_record(key: &str, value: &str) -> Vec<u8> {
        let body = format!(" {key}={value}\n");
        let mut len = body.len() + 1;
        loop {
            let total = len.to_string().len() + body.len();
            if total == len {
                return format!("{len}{body}").into_bytes();
            }
            len = total;
        }
    }

    #[test]
    fn sha256_matches_fips_180_4_vectors_and_streaming_boundaries() {
        // Empty (0 bytes), 3 bytes, 55/56/63/64/65/112 padding boundaries, and 1,000,000 'a'.
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(
            sha256_hex(
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
            ),
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
        );

        // Padding boundary lengths (55, 56, 63, 64, 65) agree across single-shot and 1..=7 byte chunks.
        for len in [0usize, 3, 55, 56, 63, 64, 65, 112] {
            let data: Vec<u8> = (0..len)
                .map(|i| (i as u8).wrapping_mul(31).wrapping_add(7))
                .collect();
            let oneshot = sha256_hex(&data);
            for chunk in [1usize, 7, 19, 63, 64, 65] {
                let mut h = Sha256::new();
                for part in data.chunks(chunk) {
                    h.update(part);
                }
                assert_eq!(
                    hex_encode_32(&h.finalize()),
                    oneshot,
                    "len={len} chunk={chunk}"
                );
            }
        }

        // FIPS 180-4 long message: 1,000,000 repetitions of 'a' (streamed with tiny 1000-byte buf).
        let mut h = Sha256::new();
        let block = [b'a'; 1000];
        for _ in 0..1000 {
            h.update(&block);
        }
        assert_eq!(
            hex_encode_32(&h.finalize()),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );

        // Hex parsing & constant-time equality.
        let (bytes_lo, norm_lo) =
            parse_sha256_hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
                .unwrap();
        let (bytes_hi, norm_hi) =
            parse_sha256_hex("BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD")
                .unwrap();
        assert_eq!(norm_lo, norm_hi);
        assert!(ct_eq_32(&bytes_lo, &bytes_hi));
        let mut flipped = bytes_lo;
        flipped[31] ^= 1;
        assert!(!ct_eq_32(&bytes_lo, &flipped));

        for bad in [
            "",
            "abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015a",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015add",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ag",
            "+a7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ] {
            assert!(parse_sha256_hex(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn tar_rejects_links_special_files_and_unknown_types() {
        for (tflag, label) in [
            (b'1', "hardlink"),
            (b'2', "symlink"),
            (b'3', "character device"),
            (b'4', "block device"),
            (b'6', "FIFO"),
            (b'L', "unsupported"),
            (b'K', "unsupported"),
            (b'S', "unsupported"),
            (b'Z', "unsupported"),
        ] {
            let td = TempDir::new("badtype");
            let mut tar = Vec::new();
            let hdr = make_ustar_header(b"evil", b"", 0o755, 0, tflag, b"/etc/passwd");
            push_entry(&mut tar, hdr, b"");
            finish_tar(&mut tar);
            let err = unpack_tar_safe(&tar[..], &td.0).unwrap_err();
            assert!(
                err.to_ascii_lowercase()
                    .contains(&label.to_ascii_lowercase()),
                "type {tflag:?}: got {err}"
            );
            assert!(std::fs::read_dir(&td.0).unwrap().next().is_none());
        }

        // Top-level .disabled or nested .disabled/leak as symlink/FIFO MUST be rejected, never skipped!
        for (path, tflag) in [
            (b".disabled".as_slice(), b'2'),
            (b".disabled".as_slice(), b'6'),
            (b".disabled/leak".as_slice(), b'2'),
        ] {
            let td = TempDir::new("disabled-bad");
            let mut tar = Vec::new();
            let hdr = make_ustar_header(path, b"", 0o644, 0, tflag, b"/etc/passwd");
            push_entry(&mut tar, hdr, b"");
            finish_tar(&mut tar);
            assert!(unpack_tar_safe(&tar[..], &td.0).is_err());
        }
    }

    #[test]
    fn tar_rejects_traversal_windows_paths_control_bidi_and_ustar_prefix_escape() {
        let bad_paths: &[(&[u8], &[u8], u8)] = &[
            (b"/etc/passwd", b"", b'0'),
            (b"../escape", b"", b'0'),
            (b"a/../../escape", b"", b'0'),
            (b"./plugin.toml", b"", b'0'),
            (b"a//b", b"", b'0'),
            (b"a\\b", b"", b'0'),
            (b"C:evil.txt", b"", b'0'),
            (b"bad\nname", b"", b'0'),
            (b"dir/", b"", b'0'), // regular file with trailing '/'
            (b".git/config", b"", b'0'),
            (b"evil", b"..", b'0'),      // ustar prefix traversal
            (b"config", b".git", b'0'),  // ustar prefix .git
            (b"", b"prefix_only", b'0'), // ustar prefix with empty name
            ("rtl-\u{202E}txt".as_bytes(), b"", b'0'),
        ];

        for &(name, prefix, tflag) in bad_paths {
            let td = TempDir::new("badpath");
            let mut tar = Vec::new();
            let hdr = make_ustar_header(name, prefix, 0o644, 0, tflag, b"");
            push_entry(&mut tar, hdr, b"");
            finish_tar(&mut tar);
            assert!(
                unpack_tar_safe(&tar[..], &td.0).is_err(),
                "expected error for name={name:?} prefix={prefix:?}"
            );
        }
    }

    #[test]
    fn tar_rejects_duplicate_and_colliding_entries() {
        // Duplicate regular file.
        let td = TempDir::new("dup-file");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"a.txt", b"", 0o644, 1, b'0', b""),
            b"1",
        );
        push_entry(
            &mut tar,
            make_ustar_header(b"a.txt", b"", 0o644, 1, b'0', b""),
            b"2",
        );
        finish_tar(&mut tar);
        assert!(unpack_tar_safe(&tar[..], &td.0).is_err());

        // Duplicate explicit directory.
        let td = TempDir::new("dup-dir");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"sub/", b"", 0o755, 0, b'5', b""),
            b"",
        );
        push_entry(
            &mut tar,
            make_ustar_header(b"sub/", b"", 0o755, 0, b'5', b""),
            b"",
        );
        finish_tar(&mut tar);
        assert!(unpack_tar_safe(&tar[..], &td.0).is_err());

        // File followed by dir with same name, and file followed by nested dir under it.
        for second in [b"a/".as_slice(), b"a/b/".as_slice()] {
            let td = TempDir::new("file-dir");
            let mut tar = Vec::new();
            push_entry(
                &mut tar,
                make_ustar_header(b"a", b"", 0o644, 1, b'0', b""),
                b"x",
            );
            push_entry(
                &mut tar,
                make_ustar_header(second, b"", 0o755, 0, b'5', b""),
                b"",
            );
            finish_tar(&mut tar);
            assert!(unpack_tar_safe(&tar[..], &td.0).is_err());
        }

        // Dir followed by file with same name.
        let td = TempDir::new("dir-file");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"a/", b"", 0o755, 0, b'5', b""),
            b"",
        );
        push_entry(
            &mut tar,
            make_ustar_header(b"a", b"", 0o644, 1, b'0', b""),
            b"x",
        );
        finish_tar(&mut tar);
        assert!(unpack_tar_safe(&tar[..], &td.0).is_err());

        // Valid: implicit parent created by file, then explicit dir entry once is allowed.
        let td = TempDir::new("implicit-then-dir");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"bin/run", b"", 0o755, 2, b'0', b""),
            b"ok",
        );
        push_entry(
            &mut tar,
            make_ustar_header(b"bin/", b"", 0o755, 0, b'5', b""),
            b"",
        );
        finish_tar(&mut tar);
        assert!(unpack_tar_safe(&tar[..], &td.0).is_ok());
    }

    #[test]
    fn tar_enforces_pax_hardening_truncation_checksum_and_octal_rules() {
        // PAX `g` header attempting to override `path` or `size` or `GNU.sparse.*` fails closed.
        for (k, v) in [
            ("path", "../evil"),
            ("size", "10"),
            ("linkpath", "/etc/passwd"),
            ("GNU.sparse.major", "1"),
        ] {
            let td = TempDir::new("pax-g");
            let pax = pax_record(k, v);
            let mut tar = Vec::new();
            push_entry(
                &mut tar,
                make_ustar_header(
                    b"pax_global_header",
                    b"",
                    0o666,
                    pax.len() as u64,
                    b'g',
                    b"",
                ),
                &pax,
            );
            finish_tar(&mut tar);
            assert!(unpack_tar_safe(&tar[..], &td.0).is_err(), "g {k}={v}");
        }

        // PAX `x` header with linkpath, GNU.sparse.*, PAX size > 64 MiB bomb, or consecutive/dangling `x`.
        let td = TempDir::new("pax-x-bomb");
        let pax_bomb = pax_record("size", &(MAX_PACKAGE_BYTES + 1).to_string());
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"p.pax", b"", 0o644, pax_bomb.len() as u64, b'x', b""),
            &pax_bomb,
        );
        push_entry(
            &mut tar,
            make_ustar_header(b"big.bin", b"", 0o644, 0, b'0', b""),
            b"",
        );
        finish_tar(&mut tar);
        assert!(unpack_tar_safe(&tar[..], &td.0)
            .unwrap_err()
            .contains("64 MiB"));

        // PAX `x` with `GNU.sparse.realsize` or `linkpath` fails closed.
        for (k, v) in [("GNU.sparse.realsize", "100"), ("linkpath", "/etc/passwd")] {
            let td = TempDir::new("pax-x-bad");
            let pax = pax_record(k, v);
            let mut tar = Vec::new();
            push_entry(
                &mut tar,
                make_ustar_header(b"p.pax", b"", 0o644, pax.len() as u64, b'x', b""),
                &pax,
            );
            push_entry(
                &mut tar,
                make_ustar_header(b"file.txt", b"", 0o644, 0, b'0', b""),
                b"",
            );
            finish_tar(&mut tar);
            assert!(unpack_tar_safe(&tar[..], &td.0).is_err(), "x {k}={v}");
        }

        // Consecutive `x` headers and dangling `x` before EOF both fail closed.
        let td = TempDir::new("pax-x-consec");
        let pax = pax_record("path", "ok.txt");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"p1", b"", 0o644, pax.len() as u64, b'x', b""),
            &pax,
        );
        push_entry(
            &mut tar,
            make_ustar_header(b"p2", b"", 0o644, pax.len() as u64, b'x', b""),
            &pax,
        );
        push_entry(
            &mut tar,
            make_ustar_header(b"ok.txt", b"", 0o644, 0, b'0', b""),
            b"",
        );
        finish_tar(&mut tar);
        assert!(unpack_tar_safe(&tar[..], &td.0)
            .unwrap_err()
            .contains("consecutive PAX"));

        let td = TempDir::new("pax-x-dangle");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"p1", b"", 0o644, pax.len() as u64, b'x', b""),
            &pax,
        );
        finish_tar(&mut tar);
        assert!(unpack_tar_safe(&tar[..], &td.0).is_err());

        // PAX `path` supersedes truncated invalid-UTF8 `header.name` cleanly!
        let td = TempDir::new("pax-utf8");
        let pax = pax_record("path", "dir/caf\u{00E9}.txt");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"p.pax", b"", 0o644, pax.len() as u64, b'x', b""),
            &pax,
        );
        // Header name contains invalid UTF-8 byte 0xFF (simulating 100-byte split by git archive).
        push_entry(
            &mut tar,
            make_ustar_header(&[b'a', 0xFF, b'b'], b"", 0o644, 2, b'0', b""),
            b"hi",
        );
        finish_tar(&mut tar);
        unpack_tar_safe(&tar[..], &td.0).unwrap();
        assert_eq!(
            std::fs::read(td.0.join("dir/caf\u{00E9}.txt")).unwrap(),
            b"hi"
        );

        // 0-byte, mid-block truncated header, mid-payload truncated file, 1-zero-block EOF,
        // trailing non-zero garbage, and bad checksum all fail closed.
        let td = TempDir::new("eof");
        assert!(unpack_tar_safe(&[][..], &td.0).is_err());
        assert!(unpack_tar_safe(&[0u8; 100][..], &td.0).is_err());
        assert!(unpack_tar_safe(&[0u8; TAR_BLOCK][..], &td.0).is_err());

        let mut trunc_payload = Vec::new();
        trunc_payload.extend_from_slice(&make_ustar_header(
            b"short.txt",
            b"",
            0o644,
            100,
            b'0',
            b"",
        ));
        trunc_payload.extend_from_slice(&[b'x'; 20]);
        let td_trunc = TempDir::new("trunc-payload");
        assert!(unpack_tar_safe(&trunc_payload[..], &td_trunc.0).is_err());

        let mut trailing_bad = Vec::new();
        finish_tar(&mut trailing_bad);
        trailing_bad.extend_from_slice(&[0u8; TAR_BLOCK]);
        trailing_bad[TAR_BLOCK * 2 + 17] = 1;
        assert!(unpack_tar_safe(&trailing_bad[..], &td.0).is_err());

        let mut bad_chk = Vec::new();
        let mut hdr = make_ustar_header(b"a", b"", 0o644, 0, b'0', b"");
        hdr[0] = b'b'; // invalidate checksum
        push_entry(&mut bad_chk, hdr, b"");
        finish_tar(&mut bad_chk);
        assert!(unpack_tar_safe(&bad_chk[..], &td.0).is_err());

        // Strict octal rejects trailing garbage after NUL and GNU base-256 high bit.
        assert!(parse_octal_field(b"00010\0x ").is_err());
        assert!(parse_octal_field(&[0x80, 0, 0, 0, 0, 0, 0, 1]).is_err());
        assert_eq!(parse_octal_field(b" 000755\0 ").unwrap(), 0o755);

        // Oldgnu `b"ustar "` magic is rejected (eliminating 345..500 layout conflict).
        let td = TempDir::new("oldgnu");
        let mut oldgnu_hdr = make_ustar_header(b"a", b"", 0o644, 0, b'0', b"");
        oldgnu_hdr[257..263].copy_from_slice(b"ustar ");
        oldgnu_hdr[263..265].copy_from_slice(b" \0");
        oldgnu_hdr[148..156].fill(b' ');
        let sum: u64 = oldgnu_hdr.iter().map(|&b| b as u64).sum();
        oldgnu_hdr[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let mut tar = Vec::new();
        push_entry(&mut tar, oldgnu_hdr, b"");
        finish_tar(&mut tar);
        assert!(unpack_tar_safe(&tar[..], &td.0).is_err());
    }

    #[test]
    fn tar_enforces_size_file_dir_and_depth_bounds_without_large_allocations() {
        // Verify production defaults match Section 4.4 verbatim.
        assert_eq!(ExtractLimits::DEFAULT.max_bytes, 64 * 1024 * 1024);
        assert_eq!(ExtractLimits::DEFAULT.max_files, 4_096);
        assert_eq!(ExtractLimits::DEFAULT.max_dirs, 4_096);
        assert_eq!(ExtractLimits::DEFAULT.max_depth, 16);
        assert_eq!(
            ExtractLimits::DEFAULT.max_archive_stream_bytes,
            80 * 1024 * 1024
        );

        // Single-file 64 MiB + 1 header bomb rejected IMMEDIATELY against production unpack_tar_safe
        // with ZERO payload bytes read or allocated.
        let td = TempDir::new("bomb64");
        let mut bomb = Vec::new();
        let hdr = make_ustar_header(b"bomb.bin", b"", 0o644, MAX_PACKAGE_BYTES + 1, b'0', b"");
        bomb.extend_from_slice(&hdr);
        let err = unpack_tar_safe(&bomb[..], &td.0).unwrap_err();
        assert!(err.contains("64 MiB"), "{err}");

        // Parameterized small caps prove exact `limit` vs `limit + 1` boundaries in <1 ms.
        let small = ExtractLimits {
            max_bytes: 10,
            max_files: 3,
            max_dirs: 2,
            max_depth: 16,
            max_archive_stream_bytes: 64 * 1024,
        };

        // Exact cumulative bytes == 10 passes; 11 fails.
        let td = TempDir::new("bytes-ok");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"a", b"", 0o644, 6, b'0', b""),
            b"123456",
        );
        push_entry(
            &mut tar,
            make_ustar_header(b"b", b"", 0o644, 4, b'0', b""),
            b"7890",
        );
        finish_tar(&mut tar);
        let stats = unpack_tar_with_limits(&tar[..], &td.0, small).unwrap();
        assert_eq!(stats.unpacked_bytes, 10);

        let td = TempDir::new("bytes-over");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"a", b"", 0o644, 6, b'0', b""),
            b"123456",
        );
        push_entry(
            &mut tar,
            make_ustar_header(b"b", b"", 0o644, 5, b'0', b""),
            b"78901",
        );
        finish_tar(&mut tar);
        assert!(unpack_tar_with_limits(&tar[..], &td.0, small).is_err());

        // Exact max_files == 3 passes; 4 fails.
        let td = TempDir::new("files-ok");
        let mut tar = Vec::new();
        for i in 0..3 {
            let name = format!("f{i}");
            push_entry(
                &mut tar,
                make_ustar_header(name.as_bytes(), b"", 0o644, 0, b'0', b""),
                b"",
            );
        }
        finish_tar(&mut tar);
        assert_eq!(
            unpack_tar_with_limits(&tar[..], &td.0, small)
                .unwrap()
                .files,
            3
        );

        let td = TempDir::new("files-over");
        let mut tar = Vec::new();
        for i in 0..4 {
            let name = format!("f{i}");
            push_entry(
                &mut tar,
                make_ustar_header(name.as_bytes(), b"", 0o644, 0, b'0', b""),
                b"",
            );
        }
        finish_tar(&mut tar);
        assert!(unpack_tar_with_limits(&tar[..], &td.0, small)
            .unwrap_err()
            .contains("exceeds 3 files"));

        // Implicit parent directories count toward max_dirs: 2 dirs (`a/b/f`) passes; 3 (`a/b/c/f`) fails.
        let td = TempDir::new("dirs-ok");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"a/b/f", b"", 0o644, 0, b'0', b""),
            b"",
        );
        finish_tar(&mut tar);
        assert_eq!(
            unpack_tar_with_limits(&tar[..], &td.0, small).unwrap().dirs,
            2
        );

        let td = TempDir::new("dirs-over");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(b"a/b/c/f", b"", 0o644, 0, b'0', b""),
            b"",
        );
        finish_tar(&mut tar);
        assert!(unpack_tar_with_limits(&tar[..], &td.0, small)
            .unwrap_err()
            .contains("exceeds 2 directories"));

        // Depth boundary: 16 nested dirs succeeds; 17 nested dirs fails.
        let path_16 = format!(
            "{}/f",
            (0..16)
                .map(|i| format!("d{i}"))
                .collect::<Vec<_>>()
                .join("/")
        );
        let td = TempDir::new("depth16");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(path_16.as_bytes(), b"", 0o644, 1, b'0', b""),
            b"x",
        );
        finish_tar(&mut tar);
        unpack_tar_safe(&tar[..], &td.0).unwrap();
        assert!(td.0.join(&path_16).is_file());

        let path_17 = format!(
            "{}/f",
            (0..17)
                .map(|i| format!("d{i}"))
                .collect::<Vec<_>>()
                .join("/")
        );
        let td = TempDir::new("depth17");
        let mut tar = Vec::new();
        push_entry(
            &mut tar,
            make_ustar_header(path_17.as_bytes(), b"", 0o644, 1, b'0', b""),
            b"x",
        );
        finish_tar(&mut tar);
        assert!(unpack_tar_safe(&tar[..], &td.0)
            .unwrap_err()
            .contains("16 levels"));
    }

    #[test]
    fn tar_normalizes_permissions_and_skips_disabled_subtree_safely() {
        let td = TempDir::new("perms");
        let mut tar = Vec::new();
        // 0o000 dir and 0o000 file must normalize to 0o700 and 0o600 so extraction & cleanup succeed.
        push_entry(
            &mut tar,
            make_ustar_header(b"locked/", b"", 0o000, 0, b'5', b""),
            b"",
        );
        push_entry(
            &mut tar,
            make_ustar_header(b"locked/data.txt", b"", 0o000, 2, b'0', b""),
            b"ok",
        );
        // Setuid + world-writable executable 0o4777 must be stripped strictly to 0o700.
        push_entry(
            &mut tar,
            make_ustar_header(b"run", b"", 0o4777, 3, b'0', b""),
            b"#!/",
        );
        // Top-level .disabled and .disabled/nested must be skipped on disk without failing.
        push_entry(
            &mut tar,
            make_ustar_header(b".disabled/", b"", 0o755, 0, b'5', b""),
            b"",
        );
        push_entry(
            &mut tar,
            make_ustar_header(b".disabled/nested", b"", 0o644, 4, b'0', b""),
            b"skip",
        );
        finish_tar(&mut tar);

        let stats = unpack_tar_safe(&tar[..], &td.0).unwrap();
        assert_eq!(stats.files, 3);
        assert_eq!(
            std::fs::symlink_metadata(td.0.join("locked"))
                .unwrap()
                .mode()
                & 0o7777,
            0o700
        );
        assert_eq!(
            std::fs::symlink_metadata(td.0.join("locked/data.txt"))
                .unwrap()
                .mode()
                & 0o7777,
            0o600
        );
        assert_eq!(
            std::fs::symlink_metadata(td.0.join("run")).unwrap().mode() & 0o7777,
            0o700
        );
        assert!(!td.0.join(".disabled").exists());
    }
}
