use ffmpeg::format;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerChapter {
    pub start_ms: u64,
    pub end_ms: u64,
    pub title: String,
}

pub fn add_chapters(
    output: &mut format::context::Output,
    chapters: &[ContainerChapter],
) -> Result<(), ffmpeg::Error> {
    for (index, chapter) in chapters.iter().enumerate() {
        let start = i64::try_from(chapter.start_ms).map_err(|_| ffmpeg::Error::InvalidData)?;
        let end = i64::try_from(chapter.end_ms.max(chapter.start_ms))
            .map_err(|_| ffmpeg::Error::InvalidData)?;
        output.add_chapter(
            index as i64 + 1,
            ffmpeg::Rational::new(1, 1000),
            start,
            end,
            &chapter.title,
        )?;
    }
    Ok(())
}
