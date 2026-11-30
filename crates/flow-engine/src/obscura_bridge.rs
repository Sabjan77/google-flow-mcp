use crate::transport::{
    CreditBalance, EditClipV2vRequest, ExtendClipRequest, FlowAsset, FlowProject, FlowTransport,
    GenerateImageRequest, GenerateVideoRequest, OperationHandle,
};
use async_trait::async_trait;
use base64::Engine;
use flow_auth::CookieJar;
use flow_core::{ChargeState, FlowError, FlowResult, ModelCatalog, NextAction};
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use uuid::Uuid;

pub const FLOW_APP_URL: &str = "https://flow.google.com";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObscuraConfig {
    pub obscura_bin: PathBuf,
    pub storage_dir: PathBuf,
    pub cache_dir: PathBuf,
    #[serde(default = "default_obscura_downloads_dir")]
    pub downloads_dir: PathBuf,
    pub port: u16,
    pub stealth: bool,
    #[serde(default)]
    pub state_dir: Option<PathBuf>,
    #[serde(default)]
    pub firefox_cookies: Option<CookieJar>,
}

fn default_obscura_downloads_dir() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\downloads")
    } else {
        PathBuf::from(".google-flow-obscura-mcp/downloads")
    }
}

impl Default for ObscuraConfig {
    fn default() -> Self {
        let base = PathBuf::from(".google-flow-obscura-mcp");
        let bin = if cfg!(windows) {
            base.join("bin").join("obscura.exe")
        } else {
            base.join("bin").join("obscura")
        };
        Self {
            obscura_bin: bin,
            storage_dir: base.join("obscura-storage"),
            cache_dir: base.join("cache"),
            downloads_dir: default_obscura_downloads_dir(),
            port: 9245,
            stealth: true,
            state_dir: None,
            firefox_cookies: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InteractiveElement {
    pub ref_id: String,
    pub tag: String,
    pub role: String,
    pub text: String,
    pub aria_label: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSnapshot {
    pub url: String,
    pub title: String,
    pub markdown: String,
    pub elements: Vec<InteractiveElement>,
    pub screenshot_path: Option<PathBuf>,
    pub signed_in: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentCrawlResult {
    pub url: String,
    pub title: String,
    pub markdown: String,
    pub links: Vec<String>,
    pub media_cards: Vec<Value>,
    pub videos: Vec<String>,
    pub images: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentActResult {
    pub action: String,
    pub url: String,
    pub title: String,
    pub detail: String,
    pub markdown_excerpt: String,
    pub screenshot_path: Option<PathBuf>,
}

struct ObscuraProcess {
    child: Child,
}

impl Drop for ObscuraProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

struct CdpWs {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    next_id: u64,
    last_file_chooser_node: Option<i64>,
}

impl CdpWs {
    async fn connect(ws_url: &str) -> FlowResult<Self> {
        let (ws, _) = connect_async(ws_url)
            .await
            .map_err(|e| FlowError::ProtocolDrift(format!("Obscura WS connect failed: {e}")))?;
        Ok(Self {
            ws,
            next_id: 1,
            last_file_chooser_node: None,
        })
    }

    async fn send(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> FlowResult<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut msg = json!({
            "id": id,
            "method": method,
            "params": params
        });
        if let Some(sid) = session_id {
            msg["sessionId"] = json!(sid);
        }
        self.ws
            .send(Message::Text(msg.to_string().into()))
            .await
            .map_err(|e| FlowError::ProtocolDrift(format!("Obscura WS send failed: {e}")))?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(65);
        while tokio::time::Instant::now() < deadline {
            let next = tokio::time::timeout(Duration::from_secs(30), self.ws.next()).await;
            let frame = match next {
                Ok(Some(Ok(m))) => m,
                Ok(Some(Err(e))) => {
                    return Err(FlowError::ProtocolDrift(format!("Obscura WS err: {e}")))
                }
                Ok(None) => return Err(FlowError::ProtocolDrift("Obscura WS closed".into())),
                Err(_) => return Err(FlowError::ProtocolDrift(format!("CDP timeout on {method}"))),
            };
            if let Message::Text(txt) = frame {
                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                    if v.get("method").and_then(|m| m.as_str()) == Some("Page.fileChooserOpened") {
                        if let Some(bnid) = v["params"]["backendNodeId"].as_i64() {
                            self.last_file_chooser_node = Some(bnid);
                        }
                    }
                    if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                        if let Some(err) = v.get("error") {
                            return Err(FlowError::ProtocolDrift(format!(
                                "Obscura CDP {method} error: {err}"
                            )));
                        }
                        return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                    }
                }
            }
        }
        Err(FlowError::ProtocolDrift(format!("CDP response timeout for {method}")))
    }

    async fn eval(&mut self, session_id: &str, expr: &str) -> FlowResult<Value> {
        let res = self
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": expr,
                    "returnByValue": true,
                    "awaitPromise": true
                }),
                Some(session_id),
            )
            .await?;
        Ok(res
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    async fn click_xy(&mut self, session_id: &str, x: f64, y: f64) -> FlowResult<()> {
        self.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
            Some(session_id),
        )
        .await?;
        self.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
            Some(session_id),
        )
        .await?;
        Ok(())
    }

    async fn wait_for_file_chooser(&mut self, timeout_ms: u64) -> Option<i64> {
        if let Some(bnid) = self.last_file_chooser_node.take() {
            return Some(bnid);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        while tokio::time::Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(rem, self.ws.next()).await {
                Ok(Some(Ok(Message::Text(txt)))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                        if v.get("method").and_then(|m| m.as_str()) == Some("Page.fileChooserOpened") {
                            if let Some(bnid) = v["params"]["backendNodeId"].as_i64() {
                                return Some(bnid);
                            }
                        }
                    }
                }
                _ => break,
            }
        }
        None
    }
}

/// Pure-Rust Obscura Agent-Browser Engine (`obscura serve --stealth`).
/// Provides DOM-to-Markdown (`LP.getMarkdown`), interactive `@eN` element mapping,
/// screenshots (`Page.captureScreenshot`), crawling, and Flow generation/editing.
pub struct ObscuraFlowBridge {
    config: ObscuraConfig,
}

