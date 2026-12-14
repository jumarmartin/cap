use serde::{Deserialize, Serialize};

use crate::ProjectConfiguration;
use crate::caption_export::{escape_vtt, timestamp};

pub const MAX_CHAPTERS: usize = 200;
pub const MAX_CHAPTER_TITLE_CHARS: usize = 300;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chapter {
    pub title: String,
    pub start_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChapterFormat {
    Vtt,
    Json,
    Ffmetadata,
}

impl ChapterFormat {
    pub const ALL: [Self; 3] = [Self::Vtt, Self::Json, Self::Ffmetadata];

    pub fn extension(self) -> &'static str {
        match self {
            Self::Vtt => "chapters.vtt",
            Self::Json => "chapters.json",
            Self::Ffmetadata => "ffmetadata",
        }
    }
}

pub fn milliseconds(seconds: f64) -> u64 {
    if seconds.is_finite() {
        (seconds * 1000.0).round().max(0.0) as u64
    } else {
        0
    }
}

fn clean_title(text: &str) -> String {
    text.chars()
        .filter(|char| char.is_whitespace() || !char.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_CHAPTER_TITLE_CHARS)
        .collect::<String>()
        .trim_end()
        .to_string()
}

pub fn chapters(
    project: &ProjectConfiguration,
    duration: f64,
    fallback_title: impl Fn(usize) -> String,
) -> Vec<Chapter> {
    let Some(timeline) = &project.timeline else {
        return Vec::new();
    };
    let duration_ms = milliseconds(duration);
    let mut chapters: Vec<Chapter> = Vec::new();
    for placed in timeline.place_markers(&project.markers) {
        if chapters.len() >= MAX_CHAPTERS {
            break;
        }
        let start_ms = milliseconds(placed.time);
        if start_ms >= duration_ms
            || chapters
                .last()
                .is_some_and(|previous| previous.start_ms >= start_ms)
        {
            continue;
        }
        let label = clean_title(&project.markers[placed.index].label);
        let title = if label.is_empty() {
            clean_title(&fallback_title(chapters.len() + 1))
        } else {
            label
        };
        chapters.push(Chapter { title, start_ms });
    }
    chapters
}

pub fn spans(chapters: &[Chapter], duration_ms: u64) -> impl Iterator<Item = (&Chapter, u64)> {
    chapters.iter().enumerate().map(move |(index, chapter)| {
        let end_ms = chapters
            .get(index + 1)
            .map_or(duration_ms, |next| next.start_ms)
            .max(chapter.start_ms);
        (chapter, end_ms)
    })
}

pub fn chapters_json(chapters: &[Chapter]) -> serde_json::Value {
    serde_json::json!({ "chapters": chapters })
}

fn escape_ffmetadata(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for char in text.chars() {
        if matches!(char, '=' | ';' | '#' | '\\' | '\n') {
            out.push('\\');
        }
        out.push(char);
    }
    out
}

