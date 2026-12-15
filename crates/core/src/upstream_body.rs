#![forbid(unsafe_code)]

//! Bounded reads of upstream HTTP response bodies.
//!
//! `Response::bytes()` / `text()` / `json()` buffer the whole body
//! with no size bound: a hostile or compromised upstream (or a
//! misbehaving proxy in front of one) can stream gigabytes into
//! memory and OOM the process. Every buffered upstream read goes
//! through the helpers here instead: chunks are accumulated under
//! a hard cap and an over-cap body surfaces as an error — never a
//! silent truncation that would corrupt parsing. The one oracle
//! site that deliberately truncates (the ChatGPT image SSE read,
//! 16 MiB) uses [`read_body_prefix`], which stops reading at the
//! cap instead of buffering the full body first.
//!
//! Caps align with the bounds already in the codebase:
//! [`MAX_UPSTREAM_BODY_BYTES`] matches the 32 MiB decompressed
//! frame cap (`precise_media::MAX_DECOMPRESSED_FRAME_BYTES`) and
//! the ACP line cap; [`MAX_UPSTREAM_MEDIA_BYTES`] matches the
//! 128 MiB client request-body cap (`guard::DEFAULT_MAX_CLIENT_BODY`)
//! and stays above the existing 100 MiB artifact post-checks;
//! [`MAX_UPSTREAM_DOWNLOAD_BYTES`] matches the pxpipe/cloudflared
//! binary-download caps.
//!
//! Streaming replies are not buffered whole, so the body caps do
//! not apply to them — but their translators accumulate one
//! partial SSE/NDJSON line at a time, and an upstream that never
//! sends `\n` would grow that line buffer without bound.
//! [`SseLineBuffer`] / [`SseByteLineBuffer`] bound that residual
//! (and every complete line) at [`MAX_SSE_LINE_BYTES`], surfacing
//! an error instead of truncating; total stream length stays
//! unbounded, as streaming requires.

use std::fmt;

/// Cap for buffered JSON/text upstream bodies: provider chat and
/// SSE replies, model catalogs, usage/quota APIs, token endpoints,
/// HTML pages. 32 MiB of text is far above any legitimate reply
/// (millions of tokens) while bounding a hostile upstream.
pub const MAX_UPSTREAM_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Cap for buffered binary/media upstream bodies: image, audio and
/// video artifacts and generic media relay. Existing artifact
/// post-checks (100 MiB) still fire with their own messages.
pub const MAX_UPSTREAM_MEDIA_BYTES: usize = 128 * 1024 * 1024;

/// Cap for binary downloads (self-update artifact; same bound as
/// the pxpipe and cloudflared downloads).
pub const MAX_UPSTREAM_DOWNLOAD_BYTES: usize = 256 * 1024 * 1024;

/// Cap for one SSE/NDJSON line in a streaming translator: the
/// partial-line residual between chunks and each complete line.
/// Same 32 MiB as [`MAX_UPSTREAM_BODY_BYTES`] and the ACP line
/// cap — a single chat event (even with large tool arguments or
/// an inline signature) is far below this, while a newline-free
/// hostile stream is stopped instead of OOMing the process.
pub const MAX_SSE_LINE_BYTES: usize = MAX_UPSTREAM_BODY_BYTES;

/// A failed bounded body read: either the body exceeded the cap
/// ([`BodyReadError::is_too_large`]) or the transport/parse layer
/// failed. `Display` carries the message callers already surface.
#[derive(Debug, Clone)]
pub struct BodyReadError {
    message: String,
    too_large: bool,
}

impl BodyReadError {
    fn too_large(cap: usize) -> Self {
        Self {
            message: format!("response body larger than {cap} bytes"),
            too_large: true,
        }
    }

    fn line_too_large(cap: usize) -> Self {
        Self {
            message: format!("stream line larger than {cap} bytes"),
            too_large: true,
        }
    }

    fn other(message: String) -> Self {
        Self {
            message,
            too_large: false,
        }
    }

    /// True when the read failed because the body exceeded the cap
    /// (as opposed to a transport or parse failure).
    pub fn is_too_large(&self) -> bool {
        self.too_large
    }
}

