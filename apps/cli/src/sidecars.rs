use std::path::{Path, PathBuf};

use cap_project::{
    ProjectSidecars,
    caption_export::{self, CaptionFormat, Cue},
    chapters::{self, Chapter, ChapterFormat, MAX_CHAPTER_TITLE_CHARS, MAX_CHAPTERS},
};
use clap::ValueEnum;
use reqwest::Method;
use serde_json::{Value, json};

use crate::caps::AgentClient;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CaptionsArg {
    Vtt,
    Srt,
}

impl From<CaptionsArg> for CaptionFormat {
    fn from(value: CaptionsArg) -> Self {
        match value {
            CaptionsArg::Vtt => Self::Vtt,
            CaptionsArg::Srt => Self::Srt,
        }
    }
}

pub(crate) fn write_text_file(path: &Path, contents: &str) -> Result<(), String> {
    std::fs::write(path, contents)
        .map_err(|error| format!("Failed to write {}: {error}", path.display()))
}

pub(crate) fn captions_path(output: &Path, format: CaptionFormat) -> PathBuf {
    output.with_extension(format.extension())
}

pub(crate) fn chapters_path(output: &Path) -> PathBuf {
    output.with_extension(ChapterFormat::Vtt.extension())
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ExportSidecarRequest {
    pub(crate) captions: Option<CaptionFormat>,
    pub(crate) chapters: bool,
}

impl ExportSidecarRequest {
    pub(crate) fn is_empty(&self) -> bool {
        self.captions.is_none() && !self.chapters
    }
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct ExportSidecarResult {
    pub(crate) captions_path: Option<PathBuf>,
    pub(crate) cue_count: Option<usize>,
    pub(crate) chapters_path: Option<PathBuf>,
    pub(crate) chapter_count: Option<usize>,
    pub(crate) warnings: Vec<String>,
}

impl ExportSidecarResult {
    pub(crate) fn warning(&self) -> Option<String> {
        (!self.warnings.is_empty()).then(|| self.warnings.join(" "))
    }
}

pub(crate) fn write_export_sidecars(
    output: &Path,
    sidecars: &ProjectSidecars,
    request: ExportSidecarRequest,
    embedded_chapters: Option<usize>,
) -> Result<ExportSidecarResult, String> {
    let mut result = ExportSidecarResult::default();
    if let Some(format) = request.captions {
        if sidecars.cues.is_empty() {
            result
                .warnings
                .push("The project has no captions; no caption file was written.".into());
        } else {
            let path = captions_path(output, format);
            write_text_file(&path, &caption_export::format(&sidecars.cues, format))?;
            result.cue_count = Some(sidecars.cues.len());
            result.captions_path = Some(path);
        }
    }
    if request.chapters {
        if sidecars.chapters.is_empty() {
            result.warnings.push(
                "The project has no markers on the exported timeline; no chapters were written."
                    .into(),
            );
        } else {
            let path = chapters_path(output);
            write_text_file(
                &path,
                &chapters::format(
                    &sidecars.chapters,
                    sidecars.duration_ms(),
                    ChapterFormat::Vtt,
                ),
            )?;
            result.chapter_count = Some(sidecars.chapters.len());
            result.chapters_path = Some(path);
            match embedded_chapters {
                Some(count) if count == sidecars.chapters.len() => {}
                Some(_) => result.warnings.push(
                    "Not every chapter could be embedded in the video; the chapters file has all of them."
                        .into(),
                ),
                None => result.warnings.push(
                    "This container cannot carry chapters; they were written to the chapters file only."
                        .into(),
                ),
            }
        }
    }
    Ok(result)
}

pub(crate) fn validate_chapters(chapters: &[Chapter]) -> Result<(), String> {
    if chapters.len() > MAX_CHAPTERS {
        return Err(format!("At most {MAX_CHAPTERS} chapters are allowed"));
    }
    for (index, chapter) in chapters.iter().enumerate() {
        let title = chapter.title.trim();
        if title.is_empty() {
            return Err(format!("Chapter {} has a blank title", index + 1));
        }
        if title.chars().count() > MAX_CHAPTER_TITLE_CHARS {
            return Err(format!(
                "Chapter {} has a title longer than {MAX_CHAPTER_TITLE_CHARS} characters",
                index + 1
            ));
        }
        if index > 0 && chapters[index - 1].start_ms >= chapter.start_ms {
            return Err(format!(
                "Chapter {} must start after the chapter before it",
                index + 1
            ));
        }
    }
    Ok(())
}

pub(crate) fn parse_chapters(text: &str) -> Result<Vec<Chapter>, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| format!("Invalid chapters JSON: {error}"))?;
    let list = match value {
        Value::Array(_) => value,
        Value::Object(mut object) => object
            .remove("chapters")
            .ok_or("Chapters JSON must be an array or {\"chapters\":[...]}")?,
        _ => return Err("Chapters JSON must be an array or {\"chapters\":[...]}".into()),
    };
    let chapters: Vec<Chapter> = serde_json::from_value(list).map_err(|error| {
        format!("Invalid chapters JSON: {error}; each chapter needs \"title\" and \"startMs\"")
    })?;
    validate_chapters(&chapters)?;
    Ok(chapters)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CaptionsPayload {
    Cues(Vec<Cue>),
    Vtt(String),
}

impl CaptionsPayload {
    pub(crate) fn body(&self) -> Value {
        match self {
            Self::Cues(cues) => caption_export::cues_json(cues),
            Self::Vtt(text) => json!({ "vtt": text }),
        }
    }

    fn local_count(&self) -> u64 {
        match self {
            Self::Cues(cues) => cues.len() as u64,
            Self::Vtt(text) => text.lines().filter(|line| line.contains("-->")).count() as u64,
        }
    }
}

fn is_vtt(path: &Path, text: &str) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("vtt"))
        || text.trim_start_matches('\u{feff}').starts_with("WEBVTT")
}

