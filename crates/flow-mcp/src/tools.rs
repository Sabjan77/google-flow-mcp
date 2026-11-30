use flow_core::{
    CorrectionPlan, ModelCatalog, SpendPolicy, VisualDefect,
};
use flow_engine::{
    CdpBridgeConfig, CdpFlowBridge, FlowTransport, GenerateVideoRequest, HybridFlowEngine,
    JobManager, ObscuraConfig, ObscuraFlowBridge, ResilientObscuraMutator, WizHttpClient,
};
use flow_auth::{
    cookies::discover_firefox_cookie_dbs, harvest_firefox_cookies_from_db,
    load_active_account_cookies, sync_all_firefox_accounts, AccountRegistry, CookieJar,
};
use flow_vision::{
    analyze_video_telemetry, compare_takes, concat_clips, inspect_audio, inspect_frame_range,
    inspect_video_grid, trim_and_extract_frame, ContactSheetOptions, GridMode, LoupeCrop,
    LoupeOptions,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

/// Canonical 29-tool registry metadata (7 domains) exposed over MCP.
pub const TOOL_NAMES: &[&str] = &[
    // 1. Auth & Accounts (5)
    "auth_status",
    "auth_login",
    "auth_sync_firefox",
    "auth_switch_account",
    "get_credits",
    // 2. Discovery & Projects (5)
    "list_models",
    "list_projects",
    "create_project",
    "list_assets",
    "upload_media",
    // 3. Generation & Quote (5)
    "quote_generation",
    "generate_video",
    "generate_image",
    "extend_clip",
    "edit_clip_v2v",
    // 4. Visual Inspection (5)
    "inspect_video_grid",
    "inspect_frame_range",
    "analyze_video_telemetry",
    "inspect_audio",
    "compare_takes",
    // 5. Correction & Scenes (4)
    "command_correction",
    "trim_and_reextend",
    "assemble_scene",
    "upscale_clip",
    // 6. Jobs & System (2)
    "get_job",
    "cancel_job",
    // 7. Obscura Agent-Browser (3)
    "flow_snapshot",
    "flow_crawl",
    "flow_act",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOutput {
    pub json_text: Value,
    /// Optional inline base64 image (JPEG/PNG) returned as native MCP ImageContent
    pub inline_image: Option<(String, String)>,
    pub is_error: bool,
}

impl ToolOutput {
    pub fn ok(json_text: Value) -> Self {
        Self { json_text, inline_image: None, is_error: false }
    }
    pub fn ok_with_image(json_text: Value, mime: String, b64: String) -> Self {
        Self { json_text, inline_image: Some((mime, b64)), is_error: false }
    }
    pub fn err(json_text: Value) -> Self {
        Self { json_text, inline_image: None, is_error: true }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct QuoteArgs {
    pub model: String,
    pub duration_secs: u32,
    #[serde(default = "default_res")]
    pub resolution: String,
}
fn default_res() -> String { "720p".into() }

#[derive(Debug, Deserialize, JsonSchema)]
pub struct InspectGridArgs {
    pub video_path: PathBuf,
    #[serde(default = "default_3")]
    pub cols: u32,
    #[serde(default = "default_3")]
    pub rows: u32,
    #[serde(default)]
    pub scene_change: bool,
}
fn default_3() -> u32 { 3 }

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LoupeArgs {
    pub video_path: PathBuf,
    pub start_sec: f64,
    pub end_sec: f64,
    #[serde(default = "default_fps")]
    pub fps: f32,
    pub crop: Option<LoupeCrop>,
}
fn default_fps() -> f32 { 4.0 }

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CommandCorrectionArgs {
    pub clip_id: String,
    pub total_duration_secs: f64,
    pub defect: VisualDefect,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TrimExtendArgs {
    pub video_path: PathBuf,
    pub cut_at_sec: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CompareArgs {
    pub take_a_path: PathBuf,
    pub take_b_path: PathBuf,
}

pub struct FlowApp {
    pub state_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub downloads_dir: PathBuf,
    pub catalog: ModelCatalog,
    pub policy: SpendPolicy,
    pub transport: Arc<dyn FlowTransport>,
    pub obscura: Arc<ObscuraFlowBridge>,
    pub chrome: Arc<CdpFlowBridge>,
    pub jobs: JobManager,
    last_update_check_epoch: std::sync::atomic::AtomicU64,
    last_cookie_sync_epoch: std::sync::atomic::AtomicU64,
}

impl FlowApp {
    pub fn new(state_dir: PathBuf, policy: SpendPolicy) -> Self {
        let cache_dir = state_dir.join("cache");
        let downloads_dir = std::env::var("FLOW_DOWNLOADS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                if cfg!(windows) {
                    PathBuf::from(r"C:\downloads")
                } else {
                    state_dir.join("downloads")
                }
            });
        let _ = std::fs::create_dir_all(&cache_dir);
        let _ = std::fs::create_dir_all(&downloads_dir);
        let cookies = load_active_account_cookies(&state_dir)
            .map(|(_, jar)| jar)
            .ok()
            .or_else(|| {
                discover_firefox_cookie_dbs()
                    .into_iter()
                    .find_map(|db| harvest_firefox_cookies_from_db(&db).ok())
            })
            .unwrap_or_else(CookieJar::default);

        let reader: Arc<dyn FlowTransport> = Arc::new(
            WizHttpClient::new(cookies.clone()).expect("reqwest client init"),
        );
        let obscura_bin = if cfg!(windows) {
            state_dir.join("bin").join("obscura.exe")
        } else {
            state_dir.join("bin").join("obscura")
        };
        let obscura = Arc::new(ObscuraFlowBridge::new(ObscuraConfig {
            obscura_bin,
            storage_dir: state_dir.join("obscura-storage"),
            cache_dir: cache_dir.clone(),
            downloads_dir: downloads_dir.clone(),
            port: 9245,
            stealth: true,
            state_dir: Some(state_dir.clone()),
            firefox_cookies: Some(cookies.clone()),
        }));
        let chrome = Arc::new(CdpFlowBridge::new(CdpBridgeConfig {
            profile_dir: state_dir.join("cdp-profile"),
            cache_dir: cache_dir.clone(),
            downloads_dir: downloads_dir.clone(),
            port: 9246,
            state_dir: Some(state_dir.clone()),
            firefox_cookies: Some(cookies),
            ..Default::default()
        }));
        let mutator: Arc<dyn FlowTransport> = match std::env::var("FLOW_ENGINE").as_deref() {
            Ok("chrome") => chrome.clone(),
            Ok("obscura_only") => obscura.clone(),
            // Default (Option A): 100% headless hybrid (Obscura primary + invisible --headless=new Chrome fallback for reCAPTCHA)
            _ => Arc::new(ResilientObscuraMutator {
                obscura: obscura.clone(),
                chrome: chrome.clone(),
            }),
        };
        let transport: Arc<dyn FlowTransport> = Arc::new(HybridFlowEngine { reader, mutator });
        let catalog = ModelCatalog::default();
        let jobs = JobManager::new(transport.clone(), catalog.clone(), policy.clone());

        Self {
            state_dir,
            cache_dir,
            downloads_dir,
            catalog,
            policy,
            transport,
            obscura,
            chrome,
            jobs,
            last_update_check_epoch: std::sync::atomic::AtomicU64::new(0),
            last_cookie_sync_epoch: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Automatically syncs fresh Firefox cookies at most once every 10 minutes on any MCP call,
    /// eliminating the need to manually run `google-flow-obscura-mcp sync` in PowerShell.
    async fn maybe_auto_sync_firefox(&self) {
        use std::sync::atomic::Ordering;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let prev = self.last_cookie_sync_epoch.load(Ordering::Relaxed);
        if now.saturating_sub(prev) < 600 {
            return;
        }
        if self
            .last_cookie_sync_epoch
            .compare_exchange(prev, now, Ordering::SeqCst, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        if let Ok(res) = sync_all_firefox_accounts(&self.state_dir).await {
            tracing::info!(
                active = %res.active_account,
                synced = res.synced_accounts.len(),
                "Auto-synced Firefox cookies in background"
            );
        }
    }

    /// Triggers a non-blocking background Obscura release check at most once every 24h when MCP is called.
    fn maybe_trigger_obscura_update(&self) {
        use std::sync::atomic::Ordering;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let prev = self.last_update_check_epoch.load(Ordering::Relaxed);
        if now.saturating_sub(prev) < 86_400 {
            return;
        }
        if self
            .last_update_check_epoch
            .compare_exchange(prev, now, Ordering::SeqCst, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let script = self.state_dir.join("update-obscura.ps1");
        if script.is_file() {
            let _ = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File"])
                .arg(&script)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }

    pub async fn dispatch(&self, name: &str, args: Value) -> ToolOutput {
        self.maybe_trigger_obscura_update();
        if name != "auth_sync_firefox" {
            self.maybe_auto_sync_firefox().await;
        }
        match name {
            "auth_status" => match AccountRegistry::new(self.state_dir.clone()).and_then(|r| r.load()) {
                Ok(data) => ToolOutput::ok(json!({ "registry": data, "no_spend": self.policy.no_spend })),
                Err(e) => ToolOutput::err(json!(e.to_structured())),
            },
            "auth_login" => {
                let timeout_secs = args
                    .get("timeout_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(180);
                match self.chrome.interactive_login(timeout_secs).await {
                    Ok(label) => ToolOutput::ok(json!({
                        "status": "authenticated",
                        "direct_google_auth": true,
                        "label": label
                    })),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "auth_sync_firefox" => match sync_all_firefox_accounts(&self.state_dir).await {
                Ok(res) => ToolOutput::ok(json!(res)),
                Err(e) => ToolOutput::err(json!(e.to_structured())),
            },
            "auth_switch_account" => {
                let target = args["account"].as_str().unwrap_or("");
                match AccountRegistry::new(self.state_dir.clone()).and_then(|r| r.switch_account(target)) {
                    Ok(active) => ToolOutput::ok(json!({ "active_account": active })),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "get_credits" => {
                let acct = args["account"].as_str().unwrap_or("default");
                match self.transport.get_credits(acct).await {
                    Ok(bal) => ToolOutput::ok(json!(bal)),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "list_projects" => match self.obscura.list_projects().await {
                Ok(projects) => ToolOutput::ok(json!({
                    "count": projects.len(),
                    "projects": projects
                })),
                Err(e) => ToolOutput::err(json!(e.to_structured())),
            },
            "create_project" => {
                let title = args["title"].as_str().unwrap_or("Untitled");
                match self.obscura.create_project(title).await {
                    Ok(project) => ToolOutput::ok(json!(project)),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "list_assets" => {
                let pid = args["project_id"].as_str().unwrap_or("");
                match self.obscura.list_assets(pid).await {
                    Ok(assets) => ToolOutput::ok(json!({
                        "project_id": pid,
                        "count": assets.len(),
                        "assets": assets
                    })),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "upload_media" => {
                let pid = args["project_id"].as_str().unwrap_or("");
                let files: Vec<PathBuf> = args["file_paths"]
                    .as_array()
                    .map(|arr| arr.iter().filter_map(|v| v.as_str().map(PathBuf::from)).collect())
                    .unwrap_or_default();
                let attach_to_prompt = args
                    .get("attach_to_prompt")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                match self
                    .obscura
                    .upload_media_via_obscura(pid, &files, attach_to_prompt)
                    .await
                {
                    Ok(res) => ToolOutput::ok(res),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "list_models" => ToolOutput::ok(json!(self.catalog)),
            "quote_generation" => match serde_json::from_value::<QuoteArgs>(args) {
                Ok(q) => match self.catalog.quote(&q.model, q.duration_secs, &q.resolution) {
                    Ok(quote) => ToolOutput::ok(json!(quote)),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                },
                Err(e) => ToolOutput::err(json!({ "error": format!("Invalid args: {e}") })),
            },
            "generate_video" => {
                let wait = args.get("wait").and_then(|v| v.as_bool()).unwrap_or(false);
                match serde_json::from_value::<GenerateVideoRequest>(args) {
                    Ok(req) => {
                        let res = if wait {
                            self.jobs.submit_video_guarded(&req, None).await
                        } else {
                            self.jobs.submit_video_async(req, None).await
                        };
                        match res {
                            Ok(job) => ToolOutput::ok(json!({
                                "job": job,
                                "async": !wait,
                                "poll_tool": "get_job",
                                "poll_hint": if wait { "Completed synchronously." } else { "Job started asynchronously; call get_job with job_id until status is completed or failed." }
                            })),
                            Err(e) => ToolOutput::err(json!(e.to_structured())),
                        }
                    }
                    Err(e) => ToolOutput::err(json!({ "error": format!("Invalid args: {e}") })),
                }
            }
            "inspect_video_grid" => match serde_json::from_value::<InspectGridArgs>(args) {
                Ok(req) => {
                    let out = self.cache_dir.join("contact_sheet.jpg");
                    let opts = ContactSheetOptions {
                        cols: req.cols,
                        rows: req.rows,
                        mode: if req.scene_change { GridMode::SceneChange } else { GridMode::EvenInterval },
                        ..Default::default()
                    };
                    match inspect_video_grid(&req.video_path, &out, &opts).await {
                        Ok(res) => ToolOutput::ok_with_image(
                            json!({
                                "image_path": res.image_path,
                                "bytes": res.bytes,
                                "duration_secs": res.duration_secs,
                                "tiles": res.tiles
                            }),
                            res.mime_type,
                            res.base64_jpeg,
                        ),
                        Err(e) => ToolOutput::err(json!(e.to_structured())),
                    }
                }
                Err(e) => ToolOutput::err(json!({ "error": format!("Invalid args: {e}") })),
            },
            "inspect_frame_range" => match serde_json::from_value::<LoupeArgs>(args) {
                Ok(req) => {
                    let out = self.cache_dir.join("loupe.jpg");
                    let opts = LoupeOptions {
                        start_sec: req.start_sec,
                        end_sec: req.end_sec,
                        fps: req.fps,
                        crop: req.crop,
                    };
                    match inspect_frame_range(&req.video_path, &out, &opts).await {
                        Ok(res) => ToolOutput::ok_with_image(
                            json!({ "image_path": res.image_path, "window_secs": res.window_secs, "bytes": res.bytes }),
                            res.mime_type,
                            res.base64_jpeg,
                        ),
                        Err(e) => ToolOutput::err(json!(e.to_structured())),
                    }
                }
                Err(e) => ToolOutput::err(json!({ "error": format!("Invalid args: {e}") })),
            },
            "analyze_video_telemetry" => {
                let p = PathBuf::from(args["video_path"].as_str().unwrap_or(""));
                match analyze_video_telemetry(&p).await {
                    Ok(t) => ToolOutput::ok(json!(t)),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "inspect_audio" => {
                let p = PathBuf::from(args["video_path"].as_str().unwrap_or(""));
                let model = args["whisper_model"].as_str().map(PathBuf::from);
                let out = self.cache_dir.join("spectrogram.png");
                match inspect_audio(&p, &out, model.as_deref()).await {
                    Ok(res) => ToolOutput::ok_with_image(
                        json!({ "spectrogram_path": res.spectrogram_path, "transcript": res.transcript }),
                        res.mime_type,
                        res.base64_png,
                    ),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "compare_takes" => match serde_json::from_value::<CompareArgs>(args) {
                Ok(req) => {
                    let out = self.cache_dir.join("ab_compare.jpg");
                    match compare_takes(&req.take_a_path, &req.take_b_path, &out).await {
                        Ok(res) => ToolOutput::ok_with_image(
                            json!({ "image_path": res.image_path, "bytes": res.bytes }),
                            res.mime_type,
                            res.base64_jpeg,
                        ),
                        Err(e) => ToolOutput::err(json!(e.to_structured())),
                    }
                }
                Err(e) => ToolOutput::err(json!({ "error": format!("Invalid args: {e}") })),
            },
            "command_correction" => match serde_json::from_value::<CommandCorrectionArgs>(args) {
                Ok(req) => {
                    let plan = CorrectionPlan::formulate(&req.clip_id, req.total_duration_secs, &req.defect);
                    ToolOutput::ok(json!(plan))
                }
                Err(e) => ToolOutput::err(json!({ "error": format!("Invalid args: {e}") })),
            },
            "trim_and_reextend" => match serde_json::from_value::<TrimExtendArgs>(args) {
                Ok(req) => match trim_and_extract_frame(&req.video_path, req.cut_at_sec, &self.cache_dir.join("handoff")).await {
                    Ok(res) => ToolOutput::ok(json!(res)),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                },
                Err(e) => ToolOutput::err(json!({ "error": format!("Invalid args: {e}") })),
            },
            "assemble_scene" => {
                let clips: Vec<PathBuf> = args["clip_paths"]
                    .as_array()
                    .map(|arr| arr.iter().filter_map(|v| v.as_str().map(PathBuf::from)).collect())
                    .unwrap_or_default();
                let raw_out = PathBuf::from(args["output_path"].as_str().unwrap_or("scene.mp4"));
                let out = if raw_out.is_absolute() {
                    raw_out
                } else {
                    let _ = std::fs::create_dir_all(&self.downloads_dir);
                    self.downloads_dir.join(raw_out)
                };
                match concat_clips(&clips, &out).await {
                    Ok(path) => ToolOutput::ok(json!({ "assembled_path": path })),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "get_job" => {
                let id = args["job_id"].as_str().unwrap_or("");
                match self.jobs.get_job(id).await {
                    Some(j) => ToolOutput::ok(json!(j)),
                    None => ToolOutput::err(json!({ "error": format!("Unknown job_id: {id}") })),
                }
            }
            "cancel_job" => {
                let id = args["job_id"].as_str().unwrap_or("");
                match self.jobs.cancel_job(id).await {
                    Ok(j) => ToolOutput::ok(json!(j)),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "flow_snapshot" => {
                let url = args["url"].as_str();
                let shot = args["screenshot"].as_bool().unwrap_or(true);
                match self.obscura.snapshot(url, shot).await {
                    Ok(snap) => ToolOutput::ok(json!(snap)),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "flow_crawl" => {
                let url = args["url"].as_str().unwrap_or("https://flow.google.com");
                match self.obscura.crawl(url).await {
                    Ok(res) => ToolOutput::ok(json!(res)),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            "flow_act" => {
                let url = args["url"].as_str();
                let action = args["action"].as_str().unwrap_or("snapshot");
                let target = args["target"].as_str();
                let value = args["value"].as_str();
                let max_credits = args["max_credits"]
                    .as_u64()
                    .map(|v| v as u32)
                    .unwrap_or(self.policy.default_max_credits);
                match self.obscura.act(url, action, target, value, max_credits).await {
                    Ok(res) => ToolOutput::ok(json!(res)),
                    Err(e) => ToolOutput::err(json!(e.to_structured())),
                }
            }
            other => ToolOutput::err(json!({
                "error": format!("Tool `{other}` is wired in transport registry; complete live CDP login to invoke.")
            })),
        }
    }
}
