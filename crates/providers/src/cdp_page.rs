//! Minimal synchronous CDP page driver for the DOM-bound web
//! executors (`dom_web`): attach to a pooled browser
//! (`browser_pool::CdpBrowserPool` lease endpoint), open a fresh
//! page target per request (oracle: fresh Playwright context/page
//! per request, `executors/gemini-web.js`, `executors/muse-web.js`),
//! seed cookies, navigate, evaluate in-page scripts, insert text
//! and press keys.
//!
//! The auth crate has its own CDP client for web-login capture
//! (`crates/auth/src/browser_capture.rs`); its client type is
//! private to that crate and `openproxy-providers` does not depend
//! on `openproxy-auth`, so the small RFC 6455 client is duplicated
//! here rather than adding a cross-crate dependency for ~200 lines.
//!
//! Loopback only: CDP grants full control of the browser, so a
//! non-loopback endpoint is refused. Synchronous (std sockets);
//! async callers run it on a blocking thread.

#![forbid(unsafe_code)]

use crate::precise_media::{TransportError, TransportResult};
use serde_json::{Value, json};
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::time::{Duration, Instant};

fn upstream(message: impl Into<String>) -> TransportError {
    TransportError::new(502, message)
}

/// One CDP page target. When created from a CDP HTTP endpoint the
/// target is owned by this value and closed on drop/`close()`
/// (the pooled browser process itself is never touched). When
/// created from a page websocket URL the caller owns the page and
/// it is left open.
pub struct CdpPage {
    ws: WsClient,
    next_id: u64,
    owned_target: bool,
    closed: bool,
    /// Overall deadline for one CDP round-trip. The socket read
    /// timeout alone only bounds idle gaps: a page flooding event
    /// notifications (or dripping frames) could otherwise extend
    /// a call forever. 180s preserves the long in-page media
    /// download evaluate the read timeout was sized for.
    call_timeout: Duration,
}

impl CdpPage {
    /// Attach via a pooled browser's CDP HTTP endpoint
    /// (`http://127.0.0.1:<port>`, creating a fresh page target)
    /// or a page-target websocket URL
    /// (`ws://127.0.0.1:<port>/devtools/page/<id>`).
    pub fn connect(cdp_endpoint: &str) -> TransportResult<Self> {
        let endpoint = cdp_endpoint.trim();
        if let Some(port) = parse_cdp_http_port(endpoint) {
            let ws_url = create_page_target(port).map_err(|e| {
                upstream(format!(
                    "pooled browser CDP endpoint {endpoint} unreachable: {e}"
                ))
            })?;
            let mut page = Self::connect_ws(&ws_url, true)?;
            page.enable_domains();
            Ok(page)
        } else if endpoint.starts_with("ws://") && cdp_ws_is_loopback(endpoint) {
            let mut page = Self::connect_ws(endpoint, false)?;
            page.enable_domains();
            Ok(page)
        } else {
            Err(TransportError::new(
                503,
                format!(
                    "unsupported CDP endpoint {endpoint:?}: expected loopback \
                     http://127.0.0.1:<port> or ws://127.0.0.1:<port>/devtools/page/<id>"
                ),
            ))
        }
    }

    fn connect_ws(ws_url: &str, owned_target: bool) -> TransportResult<Self> {
        let ws = WsClient::connect(ws_url).map_err(upstream)?;
        Ok(Self {
            ws,
            next_id: 0,
            owned_target,
            closed: false,
            call_timeout: Duration::from_secs(180),
        })
    }

    fn enable_domains(&mut self) {
        let _ = self.call("Page.enable", json!({}));
        let _ = self.call("Network.enable", json!({}));
        let _ = self.call("Runtime.enable", json!({}));
    }

