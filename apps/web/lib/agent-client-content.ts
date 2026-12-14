import { videos } from "@cap/database/schema";
import type { Agent } from "@cap/web-domain";
import { sql } from "drizzle-orm";
import { parseAgentVtt } from "@/lib/agent-api";
import { MAX_CHAPTER_TITLE_LENGTH, MAX_CHAPTERS } from "@/lib/ai-content";

export const MAX_CLIENT_TRANSCRIPT_VTT_BYTES = 10 * 1024 * 1024;

type TranscriptCue = (typeof Agent.AgentTranscriptCue)["Type"];
type ChapterInput = (typeof Agent.AgentChapter)["Type"];

export type StoredChapter = { title: string; start: number };

export const resolveClientTranscriptCues = (input: {
	readonly cues?: ReadonlyArray<TranscriptCue>;
	readonly vtt?: string;
}): { cues: ReadonlyArray<TranscriptCue> } | { error: string } => {
	if ((input.cues === undefined) === (input.vtt === undefined)) {
		return { error: "Provide exactly one of cues or vtt" };
	}
	if (input.cues !== undefined) return { cues: input.cues };
	const vtt = input.vtt ?? "";
	if (Buffer.byteLength(vtt, "utf8") > MAX_CLIENT_TRANSCRIPT_VTT_BYTES) {
		return { error: "vtt is too large" };
	}
	if (!/^\uFEFF?WEBVTT(?:[ \t]|\r?\n|$)/.test(vtt)) {
		return { error: "vtt must start with a WEBVTT header" };
	}
	const cues = parseAgentVtt(vtt);
	if (cues.length === 0) return { error: "vtt contains no cues" };
	return { cues };
};

export const normalizeClientChapters = (
	chapters: ReadonlyArray<ChapterInput>,
	durationSeconds: number | null,
): { chapters: StoredChapter[] } | { error: string } => {
	if (chapters.length > MAX_CHAPTERS) {
		return { error: `Use no more than ${MAX_CHAPTERS} chapters` };
	}
	const normalized: StoredChapter[] = [];
	for (const [index, chapter] of chapters.entries()) {
		const label = `chapters[${index}]`;
		const title = chapter.title.trim();
		if (!title) return { error: `${label}.title must not be blank` };
		if (title.length > MAX_CHAPTER_TITLE_LENGTH) {
			return {
				error: `${label}.title must be ${MAX_CHAPTER_TITLE_LENGTH} characters or fewer`,
			};
		}
		if (!Number.isSafeInteger(chapter.startMs) || chapter.startMs < 0) {
			return { error: `${label}.startMs must be a non-negative integer` };
		}
		const start = chapter.startMs / 1000;
		if (
			durationSeconds !== null &&
			durationSeconds > 0 &&
			start >= durationSeconds
		) {
			return { error: `${label}.startMs must be before the video ends` };
		}
		const previous = normalized.at(-1);
		if (previous && start <= previous.start) {
			return {
				error: `${label}.startMs must be greater than the previous chapter's startMs`,
			};
		}
		normalized.push({ title, start });
	}
	return { chapters: normalized };
};

export const clientChaptersMetadata = (
	chapters: ReadonlyArray<StoredChapter>,
) =>
	chapters.length === 0
		? sql`JSON_REMOVE(COALESCE(${videos.metadata}, JSON_OBJECT()), '$.chapters', '$.chaptersManuallyEdited')`
		: sql`JSON_SET(COALESCE(${videos.metadata}, JSON_OBJECT()), '$.chapters', CAST(${JSON.stringify(chapters)} AS JSON), '$.chaptersManuallyEdited', CAST('true' AS JSON))`;
