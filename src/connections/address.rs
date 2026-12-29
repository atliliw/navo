//! Connection endpoint validation and normalization.
//!
//! Only HTTP(S) model API base URLs are accepted. URLs must not embed
//! credentials, queries or fragments. Non-loopback destinations require
//! HTTPS, no-auth connections are limited to loopback, and cloud metadata
//! addresses are rejected. Known full endpoint paths are matched by longest
//! suffix so protocol conflicts are rejected instead of silently rewritten.

use std::net::{Ipv4Addr, Ipv6Addr};

use super::ConnectionError;

/// Protocols supported by the 0.3.0 adapters.
const PROTOCOLS: [&str; 3] = ["openai_chat", "openai_responses", "anthropic_messages"];
/// Authentication modes stored with a connection.
const AUTH_MODES: [&str; 3] = ["bearer", "api_key", "none"];

const MAX_BASE_URL_CHARS: usize = 2048;
const MAX_MODEL_CHARS: usize = 200;

/// Full endpoint suffixes and the protocol each one belongs to.
const FULL_ENDPOINTS: [(&str, &str); 6] = [
    ("/v1/chat/completions", "openai_chat"),
    ("/v1/responses", "openai_responses"),
    ("/v1/messages", "anthropic_messages"),
    ("/chat/completions", "openai_chat"),
    ("/responses", "openai_responses"),
    ("/messages", "anthropic_messages"),
];

/// Known cloud metadata hostnames that must never be contacted by a saved
/// connection, regardless of scheme.
const METADATA_HOSTS: [&str; 9] = [
    "metadata",
    "metadata.google.internal",
    "metadata.goog",
    "metadata.azure.com",
    "metadata.azure.internal",
    "metadata.tencentyun.com",
    "metadata.oraclecloud.com",
    "instance-data",
    "instance-data.ec2.internal",
];

/// Normalized connection address pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NormalizedAddress {
    pub base_url: String,
    pub endpoint: String,
}

/// Parsed host authority shared with the local browser request guard.
#[derive(Debug, Clone)]
pub(crate) struct Authority {
    /// Canonical host text: lowercase domain, dotted IPv4, or `[ipv6]`.
    pub host: String,
    /// Explicit port, when present.
    pub port: Option<u16>,
    pub is_loopback: bool,
    pub is_metadata: bool,
}

/// Parse a bare `host[:port]` authority. Userinfo, paths, queries and
/// fragments are rejected. Hostnames are restricted to ASCII labels; numeric
/// hosts must parse as a complete IPv4 address to avoid ambiguous resolver
/// forms.
pub(crate) fn parse_authority(raw: &str) -> Result<Authority, String> {
    if raw.is_empty() {
        return Err("URL host is missing".into());
    }
    if raw.len() > 512 {
        return Err("URL host is too long".into());
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL contains whitespace or control characters".into());
    }
    if raw.contains('@') {
        return Err("URL must not include a username or password".into());
    }
    if raw.bytes().any(|b| matches!(b, b'/' | b'?' | b'#' | b'\\')) {
        return Err("URL host is malformed".into());
    }

    if let Some(rest) = raw.strip_prefix('[') {
        let close = rest
            .find(']')
            .ok_or_else(|| "IPv6 address is missing a closing bracket".to_string())?;
        let ip_text = &rest[..close];
        let suffix = &rest[close + 1..];
        let ip: Ipv6Addr = ip_text
            .parse()
            .map_err(|_| "Invalid IPv6 address".to_string())?;
        let port = if suffix.is_empty() {
            None
        } else if let Some(port_text) = suffix.strip_prefix(':') {
            Some(parse_port(port_text)?)
        } else {
            return Err("URL host is malformed".into());
        };
        let kind = HostKind::V6(ip);
        return Ok(Authority {
            host: format!("[{}]", ip),
            port,
            is_loopback: kind.is_loopback(),
            is_metadata: kind.is_metadata(),
        });
    }

    if raw.contains('[') || raw.contains(']') {
        return Err("Invalid host brackets".into());
    }
    let (host_text, port) = match raw.rsplit_once(':') {
        Some((host, port_text)) => {
            if host.contains(':') {
                return Err("IPv6 addresses must be wrapped in brackets".into());
            }
            (host, Some(parse_port(port_text)?))
        }
        None => (raw, None),
    };
    let kind = parse_host(host_text)?;
    Ok(Authority {
        host: kind.canonical(),
        port,
        is_loopback: kind.is_loopback(),
        is_metadata: kind.is_metadata(),
    })
}