    /// One CDP request/response round-trip; event notifications
    /// arriving in between are discarded (the DOM executors poll
    /// page state instead of subscribing, like the oracle).
    pub fn call(&mut self, method: &str, params: Value) -> TransportResult<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({"id": id, "method": method, "params": params});
        self.ws.send_text(&request.to_string()).map_err(upstream)?;
        let deadline = Instant::now() + self.call_timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(upstream(format!(
                    "CDP {method} timed out after {:?}",
                    self.call_timeout
                )));
            }
            self.ws
                .set_read_timeout(remaining.min(Duration::from_secs(180)));
            let text = match self.ws.recv_text() {
                Ok(Some(text)) => text,
                Ok(None) => return Err(upstream("CDP connection closed")),
                // A read timeout at/past the deadline is the call
                // deadline firing, not a transport failure.
                Err(_) if Instant::now() >= deadline => {
                    return Err(upstream(format!(
                        "CDP {method} timed out after {:?}",
                        self.call_timeout
                    )));
                }
                Err(e) => return Err(upstream(e)),
            };
            let message: Value =
                serde_json::from_str(&text).map_err(|_| upstream("invalid CDP message"))?;
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(upstream(format!(
                    "CDP {method} failed: {}",
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error")
                )));
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// `Runtime.evaluate` with `returnByValue` + `awaitPromise`;
    /// returns the JS value (`Null` for `undefined`). A JS
    /// exception is an upstream error carrying its description.
    pub fn evaluate(&mut self, expression: &str) -> TransportResult<Value> {
        let result = self.call(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
            }),
        )?;
        if let Some(exception) = result.get("exceptionDetails") {
            let detail = exception
                .pointer("/exception/description")
                .and_then(Value::as_str)
                .or_else(|| exception.get("text").and_then(Value::as_str))
                .unwrap_or("unknown JS exception");
            return Err(upstream(format!("page evaluate failed: {detail}")));
        }
        Ok(result
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// Seed cookies before navigation (oracle Playwright
    /// `context.addCookies(toPlaywrightCookies(cookie, domain))`):
    /// `__Host-` cookies are host-only (bare domain), everything
    /// else carries `domain`; `secure` mirrors the oracle's
    /// always-secure entries, relaxed for plain-http fixture pages
    /// by the caller.
    pub fn set_cookies(
        &mut self,
        pairs: &[(String, String)],
        domain: &str,
        secure: bool,
    ) -> TransportResult<()> {
        if pairs.is_empty() {
            return Ok(());
        }
        let bare = domain.strip_prefix('.').unwrap_or(domain);
        let cookies: Vec<Value> = pairs
            .iter()
            .filter(|(name, value)| !name.is_empty() && !value.is_empty())
            .map(|(name, value)| {
                json!({
                    "name": name,
                    "value": value,
                    "domain": if name.starts_with("__Host-") { bare } else { domain },
                    "path": "/",
                    "secure": secure,
                })
            })
            .collect();
        self.call("Network.setCookies", json!({ "cookies": cookies }))?;
        Ok(())
    }

    /// `Page.navigate`; navigation errors (redirect chains,
    /// challenges) do not abort — the caller's readiness poll
    /// classifies the resulting page, like the oracle's
    /// `page.goto(...).catch(() => {})` paths.
    pub fn navigate(&mut self, url: &str) {
        let _ = self.call("Page.navigate", json!({ "url": url }));
    }

    /// Install a script evaluated on every new document
    /// (`Page.addScriptToEvaluateOnNewDocument`), before page JS.
    pub fn add_script_on_new_document(&mut self, source: &str) -> TransportResult<()> {
        self.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": source }),
        )?;
        Ok(())
    }

    /// `Input.insertText` — the CDP equivalent of Playwright
    /// `keyboard.insertText`: one atomic input event, embedded
    /// newlines do not submit the composer.
    pub fn insert_text(&mut self, text: &str) -> TransportResult<()> {
        self.call("Input.insertText", json!({ "text": text }))?;
        Ok(())
    }

    /// Press and release Enter (`Input.dispatchKeyEvent`).
    pub fn press_enter(&mut self) -> TransportResult<()> {
        for kind in ["keyDown", "keyUp"] {
            self.call(
                "Input.dispatchKeyEvent",
                json!({
                    "type": kind,
                    "key": "Enter",
                    "code": "Enter",
                    "windowsVirtualKeyCode": 13,
                    "nativeVirtualKeyCode": 13,
                }),
            )?;
        }
        Ok(())
    }

    /// Current page URL (`location.href`), empty when unreadable.
    pub fn url(&mut self) -> String {
        self.evaluate("location.href")
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default()
    }

    /// Close an owned page target; caller-owned pages stay open.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        if self.owned_target {
            let _ = self.call("Page.close", json!({}));
        }
    }
}

