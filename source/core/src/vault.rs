//! Signature vault: all signatures in ONE encrypted file, opened with one
//! password. Without the password not even the names, dates or number of
//! signatures can be read (the content is padded to steps of 64 KB).
//!
//! File: magic, version, rounds, salt, nonce, then AES-256-GCM ciphertext. The
//! key comes from the password by PBKDF2-HMAC-SHA256; the header is
//! authenticated too. Every change reads the file again, writes a new one
//! beside it, opens that to check it, keeps the previous one as `.bak` and
//! only then replaces the vault.

use std::io::Write;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::error::{EngineError, ErrorCode};
use crate::quicksign::{check_png, clean_name, new_id, now, rand_bytes};

const MAGIC: &[u8; 16] = b"STITCHUP-VAULT\r\n";
const VERSION: u32 = 1;
const ROUNDS: u32 = 600_000;
const HEADER: usize = 16 + 4 + 4 + 16 + 12;
const PAD: usize = 64 * 1024;
const MAX_FILE: u64 = 256 * 1024 * 1024;
const MAX_ENTRIES: usize = 200;
pub const MIN_PASSWORD: usize = 8;

#[derive(Serialize, Deserialize)]
struct Entry {
    id: String,
    name: String,
    created: u64,
    png: String,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.png.zeroize();
        self.name.zeroize();
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Content {
    signatures: Vec<Entry>,
}

/// An opened vault: the key (never the password), wiped from memory when dropped.
pub struct VaultKey {
    key: Zeroizing<[u8; 32]>,
    salt: [u8; 16],
    rounds: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct VaultEntry {
    pub id: String,
    pub name: String,
    pub created: u64,
    /// PNG (base64).
    pub preview: String,
}

fn wrong() -> EngineError {
    crate::err!(ErrorCode::PermissionDenied, "wrong password")
}

fn damaged() -> EngineError {
    crate::err!(ErrorCode::Malformed, "the vault file is damaged")
}

fn check_password(pw: &str) -> Result<(), EngineError> {
    if pw.chars().count() < MIN_PASSWORD {
        return Err(crate::err!(ErrorCode::ValidationFailed, "use a password of at least {MIN_PASSWORD} characters"));
    }
    Ok(())
}

fn derive(password: &str, salt: [u8; 16], rounds: u32) -> VaultKey {
    let mut key = Zeroizing::new([0u8; 32]);
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password.as_bytes(), &salt, rounds, key.as_mut());
    VaultKey { key, salt, rounds }
}

fn new_key(password: &str) -> Result<VaultKey, EngineError> {
    check_password(password)?;
    Ok(derive(password, rand_bytes::<16>()?, ROUNDS))
}

fn sibling(path: &Path, ext: &str) -> PathBuf {
    let mut n = path.file_name().unwrap_or_default().to_os_string();
    n.push(ext);
    path.with_file_name(n)
}

/// The previous version of the vault.
pub fn backup_of(path: &Path) -> PathBuf {
    sibling(path, ".bak")
}

struct Header {
    rounds: u32,
    salt: [u8; 16],
    nonce: [u8; 12],
}

fn header(bytes: &[u8]) -> Result<Header, EngineError> {
    if bytes.len() < HEADER + 16 || &bytes[..16] != MAGIC {
        return Err(damaged());
    }
    let n = |a: usize| u32::from_le_bytes([bytes[a], bytes[a + 1], bytes[a + 2], bytes[a + 3]]);
    if n(16) != VERSION {
        return Err(crate::err!(ErrorCode::Unsupported, "this vault was made by a newer version of Stitchup"));
    }
    let rounds = n(20);
    // A changed file must not make the app count for hours.
    if !(100_000..=10_000_000).contains(&rounds) {
        return Err(damaged());
    }
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    salt.copy_from_slice(&bytes[24..40]);
    nonce.copy_from_slice(&bytes[40..52]);
    Ok(Header { rounds, salt, nonce })
}

fn cipher(k: &VaultKey) -> Result<Aes256Gcm, EngineError> {
    Aes256Gcm::new_from_slice(k.key.as_ref()).map_err(|e| crate::err!(ErrorCode::IoError, "{e}"))
}

fn seal(k: &VaultKey, c: &Content) -> Result<Vec<u8>, EngineError> {
    let json = Zeroizing::new(serde_json::to_vec(c).map_err(|e| crate::err!(ErrorCode::IoError, "{e}"))?);
    let mut plain = Zeroizing::new(vec![0u8; (8 + json.len()).div_ceil(PAD) * PAD]);
    plain[..8].copy_from_slice(&(json.len() as u64).to_le_bytes());
    plain[8..8 + json.len()].copy_from_slice(&json);
    let nonce = rand_bytes::<12>()?;
    let mut out = Vec::with_capacity(HEADER + plain.len() + 16);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&k.rounds.to_le_bytes());
    out.extend_from_slice(&k.salt);
    out.extend_from_slice(&nonce);
    let data = cipher(k)?
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: plain.as_slice(), aad: &out })
        .map_err(|_| crate::err!(ErrorCode::IoError, "encryption failed"))?;
    out.extend_from_slice(&data);
    Ok(out)
}

