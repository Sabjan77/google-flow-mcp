use crate::transport::{
    CreditBalance, EditClipV2vRequest, ExtendClipRequest, FlowAsset, FlowProject, FlowTransport,
    GenerateImageRequest, GenerateVideoRequest, OperationHandle,
};
use async_trait::async_trait;
use chromiumoxide::browser::Browser;
use chromiumoxide::cdp::browser_protocol::browser::{
    SetDownloadBehaviorBehavior, SetDownloadBehaviorParams,
};
use chromiumoxide::cdp::browser_protocol::dom::{
    GetDocumentParams, QuerySelectorParams, SetFileInputFilesParams,
};
use chromiumoxide::cdp::browser_protocol::network::CookieParam;
use chromiumoxide::cdp::browser_protocol::page::CaptureScreenshotFormat;
use chromiumoxide::cdp::browser_protocol::storage::SetCookiesParams;
use chromiumoxide::page::ScreenshotParams;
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
    if cfg!(windows) {
        PathBuf::from(r"C:\downloads")
    } else {
        PathBuf::from(".google-flow-obscura-mcp/downloads")
    }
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

    /// Launches headed Chrome to `https://flow.google.com` using an isolated per-account profile
    /// (zero `--enable-automation`, zero Firefox cookie overwrite) and waits until signed in.
    /// Writes `<profile_dir>/.direct_auth_ok` so subsequent headless runs use Chrome's native DBSC session.
    pub async fn interactive_login(&self, timeout_secs: u64) -> FlowResult<String> {
        let (jar, profile_dir) = self.resolve_active_jar();
        let acct_email = jar
            .as_ref()
            .and_then(|j| j.account_email.clone())
            .unwrap_or_else(|| "default".into());
        let (mut browser, pump, mut child) = self.launch_clean_chrome(true, &profile_dir).await?;

        let page = browser.new_page("about:blank").await.map_err(|e| {
            FlowError::AuthRequired(format!("Failed opening tab: {e}"))
        })?;
        let _ = page.goto(FLOW_APP_URL).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        let mut authenticated_label = None;

        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(url)) = page.url().await {
                if url.starts_with(FLOW_APP_URL)
                    && !url.contains("accounts.google.com")
                    && !url.contains("/about")
                {
                    let check = page
                        .evaluate(
                            r#"(() => {
                                const av = document.querySelector('a[aria-label*="Google Account"], img[alt*="Google Account"]');
                                const lbl = av ? (av.getAttribute('aria-label') || av.getAttribute('alt') || '') : '';
                                const hasFlowUi = Boolean(
                                    document.querySelector('textarea, [contenteditable="true"], button[aria-label="Add media menu"]')
                                    || Array.from(document.querySelectorAll('button, a')).some(b => /new\s+project/i.test(b.innerText || ''))
                                );
                                if (lbl.includes('@') && hasFlowUi) return lbl.replace(/\s+/g, ' ').trim();
                                return '';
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

        if let Some(ref label) = authenticated_label {
            let marker = profile_dir.join(".direct_auth_ok");
            let _ = tokio::fs::write(
                &marker,
                format!(
                    "account={acct_email}\nlabel={label}\nsigned_in_at={}\n",
                    chrono::Utc::now().to_rfc3339()
                ),
            )
            .await;
            tracing::info!(account = %acct_email, marker = %marker.display(), "Saved direct Google Chrome session marker");
            tokio::time::sleep(Duration::from_secs(2)).await;
        }

        // Graceful shutdown: wait up to 5s for Chrome to flush its Cookies SQLite WAL before killing
        let _ = browser.close().await;
        pump.abort();
        for _ in 0..10 {
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let _ = child.kill();

        authenticated_label.ok_or_else(|| {
            FlowError::AuthRequired(format!(
                "Login timed out after {timeout_secs}s before Flow session was detected."
            ))
        })
    }

    /// Uploads one or more local image/video files into a Flow project's Media Library
    /// (or attaches them directly into the prompt box when `attach_to_prompt = true`)
    /// using headless Chrome CDP `DOM.setFileInputFiles` (0 credits).
    pub async fn upload_media_via_browser(
        &self,
        project_id: &str,
        file_paths: &[PathBuf],
        attach_to_prompt: bool,
    ) -> FlowResult<serde_json::Value> {
        let valid_files: Vec<String> = file_paths
            .iter()
            .filter(|p| p.is_file())
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        if valid_files.is_empty() {
            return Err(FlowError::ProtocolDrift(
                "No existing local files found in file_paths to upload.".into(),
            ));
        }

        self.human_pace().await;
        let (jar, profile_dir) = self.resolve_active_jar();
        let authuser = jar.as_ref().and_then(|j| j.authuser);
        let acct_email = jar.as_ref().and_then(|j| j.account_email.clone());
        let (mut browser, pump, mut child) = self.launch_clean_chrome(false, &profile_dir).await?;

        let page = browser.new_page("about:blank").await.map_err(|e| FlowError::Upstream {
            message: format!("Failed opening Flow page for upload: {e}"),
            charged: ChargeState::No,
            next_action: NextAction::Retry,
        })?;
        self.inject_firefox_cookies_jar(&page, jar.as_ref()).await;

        let existing_pid = Self::is_existing_project_uuid(Some(project_id));
        let base_target = if let Some(pid) = existing_pid {
            format!("{FLOW_APP_URL}/project/{pid}")
        } else {
            FLOW_APP_URL.to_string()
        };
        let start_url = Self::apply_account_route(&base_target, acct_email.as_deref(), authuser);
        let _ = page.goto(&start_url).await;

        // Wait up to 45s for Flow project workspace to mount
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        let mut ready = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(url)) = page.url().await {
                if url.starts_with(FLOW_APP_URL) && !url.contains("accounts.google.com") {
                    let state: String = page
                        .evaluate(
                            r#"(() => {
                                const d = document.querySelector('button[aria-label="Dismiss banner"]');
                                if (d && d.offsetParent !== null) d.click();
                                if (
                                    document.querySelector('button[aria-label="Add media menu"]')
                                    || document.querySelector('button[aria-label="Add ingredients to the prompt box"]')
                                ) return 'READY';
                                if (location.pathname.startsWith('/about')) {
                                    const cta = Array.from(document.querySelectorAll('a, button')).find(
                                        b => /create with google flow|try in google flow|get started/i.test((b.innerText || '').trim())
                                    );
                                    if (cta) { cta.click(); return 'CLICKED_ABOUT_CTA'; }
                                }
                                return 'LOADING';
                            })()"#,
                        )
                        .await
                        .ok()
                        .and_then(|v| v.into_value().ok())
                        .unwrap_or_default();
                    if state == "READY" {
                        ready = true;
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }

        if !ready {
            let cur_url = page.url().await.ok().flatten().unwrap_or_default();
            let _ = browser.close().await;
            pump.abort();
            let _ = child.kill();
            return Err(FlowError::AuthRequired(format!(
                "Flow project workspace did not load for upload (current URL: {cur_url})."
            )));
        }

        let media_before: usize = page
            .evaluate(r#"document.querySelectorAll('img[src*="/asb/"], video').length"#)
            .await
            .ok()
            .and_then(|v| v.into_value().ok())
            .unwrap_or(0);

        let (attached, input_accept, clicked_step) =
            Self::attach_files_to_page(&page, &valid_files, attach_to_prompt).await;

        // Allow Flow to process & render uploaded thumbnails
        tokio::time::sleep(Duration::from_secs(5)).await;

        let media_after: usize = page
            .evaluate(r#"document.querySelectorAll('img[src*="/asb/"], video').length"#)
            .await
            .ok()
            .and_then(|v| v.into_value().ok())
            .unwrap_or(0);

        let _ = tokio::fs::create_dir_all(&self.config.cache_dir).await;
        let shot_path = self
            .config
            .cache_dir
            .join(format!("upload_verify_{}.png", Uuid::new_v4().simple()));
        let _ = page
            .save_screenshot(
                ScreenshotParams::builder()
                    .format(CaptureScreenshotFormat::Png)
                    .full_page(false)
                    .build(),
                &shot_path,
            )
            .await;

        let final_url = page.url().await.ok().flatten().unwrap_or(start_url);
        let _ = browser.close().await;
        pump.abort();
        let _ = child.kill();

        Ok(serde_json::json!({
            "project_id": existing_pid.unwrap_or(project_id),
            "url": final_url,
            "attach_to_prompt": attach_to_prompt,
            "uploaded_files": valid_files,
            "input_attached": attached,
            "input_accept": input_accept,
            "clicked_step": clicked_step,
            "media_before": media_before,
            "media_after": media_after,
            "screenshot_path": shot_path,
        }))
    }

    /// Detects and accepts Flow's "Rights to use this image" / "Prohibited Use Policy" modal
    /// via a trusted CDP click on the "I agree" button, waiting up to 5s for the dialog to close.
    async fn dismiss_policy_modal(page: &chromiumoxide::Page) -> bool {
        let found: bool = page
            .evaluate(
                r#"(() => {
                    const txt = document.body ? (document.body.innerText || '') : '';
                    if (!/prohibited use policy|rights to use this image/i.test(txt)) return false;
                    const btns = Array.from(document.querySelectorAll('button, [role="button"]')).filter(el => {
                        const r = el.getBoundingClientRect();
                        if (r.width <= 0 || r.height <= 0) return false;
                        return /^i\s+agree$/i.test((el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim());
                    });
                    const btn = btns.length ? btns[btns.length - 1] : null;
                    if (!btn) return false;
                    btn.setAttribute('data-flow-mcp-agree', '1');
                    return true;
                })()"#,
            )
            .await
            .ok()
            .and_then(|v| v.into_value().ok())
            .unwrap_or(false);

        if !found {
            return false;
        }

        if let Ok(btn) = page.find_element(r#"[data-flow-mcp-agree="1"]"#).await {
            let _ = btn.click().await;
            tracing::info!("Clicked 'I agree' on Flow Prohibited Use Policy / Rights modal");
            // Wait up to 5s for the modal to close
            for _ in 0..10 {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let still_open: bool = page
                    .evaluate(
                        r#"(() => {
                            const txt = document.body ? (document.body.innerText || '') : '';
                            return /prohibited use policy|rights to use this image/i.test(txt);
                        })()"#,
                    )
                    .await
                    .ok()
                    .and_then(|v| v.into_value().ok())
                    .unwrap_or(false);
                if !still_open {
                    break;
                }
            }
            return true;
        }
        false
    }

    async fn attach_files_to_page(
        page: &chromiumoxide::Page,
        valid_files: &[String],
        prefer_prompt_box: bool,
    ) -> (bool, String, String) {
        // Hook HTMLInputElement.prototype.click so detached dynamically created <input type="file"> nodes are appended to DOM
        let _ = page
            .evaluate(
                r#"(() => {
                    window.__flowMcpInput = null;
                    if (!window.__flowMcpHooked) {
                        window.__flowMcpHooked = true;
                        const origClick = HTMLInputElement.prototype.click;
                        HTMLInputElement.prototype.click = function() {
                            if (this.type === 'file') {
                                window.__flowMcpInput = this;
                                this.setAttribute('data-flow-mcp-file', '1');
                                if (!this.isConnected) {
                                    this.style.display = 'none';
                                    document.body.appendChild(this);
                                }
                                return;
                            }
                            return origClick.apply(this, arguments);
                        };
                    }
                })()"#,
            )
            .await;

        let mut clicked_step: String;

        // Check if an <input type="file"> is already in DOM; if not, click the appropriate menu button
        let check_input_js = r#"(() => {
            const inp = document.querySelector('input[type="file"]');
            return inp ? (inp.getAttribute('accept') || '*') : '';
        })()"#;

        let mut accept_str: String = page
            .evaluate(check_input_js)
            .await
            .ok()
            .and_then(|v| v.into_value().ok())
            .unwrap_or_default();

        if accept_str.is_empty() {
            let primary_sel = if prefer_prompt_box {
                r#"button[aria-label="Add ingredients to the prompt box"]"#
            } else {
                r#"button[aria-label="Add media menu"]"#
            };
            let fallback_sel = if prefer_prompt_box {
                r#"button[aria-label="Add media menu"]"#
            } else {
                r#"button[aria-label="Add ingredients to the prompt box"]"#
            };
            let open_js = format!(
                r#"(() => {{
                    const p = document.querySelector({primary});
                    if (p && p.offsetParent !== null) {{ p.click(); return 'CLICKED_PRIMARY'; }}
                    const f = document.querySelector({fallback});
                    if (f && f.offsetParent !== null) {{ f.click(); return 'CLICKED_FALLBACK'; }}
                    return 'NO_MENU_BTN';
                }})()"#,
                primary = serde_json::to_string(primary_sel).unwrap(),
                fallback = serde_json::to_string(fallback_sel).unwrap(),
            );
            clicked_step = page
                .evaluate(open_js)
                .await
                .ok()
                .and_then(|v| v.into_value().ok())
                .unwrap_or_default();
            tokio::time::sleep(Duration::from_millis(900)).await;

            accept_str = page
                .evaluate(check_input_js)
                .await
                .ok()
                .and_then(|v| v.into_value().ok())
                .unwrap_or_default();

            if accept_str.is_empty() {
                let sub_click: String = page
                    .evaluate(
                        r#"(() => {
                            const opts = Array.from(document.querySelectorAll('[role="menuitem"], [role="option"], button, li, label'));
                            const isUploadsTab = (t) => /^(drive_folder_upload\s*)?uploads$/i.test(t);
                            const norm = (el) => ((el.innerText || '') + ' ' + (el.getAttribute('aria-label') || '')).replace(/\s+/g, ' ').trim();
                            let opt = opts.find(el => {
                                const r = el.getBoundingClientRect();
                                if (r.width <= 0 || r.height <= 0) return false;
                                const t = norm(el);
                                if (isUploadsTab(t)) return false;
                                return /upload\s+(image|video|media|file|from)|from\s+device|from\s+computer|^upload$/i.test(t);
                            });
                            if (!opt) {
                                opt = opts.find(el => {
                                    const r = el.getBoundingClientRect();
                                    if (r.width <= 0 || r.height <= 0) return false;
                                    const t = norm(el);
                                    if (isUploadsTab(t)) return false;
                                    return /\bupload\b|from device|computer|import/i.test(t);
                                });
                            }
                            if (opt) { opt.click(); return 'CLICKED_SUBMENU:' + norm(opt).slice(0, 48); }
                            return 'NO_SUBMENU';
                        })()"#,
                    )
                    .await
                    .ok()
                    .and_then(|v| v.into_value().ok())
                    .unwrap_or_default();
                clicked_step.push_str(" -> ");
                clicked_step.push_str(&sub_click);
                tokio::time::sleep(Duration::from_millis(900)).await;

                accept_str = page
                    .evaluate(check_input_js)
                    .await
                    .ok()
                    .and_then(|v| v.into_value().ok())
                    .unwrap_or_default();
            }

            // If still no file input, try the alternate menu button (e.g. Add media menu -> Upload image)
            if accept_str.is_empty() {
                let fb_js = format!(
                    r#"(() => {{
                        const f = document.querySelector({fallback});
                        if (f && f.offsetParent !== null) {{ f.click(); return 'CLICKED_ALT_MENU'; }}
                        return 'NO_ALT_MENU';
                    }})()"#,
                    fallback = serde_json::to_string(fallback_sel).unwrap(),
                );
                let alt_step: String = page
                    .evaluate(fb_js)
                    .await
                    .ok()
                    .and_then(|v| v.into_value().ok())
                    .unwrap_or_default();
                clicked_step.push_str(" -> ");
                clicked_step.push_str(&alt_step);
                tokio::time::sleep(Duration::from_millis(900)).await;

                accept_str = page
                    .evaluate(check_input_js)
                    .await
                    .ok()
                    .and_then(|v| v.into_value().ok())
                    .unwrap_or_default();

                if accept_str.is_empty() && alt_step == "CLICKED_ALT_MENU" {
                    let alt_sub: String = page
                        .evaluate(
                            r#"(() => {
                                const opts = Array.from(document.querySelectorAll('[role="menuitem"], [role="option"], button, li, label'));
                                const norm = (el) => ((el.innerText || '') + ' ' + (el.getAttribute('aria-label') || '')).replace(/\s+/g, ' ').trim();
                                const opt = opts.find(el => {
                                    const r = el.getBoundingClientRect();
                                    if (r.width <= 0 || r.height <= 0) return false;
                                    const t = norm(el);
                                    if (/^(drive_folder_upload\s*)?uploads$/i.test(t)) return false;
                                    return /\bupload\b|from device|computer|import/i.test(t);
                                });
                                if (opt) { opt.click(); return 'CLICKED_ALT_SUB:' + norm(opt).slice(0, 48); }
                                return 'NO_ALT_SUB';
                            })()"#,
                        )
                        .await
                        .ok()
                        .and_then(|v| v.into_value().ok())
                        .unwrap_or_default();
                    clicked_step.push_str(" -> ");
                    clicked_step.push_str(&alt_sub);
                    tokio::time::sleep(Duration::from_millis(900)).await;
                    accept_str = page
                        .evaluate(check_input_js)
                        .await
                        .ok()
                        .and_then(|v| v.into_value().ok())
                        .unwrap_or_default();
                }
            }
        } else {
            clicked_step = "INPUT_ALREADY_PRESENT".into();
        }

        let mut attached = false;
        if let Ok(doc) = page.execute(GetDocumentParams::builder().depth(-1).build()).await {
            if let Ok(q) = page
                .execute(
                    QuerySelectorParams::builder()
                        .node_id(doc.root.node_id)
                        .selector(r#"input[data-flow-mcp-file="1"], input[type="file"]"#)
                        .build()
                        .unwrap(),
                )
                .await
            {
                if q.node_id.inner() != &0 {
                    if page
                        .execute(
                            SetFileInputFilesParams::builder()
                                .files(valid_files.to_vec())
                                .node_id(q.node_id)
                                .build()
                                .unwrap(),
                        )
                        .await
                        .is_ok()
                    {
                        attached = true;
                        let _ = page
                            .evaluate(
                                r#"(() => {
                                    const inp = window.__flowMcpInput || document.querySelector('input[data-flow-mcp-file="1"], input[type="file"]');
                                    if (inp) {
                                        inp.dispatchEvent(new Event('input', { bubbles: true }));
                                        inp.dispatchEvent(new Event('change', { bubbles: true }));
                                    }
                                })()"#,
                            )
                            .await;
                    }
                }
            }
        }
        tracing::info!(
            attached,
            count = valid_files.len(),
            %accept_str,
            %clicked_step,
            "CDP file upload attempt finished"
        );
        (attached, accept_str, clicked_step)
    }

    fn is_existing_project_uuid(project_id: Option<&str>) -> Option<&str> {
        let pid = project_id?.trim();
        if pid.len() == 36 && pid.chars().filter(|&c| c == '-').count() == 4 {
            Some(pid)
        } else {
            None
        }
    }

    fn compose_flow_prompt(
        prompt: &str,
        model: Option<&str>,
        aspect_ratio: Option<&str>,
        duration_secs: Option<u32>,
    ) -> String {
        let mut hints = Vec::new();
        let lower = prompt.to_lowercase();
        if let Some(m) = model {
            let m_clean = match m {
                "omni-1.2-flash" => "Omni 1.2 Flash",
                "veo-3.1-lite" => "Veo 3.1 Lite",
                other => other,
            };
            if !lower.contains(&m_clean.to_lowercase()) {
                hints.push(format!("model: {m_clean}"));
            }
        }
        if let Some(ar) = aspect_ratio {
            let ar_label = match ar {
                "portrait9x16" | "9:16" => "9:16 vertical portrait",
                "landscape16x9" | "16:9" => "16:9 widescreen landscape",
                "square1x1" | "1:1" => "1:1 square",
                other => other,
            };
            if !lower.contains("9:16") && !lower.contains("16:9") && !lower.contains("1:1") {
                hints.push(format!("aspect ratio: {ar_label}"));
            }
        }
        if let Some(d) = duration_secs {
            if !lower.contains(&format!("{d}s")) && !lower.contains(&format!("{d} second")) {
                hints.push(format!("duration: {d} seconds"));
            }
        }
        if hints.is_empty() {
            prompt.to_string()
        } else {
            format!("Generate 1 video ({}) directly without asking follow-up questions. {}", hints.join(", "), prompt)
        }
    }

    /// Drives `flow.google.com` in a clean Chrome CDP session (zero `--enable-automation`),
    /// navigates to an existing project (or creates one), uploads any ingredient images,
    /// submits the prompt, auto-approves within `max_credits`, and downloads the MP4 locally.
    #[allow(clippy::too_many_arguments)]
    async fn generate_video_via_browser(
        &self,
        project_id: Option<&str>,
        prompt: &str,
        model: Option<&str>,
        aspect_ratio: Option<&str>,
        duration_secs: Option<u32>,
        ingredient_paths: &[PathBuf],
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
        let has_direct_auth = profile_dir.join(".direct_auth_ok").exists();
        if !has_direct_auth {
            // Only inject Firefox cookies when this Chrome profile hasn't completed direct Google sign-in
            self.inject_firefox_cookies_jar(&page, jar.as_ref()).await;
        } else {
            tracing::info!(profile = %profile_dir.display(), "Using native direct Google Chrome session (skipping Firefox cookie overwrite)");
        }
        let existing_pid = Self::is_existing_project_uuid(project_id);
        let base_target = if let Some(pid) = existing_pid {
            format!("{FLOW_APP_URL}/project/{pid}")
        } else {
            FLOW_APP_URL.to_string()
        };
        let effective_authuser = if has_direct_auth { Some(0) } else { authuser };
        let start_url = Self::apply_account_route(&base_target, acct_email.as_deref(), effective_authuser);
        tracing::info!(%start_url, existing_pid = ?existing_pid, ingredients = ingredient_paths.len(), "Navigating headless Chrome to Flow");
        let _ = page.goto(start_url).await;

        // 1. Wait up to 45s for Flow workspace (dismissing promo banners; completing /about passive SSO;
        // fast-failing within ~8s on accounts.google.com/signin instead of waiting 90s)
        let allow_new_project = existing_pid.is_none();
        let auth_deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        let mut ready = false;
        let mut clicked_about_once = false;
        let mut injected_fallback = !has_direct_auth;
        let mut signin_ticks: u32 = 0;
        while tokio::time::Instant::now() < auth_deadline {
            if let Ok(Some(url)) = page.url().await {
                if url.contains("accounts.google.com") {
                    signin_ticks += 1;
                    if signin_ticks == 2 && !injected_fallback {
                        // Direct Chrome session wasn't signed in; remove stale marker, inject Firefox cookies, and retry
                        tracing::warn!("Direct Chrome session redirected to accounts.google.com; falling back to Firefox cookies");
                        let _ = tokio::fs::remove_file(profile_dir.join(".direct_auth_ok")).await;
                        self.inject_firefox_cookies_jar(&page, jar.as_ref()).await;
                        injected_fallback = true;
                        signin_ticks = 0;
                        let retry_url = Self::apply_account_route(&base_target, acct_email.as_deref(), authuser);
                        let _ = page.goto(retry_url).await;
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        continue;
                    }
                    if signin_ticks >= 4 {
                        tracing::warn!(%url, "Headless Chrome stuck on accounts.google.com; failing fast");
                        break;
                    }
                } else if url.starts_with(FLOW_APP_URL) {
                    signin_ticks = 0;
                    // If passive SSO bounced us to dashboard while an existing project_id was requested, jump straight to it
                    if let Some(pid) = existing_pid {
                        if !url.contains("/about") && !url.contains(pid) {
                            let target = Self::apply_account_route(
                                &format!("{FLOW_APP_URL}/project/{pid}"),
                                acct_email.as_deref(),
                                if injected_fallback { authuser } else { Some(0) },
                            );
                            let _ = page.goto(target).await;
                            tokio::time::sleep(Duration::from_secs(3)).await;
                            continue;
                        }
                    }

                    let state_js = format!(
                        r#"(() => {{
                            const dismiss = document.querySelector('button[aria-label="Dismiss banner"]');
                            if (dismiss && dismiss.offsetParent !== null) {{ dismiss.click(); }}
                            if (location.pathname.startsWith('/about')) {{
                                if (!{clicked_about}) {{
                                    const signIn = document.querySelector('a[aria-label="Sign in"][href*="passive="]');
                                    if (signIn && signIn.href) {{ location.href = signIn.href; return 'NAV_PASSIVE_SIGNIN'; }}
                                    const cta = Array.from(document.querySelectorAll('button, a')).find(
                                        b => /create with google flow|create with flow|try in google flow|get started/i.test((b.innerText || '').trim())
                                    );
                                    if (cta) {{ cta.click(); return 'CLICKED_ABOUT_CTA'; }}
                                }}
                                return 'ON_ABOUT';
                            }}
                            const input = document.querySelector('[contenteditable="true"][role="textbox"], textarea, [contenteditable="true"]');
                            if (input && input.offsetParent !== null) return 'INPUT_READY';
                            if ({allow_new}) {{
                                const btns = Array.from(document.querySelectorAll('button, a'));
                                const newProj = btns.find(b => /new project/i.test((b.innerText || '').trim()));
                                if (newProj) {{ newProj.click(); return 'CLICKED_NEW_PROJECT'; }}
                            }}
                            return 'LOADING';
                        }})()"#,
                        allow_new = if allow_new_project { "true" } else { "false" },
                        clicked_about = if clicked_about_once { "true" } else { "false" }
                    );
                    if let Ok(val) = page.evaluate(state_js).await {
                        if let Ok(s) = val.into_value::<String>() {
                            if s == "NAV_PASSIVE_SIGNIN" || s == "CLICKED_ABOUT_CTA" {
                                clicked_about_once = true;
                                tokio::time::sleep(Duration::from_secs(3)).await;
                                continue;
                            }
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
            let _ = child.kill();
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

        // 1b. Upload ingredient reference files if provided
        let valid_ingredients: Vec<String> = ingredient_paths
            .iter()
            .filter(|p| p.is_file())
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        if !valid_ingredients.is_empty() {
            let (_attached, _accept, _step) =
                Self::attach_files_to_page(&page, &valid_ingredients, true).await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            if Self::dismiss_policy_modal(&page).await {
                // Give Flow extra time to finish uploading & attaching the ingredient thumbnail after agreement
                tokio::time::sleep(Duration::from_secs(4)).await;
            } else {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }

        // Dismiss any late-arriving policy modal before filling & submitting prompt
        let _ = Self::dismiss_policy_modal(&page).await;

        // 2. Fill prompt & send trusted CDP click on `button[aria-label="Start generation"]`
        let effective_prompt = Self::compose_flow_prompt(prompt, model, aspect_ratio, duration_secs);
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
                return (el.innerText || el.value || '').trim().length > 0 ? 'FILLED' : 'EMPTY';
            }})()"#,
            prompt_json = serde_json::to_string(&effective_prompt).unwrap_or_else(|_| "\"\"".into())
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
                "Could not locate or fill Flow prompt input (state={fill_state})"
            )));
        }

        // Wait up to 12s for any ingredient upload to finish and Start generation button to become enabled
        for _ in 0..12 {
            let enabled: bool = page
                .evaluate(
                    r#"(() => {
                        const b = document.querySelector('button[aria-label="Start generation"]');
                        if (!b) return false;
                        b.scrollIntoView({ block: 'center', inline: 'nearest' });
                        return !b.disabled && b.getAttribute('aria-disabled') !== 'true';
                    })()"#,
                )
                .await
                .ok()
                .and_then(|v| v.into_value().ok())
                .unwrap_or(false);
            if enabled {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }

        // Submit with post-click verification (trusted click -> CDP Enter -> JS click retry if prompt stays in textbox)
        let mut submit_state = String::from("NO_START_BTN");
        let mut submitted = false;
        for attempt in 1..=4 {
            let _ = Self::dismiss_policy_modal(&page).await;
            let _ = page
                .evaluate(
                    r#"(() => {
                        const b = document.querySelector('button[aria-label="Start generation"]');
                        if (b) b.scrollIntoView({ block: 'center', inline: 'nearest' });
                    })()"#,
                )
                .await;
            tokio::time::sleep(Duration::from_millis(300)).await;

            match attempt {
                1 | 3 => {
                    if let Ok(btn) = page.find_element(r#"button[aria-label="Start generation"]"#).await {
                        if btn.click().await.is_ok() {
                            submit_state = format!("TRUSTED_CLICK_START_GENERATION_TRY_{attempt}");
                        } else {
                            submit_state = format!("CLICK_FAILED_TRY_{attempt}");
                        }
                    }
                }
                2 => {
                    // Real CDP Enter key inside the focused prompt textbox
                    if let Ok(box_el) = page
                        .find_element(r#"[contenteditable="true"][role="textbox"], textarea, [contenteditable="true"]"#)
                        .await
                    {
                        let _ = box_el.click().await;
                        let _ = box_el.press_key("Enter").await;
                        submit_state = "CDP_ENTER_KEY_TRY_2".to_string();
                    }
                }
                _ => {
                    // Direct DOM .click() on the Start generation button
                    let clicked: bool = page
                        .evaluate(
                            r#"(() => {
                                const b = document.querySelector('button[aria-label="Start generation"]');
                                if (!b) return false;
                                b.scrollIntoView({ block: 'center' });
                                b.click();
                                return true;
                            })()"#,
                        )
                        .await
                        .ok()
                        .and_then(|v| v.into_value().ok())
                        .unwrap_or(false);
                    submit_state = if clicked {
                        "JS_CLICK_START_GENERATION_TRY_4".to_string()
                    } else {
                        "NO_START_BTN".to_string()
                    };
                }
            }

            tokio::time::sleep(Duration::from_millis(2500)).await;
            let box_len: usize = page
                .evaluate(
                    r#"(() => {
                        const el = document.querySelector('[contenteditable="true"][role="textbox"], textarea, [contenteditable="true"]');
                        if (!el) return 0;
                        return (el.innerText || el.value || '').trim().length;
                    })()"#,
                )
                .await
                .ok()
                .and_then(|v| v.into_value().ok())
                .unwrap_or(0);
            if box_len < 15 {
                submitted = true;
                break;
            }
            tracing::warn!(attempt, box_len, %submit_state, "Prompt still in textbox after submit attempt; retrying");
        }
        tracing::info!(%submit_state, submitted, "Flow prompt submit verification complete");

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

        let prev_cancel_count: usize = page
            .evaluate(
                r#"((document.body && document.body.innerText) || '').match(/video generation was cancelled|confirmation prompt timed out/gi)?.length || 0"#,
            )
            .await
            .ok()
            .and_then(|v| v.into_value::<usize>().ok())
            .unwrap_or(0);

        let gen_deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        let mut new_video_url: Option<String> = None;
        let mut downloaded_mp4: Option<PathBuf> = None;
        let mut approved_once = false;
        let mut logged_missing_approve = false;
        while tokio::time::Instant::now() < gen_deadline {
            // If a Prohibited Use Policy / Rights modal popped up after submit, accept it and re-click Start generation
            if Self::dismiss_policy_modal(&page).await {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if let Ok(btn) = page.find_element(r#"button[aria-label="Start generation"]"#).await {
                    let _ = btn.click().await;
                    tracing::info!("Re-clicked Start generation after dismissing Prohibited Use Policy modal");
                }
            }

            if !approved_once {
                let approve_check = page
                    .evaluate(
                        r#"(() => {
                            const txt = document.body ? (document.body.innerText || '') : '';
                            const matches = Array.from(txt.matchAll(/costing\s+(\d+)\s+credits?/gi));
                            const lastM = matches.length ? matches[matches.length - 1] : null;
                            const allEls = [];
                            const walk = (root) => {
                                if (!root) return;
                                for (const el of root.querySelectorAll('button, [role="button"], a, [tabindex]')) {
                                    allEls.push(el);
                                }
                                for (const el of root.querySelectorAll('*')) {
                                    if (el.shadowRoot) walk(el.shadowRoot);
                                }
                            };
                            walk(document);
                            const isEnabled = (el) => {
                                if (el.disabled) return false;
                                if ((el.getAttribute('aria-disabled') || '').toLowerCase() === 'true') return false;
                                return true;
                            };
                            const btns = allEls.filter(el => {
                                const r = el.getBoundingClientRect();
                                if (r.width <= 0 || r.height <= 0) return false;
                                if (!isEnabled(el)) return false;
                                const raw = (el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim();
                                const aria = (el.getAttribute('aria-label') || '').replace(/\s+/g, ' ').trim();
                                if (/always|reject|cancel/i.test(raw) || /always|reject|cancel/i.test(aria)) return false;
                                return /^(check(_circle)?\s*)?approve$/i.test(raw) || /^approve$/i.test(aria);
                            });
                            const btn = btns.length ? btns[btns.length - 1] : null;
                            if (!btn) {
                                const hasPrompt = /would you like me to kick off/i.test(txt.slice(-1500));
                                return JSON.stringify({ hasBtn: false, hasPrompt, enabledCount: 0 });
                            }
                            for (const prev of document.querySelectorAll('[data-flow-mcp-approve="1"]')) {
                                prev.removeAttribute('data-flow-mcp-approve');
                            }
                            btn.scrollIntoView({ block: 'center', inline: 'center' });
                            btn.setAttribute('data-flow-mcp-approve', '1');
                            const label = (btn.innerText || btn.textContent || btn.getAttribute('aria-label') || '').replace(/\s+/g, ' ').trim();
                            return JSON.stringify({
                                hasBtn: true,
                                credits: lastM ? parseInt(lastM[1], 10) : 0,
                                tag: btn.tagName,
                                label,
                                enabledCount: btns.length
                            });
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
                            let mut click_method = "none";
                            if let Ok(abtn) = page.find_element(r#"[data-flow-mcp-approve="1"]"#).await {
                                if abtn.click().await.is_ok() {
                                    click_method = "cdp_click";
                                }
                            }
                            // Also verify & fall back to direct JS click if button is still active or inside shadow DOM
                            tokio::time::sleep(Duration::from_millis(800)).await;
                            let js_fallback: bool = page
                                .evaluate(
                                    r#"(() => {
                                        const el = document.querySelector('[data-flow-mcp-approve="1"]');
                                        if (!el) return false;
                                        if (el.disabled || (el.getAttribute('aria-disabled') || '').toLowerCase() === 'true') return false;
                                        el.click();
                                        return true;
                                    })()"#,
                                )
                                .await
                                .ok()
                                .and_then(|v| v.into_value::<bool>().ok())
                                .unwrap_or(false);
                            if js_fallback && click_method == "none" {
                                click_method = "js_click";
                            }
                            approved_once = true;
                            tracing::info!(
                                live_credits,
                                click_method,
                                js_fallback,
                                label = v["label"].as_str().unwrap_or(""),
                                "Auto-approved Flow credit confirmation prompt"
                            );
                        } else if v["hasPrompt"].as_bool() == Some(true) && !logged_missing_approve {
                            logged_missing_approve = true;
                            tracing::warn!("Flow credit confirmation text visible but no enabled Approve button matched yet");
                        }
                    }
                }
            }

            // Fail fast if Flow explicitly cancelled this generation (e.g. confirmation prompt timed out)
            let cur_cancel_count: usize = page
                .evaluate(
                    r#"((document.body && document.body.innerText) || '').match(/video generation was cancelled|confirmation prompt timed out/gi)?.length || 0"#,
                )
                .await
                .ok()
                .and_then(|v| v.into_value::<usize>().ok())
                .unwrap_or(prev_cancel_count);
            if cur_cancel_count > prev_cancel_count {
                let op_id = format!("op_{}", Uuid::new_v4().simple());
                let _ = tokio::fs::create_dir_all(&self.config.cache_dir).await;
                let shot_path = self.config.cache_dir.join(format!("cancelled_{op_id}.png"));
                let dom_path = self.config.cache_dir.join(format!("cancelled_{op_id}.txt"));
                let cur_url = page.url().await.ok().flatten().unwrap_or_default();
                let _ = page
                    .save_screenshot(
                        ScreenshotParams::builder()
                            .format(CaptureScreenshotFormat::Png)
                            .full_page(false)
                            .build(),
                        &shot_path,
                    )
                    .await;
                let dom_text: String = page
                    .evaluate(r#"document.body ? (document.body.innerText || '') : ''"#)
                    .await
                    .ok()
                    .and_then(|v| v.into_value::<String>().ok())
                    .unwrap_or_default();
                let _ = tokio::fs::write(&dom_path, format!("URL: {cur_url}\nAPPROVED: {approved_once}\n\n{dom_text}")).await;
                let _ = browser.close().await;
                pump.abort();
                let _ = child.kill();
                return Err(FlowError::Upstream {
                    message: format!(
                        "Flow cancelled the video generation (approved={approved_once}, url={cur_url}, screenshot={}, dom_dump={}).",
                        shot_path.display(),
                        dom_path.display()
                    ),
                    charged: ChargeState::No,
                    next_action: NextAction::Retry,
                });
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
            // Capture automatic failure screenshot + DOM snapshot for instant post-mortem debugging
            let _ = tokio::fs::create_dir_all(&self.config.cache_dir).await;
            let shot_path = self.config.cache_dir.join(format!("timeout_{op_id}.png"));
            let dom_path = self.config.cache_dir.join(format!("timeout_{op_id}.txt"));
            let cur_url = page.url().await.ok().flatten().unwrap_or_default();
            let _ = page
                .save_screenshot(
                    ScreenshotParams::builder()
                        .format(CaptureScreenshotFormat::Png)
                        .full_page(false)
                        .build(),
                    &shot_path,
                )
                .await;
            let dom_text: String = page
                .evaluate(r#"document.body ? (document.body.innerText || '') : ''"#)
                .await
                .ok()
                .and_then(|v| v.into_value::<String>().ok())
                .unwrap_or_default();
            let dom_dump = format!("URL: {cur_url}\nSUBMIT_STATE: {submit_state}\nAPPROVED: {approved_once}\n\n{dom_text}");
            let _ = tokio::fs::write(&dom_path, &dom_dump).await;
            let tail: String = dom_text
                .chars()
                .rev()
                .take(260)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let _ = browser.close().await;
            pump.abort();
            let _ = child.kill();
            return Err(FlowError::Upstream {
                message: format!(
                    "Timed out after {timeout_secs}s waiting for Flow video element (submit_state={submit_state}, approved={approved_once}, url={cur_url}, screenshot={}, dom_dump={}). Page tail: {}",
                    shot_path.display(),
                    dom_path.display(),
                    tail.replace('\n', " ")
                ),
                charged: if approved_once { ChargeState::Maybe } else { ChargeState::No },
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
        let ar = format!("{:?}", req.aspect_ratio).to_lowercase();
        self.generate_video_via_browser(
            Some(req.project_id.as_str()),
            &req.prompt,
            Some(req.model.as_str()),
            Some(ar.as_str()),
            Some(req.duration_secs),
            &req.ingredient_paths,
            req.max_credits.unwrap_or(30),
            480,
        )
        .await
    }

    async fn submit_image(&self, req: &GenerateImageRequest) -> FlowResult<OperationHandle> {
        let ar = format!("{:?}", req.aspect_ratio).to_lowercase();
        self.generate_video_via_browser(
            Some(req.project_id.as_str()),
            &req.prompt,
            Some(req.model.as_str()),
            Some(ar.as_str()),
            None,
            &[],
            0,
            120,
        )
        .await
    }

    async fn submit_extend(&self, req: &ExtendClipRequest) -> FlowResult<OperationHandle> {
        self.generate_video_via_browser(
            None,
            &req.prompt,
            None,
            None,
            Some(req.duration_secs),
            &[],
            req.max_credits.unwrap_or(30),
            480,
        )
        .await
    }

    async fn submit_v2v_edit(&self, req: &EditClipV2vRequest) -> FlowResult<OperationHandle> {
        self.generate_video_via_browser(
            None,
            &req.edit_prompt,
            None,
            None,
            None,
            &[],
            req.max_credits.unwrap_or(30),
            480,
        )
        .await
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
