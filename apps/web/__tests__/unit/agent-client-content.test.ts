import { createHash } from "node:crypto";
import * as Db from "@cap/database/schema";
import {
	Agent,
	DatabaseError,
	Organisation,
	User,
	Video,
} from "@cap/web-domain";
import {
	type HttpApi,
	HttpApiBuilder,
	HttpApiGroup,
	HttpServer,
} from "@effect/platform";
import type { SQL } from "drizzle-orm";
import { MySqlDialect, type MySqlTable } from "drizzle-orm/mysql-core";
import { Effect, Layer, Option, Schema } from "effect";
import { afterAll, beforeEach, describe, expect, it, vi } from "vitest";
import { agentCapabilities, renderAgentVtt } from "@/lib/agent-api";
import {
	clientChaptersMetadata,
	MAX_CLIENT_TRANSCRIPT_VTT_BYTES,
	normalizeClientChapters,
	resolveClientTranscriptCues,
} from "@/lib/agent-client-content";
import { MAX_CHAPTERS } from "@/lib/ai-content";
import { getEditTranscriptObjectKey } from "@/lib/edit-transcript";
import {
	Database,
	type DbClient,
} from "../../../../packages/web-backend/src/Database";

const mocks = vi.hoisted(() => ({
	revalidatePath: vi.fn(),
}));

vi.mock("server-only", () => ({}));
vi.mock("next/cache", () => ({ revalidatePath: mocks.revalidatePath }));
vi.mock("@cap/env", () => ({
	serverEnv: () => ({ WEB_URL: "http://localhost" }),
}));
vi.mock("@cap/database/auth/auth-options", () => ({ authOptions: () => ({}) }));
vi.mock("@cap/database/emails/config", () => ({}));
vi.mock("@/actions/loom", () => ({}));
vi.mock("@/app/(org)/dashboard/analytics/data", () => ({}));
vi.mock("@/lib/developer-video-upload", () => ({}));
vi.mock("@/lib/generate-ai", () => ({}));
vi.mock("@/lib/loom-csv-import", () => ({}));
vi.mock("@/lib/Notification", () => ({}));
vi.mock("@/lib/organization-provisioning", () => ({}));
vi.mock("@/lib/sync-video-storage-names", () => ({}));
vi.mock("@/lib/transcribe", () => ({}));
vi.mock("@/lib/video-download-access", () => ({}));
vi.mock("@/lib/video-processing", () => ({}));
vi.mock("@/workflows/agent-cap-operation", () => ({}));
vi.mock("@/workflows/import-loom-video", () => ({}));
vi.mock("workflow/api", () => ({}));
vi.mock("@cap/web-backend", async () => {
	const { Context } = await import("effect");
	const { Database } = await import(
		"../../../../packages/web-backend/src/Database"
	);
	const { resolveEffectiveVideoRules } = await import(
		"../../../../packages/web-backend/src/Videos/EffectiveVideoRules"
	);
	return {
		Database,
		resolveEffectiveVideoRules,
		Storage: Context.GenericTag("agent-client-content-test/Storage"),
		Videos: Context.GenericTag("agent-client-content-test/Videos"),
	};
});

type Row = Record<string, unknown>;

const videoId = Video.VideoId.make("video");
const principalId = User.UserId.make("owner");
const orgId = Organisation.OrganisationId.make("org");
const isoDate = "2026-10-24T12:00:00.000Z";
const transcriptKey = "owner/video/transcription.vtt";
const wordTranscriptKey = getEditTranscriptObjectKey("owner", "video");

const state = {
	ownerId: "owner",
	transcriptionStatus: null as string | null,
	lockedTranscriptionStatus: undefined as string | null | undefined,
	isScreenshot: false,
	duration: 600 as number | null,
	metadata: { summary: "Kept", sourceName: "Display" } as Row,
	videoSettings: {} as Row,
	scopes: ["caps:read", "caps:write"] as Agent.AgentScope[],
	idempotency: [] as Row[],
	videoUpdates: [] as Row[],
	objects: new Map<string, string>(),
};

