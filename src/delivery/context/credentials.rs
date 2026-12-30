//! Redact likely credentials from the final handoff prompt.
//!
//! Handoff previews are sent verbatim to another agent, so secrets that appear
//! in the task, diffs, test files, diagnostics or selected references must be
//! masked before the prompt is sized, digested and stored. Matching is
//! intentionally conservative and dependency-free: it covers PEM blocks,
//! bearer tokens, common API key prefixes, URL credentials, auth headers and
//! secret-style assignments. Every match is replaced with `[REDACTED]` and the
//! caller records an omission note.

/// Replacement inserted wherever a likely credential was found.
const MARKER: &str = "[REDACTED]";
const PEM_MARKER: &str = "[REDACTED PEM BLOCK]";

const AUTH_HEADERS: &[&str] = &[
    "proxy-authorization",
    "authorization",
    "x-goog-api-key",
    "x-api-key",
    "x-auth-token",
    "x-access-token",
    "api-key",
    "set-cookie",
    "cookie",
];

/// Identifier names (or `name` suffixes after `_` or `-`) that hold secrets.
const SECRET_NAMES: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "pass",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "access_key",
    "access-key",
    "secret_key",
    "secret-key",
    "private_key",
    "private-key",
    "client_secret",
    "client-secret",
    "auth_token",
    "auth-token",
    "access_token",
    "access-token",
    "refresh_token",
    "refresh-token",
    "credential",
    "credentials",
    "aws_access_key_id",
    "aws_secret_access_key",
];

/// Well-known credential prefixes and the minimum number of characters that
/// must follow them before the match is treated as a real key.
const KEY_PREFIXES: &[(&str, usize)] = &[
    ("sk-", 8),
    ("AKIA", 16),
    ("ASIA", 16),
    ("github_pat_", 10),
    ("ghp_", 10),
    ("gho_", 10),
    ("ghu_", 10),
    ("ghs_", 10),
    ("ghr_", 10),
    ("xoxb-", 8),
    ("xoxp-", 8),
    ("xoxa-", 8),
    ("xoxr-", 8),
    ("xoxs-", 8),
    ("AIza", 20),
    ("glpat-", 10),
    ("npm_", 10),
    ("pypi-", 10),
    ("hf_", 10),
];

/// Result of redacting one prompt.
pub(super) struct Redaction {
    pub text: String,
    pub redacted: bool,
}

/// Mask likely credentials in `input` without changing unrelated text.
pub(super) fn redact(input: &str) -> Redaction {
    let (without_pem, mut redacted) = redact_pem_blocks(input);
    let mut text = String::with_capacity(without_pem.len());
    for line in without_pem.split_inclusive('\n') {
        let (next, changed) = redact_line(line);
        redacted |= changed;
        text.push_str(&next);
    }
    Redaction { text, redacted }
}

/// Placeholder identifier substituted for benign Rust cancellation-token
/// identifiers in the detection-only copy. It must not match any secret name.
const RUST_BENIGN_IDENT: &str = "navo_benign_rust_ident";

/// Exact allowed identifier and following syntax pairs for benign Rust
/// cancellation-token declarations and assignments. Matching is exact, with
/// identifier boundaries and no recursive parsing, so any other secret name or
/// value shape keeps failing closed.
const BENIGN_RUST_PATTERNS: &[(&str, &[&str])] = &[
    (
        "token",
        &[
            "= CancellationToken::new()",
            ": String",
            ": &str",
            ": CancellationToken",
            ": token.to_string()",
        ],
    ),
    (
        "cancellation_token",
        &[
            ": Option<CancellationToken>",
            "= Some(token)",
            "= other.cancellation_token",
        ],
    ),
    ("saw_token", &["= false", "= true"]),
];

/// Mask provably benign Rust cancellation-token syntax in a detection copy.
///
/// The returned string is only used to re-run the credential detector; callers
/// must keep using the original bytes for approval, digests and model input.
/// Lines containing quotes are never changed, and only exact allow-listed
/// identifier and right-hand patterns are masked, so real credentials still
/// fail closed. Returns `None` when no benign syntax was masked.
pub(super) fn mask_benign_rust_source(input: &str) -> Option<String> {
    let mut output = String::with_capacity(input.len());
    let mut changed = false;
    for line in input.split_inclusive('\n') {
        match mask_benign_rust_line(line) {
            Some(masked) => {
                changed = true;
                output.push_str(&masked);
            }
            None => output.push_str(line),
        }
    }
    changed.then_some(output)
}