impl Drop for CdpPage {
    fn drop(&mut self) {
        self.close();
    }
}

fn parse_cdp_http_port(endpoint: &str) -> Option<u16> {
    let rest = endpoint.strip_prefix("http://")?;
    let host_port = rest.split('/').next()?;
    let (host, port) = host_port.rsplit_once(':')?;
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return None;
    }
    port.parse().ok()
}

fn cdp_ws_is_loopback(ws_url: &str) -> bool {
    let Some(rest) = ws_url.strip_prefix("ws://") else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    matches!(
        host_port.rsplit_once(':').map(|(host, _)| host),
        Some("127.0.0.1" | "localhost" | "[::1]")
    )
}

/// Create a fresh page target on a pooled browser and return its
/// websocket URL (`PUT /json/new?about:blank`).
fn create_page_target(port: u16) -> Result<String, String> {
    let body = http_request(port, "PUT", "/json/new?about:blank")?;
    let target: Value =
        serde_json::from_str(&body).map_err(|_| "invalid CDP /json/new".to_string())?;
    target
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "CDP target has no webSocketDebuggerUrl".to_string())
}

fn http_request(port: u16, method: &str, path: &str) -> Result<String, String> {
    // Total deadline, not just per-read: a slow-drip response
    // (one byte per read-timeout) must not extend this forever.
    let deadline = Instant::now() + Duration::from_secs(10);
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|e| format!("CDP HTTP connect failed: {e}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("CDP HTTP write failed: {e}"))?;
    // Read headers first, then exactly Content-Length body bytes
    // (Chrome's DevTools HTTP server may keep the socket open).
    let mut raw: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(idx) = find_subslice(&raw, b"\r\n\r\n") {
            break idx + 4;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("CDP HTTP response timed out".into());
        }
        stream.set_read_timeout(Some(remaining)).ok();
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("CDP HTTP read failed: {e}"))?;
        if n == 0 {
            return Err("CDP HTTP response closed before headers".into());
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > 1_048_576 {
            return Err("CDP HTTP headers too large".into());
        }
    };
    let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let head_lower = head.to_ascii_lowercase();
    let content_length: Option<usize> = head_lower.lines().find_map(|line| {
        line.strip_prefix("content-length:")
            .and_then(|v| v.trim().parse().ok())
    });
    let chunked = head_lower.contains("transfer-encoding: chunked");
    loop {
        let body = &raw[header_end..];
        if let Some(len) = content_length {
            if body.len() >= len {
                return Ok(String::from_utf8_lossy(&body[..len]).into_owned());
            }
        } else if chunked {
            let text = String::from_utf8_lossy(body).into_owned();
            if text.contains("\r\n0\r\n\r\n") || text.starts_with("0\r\n\r\n") {
                return Ok(decode_chunked(&text));
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("CDP HTTP response timed out".into());
        }
        stream.set_read_timeout(Some(remaining)).ok();
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("CDP HTTP read failed: {e}"))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > 16 * 1_048_576 {
            return Err("CDP HTTP response too large".into());
        }
    }
    let body = String::from_utf8_lossy(&raw[header_end..]).into_owned();
    if chunked {
        Ok(decode_chunked(&body))
    } else {
        Ok(body)
    }
}