/// Validate a loopback authority for local credential endpoints.
pub(crate) fn parse_loopback_authority(raw: &str) -> Result<(String, Option<u16>), String> {
    let authority = parse_authority(raw)?;
    if !authority.is_loopback {
        return Err("Credentials endpoints only accept loopback hosts".into());
    }
    Ok((authority.host, authority.port))
}

fn parse_port(raw: &str) -> Result<u16, String> {
    if raw.is_empty() || raw.len() > 5 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Invalid port".into());
    }
    let port: u16 = raw.parse().map_err(|_| "Invalid port".to_string())?;
    if port == 0 {
        return Err("Invalid port".into());
    }
    Ok(port)
}

enum HostKind {
    V4(Ipv4Addr),
    V6(Ipv6Addr),
    Domain(String),
}

fn parse_host(raw: &str) -> Result<HostKind, String> {
    if raw.is_empty() {
        return Err("URL host is missing".into());
    }
    if let Ok(ip) = raw.parse::<Ipv4Addr>() {
        return Ok(HostKind::V4(ip));
    }
    // Domain names are case-insensitive and may carry a single trailing dot.
    let lower = raw.to_ascii_lowercase();
    let host = lower.trim_end_matches('.');
    if host.is_empty() || host.len() > 253 || !host.is_ascii() {
        return Err("Invalid URL host".into());
    }
    if host
        .split('.')
        .all(|label| !label.is_empty() && label.bytes().all(|b| b.is_ascii_digit()))
    {
        // Reject abbreviated or malformed numeric hosts such as 127.1.
        return Err("Invalid numeric host address".into());
    }
    for label in host.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("Invalid URL host name".into());
        }
    }
    Ok(HostKind::Domain(host.to_owned()))
}

impl HostKind {
    fn canonical(&self) -> String {
        match self {
            Self::V4(ip) => ip.to_string(),
            Self::V6(ip) => format!("[{ip}]"),
            Self::Domain(host) => host.clone(),
        }
    }

    fn is_loopback(&self) -> bool {
        match self {
            Self::V4(ip) => ip.is_loopback(),
            Self::V6(ip) => {
                ip.is_loopback()
                    || ip
                        .to_ipv4_mapped()
                        .is_some_and(|mapped| mapped.is_loopback())
            }
            Self::Domain(host) => host == "localhost",
        }
    }

    fn is_metadata(&self) -> bool {
        match self {
            Self::V4(ip) => metadata_v4(*ip),
            Self::V6(ip) => metadata_v6(*ip),
            Self::Domain(host) => METADATA_HOSTS.contains(&host.as_str()),
        }
    }
}

fn metadata_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    // Link-local (including 169.254.169.254), unspecified/this-network,
    // multicast, broadcast, and well-known cloud platform metadata addresses.
    (octets[0] == 169 && octets[1] == 254)
        || octets[0] == 0
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip == Ipv4Addr::new(100, 100, 100, 200)
        || ip == Ipv4Addr::new(192, 0, 0, 192)
        || ip == Ipv4Addr::new(168, 63, 129, 16)
}

fn metadata_v6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return metadata_v4(mapped);
    }
    let segments = ip.segments();
    let link_local = (segments[0] & 0xffc0) == 0xfe80;
    let multicast = (segments[0] & 0xff00) == 0xff00;
    // AWS IPv6 instance metadata endpoint.
    let aws_metadata = segments == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254];
    ip.is_unspecified() || link_local || multicast || aws_metadata
}

fn valid_path_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'-' | b'_'
                        | b'.'
                        | b'~'
                        | b'!'
                        | b'$'
                        | b'&'
                        | b'\''
                        | b'('
                        | b')'
                        | b'*'
                        | b'+'
                        | b','
                        | b';'
                        | b'='
                        | b':'
                        | b'@'
                )
        })
}

