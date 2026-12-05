//! Secret and PII scanner for modpack config/text files.
//!
//! Scans config files before export or sharing for API keys, tokens, passwords, webhooks,
//! email addresses, IP addresses, and personal file paths. Supports copy-only redaction so
//! the user's real instance files on disk are NEVER modified.

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

/// Category of sensitive data detected in a text/config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FindingKind {
    ApiKeyOrToken,
    Password,
    WebhookUrl,
    EmailAddress,
    IpAddress,
    PersonalFilePath,
}

impl FindingKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ApiKeyOrToken => "API Key / Token",
            Self::Password => "Password",
            Self::WebhookUrl => "Webhook URL",
            Self::EmailAddress => "Email Address",
            Self::IpAddress => "IP Address",
            Self::PersonalFilePath => "Personal File Path",
        }
    }

    pub fn redaction_placeholder(self) -> &'static str {
        match self {
            Self::ApiKeyOrToken => "<REDACTED_SECRET>",
            Self::Password => "<REDACTED_PASSWORD>",
            Self::WebhookUrl => "<REDACTED_WEBHOOK>",
            Self::EmailAddress => "<REDACTED_EMAIL>",
            Self::IpAddress => "<REDACTED_IP>",
            Self::PersonalFilePath => "~",
        }
    }
}

/// User's chosen resolution for a single scanner finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingResolution {
    /// Blocks export until resolved.
    Unresolved,
    /// Redacts ONLY the copy placed inside the exported modpack (real instance file untouched).
    RedactInPack,
    /// Excludes the entire file from the exported modpack.
    ExcludeFile,
    /// User explicitly reviewed and confirmed this finding is safe to include.
    ConfirmedSafe,
}

/// A single sensitive-data finding inside a file candidate for export.
#[derive(Debug, Clone)]
pub struct SecretFinding {
    pub id: String,
    pub rel_path: String,
    pub line_number: usize,
    pub kind: FindingKind,
    pub description: String,
    /// Safe redacted preview snippet (never logs or leaks the full secret value).
    pub preview: String,
    /// Byte offset start in the original file text (for copy-only redaction).
    pub byte_start: usize,
    /// Byte offset end in the original file text (for copy-only redaction).
    pub byte_end: usize,
    /// Placeholder text to substitute if `RedactInPack` is selected.
    pub replacement: String,
}

struct CompiledRules {
    webhook: Option<Regex>,
    known_token: Option<Regex>,
    kv_secret: Option<Regex>,
    kv_password: Option<Regex>,
    email: Option<Regex>,
    ipv4: Option<Regex>,
    personal_path: Option<Regex>,
}

fn rules() -> &'static CompiledRules {
    static RULES: OnceLock<CompiledRules> = OnceLock::new();
    RULES.get_or_init(|| CompiledRules {
        webhook: Regex::new(
            r"(?i)https?://(?:(?:ptb\.|canary\.)?discord(?:app)?\.com/api/webhooks/[^\s\x22'\}\]]+|hooks\.slack\.com/services/[^\s\x22'\}\]]+)",
        )
        .ok(),
        known_token: Regex::new(
            r"(?:\$2[aby]\$\d{2}\$[./A-Za-z0-9]{53}|ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}|sk-[A-Za-z0-9_-]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|Bearer\s+[A-Za-z0-9._\-]{16,})",
        )
        .ok(),
        // Matches JSON or key=value lines with token/api_key/secret keys and non-empty values
        kv_secret: Regex::new(
            r#"(?i)(?:["']?(?:api[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token|bot[_-]?token|client[_-]?secret|webhook[_-]?secret|curseforge[_-]?key|owner[_-]?key|token|secret)["']?\s*[:=]\s*["']?)([^\s"',\}\]]{6,})"#,
        )
        .ok(),
        kv_password: Regex::new(
            r#"(?i)(?:["']?(?:password|passwd|passphrase|pwd|server[_-]?password)["']?\s*[:=]\s*["']?)([^\s"',\}\]]{1,})"#,
        )
        .ok(),
        email: Regex::new(
            r"\b[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}\b",
        )
        .ok(),
        ipv4: Regex::new(
            r"\b(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\b",
        )
        .ok(),
        personal_path: Regex::new(
            r"(?i)(?:[A-Z]:[/\\]{1,2}Users[/\\]{1,2}[^/\\\s\x22']+)|(?:/Users/[^/\s\x22']+)|(?:/home/[^/\s\x22']+)",
        )
        .ok(),
    })
}

