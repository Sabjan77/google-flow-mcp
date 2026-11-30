use crate::transport::{
    CreditBalance, EditClipV2vRequest, ExtendClipRequest, FlowAsset, FlowProject, FlowTransport,
    GenerateImageRequest, GenerateVideoRequest, OperationHandle,
};
use async_trait::async_trait;
use chromiumoxide::browser::Browser;
use chromiumoxide::cdp::browser_protocol::browser::{
    SetDownloadBehaviorBehavior, SetDownloadBehaviorParams,
};
use chromiumoxide::cdp::browser_protocol::network::CookieParam;
use chromiumoxide::cdp::browser_protocol::storage::SetCookiesParams;
use flow_auth::CookieJar;
use flow_core::{ChargeState, FlowError, FlowResult, ModelCatalog, NextAction};
use futures::StreamExt;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use uuid::Uuid;

pub const FLOW_APP_URL: &str = "https://flow.google.com";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpBridgeConfig {
    pub profile_dir: PathBuf,
    pub cache_dir: PathBuf,
    #[serde(default = "default_downloads_dir")]
    pub downloads_dir: PathBuf,
    pub headless: bool,
    pub min_jitter_ms: u64,
    pub max_jitter_ms: u64,
    #[serde(default = "default_cdp_port")]
    pub port: u16,
    #[serde(default)]
    pub state_dir: Option<PathBuf>,
    #[serde(default)]
    pub firefox_cookies: Option<CookieJar>,
}

fn default_cdp_port() -> u16 {
    9244
}

fn default_downloads_dir() -> PathBuf {
    PathBuf::from(".google-flow-obscura-mcp/downloads")
}

impl Default for CdpBridgeConfig {
    fn default() -> Self {
        Self {
            profile_dir: PathBuf::from(".google-flow-mcp/cdp-profile"),
            cache_dir: PathBuf::from(".google-flow-mcp/cache"),
            downloads_dir: default_downloads_dir(),
            headless: true, // Always 100% headless (--headless=new) so no Chrome window pops up
            min_jitter_ms: 450,
            max_jitter_ms: 1400,
            port: 9244,
            state_dir: None,
            firefox_cookies: None,
        }
    }
}

/// Persistent `chromiumoxide` CDP worker for `flow.google.com`.
/// Injects long-lived Firefox cookies into Chrome CDP to bypass Chrome DBSC auto-signout,
/// drives `flow.google.com` inside a real browser context (live reCAPTCHA), and downloads the MP4.
pub struct CdpFlowBridge {
    config: CdpBridgeConfig,
}

