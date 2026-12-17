//! Bounded HTTPS download helper for the offline Whisper engine and models.
//!
//! Production URLs are fixed HTTPS constants; plain HTTP is accepted only for
//! loopback hosts so tests can use a local TCP mock server. Downloads stream in
//! 64 KiB chunks to `<file>.part`, support cancellation via the progress
//! callback, validate the exact byte size when pinned, and atomically rename
//! into place only after the full body is written.

use crate::client::sanitize_error_text;
use crate::is_allowed_base_url;
use crate::ProviderError;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const WHISPER_ENGINE_URL: &str =
    "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip";
pub const WHISPER_ENGINE_EXPECTED_BYTES: u64 = 9_168_428;
pub const WHISPER_ENGINE_SHA256: &str =
    "ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b";
/// Upper bound for the engine zip (~8.7 MiB in practice).
pub const WHISPER_ENGINE_MAX_BYTES: u64 = 64 * 1024 * 1024;

const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(60);
const DOWNLOAD_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;
const DOWNLOAD_REDIRECTS: u32 = 5;
const DOWNLOAD_ERROR_BODY_LIMIT: usize = 4 * 1024;

/// A pinned offline Whisper GGML model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfflineModelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub file_name: &'static str,
    pub url: &'static str,
    pub expected_bytes: u64,
    pub size_mb: u32,
}

pub static OFFLINE_MODELS: [OfflineModelSpec; 3] = [
    OfflineModelSpec {
        id: "base",
        label: "Base · rápido",
        file_name: "ggml-base-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base-q5_1.bin",
        expected_bytes: 59_707_625,
        size_mb: 60,
    },
    OfflineModelSpec {
        id: "small",
        label: "Small · equilibrado",
        file_name: "ggml-small-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin",
        expected_bytes: 190_085_487,
        size_mb: 190,
    },
    OfflineModelSpec {
        id: "turbo",
        label: "Turbo · melhor precisão (GPU recomendado)",
        file_name: "ggml-large-v3-turbo-q5_0.bin",
        url:
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin",
        expected_bytes: 574_041_195,
        size_mb: 574,
    },
];

/// Look up a pinned offline model by id (case-insensitive, trimmed).
pub fn find_offline_model(id: &str) -> Option<&'static OfflineModelSpec> {
    let normalized = id.trim().to_ascii_lowercase();
    OFFLINE_MODELS.iter().find(|spec| spec.id == normalized)
}

/// Normalize an offline model id, falling back to `base` when unknown.
pub fn normalize_offline_model(id: &str) -> &'static str {
    find_offline_model(id).map_or("base", |spec| spec.id)
}

/// Size policy for a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectedSize {
    /// The downloaded body must be exactly this many bytes.
    Exact(u64),
    /// The downloaded body must be non-empty and at most this many bytes.
    AtMost(u64),
}

/// Result of a completed or cancelled download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadOutcome {
    Complete { bytes: u64 },
    Cancelled { bytes: u64 },
}

/// Download percentage clamped to `0..=100`.
pub fn download_percent(downloaded: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    let pct = (u128::from(downloaded.min(total)) * 100) / u128::from(total);
    pct.min(100) as u8
}

/// Remote downloads must be HTTPS; plain HTTP is accepted only for loopback
/// hosts (tests). Query strings, fragments, userinfo and whitespace are
/// rejected so fixed asset URLs stay deterministic.
pub fn validate_download_url(url: &str) -> bool {
    if url.is_empty() || url.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return false;
    }
    if url.contains('?') || url.contains('#') {
        return false;
    }
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    is_allowed_base_url(url)
}

fn url_authority(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return None;
    }
    Some((scheme, authority, &rest[authority.len()..]))
}