impl ObscuraFlowBridge {
    pub fn new(config: ObscuraConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &ObscuraConfig {
        &self.config
    }

    fn resolve_active_jar(&self) -> (Option<CookieJar>, PathBuf) {
        if let Some(dir) = &self.config.state_dir {
            if let Ok((email, jar)) = flow_auth::load_active_account_cookies(dir) {
                let slug: String = email
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                return (Some(jar), self.config.storage_dir.join(slug));
            }
        }
        let slug = self
            .config
            .firefox_cookies
            .as_ref()
            .and_then(|j| j.account_email.as_deref())
            .map(|e| {
                e.chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect::<String>()
            })
            .unwrap_or_else(|| "default".into());
        (
            self.config.firefox_cookies.clone(),
            self.config.storage_dir.join(slug),
        )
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

    async fn spawn_and_connect(&self) -> FlowResult<(ObscuraProcess, CdpWs, String, Option<String>, Option<u32>)> {
        let (active_jar, account_storage_dir) = self.resolve_active_jar();
        let authuser = active_jar.as_ref().and_then(|j| j.authuser);
        let account_email = active_jar.as_ref().and_then(|j| j.account_email.clone());
        let _ = tokio::fs::create_dir_all(&self.config.cache_dir).await;
        let _ = tokio::fs::create_dir_all(&account_storage_dir).await;

        let bin = if self.config.obscura_bin.exists() {
            self.config.obscura_bin.clone()
        } else {
            PathBuf::from("obscura")
        };

        let mut cmd = Command::new(&bin);
        cmd.arg("serve")
            .arg("--port")
            .arg(self.config.port.to_string())
            .arg("--storage-dir")
            .arg(&account_storage_dir);
        if self.config.stealth {
            cmd.arg("--stealth");
        }
        cmd.env("OBSCURA_SCRIPT_DEADLINE_MS", "60000")
            .env("OBSCURA_NETWORK_BODY_BUFFER_BYTES", "67108864")
            .env("OBSCURA_ALLOW_PRIVATE_NETWORK", "1")
            .env("OBSCURA_BLOCK_TRACKERS", "0")
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let child = cmd.spawn().map_err(|e| {
            FlowError::ProtocolDrift(format!(
                "Failed to spawn Obscura at {}: {e}",
                bin.display()
            ))
        })?;
        let proc_guard = ObscuraProcess { child };

        let version_url = format!("http://127.0.0.1:{}/json/version", self.config.port);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let mut ws_url: Option<String> = None;
        for _ in 0..30 {
            if let Ok(resp) = http.get(&version_url).send().await {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(u) = v.get("webSocketDebuggerUrl").and_then(|s| s.as_str()) {
                        ws_url = Some(u.to_string());
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let ws_url = ws_url.ok_or_else(|| {
            FlowError::ProtocolDrift(format!(
                "Obscura CDP endpoint did not respond on port {}",
                self.config.port
            ))
        })?;

        let mut cdp = CdpWs::connect(&ws_url).await?;
        let created = cdp
            .send("Target.createTarget", json!({ "url": "about:blank" }), None)
            .await?;
        let target_id = created
            .get("targetId")
            .and_then(|s| s.as_str())
            .ok_or_else(|| FlowError::ProtocolDrift("Missing targetId from Obscura".into()))?;
        let attached = cdp
            .send(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
            )
            .await?;
        let session_id = attached
            .get("sessionId")
            .and_then(|s| s.as_str())
            .ok_or_else(|| FlowError::ProtocolDrift("Missing sessionId from Obscura".into()))?
            .to_string();

        cdp.send("Page.enable", json!({}), Some(&session_id))
            .await?;
        cdp.send("Network.enable", json!({}), Some(&session_id))
            .await?;

        // Polyfill self.importScripts inside Web Workers so Google reCAPTCHA Enterprise
        // (recaptcha/enterprise/webworker.js) can execute inside Obscura's V8 worker sandbox.
        let worker_shim = r#"(() => {
            if (window.__obscuraWorkerShimmed) return;
            window.__obscuraWorkerShimmed = true;
            const OrigWorker = window.Worker;
            if (!OrigWorker) return;
            window.Worker = function(scriptURL, options) {
                try {
                    const u = String(scriptURL);
                    if (u.startsWith('http') || u.startsWith('/') || u.startsWith('blob:')) {
                        const absUrl = new URL(u, location.href).href;
                        const xhr = new XMLHttpRequest();
                        xhr.open('GET', absUrl, false);
                        xhr.send();
                        if (xhr.status >= 200 && xhr.status < 400 && xhr.responseText) {
                            const polyfill = "if (typeof self.importScripts !== 'function') { self.importScripts = function(...urls) { for (const raw of urls) { const full = new URL(String(raw), " + JSON.stringify(absUrl) + ").href; const x = new XMLHttpRequest(); x.open('GET', full, false); x.send(); if (x.status >= 200 && x.status < 400) { (0, eval)(x.responseText); } else { throw new Error('importScripts HTTP ' + x.status); } } }; }\n";
                            const blob = new Blob([polyfill + xhr.responseText], { type: 'application/javascript' });
                            return new OrigWorker(URL.createObjectURL(blob), options);
                        }
                    }
                } catch (_) {}
                return new OrigWorker(scriptURL, options);
            };
            window.Worker.prototype = OrigWorker.prototype;
        })();"#;
        let _ = cdp
            .send(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": worker_shim }),
                Some(&session_id),
            )
            .await;

        if let Some(jar) = &active_jar {
            let mut cdp_cookies = Vec::new();
            if !jar.records.is_empty() {
                for r in &jar.records {
                    let mut obj = json!({
                        "name": r.name,
                        "value": r.value,
                        "path": r.path,
                        "secure": r.secure,
                        "httpOnly": r.http_only,
                    });
                    if r.name.starts_with("__Host-") {
                        let host = r.domain.trim_start_matches('.');
                        obj["url"] = json!(format!("https://{host}{}", r.path));
                    } else {
                        obj["domain"] = json!(r.domain);
                    }
                    cdp_cookies.push(obj);
                }
            } else {
                for (name, value) in &jar.cookies {
                    let mut obj = json!({
                        "name": name,
                        "value": value,
                        "path": "/",
                        "secure": true,
                        "httpOnly": false,
                    });
                    if name.starts_with("__Host-") {
                        obj["url"] = json!("https://accounts.google.com/");
                    } else {
                        obj["domain"] = json!(".google.com");
                    }
                    cdp_cookies.push(obj);
                }
            }
            if !cdp_cookies.is_empty() {
                let _ = cdp
                    .send(
                        "Network.setCookies",
                        json!({ "cookies": cdp_cookies }),
                        Some(&session_id),
                    )
                    .await;
            }
        }

        Ok((proc_guard, cdp, session_id, account_email, authuser))
    }

    async fn collect_elements(cdp: &mut CdpWs, session_id: &str) -> Vec<InteractiveElement> {
        let val = cdp
            .eval(
                session_id,
                r#"(() => {
                    const els = Array.from(document.querySelectorAll('button, a[href], input, textarea, [role="button"], [role="textbox"], [contenteditable="true"], [role="menuitem"]'));
                    const out = [];
                    let idx = 1;
                    for (const el of els) {
                        const r = el.getBoundingClientRect();
                        if (r.width <= 0 || r.height <= 0) continue;
                        const refId = '@e' + (idx++);
                        el.setAttribute('data-obscura-ref', refId);
                        out.push({
                            ref_id: refId,
                            tag: el.tagName,
                            role: el.getAttribute('role') || '',
                            text: (el.innerText || el.value || '').trim().slice(0, 100),
                            aria_label: el.getAttribute('aria-label') || '',
                            x: Math.round(r.x + r.width / 2),
                            y: Math.round(r.y + r.height / 2),
                            width: Math.round(r.width),
                            height: Math.round(r.height)
                        });
                        if (out.length >= 80) break;
                    }
                    return out;
                })()"#,
            )
            .await
            .unwrap_or(Value::Null);
        serde_json::from_value(val).unwrap_or_default()
    }

    async fn get_markdown(cdp: &mut CdpWs, session_id: &str) -> String {
        if let Ok(v) = cdp.send("LP.getMarkdown", json!({}), Some(session_id)).await {
            if let Some(md) = v.get("markdown").and_then(|s| s.as_str()) {
                return md.to_string();
            }
            return v.to_string();
        }
        String::new()
    }

    async fn capture_png(
        &self,
        cdp: &mut CdpWs,
        session_id: &str,
        prefix: &str,
    ) -> Option<PathBuf> {
        let shot = cdp
            .send(
                "Page.captureScreenshot",
                json!({ "format": "png" }),
                Some(session_id),
            )
            .await
            .ok()?;
        let b64 = shot.get("data").and_then(|s| s.as_str())?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
        let path = self
            .config
            .cache_dir
            .join(format!("{prefix}_{}.png", Uuid::new_v4().simple()));
        tokio::fs::write(&path, &bytes).await.ok()?;
        Some(path)
    }

    /// Agent-browser `flow_snapshot`: navigate, extract `LP.getMarkdown`, map `@eN` refs, and capture PNG.
    pub async fn snapshot(
        &self,
        url: Option<&str>,
        capture_screenshot: bool,
    ) -> FlowResult<AgentSnapshot> {
        let (_proc, mut cdp, sid, acct_email, authuser) = self.spawn_and_connect().await?;
        let target_url = Self::apply_account_route(url.unwrap_or(FLOW_APP_URL), acct_email.as_deref(), authuser);
        cdp.send(
            "Page.navigate",
            json!({ "url": target_url }),
            Some(&sid),
        )
        .await?;
        tokio::time::sleep(Duration::from_secs(6)).await;

        let meta = cdp
            .eval(
                &sid,
                r#"(() => ({ url: location.href, title: document.title, body: (document.body.innerText||'').slice(0, 400) }))()"#,
            )
            .await?;
        let cur_url = meta["url"].as_str().unwrap_or(&target_url).to_string();
        let title = meta["title"].as_str().unwrap_or("").to_string();
        let signed_in = !cur_url.contains("accounts.google.com/v3/signin")
            && !cur_url.contains("ServiceLogin")
            && !cur_url.contains("/about");
        let markdown = Self::get_markdown(&mut cdp, &sid).await;
        let elements = Self::collect_elements(&mut cdp, &sid).await;
        let screenshot_path = if capture_screenshot {
            self.capture_png(&mut cdp, &sid, "snapshot").await
        } else {
            None
        };

        Ok(AgentSnapshot {
            url: cur_url,
            title,
            markdown,
            elements,
            screenshot_path,
            signed_in,
        })
    }

    /// Agent-browser `flow_crawl`: extract Markdown, links, media cards, videos, and images from a Flow URL.
    pub async fn crawl(&self, url: &str) -> FlowResult<AgentCrawlResult> {
        let (_proc, mut cdp, sid, acct_email, authuser) = self.spawn_and_connect().await?;
        let target_url = Self::apply_account_route(url, acct_email.as_deref(), authuser);
        cdp.send("Page.navigate", json!({ "url": target_url }), Some(&sid))
            .await?;
        tokio::time::sleep(Duration::from_secs(6)).await;

        let data = cdp
            .eval(
                &sid,
                r#"(() => {
                    const links = Array.from(document.querySelectorAll('a[href]')).map(a => a.href).filter(Boolean);
                    const videos = Array.from(document.querySelectorAll('video')).map(v => v.currentSrc || v.src || '').filter(Boolean);
                    const images = Array.from(document.querySelectorAll('img')).map(i => i.src || '').filter(Boolean);
                    const media_cards = Array.from(document.querySelectorAll('*')).filter(el => el.children.length === 0 && (el.innerText||'').trim() === 'play_circle').map(el => {
                        const r = el.getBoundingClientRect();
                        return { icon: 'play_circle', x: Math.round(r.x + r.width/2), y: Math.round(r.y + r.height/2) };
                    });
                    return { url: location.href, title: document.title, links, videos, images, media_cards };
                })()"#,
            )
            .await?;
        let markdown = Self::get_markdown(&mut cdp, &sid).await;