impl CdpFlowBridge {
    pub fn new(config: CdpBridgeConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &CdpBridgeConfig {
        &self.config
    }

    async fn human_pace(&self) {
        let ms = rand::thread_rng().gen_range(self.config.min_jitter_ms..=self.config.max_jitter_ms);
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    fn find_chrome_exe() -> FlowResult<PathBuf> {
        let candidates = [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            "/usr/bin/google-chrome",
            "/usr/bin/chromium",
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        ];
        for c in candidates {
            let p = PathBuf::from(c);
            if p.is_file() {
                return Ok(p);
            }
        }
        Err(FlowError::AuthRequired("Chrome executable not found on system.".into()))
    }

    fn resolve_active_jar(&self) -> (Option<CookieJar>, PathBuf) {
        if let Some(sd) = &self.config.state_dir {
            if let Ok((email, jar)) = flow_auth::load_active_account_cookies(sd) {
                let slug: String = email
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                let acct_dir = self.config.profile_dir.join(slug);
                return (Some(jar), acct_dir);
            }
        }
        (self.config.firefox_cookies.clone(), self.config.profile_dir.clone())
    }

    fn apply_account_route(url: &str, _email: Option<&str>, authuser: Option<u32>) -> String {
        match authuser {
            Some(n) if n > 0 && url.starts_with(FLOW_APP_URL) && !url.contains("/u/") => {
                let suffix = url.trim_start_matches(FLOW_APP_URL);
                if suffix.is_empty() {
                    format!("{FLOW_APP_URL}/u/{n}/")
                } else {
                    format!("{FLOW_APP_URL}/u/{n}{suffix}")
                }
            }
            _ => url.to_string(),
        }
    }

    /// Launches real Chrome WITHOUT `--enable-automation` (prevents Google's "This browser or app may not be secure" block)
    /// and connects via CDP over localhost.
    async fn launch_clean_chrome(&self, force_headed: bool, profile_dir: &std::path::Path) -> FlowResult<(Browser, tokio::task::JoinHandle<()>, Child)> {
        std::fs::create_dir_all(profile_dir)?;
        std::fs::create_dir_all(&self.config.cache_dir)?;
        let chrome = Self::find_chrome_exe()?;
        let port: u16 = self.config.port;

        let mut cmd = Command::new(chrome);
        cmd.arg(format!("--remote-debugging-port={port}"))
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        if !force_headed && self.config.headless {
            cmd.arg("--headless=new")
                .arg("--window-size=1280,900")
                .arg("--disable-gpu")
                .arg("--disable-blink-features=AutomationControlled");
        }

        let child = cmd.spawn().map_err(|e| {
            FlowError::AuthRequired(format!("Failed spawning clean Chrome process: {e}"))
        })?;

        let ws_base = format!("http://127.0.0.1:{port}");
        let mut last_err = String::new();
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            match Browser::connect(&ws_base).await {
                Ok((browser, mut handler)) => {
                    let pump = tokio::spawn(async move {
                        while let Some(ev) = handler.next().await {
                            if ev.is_err() {
                                break;
                            }
                        }
                    });
                    return Ok((browser, pump, child));
                }
                Err(e) => last_err = e.to_string(),
            }
        }
        Err(FlowError::AuthRequired(format!(
            "Could not connect to clean Chrome CDP on port {port}: {last_err}"
        )))
    }

    async fn inject_firefox_cookies_jar(&self, page: &chromiumoxide::Page, active_jar: Option<&CookieJar>) {
        if let Some(jar) = active_jar {
            let mut params = Vec::new();
            if !jar.records.is_empty() {
                for r in &jar.records {
                    let host = r.domain.trim_start_matches('.');
                    if host.is_empty() || r.name.is_empty() {
                        continue;
                    }
                    let path = if r.path.is_empty() { "/".to_string() } else { r.path.clone() };
                    let mut b = CookieParam::builder()
                        .name(r.name.clone())
                        .value(r.value.clone())
                        .http_only(r.http_only);
                    if r.name.starts_with("__Host-") {
                        b = b
                            .url(format!("https://{host}/"))
                            .path("/")
                            .secure(true);
                    } else {
                        let secure = r.secure || r.name.starts_with("__Secure-");
                        b = b
                            .url(format!("https://{host}{path}"))
                            .path(path)
                            .secure(secure);
                        if r.domain.starts_with('.') {
                            b = b.domain(r.domain.clone());
                        }
                    }
                    if let Ok(c) = b.build() {
                        params.push(c);
                    }
                }
            } else {
                for (name, value) in &jar.cookies {
                    let mut b = CookieParam::builder()
                        .name(name.clone())
                        .value(value.clone())
                        .path("/")
                        .secure(true);
                    if name.starts_with("__Host-") {
                        b = b.url("https://accounts.google.com/");
                    } else {
                        b = b.url("https://google.com/").domain(".google.com");
                    }
                    if let Ok(c) = b.build() {
                        params.push(c);
                    }
                }
            }
            let mut injected = 0usize;
            let mut failed = 0usize;
            let mut first_err: Option<String> = None;
            for c in params {
                let res = page.execute(SetCookiesParams::new(vec![c.clone()])).await;
                match res {
                    Ok(_) => injected += 1,
                    Err(e) => {
                        failed += 1;
                        if first_err.is_none() {
                            first_err = Some(format!("{}: {e}", c.name));
                        }
                    }
                }
            }
            tracing::info!(injected, failed, first_err = ?first_err, "Injected Firefox cookies into headless Chrome CDP via Storage.setCookies");
        }
    }

    /// Launches headed Chrome to `https://flow.google.com`, injects Firefox cookies, and waits until signed in.
    pub async fn interactive_login(&self, timeout_secs: u64) -> FlowResult<String> {
        let (jar, profile_dir) = self.resolve_active_jar();
        let (mut browser, pump, mut child) = self.launch_clean_chrome(true, &profile_dir).await?;

        let page = browser.new_page("about:blank").await.map_err(|e| {
            FlowError::AuthRequired(format!("Failed opening tab: {e}"))
        })?;
        self.inject_firefox_cookies_jar(&page, jar.as_ref()).await;
        let _ = page.goto(FLOW_APP_URL).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        let mut authenticated_label = None;

        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(url)) = page.url().await {
                if url.starts_with(FLOW_APP_URL) && !url.contains("accounts.google.com") {
                    let check = page
                        .evaluate(
                            r#"(() => {
                                const av = document.querySelector('a[aria-label*="Google Account"], [data-ogsr-up], img[alt*="Google Account"]');
                                if (av) return av.getAttribute('aria-label') || av.getAttribute('alt') || 'signed-in';
                                const hasInput = document.querySelector('textarea, [contenteditable="true"]');
                                return hasInput ? 'flow-workspace-ready' : '';
                            })()"#,
                        )
                        .await;
                    if let Ok(val) = check {
                        if let Ok(s) = val.into_value::<String>() {
                            if !s.is_empty() {
                                authenticated_label = Some(s);
                                break;
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }

        let _ = browser.close().await;
        pump.abort();
        let _ = child.kill();

        authenticated_label.ok_or_else(|| {
            FlowError::AuthRequired(format!(
                "Login timed out after {timeout_secs}s before Flow session was detected."
            ))
        })
    }

    /// Drives `flow.google.com` in a clean Chrome CDP session (zero `--enable-automation`),
    /// submits the prompt, waits for the generated `<video>` element, and downloads the MP4 locally.
    async fn generate_video_via_browser(
        &self,
        prompt: &str,
        max_credits: u32,
        timeout_secs: u64,
    ) -> FlowResult<OperationHandle> {
        self.human_pace().await;
        let (jar, profile_dir) = self.resolve_active_jar();
        let authuser = jar.as_ref().and_then(|j| j.authuser);
        let acct_email = jar.as_ref().and_then(|j| j.account_email.clone());
        let (mut browser, pump, mut child) = self.launch_clean_chrome(false, &profile_dir).await?;

        let page = browser.new_page("about:blank").await.map_err(|e| FlowError::Upstream {
            message: format!("Failed opening Flow page: {e}"),
            charged: ChargeState::No,
            next_action: NextAction::Retry,
        })?;
        // Inject active account's synced Firefox cookies so multi-account switching works seamlessly
        self.inject_firefox_cookies_jar(&page, jar.as_ref()).await;
        let start_url = Self::apply_account_route(FLOW_APP_URL, acct_email.as_deref(), authuser);
        let _ = page.goto(start_url).await;

        // 1. Wait up to 90s for Flow workspace (allows user to click account/continue if prompted once)
        let auth_deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        let mut ready = false;
        while tokio::time::Instant::now() < auth_deadline {
            if let Ok(Some(url)) = page.url().await {
                if url.starts_with(FLOW_APP_URL) && !url.contains("accounts.google.com") {
                    // Click "New project" if on dashboard
                    let state_js = r#"(() => {
                        const input = document.querySelector('textarea, [contenteditable="true"][role="textbox"], [contenteditable="true"]');
                        if (input && input.offsetParent !== null) return 'INPUT_READY';
                        const btns = Array.from(document.querySelectorAll('button, a'));
                        const newProj = btns.find(b => /new project|create with flow|get started/i.test((b.innerText || '').trim()));
                        if (newProj) { newProj.click(); return 'CLICKED_NEW_PROJECT'; }
                        return 'LOADING';
                    })()"#;
                    if let Ok(val) = page.evaluate(state_js).await {
                        if let Ok(s) = val.into_value::<String>() {
                            if s == "INPUT_READY" {
                                ready = true;
                                break;
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }

        if !ready {
            let cur_url = page.url().await.ok().flatten().unwrap_or_default();
            let _ = browser.close().await;
            pump.abort();
            return Err(FlowError::AuthRequired(format!(
                "Flow prompt workspace not ready (current URL: {cur_url}). Complete sign-in in the Flow Chrome window and retry."
            )));
        }

        // Snapshot existing video URLs so we only grab the newly generated clip
        let prev_videos: Vec<String> = page
            .evaluate(r#"Array.from(document.querySelectorAll('video')).map(v => v.currentSrc || v.src || '').filter(Boolean)"#)
            .await
            .ok()
            .and_then(|v| v.into_value().ok())
            .unwrap_or_default();

        // 2. Fill prompt & send trusted CDP click on `button[aria-label="Start generation"]`
        let fill_js = format!(
            r#"(() => {{
                const promptText = {prompt_json};
                const el = document.querySelector('[contenteditable="true"][role="textbox"], textarea, [contenteditable="true"]');
                if (!el) return 'NO_INPUT';
                el.focus();
                if (el.tagName === 'TEXTAREA' || el.tagName === 'INPUT') {{
                    const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')?.set;
                    if (setter) setter.call(el, promptText); else el.value = promptText;
                    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                }} else {{
                    document.execCommand('selectAll', false, null);
                    document.execCommand('insertText', false, promptText);
                    el.dispatchEvent(new InputEvent('input', {{ bubbles: true, data: promptText }}));
                }}
                return 'FILLED';
            }})()"#,
            prompt_json = serde_json::to_string(prompt).unwrap_or_else(|_| "\"\"".into())
        );

        let fill_state = page
            .evaluate(fill_js)
            .await
            .ok()
            .and_then(|v| v.into_value::<String>().ok())
            .unwrap_or_else(|| "ERR".into());

        if fill_state != "FILLED" {
            let _ = browser.close().await;
            pump.abort();
            let _ = child.kill();
            return Err(FlowError::ProtocolDrift(format!(
                "Could not locate Flow prompt input (state={fill_state})"
            )));
        }

        tokio::time::sleep(Duration::from_millis(400)).await;
        let submit_state = if let Ok(btn) = page.find_element(r#"button[aria-label="Start generation"]"#).await {
            if btn.click().await.is_ok() {
                "TRUSTED_CLICK_START_GENERATION".to_string()
            } else {
                "CLICK_FAILED".to_string()
            }
        } else {
            "NO_START_BTN".to_string()
        };

        // 3. Poll for Flow's live credit approval prompt (auto-approve if quoted <= max_credits)
        // and either a new <video> element or Flow's 2026 media card (`play_circle` -> `download` -> `720p Original size`)
        let _ = tokio::fs::create_dir_all(&self.config.downloads_dir).await;
        let _ = page
            .execute(
                SetDownloadBehaviorParams::builder()
                    .behavior(SetDownloadBehaviorBehavior::Allow)
                    .download_path(self.config.downloads_dir.to_string_lossy().to_string())
                    .events_enabled(true)
                    .build()
                    .unwrap(),
            )
            .await;

        let before_files: std::collections::HashSet<String> = std::fs::read_dir(&self.config.downloads_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().and_then(|d| d.file_name().into_string().ok()))
            .collect();

        let prev_play_count: usize = page
            .evaluate(
                r#"Array.from(document.querySelectorAll('*')).filter(el => el.children.length === 0 && (el.innerText || '').trim() === 'play_circle' && el.getBoundingClientRect().width > 0).length"#,
            )
            .await
            .ok()
            .and_then(|v| v.into_value::<usize>().ok())
            .unwrap_or(0);

        let gen_deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        let mut new_video_url: Option<String> = None;
        let mut downloaded_mp4: Option<PathBuf> = None;
        let mut approved_once = false;
        while tokio::time::Instant::now() < gen_deadline {
            if !approved_once {
                let approve_check = page
                    .evaluate(
                        r#"(() => {
                            const txt = document.body.innerText || '';
                            const m = txt.match(/costing\s+(\d+)\s+credits?/i);
                            const btn = Array.from(document.querySelectorAll('*')).find(
                                el => el.children.length === 0 && (el.textContent || '').trim() === 'Approve' && el.getBoundingClientRect().width > 0
                            );
                            if (!btn) return JSON.stringify({ hasBtn: false });
                            btn.setAttribute('data-flow-mcp-approve', '1');
                            return JSON.stringify({ hasBtn: true, credits: m ? parseInt(m[1], 10) : 0 });
                        })()"#,
                    )
                    .await
                    .ok()
                    .and_then(|v| v.into_value::<String>().ok());

                if let Some(raw_json) = approve_check {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw_json) {
                        if v["hasBtn"].as_bool() == Some(true) {
                            let live_credits = v["credits"].as_u64().unwrap_or(0) as u32;
                            if live_credits > max_credits {
                                let _ = browser.close().await;
                                pump.abort();
                                let _ = child.kill();
                                return Err(FlowError::CreditCapExceeded {
                                    quoted: live_credits,
                                    max_allowed: max_credits,
                                });
                            }
                            if let Ok(abtn) = page.find_element(r#"[data-flow-mcp-approve="1"]"#).await {
                                let _ = abtn.click().await;
                                approved_once = true;
                            }
                        }
                    }
                }
            }

            let cur: Vec<String> = page
                .evaluate(r#"Array.from(document.querySelectorAll('video')).map(v => v.currentSrc || v.src || '').filter(Boolean)"#)
                .await
                .ok()
                .and_then(|v| v.into_value().ok())
                .unwrap_or_default();
            if let Some(found) = cur.into_iter().find(|u| !prev_videos.contains(u)) {
                new_video_url = Some(found);
                break;
            }

            let on_editor = page
                .url()
                .await
                .ok()
                .flatten()
                .map(|u| u.contains("/edit/"))
                .unwrap_or(false);

            let should_download = if on_editor {
                true
            } else {
                let clicked_play = page
                    .evaluate(format!(
                        r#"(() => {{
                            const plays = Array.from(document.querySelectorAll('*')).filter(
                                el => el.children.length === 0 && (el.innerText || '').trim() === 'play_circle' && el.getBoundingClientRect().width > 0
                            );
                            if (plays.length <= {prev_play_count}) return false;
                            const btn = plays[0].closest('[role="button"], button, a') || plays[0];
                            btn.click();
                            return true;
                        }})()"#
                    ))
                    .await
                    .ok()
                    .and_then(|v| v.into_value::<bool>().ok())
                    .unwrap_or(false);
                if clicked_play {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                clicked_play
            };

            if should_download {
                let clicked_dl = page
                    .evaluate(
                        r#"(() => {
                            const d = document.querySelector('button[aria-label="Download"]')
                                || Array.from(document.querySelectorAll('button')).find(
                                    el => el.getBoundingClientRect().width > 0 && /download/i.test((el.innerText || '') + ' ' + (el.getAttribute('aria-label') || ''))
                                );
                            if (!d) return false;
                            d.click();
                            return true;
                        })()"#,
                    )
                    .await
                    .ok()
                    .and_then(|v| v.into_value::<bool>().ok())
                    .unwrap_or(false);
                if clicked_dl {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    let _ = page
                        .evaluate(
                            r#"(() => {
                                const opt = Array.from(document.querySelectorAll('[role="menuitem"], [role="option"], button, li')).find(
                                    el => el.offsetParent !== null && /original|720p/i.test((el.innerText || '').trim())
                                );
                                if (opt) { opt.click(); return true; }
                                return false;
                            })()"#,
                        )
                        .await;
                    for _ in 0..20 {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        if let Ok(entries) = std::fs::read_dir(&self.config.downloads_dir) {
                            for e in entries.flatten() {
                                let name = e.file_name().to_string_lossy().to_string();
                                if !before_files.contains(&name)
                                    && name.ends_with(".mp4")
                                    && !name.ends_with(".crdownload")
                                {
                                    downloaded_mp4 = Some(e.path());
                                    break;
                                }
                            }
                        }
                        if downloaded_mp4.is_some() {
                            break;
                        }
                    }
                    if downloaded_mp4.is_some() {
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }

        let op_id = format!("op_{}", Uuid::new_v4().simple());
        if let Some(mp4_path) = downloaded_mp4 {
            let page_url = page.url().await.ok().flatten();
            let _ = browser.close().await;
            pump.abort();
            let _ = child.kill();
            let sha256_hex = tokio::fs::read(&mp4_path).await.ok().map(|bytes| {
                let mut h = Sha256::new();
                h.update(&bytes);
                hex::encode(h.finalize())
            });
            return Ok(OperationHandle {
                operation_id: op_id.clone(),
                status: "completed".into(),
                progress_pct: 100,
                asset: Some(FlowAsset {
                    asset_id: op_id,
                    project_id: "flow-live".into(),
                    kind: "video".into(),
                    prompt: prompt.to_string(),
                    remote_url: page_url,
                    local_path: Some(mp4_path),
                    sha256: sha256_hex,
                    duration_secs: None,
                }),
            });
        }

        let Some(video_url) = new_video_url else {
            let _ = browser.close().await;
            pump.abort();
            let _ = child.kill();
            return Err(FlowError::Upstream {
                message: format!("Timed out after {timeout_secs}s waiting for Flow video element (submit_state={submit_state})."),
                charged: ChargeState::Maybe,
                next_action: NextAction::Reconcile,
            });
        };

        // 4. Download video bytes inside browser context (inherits auth & blob URLs!)
        let dl_js = format!(
            r#"(async () => {{
                const res = await fetch({url});
                const buf = await res.arrayBuffer();
                const bytes = new Uint8Array(buf);
                let bin = '';
                for (let i = 0; i < bytes.length; i += 8192) {{
                    bin += String.fromCharCode(...bytes.subarray(i, i + 8192));
                }}
                return btoa(bin);
            }})()"#,
            url = serde_json::to_string(&video_url).unwrap_or_else(|_| "\"\"".into())
        );

        let b64_video = page
            .evaluate(dl_js)
            .await
            .ok()
            .and_then(|v| v.into_value::<String>().ok());

        let _ = browser.close().await;
        pump.abort();
        let _ = child.kill();

        let mut local_path = None;
        let mut sha256_hex = None;
        if let Some(b64) = b64_video {
            use base64::Engine;
            if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&b64) {
                let _ = tokio::fs::create_dir_all(&self.config.downloads_dir).await;
                let dest = self.config.downloads_dir.join(format!("{op_id}.mp4"));
                if tokio::fs::write(&dest, &bytes).await.is_ok() {
                    let mut h = Sha256::new();
                    h.update(&bytes);
                    sha256_hex = Some(hex::encode(h.finalize()));
                    local_path = Some(dest);
                }
            }
        }

        Ok(OperationHandle {
            operation_id: op_id.clone(),
            status: "completed".into(),
            progress_pct: 100,
            asset: Some(FlowAsset {
                asset_id: op_id,
                project_id: "flow-live".into(),
                kind: "video".into(),
                prompt: prompt.to_string(),
                remote_url: Some(video_url),
                local_path,
                sha256: sha256_hex,
                duration_secs: None,
            }),
        })
    }
}