impl fmt::Display for BodyReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BodyReadError {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Over-cap is an error.
    Capped,
    /// Stop at the cap and return the prefix (oracle truncation).
    Prefix,
}

/// Chunk accumulator enforcing a cap, shared by the reqwest
/// wrappers below and by non-reqwest transports (the wreq client
/// in `openproxy-providers`, whose `Response` has no `chunk()`):
/// each transport drives its own chunk loop and feeds chunks
/// here, so the cap logic exists exactly once.
pub struct CappedBody {
    bytes: Vec<u8>,
    cap: usize,
    mode: Mode,
}

impl CappedBody {
    /// Accumulator that errors once the body exceeds `cap`.
    /// `content_length`, when known, rejects an over-cap body
    /// before any of it is read.
    pub fn new(content_length: Option<u64>, cap: usize) -> Result<Self, BodyReadError> {
        if content_length.is_some_and(|len| len > cap as u64) {
            return Err(BodyReadError::too_large(cap));
        }
        Ok(Self {
            bytes: Vec::new(),
            cap,
            mode: Mode::Capped,
        })
    }

    /// Accumulator that keeps only the first `cap` bytes (oracle
    /// truncation sites; see [`read_body_prefix`]).
    pub fn prefix(cap: usize) -> Self {
        Self {
            bytes: Vec::new(),
            cap,
            mode: Mode::Prefix,
        }
    }

    /// Feed one chunk. Returns `true` when the caller should stop
    /// reading (prefix cap reached); in capped mode an over-cap
    /// chunk is an error and no partial body is exposed.
    pub fn push(&mut self, chunk: &[u8]) -> Result<bool, BodyReadError> {
        if self.bytes.len() + chunk.len() > self.cap {
            match self.mode {
                Mode::Capped => return Err(BodyReadError::too_large(self.cap)),
                Mode::Prefix => {
                    let keep = self.cap - self.bytes.len();
                    self.bytes.extend_from_slice(&chunk[..keep]);
                    return Ok(true);
                }
            }
        }
        self.bytes.extend_from_slice(chunk);
        Ok(false)
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

/// Outcome of feeding one chunk to a line buffer: the complete
/// lines it finished (without their `\n`; a trailing `\r` is
/// kept for the caller's existing trimming) plus, when a line
/// exceeded the cap, the error. Lines completed before the
/// oversize line are still returned so callers can emit them
/// before surfacing `error` — oversize is never a silent
/// truncation, and the buffer stays failed afterwards.
#[derive(Debug)]
pub struct LinePush<T> {
    pub lines: Vec<T>,
    pub error: Option<BodyReadError>,
}

/// Bounded partial-line accumulator for streaming SSE/NDJSON
/// translators. Input is consumed segment by segment, so the
/// retained residual never exceeds the cap no matter how the
/// transport chunks the stream; a chunk carrying many small
/// lines is fine (only per-line length is capped, not chunk or
/// stream length).
#[derive(Debug)]
pub struct SseLineBuffer {
    buffer: String,
    cap: usize,
    error: Option<BodyReadError>,
}

impl Default for SseLineBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl SseLineBuffer {
    pub fn new() -> Self {
        Self::with_cap(MAX_SSE_LINE_BYTES)
    }

    pub fn with_cap(cap: usize) -> Self {
        Self {
            buffer: String::new(),
            cap,
            error: None,
        }
    }

    /// Bytes currently retained as a partial line (≤ cap).
    pub fn buffered_len(&self) -> usize {
        self.buffer.len()
    }

    pub fn push(&mut self, chunk: &str) -> LinePush<String> {
        if let Some(error) = &self.error {
            return LinePush {
                lines: Vec::new(),
                error: Some(error.clone()),
            };
        }
        let mut lines = Vec::new();
        let mut rest = chunk;
        loop {
            let (segment, complete, next) = match rest.find('\n') {
                Some(idx) => (&rest[..idx], true, &rest[idx + 1..]),
                None => (rest, false, ""),
            };
            if self.buffer.len() + segment.len() > self.cap {
                let error = BodyReadError::line_too_large(self.cap);
                self.buffer.clear();
                self.error = Some(error.clone());
                return LinePush {
                    lines,
                    error: Some(error),
                };
            }
            self.buffer.push_str(segment);
            if !complete {
                break;
            }
            lines.push(std::mem::take(&mut self.buffer));
            rest = next;
            if rest.is_empty() {
                break;
            }
        }
        LinePush { lines, error: None }
    }

    /// Stream end: the unterminated residual line, if any. An
    /// earlier oversize error is returned instead of a residual.
    pub fn finish(&mut self) -> Result<Option<String>, BodyReadError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        if self.buffer.is_empty() {
            Ok(None)
        } else {
            Ok(Some(std::mem::take(&mut self.buffer)))
        }
    }
}

/// Byte twin of [`SseLineBuffer`] for translators that must not
/// lossy-decode per chunk (a multi-byte UTF-8 sequence split
/// across chunks stays intact until its line completes).
#[derive(Debug)]
pub struct SseByteLineBuffer {
    buffer: Vec<u8>,
    cap: usize,
    error: Option<BodyReadError>,
}

impl Default for SseByteLineBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl SseByteLineBuffer {
    pub fn new() -> Self {
        Self::with_cap(MAX_SSE_LINE_BYTES)
    }

