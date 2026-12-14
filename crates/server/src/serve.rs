//! HTTP listener hardening (slowloris): header-read timeout +
//! connection cap for the main dashboard/API listener.
//!
//! Why not `axum::serve`: it builds a hyper-util `auto::Builder`
//! but never installs a `Timer`. Hyper's HTTP/1 header-read
//! timeout (30 s by default in hyper 1.x) is silently disabled
//! when no timer is set (`Time::check` returns `None` for the
//! default), so a client that dribbles an incomplete header
//! block — or sends nothing at all — held its connection (and
//! task) forever, and `axum::serve` imposes no connection cap.
//! The guard's body-size cap (`guard::max_client_body_bytes`)
//! does not help: it only applies after headers are parsed.
//!
//! This module replicates the `axum::serve` loop (make-service
//! with `ConnectInfo<SocketAddr>` for the dashboard guard,
//! `serve_connection_with_upgrades`, HTTP/1 only as axum's
//! default features had it, graceful shutdown draining
//! in-flight requests) and adds:
//!
//! - **Header-read timeout** (default 30 s, hyper's own default;
//!   `OPENPROXY_HEADER_READ_TIMEOUT_SECS`, `0` disables): the
//!   complete HTTP/1 header block must arrive within the budget,
//!   else hyper closes the connection. The budget covers only
//!   header reading — including waiting for the next request head
//!   on an idle keep-alive connection — never the request body
//!   or the response, so long chat streams / SSE and slow large
//!   uploads are unaffected once headers are in. The same budget
//!   also bounds time-to-first-request from accept: hyper's
//!   header timer starts only after its h1/h2 version sniff
//!   decides, and the sniff itself (no bytes, dribbled HTTP/2
//!   preface) otherwise waits forever.
//! - **Connection cap** (default 1024; `OPENPROXY_MAX_CONNECTIONS`,
//!   `0` = unlimited): connections accepted over the cap are
//!   closed immediately instead of queueing unbounded tasks.
//!   Streaming connections count against the cap for their whole
//!   lifetime, hence the generous default.
//! - **`TCP_NODELAY` on every accepted socket**: tokio/hyper/axum
//!   leave Nagle on by default (axum's docs show opting in via
//!   `tap_io`). For streamed responses hyper flushes the head +
//!   first chunk, then writes each following SSE chunk — and the
//!   terminating chunk — as its own small write; Nagle holds
//!   those until the client ACKs the previous segment, and
//!   clients on reused keep-alive connections delay that ACK
//!   (~40 ms on Linux), so the stream tail (and, for trickling
//!   tokens, every chunk after the first) stalls a full
//!   delayed-ACK interval. Measured before this fix against a
//!   local mock upstream: head+chunk at ~2 ms, 5-byte terminator
//!   at ~43 ms on 39/40 reused-connection samples. Node and Go
//!   servers disable Nagle by default; a latency-sensitive SSE
//!   gateway must too.
//!
//! Round 34 audit of every other socket in the workspace (no
//! `docs/` perf note exists, so the evidence lives here):
//! - Listeners: MITM (`missing_api_routes::spawn_mitm_proxy`)
//!   and the shared OAuth callback accept loop
//!   (`oauth_extra_routes::run_callback_listener`, covering the
//!   IDE and loopback-proxy listeners) set `TCP_NODELAY` at
//!   accept, same as this loop. Those are all the production
//!   `TcpListener` accept sites; the rest are test fixtures.
//! - Outbound HTTP: reqwest 0.12 and wreq 0.16 both default
//!   `tcp_nodelay` to `true` (verified in their sources), so the
//!   scattered one-shot builders inherit it. The hot streaming
//!   clients set it explicitly anyway and add a 60 s TCP
//!   keepalive — see `crate::upstream_client_builder`.
//! - Hand-rolled clients: the interactive ones already disable
//!   Nagle (CDP websockets in `providers::cdp_page` /
//!   `auth::browser_capture`, Cursor h2 in
//!   `providers::cursor_agent`). The remaining raw sockets
//!   (CLI API client, pxpipe health probe, CDP HTTP discovery,
//!   port/connect probes) write exactly one request and read
//!   the reply; Nagle never holds a first write with nothing
//!   unacked, so they are deliberately left alone.
//! - Keepalive inbound: hyper HTTP/1 keep-alive stays on, idle
//!   connections are cut by the 30 s header-read budget above,
//!   and `SO_KEEPALIVE` is deliberately not set on accepted
//!   sockets (tokio exposes no setter; `socket2` is not a direct
//!   dependency). An idle socket lives at most 30 s here, and a
//!   streaming one surfaces a dead peer on its next token/ping
//!   write, so kernel probes would add a dependency for no
//!   observable gain.
//!
//! Honest limits: a slow request *body*
//! after complete headers is deliberately not timed out here —
//! legitimate 128 MiB long-context uploads can be slow, and the
//! guard caps buffered size; the connection cap bounds how many
//! such uploads can be in flight at once. Header count/size keep
//! hyper defaults (100 headers, ~400 KiB read buffer).

