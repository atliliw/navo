//! Windows DPAPI credential storage for model API connections.
//!
//! Each key is encrypted for the current Windows user with UI prompts
//! disabled and written atomically as ciphertext. The encrypted envelope binds
//! the connection id, protocol and normalized endpoint so a copied or stale
//! secret cannot be replayed against a different destination.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{validate_connection_id, Connection, ConnectionError};

const SECRET_DIR: &str = "connection-secrets";
const ENVELOPE_VERSION: u64 = 1;
const MAX_SECRET_FILE: usize = 64 * 1024;
const MAX_SECRET_CHARS: usize = 4096;
const UNREADABLE: &str = "Cannot read the saved API key. Enter the key again.";

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u64,
    id: String,
    protocol: String,
    endpoint: String,
    secret: String,
}

/// A ciphertext file staged before the store update and renamed on commit.
pub(crate) struct StagedSecret {
    temp: PathBuf,
    target: PathBuf,
}

impl StagedSecret {
    pub(crate) fn commit(self) -> Result<(), ConnectionError> {
        if fs::rename(&self.temp, &self.target).is_err() {
            let _ = fs::remove_file(&self.temp);
            return Err(ConnectionError::Internal(
                "Cannot save the encrypted API key".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn discard(self) {
        let _ = fs::remove_file(&self.temp);
    }
}

fn secrets_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(SECRET_DIR)
}

fn secret_path(data_dir: &Path, id: &str) -> Result<PathBuf, ConnectionError> {
    if !validate_connection_id(id) {
        return Err(ConnectionError::Invalid("Invalid connection id".into()));
    }
    Ok(secrets_dir(data_dir).join(format!("{id}.navo")))
}

/// Verify an existing secrets directory is a real directory, never a link.
fn existing_secret_dir(data_dir: &Path) -> Result<Option<PathBuf>, ConnectionError> {
    let dir = secrets_dir(data_dir);
    match fs::symlink_metadata(&dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(ConnectionError::Internal(
                    "Invalid credential storage directory".into(),
                ));
            }
            Ok(Some(dir))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(ConnectionError::Internal(
            "Cannot access credential storage".into(),
        )),
    }
}

fn ensure_secret_dir(data_dir: &Path) -> Result<PathBuf, ConnectionError> {
    if let Some(dir) = existing_secret_dir(data_dir)? {
        return Ok(dir);
    }
    fs::create_dir_all(secrets_dir(data_dir)).map_err(|_| {
        ConnectionError::Internal("Cannot create credential storage directory".into())
    })?;
    existing_secret_dir(data_dir)?.ok_or_else(|| {
        ConnectionError::Internal("Cannot create credential storage directory".into())
    })
}

fn encrypt(connection: &Connection, key: &str) -> Result<Vec<u8>, ConnectionError> {
    if key.is_empty() || key.chars().count() > MAX_SECRET_CHARS {
        return Err(ConnectionError::Invalid("Invalid API key".into()));
    }
    let envelope = Envelope {
        version: ENVELOPE_VERSION,
        id: connection.id.clone(),
        protocol: connection.protocol.clone(),
        endpoint: connection.endpoint.clone(),
        secret: key.to_owned(),
    };
    let mut plaintext = serde_json::to_vec(&envelope)
        .map_err(|_| ConnectionError::Internal("Cannot encode API key".into()))?;
    let sealed = protect(&mut plaintext);
    plaintext.fill(0);
    let sealed = sealed?;
    if sealed.is_empty() || sealed.len() > MAX_SECRET_FILE {
        return Err(ConnectionError::Internal(
            "Encrypted API key exceeds the size limit".into(),
        ));
    }
    Ok(sealed)
}

/// Encrypt and stage a key for later atomic commit. Nothing plaintext is
/// written to disk.
pub(crate) fn stage(
    data_dir: &Path,
    connection: &Connection,
    key: &str,
) -> Result<StagedSecret, ConnectionError> {
    let dir = ensure_secret_dir(data_dir)?;
    let target = secret_path(data_dir, &connection.id)?;
    let sealed = encrypt(connection, key)?;
    let temp = dir.join(format!(".{}-{}.tmp", connection.id, uuid::Uuid::new_v4()));
    let write = || -> std::io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(&sealed)?;
        file.sync_all()
    };
    if write().is_err() {
        let _ = fs::remove_file(&temp);
        return Err(ConnectionError::Internal(
            "Cannot save the encrypted API key".into(),
        ));
    }
    Ok(StagedSecret { temp, target })
}

/// Decrypt and validate a stored key against the supplied connection identity.
pub(crate) fn load(
    data_dir: &Path,
    connection: &Connection,
) -> Result<Option<String>, ConnectionError> {
    if existing_secret_dir(data_dir)?.is_none() {
        return Ok(None);
    }
    let path = secret_path(data_dir, &connection.id)?;
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(ConnectionError::Internal(
                "Cannot access the saved API key".into(),
            ));
        }
    };
    if meta.file_type().is_symlink()
        || !meta.is_file()
        || meta.len() == 0
        || meta.len() > MAX_SECRET_FILE as u64
    {
        return Err(ConnectionError::Credential(UNREADABLE.into()));
    }
    let mut sealed = Vec::new();
    fs::File::open(&path)
        .and_then(|file| {
            file.take(MAX_SECRET_FILE as u64 + 1)
                .read_to_end(&mut sealed)
        })
        .map_err(|_| ConnectionError::Internal("Cannot read the saved API key".into()))?;
    if sealed.is_empty() || sealed.len() > MAX_SECRET_FILE {
        return Err(ConnectionError::Credential(UNREADABLE.into()));
    }
    let mut plaintext = unprotect(&mut sealed)?;
    let parsed = serde_json::from_slice::<Envelope>(&plaintext);
    plaintext.fill(0);
    let envelope = parsed.map_err(|_| ConnectionError::Credential(UNREADABLE.into()))?;
    if envelope.version != ENVELOPE_VERSION
        || envelope.id != connection.id
        || envelope.protocol != connection.protocol
        || envelope.endpoint != connection.endpoint
        || envelope.secret.is_empty()
        || envelope.secret.chars().count() > MAX_SECRET_CHARS
    {
        return Err(ConnectionError::Credential(
            "The saved API key does not match this connection address. Enter the key again.".into(),
        ));
    }
    Ok(Some(envelope.secret))
}

