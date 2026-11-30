use crate::jail::ProcessJail;
use base64::Engine;
use flow_core::FlowResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AudioInspectionResult {
    pub spectrogram_path: PathBuf,
    pub mime_type: String,
    pub base64_png: String,
    pub transcript: Option<String>,
}

/// Renders an audio spectrogram PNG and optionally transcribes dialogue via local `whisper-cli`.
pub async fn inspect_audio(
    video_path: &Path,
    out_png: &Path,
    whisper_model: Option<&Path>,
) -> FlowResult<AudioInspectionResult> {
    let jail = ProcessJail::default();
    if let Some(parent) = out_png.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let args = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-i".into(),
        video_path.to_string_lossy().into_owned(),
        "-lavfi".into(),
        "showspectrumpic=s=1024x320:legend=1:color=intensity".into(),
        out_png.to_string_lossy().into_owned(),
    ];
    jail.run("ffmpeg", &args).await?;
    let raw = tokio::fs::read(out_png).await?;

    let mut transcript = None;
    if let Some(model_path) = whisper_model {
        let wav = out_png.with_extension("wav");
        let wav_args = vec![
            "-y".into(),
            "-v".into(),
            "error".into(),
            "-i".into(),
            video_path.to_string_lossy().into_owned(),
            "-ar".into(),
            "16000".into(),
            "-ac".into(),
            "1".into(),
            wav.to_string_lossy().into_owned(),
        ];
        if jail.run("ffmpeg", &wav_args).await.is_ok() {
            let w_args = vec![
                "-m".into(),
                model_path.to_string_lossy().into_owned(),
                "-f".into(),
                wav.to_string_lossy().into_owned(),
                "-nt".into(),
            ];
            if let Ok((txt, _)) = jail.run("whisper-cli", &w_args).await {
                transcript = Some(txt.trim().to_string());
            }
        }
    }

    Ok(AudioInspectionResult {
        spectrogram_path: out_png.to_path_buf(),
        mime_type: "image/png".into(),
        base64_png: base64::engine::general_purpose::STANDARD.encode(&raw),
        transcript,
    })
}