/// Mask benign secret-named identifiers on one Rust source line.
fn mask_benign_rust_line(line: &str) -> Option<String> {
    // Quoted content (strings, chars, raw strings and lifetimes) is never
    // treated as benign Rust syntax.
    if line.bytes().any(|byte| matches!(byte, b'"' | b'\'' | b'`')) {
        return None;
    }
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        let starts_identifier = (byte.is_ascii_alphabetic() || byte == b'_')
            && (index == 0 || !is_ident_byte(bytes[index - 1]));
        if !starts_identifier {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while index < bytes.len() && is_ident_byte(bytes[index]) {
            index += 1;
        }
        if is_benign_rust_pattern(&line[start..index], &line[index..]) {
            spans.push((start, index));
        }
    }
    if spans.is_empty() {
        return None;
    }
    let mut output = String::with_capacity(line.len());
    let mut cursor = 0usize;
    for (start, end) in spans {
        output.push_str(&line[cursor..start]);
        output.push_str(RUST_BENIGN_IDENT);
        cursor = end;
    }
    output.push_str(&line[cursor..]);
    Some(output)
}

/// Report whether an exact identifier followed by an exact allowed right-hand
/// form with a clean trailing boundary is benign Rust cancellation syntax.
fn is_benign_rust_pattern(identifier: &str, rest: &str) -> bool {
    let Some((_, patterns)) = BENIGN_RUST_PATTERNS
        .iter()
        .find(|(name, _)| *name == identifier)
    else {
        return false;
    };
    // The identifier ends before any separating whitespace, so ignore only
    // leading spaces and tabs before matching the exact allowed patterns.
    let rest = rest.trim_start_matches([' ', '\t']);
    patterns.iter().any(|pattern| {
        rest.strip_prefix(pattern).is_some_and(|tail| {
            tail.is_empty()
                || matches!(
                    tail.as_bytes()[0],
                    b',' | b';' | b')' | b'}' | b']' | b'\r' | b'\n'
                )
        })
    })
}

fn redact_line(line: &str) -> (String, bool) {
    let (text, headers) = redact_auth_headers(line);
    let (text, assignments) = redact_assignments(&text);
    let (text, tokens) = redact_tokens(&text);
    (text, headers || assignments || tokens)
}

fn redact_pem_blocks(input: &str) -> (String, bool) {
    let mut output = String::with_capacity(input.len());
    let mut in_pem = false;
    let mut redacted = false;
    for line in input.split_inclusive('\n') {
        if in_pem {
            redacted = true;
            if let Some(end_start) = line.find("-----END") {
                let after = end_start + "-----END".len();
                let end = line[after..]
                    .find("-----")
                    .map(|offset| after + offset + "-----".len())
                    .unwrap_or(line.len());
                output.push_str(&line[end..]);
                in_pem = false;
            }
            continue;
        }
        if let Some(start) = line.find("-----BEGIN") {
            redacted = true;
            if let Some(end) = pem_end(&line[start..]).map(|offset| start + offset) {
                output.push_str(&line[..start]);
                output.push_str(PEM_MARKER);
                output.push_str(&line[end..]);
            } else {
                output.push_str(&line[..start]);
                output.push_str(PEM_MARKER);
                if line.ends_with('\n') {
                    output.push('\n');
                }
                in_pem = true;
            }
            continue;
        }
        output.push_str(line);
    }
    (output, redacted)
}

fn pem_end(text: &str) -> Option<usize> {
    let end_marker = text.find("-----END")?;
    let after = end_marker + "-----END".len();
    let close = text[after..].find("-----")?;
    Some(after + close + "-----".len())
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn boundary_before(bytes: &[u8], pos: usize) -> bool {
    pos == 0 || !is_ident_byte(bytes[pos - 1])
}

fn is_value_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'"' | b'\''
            | b','
            | b';'
            | b'}'
            | b']'
            | b')'
            | b'['
            | b'{'
            | b'('
            | b'`'
            | b'<'
            | b'>'
            | b'\r'
            | b'\n'
    )
}