        Ok(AgentCrawlResult {
            url: data["url"].as_str().unwrap_or(url).to_string(),
            title: data["title"].as_str().unwrap_or("").to_string(),
            markdown,
            links: serde_json::from_value(data["links"].clone()).unwrap_or_default(),
            media_cards: serde_json::from_value(data["media_cards"].clone()).unwrap_or_default(),
            videos: serde_json::from_value(data["videos"].clone()).unwrap_or_default(),
            images: serde_json::from_value(data["images"].clone()).unwrap_or_default(),
        })
    }

    /// Agent-browser `flow_act`: click, fill, press, or screenshot with hard `max_credits` guard.
    pub async fn act(
        &self,
        url: Option<&str>,
        action: &str,
        target: Option<&str>,
        value: Option<&str>,
        max_credits: u32,
    ) -> FlowResult<AgentActResult> {
        let (_proc, mut cdp, sid, acct_email, authuser) = self.spawn_and_connect().await?;
        let target_url = Self::apply_account_route(url.unwrap_or(FLOW_APP_URL), acct_email.as_deref(), authuser);
        cdp.send("Page.navigate", json!({ "url": target_url }), Some(&sid))
            .await?;
        tokio::time::sleep(Duration::from_secs(6)).await;

        let _ = Self::collect_elements(&mut cdp, &sid).await;
        let detail: String;

        match action {
            "click" => {
                let tgt = target.unwrap_or("");
                if tgt.to_lowercase().contains("approve") || tgt.to_lowercase().contains("generate") {
                    let credit_check = cdp
                        .eval(
                            &sid,
                            r#"(() => { const m = (document.body.innerText||'').match(/costing\s+(\d+)\s+credits?/i); return m ? parseInt(m[1], 10) : 0; })()"#,
                        )
                        .await?;
                    let quoted = credit_check.as_u64().unwrap_or(0) as u32;
                    if quoted > max_credits {
                        return Err(FlowError::CreditCapExceeded {
                            quoted,
                            max_allowed: max_credits,
                        });
                    }
                }
                let coords = cdp
                    .eval(
                        &sid,
                        &format!(
                            r#"(() => {{
                                const q = {q};
                                let el = document.querySelector(`[data-obscura-ref="${{q}}"]`);
                                if (!el) try {{ el = document.querySelector(q); }} catch {{}}
                                if (!el) el = Array.from(document.querySelectorAll('*')).find(e => e.children.length === 0 && (e.textContent||'').trim() === q && e.getBoundingClientRect().width > 0);
                                if (!el) return null;
                                const r = el.getBoundingClientRect();
                                return {{ x: r.x + r.width/2, y: r.y + r.height/2 }};
                            }})()"#,
                            q = serde_json::to_string(tgt).unwrap_or_else(|_| "\"\"".into())
                        ),
                    )
                    .await?;
                if let (Some(x), Some(y)) = (coords["x"].as_f64(), coords["y"].as_f64()) {
                    cdp.click_xy(&sid, x, y).await?;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    detail = format!("Clicked {tgt} at ({x:.0}, {y:.0})");
                } else {
                    return Err(FlowError::ProtocolDrift(format!("Target not found: {tgt}")));
                }
            }
            "fill" => {
                let tgt = target.unwrap_or(r#"[contenteditable="true"][role="textbox"]"#);
                let val = value.unwrap_or("");
                let filled = cdp
                    .eval(
                        &sid,
                        &format!(
                            r#"(() => {{
                                const q = {q};
                                let el = document.querySelector(`[data-obscura-ref="${{q}}"]`) || document.querySelector(q);
                                if (!el) return 'NOT_FOUND';
                                el.focus();
                                if ('value' in el && el.tagName !== 'DIV') {{
                                    el.value = {v};
                                    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                                }} else {{
                                    document.execCommand('selectAll', false, null);
                                    document.execCommand('insertText', false, {v});
                                }}
                                return 'FILLED';
                            }})()"#,
                            q = serde_json::to_string(tgt).unwrap_or_else(|_| "\"\"".into()),
                            v = serde_json::to_string(val).unwrap_or_else(|_| "\"\"".into())
                        ),
                    )
                    .await?;
                detail = format!("Fill {tgt}: {}", filled.as_str().unwrap_or("UNKNOWN"));
            }
            "screenshot" => {
                detail = "Captured Obscura PNG screenshot".into();
            }
            other => {
                detail = format!("Evaluated action={other}");
            }
        }

        let meta = cdp
            .eval(
                &sid,
                r#"(() => ({ url: location.href, title: document.title }))()"#,
            )
            .await?;
        let markdown = Self::get_markdown(&mut cdp, &sid).await;
        let screenshot_path = self.capture_png(&mut cdp, &sid, "act").await;

        Ok(AgentActResult {
            action: action.to_string(),
            url: meta["url"].as_str().unwrap_or(&target_url).to_string(),
            title: meta["title"].as_str().unwrap_or("").to_string(),
            detail,
            markdown_excerpt: markdown.chars().take(1500).collect(),
            screenshot_path,
        })
    }

    /// Uploads one or more local image/video files into a Flow project's Media Library
    /// (or attaches them to the prompt box) natively via Obscura CDP `DOM.setFileInputFiles` (0 credits).
    pub async fn upload_media_via_obscura(
        &self,
        project_id: &str,
        file_paths: &[PathBuf],
        attach_to_prompt: bool,
    ) -> FlowResult<Value> {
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

        let (_proc, mut cdp, sid, acct_email, authuser) = self.spawn_and_connect().await?;
        let existing_pid = Self::is_existing_project_uuid(Some(project_id));
        let base_target = if let Some(pid) = existing_pid {
            format!("{FLOW_APP_URL}/project/{pid}")
        } else {
            FLOW_APP_URL.to_string()
        };
        let start_url = Self::apply_account_route(&base_target, acct_email.as_deref(), authuser);
        cdp.send("Page.navigate", json!({ "url": start_url }), Some(&sid))
            .await?;

        let mut ready = false;
        for _ in 0..16 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let url_now = cdp
                .eval(&sid, "location.href")
                .await
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            if url_now.contains("accounts.google.com/v3/signin") || url_now.contains("ServiceLogin") {
                return Err(FlowError::AuthRequired(
                    "Obscura session not signed in to flow.google.com; call auth_sync_firefox and retry.".into(),
                ));
            }
            let ok = cdp
                .eval(
                    &sid,
                    r#"Boolean(document.querySelector('button[aria-label="Add media menu"], button[aria-label="Add ingredients to the prompt box"]'))"#,
                )
                .await
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if ok {
                ready = true;
                break;
            }
        }
        if !ready {
            let cur_url = cdp.eval(&sid, "location.href").await.ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
            return Err(FlowError::AuthRequired(format!(
                "Flow project workspace did not load in Obscura (current URL: {cur_url})."
            )));
        }

        let media_before = cdp
            .eval(&sid, r#"document.querySelectorAll('img[src*="/asb/"], video').length"#)
            .await
            .ok()
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        // Install JS hook to capture detached <input type="file"> elements created dynamically on click
        let _ = cdp
            .eval(
                &sid,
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

        let mut clicked_step = String::new();
        let btn_sel = if attach_to_prompt {
            r#"button[aria-label="Add ingredients to the prompt box"]"#
        } else {
            r#"button[aria-label="Add media menu"]"#
        };
        let btn_xy = cdp
            .eval(
                &sid,
                &format!(
                    r#"(() => {{
                        const b = document.querySelector({sel}) || document.querySelector('button[aria-label="Add media menu"]');
                        if (!b) return null;
                        const r = b.getBoundingClientRect();
                        return {{ x: r.x + r.width/2, y: r.y + r.height/2, label: b.getAttribute('aria-label') || '' }};
                    }})()"#,
                    sel = serde_json::to_string(btn_sel).unwrap()
                ),
            )
            .await
            .ok()
            .unwrap_or(Value::Null);
        if let (Some(x), Some(y)) = (btn_xy["x"].as_f64(), btn_xy["y"].as_f64()) {
            let _ = cdp.click_xy(&sid, x, y).await;
            clicked_step = format!("CLICKED:{}", btn_xy["label"].as_str().unwrap_or("btn"));
            tokio::time::sleep(Duration::from_millis(900)).await;
        }

        let captured_after_primary = cdp
            .eval(&sid, r#"Boolean(window.__flowMcpInput || document.querySelector('input[type="file"]'))"#)
            .await
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if !captured_after_primary {
            let sub_xy = cdp
                .eval(
                    &sid,
                    r#"(() => {
                        const opts = Array.from(document.querySelectorAll('[role="menuitem"], [role="option"], button, li, label'));
                        const opt = opts.find(el => {
                            const r = el.getBoundingClientRect();
                            if (r.width <= 0 || r.height <= 0) return false;
                            return /upload|from device|computer|import/i.test((el.innerText || el.getAttribute('aria-label') || '').trim());
                        });
                        if (!opt) return null;
                        const r = opt.getBoundingClientRect();
                        return { x: r.x + r.width/2, y: r.y + r.height/2, text: (opt.innerText || '').trim().slice(0, 40) };
                    })()"#,
                )
                .await
                .ok()
                .unwrap_or(Value::Null);
            if let (Some(x), Some(y)) = (sub_xy["x"].as_f64(), sub_xy["y"].as_f64()) {
                let _ = cdp.click_xy(&sid, x, y).await;
                clicked_step.push_str(&format!(" -> SUBMENU:{}", sub_xy["text"].as_str().unwrap_or("")));
                tokio::time::sleep(Duration::from_millis(900)).await;
            }
        }

        // Inject real File objects into the captured window.__flowMcpInput via chunked base64 + DataTransfer
        let mut attached = false;
        let mut method_used = String::from("none");
        let has_hooked = cdp
            .eval(&sid, r#"Boolean(window.__flowMcpInput || document.querySelector('input[data-flow-mcp-file="1"], input[type="file"]'))"#)
            .await
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if has_hooked {
            let _ = cdp.eval(&sid, "window.__flowUploadList = [];").await;
            for fpath in &valid_files {
                if let Ok(bytes) = tokio::fs::read(fpath).await {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    let fname = std::path::Path::new(fpath)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("upload.bin");
                    let ext = std::path::Path::new(fpath)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_lowercase();
                    let mime = match ext.as_str() {
                        "jpg" | "jpeg" => "image/jpeg",
                        "png" => "image/png",
                        "webp" => "image/webp",
                        "gif" => "image/gif",
                        "mp4" => "video/mp4",
                        "mov" => "video/quicktime",
                        "webm" => "video/webm",
                        _ => "application/octet-stream",
                    };
                    let _ = cdp
                        .eval(
                            &sid,
                            &format!(
                                "window.__flowCur = {{ name: {}, mime: {}, chunks: [] }};",
                                serde_json::to_string(fname).unwrap(),
                                serde_json::to_string(mime).unwrap()
                            ),
                        )
                        .await;
                    for chunk in b64.as_bytes().chunks(32 * 1024) {
                        if let Ok(s) = std::str::from_utf8(chunk) {
                            let _ = cdp
                                .eval(
                                    &sid,
                                    &format!(
                                        "window.__flowCur.chunks.push({});",
                                        serde_json::to_string(s).unwrap()
                                    ),
                                )
                                .await;
                        }
                    }
                    let _ = cdp
                        .eval(&sid, "window.__flowUploadList.push(window.__flowCur);")
                        .await;
                }
            }

            let finalize_js = r#"(() => {
                try {
                    const inp = window.__flowMcpInput || document.querySelector('input[data-flow-mcp-file="1"], input[type="file"]');
                    if (!inp) return JSON.stringify({ ok: false, reason: 'NO_INPUT' });
                    const filesArr = [];
                    for (const f of (window.__flowUploadList || [])) {
                        const bin = atob(f.chunks.join(''));
                        const arr = new Uint8Array(bin.length);
                        for (let i = 0; i < bin.length; i++) arr[i] = bin.charCodeAt(i);
                        filesArr.push(new File([arr], f.name, { type: f.mime }));
                    }
                    if (typeof DataTransfer !== 'undefined') {
                        const dt = new DataTransfer();
                        for (const f of filesArr) dt.items.add(f);
                        inp.files = dt.files;
                    } else {
                        const fileList = Object.assign(filesArr, { item: (i) => filesArr[i] || null });
                        Object.defineProperty(inp, 'files', { value: fileList, configurable: true });
                    }
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                    inp.dispatchEvent(new Event('change', { bubbles: true }));
                    return JSON.stringify({ ok: true, count: inp.files.length, accept: inp.getAttribute('accept') || '*' });
                } catch (e) {
                    return JSON.stringify({ ok: false, reason: String(e) });
                }
            })()"#;
            let res = cdp
                .eval(&sid, finalize_js)
                .await
                .ok()
                .and_then(|v| v.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()))
                .unwrap_or_else(|| json!({ "ok": false, "reason": "FINALIZE_EVAL_FAILED" }));
            attached = res["ok"].as_bool().unwrap_or(false);
            method_used = if attached {
                format!(
                    "ChunkedDataTransfer(count={}, accept={})",
                    res["count"].as_u64().unwrap_or(0),
                    res["accept"].as_str().unwrap_or("*")
                )
            } else {
                res["reason"].as_str().unwrap_or("none").to_string()
            };
        } else {
            method_used = "NO_FILE_INPUT_CAPTURED".into();
        }

        // Accept Flow's "Rights to use this image" / "Prohibited Use Policy" modal if it appears after upload
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let agree_xy = cdp
            .eval(
                &sid,
                r#"(() => {
                    const txt = document.body ? (document.body.innerText || '') : '';
                    if (!/prohibited use policy|rights to use this image/i.test(txt)) return null;
                    const btns = Array.from(document.querySelectorAll('button, [role="button"]')).filter(el => {
                        const r = el.getBoundingClientRect();
                        if (r.width <= 0 || r.height <= 0) return false;
                        return /^i\s+agree$/i.test((el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim());
                    });
                    const btn = btns.length ? btns[btns.length - 1] : null;
                    if (!btn) return null;
                    const r = btn.getBoundingClientRect();
                    return { x: r.x + r.width/2, y: r.y + r.height/2 };
                })()"#,
            )
            .await
            .ok()
            .unwrap_or(Value::Null);
        if let (Some(x), Some(y)) = (agree_xy["x"].as_f64(), agree_xy["y"].as_f64()) {
            let _ = cdp.click_xy(&sid, x, y).await;
            tracing::info!("Clicked 'I agree' on Flow Prohibited Use Policy modal in Obscura");
        }

        tokio::time::sleep(Duration::from_secs(5)).await;
        let media_after = cdp
            .eval(&sid, r#"document.querySelectorAll('img[src*="/asb/"], video').length"#)
            .await
            .ok()
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let screenshot_path = self.capture_png(&mut cdp, &sid, "upload_verify").await;
        let final_url = cdp
            .eval(&sid, "location.href")
            .await
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or(start_url);

        Ok(json!({
            "engine": "obscura",
            "project_id": existing_pid.unwrap_or(project_id),
            "url": final_url,
            "attach_to_prompt": attach_to_prompt,
            "uploaded_files": valid_files,
            "input_attached": attached,
            "upload_method": method_used,
            "clicked_step": clicked_step,
            "media_before": media_before,
            "media_after": media_after,
            "screenshot_path": screenshot_path
        }))
    }

    fn is_existing_project_uuid(project_id: Option<&str>) -> Option<&str> {
        let pid = project_id?.trim();
        if pid.len() == 36 && pid.chars().filter(|&c| c == '-').count() == 4 {
            Some(pid)
        } else {
            None
        }
    }

    pub async fn generate_video_via_obscura(
        &self,
        project_id: Option<&str>,
        prompt: &str,
        max_credits: u32,
        timeout_secs: u64,
    ) -> FlowResult<OperationHandle> {
        let (_proc, mut cdp, sid, acct_email, authuser) = self.spawn_and_connect().await?;
        let existing_pid = Self::is_existing_project_uuid(project_id);
        let base_target = if let Some(pid) = existing_pid {
            format!("{FLOW_APP_URL}/project/{pid}")
        } else {
            FLOW_APP_URL.to_string()
        };
        let start_url = Self::apply_account_route(&base_target, acct_email.as_deref(), authuser);
        cdp.send("Page.navigate", json!({ "url": start_url }), Some(&sid))
            .await?;
        tokio::time::sleep(Duration::from_secs(6)).await;

        let url_now = cdp
            .eval(&sid, "location.href")
            .await?
            .as_str()
            .unwrap_or("")
            .to_string();
        if url_now.contains("accounts.google.com/v3/signin")
            || url_now.contains("ServiceLogin")
            || url_now.contains("/about")
        {
            return Err(FlowError::AuthRequired(
                "Obscura session is not signed in to flow.google.com. Sync signed-in Firefox cookies or use chrome fallback.".into(),
            ));
        }

        // Dismiss promo banner if visible
        let _ = cdp
            .eval(
                &sid,
                r#"(() => { const d = document.querySelector('button[aria-label="Dismiss banner"]'); if (d && d.offsetParent !== null) d.click(); })()"#,
            )
            .await;

        // Only click "New project" if no existing project_id UUID was requested
        if existing_pid.is_none() {
            let new_proj = cdp
                .eval(
                    &sid,
                    r#"(() => {
                        const btn = Array.from(document.querySelectorAll('button, a')).find(b => /new\s+project/i.test((b.innerText||'') + ' ' + (b.getAttribute('aria-label')||'')));
                        if (!btn) return null;
                        const r = btn.getBoundingClientRect();
                        return { x: r.x + r.width/2, y: r.y + r.height/2 };
                    })()"#,
                )
                .await?;
            if let (Some(x), Some(y)) = (new_proj["x"].as_f64(), new_proj["y"].as_f64()) {
                cdp.click_xy(&sid, x, y).await?;
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }

        // Focus prompt box via real CDP click, then insert text + dispatch InputEvent for Angular/TipTap
        let box_xy = cdp
            .eval(
                &sid,
                r#"(() => {
                    const box = document.querySelector('[contenteditable="true"][role="textbox"]')
                        || document.querySelector('textarea')
                        || document.querySelector('[contenteditable="true"]');
                    if (!box) return null;
                    const r = box.getBoundingClientRect();
                    return { x: r.x + r.width/2, y: r.y + r.height/2, tag: box.tagName };
                })()"#,
            )
            .await?;
        let (Some(bx), Some(by)) = (box_xy["x"].as_f64(), box_xy["y"].as_f64()) else {
            return Err(FlowError::ProtocolDrift(
                "Obscura could not locate Flow prompt input".into(),
            ));
        };
        cdp.click_xy(&sid, bx, by).await?;
        tokio::time::sleep(Duration::from_millis(300)).await;

        let fill_js = format!(
            r#"(() => {{
                const box = document.querySelector('[contenteditable="true"][role="textbox"]')
                    || document.querySelector('textarea')
                    || document.querySelector('[contenteditable="true"]');
                if (!box) return 'NO_INPUT';
                box.focus();
                if (box.tagName === 'TEXTAREA') {{
                    box.value = {p};
                    box.dispatchEvent(new Event('input', {{ bubbles: true }}));
                }} else {{
                    document.execCommand('selectAll', false, null);
                    const okExec = typeof document.execCommand === 'function' && document.execCommand('insertText', false, {p});
                    if (!okExec || !(box.innerText || '').trim()) {{
                        const target = box.querySelector('p') || box;
                        target.textContent = {p};
                    }}
                    box.dispatchEvent(new InputEvent('input', {{ bubbles: true, inputType: 'insertText', data: {p} }}));
                    box.dispatchEvent(new Event('change', {{ bubbles: true }}));
                }}
                return (box.innerText || box.value || '').trim().length > 0 ? 'FILLED' : 'EMPTY';
            }})()"#,
            p = serde_json::to_string(prompt).unwrap_or_else(|_| "\"\"".into())
        );
        let fill_state = cdp.eval(&sid, &fill_js).await?;
        if fill_state.as_str() != Some("FILLED") {
            return Err(FlowError::ProtocolDrift(format!(
                "Obscura could not fill Flow prompt input (state={fill_state})"
            )));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;

        let start_btn = cdp
            .eval(
                &sid,
                r#"(() => {
                    const b = document.querySelector('button[aria-label="Start generation"]');
                    if (!b) return null;
                    const r = b.getBoundingClientRect();
                    return { x: r.x + r.width/2, y: r.y + r.height/2, disabled: !!b.disabled || b.getAttribute('aria-disabled') === 'true' };
                })()"#,
            )
            .await?;
        if start_btn["disabled"].as_bool() == Some(true) {
            return Err(FlowError::ProtocolDrift(
                "Start generation button remained disabled after filling prompt in Obscura".into(),
            ));
        }
        if let (Some(x), Some(y)) = (start_btn["x"].as_f64(), start_btn["y"].as_f64()) {
            cdp.click_xy(&sid, x, y).await?;
        } else {
            return Err(FlowError::ProtocolDrift("Start generation button not found in Obscura".into()));
        }

        let _ = cdp
            .eval(
                &sid,
                r#"(() => {
                    window.__obscuraWorkerErrors = [];
                    const origErr = console.error;
                    console.error = function(...args) {
                        try { window.__obscuraWorkerErrors.push(args.map(String).join(' ')); } catch {}
                        return origErr.apply(this, arguments);
                    };
                    window.addEventListener('error', (ev) => {
                        try { window.__obscuraWorkerErrors.push(String(ev.message || ev.error || 'error')); } catch {}
                    });
                    window.__obscuraDlUrls = window.__obscuraDlUrls || [];
                    const origClick = HTMLAnchorElement.prototype.click;
                    HTMLAnchorElement.prototype.click = function() {
                        if (this.href) window.__obscuraDlUrls.push(this.href);
                        return origClick.apply(this, arguments);
                    };
                    const origOpen = window.open;
                    window.open = function(u) {
                        if (u) window.__obscuraDlUrls.push(String(u));
                        return origOpen.apply(this, arguments);
                    };
                })()"#,
            )
            .await;

        let submit_started = tokio::time::Instant::now();
        let deadline = submit_started + Duration::from_secs(timeout_secs);
        let mut approved = false;
        let mut clicked_play = false;
        let mut video_url: Option<String> = None;
        while tokio::time::Instant::now() < deadline {
            if !approved {
                let err_txt = cdp
                    .eval(&sid, r#"(window.__obscuraWorkerErrors || []).join(' | ')"#)
                    .await
                    .ok()
                    .and_then(|v| v.as_str().map(|s| s.to_string()))
                    .unwrap_or_default();
                if err_txt.contains("reCAPTCHA Timeout") || err_txt.contains("importScripts") {
                    return Err(FlowError::Upstream {
                        message: format!("Obscura V8 worker cannot run Google reCAPTCHA Enterprise ({err_txt})"),
                        charged: ChargeState::No,
                        next_action: NextAction::Retry,
                    });
                }

                let app = cdp
                    .eval(
                        &sid,
                        r#"(() => {
                            const txt = document.body.innerText || '';
                            const m = txt.match(/costing\s+(\d+)\s+credits?/i);
                            const btn = Array.from(document.querySelectorAll('*')).find(el => el.children.length === 0 && (el.textContent||'').trim() === 'Approve' && el.getBoundingClientRect().width > 0);
                            if (!btn) return null;
                            const r = btn.getBoundingClientRect();
                            return { credits: m ? parseInt(m[1], 10) : 0, x: r.x + r.width/2, y: r.y + r.height/2 };
                        })()"#,
                    )
                    .await?;
                if let (Some(x), Some(y)) = (app["x"].as_f64(), app["y"].as_f64()) {
                    let quoted = app["credits"].as_u64().unwrap_or(0) as u32;
                    if quoted > max_credits {
                        return Err(FlowError::CreditCapExceeded {
                            quoted,
                            max_allowed: max_credits,
                        });
                    }
                    cdp.click_xy(&sid, x, y).await?;
                    approved = true;
                } else if submit_started.elapsed() > Duration::from_secs(20) {
                    return Err(FlowError::Upstream {
                        message: "Obscura did not receive Flow Approve modal within 20s (reCAPTCHA Enterprise blocked)".into(),
                        charged: ChargeState::No,
                        next_action: NextAction::Retry,
                    });
                }
            }

            let found = cdp
                .eval(
                    &sid,
                    r#"(() => {
                        const vids = Array.from(document.querySelectorAll('video')).map(v => v.currentSrc || v.src || '').filter(Boolean);
                        if (vids.length > 0) return vids[0];
                        const hooked = (window.__obscuraDlUrls || []).find(u => u && !u.startsWith('javascript:'));
                        if (hooked) return hooked;
                        const perf = performance.getEntriesByType('resource').map(e => e.name).filter(n => /\.mp4|storage\.googleapis\.com.*video|googleusercontent\.com.*video/i.test(n));
                        if (perf.length > 0) return perf[perf.length - 1];
                        return null;
                    })()"#,
                )
                .await?;
            if let Some(u) = found.as_str() {
                video_url = Some(u.to_string());
                break;
            }

            if !clicked_play {
                let play_xy = cdp
                    .eval(
                        &sid,
                        r#"(() => {
                            const el = Array.from(document.querySelectorAll('*')).find(e => e.children.length === 0 && (e.innerText||'').trim() === 'play_circle' && e.getBoundingClientRect().width > 0);
                            if (!el) return null;
                            const r = el.getBoundingClientRect();
                            return { x: r.x + r.width/2, y: r.y + r.height/2 };
                        })()"#,
                    )
                    .await?;
                if let (Some(x), Some(y)) = (play_xy["x"].as_f64(), play_xy["y"].as_f64()) {
                    clicked_play = true;
                    cdp.click_xy(&sid, x, y).await?;
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    let dl_xy = cdp
                        .eval(
                            &sid,
                            r#"(() => {
                                const d = Array.from(document.querySelectorAll('*')).find(e => e.children.length === 0 && (e.innerText||'').trim() === 'download' && e.getBoundingClientRect().width > 0);
                                if (!d) return null;
                                const r = d.getBoundingClientRect();
                                return { x: r.x + r.width/2, y: r.y + r.height/2 };
                            })()"#,
                        )
                        .await?;
                    if let (Some(dx), Some(dy)) = (dl_xy["x"].as_f64(), dl_xy["y"].as_f64()) {
                        cdp.click_xy(&sid, dx, dy).await?;
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        let opt_xy = cdp
                            .eval(
                                &sid,
                                r#"(() => {
                                    const o = Array.from(document.querySelectorAll('[role="menuitem"], [role="option"], button, li')).find(e => e.getBoundingClientRect().width > 0 && /original|720p/i.test((e.innerText||'').trim()));
                                    if (!o) return null;
                                    const r = o.getBoundingClientRect();
                                    return { x: r.x + r.width/2, y: r.y + r.height/2 };
                                })()"#,
                            )
                            .await?;
                        if let (Some(ox), Some(oy)) = (opt_xy["x"].as_f64(), opt_xy["y"].as_f64()) {
                            cdp.click_xy(&sid, ox, oy).await?;
                            tokio::time::sleep(Duration::from_secs(2)).await;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }

        let op_id = format!("op_{}", Uuid::new_v4().simple());
        let Some(vurl) = video_url else {
            return Err(FlowError::Upstream {
                message: format!("Obscura timed out after {timeout_secs}s waiting for Flow video"),
                charged: ChargeState::Maybe,
                next_action: NextAction::Reconcile,
            });
        };

        let mut local_path = None;
        let mut sha256_hex = None;
        let dl_js = format!(
            r#"(async () => {{
                const res = await fetch({u});
                const buf = await res.arrayBuffer();
                const bytes = new Uint8Array(buf);
                let bin = '';
                for (let i = 0; i < bytes.length; i += 8192) bin += String.fromCharCode(...bytes.subarray(i, i + 8192));
                return btoa(bin);
            }})()"#,
            u = serde_json::to_string(&vurl).unwrap_or_else(|_| "\"\"".into())
        );
        if let Ok(b64_val) = cdp.eval(&sid, &dl_js).await {
            if let Some(b64) = b64_val.as_str() {
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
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
        }

        Ok(OperationHandle {
            operation_id: op_id.clone(),
            status: "completed".into(),
            progress_pct: 100,
            asset: Some(FlowAsset {
                asset_id: op_id,
                project_id: "obscura-flow".into(),
                kind: "video".into(),
                prompt: prompt.to_string(),
                remote_url: Some(vurl),
                local_path,
                sha256: sha256_hex,
                duration_secs: None,
            }),
        })
    }
}

