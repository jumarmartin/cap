use cap_export::{
    ExporterBase,
    mov::MovExportSettings,
    mp4::{ExportCompression, Mp4ExportSettings, turbo::TurboOptions},
};
use cap_project::{ProjectConfiguration, XY};
use std::{fs, path::Path, process::Command};

fn create_project(path: &Path) {
    fs::create_dir_all(path).unwrap();
    let video = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x64:rate=10:duration=2",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-threads",
            "1",
        ])
        .arg(path.join("display.mp4"))
        .output()
        .unwrap();
    assert!(
        video.status.success(),
        "{}",
        String::from_utf8_lossy(&video.stderr)
    );
    fs::write(
        path.join("recording-meta.json"),
        serde_json::to_vec(&serde_json::json!({
            "pretty_name": "Chapters",
            "display": { "path": "display.mp4", "fps": 10 }
        }))
        .unwrap(),
    )
    .unwrap();
}

fn config() -> ProjectConfiguration {
    serde_json::from_value(serde_json::json!({
        "markers": [
            { "id": "b", "recordingSegment": 0, "time": 1.2, "label": "Demo; part = 2" },
            { "id": "a", "recordingSegment": 0, "time": 0.0, "label": "" }
        ]
    }))
    .unwrap()
}

fn mp4_settings() -> Mp4ExportSettings {
    Mp4ExportSettings {
        fps: 10,
        resolution_base: XY::new(64, 64),
        compression: ExportCompression::Maximum,
        custom_bpp: None,
        force_ffmpeg_decoder: false,
        optimize_filesize: false,
    }
}

fn mov_settings() -> MovExportSettings {
    MovExportSettings {
        fps: 10,
        resolution_base: XY::new(64, 64),
        cursor_only: false,
    }
}

fn probed_chapters(path: &Path) -> Vec<(String, String, String)> {
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-show_chapters", "-of", "json"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    parsed["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| {
            (
                chapter["start_time"].as_str().unwrap().to_string(),
                chapter["end_time"].as_str().unwrap().to_string(),
                chapter["tags"]["title"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect()
}

fn expected() -> Vec<(String, String, String)> {
    vec![
        ("0.000000".into(), "1.200000".into(), "Chapter 1".into()),
        (
            "1.200000".into(),
            "2.000000".into(),
            "Demo; part = 2".into(),
        ),
    ]
}

async fn build(project: &Path, output: &Path, chapters: bool) -> ExporterBase {
    Box::pin(
        ExporterBase::builder(project.to_path_buf())
            .with_config(config())
            .with_output_path(output.to_path_buf())
            .with_chapters(chapters)
            .build(),
    )
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires ffmpeg and a wgpu adapter"]
async fn mp4_export_carries_marker_chapters() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project.cap");
    create_project(&project);
    let output = directory.path().join("export.mp4");
    let base = build(&project, &output, true).await;
    assert_eq!(base.container_chapter_count(), 2);
    let path = Box::pin(mp4_settings().export(base, |_| true))
        .await
        .unwrap();
    assert_eq!(probed_chapters(&path), expected());
}

#[tokio::test]
#[ignore = "requires ffmpeg and a wgpu adapter"]
async fn turbo_mp4_export_carries_marker_chapters() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project.cap");
    create_project(&project);
    let output = directory.path().join("export.mp4");
    let base = Box::pin(
        ExporterBase::builder(project)
            .with_config(config())
            .with_output_path(output)
            .with_chapters(true)
            .build_for_mp4(Default::default()),
    )
    .await
    .unwrap();
    let path = Box::pin(mp4_settings().export_prepared_turbo(
        base,
        TurboOptions {
            chunks: Some(2),
            strict: true,
        },
        |_| true,
    ))
    .await
    .unwrap();
    assert_eq!(probed_chapters(&path), expected());
}

#[tokio::test]
#[ignore = "requires ffmpeg and a wgpu adapter"]
async fn mov_export_carries_marker_chapters() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project.cap");
    create_project(&project);
    let output = directory.path().join("export.mov");
    let base = build(&project, &output, true).await;
    let path = Box::pin(mov_settings().export(base, |_| true))
        .await
        .unwrap();
    assert_eq!(probed_chapters(&path), expected());
}

#[tokio::test]
#[ignore = "requires ffmpeg and a wgpu adapter"]
async fn markers_leave_an_export_without_chapters_by_default() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project.cap");
    create_project(&project);
    let output = directory.path().join("export.mp4");
    let base = build(&project, &output, false).await;
    assert_eq!(base.container_chapter_count(), 0);
    let sidecars = base.sidecars(cap_project::default_chapter_title);
    assert_eq!(sidecars.chapters.len(), 2);
    let path = Box::pin(mp4_settings().export(base, |_| true))
        .await
        .unwrap();
    assert!(probed_chapters(&path).is_empty());
}