    pub fn with_cap(cap: usize) -> Self {
        Self {
            buffer: Vec::new(),
            cap,
            error: None,
        }
    }

    /// Bytes currently retained as a partial line (≤ cap).
    pub fn buffered_len(&self) -> usize {
        self.buffer.len()
    }

    pub fn push(&mut self, chunk: &[u8]) -> LinePush<Vec<u8>> {
        if let Some(error) = &self.error {
            return LinePush {
                lines: Vec::new(),
                error: Some(error.clone()),
            };
        }
        let mut lines = Vec::new();
        let mut rest = chunk;
        loop {
            let (segment, complete, next) = match rest.iter().position(|b| *b == b'\n') {
                Some(idx) => (&rest[..idx], true, &rest[idx + 1..]),
                None => (rest, false, &[][..]),
            };
            if self.buffer.len() + segment.len() > self.cap {
                let error = BodyReadError::line_too_large(self.cap);
                self.buffer.clear();
                self.error = Some(error.clone());
                return LinePush {
                    lines,
                    error: Some(error),
                };
            }
            self.buffer.extend_from_slice(segment);
            if !complete {
                break;
            }
            lines.push(std::mem::take(&mut self.buffer));
            rest = next;
            if rest.is_empty() {
                break;
            }
        }
        LinePush { lines, error: None }
    }

    /// Stream end: the unterminated residual line, if any.
    pub fn finish(&mut self) -> Result<Option<Vec<u8>>, BodyReadError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        if self.buffer.is_empty() {
            Ok(None)
        } else {
            Ok(Some(std::mem::take(&mut self.buffer)))
        }
    }
}

async fn read_reqwest(
    mut res: reqwest::Response,
    mut body: CappedBody,
) -> Result<Vec<u8>, BodyReadError> {
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| BodyReadError::other(e.to_string()))?
    {
        if body.push(&chunk)? {
            break;
        }
    }
    Ok(body.finish())
}

/// `Response::bytes()` under a hard cap: an over-cap body is an
/// error, never a truncated buffer.
pub async fn read_body_capped(
    res: reqwest::Response,
    cap: usize,
) -> Result<Vec<u8>, BodyReadError> {
    let body = CappedBody::new(res.content_length(), cap)?;
    read_reqwest(res, body).await
}

/// Read at most `cap` bytes and discard the rest. Only for sites
/// whose oracle behavior truncates the body to a prefix; new
/// callers want [`read_body_capped`] so oversize is an error.
pub async fn read_body_prefix(
    res: reqwest::Response,
    cap: usize,
) -> Result<Vec<u8>, BodyReadError> {
    read_reqwest(res, CappedBody::prefix(cap)).await
}