use std::{future::Future, net::SocketAddr, sync::Arc, time::Duration};

use axum::{body::Body, Router};
use hyper::Request;
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use tokio::{
    net::TcpListener,
    sync::{watch, Semaphore},
    task::JoinSet,
};
use tower::{Service, ServiceExt};

/// Default header-read budget: hyper's own HTTP/1 default, now
/// actually enforced by installing a timer.
pub const DEFAULT_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Default simultaneous-connection cap (streams included).
pub const DEFAULT_MAX_CONNECTIONS: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServeConfig {
    /// `None` disables the header-read timeout.
    pub header_read_timeout: Option<Duration>,
    /// `0` means unlimited.
    pub max_connections: usize,
}

impl Default for ServeConfig {
    fn default() -> Self {
        Self {
            header_read_timeout: Some(DEFAULT_HEADER_READ_TIMEOUT),
            max_connections: DEFAULT_MAX_CONNECTIONS,
        }
    }
}

impl ServeConfig {
    /// Env overrides; unparseable values fall back to the default
    /// (same policy as `guard::max_client_body_bytes` — a typo in
    /// an optional hardening knob must not refuse to start).
    pub fn from_env() -> Self {
        Self::parse(
            std::env::var("OPENPROXY_HEADER_READ_TIMEOUT_SECS")
                .ok()
                .as_deref(),
            std::env::var("OPENPROXY_MAX_CONNECTIONS").ok().as_deref(),
        )
    }

    fn parse(header_timeout_secs: Option<&str>, max_connections: Option<&str>) -> Self {
        let header_read_timeout = match header_timeout_secs.and_then(|v| v.trim().parse().ok()) {
            Some(0) => None,
            Some(secs) => Some(Duration::from_secs(secs)),
            None => Some(DEFAULT_HEADER_READ_TIMEOUT),
        };
        let max_connections = max_connections
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(DEFAULT_MAX_CONNECTIONS);
        Self {
            header_read_timeout,
            max_connections,
        }
    }
}

/// Hyper service wrapper that signals when the first request
/// head on a connection has been parsed and dispatched, so the
/// first-request deadline in [`serve`] can disarm. Later calls
/// re-send `true` (a no-op for the already-disarmed deadline).
struct FirstRequestGate<S> {
    inner: S,
    first_request: watch::Sender<bool>,
}

impl<S, Req> hyper::service::Service<Req> for FirstRequestGate<S>
where
    S: hyper::service::Service<Req>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn call(&self, req: Req) -> Self::Future {
        let _ = self.first_request.send(true);
        self.inner.call(req)
    }
}