/// Scans a UTF-8 text/config file for secrets and PII.
pub fn scan_text_content(rel_path: &str, text: &str) -> Vec<SecretFinding> {
    let compiled = rules();
    let mut findings = Vec::new();
    let mut offset = 0usize;

    for (line_idx, raw_line) in text.split_inclusive('\n').enumerate() {
        let line_no = line_idx + 1;
        let line = raw_line.trim_end_matches(['\r', '\n']);

        // Track byte ranges already matched on this line to avoid duplicate overlapping findings.
        let mut covered: Vec<(usize, usize)> = Vec::new();

        // 1. Webhooks
        if let Some(ref re) = compiled.webhook {
            for m in re.find_iter(line) {
                push_finding(
                    &mut findings,
                    &mut covered,
                    rel_path,
                    line_no,
                    line,
                    offset + m.start(),
                    offset + m.end(),
                    m.start(),
                    m.end(),
                    FindingKind::WebhookUrl,
                    "Webhook URL detected",
                );
            }
        }

        // 2. Known high-confidence API keys / tokens
        if let Some(ref re) = compiled.known_token {
            for m in re.find_iter(line) {
                push_finding(
                    &mut findings,
                    &mut covered,
                    rel_path,
                    line_no,
                    line,
                    offset + m.start(),
                    offset + m.end(),
                    m.start(),
                    m.end(),
                    FindingKind::ApiKeyOrToken,
                    "API key or bearer token pattern detected",
                );
            }
        }

        // 3. Key-value passwords
        if let Some(ref re) = compiled.kv_password {
            for caps in re.captures_iter(line) {
                if let Some(val) = caps.get(1) {
                    let s = val.as_str();
                    if is_benign_placeholder(s) {
                        continue;
                    }
                    push_finding(
                        &mut findings,
                        &mut covered,
                        rel_path,
                        line_no,
                        line,
                        offset + val.start(),
                        offset + val.end(),
                        val.start(),
                        val.end(),
                        FindingKind::Password,
                        "Non-empty password value detected",
                    );
                }
            }
        }

        // 4. Key-value secrets/tokens
        if let Some(ref re) = compiled.kv_secret {
            for caps in re.captures_iter(line) {
                if let Some(val) = caps.get(1) {
                    let s = val.as_str();
                    if is_benign_placeholder(s) {
                        continue;
                    }
                    push_finding(
                        &mut findings,
                        &mut covered,
                        rel_path,
                        line_no,
                        line,
                        offset + val.start(),
                        offset + val.end(),
                        val.start(),
                        val.end(),
                        FindingKind::ApiKeyOrToken,
                        "Secret/token value detected",
                    );
                }
            }
        }

        // 5. Emails
        if let Some(ref re) = compiled.email {
            for m in re.find_iter(line) {
                push_finding(
                    &mut findings,
                    &mut covered,
                    rel_path,
                    line_no,
                    line,
                    offset + m.start(),
                    offset + m.end(),
                    m.start(),
                    m.end(),
                    FindingKind::EmailAddress,
                    "Email address detected",
                );
            }
        }

        // 6. IPv4 addresses (skip loopback & unspecified 0.0.0.0)
        if let Some(ref re) = compiled.ipv4 {
            for m in re.find_iter(line) {
                let ip = m.as_str();
                if ip == "127.0.0.1" || ip == "0.0.0.0" || ip == "255.255.255.255" {
                    continue;
                }
                push_finding(
                    &mut findings,
                    &mut covered,
                    rel_path,
                    line_no,
                    line,
                    offset + m.start(),
                    offset + m.end(),
                    m.start(),
                    m.end(),
                    FindingKind::IpAddress,
                    "IP address detected",
                );
            }
        }

        // 7. Personal home directory paths (Windows/macOS/Linux)
        if let Some(ref re) = compiled.personal_path {
            for m in re.find_iter(line) {
                push_finding(
                    &mut findings,
                    &mut covered,
                    rel_path,
                    line_no,
                    line,
                    offset + m.start(),
                    offset + m.end(),
                    m.start(),
                    m.end(),
                    FindingKind::PersonalFilePath,
                    "Personal user directory path detected",
                );
            }
        }

        offset += raw_line.len();
    }

    findings
}

