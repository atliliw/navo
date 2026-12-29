//! Saved model API connections and their encrypted credentials (P0-01).
//!
//! Connection metadata is stored without secrets in `<data_dir>/connections.json`.
//! API keys live in separate Windows DPAPI-protected files under
//! `<data_dir>/connection-secrets/` and are bound to the connection id,
//! protocol and normalized final endpoint. Responses and errors never include
//! the saved secret, and changing the destination clears or rebinds it.

mod address;
mod secret;
mod store;

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub(crate) use address::parse_loopback_authority;
pub use address::validate_model;

/// Connection ids are also file names for encrypted credentials, so restrict
/// them to a small portable alphabet.
pub(crate) fn validate_connection_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Public connection view. It deliberately exposes only `has_key` instead of
/// any credential material.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub endpoint: String,
    pub protocol: String,
    pub auth_mode: String,
    pub enabled: bool,
    pub stream: bool,
    pub has_key: bool,
    pub revision: u64,
}

/// Input used to create or update a saved connection. It intentionally does
/// not implement `Debug` because it may carry a transient API key.
#[derive(Clone)]
pub struct SaveConnection {
    pub id: Option<String>,
    pub revision: Option<u64>,
    pub name: String,
    pub base_url: String,
    pub protocol: String,
    pub auth_mode: String,
    pub api_key: Option<String>,
    pub enabled: bool,
    pub stream: bool,
}

/// A connection probe draft. `api_key` follows the save semantics: absent
/// keeps an existing key for the same destination, empty clears it, and a
/// non-empty value replaces it for this one probe (never persisted).
#[derive(Clone)]
// Also intentionally without `Debug` so transient keys are not formatted.
pub struct TestConnection {
    pub fields: SaveConnection,
    pub model: String,
}

/// Validated probe request returned by [`prepare_test`].
pub struct TestCall {
    pub connection: Connection,
    pub key: Option<String>,
    pub model: String,
}

/// Typed storage/validation failure mapped to HTTP responses by the API layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionError {
    Invalid(String),
    NotFound(String),
    Conflict(String),
    Credential(String),
    Internal(String),
}

impl ConnectionError {
    /// Safe user-facing message. Internal error details are logged by callers
    /// instead of being returned to the browser.
    pub fn message(&self) -> &str {
        match self {
            Self::Invalid(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::Credential(message)
            | Self::Internal(message) => message,
        }
    }
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ConnectionError {}

/// Load one connection by id.
pub fn get(dir: &Path, id: &str) -> anyhow::Result<Connection> {
    store::get(dir, id).map_err(anyhow::Error::from)
}

/// List all connections without exposing secrets.
pub fn list(dir: &Path) -> anyhow::Result<Vec<Connection>> {
    store::list(dir).map_err(anyhow::Error::from)
}

/// Fetch the stored secret for a connection after validating that the caller
/// still holds the current revision and matching destination identity.
pub fn secret(dir: &Path, connection: &Connection) -> anyhow::Result<Option<String>> {
    store::secret(dir, connection).map_err(anyhow::Error::from)
}

/// Create or update a connection. Updates require the current revision.
pub fn save(dir: &Path, input: SaveConnection) -> Result<Connection, ConnectionError> {
    store::save(dir, input)
}

/// Delete a connection after checking its revision and saved references.
pub fn delete(dir: &Path, id: &str, revision: u64) -> Result<(), ConnectionError> {
    store::delete(dir, id, revision)
}

/// Validate an unsaved probe draft and resolve which key, if any, may be used.
/// This never writes to the connection store or secret storage.
pub fn prepare_test(dir: &Path, input: TestConnection) -> Result<TestCall, ConnectionError> {
    store::prepare_test(dir, input)
}