/// Resolve a redirect `Location` against the current URL. Supports absolute
/// URLs, protocol-relative URLs, root-relative paths and simple relative paths.
fn resolve_redirect_url(current: &str, location: &str) -> Option<String> {
    let location = location.trim();
    if location.is_empty()
        || location
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        || location.contains('#')
    {
        return None;
    }
    if location.starts_with("https://") || location.starts_with("http://") {
        return Some(location.to_string());
    }
    if location.contains("://") {
        return None;
    }
    let (scheme, authority, after) = url_authority(current)?;
    if location.starts_with("//") {
        return Some(format!("{scheme}:{location}"));
    }
    let origin = format!("{scheme}://{authority}");
    if location.starts_with('/') {
        return Some(format!("{origin}{location}"));
    }
    let path = after.split(['?', '#']).next().unwrap_or("");
    let base_dir = match path.rfind('/') {
        Some(index) => &path[..=index],
        None => "/",
    };
    Some(format!("{origin}{base_dir}{location}"))
}

/// Redirect targets may carry a query string (CDN signed URLs) but must never
/// downgrade a remote HTTPS asset to plain HTTP, carry userinfo or a fragment.
/// Loopback HTTP is allowed only when the initial URL itself was loopback.
fn validate_redirect_url(target: &str, initial_was_loopback: bool) -> bool {
    if target.is_empty()
        || target
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        || target.contains('#')
    {
        return false;
    }
    if let Some(rest) = target.strip_prefix("https://") {
        let authority = rest.split(['/', '?']).next().unwrap_or("");
        return !authority.is_empty() && !authority.contains('@');
    }
    if target.starts_with("http://") {
        if !initial_was_loopback {
            return false;
        }
        let Some((_, authority, _)) = url_authority(target) else {
            return false;
        };
        if authority.contains('@') {
            return false;
        }
        return is_allowed_base_url(target);
    }
    false
}

fn part_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

