use crate::jail::ProcessJail;
use crate::telemetry::probe_duration_secs;
use base64::Engine;
use flow_core::{FlowError, FlowResult};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GridMode {
    EvenInterval,
    SceneChange,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContactSheetOptions {
    pub cols: u32,
    pub rows: u32,
    pub tile_width: u32,
    pub mode: GridMode,
    pub scene_threshold: f32,
}

impl Default for ContactSheetOptions {
    fn default() -> Self {
        Self {
            cols: 3,
            rows: 3,
            tile_width: 426, // 3 * 426 = 1278px wide (~110 KB JPEG)
            mode: GridMode::EvenInterval,
            scene_threshold: 0.25,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TileStamp {
    pub tile_id: String,
    pub timestamp_secs: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContactSheetResult {
    pub image_path: PathBuf,
    pub mime_type: String,
    pub base64_jpeg: String,
    pub bytes: usize,
    pub duration_secs: f64,
    pub tiles: Vec<TileStamp>,
}

/// Generates a stamped NxM JPEG contact sheet with exact timestamp badges for low-token MCP vision.
pub async fn inspect_video_grid(
    video_path: &Path,
    out_jpeg: &Path,
    opts: &ContactSheetOptions,
) -> FlowResult<ContactSheetResult> {
    let jail = ProcessJail::default();
    let duration = probe_duration_secs(&jail, video_path).await?;
    let total_tiles = (opts.cols * opts.rows).max(1);
    let target_fps = (total_tiles as f64 / duration.max(0.5)).max(0.1);

    let select_expr = match opts.mode {
        GridMode::EvenInterval => format!("fps={target_fps:.4}"),
        GridMode::SceneChange => format!("select='gt(scene,{:.2})+eq(n,0)'", opts.scene_threshold),
    };

    // Stamp live timestamp onto each frame before tiling into cols x rows
    let vf = format!(
        r"{select_expr},scale={w}:-2:flags=lanczos,drawbox=x=6:y=6:w=138:h=26:color=black@0.72:t=fill,drawtext=text='%{{pts\:hms}}':x=12:y=11:fontsize=16:fontcolor=white,tile={c}x{r}:padding=4:margin=4:color=0x111827",
        w = opts.tile_width,
        c = opts.cols,
        r = opts.rows
    );

    if let Some(parent) = out_jpeg.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let args = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-i".into(),
        video_path.to_string_lossy().into_owned(),
        "-vf".into(),
        vf,
        "-frames:v".into(),
        "1".into(),
        "-q:v".into(),
        "4".into(),
        out_jpeg.to_string_lossy().into_owned(),
    ];
    jail.run("ffmpeg", &args).await?;

    let raw = tokio::fs::read(out_jpeg)
        .await
        .map_err(|e| FlowError::VisionError(format!("Reading contact sheet failed: {e}")))?;

    let mut tiles = Vec::with_capacity(total_tiles as usize);
    let step = duration / total_tiles as f64;
    for idx in 0..total_tiles {
        let r = (idx / opts.cols) + 1;
        let c = (idx % opts.cols) + 1;
        tiles.push(TileStamp {
            tile_id: format!("R{r}C{c}"),
            timestamp_secs: ((idx as f64 + 0.5) * step * 100.0).round() / 100.0,
        });
    }

    Ok(ContactSheetResult {
        image_path: out_jpeg.to_path_buf(),
        mime_type: "image/jpeg".into(),
        base64_jpeg: base64::engine::general_purpose::STANDARD.encode(&raw),
        bytes: raw.len(),
        duration_secs: duration,
        tiles,
    })
}
