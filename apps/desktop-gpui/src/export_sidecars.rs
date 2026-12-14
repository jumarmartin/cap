use std::path::{Path, PathBuf};

use cap_project::{
    ProjectConfiguration, ProjectSidecars,
    caption_export::{self, CaptionFormat},
    chapters::{self, ChapterFormat},
};

use crate::i18n::tr;

pub(crate) fn chapter_title(number: usize) -> String {
    tr::editor::export::chapters::fallback_title(number)
}

pub(crate) fn has_captions(project: &ProjectConfiguration) -> bool {
    project.timeline.as_ref().is_some_and(|timeline| {
        timeline
            .caption_segments
            .iter()
            .any(|segment| !segment.text.trim().is_empty())
    })
}

pub(crate) fn has_markers(project: &ProjectConfiguration) -> bool {
    !project.markers.is_empty()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SidecarFiles {
    pub(crate) captions: Option<CaptionFormat>,
    pub(crate) chapters: bool,
}

impl SidecarFiles {
    pub(crate) fn is_empty(self) -> bool {
        self.captions.is_none() && !self.chapters
    }
}

pub(crate) struct ExportedVideo {
    pub(crate) path: PathBuf,
    pub(crate) sidecars: ProjectSidecars,
    pub(crate) embedded_chapters: Option<usize>,
}

pub(crate) fn captions_path(output: &Path, format: CaptionFormat) -> PathBuf {
    output.with_extension(format.extension())
}

pub(crate) fn chapters_path(output: &Path) -> PathBuf {
    output.with_extension(ChapterFormat::Vtt.extension())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SidecarProblem {
    NoCaptions,
    NoChapters,
    WriteFailed { path: PathBuf, error: String },
}

impl SidecarProblem {
    fn message(&self) -> String {
        match self {
            Self::NoCaptions => tr::editor::export::sidecars::no_captions().to_string(),
            Self::NoChapters => tr::editor::export::sidecars::no_chapters().to_string(),
            Self::WriteFailed { path, error } => tr::editor::export::sidecars::write_failed(
                path.file_name()
                    .map(|name| name.to_string_lossy())
                    .unwrap_or_else(|| path.to_string_lossy()),
                error,
            ),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct WrittenSidecars {
    pub(crate) captions: Option<PathBuf>,
    pub(crate) chapters: Option<PathBuf>,
    pub(crate) problems: Vec<SidecarProblem>,
}

impl WrittenSidecars {
    pub(crate) fn notice(&self) -> Option<String> {
        (!self.problems.is_empty()).then(|| {
            self.problems
                .iter()
                .map(SidecarProblem::message)
                .collect::<Vec<_>>()
                .join(" ")
        })
    }
}

fn write_file(
    path: PathBuf,
    contents: &str,
    problems: &mut Vec<SidecarProblem>,
) -> Option<PathBuf> {
    match std::fs::write(&path, contents) {
        Ok(()) => Some(path),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "export sidecar write failed");
            problems.push(SidecarProblem::WriteFailed {
                path,
                error: error.to_string(),
            });
            None
        }
    }
}

pub(crate) fn write(
    output: &Path,
    sidecars: &ProjectSidecars,
    files: SidecarFiles,
) -> WrittenSidecars {
    let mut written = WrittenSidecars::default();
    if let Some(format) = files.captions {
        if sidecars.cues.is_empty() {
            written.problems.push(SidecarProblem::NoCaptions);
        } else {
            written.captions = write_file(
                captions_path(output, format),
                &caption_export::format(&sidecars.cues, format),
                &mut written.problems,
            );
        }
    }
    if files.chapters {
        if sidecars.chapters.is_empty() {
            written.problems.push(SidecarProblem::NoChapters);
        } else {
            written.chapters = write_file(
                chapters_path(output),
                &chapters::format(
                    &sidecars.chapters,
                    sidecars.duration_ms(),
                    ChapterFormat::Vtt,
                ),
                &mut written.problems,
            );
        }
    }
    written
}

#[cfg(test)]
mod tests {
    use cap_project::{caption_export::Cue, chapters::Chapter};

    use super::*;

    fn sidecars() -> ProjectSidecars {
        ProjectSidecars {
            duration: 6.0,
            cues: vec![Cue {
                start_ms: 500,
                end_ms: 1650,
                text: "hello".into(),
            }],
            chapters: vec![
                Chapter {
                    title: "Intro".into(),
                    start_ms: 0,
                },
                Chapter {
                    title: "Demo".into(),
                    start_ms: 2500,
                },
            ],
        }
    }

    #[test]
    fn sidecar_files_sit_next_to_the_export_with_its_stem() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("My demo.v2.mp4");
        let written = write(
            &output,
            &sidecars(),
            SidecarFiles {
                captions: Some(CaptionFormat::Vtt),
                chapters: true,
            },
        );
        let captions = directory.path().join("My demo.v2.vtt");
        let chapters = directory.path().join("My demo.v2.chapters.vtt");
        assert_eq!(
            written,
            WrittenSidecars {
                captions: Some(captions.clone()),
                chapters: Some(chapters.clone()),
                problems: Vec::new(),
            }
        );
        assert_eq!(written.notice(), None);
        assert_eq!(
            std::fs::read_to_string(captions).unwrap(),
            "WEBVTT\n\n1\n00:00:00.500 --> 00:00:01.650\nhello\n"
        );
        assert_eq!(
            std::fs::read_to_string(chapters).unwrap(),
            "WEBVTT\n\n1\n00:00:00.000 --> 00:00:02.500\nIntro\n\n2\n00:00:02.500 --> 00:00:06.000\nDemo\n"
        );
    }

    #[test]
    fn srt_and_gif_names_and_only_requested_files_are_written() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("clip.gif");
        let written = write(
            &output,
            &sidecars(),
            SidecarFiles {
                captions: Some(CaptionFormat::Srt),
                chapters: false,
            },
        );
        assert_eq!(written.captions, Some(directory.path().join("clip.srt")));
        assert_eq!(written.chapters, None);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        assert_eq!(
            chapters_path(&output),
            directory.path().join("clip.chapters.vtt")
        );
        assert!(
            write(&output, &sidecars(), SidecarFiles::default())
                .problems
                .is_empty()
        );
    }

    #[test]
    fn missing_data_and_failed_writes_are_notices_not_errors() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("missing-folder").join("clip.mp4");
        let empty = write(
            &output,
            &ProjectSidecars::default(),
            SidecarFiles {
                captions: Some(CaptionFormat::Vtt),
                chapters: true,
            },
        );
        assert_eq!(
            empty.problems,
            [SidecarProblem::NoCaptions, SidecarProblem::NoChapters]
        );
        let failed = write(
            &output,
            &sidecars(),
            SidecarFiles {
                captions: Some(CaptionFormat::Vtt),
                chapters: true,
            },
        );
        assert_eq!(failed.captions, None);
        assert_eq!(failed.chapters, None);
        assert_eq!(failed.problems.len(), 2);
        let notice = failed.notice().unwrap();
        assert!(
            notice.starts_with("The video was saved, but clip.vtt could not be written: "),
            "{notice}"
        );
        assert!(
            notice.contains(" but clip.chapters.vtt could not be written: "),
            "{notice}"
        );
    }

    #[test]
    fn unlabelled_markers_get_a_numbered_chapter_title() {
        assert_eq!(chapter_title(3), "Chapter 3");
    }
}