#[allow(clippy::too_many_arguments)]
fn push_finding(
    findings: &mut Vec<SecretFinding>,
    covered: &mut Vec<(usize, usize)>,
    rel_path: &str,
    line_number: usize,
    line: &str,
    byte_start: usize,
    byte_end: usize,
    line_start: usize,
    line_end: usize,
    kind: FindingKind,
    description: &str,
) {
    if covered
        .iter()
        .any(|(s, e)| !(byte_end <= *s || byte_start >= *e))
    {
        return;
    }
    covered.push((byte_start, byte_end));

    let replacement = kind.redaction_placeholder().to_owned();
    let preview = build_redacted_preview(line, line_start, line_end, &replacement);
    let id = format!("{rel_path}:{line_number}:{byte_start}:{kind:?}");

    findings.push(SecretFinding {
        id,
        rel_path: rel_path.to_owned(),
        line_number,
        kind,
        description: description.to_owned(),
        preview,
        byte_start,
        byte_end,
        replacement,
    });
}

fn build_redacted_preview(
    line: &str,
    match_start: usize,
    match_end: usize,
    placeholder: &str,
) -> String {
    let prefix = line.get(..match_start).unwrap_or("");
    let suffix = line.get(match_end..).unwrap_or("");
    let combined = format!("{prefix}{placeholder}{suffix}");
    let trimmed = combined.trim();
    if trimmed.chars().count() > 110 {
        let mut short: String = trimmed.chars().take(107).collect();
        short.push_str("...");
        short
    } else {
        trimmed.to_owned()
    }
}

fn is_benign_placeholder(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "null"
            | "none"
            | "false"
            | "true"
            | "changeme"
            | "<redacted_secret>"
            | "<redacted_password>"
            | "your_password_here"
            | "your_token_here"
    ) || lower.starts_with("<redacted_")
}

/// Applies all `FindingResolution::RedactInPack` replacements to an in-memory copy of `text`.
///
/// The original file on disk is NEVER modified.
pub fn apply_redactions_to_copy(
    text: &str,
    findings: &[SecretFinding],
    resolutions: &HashMap<String, FindingResolution>,
) -> String {
    let mut spans: Vec<(usize, usize, &str)> = findings
        .iter()
        .filter(|f| {
            resolutions.get(&f.id).copied() == Some(FindingResolution::RedactInPack)
                && f.byte_start <= f.byte_end
                && f.byte_end <= text.len()
        })
        .map(|f| (f.byte_start, f.byte_end, f.replacement.as_str()))
        .collect();

    if spans.is_empty() {
        return text.to_owned();
    }

    spans.sort_by_key(|(start, _, _)| *start);

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (start, end, replacement) in spans {
        if start < cursor {
            continue;
        }
        if let Some(chunk) = text.get(cursor..start) {
            out.push_str(chunk);
        }
        out.push_str(replacement);
        cursor = end;
    }
    if let Some(tail) = text.get(cursor..) {
        out.push_str(tail);
    }
    out
}
