use async_trait::async_trait;
use flow_core::{AspectRatio, FlowResult, ModelCatalog};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CreditBalance {
    pub account: String,
    pub remaining_credits: u32,
    pub daily_free_remaining: Option<u32>,
    pub tier: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FlowProject {
    pub project_id: String,
    pub title: String,
    pub clip_count: u32,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FlowAsset {
    pub asset_id: String,
    pub project_id: String,
    pub kind: String,
    pub prompt: String,
    pub remote_url: Option<String>,
    pub local_path: Option<PathBuf>,
    pub sha256: Option<String>,
    pub duration_secs: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GenerateVideoRequest {
    pub project_id: String,
    pub prompt: String,
    pub model: String,
    pub duration_secs: u32,
    pub aspect_ratio: AspectRatio,
    pub start_frame_path: Option<PathBuf>,
    pub end_frame_path: Option<PathBuf>,
    pub ingredient_paths: Vec<PathBuf>,
    pub camera_move: Option<String>,
    pub seed: Option<u64>,
    pub max_credits: Option<u32>,
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GenerateImageRequest {
    pub project_id: String,
    pub prompt: String,
    pub model: String,
    pub aspect_ratio: AspectRatio,
    pub reference_paths: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExtendClipRequest {
    pub project_id: String,
    pub source_clip_id: String,
    pub handoff_frame_path: PathBuf,
    pub prompt: String,
    pub model: String,
    pub duration_secs: u32,
    pub max_credits: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EditClipV2vRequest {
    pub project_id: String,
    pub source_clip_id: String,
    pub edit_prompt: String,
    pub reference_paths: Vec<PathBuf>,
    pub max_credits: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AssembleSceneRequest {
    pub project_id: String,
    pub clip_ids: Vec<String>,
    pub output_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OperationHandle {
    pub operation_id: String,
    pub status: String,
    pub progress_pct: u8,
    pub asset: Option<FlowAsset>,
}

/// Swappable transport boundary isolating Google Flow's web internals from core logic & MCP tools.
#[async_trait]
pub trait FlowTransport: Send + Sync {
    async fn fetch_model_catalog(&self) -> FlowResult<ModelCatalog>;
    async fn get_credits(&self, account: &str) -> FlowResult<CreditBalance>;
    async fn list_projects(&self) -> FlowResult<Vec<FlowProject>>;
    async fn create_project(&self, title: &str) -> FlowResult<FlowProject>;
    async fn list_assets(&self, project_id: &str) -> FlowResult<Vec<FlowAsset>>;
    async fn submit_video(&self, req: &GenerateVideoRequest) -> FlowResult<OperationHandle>;
    async fn submit_image(&self, req: &GenerateImageRequest) -> FlowResult<OperationHandle>;
    async fn submit_extend(&self, req: &ExtendClipRequest) -> FlowResult<OperationHandle>;
    async fn submit_v2v_edit(&self, req: &EditClipV2vRequest) -> FlowResult<OperationHandle>;
    async fn poll_operation(&self, operation_id: &str) -> FlowResult<OperationHandle>;
    async fn upscale_clip(&self, clip_id: &str, target: &str) -> FlowResult<OperationHandle>;
    async fn download_asset(&self, remote_url: &str, dest: &PathBuf) -> FlowResult<String>;
}

/// Dual-path coordinator: routes read/poll/download to fast HTTP/2 WIZ and mutations to CDP bridge.
pub struct HybridFlowEngine {
    pub reader: Arc<dyn FlowTransport>,
    pub mutator: Arc<dyn FlowTransport>,
}

#[async_trait]
impl FlowTransport for HybridFlowEngine {
    async fn fetch_model_catalog(&self) -> FlowResult<ModelCatalog> {
        self.reader.fetch_model_catalog().await
    }
    async fn get_credits(&self, account: &str) -> FlowResult<CreditBalance> {
        self.reader.get_credits(account).await
    }
    async fn list_projects(&self) -> FlowResult<Vec<FlowProject>> {
        self.reader.list_projects().await
    }
    async fn create_project(&self, title: &str) -> FlowResult<FlowProject> {
        self.mutator.create_project(title).await
    }
    async fn list_assets(&self, project_id: &str) -> FlowResult<Vec<FlowAsset>> {
        self.reader.list_assets(project_id).await
    }
    async fn submit_video(&self, req: &GenerateVideoRequest) -> FlowResult<OperationHandle> {
        self.mutator.submit_video(req).await
    }
    async fn submit_image(&self, req: &GenerateImageRequest) -> FlowResult<OperationHandle> {
        self.mutator.submit_image(req).await
    }
    async fn submit_extend(&self, req: &ExtendClipRequest) -> FlowResult<OperationHandle> {
        self.mutator.submit_extend(req).await
    }
    async fn submit_v2v_edit(&self, req: &EditClipV2vRequest) -> FlowResult<OperationHandle> {
        self.mutator.submit_v2v_edit(req).await
    }
    async fn poll_operation(&self, operation_id: &str) -> FlowResult<OperationHandle> {
        self.reader.poll_operation(operation_id).await
    }
    async fn upscale_clip(&self, clip_id: &str, target: &str) -> FlowResult<OperationHandle> {
        self.mutator.upscale_clip(clip_id, target).await
    }
    async fn download_asset(&self, remote_url: &str, dest: &PathBuf) -> FlowResult<String> {
        self.reader.download_asset(remote_url, dest).await
    }
}