fn unseal(k: &VaultKey, bytes: &[u8]) -> Result<Content, EngineError> {
    let h = header(bytes)?;
    if h.salt != k.salt || h.rounds != k.rounds {
        return Err(wrong());
    }
    let plain = Zeroizing::new(
        cipher(k)?
            .decrypt(Nonce::from_slice(&h.nonce), Payload { msg: &bytes[HEADER..], aad: &bytes[..HEADER] })
            .map_err(|_| wrong())?,
    );
    let len = plain.get(..8).map(|b| u64::from_le_bytes(b.try_into().unwrap_or_default()) as usize).ok_or_else(damaged)?;
    let json = len.checked_add(8).and_then(|end| plain.get(8..end)).ok_or_else(damaged)?;
    serde_json::from_slice(json).map_err(|_| damaged())
}

fn read_file(p: &Path) -> Result<Vec<u8>, EngineError> {
    let len = std::fs::metadata(p).map_err(|e| crate::err!(ErrorCode::IoError, "could not read the vault: {e}"))?.len();
    if len > MAX_FILE {
        return Err(damaged());
    }
    std::fs::read(p).map_err(|e| crate::err!(ErrorCode::IoError, "could not read the vault: {e}"))
}

/// Write beside the target, flush, read back, then rename: never half a file.
fn put(target: &Path, bytes: &[u8]) -> Result<(), EngineError> {
    let tmp = sibling(target, &format!(".tmp{}", std::process::id()));
    let r = (|| -> std::io::Result<()> {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if std::fs::read(&tmp)? != bytes {
            return Err(std::io::Error::other("the written file differs"));
        }
        crate::ops::rename_retry(&tmp, target)
    })();
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(crate::err!(ErrorCode::IoError, "could not save the vault in {}: {e}", target.display()));
    }
    if let Some(d) = target.parent().and_then(|d| std::fs::File::open(d).ok()) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Hold off a second Stitchup window while the vault is changed (released on drop).
fn guard(path: &Path) -> Option<std::fs::File> {
    let f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(sibling(path, ".lock")).ok()?;
    // Some network and phone file systems have no locks: go on without one.
    let _ = f.lock();
    Some(f)
}

/// `forget`: the previous content must not stay readable (delete, new password).
fn store(path: &Path, k: &VaultKey, c: &Content, forget: bool) -> Result<(), EngineError> {
    let bytes = seal(k, c)?;
    if unseal(k, &bytes)?.signatures.len() != c.signatures.len() {
        return Err(crate::err!(ErrorCode::IoError, "the new vault could not be checked; nothing was changed"));
    }
    if !forget && path.exists() {
        put(&backup_of(path), &read_file(path)?)?;
    }
    put(path, &bytes)?;
    if forget {
        put(&backup_of(path), &bytes)?;
    }
    Ok(())
}

fn change<T>(path: &Path, k: &VaultKey, forget: bool, f: impl FnOnce(&mut Content) -> Result<T, EngineError>) -> Result<T, EngineError> {
    let _g = guard(path);
    let mut c = unseal(k, &read_file(path)?)?;
    let r = f(&mut c)?;
    store(path, k, &c, forget)?;
    Ok(r)
}

pub fn exists(path: &Path) -> bool {
    path.exists() || backup_of(path).exists()
}

/// Make a new, empty vault. Never replaces one.
pub fn create(path: &Path, password: &str) -> Result<VaultKey, EngineError> {
    if exists(path) {
        return Err(crate::err!(ErrorCode::ValidationFailed, "there is already a vault"));
    }
    let k = new_key(password)?;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| crate::err!(ErrorCode::IoError, "could not create the folder {}: {e}", d.display()))?;
    }
    let _g = guard(path);
    store(path, &k, &Content::default(), false)?;
    Ok(k)
}

fn open_bytes(bytes: &[u8], password: &str) -> Result<(VaultKey, Content), EngineError> {
    let h = header(bytes)?;
    let k = derive(password, h.salt, h.rounds);
    let c = unseal(&k, bytes)?;
    Ok((k, c))
}

/// Open the vault. If the file is damaged but the previous copy opens with this
/// password, that copy is put back (the damaged file is kept); `true` then.
pub fn unlock(path: &Path, password: &str) -> Result<(VaultKey, bool), EngineError> {
    let first = read_file(path).and_then(|b| open_bytes(&b, password));
    let err = match first {
        Ok((k, _)) => return Ok((k, false)),
        Err(e) if e.code == ErrorCode::Unsupported => return Err(e),
        Err(e) => e,
    };
    let Ok(bak) = read_file(&backup_of(path)) else { return Err(err) };
    let Ok((k, _)) = open_bytes(&bak, password) else { return Err(err) };
    let _g = guard(path);
    if path.exists() {
        let aside = sibling(path, &format!(".damaged-{}", now()));
        std::fs::rename(path, &aside).map_err(|e| crate::err!(ErrorCode::IoError, "could not set the damaged vault aside: {e}"))?;
    }
    put(path, &bak)?;
    Ok((k, true))
}

