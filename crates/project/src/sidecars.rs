use crate::ProjectConfiguration;
use crate::caption_export::{self, Cue};
use crate::chapters::{self, Chapter};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectSidecars {
    pub duration: f64,
    pub cues: Vec<Cue>,
    pub chapters: Vec<Chapter>,
}

impl ProjectSidecars {
    pub fn from_synced(
        project: &ProjectConfiguration,
        duration: f64,
        fallback_title: impl Fn(usize) -> String,
    ) -> Self {
        Self {
            duration,
            cues: caption_export::cues(project),
            chapters: chapters::chapters(project, duration, fallback_title),
        }
    }

    pub fn duration_ms(&self) -> u64 {
        chapters::milliseconds(self.duration)
    }
}

pub fn default_chapter_title(index: usize) -> String {
    format!("Chapter {index}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecars_come_from_one_synced_project() {
        let mut project: ProjectConfiguration = serde_json::from_value(serde_json::json!({
            "timeline": {
                "segments": [
                    { "start": 0.0, "end": 2.0, "timescale": 1.0 },
                    { "start": 4.0, "end": 8.0, "timescale": 1.0 }
                ],
                "zoomSegments": []
            },
            "captions": {
                "segments": [
                    { "id": "a", "start": 0.5, "end": 1.5, "text": "hello" },
                    { "id": "b", "start": 5.0, "end": 6.0, "text": "after the cut" }
                ],
                "settings": { "enabled": true },
                "sourceTimed": true
            },
            "markers": [
                { "id": "m1", "recordingSegment": 0, "time": 3.0, "label": "cut" },
                { "id": "m2", "recordingSegment": 0, "time": 5.0, "label": "" }
            ]
        }))
        .unwrap();
        crate::synchronize_captions(&mut project, &[8.0]);
        let sidecars = ProjectSidecars::from_synced(&project, 6.0, default_chapter_title);
        assert_eq!(sidecars.duration_ms(), 6000);
        assert_eq!(
            sidecars
                .cues
                .iter()
                .map(|cue| (cue.start_ms, cue.text.as_str()))
                .collect::<Vec<_>>(),
            [(500, "hello"), (3000, "after the cut")]
        );
        assert_eq!(
            sidecars.chapters,
            [Chapter {
                title: "Chapter 1".into(),
                start_ms: 3000
            }]
        );
    }
}
