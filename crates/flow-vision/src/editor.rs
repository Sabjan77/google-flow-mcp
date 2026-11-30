use crate::jail::ProcessJail;
use flow_core::FlowResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TrimHandoffResult {
    pub prefix_clip_path: PathBuf,
    pub handoff_frame_png: PathBuf,
    pub cut_at_sec: f64,
}

/// Slices clean prefix `[0..cut_at_sec]` and extracts the exact last clean frame as PNG for Flow Extend.
pub async fn trim_and_extract_frame(
    video_path: &Path,
    cut_at_sec: f64,
    out_dir: &Path,
) -> FlowResult<TrimHandoffResult> {
    let jail = ProcessJail::default();
    tokio::fs::create_dir_all(out_dir).await?;

    let prefix = out_dir.join("clean_prefix.mp4");
    let frame = out_dir.join("handoff_frame.png");

    let trim_args = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-i".into(),
        video_path.to_string_lossy().into_owned(),
        "-t".into(),
        format!("{cut_at_sec:.3}"),
        "-c:v".into(),
        "libx264".into(),
        "-crf".into(),
        "18".into(),
        "-c:a".into(),
        "aac".into(),
        prefix.to_string_lossy().into_owned(),
    ];
    jail.run("ffmpeg", &trim_args).await?;

    let frame_args = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-ss".into(),
        format!("{:.3}", (cut_at_sec - 0.04).max(0.0)),
        "-i".into(),
        video_path.to_string_lossy().into_owned(),
        "-frames:v".into(),
        "1".into(),
        frame.to_string_lossy().into_owned(),
    ];
    jail.run("ffmpeg", &frame_args).await?;

    Ok(TrimHandoffResult {
        prefix_clip_path: prefix,
        handoff_frame_png: frame,
        cut_at_sec,
    })
}

/// Concatenates ordered clips locally via `ffmpeg` concat demuxer.
pub async fn concat_clips(clips: &[PathBuf], output_mp4: &Path) -> FlowResult<PathBuf> {
    let jail = ProcessJail::default();
    let list_file = output_mp4.with_extension("concat.txt");
    let body = clips
        .iter()
        .map(|p| format!("file '{}'", p.to_string_lossy().replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join("\n");
    tokio::fs::write(&list_file, body).await?;

    let args = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-f".into(),
        "concat".into(),
        "-safe".into(),
        "0".into(),
        "-i".into(),
        list_file.to_string_lossy().into_owned(),
        "-c".into(),
        "copy".into(),
        output_mp4.to_string_lossy().into_owned(),
    ];
    jail.run("ffmpeg", &args).await?;
    Ok(output_mp4.to_path_buf())
}
