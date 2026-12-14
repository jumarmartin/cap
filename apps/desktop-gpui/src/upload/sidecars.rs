use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cap_project::{ProjectSidecars, RecordingMeta, caption_export, chapters};
use reqwest::{Method, StatusCode};
use serde_json::Value;

use crate::auth::{self, AuthApiError};

const ATTEMPTS: u32 = 3;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SidecarOutcome {
    Sent(u64),
    Nothing,
    Unsupported,
    NotReady,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SidecarReport {
    pub(crate) captions: SidecarOutcome,
    pub(crate) chapters: SidecarOutcome,
}

impl SidecarReport {
    fn log(&self, video_id: &str) {
        for (kind, outcome) in [("captions", &self.captions), ("chapters", &self.chapters)] {
            match outcome {
                SidecarOutcome::Sent(count) => {
                    tracing::info!(video_id, kind, count, "share sidecar sent")
                }
                SidecarOutcome::Nothing => {
                    tracing::debug!(video_id, kind, "share sidecar: nothing to send")
                }
                SidecarOutcome::Unsupported => tracing::info!(
                    video_id,
                    kind,
                    "share sidecar not sent: this Cap server does not accept it"
                ),
                SidecarOutcome::NotReady => tracing::info!(
                    video_id,
                    kind,
                    "share sidecar skipped: the server is transcribing this video"
                ),
                SidecarOutcome::Cancelled => {
                    tracing::debug!(video_id, kind, "share sidecar cancelled")
                }
                SidecarOutcome::Failed(error) => {
                    tracing::warn!(video_id, kind, %error, "share sidecar failed")
                }
            }
        }
    }
}

pub(crate) fn transcript_path(video_id: &str) -> String {
    format!("/api/v1/caps/{video_id}/transcript")
}

pub(crate) fn chapters_path(video_id: &str) -> String {
    format!("/api/v1/caps/{video_id}/chapters")
}

pub(super) async fn send_after_upload(
    project_path: &Path,
    sidecars: Option<ProjectSidecars>,
    cancel: &AtomicBool,
) {
    let Some(video_id) = RecordingMeta::load_for_project(project_path)
        .ok()
        .and_then(|meta| meta.sharing.map(|sharing| sharing.id))
    else {
        tracing::warn!(path = %project_path.display(), "share sidecars skipped: no shared video id");
        return;
    };
    let sidecars = match sidecars {
        Some(sidecars) => sidecars,
        None => {
            let path = project_path.to_path_buf();
            match tokio::task::spawn_blocking(move || project_sidecars(&path)).await {
                Ok(Ok(Some(sidecars))) => sidecars,
                Ok(Ok(None)) => return,
                Ok(Err(error)) => {
                    tracing::warn!(%error, "share sidecars skipped: could not read captions and chapters");
                    return;
                }
                Err(error) => {
                    tracing::warn!(%error, "share sidecars skipped: reading them panicked");
                    return;
                }
            }
        }
    };
    send(&video_id, &sidecars, cancel).await.log(&video_id);
}

fn project_sidecars(project_path: &Path) -> Result<Option<ProjectSidecars>, String> {
    let meta = RecordingMeta::load_for_project(project_path).map_err(|error| error.to_string())?;
    if meta.studio_meta().is_none() {
        return Ok(None);
    }
    let config = meta
        .try_project_config_read_only()
        .map_err(|error| error.to_string())?;
    cap_export::sidecars::load_project_sidecars(
        project_path,
        Some(config),
        crate::export_sidecars::chapter_title,
    )
    .map(Some)
    .map_err(|error| error.to_string())
}

pub(crate) async fn send(
    video_id: &str,
    sidecars: &ProjectSidecars,
    cancel: &AtomicBool,
) -> SidecarReport {
    let captions = if sidecars.cues.is_empty() {
        SidecarOutcome::Nothing
    } else {
        send_one(
            Method::POST,
            &transcript_path(video_id),
            caption_export::cues_json(&sidecars.cues),
            "cueCount",
            sidecars.cues.len() as u64,
            cancel,
        )
        .await
    };
    let chapters = if sidecars.chapters.is_empty() {
        SidecarOutcome::Nothing
    } else {
        send_one(
            Method::PUT,
            &chapters_path(video_id),
            chapters::chapters_json(&sidecars.chapters),
            "chapterCount",
            sidecars.chapters.len() as u64,
            cancel,
        )
        .await
    };
    SidecarReport { captions, chapters }
}

enum Attempt {
    Done(SidecarOutcome),
    Retry(Option<u64>, String),
}

async fn send_one(
    method: Method,
    path: &str,
    body: Value,
    count_key: &str,
    local_count: u64,
    cancel: &AtomicBool,
) -> SidecarOutcome {
    let idempotency_key = crate::store::new_uuid_v4();
    let headers = [
        ("Idempotency-Key", idempotency_key.as_str()),
        ("X-Cap-Confirmation", "user"),
    ];
    let mut attempt = 0;
    loop {
        if cancel.load(Ordering::Acquire) {
            return SidecarOutcome::Cancelled;
        }
        let request =
            auth::authed_request_with_headers(method.clone(), path, Some(body.clone()), &headers);
        let result = match tokio::time::timeout(REQUEST_TIMEOUT, request).await {
            Ok(result) => result,
            Err(_) => Err(AuthApiError::Timeout),
        };
        let (retry_after_ms, error) = match classify(result, count_key, local_count).await {
            Attempt::Done(outcome) => return outcome,
            Attempt::Retry(retry_after_ms, error) => (retry_after_ms, error),
        };
        attempt += 1;
        if attempt >= ATTEMPTS {
            return SidecarOutcome::Failed(error);
        }
        let delay = retry_after_ms
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_millis(200 << attempt))
            .min(MAX_RETRY_DELAY);
        tracing::debug!(path, attempt, %error, ?delay, "share sidecar retrying");
        tokio::time::sleep(delay).await;
    }
}