/// `Response::text()` under a hard cap. Decoding matches reqwest
/// without the `charset` feature (not enabled in this workspace):
/// lossy UTF-8.
pub async fn read_text_capped(res: reqwest::Response, cap: usize) -> Result<String, BodyReadError> {
    let bytes = read_body_capped(res, cap).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `Response::json()` under a hard cap.
pub async fn read_json_capped<T: serde::de::DeserializeOwned>(
    res: reqwest::Response,
    cap: usize,
) -> Result<T, BodyReadError> {
    let bytes = read_body_capped(res, cap).await?;
    serde_json::from_slice(&bytes).map_err(|e| BodyReadError::other(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};

    /// Serve one raw HTTP response on loopback and return its URL.
    fn serve_once(raw: Vec<u8>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(&raw);
                let _ = stream.flush();
            }
        });
        format!("http://{addr}/")
    }

    fn content_length_response(body: &[u8]) -> Vec<u8> {
        let mut raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(body);
        raw
    }

    fn chunked_response(chunks: &[&[u8]]) -> Vec<u8> {
        let mut raw =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        for chunk in chunks {
            raw.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            raw.extend_from_slice(chunk);
            raw.extend_from_slice(b"\r\n");
        }
        raw.extend_from_slice(b"0\r\n\r\n");
        raw
    }

    async fn get(raw: Vec<u8>) -> reqwest::Response {
        reqwest::Client::new()
            .get(serve_once(raw))
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn under_cap_reads_are_unchanged() {
        let body = b"hello \xff world";
        let bytes = read_body_capped(get(content_length_response(body)).await, 1024)
            .await
            .unwrap();
        assert_eq!(bytes, body);
        // Lossy UTF-8, exactly like reqwest text() without charset.
        let text = read_text_capped(get(content_length_response(body)).await, 1024)
            .await
            .unwrap();
        assert_eq!(text, String::from_utf8_lossy(body));
        let value: serde_json::Value =
            read_json_capped(get(content_length_response(br#"{"a":1}"#)).await, 1024)
                .await
                .unwrap();
        assert_eq!(value, serde_json::json!({"a": 1}));
        // Exactly at the cap is accepted.
        let bytes = read_body_capped(get(content_length_response(b"1234")).await, 4)
            .await
            .unwrap();
        assert_eq!(bytes, b"1234");
    }

    #[tokio::test]
    async fn over_cap_content_length_errors_without_truncating() {
        let err = read_body_capped(get(content_length_response(b"12345")).await, 4)
            .await
            .unwrap_err();
        assert!(err.is_too_large(), "{err}");
        assert_eq!(err.to_string(), "response body larger than 4 bytes");
        let err = read_text_capped(get(content_length_response(b"12345")).await, 4)
            .await
            .unwrap_err();
        assert!(err.is_too_large(), "{err}");
        let err = read_json_capped::<serde_json::Value>(
            get(content_length_response(br#"{"a":12345}"#)).await,
            4,
        )
        .await
        .unwrap_err();
        assert!(err.is_too_large(), "{err}");
    }

    #[tokio::test]
    async fn over_cap_chunked_body_errors_mid_stream() {
        // No Content-Length to pre-check: the cap trips while
        // accumulating, and no partial buffer is returned.
        let err = read_body_capped(get(chunked_response(&[b"abc", b"def", b"ghi"])).await, 8)
            .await
            .unwrap_err();
        assert!(err.is_too_large(), "{err}");
        // Under the cap the chunks reassemble exactly.
        let bytes = read_body_capped(get(chunked_response(&[b"abc", b"def", b"ghi"])).await, 9)
            .await
            .unwrap();
        assert_eq!(bytes, b"abcdefghi");
    }

    #[tokio::test]
    async fn prefix_read_truncates_at_cap_only() {
        let bytes = read_body_prefix(get(chunked_response(&[b"abc", b"def", b"ghi"])).await, 7)
            .await
            .unwrap();
        assert_eq!(bytes, b"abcdefg");
        let bytes = read_body_prefix(get(content_length_response(b"abc")).await, 7)
            .await
            .unwrap();
        assert_eq!(bytes, b"abc");
    }

    #[test]
    fn accumulator_bounds_generic_transports() {
        // The wreq path in openproxy-providers drives this core.
        let mut body = CappedBody::new(None, 7).unwrap();
        assert!(!body.push(b"abcd").unwrap());
        let err = body.push(b"efgh").unwrap_err();
        assert!(err.is_too_large(), "{err}");
        // Known content length over the cap rejects before reading.
        let err = CappedBody::new(Some(100), 7).err().unwrap();
        assert!(err.is_too_large(), "{err}");
        // Prefix mode keeps exactly the cap and signals stop.
        let mut body = CappedBody::prefix(7);
        assert!(!body.push(b"abcd").unwrap());
        assert!(body.push(b"efgh").unwrap());
        assert_eq!(body.finish(), b"abcdefg");
    }

    #[test]
    fn cap_constants_match_documented_bounds() {
        assert_eq!(MAX_UPSTREAM_BODY_BYTES, 32 * 1024 * 1024);
        assert_eq!(MAX_UPSTREAM_MEDIA_BYTES, 128 * 1024 * 1024);
        assert_eq!(MAX_UPSTREAM_DOWNLOAD_BYTES, 256 * 1024 * 1024);
        assert_eq!(MAX_SSE_LINE_BYTES, 32 * 1024 * 1024);
    }

    #[test]
    fn line_buffer_under_cap_is_unchanged() {
        let mut buf = SseLineBuffer::with_cap(8);
        // Partial lines buffer across chunks; \r is kept.
        let push = buf.push("data: a\r");
        assert!(push.lines.is_empty() && push.error.is_none());
        let push = buf.push("\ndata: b\n\ndata: c");
        assert_eq!(push.lines, ["data: a\r", "data: b", ""]);
        assert!(push.error.is_none());
        assert_eq!(buf.finish().unwrap().as_deref(), Some("data: c"));
        assert_eq!(buf.finish().unwrap(), None);
        // Exactly at the cap is accepted, complete or residual.
        let mut buf = SseLineBuffer::with_cap(4);
        assert_eq!(buf.push("abcd\n").lines, ["abcd"]);
        assert!(buf.push("wxyz").error.is_none());
        assert_eq!(buf.buffered_len(), 4);
        // Many small lines in one chunk: only per-line length is
        // capped, not the chunk total.
        let mut buf = SseLineBuffer::with_cap(4);
        let push = buf.push("aa\nbb\ncc\ndd\nee\n");
        assert_eq!(push.lines, ["aa", "bb", "cc", "dd", "ee"]);
        assert!(push.error.is_none());
    }

    #[test]
    fn line_buffer_oversize_errors_without_truncating() {
        // Newline-free drip: residual crosses the cap mid-line.
        let mut buf = SseLineBuffer::with_cap(4);
        assert!(buf.push("abcd").error.is_none());
        let push = buf.push("e");
        assert!(push.lines.is_empty());
        let err = push.error.unwrap();
        assert!(err.is_too_large(), "{err}");
        assert_eq!(err.to_string(), "stream line larger than 4 bytes");
        // Sticky: no silent resume, finish reports the error.
        assert!(buf.push("\nok\n").error.is_some());
        assert!(buf.finish().is_err());
        assert_eq!(buf.buffered_len(), 0);
        // A single oversize complete line errors too, but lines
        // completed before it in the same chunk are preserved.
        let mut buf = SseLineBuffer::with_cap(4);
        let push = buf.push("ok\nabcde\nlater\n");
        assert_eq!(push.lines, ["ok"]);
        assert!(push.error.unwrap().is_too_large());
        // Oversize assembled across chunks (residual + segment).
        let mut buf = SseLineBuffer::with_cap(4);
        assert!(buf.push("abc").error.is_none());
        let push = buf.push("de\n");
        assert!(push.lines.is_empty() && push.error.is_some());
    }

    #[test]
    fn byte_line_buffer_matches_and_preserves_utf8_splits() {
        let mut buf = SseByteLineBuffer::with_cap(8);
        // "é" split across chunks stays intact in the line.
        assert!(buf.push(b"data: \xc3").error.is_none());
        let push = buf.push(b"\xa9\nrest");
        assert_eq!(push.lines, [b"data: \xc3\xa9".to_vec()]);
        assert_eq!(buf.finish().unwrap().as_deref(), Some(&b"rest"[..]));
        let mut buf = SseByteLineBuffer::with_cap(4);
        let push = buf.push(b"ok\nabcde\n");
        assert_eq!(push.lines, [b"ok".to_vec()]);
        assert!(push.error.unwrap().is_too_large());
        assert!(buf.finish().is_err());
    }
}