/// Report whether a credential file exists without decrypting it.
pub(crate) fn exists(data_dir: &Path, id: &str) -> Result<bool, ConnectionError> {
    if existing_secret_dir(data_dir)?.is_none() {
        return Ok(false);
    }
    let path = secret_path(data_dir, id)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) => Ok(meta.is_file() && !meta.file_type().is_symlink()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(ConnectionError::Internal(
            "Cannot access credential storage".into(),
        )),
    }
}

/// Remove a stored key, ignoring an already missing file.
pub(crate) fn remove(data_dir: &Path, id: &str) -> Result<(), ConnectionError> {
    if existing_secret_dir(data_dir)?.is_none() {
        return Ok(());
    }
    let path = secret_path(data_dir, id)?;
    match fs::symlink_metadata(&path) {
        Ok(_) => fs::remove_file(&path)
            .map_err(|_| ConnectionError::Internal("Cannot remove the saved API key".into())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(ConnectionError::Internal(
            "Cannot access the saved API key".into(),
        )),
    }
}

#[cfg(windows)]
fn protect(bytes: &mut [u8]) -> Result<Vec<u8>, ConnectionError> {
    use std::ptr::null;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes
            .len()
            .try_into()
            .map_err(|_| ConnectionError::Internal("API key is too large".into()))?,
        pbData: bytes.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` borrows a contiguous live buffer for the synchronous
    // call. DPAPI allocates `output` with LocalAlloc and reports its length.
    unsafe {
        let ok = CryptProtectData(
            &input,
            null(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        );
        if ok == 0 {
            return Err(ConnectionError::Internal(
                "Cannot encrypt the API key".into(),
            ));
        }
        if output.pbData.is_null() {
            return Err(ConnectionError::Internal(
                "Cannot encrypt the API key".into(),
            ));
        }
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

#[cfg(windows)]
fn unprotect(bytes: &mut [u8]) -> Result<Vec<u8>, ConnectionError> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes
            .len()
            .try_into()
            .map_err(|_| ConnectionError::Credential(UNREADABLE.into()))?,
        pbData: bytes.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` borrows a contiguous live buffer for the synchronous
    // call. DPAPI allocates `output` with LocalAlloc and reports its length.
    unsafe {
        let ok = CryptUnprotectData(
            &input,
            null_mut(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        );
        if ok == 0 || output.pbData.is_null() {
            return Err(ConnectionError::Credential(UNREADABLE.into()));
        }
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

#[cfg(not(windows))]
fn protect(_bytes: &mut [u8]) -> Result<Vec<u8>, ConnectionError> {
    Err(ConnectionError::Credential(
        "Credential storage requires Windows DPAPI".into(),
    ))
}

#[cfg(not(windows))]
fn unprotect(_bytes: &mut [u8]) -> Result<Vec<u8>, ConnectionError> {
    Err(ConnectionError::Credential(
        "Credential storage requires Windows DPAPI".into(),
    ))
}
