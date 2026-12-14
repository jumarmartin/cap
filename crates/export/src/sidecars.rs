use std::path::Path;

use cap_enc_ffmpeg::chapters::ContainerChapter;
use cap_project::{ProjectConfiguration, ProjectSidecars, RecordingMeta, StudioRecordingMeta};
use cap_rendering::ProjectRecordingsMeta;

use crate::ExporterBuildError;

pub fn prepare_project_config(
    config: &mut ProjectConfiguration,
    recording_meta: &RecordingMeta,
    studio_meta: &StudioRecordingMeta,
    recordings: &ProjectRecordingsMeta,
) {
    let durations = recordings
        .segments
        .iter()
        .map(|segment| segment.display.duration)
        .collect::<Vec<_>>();
    crate::synthesize_default_timeline(config, recordings);
    crate::fill_clip_offsets(
        config,
        &recording_meta.project_path,
        studio_meta,
        &durations,
    );
    cap_project::clamp_timeline_to_sources(
        config,
        &cap_project::late_audio_trim_limits(studio_meta, &durations),
    );
    cap_project::synchronize_legacy_keyboard(recording_meta, config);
    cap_project::synchronize_captions(config, &durations);
}

pub fn project_sidecars(
    config: &mut ProjectConfiguration,
    recording_meta: &RecordingMeta,
    studio_meta: &StudioRecordingMeta,
    recordings: &ProjectRecordingsMeta,
    fallback_title: impl Fn(usize) -> String,
) -> ProjectSidecars {
    prepare_project_config(config, recording_meta, studio_meta, recordings);
    let duration = cap_rendering::get_duration(recordings, recording_meta, studio_meta, config);
    ProjectSidecars::from_synced(config, duration, fallback_title)
}

pub fn load_project_sidecars(
    project_path: &Path,
    config: Option<ProjectConfiguration>,
    fallback_title: impl Fn(usize) -> String,
) -> Result<ProjectSidecars, ExporterBuildError> {
    let recording_meta =
        RecordingMeta::load_for_project(project_path).map_err(ExporterBuildError::MetaLoad)?;
    let studio_meta = recording_meta
        .studio_meta()
        .ok_or(ExporterBuildError::NotStudioRecording)?;
    let recordings = ProjectRecordingsMeta::new(&recording_meta.project_path, studio_meta)
        .map_err(ExporterBuildError::RecordingsMeta)?;
    let mut config = match config {
        Some(config) => config,
        None => ProjectConfiguration::load(project_path)
            .map_err(|error| ExporterBuildError::ConfigLoad(error.into()))?,
    };
    Ok(project_sidecars(
        &mut config,
        &recording_meta,
        studio_meta,
        &recordings,
        fallback_title,
    ))
}

pub fn container_chapters(sidecars: &ProjectSidecars) -> Vec<ContainerChapter> {
    cap_project::chapters::spans(&sidecars.chapters, sidecars.duration_ms())
        .map(|(chapter, end_ms)| ContainerChapter {
            start_ms: chapter.start_ms,
            end_ms,
            title: chapter.title.clone(),
        })
        .collect()
}
