//! Environment-based server configuration with strict secret validation.
//!
//! Refuses to start if required secrets (`HYXIUM_ADMIN_TOKEN`, `HYXIUM_OWNER_KEY_PEPPER`)
//! are missing, too short, or still set to example placeholder values.

use std::net::SocketAddr;
use std::path::PathBuf;

use secrecy::{ExposeSecret, SecretString};

const MIN_SECRET_LEN: usize = 32;

const FORBIDDEN_PLACEHOLDERS: &[&str] = &[
    "change_me",
    "replace_with",
    "example",
    "your_secret",
    "your_token",
    "placeholder",
];

/// Validated runtime configuration for `hyxium-server`.
#[derive(Clone)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub db_path: PathBuf,
    pub admin_token: SecretString,
    pub owner_key_pepper: SecretString,
    pub trust_proxy_headers: bool,
}

impl ServerConfig {
    /// Loads and strictly validates configuration from environment variables.
    pub fn from_env() -> Result<Self, String> {
        let bind_raw =
            std::env::var("HYXIUM_SERVER_BIND").unwrap_or_else(|_| "127.0.0.1:8080".to_owned());
        let bind_addr: SocketAddr = bind_raw
            .parse()
            .map_err(|err| format!("Invalid HYXIUM_SERVER_BIND '{bind_raw}': {err}"))?;

        let db_path = std::env::var("HYXIUM_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("./data/hyxium-server.db"));

        let admin_token = load_required_secret("HYXIUM_ADMIN_TOKEN")?;
        let owner_key_pepper = load_required_secret("HYXIUM_OWNER_KEY_PEPPER")?;

        let trust_proxy_headers = std::env::var("HYXIUM_TRUST_PROXY").ok().is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
        });

        Ok(Self {
            bind_addr,
            db_path,
            admin_token,
            owner_key_pepper,
            trust_proxy_headers,
        })
    }

    /// Validates a secret string against length and placeholder rules.
    pub fn validate_secret_value(var_name: &str, raw: &str) -> Result<SecretString, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!(
                "Refusing to start: required environment variable {var_name} is missing or empty."
            ));
        }
        let lower = trimmed.to_ascii_lowercase();
        if FORBIDDEN_PLACEHOLDERS.iter().any(|p| lower.contains(p)) {
            return Err(format!(
                "Refusing to start: {var_name} still contains an example placeholder value. Generate a real random secret (>= {MIN_SECRET_LEN} chars)."
            ));
        }
        if trimmed.len() < MIN_SECRET_LEN {
            return Err(format!(
                "Refusing to start: {var_name} must be at least {MIN_SECRET_LEN} characters long."
            ));
        }
        Ok(SecretString::from(trimmed.to_owned()))
    }

    pub fn admin_token_bytes(&self) -> &[u8] {
        self.admin_token.expose_secret().as_bytes()
    }

    pub fn owner_key_pepper_str(&self) -> &str {
        self.owner_key_pepper.expose_secret()
    }
}

fn load_required_secret(var_name: &str) -> Result<SecretString, String> {
    let raw = std::env::var(var_name).map_err(|_| {
        format!(
            "Refusing to start: required environment variable {var_name} is not set. See .env.example."
        )
    })?;
    ServerConfig::validate_secret_value(var_name, &raw)
}