/// Validate and normalize a base URL for the selected protocol.
pub(crate) fn normalize_address(
    raw_base_url: &str,
    raw_protocol: &str,
    raw_auth_mode: &str,
) -> Result<NormalizedAddress, ConnectionError> {
    let protocol = raw_protocol.trim();
    if !PROTOCOLS.contains(&protocol) {
        return Err(ConnectionError::Invalid(
            "protocol must be openai_chat, openai_responses or anthropic_messages".into(),
        ));
    }
    let auth_mode = raw_auth_mode.trim();
    if !AUTH_MODES.contains(&auth_mode) {
        return Err(ConnectionError::Invalid(
            "auth_mode must be bearer, api_key or none".into(),
        ));
    }
    let raw = raw_base_url.trim();
    if raw.is_empty() {
        return Err(ConnectionError::Invalid("base_url is required".into()));
    }
    if raw.chars().count() > MAX_BASE_URL_CHARS {
        return Err(ConnectionError::Invalid("base_url is too long".into()));
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ConnectionError::Invalid(
            "base_url must not contain whitespace or control characters".into(),
        ));
    }
    if raw.contains('?') || raw.contains('#') {
        return Err(ConnectionError::Invalid(
            "base_url must not include a query string or fragment".into(),
        ));
    }
    if raw.contains('\\') {
        return Err(ConnectionError::Invalid(
            "base_url contains an invalid path separator".into(),
        ));
    }
    let scheme_end = raw.find("://").ok_or_else(|| {
        ConnectionError::Invalid("base_url must start with http:// or https://".into())
    })?;
    let scheme = raw[..scheme_end].to_ascii_lowercase();
    let scheme = match scheme.as_str() {
        "http" => "http",
        "https" => "https",
        _ => {
            return Err(ConnectionError::Invalid(
                "base_url must use http:// or https://".into(),
            ));
        }
    };
    let after_scheme = &raw[scheme_end + 3..];
    let (authority_text, raw_path) = match after_scheme.find('/') {
        Some(index) => (&after_scheme[..index], &after_scheme[index..]),
        None => (after_scheme, ""),
    };
    let authority = parse_authority(authority_text).map_err(ConnectionError::Invalid)?;
    if authority.is_metadata {
        return Err(ConnectionError::Invalid(
            "Cloud metadata and link-local addresses are not allowed".into(),
        ));
    }
    if scheme == "http" && !authority.is_loopback {
        return Err(ConnectionError::Invalid(
            "HTTPS is required except for local loopback addresses".into(),
        ));
    }
    if auth_mode == "none" && !authority.is_loopback {
        return Err(ConnectionError::Invalid(
            "No-auth connections are only allowed for local loopback addresses".into(),
        ));
    }

    // Normalize the base path: no trailing slash, no duplicate slashes, no
    // dot segments or percent-encoded traversal tricks.
    if raw_path.contains("//") || raw_path.contains('%') {
        return Err(ConnectionError::Invalid(
            "base_url path contains an invalid segment".into(),
        ));
    }
    let trimmed_path = raw_path.trim_end_matches('/');
    if !trimmed_path.is_empty() {
        if !trimmed_path.starts_with('/') {
            return Err(ConnectionError::Invalid(
                "base_url path is malformed".into(),
            ));
        }
        for segment in trimmed_path[1..].split('/') {
            if !valid_path_segment(segment) {
                return Err(ConnectionError::Invalid(
                    "base_url path contains an invalid segment".into(),
                ));
            }
        }
    }

    let default_port = if scheme == "https" { 443 } else { 80 };
    let mut origin = format!("{scheme}://{}", authority.host);
    if let Some(port) = authority.port {
        if port != default_port {
            origin.push(':');
            origin.push_str(&port.to_string());
        }
    }

    let lower_path = trimmed_path.to_ascii_lowercase();
    let mut full_endpoint = false;
    for (suffix, expected) in FULL_ENDPOINTS {
        if lower_path == suffix || lower_path.ends_with(suffix) {
            if expected != protocol {
                return Err(ConnectionError::Invalid(format!(
                    "The URL ends with a full {expected} endpoint, which conflicts with protocol {protocol}"
                )));
            }
            full_endpoint = true;
        }
    }

    let route = match protocol {
        "openai_chat" => "/chat/completions",
        "openai_responses" => "/responses",
        "anthropic_messages" => "/messages",
        _ => unreachable!("protocol was validated above"),
    };
    let base_url = format!("{origin}{trimmed_path}");
    let endpoint = if full_endpoint {
        base_url.clone()
    } else if trimmed_path.is_empty() {
        format!("{origin}/v1{route}")
    } else {
        format!("{base_url}{route}")
    };
    Ok(NormalizedAddress { base_url, endpoint })
}