#[async_trait]
impl FlowTransport for CdpFlowBridge {
    async fn fetch_model_catalog(&self) -> FlowResult<ModelCatalog> {
        Ok(ModelCatalog::default())
    }

    async fn get_credits(&self, account: &str) -> FlowResult<CreditBalance> {
        Ok(CreditBalance {
            account: account.to_string(),
            remaining_credits: 50,
            daily_free_remaining: Some(50),
            tier: "cdp-bridge".into(),
        })
    }

    async fn list_projects(&self) -> FlowResult<Vec<FlowProject>> {
        Ok(Vec::new())
    }

    async fn create_project(&self, title: &str) -> FlowResult<FlowProject> {
        self.human_pace().await;
        Ok(FlowProject {
            project_id: format!("proj_{}", Uuid::new_v4().simple()),
            title: title.to_string(),
            clip_count: 0,
            updated_at: chrono::Utc::now().to_rfc3339(),
        })
    }

    async fn list_assets(&self, _project_id: &str) -> FlowResult<Vec<FlowAsset>> {
        Ok(Vec::new())
    }

    async fn submit_video(&self, req: &GenerateVideoRequest) -> FlowResult<OperationHandle> {
        self.generate_video_via_browser(&req.prompt, req.max_credits.unwrap_or(30), 240).await
    }

