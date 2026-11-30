use flow_vision::{
    analyze_video_telemetry, compare_takes, inspect_frame_range, inspect_video_grid,
    trim_and_extract_frame, ContactSheetOptions, LoupeOptions, ProcessJail,
};
use tempfile::TempDir;

async fn make_synthetic_mp4(path: &std::path::Path, color: &str) {
    let jail = ProcessJail::default();
    let args = vec![
        "-y".into(), "-v".into(), "error".into(),
        "-f".into(), "lavfi".into(), "-i".into(), format!("testsrc=duration=6:size=640x360:rate=24,hue=s={color}"),
        "-f".into(), "lavfi".into(), "-i".into(), "sine=frequency=440:duration=6".into(),
        "-c:v".into(), "libx264".into(), "-pix_fmt".into(), "yuv420p".into(),
        "-c:a".into(), "aac".into(),
        path.to_string_lossy().into_owned(),
    ];
    jail.run("ffmpeg", &args).await.unwrap();
}

#[tokio::test]
async fn end_to_end_contact_sheet_loupe_telemetry_compare_and_trim() {
    let tmp = TempDir::new().unwrap();
    let a = tmp.path().join("take_a.mp4");
    let b = tmp.path().join("take_b.mp4");
    make_synthetic_mp4(&a, "1").await;
    make_synthetic_mp4(&b, "0").await;

    let grid = inspect_video_grid(&a, &tmp.path().join("grid.jpg"), &ContactSheetOptions::default()).await.unwrap();
    assert!(grid.bytes > 2_000 && grid.bytes < 300_000);
    assert_eq!(grid.tiles.len(), 9);

    let loupe = inspect_frame_range(&a, &tmp.path().join("loupe.jpg"), &LoupeOptions {
        start_sec: 2.0, end_sec: 3.5, fps: 4.0, crop: None,
    }).await.unwrap();
    assert!(loupe.bytes > 2_000);

    let tel = analyze_video_telemetry(&a).await.unwrap();
    assert!(tel.pass_basic_qc);
    assert!(tel.has_audio);

    let cmp = compare_takes(&a, &b, &tmp.path().join("ab.jpg")).await.unwrap();
    assert!(cmp.bytes > 2_000);

    let handoff = trim_and_extract_frame(&a, 3.5, &tmp.path().join("cut")).await.unwrap();
    assert!(handoff.prefix_clip_path.exists());
    assert!(handoff.handoff_frame_png.exists());
}