/// Validate a model id without rewriting it. Outer whitespace is rejected
/// rather than silently trimmed so the model sent to the provider is exactly
/// the value the user configured.
pub fn validate_model(raw: &str) -> Result<String, ConnectionError> {
    if raw.is_empty() {
        return Err(ConnectionError::Invalid("model is required".into()));
    }
    if raw.chars().count() > MAX_MODEL_CHARS {
        return Err(ConnectionError::Invalid(format!(
            "model exceeds {MAX_MODEL_CHARS} characters"
        )));
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ConnectionError::Invalid(
            "model must not contain whitespace or control characters".into(),
        ));
    }
    Ok(raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normalized(base_url: &str, protocol: &str) -> Result<NormalizedAddress, ConnectionError> {
        normalize_address(base_url, protocol, "bearer")
    }

    #[test]
    fn builds_protocol_endpoints_and_keeps_path_prefixes() {
        assert_eq!(
            normalized("https://gateway.example", "openai_chat")
                .unwrap()
                .endpoint,
            "https://gateway.example/v1/chat/completions"
        );
        assert_eq!(
            normalized("https://gateway.example/team/v1", "openai_responses")
                .unwrap()
                .endpoint,
            "https://gateway.example/team/v1/responses"
        );
        assert_eq!(
            normalized("https://gateway.example/team/v1/", "anthropic_messages")
                .unwrap()
                .endpoint,
            "https://gateway.example/team/v1/messages"
        );
        assert_eq!(
            normalized("https://gateway.example/team", "openai_chat")
                .unwrap()
                .endpoint,
            "https://gateway.example/team/chat/completions"
        );
        assert_eq!(
            normalized("http://127.0.0.1:11434", "openai_chat")
                .unwrap()
                .endpoint,
            "http://127.0.0.1:11434/v1/chat/completions"
        );
        assert_eq!(
            normalized("http://[::1]:8080/v1", "anthropic_messages")
                .unwrap()
                .endpoint,
            "http://[::1]:8080/v1/messages"
        );
        assert_eq!(
            normalized("https://gateway.example:443/v1", "openai_chat")
                .unwrap()
                .base_url,
            "https://gateway.example/v1"
        );
    }

    #[test]
    fn recognizes_full_endpoints_and_rejects_protocol_conflicts() {
        let full = normalized(
            "https://gateway.example/team/v1/chat/completions",
            "openai_chat",
        )
        .unwrap();
        assert_eq!(full.endpoint, full.base_url);
        let conflict = normalized(
            "https://gateway.example/team/v1/chat/completions",
            "anthropic_messages",
        )
        .unwrap_err();
        assert!(conflict.message().contains("conflicts"), "{conflict}");
        let messages =
            normalized("https://gateway.example/v1/messages", "anthropic_messages").unwrap();
        assert_eq!(messages.endpoint, "https://gateway.example/v1/messages");
    }

    #[test]
    fn rejects_credentials_queries_fragments_and_bad_schemes() {
        for raw in [
            "https://user:pass@gateway.example/v1",
            "https://token@gateway.example/v1",
            "https://gateway.example/v1?key=abc",
            "https://gateway.example/v1#fragment",
            "file:///etc/passwd",
            "ftp://gateway.example/v1",
            "gateway.example/v1",
            "https://gateway.example/v1/../admin",
            "https://gateway.example/v1//chat",
            "https://gateway.example/v1%2fadmin",
        ] {
            assert!(
                normalized(raw, "openai_chat").is_err(),
                "expected rejection for {raw}"
            );
        }
    }

    #[test]
    fn enforces_https_except_loopback_and_no_auth_only_on_loopback() {
        assert!(normalized("http://gateway.example/v1", "openai_chat").is_err());
        assert!(normalized("http://localhost:8080/v1", "openai_chat").is_ok());
        assert!(normalize_address("http://127.0.0.1:8080", "openai_chat", "none").is_ok());
        let remote_none =
            normalize_address("https://gateway.example", "openai_chat", "none").unwrap_err();
        assert!(remote_none.message().contains("loopback"), "{remote_none}");
    }

    #[test]
    fn blocks_metadata_and_link_local_destinations() {
        for raw in [
            "https://169.254.169.254/latest",
            "https://metadata.google.internal/v1",
            "https://100.100.100.200/v1",
            "https://192.0.0.192/v1",
            "https://[fd00:ec2::254]/v1",
            "https://[fe80::1]/v1",
        ] {
            assert!(
                normalized(raw, "openai_chat").is_err(),
                "expected metadata rejection for {raw}"
            );
        }
        assert_eq!(
            normalized("http://localhost:8080", "openai_chat")
                .unwrap()
                .endpoint,
            "http://localhost:8080/v1/chat/completions"
        );
    }

    #[test]
    fn rejects_ambiguous_numeric_hosts_and_invalid_ports() {
        for raw in [
            "https://127.1/v1",
            "https://2130706433/v1",
            "https://gateway.example:99999/v1",
            "https://gateway.example:0/v1",
            "https://gateway.example:/v1",
        ] {
            assert!(
                normalized(raw, "openai_chat").is_err(),
                "expected rejection for {raw}"
            );
        }
    }

    #[test]
    fn validates_models_without_changing_them() {
        assert_eq!(
            validate_model("org/model-1:latest").unwrap(),
            "org/model-1:latest"
        );
        assert!(validate_model("").is_err());
        assert!(validate_model(" model").is_err());
        assert!(validate_model("model\nname").is_err());
        assert!(validate_model(&"m".repeat(201)).is_err());
    }
}
