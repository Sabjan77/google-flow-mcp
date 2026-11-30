use crate::accounts::{AccountRegistry, AccountRegistryData};
use crate::cookies::{discover_firefox_cookie_dbs, CookieJar, CookieRecord};
use flow_core::{FlowError, FlowResult};
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncedAccountReport {
    pub email: String,
    pub authuser: u32,
    pub firefox_profile: String,
    pub cookie_count: usize,
    pub cookies_file: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MultiAccountSyncResult {
    pub active_account: String,
    pub synced_accounts: Vec<SyncedAccountReport>,
    pub scanned_profiles: usize,
}

/// Extracts all Google-domain cookies from a single Firefox `cookies.sqlite` using a WAL-safe temp copy.
fn read_all_google_cookies_from_db(db_path: &Path) -> FlowResult<CookieJar> {
    let tmp = TempDir::new()?;
    let dst = tmp.path().join("cookies.sqlite");
    fs::copy(db_path, &dst)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{}", db_path.display(), suffix));
        if sidecar.exists() {
            let _ = fs::copy(&sidecar, tmp.path().join(format!("cookies.sqlite{suffix}")));
        }
    }

    let conn = Connection::open_with_flags(&dst, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| FlowError::AuthRequired(format!("SQLite open failed: {e}")))?;

    let mut stmt = conn
        .prepare("SELECT name, value, host, path, isSecure, isHttpOnly, expiry FROM moz_cookies WHERE host LIKE '%google.com%' OR host LIKE '%labs.google%'")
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
        .map_err(|e| FlowError::AuthRequired(format!("SQLite read failed: {e}")))?;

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
        if !cookies.contains_key(&name) || host == "flow.google.com" || host == ".google.com" {
            cookies.insert(name, value);
        }
    }

    Ok(CookieJar {
        cookies,
        records,
        authuser: None,
        account_email: None,
        source: format!("firefox:{}", db_path.display()),
    })
}

/// Resolves signed-in Gmail addresses + `authuser` index for a Firefox CookieJar via Google's `ListAccounts`.
async fn identify_accounts_for_jar(http: &reqwest::Client, jar: &CookieJar) -> Vec<(u32, String)> {
    let resp = http
        .post("https://accounts.google.com/ListAccounts?gpsia=1&source=ogb&json=standard")
        .header("Cookie", jar.to_cookie_header())
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:132.0) Gecko/20100101 Firefox/132.0",
        )
        .body(" ")
        .send()
        .await;

    let body = match resp {
        Ok(r) => r.text().await.unwrap_or_default(),
        Err(_) => return Vec::new(),
    };

    let re = Regex::new(r"[a-zA-Z0-9._%+-]+@gmail\.com").unwrap();
    let mut seen = HashSet::new();
    let mut emails = Vec::new();
    let mut idx = 0u32;
    for m in re.find_iter(&body) {
        let e = m.as_str().to_string();
        if seen.insert(e.clone()) {
            emails.push((idx, e));
            idx += 1;
        }
    }
    emails
}

/// Windowless multi-account Firefox sync:
/// Scans all Firefox profiles (newest first), resolves live Google accounts, writes per-account
/// `profiles/<email>/cookies.json`, and updates `accounts.json` + `account.txt`.
pub async fn sync_all_firefox_accounts(state_dir: &Path) -> FlowResult<MultiAccountSyncResult> {
    let dbs = discover_firefox_cookie_dbs();
    let scanned_profiles = dbs.len();
    let registry = AccountRegistry::new(state_dir.to_path_buf())?;

    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| FlowError::AuthRequired(format!("HTTP init failed: {e}")))?;

    let mut seen_emails = HashSet::new();
    let mut synced_accounts = Vec::new();

    for db in dbs {
        let jar = match read_all_google_cookies_from_db(&db) {
            Ok(j) if j.has_required_session() => j,
            _ => continue,
        };
        let prof_name = db
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "unknown".into());

        let emails = identify_accounts_for_jar(&http, &jar).await;
        for (authuser, email) in emails {
            if !seen_emails.insert(email.clone()) {
                continue; // Keep newest Firefox profile per account
            }
            let prof_dir = registry.profile_dir(&email);
            fs::create_dir_all(&prof_dir)?;
            let cookies_file = prof_dir.join("cookies.json");
            let mut acct_jar = jar.clone();
            acct_jar.authuser = Some(authuser);
            acct_jar.account_email = Some(email.clone());
            fs::write(
                &cookies_file,
                serde_json::to_string_pretty(&acct_jar).unwrap_or_default(),
            )?;

            let _ = registry.upsert_account(&email, None)?;
            synced_accounts.push(SyncedAccountReport {
                email,
                authuser,
                firefox_profile: prof_name.clone(),
                cookie_count: acct_jar.cookies.len(),
                cookies_file,
            });
        }
    }

    if synced_accounts.is_empty() {
        return Err(FlowError::AuthRequired(
            "No signed-in Firefox Google accounts found. Sign in to flow.google.com in Firefox first."
                .into(),
        ));
    }

    let data: AccountRegistryData = registry.load()?;
    Ok(MultiAccountSyncResult {
        active_account: data.active_account,
        synced_accounts,
        scanned_profiles,
    })
}

/// Loads the persisted `CookieJar` for the active account from `profiles/<email>/cookies.json`.
pub fn load_active_account_cookies(state_dir: &Path) -> FlowResult<(String, CookieJar)> {
    let registry = AccountRegistry::new(state_dir.to_path_buf())?;
    let data = registry.load()?;
    let active = data.active_account;
    let cookies_file = registry.profile_dir(&active).join("cookies.json");
    if !cookies_file.exists() {
        return Err(FlowError::AuthRequired(format!(
            "No synced cookies for active account `{active}`. Run `google-flow-mcp sync`."
        )));
    }
    let raw = fs::read_to_string(&cookies_file)?;
    let jar: CookieJar = serde_json::from_str(&raw)
        .map_err(|e| FlowError::AuthRequired(format!("Corrupt cookies.json for {active}: {e}")))?;
    Ok((active, jar))
}
