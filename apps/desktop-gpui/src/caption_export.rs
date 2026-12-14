pub(crate) use cap_project::caption_export::{CaptionFormat, cues, format};

pub(crate) trait CaptionFormatLabel {
    fn label(self) -> &'static str;
}

impl CaptionFormatLabel for CaptionFormat {
    fn label(self) -> &'static str {
        match self {
            Self::Srt => crate::i18n::tr::editor::transcript::download_srt(),
            Self::Vtt => crate::i18n::tr::editor::transcript::download_vtt(),
        }
    }
}
