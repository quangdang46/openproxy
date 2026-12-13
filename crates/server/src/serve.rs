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
                    eprintln!("openproxy-server: accept error: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
            () = &mut shutdown => break,
        };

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
        routing::{get, post},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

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
}
