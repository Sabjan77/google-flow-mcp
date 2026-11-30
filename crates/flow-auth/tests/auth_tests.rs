use flow_auth::{
    compute_sapisidhash, extract_wiz_tokens, harvest_firefox_cookies_from_db, AccountRegistry,
    SessionLock,
};
use rusqlite::Connection;
use tempfile::TempDir;

#[test]
fn harvests_google_cookies_from_firefox_sqlite_safely() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("cookies.sqlite");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "CREATE TABLE moz_cookies (name TEXT, value TEXT, host TEXT, path TEXT, isSecure INTEGER, isHttpOnly INTEGER, expiry INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO moz_cookies VALUES ('__Secure-1PSID', 'tok_psid_123', '.google.com', '/', 1, 1, 1893456000)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO moz_cookies VALUES ('SAPISID', 'tok_sapisid_456', '.google.com', '/', 1, 0, 1893456000)",
        [],
    )
    .unwrap();
    drop(conn);

    let jar = harvest_firefox_cookies_from_db(&db_path).unwrap();
    assert!(jar.has_required_session());
    assert_eq!(jar.cookies.get("__Secure-1PSID").unwrap(), "tok_psid_123");
    assert!(jar.to_cookie_header().contains("SAPISID=tok_sapisid_456"));
}

#[test]
fn extracts_wiz_tokens_and_computes_sapisidhash() {
    let html = r#"<script>window.WIZ_global_data = {"SNlM0e":"AJi4Qf_test_csrf","cfb2h":"boq_flow_20261129"};</script>"#;
    let tokens = extract_wiz_tokens(html);
    assert!(tokens.is_valid());
    assert_eq!(tokens.snlm0e, "AJi4Qf_test_csrf");
    assert_eq!(tokens.cfb2h, "boq_flow_20261129");

    let header = compute_sapisidhash("my_sapisid", "https://flow.google.com", Some(1700000000));
    assert!(header.starts_with("SAPISIDHASH 1700000000_"));
    assert_eq!(header.len(), "SAPISIDHASH 1700000000_".len() + 40);
}

#[test]
fn session_lock_prevents_dual_ownership_and_registry_switches_accounts() {
    let dir = TempDir::new().unwrap();
    let _lock1 = SessionLock::acquire(dir.path(), "stdio").unwrap();
    assert!(SessionLock::acquire(dir.path(), "serve").is_err());

    let reg = AccountRegistry::new(dir.path().to_path_buf()).unwrap();
    reg.upsert_account("alice@example.com", Some(50)).unwrap();
    reg.upsert_account("bob@example.com", Some(500)).unwrap();
    let switched = reg.switch_account("bob").unwrap();
    assert_eq!(switched, "bob@example.com");
}