function matches(condition: SQL | undefined, row: Row) {
	if (!condition) return true;
	const query = new MySqlDialect().sqlToQuery(condition);
	let parameterIndex = 0;
	return query.sql
		.replaceAll("(", "")
		.replaceAll(")", "")
		.split(" and ")
		.every((clause) => {
			const match = /^`[^`]+`\.`([^`]+)` = \?$/.exec(clause);
			if (!match?.[1]) throw new Error(`Unexpected predicate: ${clause}`);
			return row[match[1]] === query.params[parameterIndex++];
		});
}

const capRow = (): Row => ({
	id: videoId,
	ownerId: state.ownerId,
	ownerName: "Owner",
	orgId,
	name: "Demo recording",
	public: false,
	hasPassword: false,
	duration: state.duration,
	folderId: null,
	createdAt: new Date(isoDate),
	updatedAt: new Date(isoDate),
	width: 1920,
	height: 1080,
	fps: 30,
	source: { type: "desktopMP4" },
	metadata: state.metadata,
	transcriptionStatus: state.transcriptionStatus,
	videoSettings: state.videoSettings,
	organizationSettings: {},
	commentCount: 0,
	reactionCount: 0,
	uploadPhase: null,
	uploadError: null,
});

const lockedRow = (): Row => ({
	id: videoId,
	ownerId: state.ownerId,
	isScreenshot: state.isScreenshot,
	transcriptionStatus:
		state.lockedTranscriptionStatus === undefined
			? state.transcriptionStatus
			: state.lockedTranscriptionStatus,
});

const client = {
	select: (fields?: Record<string, unknown>) => {
		let table: unknown;
		let condition: SQL | undefined;
		const rows = (): Row[] => {
			if (table === Db.videos) {
				if (fields && "commentCount" in fields) return [capRow()];
				const row = lockedRow();
				return [
					Object.fromEntries(
						Object.keys(fields ?? {}).map((key) => [key, row[key]]),
					),
				];
			}
			if (table === Db.agentApiIdempotency) {
				return state.idempotency.filter((row) => matches(condition, row));
			}
			return [];
		};
		const query = {
			from: (value: MySqlTable) => {
				table = value;
				return query;
			},
			innerJoin: () => query,
			leftJoin: () => query,
			where: (value: SQL | undefined) => {
				condition = value;
				return Object.assign(Promise.resolve().then(rows), {
					limit: () =>
						Object.assign(Promise.resolve().then(rows), {
							for: async () => rows(),
						}),
				});
			},
		};
		return query;
	},
	insert: (table: MySqlTable) => ({
		values: (value: Row) => {
			if (
				table === Db.agentApiIdempotency &&
				!state.idempotency.some(
					(row) =>
						row.userId === value.userId &&
						row.operation === value.operation &&
						row.keyHash === value.keyHash,
				)
			) {
				state.idempotency.push({ state: "pending", ...value });
			}
			return Object.assign(Promise.resolve(), {
				onDuplicateKeyUpdate: async () => {},
			});
		},
	}),
	update: (table: MySqlTable) => ({
		set: (patch: Row) => ({
			where: async (condition: SQL | undefined) => {
				if (table === Db.videos) {
					state.videoUpdates.push(patch);
					if (typeof patch.transcriptionStatus === "string") {
						state.transcriptionStatus = patch.transcriptionStatus;
					}
					return [{ affectedRows: 1 }];
				}
				const rows = state.idempotency.filter((row) => matches(condition, row));
				for (const row of rows) Object.assign(row, patch);
				return [{ affectedRows: rows.length }];
			},
		}),
	}),
	delete: () => ({
		where: async (condition: SQL | undefined) => {
			state.idempotency = state.idempotency.filter(
				(row) => !matches(condition, row),
			);
		},
	}),
	transaction: <T>(callback: (tx: DbClient) => Promise<T>) =>
		callback(client as unknown as DbClient),
};

const bucket = {
	getObject: (key: string) =>
		Effect.sync(() => Option.fromNullable(state.objects.get(key))),
	putObject: (key: string, body: string) =>
		Effect.sync(() => {
			state.objects.set(key, body);
		}),
	deleteObject: (key: string) =>
		Effect.sync(() => {
			state.objects.delete(key);
		}),
};

let dispose: () => Promise<void>;
vi.mock("@/lib/agent-server", async () => {
	const { Storage, Videos } = await import("@cap/web-backend");
	return {
		agentApiToHandler: (
			api: Layer.Layer<
				HttpApi.Api,
				never,
				Database | Agent.AgentHttpAuthMiddleware
			>,
		) => {
			const web = HttpApiBuilder.toWebHandler(
				api.pipe(
					Layer.provide(
						Layer.succeed(
							Database,
							Database.make({
								use: (callback) =>
									Effect.tryPromise({
										try: async () => callback(client as unknown as DbClient),
										catch: (cause) => new DatabaseError({ cause }),
									}),
							}),
						),
					),
					Layer.provide(
						Layer.succeed(
							Storage as never,
							{
								getAccessForVideo: () =>
									Effect.succeed([bucket, Option.none()] as const),
							} as never,
						),
					),
					Layer.provide(
						Layer.mock(Videos, {
							_tag: "Videos",
							getByIdForViewing: () =>
								Effect.succeed(
									Option.some([
										new Video.Video({
											id: videoId,
											ownerId: User.UserId.make(state.ownerId),
											orgId,
											name: "Demo recording",
											public: false,
											source: { type: "desktopMP4" },
											metadata: Option.some(state.metadata),
											bucketId: Option.none(),
											storageIntegrationId: Option.none(),
											folderId: Option.none(),
											transcriptionStatus: Option.none(),
											width: Option.some(1920),
											height: Option.some(1080),
											duration: Option.fromNullable(state.duration),
											createdAt: new Date(isoDate),
											updatedAt: new Date(isoDate),
										}),
										Option.none(),
									] as const),
								),
						}),
					),
					Layer.provide(
						Layer.succeed(
							Agent.AgentHttpAuthMiddleware,
							Effect.sync(() =>
								Agent.AgentPrincipal.of({
									id: principalId,
									email: "owner@example.com",
									activeOrganizationId: orgId,
									scopes: new Set(state.scopes),
									tokenId: "token",
									tokenKind: "agent",
									expiresAt: null,
								}),
							),
						),
					),
					Layer.merge(HttpServer.layerContext),
				),
			);
			dispose = web.dispose;
			return web.handler;
		},
	};
});

const { GET, POST, PUT } = await import("@/app/api/v1/[...route]/route");

const headers = (key: string, confirmed = true) => ({
	"Content-Type": "application/json",
	"Idempotency-Key": key,
	...(confirmed ? { "X-Cap-Confirmation": "user" } : {}),
});

const setTranscript = (
	body: unknown,
	key = "set-transcript-key-1",
	confirmed = true,
) =>
	POST(
		new Request("http://localhost/api/v1/caps/video/transcript", {
			method: "POST",
			headers: headers(key, confirmed),
			body: JSON.stringify(body),
		}),
	);

const setChapters = (
	body: unknown,
	key = "set-chapters-key-1",
	confirmed = true,
) =>
	PUT(
		new Request("http://localhost/api/v1/caps/video/chapters", {
			method: "PUT",
			headers: headers(key, confirmed),
			body: JSON.stringify(body),
		}),
	);

const renderSql = (value: unknown) =>
	new MySqlDialect().sqlToQuery(value as SQL);

const cues = [
	{ startMs: 0, endMs: 1_500, text: "  Hello\n  there " },
	{ startMs: 1_500, endMs: 3_250, text: "General Kenobi" },
];
const canonicalVtt = renderAgentVtt([
	{ startMs: 0, endMs: 1_500, text: "Hello there" },
	{ startMs: 1_500, endMs: 3_250, text: "General Kenobi" },
]);

beforeEach(() => {
	state.ownerId = "owner";
	state.transcriptionStatus = null;
	state.lockedTranscriptionStatus = undefined;
	state.isScreenshot = false;
	state.duration = 600;
	state.metadata = { summary: "Kept", sourceName: "Display" };
	state.videoSettings = {};
	state.scopes = ["caps:read", "caps:write"];
	state.idempotency = [];
	state.videoUpdates = [];
	state.objects = new Map([[wordTranscriptKey, "stale-word-transcript"]]);
	mocks.revalidatePath.mockClear();
});
afterAll(() => dispose());

describe("client transcript and chapter contract", () => {
	it("adds both endpoints to the agent management group", () => {
		const group: unknown = Agent.AgentManagementHttpApi;
		expect(HttpApiGroup.isHttpApiGroup(group)).toBe(true);
		const endpoints = (
			group as {
				endpoints: Record<string, { method: string; path: string }>;
			}
		).endpoints;
		expect(endpoints.setTranscript).toMatchObject({
			method: "POST",
			path: "/caps/:id/transcript",
		});
		expect(endpoints.setChapters).toMatchObject({
			method: "PUT",
			path: "/caps/:id/chapters",
		});
		expect(endpoints.replaceTranscript).toMatchObject({
			method: "PUT",
			path: "/caps/:id/transcript",
		});
	});

	it("decodes the request and response shapes", () => {
		const transcript = Schema.decodeUnknownSync(Agent.AgentTranscriptSetInput);
		expect(transcript({ cues })).toEqual({ cues });
		expect(transcript({ vtt: "WEBVTT\n" })).toEqual({ vtt: "WEBVTT\n" });
		expect(transcript({})).toEqual({});
		expect(() => transcript({ vtt: 1 })).toThrow();
		expect(() => transcript({ cues: [{ startMs: 0, endMs: 1 }] })).toThrow();

		const chapters = Schema.decodeUnknownSync(Agent.AgentChaptersSetInput);
		expect(chapters({ chapters: [] })).toEqual({ chapters: [] });
		expect(chapters({ chapters: [{ title: "Intro", startMs: 0 }] })).toEqual({
			chapters: [{ title: "Intro", startMs: 0 }],
		});
		expect(() => chapters({})).toThrow();
		expect(() => chapters({ chapters: [{ title: "Intro" }] })).toThrow();

		const response = Schema.decodeUnknownSync(
			Agent.AgentChaptersUpdateResponse,
		);
		const value = {
			id: "video",
			chapterCount: 2,
			updatedAt: isoDate,
			requestId: "request",
		};
		expect(response(value)).toEqual(value);
		expect(() => response({ ...value, chapterCount: "2" })).toThrow();
	});
});

describe("client transcript input", () => {
	it("requires exactly one of cues or vtt", () => {
		expect(resolveClientTranscriptCues({})).toEqual({
			error: "Provide exactly one of cues or vtt",
		});
		expect(resolveClientTranscriptCues({ cues, vtt: "WEBVTT\n" })).toEqual({
			error: "Provide exactly one of cues or vtt",
		});
		expect(resolveClientTranscriptCues({ cues })).toEqual({ cues });
	});

	it("parses WebVTT with or without hours, ids, settings and tags", () => {
		const vtt = [
			"﻿WEBVTT - client",
			"",
			"NOTE made on device",
			"",
			"intro",
			"00:01.000 --> 00:02.500 align:start",
			"<v Speaker>Hello</v>",
			"there",
			"",
			"01:00:00.000 --> 01:00:01.000",
			"Later",
			"",
		].join("\r\n");
		expect(resolveClientTranscriptCues({ vtt })).toEqual({
			cues: [
				{ startMs: 1_000, endMs: 2_500, text: "Hello\nthere" },
				{ startMs: 3_600_000, endMs: 3_601_000, text: "Later" },
			],
		});
	});

	it("rejects a missing header, no cues and oversize input", () => {
		expect(
			resolveClientTranscriptCues({ vtt: "00:01.000 --> 00:02.000\nHi\n" }),
		).toEqual({ error: "vtt must start with a WEBVTT header" });
		expect(resolveClientTranscriptCues({ vtt: "WEBVTT\n\n" })).toEqual({
			error: "vtt contains no cues",
		});
		expect(
			resolveClientTranscriptCues({
				vtt: `WEBVTT\n${"x".repeat(MAX_CLIENT_TRANSCRIPT_VTT_BYTES)}`,
			}),
		).toEqual({ error: "vtt is too large" });
	});
});

describe("client chapter input", () => {
	const chapter = (startMs: number, title = "Topic") => ({ title, startMs });

	it("converts milliseconds to seconds and trims titles", () => {
		expect(
			normalizeClientChapters(
				[chapter(0, "  Intro "), chapter(12_500, "Demo")],
				600,
			),
		).toEqual({
			chapters: [
				{ title: "Intro", start: 0 },
				{ title: "Demo", start: 12.5 },
			],
		});
		expect(normalizeClientChapters([], 600)).toEqual({ chapters: [] });
	});

	it.each([
		[
			[chapter(0), chapter(0)],
			600,
			"chapters[1].startMs must be greater than the previous chapter's startMs",
		],
		[
			[chapter(5_000), chapter(1_000)],
			600,
			"chapters[1].startMs must be greater than the previous chapter's startMs",
		],
		[
			[chapter(600_000)],
			600,
			"chapters[0].startMs must be before the video ends",
		],
		[[chapter(-1)], 600, "chapters[0].startMs must be a non-negative integer"],
		[[chapter(1.5)], 600, "chapters[0].startMs must be a non-negative integer"],
		[[chapter(0, "   ")], 600, "chapters[0].title must not be blank"],
		[
			[chapter(0, "x".repeat(301))],
			600,
			"chapters[0].title must be 300 characters or fewer",
		],
		[
			Array.from({ length: MAX_CHAPTERS + 1 }, (_, index) => chapter(index)),
			null,
			`Use no more than ${MAX_CHAPTERS} chapters`,
		],
	])("rejects invalid chapters %#", (chapters, duration, error) => {
		expect(normalizeClientChapters(chapters, duration)).toEqual({ error });
	});

	it("skips the end-of-video rule when the duration is unknown", () => {
		for (const duration of [null, 0]) {
			expect(normalizeClientChapters([chapter(900_000)], duration)).toEqual({
				chapters: [{ title: "Topic", start: 900 }],
			});
		}
	});

	it("only touches the chapter keys in metadata", () => {
		const set = renderSql(
			clientChaptersMetadata([{ title: "Intro", start: 1.5 }]),
		);
		expect(set.sql).toBe(
			"JSON_SET(COALESCE(`videos`.`metadata`, JSON_OBJECT()), '$.chapters', CAST(? AS JSON), '$.chaptersManuallyEdited', CAST('true' AS JSON))",
		);
		expect(set.params).toEqual([
			JSON.stringify([{ title: "Intro", start: 1.5 }]),
		]);
		const clear = renderSql(clientChaptersMetadata([]));
		expect(clear.sql).toBe(
			"JSON_REMOVE(COALESCE(`videos`.`metadata`, JSON_OBJECT()), '$.chapters', '$.chaptersManuallyEdited')",
		);
		expect(clear.params).toEqual([]);
	});
});

describe("setTranscript handler", () => {
	it("stores canonical VTT from cues, marks it complete and drops the stale word transcript", async () => {
		const response = await setTranscript({ cues });
		expect(response.status).toBe(200);
		const body = await response.json();
		expect(body).toEqual({
			id: "video",
			revision: createHash("sha256").update(canonicalVtt, "utf8").digest("hex"),
			cueCount: 2,
			updatedAt: expect.any(String),
			requestId: expect.any(String),
		});
		expect(state.objects.get(transcriptKey)).toBe(canonicalVtt);
		expect(canonicalVtt.startsWith("WEBVTT\n\n1\n00:00:00.000 --> ")).toBe(
			true,
		);
		expect(state.objects.has(wordTranscriptKey)).toBe(false);
		expect(state.videoUpdates).toEqual([
			{ transcriptionStatus: "COMPLETE", updatedAt: expect.any(Date) },
		]);
		expect(mocks.revalidatePath).toHaveBeenCalledWith("/s/video");

		const cap = await GET(new Request("http://localhost/api/v1/caps/video"));
		const capabilities = (await cap.json()).capabilities;
		expect(capabilities.transcript).toEqual({ allowed: true, reason: null });
		expect(capabilities.editTranscript).toEqual({
			allowed: true,
			reason: null,
		});
	});

	it("parses client VTT into the server dialect", async () => {
		const vtt = [
			"WEBVTT",
			"",
			"a",
			"00:00.000 --> 00:01.500",
			"Hello",
			"there",
			"",
			"b",
			"00:01.500 --> 00:03.250",
			"General Kenobi",
		].join("\n");
		const response = await setTranscript({ vtt });
		expect(response.status).toBe(200);
		expect(await response.json()).toMatchObject({ cueCount: 2 });
		expect(state.objects.get(transcriptKey)).toBe(canonicalVtt);
	});

	it("replays a repeated request without writing again", async () => {
		const first = await (await setTranscript({ cues })).json();
		state.objects.set(transcriptKey, "changed elsewhere");
		const replay = await setTranscript({ cues });
		expect(replay.status).toBe(200);
		expect(await replay.json()).toEqual(first);
		expect(state.objects.get(transcriptKey)).toBe("changed elsewhere");
		expect(state.videoUpdates).toHaveLength(1);
	});

	it.each([null, "COMPLETE", "ERROR", "SKIPPED", "NO_AUDIO"])(
		"replaces a transcript whose status is %s",
		async (status) => {
			state.transcriptionStatus = status;
			expect((await setTranscript({ cues })).status).toBe(200);
			expect(state.objects.get(transcriptKey)).toBe(canonicalVtt);
		},
	);

	it.each([
		[{}, "Provide exactly one of cues or vtt"],
		[{ cues, vtt: canonicalVtt }, "Provide exactly one of cues or vtt"],
		[{ cues: [] }, "Transcript cues are invalid"],
		[
			{ cues: [{ startMs: 10, endMs: 5, text: "Backwards" }] },
			"Transcript cues are invalid",
		],
		[
			{
				cues: [
					{ startMs: 10, endMs: 20, text: "Second" },
					{ startMs: 0, endMs: 5, text: "First" },
				],
			},
			"Transcript cues are invalid",
		],
		[
			{ cues: [{ startMs: 0, endMs: 5, text: "   " }] },
			"Transcript cues are invalid",
		],
		[{ vtt: "not vtt" }, "vtt must start with a WEBVTT header"],
	])("rejects invalid input %#", async (body, message) => {
		const response = await setTranscript(body);
		expect(response.status).toBe(400);
		expect(await response.json()).toMatchObject({
			code: "INVALID_REQUEST",
			message,
		});
		expect(state.objects.has(transcriptKey)).toBe(false);
		expect(state.videoUpdates).toEqual([]);
	});

	it("refuses while a server transcription is in flight", async () => {
		state.transcriptionStatus = "PROCESSING";
		const response = await setTranscript({ cues });
		expect(response.status).toBe(409);
		expect(await response.json()).toMatchObject({
			code: "NOT_READY",
			retryable: true,
		});
		expect(state.objects.has(transcriptKey)).toBe(false);
		expect(state.idempotency).toEqual([]);
	});

	it("refuses when a server transcription starts before the row is locked", async () => {
		state.lockedTranscriptionStatus = "PROCESSING";
		const response = await setTranscript({ cues });
		expect(response.status).toBe(409);
		expect(await response.json()).toMatchObject({ code: "NOT_READY" });
		expect(state.objects.has(transcriptKey)).toBe(false);
		expect(state.objects.has(wordTranscriptKey)).toBe(true);
		expect(state.videoUpdates).toEqual([]);
		expect(state.idempotency).toEqual([]);
	});

	it("requires explicit user confirmation", async () => {
		const response = await setTranscript(
			{ cues },
			"set-transcript-key-1",
			false,
		);
		expect(response.status).toBe(428);
		expect(await response.json()).toMatchObject({ code: "APPROVAL_REQUIRED" });
		expect(state.objects.has(transcriptKey)).toBe(false);
	});

	it("requires the caps:write scope", async () => {
		state.scopes = ["caps:read"];
		const response = await setTranscript({ cues });
		expect(response.status).toBe(403);
		expect(await response.json()).toMatchObject({
			code: "FORBIDDEN",
			requiredScopes: ["caps:write"],
		});
		expect(state.objects.has(transcriptKey)).toBe(false);
	});

	it("only lets the owner set the transcript", async () => {
		state.ownerId = "someone-else";
		const response = await setTranscript({ cues });
		expect(response.status).toBe(403);
		expect(await response.json()).toMatchObject({ code: "FORBIDDEN" });
		expect(state.objects.size).toBe(1);
		expect(state.videoUpdates).toEqual([]);
	});

	it("respects disabled transcripts", async () => {
		state.videoSettings = { disableTranscript: true };
		const response = await setTranscript({ cues });
		expect(response.status).toBe(403);
		expect(await response.json()).toMatchObject({ code: "CONTENT_DISABLED" });
		expect(state.objects.has(transcriptKey)).toBe(false);
	});

	it("rejects screenshots", async () => {
		state.isScreenshot = true;
		const response = await setTranscript({ cues });
		expect(response.status).toBe(400);
		expect(await response.json()).toMatchObject({
			message: "Screenshots do not have transcripts",
		});
		expect(state.objects.has(transcriptKey)).toBe(false);
	});
});

describe("setChapters handler", () => {
	const chapters = [
		{ title: " Intro ", startMs: 0 },
		{ title: "Demo", startMs: 12_500 },
	];

	it("stores chapters in seconds and marks them manually edited", async () => {
		const response = await setChapters({ chapters });
		expect(response.status).toBe(200);
		expect(await response.json()).toEqual({
			id: "video",
			chapterCount: 2,
			updatedAt: expect.any(String),
			requestId: expect.any(String),
		});
		expect(state.videoUpdates).toHaveLength(1);
		const [update] = state.videoUpdates;
		expect(update?.updatedAt).toEqual(expect.any(Date));
		const metadata = renderSql(update?.metadata);
		expect(metadata.sql).toBe(
			renderSql(
				clientChaptersMetadata([
					{ title: "Intro", start: 0 },
					{ title: "Demo", start: 12.5 },
				]),
			).sql,
		);
		expect(metadata.params).toEqual([
			JSON.stringify([
				{ title: "Intro", start: 0 },
				{ title: "Demo", start: 12.5 },
			]),
		]);
		expect(mocks.revalidatePath).toHaveBeenCalledWith("/s/video");
	});

	it("clears chapters and the manual flag on an empty list", async () => {
		const response = await setChapters({ chapters: [] });
		expect(response.status).toBe(200);
		expect(await response.json()).toMatchObject({ chapterCount: 0 });
		const metadata = renderSql(state.videoUpdates[0]?.metadata);
		expect(metadata.sql).toContain("JSON_REMOVE(");
		expect(metadata.sql).toContain("'$.chapters', '$.chaptersManuallyEdited'");
	});

	it.each([
		[
			[
				{ title: "A", startMs: 1_000 },
				{ title: "B", startMs: 1_000 },
			],
			"chapters[1].startMs must be greater than the previous chapter's startMs",
		],
		[
			[{ title: "End", startMs: 600_000 }],
			"chapters[0].startMs must be before the video ends",
		],
		[
			Array.from({ length: MAX_CHAPTERS + 1 }, (_, index) => ({
				title: "Topic",
				startMs: index * 1_000,
			})),
			`Use no more than ${MAX_CHAPTERS} chapters`,
		],
		[[{ title: " ", startMs: 0 }], "chapters[0].title must not be blank"],
	])("rejects invalid chapters %#", async (body, message) => {
		const response = await setChapters({ chapters: body });
		expect(response.status).toBe(400);
		expect(await response.json()).toMatchObject({
			code: "INVALID_REQUEST",
			message,
		});
		expect(state.videoUpdates).toEqual([]);
	});

	it("respects disabled chapters", async () => {
		state.videoSettings = { disableChapters: true };
		const response = await setChapters({ chapters });
		expect(response.status).toBe(403);
		expect(await response.json()).toMatchObject({ code: "CONTENT_DISABLED" });
		expect(state.videoUpdates).toEqual([]);
	});

	it("checks confirmation, scope and ownership before writing", async () => {
		expect(
			(await setChapters({ chapters }, "set-chapters-key-1", false)).status,
		).toBe(428);
		state.scopes = ["caps:read"];
		expect((await setChapters({ chapters })).status).toBe(403);
		state.scopes = ["caps:read", "caps:write"];
		state.ownerId = "someone-else";
		expect((await setChapters({ chapters })).status).toBe(403);
		expect(state.videoUpdates).toEqual([]);
	});
});

describe("capabilities after client content", () => {
	it("reports transcript and chapters ready from the stored state", () => {
		const capabilities = agentCapabilities({
			isOwner: true,
			hasReadScope: true,
			hasCommentScope: true,
			hasWriteScope: true,
			hasProcessScope: false,
			hasDeleteScope: false,
			passwordRequired: false,
			transcriptStatus: "COMPLETE",
			hasSummary: false,
			hasChapters: true,
			settings: {
				disableSummary: false,
				disableChapters: false,
				disableTranscript: false,
				disableComments: false,
				disableReactions: false,
			},
		});
		expect(capabilities.transcript).toEqual({ allowed: true, reason: null });
		expect(capabilities.chapters).toEqual({ allowed: true, reason: null });
		expect(capabilities.editTranscript).toEqual({
			allowed: true,
			reason: null,
		});
	});
});