fn is_assignment_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace() || is_value_delimiter(byte)
}

fn is_key_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn find_ci_from(haystack: &str, needle: &str, from: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || from >= bytes.len() || bytes.len() - from < needle.len() {
        return None;
    }
    let mut index = from;
    while index + needle.len() <= bytes.len() {
        if bytes[index..index + needle.len()].eq_ignore_ascii_case(needle) {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// Return the byte index of the closing quote for the quote at `open`.
fn closing_quote(bytes: &[u8], open: usize) -> Option<usize> {
    let quote = *bytes.get(open)?;
    let mut index = open + 1;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        if bytes[index] == quote {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// Replace sorted, overlapping spans with the redaction marker.
fn apply_spans(line: &str, mut spans: Vec<(usize, usize)>) -> Option<String> {
    if spans.is_empty() {
        return None;
    }
    spans.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| right.1.cmp(&left.1)));
    let bytes = line.as_bytes();
    let marker = MARKER.as_bytes();
    let mut output = String::with_capacity(line.len());
    let mut cursor = 0usize;
    let mut changed = false;
    for (start, end) in spans {
        if start < cursor || end > bytes.len() || start >= end {
            continue;
        }
        if &bytes[start..end] == marker || &bytes[start..end] == PEM_MARKER.as_bytes() {
            continue;
        }
        output.push_str(&line[cursor..start]);
        output.push_str(MARKER);
        cursor = end;
        changed = true;
    }
    if !changed {
        return None;
    }
    output.push_str(&line[cursor..]);
    Some(output)
}

/// Span of a header value after the header name ends at `after_name`.
fn header_value_span(bytes: &[u8], after_name: usize) -> Option<(usize, usize)> {
    let mut index = after_name;
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    if bytes.get(index) != Some(&b':') {
        return None;
    }
    index += 1;
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    if index >= bytes.len() || matches!(bytes[index], b'\r' | b'\n') {
        return None;
    }
    if matches!(bytes[index], b'"' | b'\'') {
        let close = closing_quote(bytes, index)?;
        if close <= index + 1 {
            return None;
        }
        return Some((index + 1, close));
    }
    let start = index;
    while index < bytes.len() && !is_value_delimiter(bytes[index]) {
        index += 1;
    }
    let mut end = index;
    while end > start && matches!(bytes[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    (end > start).then_some((start, end))
}

fn redact_auth_headers(line: &str) -> (String, bool) {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    for header in AUTH_HEADERS {
        let mut search = 0usize;
        while let Some(pos) = find_ci_from(line, header, search) {
            search = pos + header.len();
            if !boundary_before(bytes, pos) {
                continue;
            }
            if let Some((start, end)) = header_value_span(bytes, pos + header.len()) {
                spans.push((start, end));
            }
        }
    }
    match apply_spans(line, spans) {
        Some(text) => (text, true),
        None => (line.to_owned(), false),
    }
}

fn is_secret_name(identifier: &str) -> bool {
    let lower = identifier.to_ascii_lowercase();
    SECRET_NAMES.iter().any(|name| {
        lower == *name
            || lower.ends_with(&format!("_{name}"))
            || lower.ends_with(&format!("-{name}"))
    })
}

/// Span of an assignment value after the identifier ends at `after_ident`.
fn assignment_value_span(bytes: &[u8], after_ident: usize) -> Option<(usize, usize)> {
    let mut index = after_ident;
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    // Allow JSON-style keys such as `"password": "value"`.
    if index < bytes.len() && matches!(bytes[index], b'"' | b'\'') {
        index += 1;
    }
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    if bytes.get(index) == Some(&b':') {
        index += 1;
        if bytes.get(index) == Some(&b'=') {
            index += 1;
        }
    } else if bytes.get(index) == Some(&b'=') {
        index += 1;
    } else {
        return None;
    }
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    if index >= bytes.len() || matches!(bytes[index], b'\r' | b'\n') {
        return None;
    }
    if matches!(bytes[index], b'"' | b'\'') {
        let close = closing_quote(bytes, index)?;
        let start = index + 1;
        if close > start && &bytes[start..close] != MARKER.as_bytes() {
            return Some((start, close));
        }
        return None;
    }
    let start = index;
    while index < bytes.len() && !is_assignment_delimiter(bytes[index]) {
        index += 1;
    }
    if index > start && &bytes[start..index] != MARKER.as_bytes() {
        return Some((start, index));
    }
    None
}

fn redact_assignments(line: &str) -> (String, bool) {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        let starts_identifier = (byte.is_ascii_alphabetic() || byte == b'_')
            && (index == 0 || !is_ident_byte(bytes[index - 1]));
        if !starts_identifier {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while index < bytes.len() && is_ident_byte(bytes[index]) {
            index += 1;
        }
        let identifier = &line[start..index];
        if is_secret_name(identifier) {
            if let Some((value_start, value_end)) = assignment_value_span(bytes, index) {
                spans.push((value_start, value_end));
            }
        }
    }
    match apply_spans(line, spans) {
        Some(text) => (text, true),
        None => (line.to_owned(), false),
    }
}

fn redact_tokens(line: &str) -> (String, bool) {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    // Bearer tokens can appear outside an authorization header.
    let mut search = 0usize;
    while let Some(pos) = find_ci_from(line, "bearer", search) {
        search = pos + "bearer".len();
        if !boundary_before(bytes, pos) {
            continue;
        }
        let mut index = pos + "bearer".len();
        if !matches!(bytes.get(index), Some(b' ' | b'\t')) {
            continue;
        }
        while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
            index += 1;
        }
        let start = index;
        while index < bytes.len()
            && !is_value_delimiter(bytes[index])
            && !bytes[index].is_ascii_whitespace()
        {
            index += 1;
        }
        if index.saturating_sub(start) >= 4 && &bytes[start..index] != MARKER.as_bytes() {
            spans.push((start, index));
        }
    }
    // Common API key prefixes.
    for (prefix, min_extra) in KEY_PREFIXES {
        let mut search = 0usize;
        while let Some(pos) = find_ci_from(line, prefix, search) {
            search = pos + prefix.len();
            if !boundary_before(bytes, pos) {
                continue;
            }
            let mut index = pos + prefix.len();
            while index < bytes.len() && is_key_char(bytes[index]) {
                index += 1;
            }
            if index - (pos + prefix.len()) >= *min_extra {
                spans.push((pos, index));
            }
        }
    }
    // JSON Web Tokens.
    let mut search = 0usize;
    while let Some(pos) = find_ci_from(line, "eyj", search) {
        search = pos + 3;
        if !boundary_before(bytes, pos) {
            continue;
        }
        let mut index = pos;
        let mut dots = 0usize;
        while index < bytes.len() && (is_key_char(bytes[index]) || bytes[index] == b'.') {
            if bytes[index] == b'.' {
                dots += 1;
            }
            index += 1;
        }
        while index > pos && bytes[index - 1] == b'.' {
            index -= 1;
        }
        if dots >= 2 && index - pos >= 20 {
            spans.push((pos, index));
        }
    }
    // Credentials embedded in URLs: `scheme://user:password@host`.
    let mut search = 0usize;
    while let Some(offset) = line[search..].find("://") {
        let scheme_end = search + offset;
        let mut index = scheme_end + 3;
        let mut colon = None;
        let mut at = None;
        while index < bytes.len() {
            let byte = bytes[index];
            if is_value_delimiter(byte) || byte.is_ascii_whitespace() {
                break;
            }
            if byte == b'/' || byte == b'?' || byte == b'#' {
                break;
            }
            if byte == b':' && colon.is_none() {
                colon = Some(index);
            }
            if byte == b'@' {
                at = Some(index);
                break;
            }
            index += 1;
        }
        if let (Some(colon), Some(at)) = (colon, at) {
            if at > colon + 1 {
                spans.push((colon + 1, at));
            }
        }
        search = scheme_end + 3;
        if search >= line.len() {
            break;
        }
    }
    match apply_spans(line, spans) {
        Some(text) => (text, true),
        None => (line.to_owned(), false),
    }
}
