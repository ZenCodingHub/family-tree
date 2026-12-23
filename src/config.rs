//! Central application configuration, parsed once from the environment.
//!
//! All environment variables are read a single time on first access and kept
//! in a [`OnceLock`], so later reads are cheap typed field accesses instead of
//! repeated env lookups and string matching. Truthy boolean values accept
//! `1`, `true`, `yes`, or `on` (case-insensitive).

use std::{path::PathBuf, sync::OnceLock};

/// Read a boolean env var. Recognized truthy values: `1`, `true`, `yes`,
/// `on` (case-insensitive); anything else falsy or unset yields `default`.
fn env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => default,
    }
}

/// Read a string env var; unset or blank values yield `default`.
fn env_or(key: &str, default: &str) -> String {
    match std::env::var(key) {
        Ok(v) if !v.trim().is_empty() => v,
        _ => default.to_string(),
    }
}

/// Read an unsigned integer env var; unset or unparseable values yield `default`.
fn env_num<T: std::str::FromStr>(key: &str, default: T) -> T {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<T>().ok())
        .unwrap_or(default)
}

/// Clamp a parsed value below `minimum` back to `default`.
fn clamped(value: i64, minimum: i64, default: i64) -> i64 {
    if value >= minimum { value } else { default }
}

#[derive(Debug)]
pub struct Config {
    /// Directory holding the database and GEDCOM file (`DATA_FOLDER`).
    pub data_folder: PathBuf,
    /// SQLite database filename (`DB_NAME`).
    pub db_name: String,
    /// GEDCOM filename (`GED_NAME`).
    pub ged_name: String,
    /// HTTP listen port (`PORT`).
    pub port: u16,
    /// Hostname or IP address to bind the HTTP server to (`HOST`).
    pub host: String,
    /// Days to retain audit entries and revoked invites (`AUDIT_RETENTION`).
    pub audit_retention_days: i64,
    /// Whether audit logging is enabled (inverted `AUDIT_DISABLED`).
    pub audit_enabled: bool,
    /// Whether the site footer is rendered (inverted `DISABLE_FOOTER`).
    pub show_footer: bool,
    /// Whether search engines may index the site (`ALLOW_SEARCH_ENGINES`).
    pub allow_search_engines: bool,
}

impl Config {
    fn from_env() -> Self {
        Self {
            data_folder: PathBuf::from(env_or("DATA_FOLDER", "./data")),
            db_name: env_or("DB_NAME", "family_tree.db"),
            ged_name: env_or("GED_NAME", "family_tree.ged"),
            port: env_num("PORT", 8088u16),
            audit_retention_days: {
                let days = env_num::<i64>("AUDIT_RETENTION", 7);
                clamped(days, 1, 7)
            },
            audit_enabled: !env_bool("AUDIT_DISABLED", false),
            host: env_or("HOST", "0.0.0.0"),
            show_footer: !env_bool("DISABLE_FOOTER", false),
            allow_search_engines: env_bool("ALLOW_SEARCH_ENGINES", false),
        }
    }
}

/// Parsed once on first access; later reads are cheap field accesses.
static CONFIG: OnceLock<Config> = OnceLock::new();

/// Process-wide configuration snapshot (call after loading `.env`).
pub fn get() -> &'static Config {
    CONFIG.get_or_init(Config::from_env)
}

/// Build version embedded at Docker build time (ARG APP_VERSION=${{ github.sha }}).
pub const APP_VERSION: &str = match option_env!("APP_VERSION") {
    Some(v) => v,
    None => "development",
};
