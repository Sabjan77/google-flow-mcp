use crate::jail::ProcessJail;
use base64::Engine;
use flow_core::FlowResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LoupeCrop {
    /// Normalized [0.0..1.0] region of interest
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LoupeOptions {
    pub start_sec: f64,
    pub end_sec: f64,
    pub fps: f32,
    pub crop: Option<LoupeCrop>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LoupeResult {
    pub image_path: PathBuf,
    pub mime_type: String,
    pub base64_jpeg: String,
    pub bytes: usize,
    pub window_secs: (f64, f64),
}

/// Extracts a high-FPS zoomed 2x2 loupe strip over a narrow time window `[start_sec..end_sec]`.
pub async fn inspect_frame_range(
    video_path: &Path,
    out_jpeg: &Path,
    opts: &LoupeOptions,
) -> FlowResult<LoupeResult> {
    let jail = ProcessJail::default();
    let span = (opts.end_sec - opts.start_sec).max(0.25);

    let crop_filter = match &opts.crop {
        Some(c) => format!(
            "crop=iw*{:.4}:ih*{:.4}:iw*{:.4}:ih*{:.4},",
            c.w.clamp(0.05, 1.0),
            c.h.clamp(0.05, 1.0),
            c.x.clamp(0.0, 0.95),
            c.y.clamp(0.0, 0.95)
        ),
        None => String::new(),
    };

    let vf = format!(
        r"fps={fps:.2},{crop_filter}scale=640:-2:flags=lanczos,drawbox=x=6:y=6:w=148:h=26:color=black@0.75:t=fill,drawtext=text='%{{pts\:hms}}':x=12:y=11:fontsize=16:fontcolor=white,tile=2x2:padding=4:margin=4:color=0x111827",
        fps = opts.fps.clamp(1.0, 12.0)
    );

    if let Some(parent) = out_jpeg.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let args = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-ss".into(),
        format!("{:.3}", opts.start_sec.max(0.0)),
        "-t".into(),
        format!("{span:.3}"),
        "-i".into(),
        video_path.to_string_lossy().into_owned(),
        "-vf".into(),
        vf,
        "-frames:v".into(),
        "1".into(),
        "-q:v".into(),
        "3".into(),
        out_jpeg.to_string_lossy().into_owned(),
    ];
    jail.run("ffmpeg", &args).await?;

    let raw = tokio::fs::read(out_jpeg).await?;
    Ok(LoupeResult {
        image_path: out_jpeg.to_path_buf(),
        mime_type: "image/jpeg".into(),
        base64_jpeg: base64::engine::general_purpose::STANDARD.encode(&raw),
        bytes: raw.len(),
        window_secs: (opts.start_sec, opts.end_sec),
    })
}