async fn classify(
    result: Result<reqwest::Response, AuthApiError>,
    count_key: &str,
    local_count: u64,
) -> Attempt {
    let response = match result {
        Ok(response) => response,
        Err(error @ (AuthApiError::Timeout | AuthApiError::Other(_))) => {
            return Attempt::Retry(None, error.to_string());
        }
        Err(error) => return Attempt::Done(SidecarOutcome::Failed(error.to_string())),
    };
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        let count = body
            .get(count_key)
            .and_then(Value::as_u64)
            .unwrap_or(local_count);
        return Attempt::Done(SidecarOutcome::Sent(count));
    }
    if matches!(
        status,
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ) {
        return Attempt::Done(SidecarOutcome::Unsupported);
    }
    let code = body.get("code").and_then(Value::as_str).unwrap_or_default();
    if status == StatusCode::CONFLICT && code == "NOT_READY" {
        return Attempt::Done(SidecarOutcome::NotReady);
    }
    let message = body
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let error = format!("{status} {code} {message}").trim().to_string();
    let retryable = body.get("retryable").and_then(Value::as_bool) == Some(true)
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error();
    if retryable {
        Attempt::Retry(body.get("retryAfterMs").and_then(Value::as_u64), error)
    } else {
        Attempt::Done(SidecarOutcome::Failed(error))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Arc, Mutex};

    use cap_project::{caption_export::Cue, chapters::Chapter};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::super::verify_tests::{API_KEY, MockCap, Scratch, studio_project, virtual_time};
    use super::super::{UploadResult, upload_exported_video};
    use super::*;

    #[derive(Debug, Clone)]
    struct Seen {
        method: String,
        path: String,
        headers: BTreeMap<String, String>,
        body: Value,
    }

    struct FakeCap {
        url: String,
        seen: Arc<Mutex<Vec<Seen>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for FakeCap {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl FakeCap {
        async fn start(replies: Vec<(u16, &'static str)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
            let task = tokio::spawn({
                let seen = seen.clone();
                async move {
                    loop {
                        let Ok((mut stream, _)) = listener.accept().await else {
                            return;
                        };
                        let mut buffer = Vec::new();
                        let mut chunk = [0_u8; 4096];
                        let head_end = loop {
                            let read = stream.read(&mut chunk).await.unwrap();
                            if read == 0 {
                                break None;
                            }
                            buffer.extend_from_slice(&chunk[..read]);
                            if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                                break Some(end + 4);
                            }
                        };
                        let Some(head_end) = head_end else {
                            continue;
                        };
                        let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
                        let mut lines = head.split("\r\n");
                        let mut request_line = lines.next().unwrap_or_default().split(' ');
                        let method = request_line.next().unwrap_or_default().to_string();
                        let path = request_line.next().unwrap_or_default().to_string();
                        let headers: BTreeMap<String, String> = lines
                            .filter_map(|line| line.split_once(':'))
                            .map(|(name, value)| {
                                (name.trim().to_ascii_lowercase(), value.trim().to_string())
                            })
                            .collect();
                        let length: usize = headers
                            .get("content-length")
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(0);
                        while buffer.len() < head_end + length {
                            let read = stream.read(&mut chunk).await.unwrap();
                            if read == 0 {
                                break;
                            }
                            buffer.extend_from_slice(&chunk[..read]);
                        }
                        let body =
                            serde_json::from_slice(&buffer[head_end..]).unwrap_or(Value::Null);
                        seen.lock().unwrap().push(Seen {
                            method,
                            path,
                            headers,
                            body,
                        });
                        let (status, reply) =
                            replies.lock().unwrap().pop_front().unwrap_or((200, "{}"));
                        let response = format!(
                            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                            reply.len()
                        );
                        stream.write_all(response.as_bytes()).await.unwrap();
                        stream.shutdown().await.ok();
                    }
                }
            });
            Self { url, seen, task }
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
    }

    fn sidecars() -> ProjectSidecars {
        ProjectSidecars {
            duration: 6.0,
            cues: vec![
                Cue {
                    start_ms: 500,
                    end_ms: 1650,
                    text: "hello".into(),
                },
                Cue {
                    start_ms: 3000,
                    end_ms: 4150,
                    text: "a < b".into(),
                },
            ],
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

    fn idempotency_key(seen: &Seen) -> &str {
        seen.headers
            .get("idempotency-key")
            .map(String::as_str)
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn captions_and_chapters_are_sent_with_confirmed_idempotent_requests() {
        let server = FakeCap::start(vec![
            (
                200,
                r#"{"id":"vid1","revision":3,"cueCount":2,"updatedAt":"now","requestId":"r1"}"#,
            ),
            (
                200,
                r#"{"id":"vid1","chapterCount":2,"updatedAt":"now","requestId":"r2"}"#,
            ),
        ])
        .await;
        let scratch = Scratch::new("sidecars-sent");
        scratch.sign_in(&server.url);

        let report = send("vid1", &sidecars(), &AtomicBool::new(false)).await;
        assert_eq!(
            report,
            SidecarReport {
                captions: SidecarOutcome::Sent(2),
                chapters: SidecarOutcome::Sent(2),
            }
        );

        let seen = server.seen();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            (seen[0].method.as_str(), seen[0].path.as_str()),
            ("POST", "/api/v1/caps/vid1/transcript")
        );
        assert_eq!(
            seen[0].body,
            serde_json::json!({"cues": [
                {"startMs": 500, "endMs": 1650, "text": "hello"},
                {"startMs": 3000, "endMs": 4150, "text": "a < b"},
            ]})
        );
        assert_eq!(
            (seen[1].method.as_str(), seen[1].path.as_str()),
            ("PUT", "/api/v1/caps/vid1/chapters")
        );
        assert_eq!(
            seen[1].body,
            serde_json::json!({"chapters": [
                {"title": "Intro", "startMs": 0},
                {"title": "Demo", "startMs": 2500},
            ]})
        );
        for request in &seen {
            assert_eq!(
                request.headers.get("authorization").map(String::as_str),
                Some(format!("Bearer {API_KEY}").as_str())
            );
            assert_eq!(
                request
                    .headers
                    .get("x-cap-confirmation")
                    .map(String::as_str),
                Some("user")
            );
            assert_eq!(
                request.headers.get("content-type").map(String::as_str),
                Some("application/json")
            );
            let key = idempotency_key(request);
            assert!((8..=128).contains(&key.len()), "{key}");
            assert!(
                key.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
                "{key}"
            );
        }
        assert_ne!(idempotency_key(&seen[0]), idempotency_key(&seen[1]));
    }

    #[tokio::test]
    async fn servers_without_the_endpoints_are_unsupported_not_failures() {
        let server = FakeCap::start(vec![(404, "Not found"), (405, "")]).await;
        let scratch = Scratch::new("sidecars-unsupported");
        scratch.sign_in(&server.url);

        let report = send("vid2", &sidecars(), &AtomicBool::new(false)).await;
        assert_eq!(
            report,
            SidecarReport {
                captions: SidecarOutcome::Unsupported,
                chapters: SidecarOutcome::Unsupported,
            }
        );
        assert_eq!(server.seen().len(), 2);
    }

    #[tokio::test]
    async fn a_running_server_transcription_is_skipped_and_retries_keep_their_key() {
        let server = FakeCap::start(vec![
            (
                409,
                r#"{"code":"NOT_READY","message":"busy","retryable":true,"retryAfterMs":2000,"requestId":"r"}"#,
            ),
            (
                503,
                r#"{"code":"TEMPORARY_UNAVAILABLE","message":"retry","retryable":true,"retryAfterMs":1,"requestId":"r"}"#,
            ),
            (200, r#"{"id":"vid3","chapterCount":2}"#),
        ])
        .await;
        let scratch = Scratch::new("sidecars-retry");
        scratch.sign_in(&server.url);

        let report = send("vid3", &sidecars(), &AtomicBool::new(false)).await;
        assert_eq!(
            report,
            SidecarReport {
                captions: SidecarOutcome::NotReady,
                chapters: SidecarOutcome::Sent(2),
            }
        );
        let seen = server.seen();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[1].path, "/api/v1/caps/vid3/chapters");
        assert_eq!(seen[2].path, "/api/v1/caps/vid3/chapters");
        assert_eq!(idempotency_key(&seen[1]), idempotency_key(&seen[2]));
    }

    #[tokio::test]
    async fn rejected_requests_fail_without_retrying() {
        let server = FakeCap::start(vec![
            (
                400,
                r#"{"code":"INVALID_REQUEST","message":"bad cue","retryable":false}"#,
            ),
            (403, r#"{"code":"FORBIDDEN","message":"no"}"#),
        ])
        .await;
        let scratch = Scratch::new("sidecars-rejected");
        scratch.sign_in(&server.url);

        let report = send("vid4", &sidecars(), &AtomicBool::new(false)).await;
        assert!(
            matches!(&report.captions, SidecarOutcome::Failed(error) if error.contains("INVALID_REQUEST"))
        );
        assert!(
            matches!(&report.chapters, SidecarOutcome::Failed(error) if error.contains("FORBIDDEN"))
        );
        assert_eq!(server.seen().len(), 2);
    }

    #[tokio::test]
    async fn nothing_is_sent_without_captions_or_markers_or_after_cancel() {
        let server = FakeCap::start(Vec::new()).await;
        let scratch = Scratch::new("sidecars-nothing");
        scratch.sign_in(&server.url);

        let report = send("vid5", &ProjectSidecars::default(), &AtomicBool::new(false)).await;
        assert_eq!(
            report,
            SidecarReport {
                captions: SidecarOutcome::Nothing,
                chapters: SidecarOutcome::Nothing,
            }
        );
        let report = send("vid5", &sidecars(), &AtomicBool::new(true)).await;
        assert_eq!(
            report,
            SidecarReport {
                captions: SidecarOutcome::Cancelled,
                chapters: SidecarOutcome::Cancelled,
            }
        );
        assert!(server.seen().is_empty());
    }

    #[test]
    fn a_studio_share_sends_sidecars_after_the_upload_and_a_stock_server_does_not_fail_it() {
        ffmpeg::init().unwrap();
        let scratch = Scratch::new("studio_share_sidecars");
        virtual_time(async {
            let mock = MockCap::start(Vec::new()).await;
            scratch.sign_in(&mock.url);
            let project = studio_project(&scratch.0);
            let result = upload_exported_video(
                project.clone(),
                None,
                Some(sidecars()),
                |_| {},
                Arc::new(AtomicBool::new(false)),
            )
            .await;
            assert!(matches!(result, Ok(UploadResult::Success(_))), "{result:?}");
            let video_id = RecordingMeta::load_for_project(&project)
                .unwrap()
                .sharing
                .unwrap()
                .id;
            assert_eq!(mock.responses("POST", &transcript_path(&video_id)).len(), 1);
            assert_eq!(mock.responses("PUT", &chapters_path(&video_id)).len(), 1);
            let timeline = mock.timeline();
            let lines = timeline.lines().collect::<Vec<_>>();
            let [.., captions, chapters] = lines.as_slice() else {
                panic!("{timeline}");
            };
            assert!(
                captions.contains("404 POST /api/v1/caps/")
                    && chapters.contains("404 PUT /api/v1/caps/"),
                "sidecars must follow the video and thumbnail:\n{timeline}"
            );
        });
    }
}