/// Serve `router` on `listener` until `shutdown` resolves, then
/// stop accepting and drain in-flight connections (hyper
/// graceful shutdown: current request/stream finishes, idle
/// keep-alive connections close). Mirrors
/// `axum::serve(...).with_graceful_shutdown(...)` semantics.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    config: ServeConfig,
    shutdown: impl Future<Output = ()> + Send,
) -> std::io::Result<()> {
    let mut make_service = router.into_make_service_with_connect_info::<SocketAddr>();
    let semaphore =
        (config.max_connections > 0).then(|| Arc::new(Semaphore::new(config.max_connections)));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let mut connections = JoinSet::new();
    tokio::pin!(shutdown);

    loop {
        // Reap finished connection tasks so the JoinSet does not
        // grow without bound on a long-lived listener.
        while connections.try_join_next().is_some() {}

        let (stream, remote_addr) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(pair) => pair,
                Err(e) => {
                    // Transient accept failures (EMFILE, aborted
                    // handshake) must not kill the listener; back
                    // off briefly instead of busy-looping.
                    eprintln!(
                        "openproxy-server: accept error: {}",
                        openproxy_core::redact::redact_secrets(&e.to_string())
                    );
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
            () = &mut shutdown => break,
        };

        // Disable Nagle (see module docs): small streamed writes
        // must not wait for the client's delayed ACK. A failure
        // here is non-fatal — the connection still works, just
        // with the old tail latency — so never refuse to serve.
        let _ = stream.set_nodelay(true);

        // Over-cap connections are closed immediately (drop), not
        // queued: slowloris sockets must not pile up in the
        // accept backlog holding file descriptors either.
        let permit = match &semaphore {
            Some(sem) => match sem.clone().try_acquire_owned() {
                Ok(permit) => Some(permit),
                Err(_) => {
                    drop(stream);
                    continue;
                }
            },
            None => None,
        };

        // Infallible for IntoMakeServiceWithConnectInfo (axum
        // unwraps the same way in its serve loop).
        let tower_service = ServiceExt::<SocketAddr>::ready(&mut make_service)
            .await
            .unwrap_or_else(|err| match err {})
            .call(remote_addr)
            .await
            .unwrap_or_else(|err| match err {})
            .map_request(|req: Request<hyper::body::Incoming>| req.map(Body::new));
        let (first_request_tx, mut first_request_rx) = watch::channel(false);
        let hyper_service = FirstRequestGate {
            inner: TowerToHyperService::new(tower_service),
            first_request: first_request_tx,
        };
        let mut conn_shutdown = shutdown_rx.clone();

        connections.spawn(async move {
            let _permit = permit;
            // HTTP/1 only, same protocol surface as before:
            // axum's default features do not enable hyper http2.
            let mut builder = Builder::new(TokioExecutor::new());
            // The actual slowloris fix: timer + explicit timeout.
            // Without `timer(...)`, hyper silently ignores the
            // header-read timeout.
            builder
                .http1()
                .timer(TokioTimer::new())
                .header_read_timeout(config.header_read_timeout);
            let io = TokioIo::new(stream);
            let mut conn =
                std::pin::pin!(builder.serve_connection_with_upgrades(io, hyper_service));
            // First-request deadline, same budget as the header
            // timeout: hyper's header timer only starts once the
            // h1/h2 version sniff decides, and the sniff itself
            // (no bytes at all, or a dribbled HTTP/2 preface) has
            // no timeout. This arm closes the connection if no
            // request head has been dispatched within the budget;
            // once the first request is dispatched it is disarmed
            // for good, so bodies/streams are never timed out.
            let first_deadline = async {
                match config.header_read_timeout {
                    Some(budget) => tokio::time::sleep(budget).await,
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(first_deadline);
            let mut first_seen = false;
            loop {
                tokio::select! {
                    () = &mut first_deadline, if !first_seen => {
                        if !*first_request_rx.borrow() {
                            break;
                        }
                        first_seen = true;
                    }
                    changed = first_request_rx.changed(), if !first_seen => {
                        if changed.is_err() || *first_request_rx.borrow() {
                            first_seen = true;
                        }
                    }
                    result = conn.as_mut() => {
                        // Header timeouts, resets, and malformed
                        // requests land here; axum::serve only
                        // trace-logs them, and per-connection
                        // stderr logging would let a slowloris
                        // flood the log, so stay silent.
                        let _ = result;
                        break;
                    }
                    changed = conn_shutdown.changed() => {
                        if changed.is_err() || *conn_shutdown.borrow() {
                            conn.as_mut().graceful_shutdown();
                        }
                    }
                }
            }
        });
    }

    drop(listener);
    let _ = shutdown_tx.send(true);
    while connections.join_next().await.is_some() {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::ConnectInfo,
        http::header,
        routing::{get, post},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    /// `/big` shape for the slow-reader backpressure test:
    /// 128 x 256 KiB = 32 MiB, far beyond loopback socket buffers,
    /// so a client that stops reading must stop chunk production
    /// (not just fill kernel buffers) if backpressure propagates.
    const BIG_CHUNKS: usize = 128;
    const BIG_CHUNK_BYTES: usize = 256 * 1024;
    static BIG_PRODUCED: AtomicUsize = AtomicUsize::new(0);

    fn test_router() -> Router {
        Router::new()
            .route("/ok", get(|| async { "ok" }))
            .route(
                "/peer",
                get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move {
                    peer.ip().to_string()
                }),
            )
            .route(
                "/echo",
                post(|body: axum::body::Bytes| async move { body }),
            )
            .route(
                "/stream",
                get(|| async {
                    // 4 chunks x 200 ms = ~800 ms total, well past
                    // the 300 ms header timeout used in tests.
                    let stream = futures_util::stream::unfold(0u8, |n| async move {
                        if n >= 4 {
                            return None;
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        Some((
                            Ok::<_, std::io::Error>(bytes::Bytes::from(format!("chunk{n}\n"))),
                            n + 1,
                        ))
                    });
                    Body::from_stream(stream)
                }),
            )
            .route(
                "/stream-once",
                get(|| async {
                    // One chunk, then a brief pend before end-of-body:
                    // hyper flushes head+chunk while the body is
                    // pending (as it does waiting for upstream EOF),
                    // so the terminating chunk is a separate small
                    // write — the Nagle/delayed-ACK tail shape.
                    let stream = futures_util::stream::unfold(0u8, |n| async move {
                        match n {
                            0 => Some((
                                Ok::<_, std::io::Error>(bytes::Bytes::from_static(
                                    b"data: hello\n\n",
                                )),
                                1,
                            )),
                            1 => {
                                tokio::time::sleep(Duration::from_millis(5)).await;
                                None
                            }
                            _ => None,
                        }
                    });
                    Body::from_stream(stream)
                }),
            )
            .route(
                "/big",
                get(|| async {
                    let stream = futures_util::stream::unfold(0usize, |n| async move {
                        if n >= BIG_CHUNKS {
                            return None;
                        }
                        BIG_PRODUCED.fetch_add(1, Ordering::SeqCst);
                        Some((
                            Ok::<_, std::io::Error>(bytes::Bytes::from(vec![
                                b'x';
                                BIG_CHUNK_BYTES
                            ])),
                            n + 1,
                        ))
                    });
                    (
                        [(
                            header::CONTENT_LENGTH,
                            (BIG_CHUNKS * BIG_CHUNK_BYTES).to_string(),
                        )],
                        Body::from_stream(stream),
                    )
                }),
            )
    }

    async fn spawn(config: ServeConfig) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(
            listener,
            test_router(),
            config,
            std::future::pending(),
        ));
        addr
    }

    fn fast_config() -> ServeConfig {
        ServeConfig {
            header_read_timeout: Some(Duration::from_millis(300)),
            max_connections: 0,
        }
    }

    /// Read until EOF/reset or the deadline; returns what arrived.
    async fn read_until_close(stream: &mut TcpStream, deadline: Duration) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let _ = tokio::time::timeout(deadline, async {
            loop {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
        })
        .await;
        buf
    }

    async fn request(addr: SocketAddr, raw: &str) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(raw.as_bytes()).await.unwrap();
        String::from_utf8_lossy(&read_until_close(&mut stream, Duration::from_secs(5)).await)
            .into_owned()
    }

    #[test]
    fn config_defaults_and_env_parsing() {
        assert_eq!(ServeConfig::parse(None, None), ServeConfig::default());
        assert_eq!(
            ServeConfig::parse(Some("0"), Some("0")),
            ServeConfig {
                header_read_timeout: None,
                max_connections: 0,
            }
        );
        assert_eq!(
            ServeConfig::parse(Some(" 45 "), Some("64")),
            ServeConfig {
                header_read_timeout: Some(Duration::from_secs(45)),
                max_connections: 64,
            }
        );
        // Garbage falls back to defaults, never refuses to start.
        assert_eq!(
            ServeConfig::parse(Some("soon"), Some("-1")),
            ServeConfig::default()
        );
    }

    #[tokio::test]
    async fn normal_request_and_connect_info_still_work() {
        let addr = spawn(fast_config()).await;
        let resp = request(
            addr,
            "GET /ok HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.contains("200"), "{resp}");
        assert!(resp.ends_with("ok"), "{resp}");
        // Dashboard guard relies on ConnectInfo<SocketAddr>.
        let resp = request(
            addr,
            "GET /peer HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.ends_with("127.0.0.1"), "{resp}");
    }

    #[tokio::test]
    async fn slow_incomplete_headers_are_cut() {
        let addr = spawn(fast_config()).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        // Partial header block, dribbled: never terminated.
        stream
            .write_all(b"GET /ok HTTP/1.1\r\nHost: x\r\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = stream.write_all(b"X-Dribble: 1\r\n").await;
        let started = std::time::Instant::now();
        let resp = read_until_close(&mut stream, Duration::from_secs(3)).await;
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "connection not cut: still open after {:?}",
            started.elapsed()
        );
        assert!(
            !String::from_utf8_lossy(&resp).contains("200"),
            "slow headers must not be served: {}",
            String::from_utf8_lossy(&resp)
        );
    }

    #[tokio::test]
    async fn idle_connection_without_any_bytes_is_cut() {
        let addr = spawn(fast_config()).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let started = std::time::Instant::now();
        let resp = read_until_close(&mut stream, Duration::from_secs(3)).await;
        assert!(resp.is_empty());
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "idle connection not cut after {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn dribbled_http2_preface_is_cut() {
        // Bytes that are a prefix of the h2 client preface keep
        // hyper-util's version sniff waiting; the first-request
        // deadline must cut it anyway.
        let addr = spawn(fast_config()).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(b"PRI * HTTP/2.0\r\n").await.unwrap();
        let started = std::time::Instant::now();
        let resp = read_until_close(&mut stream, Duration::from_secs(3)).await;
        assert!(resp.is_empty());
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "dribbled h2 preface not cut after {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn streaming_response_outlives_header_timeout() {
        let addr = spawn(fast_config()).await;
        let started = std::time::Instant::now();
        let resp = request(
            addr,
            "GET /stream HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.contains("200"), "{resp}");
        for n in 0..4 {
            assert!(resp.contains(&format!("chunk{n}")), "{resp}");
        }
        assert!(
            started.elapsed() > Duration::from_millis(600),
            "stream finished suspiciously fast: {:?}",
            started.elapsed()
        );
    }

    /// Regression (round 33 streaming tail): accepted sockets must
    /// have Nagle disabled. Without `TCP_NODELAY`, hyper's small
    /// terminating-chunk write waits for the client's delayed ACK
    /// (~40 ms on Linux) on reused keep-alive connections — the
    /// head+first chunk arrived at ~2 ms and the 5-byte terminator
    /// at ~43 ms in 39/40 measured samples against a mock
    /// upstream. The client socket here deliberately keeps its
    /// defaults (delayed ACK included), like a real SSE client.
    #[tokio::test]
    async fn stream_tail_is_not_held_by_nagle_on_keep_alive() {
        let addr = spawn(fast_config()).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        // Sequential requests on one reused connection. The first
        // two are warmup: fresh connections get quickack, which
        // masks the stall; it only bites once the connection is
        // reused, as with pooled HTTP clients.
        let mut tails = Vec::new();
        for i in 0..7 {
            stream
                .write_all(b"GET /stream-once HTTP/1.1\r\nHost: x\r\n\r\n")
                .await
                .unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            let mut first_at = None;
            let started = std::time::Instant::now();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !buf.ends_with(b"0\r\n\r\n") {
                    let n = stream.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "closed before stream terminator");
                    if first_at.is_none() {
                        first_at = Some(started.elapsed());
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
            })
            .await
            .expect("stream-once response timed out");
            assert!(
                String::from_utf8_lossy(&buf).contains("data: hello"),
                "{}",
                String::from_utf8_lossy(&buf)
            );
            if i >= 2 {
                tails.push(started.elapsed() - first_at.unwrap());
            }
        }
        tails.sort();
        let median = tails[tails.len() / 2];
        eprintln!("stream tail after first chunk (keep-alive): {tails:?}");
        // The body itself pends 5 ms before ending, so a healthy
        // tail is ~5 ms; Nagle + delayed ACK makes it ~45 ms.
        // 25 ms separates the two with room for scheduler noise.
        assert!(
            median < Duration::from_millis(25),
            "stream tail held by Nagle/delayed ACK: median {median:?}, tails {tails:?}"
        );
    }

    #[tokio::test]
    async fn slow_request_body_after_headers_is_not_cut() {
        // Deliberate: header timeout must not become a body
        // timeout (slow large uploads). Body dribbles over
        // ~600 ms against a 300 ms header budget.
        let addr = spawn(fast_config()).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(
                b"POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\nConnection: close\r\n\r\nab",
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        stream.write_all(b"cd").await.unwrap();
        let resp =
            String::from_utf8_lossy(&read_until_close(&mut stream, Duration::from_secs(5)).await)
                .into_owned();
        assert!(resp.contains("200"), "{resp}");
        assert!(resp.ends_with("abcd"), "{resp}");
    }

    #[tokio::test]
    async fn keep_alive_second_request_works_then_idle_is_cut() {
        let addr = spawn(fast_config()).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /ok HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        // Read just the first response (headers + "ok").
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        tokio::time::timeout(Duration::from_secs(2), async {
            while !String::from_utf8_lossy(&buf).ends_with("ok") {
                let n = stream.read(&mut chunk).await.unwrap();
                assert!(n > 0, "closed before first response");
                buf.extend_from_slice(&chunk[..n]);
            }
        })
        .await
        .unwrap();
        // Second request on the same connection, promptly.
        stream
            .write_all(b"GET /ok HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        buf.clear();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !String::from_utf8_lossy(&buf).ends_with("ok") {
                let n = stream.read(&mut chunk).await.unwrap();
                assert!(n > 0, "closed before second response");
                buf.extend_from_slice(&chunk[..n]);
            }
        })
        .await
        .unwrap();
        // Now idle past the header budget: server closes the
        // keep-alive connection instead of holding it forever.
        let started = std::time::Instant::now();
        let rest = read_until_close(&mut stream, Duration::from_secs(3)).await;
        assert!(rest.is_empty());
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "idle keep-alive not cut after {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn connection_cap_closes_excess_and_recovers() {
        let addr = spawn(ServeConfig {
            header_read_timeout: Some(Duration::from_secs(30)),
            max_connections: 2,
        })
        .await;
        // Hold both slots with incomplete headers.
        let mut held1 = TcpStream::connect(addr).await.unwrap();
        held1.write_all(b"GET /ok HTTP/1.1\r\n").await.unwrap();
        let mut held2 = TcpStream::connect(addr).await.unwrap();
        held2.write_all(b"GET /ok HTTP/1.1\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Third connection is closed without a response.
        let resp = request(
            addr,
            "GET /ok HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(!resp.contains("200"), "over-cap request served: {resp}");

        // Freeing a slot lets new requests through again.
        drop(held1);
        let mut ok = false;
        for _ in 0..40 {
            let resp = request(
                addr,
                "GET /ok HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            )
            .await;
            if resp.contains("200") {
                ok = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(ok, "server did not recover after slot freed");
        drop(held2);
    }

    #[tokio::test]
    async fn graceful_shutdown_drains_in_flight_stream() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve(listener, test_router(), fast_config(), async move {
            let _ = rx.await;
        }));
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /stream HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = tx.send(());
        let resp =
            String::from_utf8_lossy(&read_until_close(&mut stream, Duration::from_secs(5)).await)
                .into_owned();
        for n in 0..4 {
            assert!(resp.contains(&format!("chunk{n}")), "{resp}");
        }
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("serve did not return after drain")
            .unwrap()
            .unwrap();
    }

    // ---- round 22 load/soak ----

    #[tokio::test]
    async fn concurrent_requests_and_streams_all_complete_in_parallel() {
        // 96 plain + 32 streaming (~800 ms each) requests at once.
        // Serialized handling would take >25 s of stream time alone;
        // per-connection tasks must overlap them.
        let addr = spawn(ServeConfig {
            header_read_timeout: Some(Duration::from_secs(5)),
            max_connections: 256,
        })
        .await;
        let started = std::time::Instant::now();
        let mut set = JoinSet::new();
        for _ in 0..96 {
            set.spawn(request(
                addr,
                "GET /ok HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            ));
        }
        for _ in 0..32 {
            set.spawn(request(
                addr,
                "GET /stream HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            ));
        }
        let mut ok = 0usize;
        let mut streamed = 0usize;
        tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(joined) = set.join_next().await {
                let resp = joined.expect("request task panicked");
                assert!(resp.contains("200"), "{resp}");
                if resp.contains("chunk3") {
                    streamed += 1;
                } else {
                    assert!(resp.ends_with("ok"), "{resp}");
                    ok += 1;
                }
            }
        })
        .await
        .expect("concurrent batch deadlocked/timed out");
        assert_eq!((ok, streamed), (96, 32));
        let elapsed = started.elapsed();
        eprintln!(
            "load: 128 concurrent (96 ok + 32 stream) in {elapsed:?} = {:.0} req/s",
            128.0 / elapsed.as_secs_f64()
        );
        assert!(
            elapsed < Duration::from_secs(4),
            "concurrent batch looks serialized: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn connection_cap_at_scale_closes_excess_and_slots_are_reused() {
        // Same mechanism as the production default cap (1024,
        // asserted in config_defaults_and_env_parsing), exercised
        // at 64 so the test does not exhaust process fds alongside
        // parallel tests: fill every slot with incomplete headers,
        // excess connections are closed unserved, and after the
        // held sockets drop, a full cap's worth of fresh concurrent
        // requests succeeds (no leaked permits/tasks).
        const CAP: usize = 64;
        let addr = spawn(ServeConfig {
            header_read_timeout: Some(Duration::from_secs(30)),
            max_connections: CAP,
        })
        .await;
        let mut held = Vec::new();
        for _ in 0..CAP {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(b"GET /ok HTTP/1.1\r\n").await.unwrap();
            held.push(stream);
        }
        // Let the accept loop claim every slot before probing.
        tokio::time::sleep(Duration::from_millis(300)).await;
        for _ in 0..16 {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            // Write may race the server's close; either way no 200.
            let _ = stream
                .write_all(b"GET /ok HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
                .await;
            let resp = read_until_close(&mut stream, Duration::from_secs(3)).await;
            assert!(
                !String::from_utf8_lossy(&resp).contains("200"),
                "over-cap request served at scale"
            );
        }
        drop(held);
        // Slots are released as held tasks observe EOF; poll until
        // a full-cap concurrent batch passes, proving no permit
        // leaked from the held or the rejected connections.
        let mut recovered = false;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut set = JoinSet::new();
            for _ in 0..CAP {
                set.spawn(request(
                    addr,
                    "GET /ok HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
                ));
            }
            let mut ok = 0usize;
            while let Some(joined) = set.join_next().await {
                if joined.expect("request task panicked").contains("200") {
                    ok += 1;
                }
            }
            if ok == CAP {
                recovered = true;
                break;
            }
        }
        assert!(recovered, "cap slots leaked: full batch never passed");
    }

    #[tokio::test]
    async fn slow_stream_reader_backpressures_and_does_not_block_others() {
        // A client that stops reading a 32 MiB stream must (a) stop
        // chunk production well short of the whole body — the
        // server must not buffer the stream unboundedly in memory
        // — (b) not block unrelated requests, and (c) still drain
        // the exact body intact when it resumes.
        BIG_PRODUCED.store(0, Ordering::SeqCst);
        let addr = spawn(ServeConfig {
            header_read_timeout: Some(Duration::from_secs(5)),
            max_connections: 0,
        })
        .await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /big HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        // Read just the head + a slice, then stop reading.
        let mut buf = Vec::new();
        let mut chunk = [0u8; 65536];
        tokio::time::timeout(Duration::from_secs(5), async {
            while buf.len() < 65536 {
                let n = stream.read(&mut chunk).await.unwrap();
                assert!(n > 0, "closed before first big chunk");
                buf.extend_from_slice(&chunk[..n]);
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        let produced_paused = BIG_PRODUCED.load(Ordering::SeqCst);
        eprintln!(
            "load: slow reader paused, produced {produced_paused}/{BIG_CHUNKS} chunks \
             ({} MiB of {} MiB)",
            produced_paused * BIG_CHUNK_BYTES / (1024 * 1024),
            BIG_CHUNKS * BIG_CHUNK_BYTES / (1024 * 1024)
        );
        assert!(
            produced_paused < BIG_CHUNKS,
            "whole stream produced for a paused reader: no backpressure"
        );
        // Production plateaus while paused (socket buffers full),
        // it does not creep to completion in the background.
        tokio::time::sleep(Duration::from_millis(400)).await;
        let produced_later = BIG_PRODUCED.load(Ordering::SeqCst);
        assert!(
            produced_later <= produced_paused + 4 && produced_later < BIG_CHUNKS,
            "production kept growing while reader paused: {produced_paused} -> {produced_later}"
        );
        // Unrelated request is unaffected by the stalled stream.
        let started = std::time::Instant::now();
        let resp = request(
            addr,
            "GET /ok HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.contains("200") && resp.ends_with("ok"), "{resp}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stalled stream blocked unrelated request: {:?}",
            started.elapsed()
        );
        // Resume: the exact body drains intact.
        let rest = read_until_close(&mut stream, Duration::from_secs(15)).await;
        buf.extend_from_slice(&rest);
        let head_end = buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("response head")
            + 4;
        let payload = &buf[head_end..];
        assert_eq!(payload.len(), BIG_CHUNKS * BIG_CHUNK_BYTES);
        assert!(payload.iter().all(|b| *b == b'x'), "payload corrupted");
        assert_eq!(BIG_PRODUCED.load(Ordering::SeqCst), BIG_CHUNKS);
    }
}