pub fn format(chapters: &[Chapter], duration_ms: u64, format: ChapterFormat) -> String {
    match format {
        ChapterFormat::Vtt => {
            let mut out = String::from("WEBVTT\n");
            for (index, (chapter, end_ms)) in spans(chapters, duration_ms).enumerate() {
                out.push_str(&format!(
                    "\n{}\n{} --> {}\n{}\n",
                    index + 1,
                    timestamp(chapter.start_ms, '.'),
                    timestamp(end_ms, '.'),
                    escape_vtt(&chapter.title)
                ));
            }
            out
        }
        ChapterFormat::Json => {
            let mut out = serde_json::to_string_pretty(&chapters_json(chapters))
                .unwrap_or_else(|_| String::from("{\"chapters\":[]}"));
            out.push('\n');
            out
        }
        ChapterFormat::Ffmetadata => {
            let mut out = String::from(";FFMETADATA1\n");
            for (chapter, end_ms) in spans(chapters, duration_ms) {
                out.push_str(&format!(
                    "\n[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={end_ms}\ntitle={}\n",
                    chapter.start_ms,
                    escape_ffmetadata(&chapter.title)
                ));
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(timeline: serde_json::Value, markers: serde_json::Value) -> ProjectConfiguration {
        serde_json::from_value(serde_json::json!({
            "timeline": timeline,
            "markers": markers
        }))
        .unwrap()
    }

    fn whole(markers: serde_json::Value) -> ProjectConfiguration {
        project(
            serde_json::json!({
                "segments": [{ "start": 0.0, "end": 100.0, "timescale": 1.0 }],
                "zoomSegments": []
            }),
            markers,
        )
    }

    fn marker(time: f64, label: &str) -> serde_json::Value {
        serde_json::json!({ "id": format!("m{time}"), "recordingSegment": 0, "time": time, "label": label })
    }

    fn chapter(start_ms: u64, title: &str) -> Chapter {
        Chapter {
            title: title.to_string(),
            start_ms,
        }
    }

    fn numbered(index: usize) -> String {
        format!("Chapter {index}")
    }

    #[test]
    fn chapters_follow_output_order_with_fallback_titles() {
        let project = whole(serde_json::json!([
            marker(30.0, "  Wrap\tup  "),
            marker(0.0, ""),
            marker(12.3456, "Demo"),
            marker(20.0, "   ")
        ]));
        assert_eq!(
            chapters(&project, 100.0, numbered),
            [
                chapter(0, "Chapter 1"),
                chapter(12_346, "Demo"),
                chapter(20_000, "Chapter 3"),
                chapter(30_000, "Wrap up")
            ]
        );
    }

    #[test]
    fn cut_footage_speed_and_holds_move_or_drop_markers() {
        let project = project(
            serde_json::json!({
                "segments": [
                    { "start": 0.0, "end": 4.0, "timescale": 2.0 },
                    { "start": 6.0, "end": 10.0, "timescale": 1.0 }
                ],
                "zoomSegments": []
            }),
            serde_json::json!([marker(2.0, "fast"), marker(5.0, "cut"), marker(7.0, "late")]),
        );
        assert_eq!(
            chapters(&project, 6.0, numbered),
            [chapter(1000, "fast"), chapter(3000, "late")]
        );
    }

    #[test]
    fn equal_starts_and_markers_past_the_end_are_dropped() {
        let project = whole(serde_json::json!([
            marker(5.0, "first"),
            marker(5.0004, "same millisecond"),
            marker(9.9999, "at the end"),
            marker(50.0, "past the end")
        ]));
        assert_eq!(chapters(&project, 10.0, numbered), [chapter(5000, "first")]);
        assert!(chapters(&ProjectConfiguration::default(), 10.0, numbered).is_empty());
    }

    #[test]
    fn titles_are_clamped_and_the_count_is_capped() {
        let long = "é".repeat(MAX_CHAPTER_TITLE_CHARS + 20);
        let markers: Vec<serde_json::Value> = (0..250)
            .map(|index| marker(index as f64 * 0.1, if index == 0 { &long } else { "" }))
            .collect();
        let project = whole(serde_json::Value::Array(markers));
        let chapters = chapters(&project, 100.0, numbered);
        assert_eq!(chapters.len(), MAX_CHAPTERS);
        assert_eq!(chapters[0].title.chars().count(), MAX_CHAPTER_TITLE_CHARS);
        assert_eq!(chapters[1].title, "Chapter 2");
        assert!(
            chapters
                .windows(2)
                .all(|pair| pair[0].start_ms < pair[1].start_ms)
        );
    }

    #[test]
    fn vtt_chapters_end_at_the_next_start_and_the_last_at_the_duration() {
        let chapters = [chapter(0, "Intro & <setup>"), chapter(61_500, "Demo")];
        assert_eq!(
            format(&chapters, 3_723_004, ChapterFormat::Vtt),
            "WEBVTT\n\n1\n00:00:00.000 --> 00:01:01.500\nIntro &amp; &lt;setup&gt;\n\n2\n00:01:01.500 --> 01:02:03.004\nDemo\n"
        );
        assert_eq!(format(&[], 1000, ChapterFormat::Vtt), "WEBVTT\n");
    }

    #[test]
    fn json_chapters_are_the_server_body() {
        let chapters = [chapter(0, "Intro"), chapter(2500, "Demo")];
        assert_eq!(
            chapters_json(&chapters),
            serde_json::json!({ "chapters": [
                { "title": "Intro", "startMs": 0 },
                { "title": "Demo", "startMs": 2500 }
            ] })
        );
        let parsed: serde_json::Value =
            serde_json::from_str(&format(&chapters, 5000, ChapterFormat::Json)).unwrap();
        assert_eq!(parsed, chapters_json(&chapters));
    }

    #[test]
    fn ffmetadata_escapes_special_characters() {
        let chapters = [chapter(0, "a=b; #1 \\ end"), chapter(2500, "Demo")];
        assert_eq!(
            format(&chapters, 5000, ChapterFormat::Ffmetadata),
            ";FFMETADATA1\n\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2500\ntitle=a\\=b\\; \\#1 \\\\ end\n\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=2500\nEND=5000\ntitle=Demo\n"
        );
        assert_eq!(escape_ffmetadata("one\ntwo"), "one\\\ntwo");
    }
}