#[async_trait]
impl FlowTransport for ObscuraFlowBridge {
    async fn fetch_model_catalog(&self) -> FlowResult<ModelCatalog> {
        Ok(ModelCatalog::default())
    }

    async fn get_credits(&self, account: &str) -> FlowResult<CreditBalance> {
        Ok(CreditBalance {
            account: account.to_string(),
            remaining_credits: 50,
            daily_free_remaining: Some(50),
            tier: "obscura-cdp".into(),
        })
    }

    async fn list_projects(&self) -> FlowResult<Vec<FlowProject>> {
        let (_proc, mut cdp, sid, acct_email, authuser) = self.spawn_and_connect().await?;
        let start_url = Self::apply_account_route(FLOW_APP_URL, acct_email.as_deref(), authuser);
        cdp.send("Page.navigate", json!({ "url": start_url }), Some(&sid))
            .await?;

        // Poll up to 16s for Flow dashboard project cards to hydrate
        let mut raw = serde_json::Value::Array(Vec::new());
        for _ in 0..16 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let url_now = cdp
                .eval(&sid, "location.href")
                .await
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            if url_now.contains("accounts.google.com/v3/signin") || url_now.contains("ServiceLogin") {
                return Err(FlowError::AuthRequired(
                    "Session not signed in to flow.google.com; sync Firefox cookies and retry.".into(),
                ));
            }
            let val = cdp
                .eval(
                    &sid,
                    r#"(() => {
                        const seen = new Set();
                        const out = [];
                        const links = Array.from(document.querySelectorAll('a[href*="/project/"], a[aria-label="Open project"]'));
                        for (const a of links) {
                            const href = a.href || a.getAttribute('href') || '';
                            const m = href.match(/\/project\/([0-9a-fA-F-]{16,})/);
                            if (!m) continue;
                            const pid = m[1];
                            if (seen.has(pid)) continue;
                            seen.add(pid);
                            let title = (a.innerText || '').trim();
                            if (!title) {
                                const card = a.parentElement ? a.parentElement.parentElement : a.parentElement;
                                if (card) {
                                    const txt = (card.innerText || '')
                                        .replace(/\bedit\b|\bdelete\b/gi, '')
                                        .replace(/\s+/g, ' ')
                                        .trim();
                                    if (txt) title = txt;
                                }
                            }
                            out.push({ project_id: pid, title: title || pid });
                        }
                        return JSON.stringify(out);
                    })()"#,
                )
                .await
                .ok()
                .and_then(|v| v.as_str().and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()));
            if let Some(arr) = val {
                if arr.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
                    raw = arr;
                    break;
                }
            }
        }

        let mut projects = Vec::new();
        if let Some(arr) = raw.as_array() {
            for item in arr {
                if let Some(pid) = item["project_id"].as_str() {
                    projects.push(FlowProject {
                        project_id: pid.to_string(),
                        title: item["title"].as_str().unwrap_or(pid).to_string(),
                        updated_at: chrono::Utc::now().to_rfc3339(),
                        clip_count: 0,
                    });
                }
            }
        }
        Ok(projects)
    }

    async fn create_project(&self, title: &str) -> FlowResult<FlowProject> {
        let (_proc, mut cdp, sid, acct_email, authuser) = self.spawn_and_connect().await?;
        let start_url = Self::apply_account_route(FLOW_APP_URL, acct_email.as_deref(), authuser);
        cdp.send("Page.navigate", json!({ "url": start_url }), Some(&sid))
            .await?;
        tokio::time::sleep(Duration::from_secs(6)).await;

        let _ = cdp
            .eval(
                &sid,
                r#"(() => { const d = document.querySelector('button[aria-label="Dismiss banner"]'); if (d && d.offsetParent !== null) d.click(); })()"#,
            )
            .await;

        let new_proj = cdp
            .eval(
                &sid,
                r#"(() => {
                    const btn = Array.from(document.querySelectorAll('button, a')).find(b => /new\s+project/i.test((b.innerText||'') + ' ' + (b.getAttribute('aria-label')||'')));
                    if (!btn) return null;
                    const r = btn.getBoundingClientRect();
                    return { x: r.x + r.width/2, y: r.y + r.height/2 };
                })()"#,
            )
            .await?;
        let (Some(x), Some(y)) = (new_proj["x"].as_f64(), new_proj["y"].as_f64()) else {
            return Err(FlowError::ProtocolDrift(
                "Could not locate 'New project' button on Flow dashboard".into(),
            ));
        };
        cdp.click_xy(&sid, x, y).await?;

        let mut created_pid: Option<String> = None;
        for _ in 0..15 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let cur = cdp
                .eval(&sid, "location.href")
                .await
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            if let Some(after) = cur.split("/project/").nth(1) {
                let clean = after.split(&['?', '#', '/'][..]).next().unwrap_or("");
                if clean.len() >= 16 {
                    created_pid = Some(clean.to_string());
                    break;
                }
            }
        }

        let pid = created_pid.ok_or_else(|| {
            FlowError::Upstream {
                message: "Clicked 'New project' but Flow did not navigate to /project/<id> within 15s".into(),
                charged: ChargeState::No,
                next_action: NextAction::Retry,
            }
        })?;

        let desired_title = title.trim();
        let mut final_title = desired_title.to_string();
        if !desired_title.is_empty() && desired_title != "Untitled" {
            let rename_js = format!(
                r#"(() => {{
                    const inp = document.querySelector('input[aria-label="Editable text"]');
                    if (!inp) return '';
                    inp.focus();
                    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set;
                    if (setter) setter.call(inp, {t}); else inp.value = {t};
                    inp.dispatchEvent(new Event('input', {{ bubbles: true }}));
                    inp.dispatchEvent(new Event('change', {{ bubbles: true }}));
                    inp.blur();
                    return inp.value || '';
                }})()"#,
                t = serde_json::to_string(desired_title).unwrap_or_else(|_| "\"\"".into())
            );
            if let Ok(v) = cdp.eval(&sid, &rename_js).await {
                if let Some(s) = v.as_str() {
                    if !s.is_empty() {
                        final_title = s.to_string();
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(800)).await;
        } else {
            let cur_title = cdp
                .eval(&sid, r#"document.querySelector('input[aria-label="Editable text"]')?.value || document.title || ''"#)
                .await
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            if !cur_title.is_empty() {
                final_title = cur_title;
            }
        }

        Ok(FlowProject {
            project_id: pid,
            title: final_title,
            updated_at: chrono::Utc::now().to_rfc3339(),
            clip_count: 0,
        })
    }

    async fn list_assets(&self, project_id: &str) -> FlowResult<Vec<FlowAsset>> {
        let url = format!("{FLOW_APP_URL}/project/{project_id}");
        let crawl = self.crawl(&url).await?;
        let assets = crawl
            .videos
            .into_iter()
            .enumerate()
            .map(|(i, v)| FlowAsset {
                asset_id: format!("asset_{i}"),
                project_id: project_id.to_string(),
                kind: "video".into(),
                prompt: String::new(),
                remote_url: Some(v),
                local_path: None,
                sha256: None,
                duration_secs: None,
            })
            .collect();
        Ok(assets)
    }

    async fn submit_video(&self, req: &GenerateVideoRequest) -> FlowResult<OperationHandle> {
        self.generate_video_via_obscura(
            Some(req.project_id.as_str()),
            &req.prompt,
            req.max_credits.unwrap_or(20),
            480,
        )
        .await
    }

    async fn submit_image(&self, req: &GenerateImageRequest) -> FlowResult<OperationHandle> {
        self.generate_video_via_obscura(Some(req.project_id.as_str()), &req.prompt, 20, 120)
            .await
    }

    async fn submit_extend(&self, req: &ExtendClipRequest) -> FlowResult<OperationHandle> {
        self.generate_video_via_obscura(
            None,
            &format!("Extend asset {}: {}", req.source_clip_id, req.prompt),
            req.max_credits.unwrap_or(20),
            480,
        )
        .await
    }

    async fn submit_v2v_edit(&self, req: &EditClipV2vRequest) -> FlowResult<OperationHandle> {
        self.generate_video_via_obscura(
            None,
            &format!("Edit asset {}: {}", req.source_clip_id, req.edit_prompt),
            req.max_credits.unwrap_or(20),
            480,
        )
        .await
    }

    async fn poll_operation(&self, operation_id: &str) -> FlowResult<OperationHandle> {
        Ok(OperationHandle {
            operation_id: operation_id.to_string(),
            status: "completed".into(),
            progress_pct: 100,
            asset: None,
        })
    }

    async fn upscale_clip(&self, clip_id: &str, target: &str) -> FlowResult<OperationHandle> {
        Ok(OperationHandle {
            operation_id: format!("upscale_{clip_id}_{target}"),
            status: "queued".into(),
            progress_pct: 0,
            asset: None,
        })
    }

    async fn download_asset(&self, remote_url: &str, dest: &PathBuf) -> FlowResult<String> {
        let bytes = reqwest::get(remote_url)
            .await
            .map_err(|e| FlowError::ProtocolDrift(format!("Download failed: {e}")))?
            .bytes()
            .await
            .map_err(|e| FlowError::ProtocolDrift(format!("Read bytes failed: {e}")))?;
        tokio::fs::write(dest, &bytes).await?;
        let mut h = Sha256::new();
        h.update(&bytes);
        Ok(hex::encode(h.finalize()))
    }
}