/// The signatures, newest first.
pub fn list(path: &Path, k: &VaultKey) -> Result<Vec<VaultEntry>, EngineError> {
    let c = unseal(k, &read_file(path)?)?;
    let mut v: Vec<VaultEntry> = c.signatures.iter().map(|e| VaultEntry { id: e.id.clone(), name: e.name.clone(), created: e.created, preview: e.png.clone() }).collect();
    v.sort_by(|a, b| b.created.cmp(&a.created).then(a.name.cmp(&b.name)));
    Ok(v)
}

pub fn add(path: &Path, k: &VaultKey, name: &str, png: &[u8], created: Option<u64>) -> Result<String, EngineError> {
    check_png(png)?;
    let id = new_id()?;
    let e = Entry { id: id.clone(), name: clean_name(name), created: created.unwrap_or_else(now), png: B64.encode(png) };
    change(path, k, false, |c| {
        if c.signatures.len() >= MAX_ENTRIES {
            return Err(crate::err!(ErrorCode::ValidationFailed, "the vault is full ({MAX_ENTRIES} signatures)"));
        }
        c.signatures.push(e);
        Ok(())
    })?;
    Ok(id)
}

fn missing() -> EngineError {
    crate::err!(ErrorCode::ValidationFailed, "that signature no longer exists")
}

pub fn get(path: &Path, k: &VaultKey, id: &str) -> Result<Vec<u8>, EngineError> {
    let c = unseal(k, &read_file(path)?)?;
    let e = c.signatures.iter().find(|e| e.id == id).ok_or_else(missing)?;
    B64.decode(&e.png).map_err(|_| damaged())
}

pub fn rename(path: &Path, k: &VaultKey, id: &str, name: &str) -> Result<(), EngineError> {
    change(path, k, false, |c| {
        c.signatures.iter_mut().find(|e| e.id == id).ok_or_else(missing)?.name = clean_name(name);
        Ok(())
    })
}

/// Remove a signature, from the previous copy too.
pub fn delete(path: &Path, k: &VaultKey, id: &str) -> Result<(), EngineError> {
    change(path, k, true, |c| {
        let n = c.signatures.len();
        c.signatures.retain(|e| e.id != id);
        if c.signatures.len() == n {
            return Err(missing());
        }
        Ok(())
    })
}

/// New password: everything is encrypted again with a new key, the previous
/// copy too. The current password is asked for again.
pub fn change_password(path: &Path, old: &str, new: &str) -> Result<VaultKey, EngineError> {
    let nk = new_key(new)?;
    let _g = guard(path);
    let (_, c) = open_bytes(&read_file(path)?, old)?;
    store(path, &nk, &c, true)?;
    Ok(nk)
}

/// The encrypted file as it is, for a backup elsewhere (checked first).
pub fn export(path: &Path, k: &VaultKey) -> Result<Vec<u8>, EngineError> {
    let b = read_file(path)?;
    unseal(k, &b)?;
    Ok(b)
}

/// Bring back a backup when there is no vault yet: it keeps its own password.
pub fn restore(path: &Path, bytes: &[u8], password: &str) -> Result<VaultKey, EngineError> {
    if exists(path) {
        return Err(crate::err!(ErrorCode::ValidationFailed, "there is already a vault"));
    }
    let (k, _) = open_bytes(bytes, password)?;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| crate::err!(ErrorCode::IoError, "could not create the folder {}: {e}", d.display()))?;
    }
    let _g = guard(path);
    put(path, bytes)?;
    Ok(k)
}

/// Add the signatures of a backup that this vault doesn't have. Returns how many.
pub fn merge(path: &Path, k: &VaultKey, bytes: &[u8], password: &str) -> Result<usize, EngineError> {
    let (_, mut other) = open_bytes(bytes, password)?;
    change(path, k, false, |c| {
        let new: Vec<Entry> = std::mem::take(&mut other.signatures).into_iter().filter(|e| !c.signatures.iter().any(|x| x.id == e.id)).collect();
        if c.signatures.len() + new.len() > MAX_ENTRIES {
            return Err(crate::err!(ErrorCode::ValidationFailed, "the vault is full ({MAX_ENTRIES} signatures)"));
        }
        let n = new.len();
        c.signatures.extend(new);
        Ok(n)
    })
}

/// Password forgotten: put the vault away under another name (it still opens
/// with its password) so a new one can be made. Returns its new place.
pub fn set_aside(path: &Path) -> Result<PathBuf, EngineError> {
    let _g = guard(path);
    let to = sibling(path, &format!(".old-{}", now()));
    let from = if path.exists() { path.to_path_buf() } else { backup_of(path) };
    std::fs::rename(&from, &to).map_err(|e| crate::err!(ErrorCode::IoError, "could not rename the vault: {e}"))?;
    if backup_of(path).exists() {
        std::fs::rename(backup_of(path), sibling(&to, ".bak")).map_err(|e| crate::err!(ErrorCode::IoError, "could not rename the vault's previous copy: {e}"))?;
    }
    Ok(to)
}