fn read_error_body(response: ureq::Response, limit: usize) -> String {
    let mut bytes = Vec::new();
    let _ = response
        .into_reader()
        .take(limit as u64)
        .read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

fn sanitize_download_error(message: &str) -> ProviderError {
    ProviderError::Network(sanitize_error_text(message, None))
}

/// Blocking download of `url` into `dest`.
///
/// The body is streamed into `<dest>.part`; `on_progress(downloaded, total)`
/// is called after every chunk and returning `false` cancels the download
/// (deleting the `.part` file and returning [`DownloadOutcome::Cancelled`]).
/// On any error the `.part` file is deleted and the destination is never
/// replaced. On success the `.part` file is renamed atomically to `dest`.
pub fn download_to_file<F>(
    url: &str,
    dest: &Path,
    size: ExpectedSize,
    mut on_progress: F,
) -> Result<DownloadOutcome, ProviderError>
where
    F: FnMut(u64, u64) -> bool,
{
    if !validate_download_url(url) {
        return Err(ProviderError::InvalidBaseUrl(
            "invalid download URL (use https or loopback http without query/fragment)".to_string(),
        ));
    }
    let (limit, exact) = match size {
        ExpectedSize::Exact(bytes) => (bytes, Some(bytes)),
        ExpectedSize::AtMost(bytes) => (bytes, None),
    };
    if limit == 0 {
        return Err(ProviderError::Api(
            "invalid download size limit".to_string(),
        ));
    }
    let part = part_path(dest);
    let _ = fs::remove_file(&part);

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout_read(DOWNLOAD_READ_TIMEOUT)
        .timeout_write(DOWNLOAD_WRITE_TIMEOUT)
        .redirects(0)
        .user_agent("multidive-ai/0.1")
        .build();
    let initial_was_loopback = url.starts_with("http://");
    let mut current_url = url.to_string();
    let mut redirects: u32 = 0;
    let response = loop {
        let response = match agent.get(&current_url).call() {
            Ok(response) => response,
            Err(ureq::Error::Status(status, response)) => {
                let body = read_error_body(response, DOWNLOAD_ERROR_BODY_LIMIT);
                return Err(ProviderError::Http {
                    status,
                    body: sanitize_error_text(&body, None),
                });
            }
            Err(err) => {
                return Err(sanitize_download_error(&format!(
                    "download request failed: {err}"
                )));
            }
        };
        let status = response.status();
        if (300..400).contains(&status) {
            if redirects >= DOWNLOAD_REDIRECTS {
                return Err(ProviderError::Api(format!(
                    "download redirect limit exceeded ({DOWNLOAD_REDIRECTS})"
                )));
            }
            let Some(location) = response.header("Location").map(str::to_string) else {
                return Err(ProviderError::Api(
                    "invalid download redirect: missing Location header".to_string(),
                ));
            };
            let Some(next_url) = resolve_redirect_url(&current_url, &location) else {
                return Err(ProviderError::Api(
                    "invalid download redirect location".to_string(),
                ));
            };
            if !validate_redirect_url(&next_url, initial_was_loopback) {
                return Err(ProviderError::Api(
                    "blocked download redirect target (https required; no userinfo/fragments)"
                        .to_string(),
                ));
            }
            redirects += 1;
            current_url = next_url;
            continue;
        }
        if status != 200 {
            return Err(ProviderError::Http {
                status,
                body: "unexpected download status".to_string(),
            });
        }
        break response;
    };
    let content_length = response
        .header("Content-Length")
        .and_then(|value| value.trim().parse::<u64>().ok());
    if let Some(expected) = exact {
        if let Some(len) = content_length {
            if len != expected {
                return Err(ProviderError::Api(format!(
                    "unexpected download size: expected {expected} bytes, server reported {len}"
                )));
            }
        }
    } else if let Some(len) = content_length {
        if len > limit {
            return Err(ProviderError::Api(format!(
                "download exceeds the {limit} byte limit"
            )));
        }
    }
    let total_for_progress = match exact {
        Some(expected) => expected,
        None => content_length.unwrap_or(limit),
    };

    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| {
                sanitize_download_error(&format!("failed to create download directory: {err}"))
            })?;
        }
    }
    let mut file = File::create(&part).map_err(|err| {
        sanitize_download_error(&format!("failed to create partial download file: {err}"))
    })?;
    let mut reader = response.into_reader();
    let mut buffer = vec![0_u8; DOWNLOAD_CHUNK_BYTES];
    let mut downloaded: u64 = 0;

    let result: Result<DownloadOutcome, ProviderError> = (|| {
        loop {
            let read = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(sanitize_download_error(&format!(
                        "download read failed: {err}"
                    )));
                }
            };
            downloaded = downloaded.saturating_add(read as u64);
            let too_big = match exact {
                Some(expected) => downloaded > expected,
                None => downloaded > limit,
            };
            if too_big {
                return Err(ProviderError::Api(match exact {
                    Some(expected) => {
                        format!("download size mismatch: exceeds expected {expected} bytes")
                    }
                    None => format!("download exceeds the {limit} byte limit"),
                }));
            }
            file.write_all(&buffer[..read]).map_err(|err| {
                sanitize_download_error(&format!("failed to write download: {err}"))
            })?;
            if !on_progress(downloaded, total_for_progress) {
                return Ok(DownloadOutcome::Cancelled { bytes: downloaded });
            }
        }
        file.flush()
            .map_err(|err| sanitize_download_error(&format!("failed to flush download: {err}")))?;
        match exact {
            Some(expected) if downloaded != expected => Err(ProviderError::Api(format!(
                "download size mismatch: expected {expected} bytes, got {downloaded}"
            ))),
            None if downloaded == 0 => {
                Err(ProviderError::Api("download returned no data".to_string()))
            }
            _ => Ok(DownloadOutcome::Complete { bytes: downloaded }),
        }
    })();

    drop(buffer);
    drop(reader);
    drop(file);
    match &result {
        Ok(DownloadOutcome::Complete { .. }) => {
            if dest.exists() {
                let _ = fs::remove_file(dest);
            }
            if let Err(err) = fs::rename(&part, dest) {
                let _ = fs::remove_file(&part);
                return Err(sanitize_download_error(&format!(
                    "failed to finalize download: {err}"
                )));
            }
        }
        _ => {
            let _ = fs::remove_file(&part);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn read_http_request_head(stream: &mut TcpStream) -> String {
        let mut raw = Vec::new();
        let mut buf = [0_u8; 1024];
        loop {
            let read = stream.read(&mut buf).expect("read request");
            assert!(read > 0, "client closed before sending headers");
            raw.extend_from_slice(&buf[..read]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let end = pos + 4;
                return String::from_utf8_lossy(&raw[..end]).into_owned();
            }
        }
    }

    fn http_response(status: &str, headers: &[(&str, String)], body: &[u8]) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {status}\r\n");
        for (name, value) in headers {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
        out.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ));
        let mut out = out.into_bytes();
        out.extend_from_slice(body);
        out
    }

    /// Serves one response per accepted connection, in order.
    fn spawn_sequence_server(
        responses: Vec<Vec<u8>>,
    ) -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let port = listener.local_addr().expect("local addr").port();
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener.accept().expect("accept");
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .expect("set read timeout");
                stream
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .expect("set write timeout");
                let head = read_http_request_head(&mut stream);
                let _ = tx.send(head);
                let _ = stream.write_all(&response);
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });
        (format!("http://127.0.0.1:{port}"), rx, handle)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mda-provider-download-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn offline_model_constants_are_pinned() {
        assert_eq!(OFFLINE_MODELS.len(), 3);
        let base = find_offline_model(" Base ").expect("base");
        assert_eq!(base.id, "base");
        assert_eq!(base.file_name, "ggml-base-q5_1.bin");
        assert_eq!(base.expected_bytes, 59_707_625);
        let small = find_offline_model("small").expect("small");
        assert_eq!(small.file_name, "ggml-small-q5_1.bin");
        assert_eq!(small.expected_bytes, 190_085_487);
        let turbo = find_offline_model("turbo").expect("turbo");
        assert_eq!(turbo.file_name, "ggml-large-v3-turbo-q5_0.bin");
        assert_eq!(turbo.expected_bytes, 574_041_195);
        for spec in &OFFLINE_MODELS {
            assert!(spec.url.starts_with("https://"), "url: {}", spec.url);
            assert!(validate_download_url(spec.url), "url: {}", spec.url);
            assert!(spec.size_mb > 0);
            assert!(!spec.label.is_empty());
        }
        assert!(find_offline_model("bogus").is_none());
        assert_eq!(normalize_offline_model("bogus"), "base");
        assert_eq!(normalize_offline_model("TURBO"), "turbo");
        assert!(WHISPER_ENGINE_URL.starts_with("https://"));
        assert!(validate_download_url(WHISPER_ENGINE_URL));
        assert_eq!(WHISPER_ENGINE_EXPECTED_BYTES, 9_168_428);
        assert_eq!(WHISPER_ENGINE_SHA256.len(), 64);
        assert!(WHISPER_ENGINE_SHA256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(WHISPER_ENGINE_MAX_BYTES, 64 * 1024 * 1024);
    }

    #[test]
    fn validates_download_urls() {
        for url in [
            "https://example.com/file.bin",
            "http://127.0.0.1:8080/file.bin",
            "http://localhost:8080/file.bin",
        ] {
            assert!(validate_download_url(url), "expected allowed: {url}");
        }
        for url in [
            "http://example.com/file.bin",
            "http://user@localhost:8080/file.bin",
            "https://user@example.com/file.bin",
            "https://example.com/file.bin?token=1",
            "https://example.com/file.bin#frag",
            "ftp://127.0.0.1/file.bin",
            "https://",
            "https://example.com/bad path.bin",
            "",
        ] {
            assert!(!validate_download_url(url), "expected rejected: {url}");
        }
    }

    #[test]
    fn percent_and_outcome_helpers() {
        assert_eq!(download_percent(0, 100), 0);
        assert_eq!(download_percent(50, 100), 50);
        assert_eq!(download_percent(100, 100), 100);
        assert_eq!(download_percent(200, 100), 100);
        assert_eq!(download_percent(50, 0), 0);
        let cancelled = DownloadOutcome::Cancelled { bytes: 7 };
        assert_eq!(cancelled, DownloadOutcome::Cancelled { bytes: 7 });
    }

    #[test]
    fn downloads_bytes_with_progress_and_renames_atomically() {
        let body: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let response = http_response("200 OK", &[], &body);
        let (base_url, _rx, handle) = spawn_sequence_server(vec![response]);
        let dir = temp_dir("ok");
        let dest = dir.join("model.bin");
        let mut calls: Vec<(u64, u64)> = Vec::new();
        let outcome = download_to_file(
            &format!("{base_url}/ggml-base.bin"),
            &dest,
            ExpectedSize::Exact(body.len() as u64),
            |downloaded, total| {
                calls.push((downloaded, total));
                true
            },
        )
        .expect("download succeeds");
        handle.join().expect("server thread");
        assert_eq!(
            outcome,
            DownloadOutcome::Complete {
                bytes: body.len() as u64
            }
        );
        assert_eq!(fs::read(&dest).expect("dest"), body);
        assert!(!part_path(&dest).exists(), ".part must be removed");
        assert!(!calls.is_empty());
        assert_eq!(
            calls.last().copied(),
            Some((body.len() as u64, body.len() as u64))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_callback_aborts_and_deletes_part() {
        let body = vec![7_u8; 200_000];
        let response = http_response("200 OK", &[], &body);
        let (base_url, _rx, handle) = spawn_sequence_server(vec![response]);
        let dir = temp_dir("cancel");
        let dest = dir.join("model.bin");
        let outcome = download_to_file(
            &format!("{base_url}/model.bin"),
            &dest,
            ExpectedSize::Exact(body.len() as u64),
            |_downloaded, _total| false,
        )
        .expect("cancel is not an error");
        handle.join().expect("server thread");
        match outcome {
            DownloadOutcome::Cancelled { bytes } => assert!(bytes > 0),
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn size_mismatch_fails_and_deletes_part() {
        // Close-delimited body without Content-Length: the mismatch is only
        // detected at EOF after streaming.
        let response = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nshort".to_vec();
        let (base_url, _rx, handle) = spawn_sequence_server(vec![response]);
        let dir = temp_dir("mismatch");
        let dest = dir.join("model.bin");
        let err = download_to_file(
            &format!("{base_url}/model.bin"),
            &dest,
            ExpectedSize::Exact(1000),
            |_, _| true,
        )
        .expect_err("size mismatch must fail");
        handle.join().expect("server thread");
        match err {
            ProviderError::Api(message) => assert!(message.contains("size mismatch"), "{message}"),
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());

        // Content-Length mismatch is rejected before writing.
        let response = http_response("200 OK", &[], b"tiny");
        let (base_url, _rx, handle) = spawn_sequence_server(vec![response]);
        let err = download_to_file(
            &format!("{base_url}/model.bin"),
            &dest,
            ExpectedSize::Exact(1000),
            |_, _| true,
        )
        .expect_err("content-length mismatch must fail");
        handle.join().expect("server thread");
        assert!(matches!(err, ProviderError::Api(_)));
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn at_most_download_enforces_limit() {
        let body = vec![1_u8; 2048];
        let response = http_response("200 OK", &[], &body);
        let (base_url, _rx, handle) = spawn_sequence_server(vec![response]);
        let dir = temp_dir("limit");
        let dest = dir.join("engine.zip");
        let err = download_to_file(
            &format!("{base_url}/engine.zip"),
            &dest,
            ExpectedSize::AtMost(1024),
            |_, _| true,
        )
        .expect_err("oversized download must fail");
        handle.join().expect("server thread");
        assert!(matches!(err, ProviderError::Api(_)));
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_error_body_is_sanitized() {
        let response = http_response(
            "404 Not Found",
            &[],
            b"denied Bearer hidden-token-value sk-secretvalue123456",
        );
        let (base_url, _rx, handle) = spawn_sequence_server(vec![response]);
        let dir = temp_dir("http-error");
        let dest = dir.join("model.bin");
        let err = download_to_file(
            &format!("{base_url}/model.bin"),
            &dest,
            ExpectedSize::Exact(10),
            |_, _| true,
        )
        .expect_err("404 is an error");
        handle.join().expect("server thread");
        match &err {
            ProviderError::Http { status, body } => {
                assert_eq!(*status, 404);
                assert!(!body.contains("hidden-token-value"), "body: {body}");
                assert!(!body.contains("sk-secretvalue123456"), "body: {body}");
                assert!(body.contains("[redacted]"), "body: {body}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn follows_redirects_before_downloading() {
        let body = b"redirected-payload".to_vec();
        let redirect = {
            let mut out = String::from(
                "HTTP/1.1 302 Found\r\nLocation: /final.bin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .into_bytes();
            out.shrink_to_fit();
            out
        };
        let final_response = http_response("200 OK", &[], &body);
        let (base_url, rx, handle) = spawn_sequence_server(vec![redirect, final_response]);
        let dir = temp_dir("redirect");
        let dest = dir.join("model.bin");
        let outcome = download_to_file(
            &format!("{base_url}/start.bin"),
            &dest,
            ExpectedSize::Exact(body.len() as u64),
            |_, _| true,
        )
        .expect("redirected download succeeds");
        handle.join().expect("server thread");
        assert_eq!(
            outcome,
            DownloadOutcome::Complete {
                bytes: body.len() as u64
            }
        );
        assert_eq!(fs::read(&dest).expect("dest"), body);
        let first = rx.try_recv().expect("first request");
        let second = rx.try_recv().expect("second request");
        assert!(first.starts_with("GET /start.bin HTTP/1.1"));
        assert!(second.starts_with("GET /final.bin HTTP/1.1"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn redirect_resolution_and_validation_reject_downgrade_and_allow_query() {
        assert_eq!(
            resolve_redirect_url("https://example.com/a/start.bin?x=1", "/next.bin?y=2").as_deref(),
            Some("https://example.com/next.bin?y=2")
        );
        assert_eq!(
            resolve_redirect_url("https://example.com/a/start.bin", "next.bin").as_deref(),
            Some("https://example.com/a/next.bin")
        );
        assert_eq!(
            resolve_redirect_url("https://example.com/a/start.bin", "//cdn.example.com/f")
                .as_deref(),
            Some("https://cdn.example.com/f")
        );
        assert_eq!(
            resolve_redirect_url(
                "https://example.com/a/start.bin",
                "https://cdn.example.com/f?t=1"
            )
            .as_deref(),
            Some("https://cdn.example.com/f?t=1")
        );
        assert!(resolve_redirect_url("https://example.com/a", "bad path").is_none());
        assert!(resolve_redirect_url("https://example.com/a", "/f#frag").is_none());
        assert!(resolve_redirect_url("https://example.com/a", "").is_none());

        assert!(validate_redirect_url(
            "https://cdn.example.com/file.bin?token=1",
            false
        ));
        assert!(validate_redirect_url(
            "http://127.0.0.1:8080/file.bin?token=1",
            true
        ));
        // Downgrade: HTTPS initial URL can never redirect to HTTP (even loopback).
        assert!(!validate_redirect_url(
            "http://127.0.0.1:8080/file.bin",
            false
        ));
        assert!(!validate_redirect_url(
            "http://cdn.example.com/file.bin",
            false
        ));
        // Loopback HTTP initial URL may only redirect to loopback HTTP.
        assert!(!validate_redirect_url(
            "http://cdn.example.com/file.bin",
            true
        ));
        assert!(!validate_redirect_url(
            "https://user@example.com/file.bin",
            true
        ));
        assert!(!validate_redirect_url(
            "http://user@127.0.0.1:8080/file.bin",
            true
        ));
        assert!(!validate_redirect_url(
            "https://example.com/file.bin#frag",
            true
        ));
        assert!(!validate_redirect_url("ftp://example.com/file.bin", true));
    }

    fn redirect_response(location: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes()
    }

    #[test]
    fn redirect_follows_query_string_location() {
        let body = b"query-ok".to_vec();
        let (base_url, rx, handle) = spawn_sequence_server(vec![
            redirect_response("/final.bin?token=abc&sig=1"),
            http_response("200 OK", &[], &body),
        ]);
        let dir = temp_dir("redirect-query");
        let dest = dir.join("model.bin");
        let outcome = download_to_file(
            &format!("{base_url}/start.bin"),
            &dest,
            ExpectedSize::Exact(body.len() as u64),
            |_, _| true,
        )
        .expect("redirect with query succeeds");
        handle.join().expect("server thread");
        assert_eq!(
            outcome,
            DownloadOutcome::Complete {
                bytes: body.len() as u64
            }
        );
        assert_eq!(fs::read(&dest).expect("dest"), body);
        let _ = rx.try_recv().expect("first request");
        let second = rx.try_recv().expect("second request");
        assert!(second.starts_with("GET /final.bin?token=abc&sig=1 HTTP/1.1"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn redirect_rejects_disallowed_target_and_invalid_location() {
        for location in [
            "http://example.com/file.bin",
            "https://user@example.com/file.bin",
            "ftp://example.com/file.bin",
            "/file.bin#frag",
        ] {
            let (base_url, _rx, handle) = spawn_sequence_server(vec![redirect_response(location)]);
            let dir = temp_dir("redirect-blocked");
            let dest = dir.join("model.bin");
            let err = download_to_file(
                &format!("{base_url}/start.bin"),
                &dest,
                ExpectedSize::Exact(10),
                |_, _| true,
            )
            .expect_err("disallowed redirect must fail");
            handle.join().expect("server thread");
            assert!(
                matches!(err, ProviderError::Api(_)),
                "unexpected error for {location}: {err:?}"
            );
            assert!(!dest.exists());
            let _ = fs::remove_dir_all(&dir);
        }
        let missing_location =
            b"HTTP/1.1 302 Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let (base_url, _rx, handle) = spawn_sequence_server(vec![missing_location]);
        let dir = temp_dir("redirect-missing");
        let dest = dir.join("model.bin");
        let err = download_to_file(
            &format!("{base_url}/start.bin"),
            &dest,
            ExpectedSize::Exact(10),
            |_, _| true,
        )
        .expect_err("missing Location must fail");
        handle.join().expect("server thread");
        assert!(matches!(err, ProviderError::Api(_)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn redirect_hop_limit_is_enforced() {
        let responses = (0..=DOWNLOAD_REDIRECTS)
            .map(|_| redirect_response("/loop.bin"))
            .collect::<Vec<_>>();
        let (base_url, _rx, handle) = spawn_sequence_server(responses);
        let dir = temp_dir("redirect-hops");
        let dest = dir.join("model.bin");
        let err = download_to_file(
            &format!("{base_url}/start.bin"),
            &dest,
            ExpectedSize::Exact(10),
            |_, _| true,
        )
        .expect_err("redirect loop must hit hop limit");
        handle.join().expect("server thread");
        match err {
            ProviderError::Api(message) => assert!(message.contains("redirect limit"), "{message}"),
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(!dest.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