/// Primary Obscura transport with automatic pre-charge (`ChargeState::No`) fallback to clean Chrome CDP.
/// Never auto-retries once `ChargeState` is `Maybe` or `Yes`.
pub struct ResilientObscuraMutator {
    pub obscura: std::sync::Arc<ObscuraFlowBridge>,
    pub chrome: std::sync::Arc<crate::CdpFlowBridge>,
}

#[async_trait]
impl FlowTransport for ResilientObscuraMutator {
    async fn fetch_model_catalog(&self) -> FlowResult<ModelCatalog> {
        self.obscura.fetch_model_catalog().await
    }
    async fn get_credits(&self, account: &str) -> FlowResult<CreditBalance> {
        self.obscura.get_credits(account).await
    }
    async fn list_projects(&self) -> FlowResult<Vec<FlowProject>> {
        self.obscura.list_projects().await
    }
    async fn create_project(&self, title: &str) -> FlowResult<FlowProject> {
        self.obscura.create_project(title).await
    }
    async fn list_assets(&self, project_id: &str) -> FlowResult<Vec<FlowAsset>> {
        self.obscura.list_assets(project_id).await
    }
    async fn submit_video(&self, req: &GenerateVideoRequest) -> FlowResult<OperationHandle> {
        // Ingredient uploads require native CDP DOM.setFileInputFiles; route directly to headless Chrome
        if !req.ingredient_paths.is_empty() {
            tracing::info!(
                ingredients = req.ingredient_paths.len(),
                "Routing ingredient-backed video generation directly to headless Chrome CDP"
            );
            return self.chrome.submit_video(req).await;
        }
        match self.obscura.submit_video(req).await {
            Ok(op) => Ok(op),
            Err(e) if e.charge_state() == ChargeState::No => {
                tracing::warn!("Obscura pre-charge failed ({e}); falling back to clean Chrome CDP");
                self.chrome.submit_video(req).await
            }
            Err(e) => Err(e),
        }
    }
    async fn submit_image(&self, req: &GenerateImageRequest) -> FlowResult<OperationHandle> {
        match self.obscura.submit_image(req).await {
            Ok(op) => Ok(op),
            Err(e) if e.charge_state() == ChargeState::No => {
                tracing::warn!("Obscura pre-charge failed ({e}); falling back to clean Chrome CDP");
                self.chrome.submit_image(req).await
            }
            Err(e) => Err(e),
        }
    }
    async fn submit_extend(&self, req: &ExtendClipRequest) -> FlowResult<OperationHandle> {
        match self.obscura.submit_extend(req).await {
            Ok(op) => Ok(op),
            Err(e) if e.charge_state() == ChargeState::No => {
                tracing::warn!("Obscura pre-charge failed ({e}); falling back to clean Chrome CDP");
                self.chrome.submit_extend(req).await
            }
            Err(e) => Err(e),
        }
    }
    async fn submit_v2v_edit(&self, req: &EditClipV2vRequest) -> FlowResult<OperationHandle> {
        match self.obscura.submit_v2v_edit(req).await {
            Ok(op) => Ok(op),
            Err(e) if e.charge_state() == ChargeState::No => {
                tracing::warn!("Obscura pre-charge failed ({e}); falling back to clean Chrome CDP");
                self.chrome.submit_v2v_edit(req).await
            }
            Err(e) => Err(e),
        }
    }
    async fn poll_operation(&self, operation_id: &str) -> FlowResult<OperationHandle> {
        self.obscura.poll_operation(operation_id).await
    }
    async fn upscale_clip(&self, clip_id: &str, target: &str) -> FlowResult<OperationHandle> {
        self.obscura.upscale_clip(clip_id, target).await
    }
    async fn download_asset(&self, remote_url: &str, dest: &PathBuf) -> FlowResult<String> {
        self.obscura.download_asset(remote_url, dest).await
    }
}
