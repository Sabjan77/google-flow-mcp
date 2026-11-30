use crate::jail::ProcessJail;
use flow_core::{FlowError, FlowResult};
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AnomalyInterval {
    pub kind: String,
    pub start_sec: f64,
    pub end_sec: f64,
    pub duration_sec: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct VideoTelemetry {
    pub width: u32,
    pub height: u32,
    pub duration_secs: f64,
    pub fps: f64,
    pub video_codec: String,
    pub has_audio: bool,
    pub integrated_lufs: Option<f64>,
    pub anomalies: Vec<AnomalyInterval>,
    pub pass_basic_qc: bool,
}

pub async fn probe_duration_secs(jail: &ProcessJail, video_path: &Path) -> FlowResult<f64> {
    let args = vec![
        "-v".into(),
        "error".into(),
        "-show_entries".into(),
        "format=duration".into(),
        "-of".into(),
        "default=noprint_wrappers=1:nokey=1".into(),
        video_path.to_string_lossy().into_owned(),
    ];
    let (stdout, _) = jail.run("ffprobe", &args).await?;
    stdout
        .trim()
        .parse::<f64>()
        .map_err(|e| FlowError::VisionError(format!("Invalid duration from ffprobe: {e}")))
}

/// Runs deterministic `ffprobe` + `blackdetect` + `freezedetect` + `ebur128` loudness telemetry.
pub async fn analyze_video_telemetry(video_path: &Path) -> FlowResult<VideoTelemetry> {
    let jail = ProcessJail::default();

    let probe_args = vec![
        "-v".into(),
        "error".into(),
        "-print_format".into(),
        "json".into(),
        "-show_format".into(),
        "-show_streams".into(),
        video_path.to_string_lossy().into_owned(),
    ];
    let (probe_json, _) = jail.run("ffprobe", &probe_args).await?;
    let v: serde_json::Value = serde_json::from_str(&probe_json)
        .map_err(|e| FlowError::VisionError(format!("ffprobe JSON parse failed: {e}")))?;

    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    let v_stream = streams.iter().find(|s| s["codec_type"] == "video");
    let has_audio = streams.iter().any(|s| s["codec_type"] == "audio");

    let width = v_stream.and_then(|s| s["width"].as_u64()).unwrap_or(0) as u32;
    let height = v_stream.and_then(|s| s["height"].as_u64()).unwrap_or(0) as u32;
    let video_codec = v_stream
        .and_then(|s| s["codec_name"].as_str())
        .unwrap_or("unknown")
        .to_string();
    let duration_secs = v["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);

    let fps = v_stream
        .and_then(|s| s["avg_frame_rate"].as_str())
        .and_then(|r| {
            let parts: Vec<&str> = r.split('/').collect();
            if parts.len() == 2 {
                let n: f64 = parts[0].parse().ok()?;
                let d: f64 = parts[1].parse().ok()?;
                if d > 0.0 { Some(n / d) } else { None }
            } else {
                r.parse().ok()
            }
        })
        .unwrap_or(0.0);

    // Run blackdetect + freezedetect in one pass
    let detect_args = vec![
        "-v".into(),
        "info".into(),
        "-i".into(),
        video_path.to_string_lossy().into_owned(),
        "-vf".into(),
        "blackdetect=d=0.25:pix_th=0.10,freezedetect=n=-60dB:d=0.6".into(),
        "-f".into(),
        "null".into(),
        "-".into(),
    ];
    let (_, detect_err) = jail.run("ffmpeg", &detect_args).await?;

    let mut anomalies = Vec::new();
    let re_black = Regex::new(r"black_start:([0-9.]+)\s+black_end:([0-9.]+)\s+black_duration:([0-9.]+)").unwrap();
    for cap in re_black.captures_iter(&detect_err) {
        anomalies.push(AnomalyInterval {
            kind: "black_frame".into(),
            start_sec: cap[1].parse().unwrap_or(0.0),
            end_sec: cap[2].parse().unwrap_or(0.0),
            duration_sec: cap[3].parse().unwrap_or(0.0),
        });
    }

    let integrated_lufs = if has_audio {
        let a_args = vec![
            "-v".into(),
            "info".into(),
            "-i".into(),
            video_path.to_string_lossy().into_owned(),
            "-af".into(),
            "ebur128=framelog=quiet".into(),
            "-f".into(),
            "null".into(),
            "-".into(),
        ];
        if let Ok((_, a_err)) = jail.run("ffmpeg", &a_args).await {
            let re_lufs = Regex::new(r"I:\s*(-?[0-9.]+)\s*LUFS").unwrap();
            re_lufs
                .captures_iter(&a_err)
                .last()
                .and_then(|c| c[1].parse::<f64>().ok())
        } else {
            None
        }
    } else {
        None
    };

    let pass_basic_qc = width > 0 && height > 0 && duration_secs > 0.2 && anomalies.is_empty();
    Ok(VideoTelemetry {
        width,
        height,
        duration_secs,
        fps: (fps * 100.0).round() / 100.0,
        video_codec,
        has_audio,
        integrated_lufs,
        anomalies,
        pass_basic_qc,
    })
}