pub(crate) fn parse_captions(path: &Path, text: &str) -> Result<CaptionsPayload, String> {
    if is_vtt(path, text) {
        if !text.trim_start_matches('\u{feff}').starts_with("WEBVTT") {
            return Err(format!("{} is not a WebVTT file", path.display()));
        }
        return Ok(CaptionsPayload::Vtt(text.to_string()));
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("{} is neither WebVTT nor JSON: {error}", path.display()))?;
    let list = match value {
        Value::Array(_) => value,
        Value::Object(mut object) => object
            .remove("cues")
            .ok_or("Caption JSON must be an array or {\"cues\":[...]}")?,
        _ => return Err("Caption JSON must be an array or {\"cues\":[...]}".into()),
    };
    let cues: Vec<Cue> = serde_json::from_value(list).map_err(|error| {
        format!("Invalid caption JSON: {error}; each cue needs \"startMs\", \"endMs\" and \"text\"")
    })?;
    if cues.is_empty() {
        return Err("Caption JSON must contain at least one cue".into());
    }
    Ok(CaptionsPayload::Cues(cues))
}

pub(crate) fn read_captions_file(path: &Path) -> Result<CaptionsPayload, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    parse_captions(path, &text)
}

pub(crate) fn read_chapters_file(path: &Path) -> Result<Vec<Chapter>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    parse_chapters(&text)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Planned<T> {
    Send(T),
    Skip(&'static str),
    Fail(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UploadSidecars {
    pub(crate) captions: Planned<CaptionsPayload>,
    pub(crate) chapters: Planned<Vec<Chapter>>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct UploadSidecarOptions<'a> {
    pub(crate) no_captions: bool,
    pub(crate) no_chapters: bool,
    pub(crate) captions_file: Option<&'a Path>,
    pub(crate) chapters_file: Option<&'a Path>,
}

impl UploadSidecars {
    pub(crate) fn none() -> Self {
        Self {
            captions: Planned::Skip("none"),
            chapters: Planned::Skip("none"),
        }
    }

    pub(crate) fn plan(
        project: Option<&Path>,
        options: UploadSidecarOptions<'_>,
    ) -> Result<Self, String> {
        let captions_file = options.captions_file.map(read_captions_file).transpose()?;
        let chapters_file = options.chapters_file.map(read_chapters_file).transpose()?;
        let needs_project = (!options.no_captions && captions_file.is_none())
            || (!options.no_chapters && chapters_file.is_none());
        let derived = match project {
            Some(project) if needs_project => Some(project_sidecars(project)),
            _ => None,
        };
        let captions = if options.no_captions {
            Planned::Skip("disabled")
        } else if let Some(payload) = captions_file {
            Planned::Send(payload)
        } else {
            match &derived {
                Some(Ok(Some(sidecars))) if !sidecars.cues.is_empty() => {
                    Planned::Send(CaptionsPayload::Cues(sidecars.cues.clone()))
                }
                Some(Err(error)) => Planned::Fail(error.clone()),
                _ => Planned::Skip("none"),
            }
        };
        let chapters = if options.no_chapters {
            Planned::Skip("disabled")
        } else if let Some(chapters) = chapters_file {
            if chapters.is_empty() {
                Planned::Skip("none")
            } else {
                Planned::Send(chapters)
            }
        } else {
            match &derived {
                Some(Ok(Some(sidecars))) if !sidecars.chapters.is_empty() => {
                    Planned::Send(sidecars.chapters.clone())
                }
                Some(Err(error)) => Planned::Fail(error.clone()),
                _ => Planned::Skip("none"),
            }
        };
        Ok(Self { captions, chapters })
    }
}

fn project_sidecars(project: &Path) -> Result<Option<ProjectSidecars>, String> {
    let meta = cap_project::RecordingMeta::load_for_project(project)
        .map_err(|error| format!("Failed to load recording meta: {error}"))?;
    if meta.studio_meta().is_none() {
        return Ok(None);
    }
    let config = meta
        .try_project_config_read_only()
        .map_err(|error| format!("Failed to load project config: {error}"))?;
    cap_export::sidecars::load_project_sidecars(
        project,
        Some(config),
        cap_project::default_chapter_title,
    )
    .map(Some)
    .map_err(|error| format!("Failed to read captions and chapters: {error}"))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SidecarOutcome {
    Sent(u64),
    Skipped(&'static str),
    Failed(String),
}

impl SidecarOutcome {
    fn json(&self, count_key: &str) -> Value {
        match self {
            Self::Sent(count) => json!({ "status": "sent", count_key: count }),
            Self::Skipped(reason) => json!({ "status": "skipped", "reason": reason }),
            Self::Failed(error) => json!({ "status": "failed", "error": error }),
        }
    }

    fn line(&self, noun: &str, unit: &str) -> String {
        match self {
            Self::Sent(count) => format!("{noun}: sent {count} {unit}"),
            Self::Skipped("none") => format!("{noun}: none to send"),
            Self::Skipped("disabled") => format!("{noun}: skipped"),
            Self::Skipped("unsupported_server") => {
                format!("{noun}: not sent, this Cap server does not accept them")
            }
            Self::Skipped(reason) => format!("{noun}: skipped ({reason})"),
            Self::Failed(error) => format!("{noun}: failed, {error}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SidecarReport {
    pub(crate) captions: SidecarOutcome,
    pub(crate) chapters: SidecarOutcome,
}

impl SidecarReport {
    pub(crate) fn captions_json(&self) -> Value {
        self.captions.json("cueCount")
    }

    pub(crate) fn chapters_json(&self) -> Value {
        self.chapters.json("chapterCount")
    }

    pub(crate) fn lines(&self) -> [String; 2] {
        [
            self.captions.line("Captions", "cues"),
            self.chapters.line("Chapters", "chapters"),
        ]
    }

    pub(crate) fn log(&self) {
        for outcome in [&self.captions, &self.chapters] {
            if let SidecarOutcome::Failed(error) = outcome {
                tracing::warn!(%error, "upload sidecar failed");
            }
        }
        tracing::info!(captions = ?self.captions, chapters = ?self.chapters, "upload sidecars");
    }
}

fn count_from(value: &Value, key: &str, fallback: u64) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(fallback)
}

async fn send_one(
    client: Result<&AgentClient, &str>,
    method: Method,
    path: &str,
    body: &Value,
    count_key: &str,
    local_count: u64,
) -> SidecarOutcome {
    let client = match client {
        Ok(client) => client,
        Err(error) => return SidecarOutcome::Failed(error.to_string()),
    };
    match client
        .mutate_json_confirmed_if_supported(method, path, body)
        .await
    {
        Ok(Some(value)) => SidecarOutcome::Sent(count_from(&value, count_key, local_count)),
        Ok(None) => SidecarOutcome::Skipped("unsupported_server"),
        Err(error) => SidecarOutcome::Failed(error.to_string()),
    }
}

pub(crate) async fn send_upload_sidecars(
    client: Result<&AgentClient, &str>,
    cap_id: &str,
    sidecars: &UploadSidecars,
) -> SidecarReport {
    let captions = match &sidecars.captions {
        Planned::Send(payload) => {
            send_one(
                client,
                Method::POST,
                &format!("/caps/{cap_id}/transcript"),
                &payload.body(),
                "cueCount",
                payload.local_count(),
            )
            .await
        }
        Planned::Skip(reason) => SidecarOutcome::Skipped(reason),
        Planned::Fail(error) => SidecarOutcome::Failed(error.clone()),
    };
    let chapters = match &sidecars.chapters {
        Planned::Send(chapters) => {
            send_one(
                client,
                Method::PUT,
                &format!("/caps/{cap_id}/chapters"),
                &chapters::chapters_json(chapters),
                "chapterCount",
                chapters.len() as u64,
            )
            .await
        }
        Planned::Skip(reason) => SidecarOutcome::Skipped(reason),
        Planned::Fail(error) => SidecarOutcome::Failed(error.clone()),
    };
    SidecarReport { captions, chapters }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapter(start_ms: u64, title: &str) -> Chapter {
        Chapter {
            title: title.into(),
            start_ms,
        }
    }

    fn cue(start_ms: u64, end_ms: u64, text: &str) -> Cue {
        Cue {
            start_ms,
            end_ms,
            text: text.into(),
        }
    }

    fn sidecars() -> ProjectSidecars {
        ProjectSidecars {
            duration: 6.0,
            cues: vec![cue(500, 1650, "hello"), cue(3000, 4150, "a < b")],
            chapters: vec![chapter(0, "Intro"), chapter(2500, "Demo")],
        }
    }

    #[test]
    fn export_sidecars_are_written_next_to_the_video() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("My demo.v2.mp4");
        let result = write_export_sidecars(
            &output,
            &sidecars(),
            ExportSidecarRequest {
                captions: Some(CaptionFormat::Vtt),
                chapters: true,
            },
            Some(2),
        )
        .unwrap();
        let captions = directory.path().join("My demo.v2.vtt");
        let chapters = directory.path().join("My demo.v2.chapters.vtt");
        assert_eq!(
            result,
            ExportSidecarResult {
                captions_path: Some(captions.clone()),
                cue_count: Some(2),
                chapters_path: Some(chapters.clone()),
                chapter_count: Some(2),
                warnings: Vec::new(),
            }
        );
        assert_eq!(
            std::fs::read_to_string(captions).unwrap(),
            "WEBVTT\n\n1\n00:00:00.500 --> 00:00:01.650\nhello\n\n2\n00:00:03.000 --> 00:00:04.150\na &lt; b\n"
        );
        assert_eq!(
            std::fs::read_to_string(chapters).unwrap(),
            "WEBVTT\n\n1\n00:00:00.000 --> 00:00:02.500\nIntro\n\n2\n00:00:02.500 --> 00:00:06.000\nDemo\n"
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[test]
    fn srt_captions_and_missing_data_become_warnings() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("clip.gif");
        let result = write_export_sidecars(
            &output,
            &sidecars(),
            ExportSidecarRequest {
                captions: Some(CaptionFormat::Srt),
                chapters: true,
            },
            None,
        )
        .unwrap();
        assert_eq!(
            result.captions_path,
            Some(directory.path().join("clip.srt"))
        );
        assert!(
            std::fs::read_to_string(directory.path().join("clip.srt"))
                .unwrap()
                .starts_with("1\n00:00:00,500 --> 00:00:01,650\nhello\n")
        );
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("cannot carry chapters"));

        let empty = write_export_sidecars(
            &output,
            &ProjectSidecars::default(),
            ExportSidecarRequest {
                captions: Some(CaptionFormat::Vtt),
                chapters: true,
            },
            Some(0),
        )
        .unwrap();
        assert_eq!(empty.captions_path, None);
        assert_eq!(empty.chapters_path, None);
        assert_eq!(empty.warnings.len(), 2);
        assert!(!directory.path().join("clip.vtt").exists());
    }

    #[test]
    fn chapter_files_accept_the_server_body_or_a_bare_array() {
        let expected = vec![chapter(0, "Intro"), chapter(2500, "Demo")];
        assert_eq!(
            parse_chapters(
                r#"{"chapters":[{"title":"Intro","startMs":0},{"title":"Demo","startMs":2500}]}"#
            )
            .unwrap(),
            expected
        );
        assert_eq!(
            parse_chapters(r#"[{"title":"Intro","startMs":0},{"title":"Demo","startMs":2500}]"#)
                .unwrap(),
            expected
        );
        assert!(
            parse_chapters(r#"[{"title":"A","startMs":5},{"title":"B","startMs":5}]"#).is_err()
        );
        assert!(parse_chapters(r#"[{"title":"  ","startMs":5}]"#).is_err());
        assert!(parse_chapters(r#"[{"title":"A","startMs":-1}]"#).is_err());
        assert!(parse_chapters(r#"{"other":[]}"#).is_err());
        assert_eq!(parse_chapters("[]").unwrap(), Vec::new());
    }

    #[test]
    fn caption_files_are_vtt_text_or_cue_json() {
        let vtt = "WEBVTT\n\n00:00.000 --> 00:01.000\nhi\n";
        assert_eq!(
            parse_captions(Path::new("a.vtt"), vtt).unwrap(),
            CaptionsPayload::Vtt(vtt.into())
        );
        assert_eq!(
            parse_captions(Path::new("a.txt"), vtt).unwrap(),
            CaptionsPayload::Vtt(vtt.into())
        );
        assert!(
            parse_captions(Path::new("a.vtt"), "1\n00:00:00,000 --> 00:00:01,000\nhi").is_err()
        );
        let cues = vec![cue(0, 1000, "hi")];
        assert_eq!(
            parse_captions(
                Path::new("cues.json"),
                r#"{"cues":[{"startMs":0,"endMs":1000,"text":"hi"}]}"#
            )
            .unwrap(),
            CaptionsPayload::Cues(cues.clone())
        );
        assert_eq!(
            parse_captions(
                Path::new("cues.json"),
                r#"[{"startMs":0,"endMs":1000,"text":"hi"}]"#
            )
            .unwrap(),
            CaptionsPayload::Cues(cues)
        );
        assert!(parse_captions(Path::new("cues.json"), "[]").is_err());
        assert_eq!(CaptionsPayload::Vtt(vtt.into()).local_count(), 1);
    }

    #[test]
    fn upload_report_json_and_text() {
        let report = SidecarReport {
            captions: SidecarOutcome::Sent(3),
            chapters: SidecarOutcome::Skipped("unsupported_server"),
        };
        assert_eq!(
            report.captions_json(),
            json!({ "status": "sent", "cueCount": 3 })
        );
        assert_eq!(
            report.chapters_json(),
            json!({ "status": "skipped", "reason": "unsupported_server" })
        );
        assert_eq!(
            SidecarOutcome::Failed("NOT_READY: busy".into()).json("chapterCount"),
            json!({ "status": "failed", "error": "NOT_READY: busy" })
        );
        assert_eq!(
            report.lines(),
            [
                "Captions: sent 3 cues".to_string(),
                "Chapters: not sent, this Cap server does not accept them".to_string()
            ]
        );
    }
}