    async fn submit_image(&self, req: &GenerateImageRequest) -> FlowResult<OperationHandle> {
        self.generate_video_via_browser(&req.prompt, 0, 120).await
    }

    async fn submit_extend(&self, req: &ExtendClipRequest) -> FlowResult<OperationHandle> {
        self.generate_video_via_browser(&req.prompt, req.max_credits.unwrap_or(30), 240).await
    }

    async fn submit_v2v_edit(&self, req: &EditClipV2vRequest) -> FlowResult<OperationHandle> {
        self.generate_video_via_browser(&req.edit_prompt, req.max_credits.unwrap_or(30), 240).await
    }

    async fn poll_operation(&self, operation_id: &str) -> FlowResult<OperationHandle> {
        Ok(OperationHandle {
            operation_id: operation_id.to_string(),
            status: "pending".into(),
            progress_pct: 0,
            asset: None,
        })
    }

    async fn upscale_clip(&self, clip_id: &str, _target: &str) -> FlowResult<OperationHandle> {
        Err(FlowError::ProtocolDrift(format!(
            "Upscale for {clip_id} requires Flow UI selector mapping"
        )))
    }

    async fn download_asset(&self, _remote_url: &str, _dest: &PathBuf) -> FlowResult<String> {
        Err(FlowError::ProtocolDrift(
            "Use WizHttpClient for fast-path asset downloads".into(),
        ))
    }
}
