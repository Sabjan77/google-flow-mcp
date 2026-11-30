use crate::jail::ProcessJail;
use crate::telemetry::probe_duration_secs;
use base64::Engine;
use flow_core::FlowResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CompareTakesResult {
    pub image_path: PathBuf,
    pub mime_type: String,
    pub base64_jpeg: String,
    pub bytes: usize,
}

/// Stacks 4 matched keyframes of Take A (top row) above Take B (bottom row) for visual A/B verification.
pub async fn compare_takes(
    take_a: &Path,
    take_b: &Path,
    out_jpeg: &Path,
) -> FlowResult<CompareTakesResult> {
    let jail = ProcessJail::default();
    let dur_a = probe_duration_secs(&jail, take_a).await?.max(0.5);
    let dur_b = probe_duration_secs(&jail, take_b).await?.max(0.5);
    let fps_a = 4.0 / dur_a;
    let fps_b = 4.0 / dur_b;

    if let Some(parent) = out_jpeg.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let filter = format!(
        "[0:v]fps={fps_a:.4},scale=320:-2:flags=lanczos,drawbox=x=4:y=4:w=90:h=22:color=black@0.75:t=fill,drawtext=text='TAKE A':x=10:y=8:fontsize=14:fontcolor=white,tile=4x1:padding=4:color=0x111827[top];[1:v]fps={fps_b:.4},scale=320:-2:flags=lanczos,drawbox=x=4:y=4:w=90:h=22:color=black@0.75:t=fill,drawtext=text='TAKE B':x=10:y=8:fontsize=14:fontcolor=0x10B981,tile=4x1:padding=4:color=0x111827[bot];[top][bot]vstack=inputs=2"
    );

    let args = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-i".into(),
        take_a.to_string_lossy().into_owned(),
        "-i".into(),
        take_b.to_string_lossy().into_owned(),
        "-filter_complex".into(),
        filter,
        "-frames:v".into(),
        "1".into(),
        "-q:v".into(),
        "4".into(),
        out_jpeg.to_string_lossy().into_owned(),
    ];
    jail.run("ffmpeg", &args).await?;

    let raw = tokio::fs::read(out_jpeg).await?;
    Ok(CompareTakesResult {
        image_path: out_jpeg.to_path_buf(),
        mime_type: "image/jpeg".into(),
        base64_jpeg: base64::engine::general_purpose::STANDARD.encode(&raw),
        bytes: raw.len(),
    })
}