fn decode_chunked(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some(idx) = rest.find("\r\n") {
        let Ok(size) = usize::from_str_radix(rest[..idx].trim(), 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        let start = idx + 2;
        let end = (start + size).min(rest.len());
        out.push_str(&rest[start..end]);
        rest = &rest[(end + 2).min(rest.len())..];
    }
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// RFC 6455 client sufficient for CDP: masked text frames out,
/// (possibly fragmented) text frames in, ping→pong.
struct WsClient {
    stream: TcpStream,
    buffer: Vec<u8>,
    /// Cap on one reassembled (possibly fragmented) message;
    /// per-frame caps alone leave fragmentation unbounded.
    max_message_bytes: usize,
}

impl WsClient {
    fn connect(ws_url: &str) -> Result<Self, String> {
        // ws://127.0.0.1:PORT/path — CDP is loopback-only by design.
        let rest = ws_url
            .strip_prefix("ws://")
            .ok_or_else(|| format!("unsupported CDP websocket URL {ws_url}"))?;
        let (host_port, path) = match rest.split_once('/') {
            Some((hp, p)) => (hp, format!("/{p}")),
            None => (rest, "/".to_string()),
        };
        // Loopback only, including a ws_url handed back by the
        // CDP HTTP endpoint: CDP grants full browser control.
        if !cdp_ws_is_loopback(ws_url) {
            return Err(format!("refusing non-loopback CDP websocket URL {ws_url}"));
        }
        use std::net::ToSocketAddrs as _;
        let addr = host_port
            .to_socket_addrs()
            .map_err(|e| format!("CDP websocket resolve failed: {e}"))?
            .next()
            .ok_or_else(|| "CDP websocket resolve failed: no address".to_string())?;
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
            .map_err(|e| format!("CDP websocket connect failed: {e}"))?;
        // Long enough for an in-page media download evaluate.
        stream.set_read_timeout(Some(Duration::from_secs(180))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(30))).ok();
        stream.set_nodelay(true).ok();
        // Sec-WebSocket-Key: 16 bytes, base64. Entropy from time+pid —
        // this is a handshake nonce, not a secret.
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
            ^ ((std::process::id() as u128) << 64);
        let mut key_bytes = [0u8; 16];
        key_bytes.copy_from_slice(&seed.to_le_bytes());
        use base64::Engine as _;
        let key = base64::engine::general_purpose::STANDARD.encode(key_bytes);
        let handshake = format!(
            "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(handshake.as_bytes())
            .map_err(|e| format!("CDP websocket handshake write failed: {e}"))?;
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        let handshake_deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let remaining = handshake_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("CDP websocket handshake timed out".into());
            }
            stream.set_read_timeout(Some(remaining)).ok();
            let n = stream
                .read(&mut chunk)
                .map_err(|e| format!("CDP websocket handshake read failed: {e}"))?;
            if n == 0 {
                return Err("CDP websocket handshake closed early".into());
            }
            buffer.extend_from_slice(&chunk[..n]);
            if let Some(idx) = find_subslice(&buffer, b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buffer[..idx]).into_owned();
                if !head.contains("101") {
                    return Err(format!(
                        "CDP websocket handshake rejected: {}",
                        head.lines().next().unwrap_or("")
                    ));
                }
                buffer.drain(..idx + 4);
                stream.set_read_timeout(Some(Duration::from_secs(180))).ok();
                break;
            }
            if buffer.len() > 65_536 {
                return Err("CDP websocket handshake response too large".into());
            }
        }
        Ok(Self {
            stream,
            buffer,
            max_message_bytes: 64 * 1024 * 1024,
        })
    }

    fn set_read_timeout(&mut self, timeout: Duration) {
        self.stream.set_read_timeout(Some(timeout)).ok();
    }

    fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send_frame(0x1, text.as_bytes())
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        // Client frames must be masked (RFC 6455 §5.3).
        let mask = [0x5au8, 0x3c, 0x96, 0x69];
        let mut frame = vec![0x80 | opcode];
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len <= 0xffff {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream
            .write_all(&frame)
            .map_err(|e| format!("CDP websocket write failed: {e}"))
    }

    /// Next complete text message; `Ok(None)` on close frame.
    fn recv_text(&mut self) -> Result<Option<String>, String> {
        let mut message: Vec<u8> = Vec::new();
        loop {
            let (fin, opcode, payload) = self.recv_frame()?;
            match opcode {
                0x8 => return Ok(None),                 // close
                0x9 => self.send_frame(0xA, &payload)?, // ping → pong
                0xA => {}                               // pong
                0x0..=0x2 => {
                    if message.len() + payload.len() > self.max_message_bytes {
                        return Err("CDP websocket message too large".into());
                    }
                    message.extend_from_slice(&payload);
                    if fin {
                        return Ok(Some(String::from_utf8_lossy(&message).into_owned()));
                    }
                }
                _ => {}
            }
        }
    }

    fn recv_frame(&mut self) -> Result<(bool, u8, Vec<u8>), String> {
        let header = self.read_exact(2)?;
        let fin = header[0] & 0x80 != 0;
        let opcode = header[0] & 0x0f;
        let masked = header[1] & 0x80 != 0;
        let mut len = (header[1] & 0x7f) as u64;
        if len == 126 {
            let ext = self.read_exact(2)?;
            len = u16::from_be_bytes([ext[0], ext[1]]) as u64;
        } else if len == 127 {
            let ext = self.read_exact(8)?;
            len = u64::from_be_bytes(ext.try_into().expect("8 bytes"));
        }
        if len > 64 * 1024 * 1024 {
            return Err("CDP websocket frame too large".into());
        }
        let mask = if masked {
            Some(self.read_exact(4)?)
        } else {
            None
        };
        let mut payload = self.read_exact(len as usize)?;
        if let Some(mask) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        Ok((fin, opcode, payload))
    }

    fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, String> {
        while self.buffer.len() < n {
            let mut chunk = [0u8; 16384];
            let read = self
                .stream
                .read(&mut chunk)
                .map_err(|e| format!("CDP websocket read failed: {e}"))?;
            if read == 0 {
                return Err("CDP websocket closed".into());
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
        Ok(self.buffer.drain(..n).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_parsing_loopback_only() {
        assert_eq!(parse_cdp_http_port("http://127.0.0.1:9222"), Some(9222));
        assert_eq!(parse_cdp_http_port("http://localhost:9222/x"), Some(9222));
        assert_eq!(parse_cdp_http_port("http://example.com:9222"), None);
        assert_eq!(parse_cdp_http_port("https://127.0.0.1:9222"), None);
        assert!(cdp_ws_is_loopback("ws://127.0.0.1:9222/devtools/page/1"));
        assert!(!cdp_ws_is_loopback("ws://example.com:9222/devtools/page/1"));
        // Non-loopback endpoints are refused before any socket work.
        let err = CdpPage::connect("http://example.com:9222").err().unwrap();
        assert_eq!(err.status, 503);
    }

    fn ws_pair() -> (WsClient, TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        (
            WsClient {
                stream: client,
                buffer: Vec::new(),
                max_message_bytes: 64 * 1024 * 1024,
            },
            server,
        )
    }

    fn server_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![(if fin { 0x80 } else { 0 }) | opcode];
        if payload.len() < 126 {
            frame.push(payload.len() as u8);
        } else {
            frame.push(126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn fragmented_message_is_capped() {
        let (mut ws, mut server) = ws_pair();
        ws.max_message_bytes = 1000;
        // Two 600-byte fragments: each frame is small, the
        // reassembled message exceeds the cap.
        server
            .write_all(&server_frame(false, 0x1, &[b'a'; 600]))
            .unwrap();
        server
            .write_all(&server_frame(true, 0x0, &[b'b'; 600]))
            .unwrap();
        let err = ws.recv_text().unwrap_err();
        assert!(err.contains("too large"), "{err}");
    }

    #[test]
    fn call_deadline_bounds_event_flood() {
        let (ws, mut server) = ws_pair();
        // Flood event notifications (never the awaited response):
        // the per-read timeout never fires, the overall call
        // deadline must.
        std::thread::spawn(move || {
            let event = server_frame(true, 0x1, br#"{"method":"Page.loadEventFired"}"#);
            loop {
                if server.write_all(&event).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let mut page = CdpPage {
            ws,
            next_id: 0,
            owned_target: false,
            closed: false,
            call_timeout: Duration::from_millis(300),
        };
        let started = Instant::now();
        let err = page.call("Page.enable", json!({})).unwrap_err();
        assert!(err.message.contains("timed out"), "{}", err.message);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
