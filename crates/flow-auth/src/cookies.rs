use flow_core::{FlowError, FlowResult};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

pub const TARGET_COOKIES: &[&str] = &[
    "__Secure-1PSID",
    "__Secure-1PSIDTS",
    "__Secure-1PAPISID",
    "__Secure-3PSID",
    "__Secure-3PAPISID",
    "SAPISID",
    "SID",
    "HSID",
    "SSID",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CookieRecord {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub expires: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CookieJar {
    pub cookies: HashMap<String, String>,
    #[serde(default)]
    pub records: Vec<CookieRecord>,
    #[serde(default)]
    pub authuser: Option<u32>,
    #[serde(default)]
    pub account_email: Option<String>,
    pub source: String,
}

impl CookieJar {
    pub fn has_required_session(&self) -> bool {
        self.cookies.contains_key("__Secure-1PSID") || self.cookies.contains_key("SID")
    }

    pub fn to_cookie_header(&self) -> String {
        let mut pairs: Vec<String> = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        pairs.sort();
        pairs.join("; ")
    }
}

/// Copies Firefox `cookies.sqlite` (plus `-wal` and `-shm` if present) to an isolated temp dir
/// for WAL-safe, zero-lock-contention extraction of Google session cookies.
pub fn harvest_firefox_cookies_from_db(db_path: &Path) -> FlowResult<CookieJar> {
    if !db_path.exists() {
        return Err(FlowError::AuthRequired(format!(
            "Firefox cookies.sqlite not found at {}",
            db_path.display()
        )));
    }

    let tmp = TempDir::new()?;
    let dst = tmp.path().join("cookies.sqlite");
    fs::copy(db_path, &dst)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{}", db_path.display(), suffix));
        if sidecar.exists() {
            let _ = fs::copy(&sidecar, tmp.path().join(format!("cookies.sqlite{suffix}")));
        }
    }

    let conn = Connection::open_with_flags(&dst, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| {
        FlowError::AuthRequired(format!("Failed opening copied cookies.sqlite: {e}"))
    })?;

    let mut stmt = conn
        .prepare(
            "SELECT name, value, host, path, isSecure, isHttpOnly, expiry FROM moz_cookies
             WHERE host IN ('.google.com', 'google.com', 'flow.google.com', 'labs.google', 'accounts.google.com')",
        )
        .map_err(|e| FlowError::AuthRequired(format!("SQLite query failed: {e}")))?;

    let mut cookies = HashMap::new();
    let mut records = Vec::new();
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)? != 0,
                row.get::<_, i64>(5)? != 0,
                row.get::<_, i64>(6).ok(),
            ))
        })
        .map_err(|e| FlowError::AuthRequired(format!("SQLite row read failed: {e}")))?;

    for row in rows.flatten() {
        let (name, value, host, path, secure, http_only, expires) = row;
        records.push(CookieRecord {
            name: name.clone(),
            value: value.clone(),
            domain: host.clone(),
            path,
            secure,
            http_only,
            expires,
        });
        if TARGET_COOKIES.contains(&name.as_str()) {
            // Prefer exact flow.google.com or .google.com entries
            if !cookies.contains_key(&name) || host == "flow.google.com" || host == ".google.com" {
                cookies.insert(name, value);
            }
        }
    }

    let jar = CookieJar {
        cookies,
        records,
        authuser: None,
        account_email: None,
        source: format!("firefox:{}", db_path.display()),
    };

    if !jar.has_required_session() {
        return Err(FlowError::AuthRequired(
            "No __Secure-1PSID or SID cookie found in Firefox profile; sign in to flow.google.com in Firefox first."
                .into(),
        ));
    }
    Ok(jar)
}

/// Auto-discovers Firefox `cookies.sqlite` paths on Linux, macOS, and Windows.
pub fn discover_firefox_cookie_dbs() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = dirs::home_dir() {
        let roots = [
            home.join(".mozilla/firefox"),
            home.join("Library/Application Support/Firefox/Profiles"),
            home.join("AppData/Roaming/Mozilla/Firefox/Profiles"),
        ];
        for root in roots {
            if let Ok(entries) = fs::read_dir(root) {
                for entry in entries.flatten() {
                    let db = entry.path().join("cookies.sqlite");
                    if db.is_file() {
                        candidates.push(db);
                    }
                }
            }
        }
    }
    candidates.sort_by_key(|p| {
        fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .map(std::cmp::Reverse)
    });
    candidates
}
