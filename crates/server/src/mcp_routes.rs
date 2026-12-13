//! `/api/mcp/{plugin}/message` and `/api/mcp/{plugin}/sse` — mirrors
//! `js/9router/src/app/api/mcp/[plugin]/message/route.js`,
//! `sse/route.js`, and the bridge behaviour in
//! `js/9router/src/lib/mcp/stdioSseBridge.js` (endpoint frame,
//! broadcast to all sessions, snapshot text filter — the filter now
//! lives in `openproxy_mcp::browsermcp::smart_filter_text`).
//!
//! The oracle spawns `npx -y @browsermcp/mcp@latest` per plugin
//! (`LOCAL_STDIO_PLUGINS` in `coworkPlugins.js`). GOAL.md forbids a
//! Node dependency in the final product, so `browsermcp` is served
//! natively in-process instead: [`openproxy_mcp::browsermcp`] is the
//! MCP server (initialize/tools/list/tools/call) and
//! [`CdpBrowserBackend`] drives a pooled Chromium over CDP via the
//! browser pool's public API. Nothing here spawns `npx`. When no
//! Chrome/Chromium binary is discoverable, `initialize`/`tools/list`
//! still answer and `tools/call` returns an explicit `isError`
//! naming the browser requirement — never a fake 202-with-success.
//! Unknown plugins return 404, malformed JSON 400 (oracle shapes).

use axum::{
    body::Body,
    extract::Path,
    http::{header, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
};
use bytes::Bytes;
use futures_util::stream::{self, StreamExt};
use openproxy_mcp::browsermcp::{BrowserBackend, BrowserMcpServer, Screenshot};
use openproxy_providers::cdp_page::CdpPage;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, OnceLock,
    },
    time::{Duration, Instant},
};
use tokio::sync::{broadcast, Mutex};

/// Local plugins served natively.
const LOCAL_PLUGINS: &[&str] = &["browsermcp"];

fn find_plugin(name: &str) -> Option<&'static str> {
    LOCAL_PLUGINS.iter().find(|p| **p == name).copied()
}

type BoxedBackend = Box<dyn BrowserBackend>;
type BackendFactory = fn() -> Result<BoxedBackend, String>;

struct BridgeEntry {
    /// JSON-RPC replies, broadcast to every SSE session (oracle:
    /// child stdout lines fanned out to all sessions).
    tx: broadcast::Sender<String>,
    sessions: Mutex<HashMap<u64, ()>>,
    /// Client messages, processed in order on the bridge thread
    /// (oracle: child stdin). Bounded: the bridge is serial and a
    /// tool call can take minutes, so an unbounded queue would let
    /// a flooding client grow memory without limit; a full queue
    /// is a precise 503 instead. Dropping the last
    /// `Arc<BridgeEntry>` closes the inbox, ending the thread and
    /// dropping the browser backend/page/lease.
    inbox: mpsc::SyncSender<Value>,
}

/// Max queued client messages per bridge.
const INBOX_CAPACITY: usize = 64;
/// Max concurrent SSE sessions per bridge. Replies broadcast to
/// every session, so session count is a fan-out multiplier; the
/// main listener's connection cap is the outer bound, this keeps
/// one plugin from consuming it.
const MAX_SESSIONS: usize = 64;

static BRIDGES: OnceLock<Mutex<HashMap<String, Arc<BridgeEntry>>>> = OnceLock::new();
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

fn bridges() -> &'static Mutex<HashMap<String, Arc<BridgeEntry>>> {
    BRIDGES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn unknown(plugin: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": format!("Unknown plugin: {plugin}")})),
    )
        .into_response()
}

fn new_bridge(factory: BackendFactory) -> Arc<BridgeEntry> {
    let (tx, _rx) = broadcast::channel::<String>(256);
    let (inbox, inbox_rx) = mpsc::sync_channel::<Value>(INBOX_CAPACITY);
    let tx_thread = tx.clone();
    std::thread::Builder::new()
        .name("browsermcp-bridge".to_string())
        .spawn(move || {
            let mut server = BrowserMcpServer::new(factory);
            while let Ok(message) = inbox_rx.recv() {
                if let Some(reply) = server.handle(&message) {
                    let _ = tx_thread.send(reply.to_string());
                }
            }
        })
        .expect("spawn browsermcp bridge thread");
    Arc::new(BridgeEntry {
        tx,
        sessions: Mutex::new(HashMap::new()),
        inbox,
    })
}

async fn get_or_create_bridge(plugin: &str) -> Arc<BridgeEntry> {
    let mut map = bridges().lock().await;
    map.entry(plugin.to_string())
        .or_insert_with(|| new_bridge(create_cdp_backend))
        .clone()
}

#[derive(Debug, PartialEq, Eq)]
enum DispatchError {
    /// Queue full: bridge is behind; client should retry later.
    Full,
    /// Bridge thread is gone (entry being torn down).
    Closed,
}

/// Queue one client message for the bridge thread without ever
/// blocking the request handler or growing the queue unboundedly.
fn dispatch(entry: &BridgeEntry, payload: Value) -> Result<(), DispatchError> {
    entry.inbox.try_send(payload).map_err(|e| match e {
        mpsc::TrySendError::Full(_) => DispatchError::Full,
        mpsc::TrySendError::Disconnected(_) => DispatchError::Closed,
    })
}

fn sse_frame(event: &str, data: &str) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

async fn register_session(entry: &Arc<BridgeEntry>) -> Option<(u64, broadcast::Receiver<String>)> {
    let mut sessions = entry.sessions.lock().await;
    if sessions.len() >= MAX_SESSIONS {
        return None;
    }
    let sid = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    sessions.insert(sid, ());
    Some((sid, entry.tx.subscribe()))
}

async fn unregister_session(plugin_name: &str, entry: &Arc<BridgeEntry>, sid: u64) {
    let mut sessions = entry.sessions.lock().await;
    sessions.remove(&sid);
    let empty = sessions.is_empty();
    drop(sessions);
    if empty {
        // Oracle kills the child when the last session leaves; here
        // evicting the entry drops the backend/page/lease once the
        // last Arc (the SSE guard) goes away.
        let mut map = bridges().lock().await;
        let is_current = map
            .get(plugin_name)
            .is_some_and(|current| Arc::ptr_eq(current, entry));
        if is_current {
            map.remove(plugin_name);
        }
    }
}

struct SessionGuard {
    plugin_name: String,
    entry: Arc<BridgeEntry>,
    sid: u64,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let plugin_name = self.plugin_name.clone();
        let entry = Arc::clone(&self.entry);
        let sid = self.sid;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                unregister_session(&plugin_name, &entry, sid).await;
            });
        }
    }
}

pub async fn message_post(Path(plugin): Path<String>, body: axum::body::Bytes) -> Response {
    if find_plugin(&plugin).is_none() {
        return unknown(&plugin);
    }
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("Invalid JSON body: {e}")})),
            )
                .into_response();
        }
    };
    let entry = get_or_create_bridge(&plugin).await;
    match dispatch(&entry, payload) {
        // Oracle: 202, reply arrives over SSE.
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(DispatchError::Full) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": format!("MCP bridge for plugin \"{plugin}\" queue is full ({INBOX_CAPACITY} messages); retry later")})),
        )
            .into_response(),
        Err(DispatchError::Closed) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": format!("MCP bridge for plugin \"{plugin}\" failed: MCP bridge is not running")})),
        )
            .into_response(),
    }
}

pub async fn sse_get(Path(plugin): Path<String>) -> Response {
    if find_plugin(&plugin).is_none() {
        return (StatusCode::NOT_FOUND, format!("Unknown plugin: {plugin}")).into_response();
    }
    // Native bridge creation cannot fail for lack of Node/a browser:
    // the browser is only acquired on the first tools/call.
    let entry = get_or_create_bridge(&plugin).await;
    let Some((sid, rx)) = register_session(&entry).await else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": format!("MCP bridge for plugin \"{plugin}\" session limit reached ({MAX_SESSIONS})")})),
        )
            .into_response();
    };
    let endpoint = sse_frame(
        "endpoint",
        &format!("/api/mcp/{plugin}/message?sessionId={sid}"),
    );

    let guard = SessionGuard {
        plugin_name: plugin.clone(),
        entry: Arc::clone(&entry),
        sid,
    };
    let data_stream = stream::unfold((rx, guard), |(mut rx, guard)| async move {
        match rx.recv().await {
            Ok(line) => Some((
                Ok::<Bytes, Infallible>(Bytes::from(sse_frame("message", &line))),
                (rx, guard),
            )),
            Err(broadcast::error::RecvError::Lagged(_)) => Some((
                Ok::<Bytes, Infallible>(Bytes::from(sse_frame(
                    "error",
                    "bridge stream lagged; some messages dropped",
                ))),
                (rx, guard),
            )),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    });
    let body_stream = stream::once(async move { Ok::<Bytes, Infallible>(Bytes::from(endpoint)) })
        .chain(data_stream);

    let mut resp = Response::new(Body::from_stream(body_stream));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    resp.headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    resp.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    resp
}

// ---------------------------------------------------------------------------
// CDP browser backend
// ---------------------------------------------------------------------------

/// Acquire a pooled Chromium session for browsermcp. The lease is
/// held for the bridge's lifetime; the profile is keyed
/// `browsermcp:local`, isolated from web-executor accounts.
fn create_cdp_backend() -> Result<BoxedBackend, String> {
    let mut lease = crate::acquire_browser_session("browsermcp", "local").map_err(|e| {
        format!(
            "browsermcp requires a Chrome/Chromium browser: {e}. Install \
             Chrome/Chromium or set OPENPROXY_BROWSER_BIN/CHROME_PATH to its binary."
        )
    })?;
    let endpoint = lease.session().cdp_http_url.clone();
    Ok(Box::new(CdpBrowserBackend {
        _lease: Some(lease),
        endpoint,
        page: None,
    }))
}

struct CdpBrowserBackend {
    _lease: Option<crate::BrowserSessionLease>,
    endpoint: String,
    page: Option<CdpPage>,
}

const CONSOLE_HOOK: &str = r#"(() => {
  if (window.__openproxyConsoleHook) return;
  window.__openproxyConsoleHook = true;
  window.__openproxyConsoleLogs = [];
  for (const level of ['log', 'info', 'warn', 'error', 'debug']) {
    const orig = console[level].bind(console);
    console[level] = (...args) => {
      try {
        window.__openproxyConsoleLogs.push('[' + level + '] ' + args.map(a => {
          try { return typeof a === 'string' ? a : JSON.stringify(a); }
          catch (e) { return String(a); }
        }).join(' '));
        if (window.__openproxyConsoleLogs.length > 500) window.__openproxyConsoleLogs.shift();
      } catch (e) {}
      orig(...args);
    };
  }
  window.addEventListener('error', e => {
    window.__openproxyConsoleLogs.push('[error] ' + (e.message || 'unknown error'));
  });
})()"#;

const SNAPSHOT_JS: &str = r#"(() => {
  document.querySelectorAll('[data-openproxy-browsermcp-ref]')
    .forEach(el => el.removeAttribute('data-openproxy-browsermcp-ref'));
  let refCounter = 0;
  const lines = [];
  const esc = s => JSON.stringify(String(s).replace(/\s+/g, ' ').trim().slice(0, 200));
  function roleOf(el) {
    const r = el.getAttribute && el.getAttribute('role');
    if (r) return r;
    const tag = el.tagName.toLowerCase();
    if (tag === 'input') {
      const t = (el.getAttribute('type') || 'text').toLowerCase();
      if (t === 'checkbox') return 'checkbox';
      if (t === 'radio') return 'radio';
      if (['submit', 'button', 'reset', 'image'].includes(t)) return 'button';
      if (t === 'hidden') return null;
      return 'textbox';
    }
    const map = {a:'link',button:'button',h1:'heading',h2:'heading',h3:'heading',
      h4:'heading',h5:'heading',h6:'heading',textarea:'textbox',select:'combobox',
      img:'image',nav:'navigation',main:'main',header:'banner',footer:'contentinfo',
      form:'form',ul:'list',ol:'list',li:'listitem',table:'table',tr:'row',td:'cell',
      th:'columnheader',p:'paragraph',label:'label',option:'option',dialog:'dialog'};
    return map[tag] || null;
  }
  function nameOf(el) {
    const labelled = el.getAttribute && (el.getAttribute('aria-label') ||
      el.getAttribute('placeholder') || el.getAttribute('alt') || el.getAttribute('title'));
    if (labelled) return labelled;
    const text = (el.innerText || el.value || '').trim().split('\n')[0];
    return text || '';
  }
  function visible(el) {
    const s = getComputedStyle(el);
    if (s.display === 'none' || s.visibility === 'hidden') return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 || r.height > 0 || el.children.length > 0;
  }
  function interactive(el, role) {
    return ['link','button','textbox','checkbox','radio','combobox','option','tab',
      'menuitem','switch','slider','searchbox'].includes(role) ||
      el.isContentEditable || el.hasAttribute('onclick');
  }
  function walk(el, depth) {
    if (depth > 40 || lines.length > 5000) return;
    for (const child of el.children) {
      const tag = child.tagName.toLowerCase();
      if (['script','style','noscript','svg','path','meta','link','head'].includes(tag)) continue;
      if (!visible(child)) continue;
      const role = roleOf(child);
      let childDepth = depth;
      if (role) {
        let line = '  '.repeat(depth) + '- ' + role;
        const name = nameOf(child);
        if (name) line += ' ' + esc(name);
        if (/^h[1-6]$/.test(tag)) line += ' [level=' + tag[1] + ']';
        if (interactive(child, role)) {
          refCounter += 1;
          const ref = 'e' + refCounter;
          child.setAttribute('data-openproxy-browsermcp-ref', ref);
          line += ' [ref=' + ref + ']';
        }
        if (child.checked) line += ' [checked]';
        if (child.disabled) line += ' [disabled]';
        if ((tag === 'input' || tag === 'textarea') && child.value) {
          line += ': ' + esc(child.value);
        }
        lines.push(line);
        childDepth = depth + 1;
      } else if (child.children.length === 0) {
        const text = (child.innerText || '').trim();
        if (text) {
          lines.push('  '.repeat(depth) + '- text: ' + esc(text));
          continue;
        }
      }
      walk(child, childDepth);
      if (lines.length > 5000) return;
    }
  }
  walk(document.body || document.documentElement, 0);
  return '- Page URL: ' + location.href + '\n- Page Title: ' + document.title +
    (lines.length ? '\n' + lines.join('\n') : '\n- (empty page)');
})()"#;

fn ref_selector(reference: &str) -> String {
    format!(
        "[data-openproxy-browsermcp-ref={}]",
        serde_json::to_string(reference).unwrap_or_else(|_| "\"\"".to_string())
    )
}

fn click_js(reference: &str) -> String {
    format!(
        r#"(() => {{
  const el = document.querySelector({});
  if (!el) return {{ok: false, error: 'element ref "{}" not found on the page; take a fresh browser_snapshot'}};
  el.scrollIntoView({{block: 'center'}});
  if (el.focus) el.focus();
  el.click();
  const label = (el.getAttribute && (el.getAttribute('aria-label') || el.innerText || el.value)) || el.tagName;
  return {{ok: true, label: String(label).trim().split('\n')[0].slice(0, 200)}};
}})()"#,
        serde_json::to_string(&ref_selector(reference)).unwrap_or_default(),
        reference.replace('"', "'"),
    )
}

fn type_js(reference: &str, text: &str) -> String {
    format!(
        r#"(() => {{
  const el = document.querySelector({});
  if (!el) return {{ok: false, error: 'element ref "{}" not found on the page; take a fresh browser_snapshot'}};
  const text = {};
  el.scrollIntoView({{block: 'center'}});
  if (el.focus) el.focus();
  const tag = el.tagName.toLowerCase();
  if (tag === 'input' || tag === 'textarea') {{
    const proto = tag === 'textarea' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, 'value').set;
    setter.call(el, text);
    el.dispatchEvent(new InputEvent('input', {{bubbles: true, inputType: 'insertText', data: text}}));
    el.dispatchEvent(new Event('change', {{bubbles: true}}));
    return {{ok: true}};
  }}
  if (tag === 'select') {{
    const opt = [...el.options].find(o => o.value === text || o.text === text);
    if (!opt) return {{ok: false, error: 'no option matching "' + text + '" in select element "{}"'}};
    el.value = opt.value;
    el.dispatchEvent(new Event('change', {{bubbles: true}}));
    return {{ok: true}};
  }}
  if (el.isContentEditable) {{
    document.execCommand('selectAll', false, null);
    if (!document.execCommand('insertText', false, text)) el.textContent = text;
    el.dispatchEvent(new InputEvent('input', {{bubbles: true, inputType: 'insertText', data: text}}));
    return {{ok: true}};
  }}
  return {{ok: false, error: 'element "{}" (' + tag + ') is not editable'}};
}})()"#,
        serde_json::to_string(&ref_selector(reference)).unwrap_or_default(),
        reference.replace('"', "'"),
        serde_json::to_string(text).unwrap_or_default(),
        reference.replace('"', "'"),
        reference.replace('"', "'"),
    )
}

/// CDP `Input.dispatchKeyEvent` params (keyDown + keyUp) for a key
/// name or `+`-combo (`Control+A`, `Shift+Tab`, single characters).
/// CDP modifier bitfield: Alt=1, Ctrl=2, Meta=4, Shift=8.
fn key_event_params(key: &str) -> Result<Vec<Value>, String> {
    let parts: Vec<&str> = key.split('+').map(str::trim).collect();
    let (modifiers, main) = parts.split_at(parts.len().saturating_sub(1));
    let main = main.first().copied().unwrap_or("");
    let mut modifier_bits = 0u64;
    for m in modifiers {
        modifier_bits |= match m.to_ascii_lowercase().as_str() {
            "alt" | "option" => 1,
            "control" | "ctrl" => 2,
            "meta" | "command" | "cmd" | "win" => 4,
            "shift" => 8,
            other => {
                return Err(format!(
                    "unknown key modifier \"{other}\" in \"{key}\" (use Alt/Control/Meta/Shift)"
                ));
            }
        };
    }
    let named: Option<(&str, &str, u64)> = match main {
        "Enter" | "Return" => Some(("Enter", "Enter", 13)),
        "Tab" => Some(("Tab", "Tab", 9)),
        "Escape" | "Esc" => Some(("Escape", "Escape", 27)),
        "Backspace" => Some(("Backspace", "Backspace", 8)),
        "Delete" | "Del" => Some(("Delete", "Delete", 46)),
        "ArrowLeft" | "Left" => Some(("ArrowLeft", "ArrowLeft", 37)),
        "ArrowUp" | "Up" => Some(("ArrowUp", "ArrowUp", 38)),
        "ArrowRight" | "Right" => Some(("ArrowRight", "ArrowRight", 39)),
        "ArrowDown" | "Down" => Some(("ArrowDown", "ArrowDown", 40)),
        "Home" => Some(("Home", "Home", 36)),
        "End" => Some(("End", "End", 35)),
        "PageUp" => Some(("PageUp", "PageUp", 33)),
        "PageDown" => Some(("PageDown", "PageDown", 34)),
        "Space" | " " => Some((" ", "Space", 32)),
        _ => None,
    };
    let (key_name, code, vk, text) = if let Some((k, c, v)) = named {
        (k.to_string(), c.to_string(), v, None)
    } else if main.len() == 2
        && main.starts_with('F')
        && main[1..]
            .parse::<u64>()
            .is_ok_and(|n| (1..=12).contains(&n))
    {
        let n: u64 = main[1..].parse().unwrap_or(1);
        (main.to_string(), main.to_string(), 111 + n, None)
    } else if main.chars().count() == 1 {
        let ch = main.chars().next().expect("one char");
        let code = if ch.is_ascii_alphabetic() {
            format!("Key{}", ch.to_ascii_uppercase())
        } else if ch.is_ascii_digit() {
            format!("Digit{ch}")
        } else {
            String::new()
        };
        let text = if modifier_bits & (1 | 2 | 4) == 0 {
            Some(ch.to_string())
        } else {
            None
        };
        (
            ch.to_string(),
            code,
            u64::from(ch.to_ascii_uppercase() as u32),
            text,
        )
    } else {
        return Err(format!(
            "unknown key \"{key}\": use a named key (Enter, Tab, Escape, ArrowDown, F5, ...), \
             a single character, or a combo like \"Control+A\""
        ));
    };
    let mut down = json!({
        "type": "keyDown",
        "key": key_name,
        "code": code,
        "windowsVirtualKeyCode": vk,
        "nativeVirtualKeyCode": vk,
        "modifiers": modifier_bits,
    });
    if let Some(text) = text {
        down["text"] = json!(text);
    }
    let up = json!({
        "type": "keyUp",
        "key": key_name,
        "code": code,
        "windowsVirtualKeyCode": vk,
        "nativeVirtualKeyCode": vk,
        "modifiers": modifier_bits,
    });
    Ok(vec![down, up])
}

impl CdpBrowserBackend {
    fn page(&mut self) -> Result<&mut CdpPage, String> {
        if self.page.is_none() {
            let mut page = CdpPage::connect(&self.endpoint).map_err(|e| {
                format!(
                    "browsermcp could not attach to the pooled Chromium at {}: {}",
                    self.endpoint, e.message
                )
            })?;
            // Capture console output from the first navigation on.
            let _ = page.add_script_on_new_document(CONSOLE_HOOK);
            let _ = page.evaluate(CONSOLE_HOOK);
            self.page = Some(page);
        }
        Ok(self.page.as_mut().expect("page just created"))
    }

    /// Run `f` against the page; a dead CDP connection drops the
    /// page so the next tool re-attaches instead of failing forever.
    fn with_page<T>(
        &mut self,
        f: impl FnOnce(&mut CdpPage) -> Result<T, String>,
    ) -> Result<T, String> {
        let result = f(self.page()?);
        let dead = matches!(&result, Err(e) if e.contains("CDP connection closed")
            || e.contains("websocket")
            || e.contains("unreachable"));
        if dead {
            self.page = None;
        }
        result
    }
}

fn wait_for_load(page: &mut CdpPage, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        match page.evaluate("document.readyState") {
            Ok(Value::String(state)) if state == "complete" => return,
            _ if Instant::now() >= deadline => return,
            _ => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn page_url(page: &mut CdpPage) -> String {
    page.evaluate("location.href")
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

impl BrowserBackend for CdpBrowserBackend {
    fn navigate(&mut self, url: &str) -> Result<String, String> {
        let url = url.to_string();
        self.with_page(|page| {
            let result = page
                .call("Page.navigate", json!({"url": url}))
                .map_err(|e| e.message)?;
            let error_text = result
                .get("errorText")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !error_text.is_empty() {
                return Err(format!("navigation to {url} failed: {error_text}"));
            }
            wait_for_load(page, Duration::from_secs(15));
            Ok(format!("Navigated to {}", page_url(page)))
        })
    }

    fn snapshot(&mut self) -> Result<String, String> {
        self.with_page(|page| {
            page.evaluate(SNAPSHOT_JS)
                .map_err(|e| e.message)?
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| "snapshot evaluate returned no text".to_string())
        })
    }

    fn click(&mut self, element: Option<&str>, reference: &str) -> Result<String, String> {
        let js = click_js(reference);
        let element = element.map(str::to_string);
        self.with_page(|page| {
            let result = page.evaluate(&js).map_err(|e| e.message)?;
            if result.get("ok").and_then(Value::as_bool) == Some(true) {
                // Give click-triggered navigation a chance to settle
                // before the engine snapshots.
                std::thread::sleep(Duration::from_millis(300));
                wait_for_load(page, Duration::from_secs(5));
                let label = element
                    .clone()
                    .or_else(|| {
                        result
                            .get("label")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "element".to_string());
                Ok(format!("Clicked \"{label}\""))
            } else {
                Err(result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("click failed")
                    .to_string())
            }
        })
    }

    fn type_text(
        &mut self,
        element: Option<&str>,
        reference: &str,
        text: &str,
        submit: bool,
    ) -> Result<String, String> {
        let js = type_js(reference, text);
        let headline = format!("Typed \"{text}\" into {}", element.unwrap_or(reference));
        self.with_page(|page| {
            let result = page.evaluate(&js).map_err(|e| e.message)?;
            if result.get("ok").and_then(Value::as_bool) != Some(true) {
                return Err(result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("type failed")
                    .to_string());
            }
            if submit {
                for params in key_event_params("Enter")? {
                    page.call("Input.dispatchKeyEvent", params)
                        .map_err(|e| e.message)?;
                }
                std::thread::sleep(Duration::from_millis(300));
                wait_for_load(page, Duration::from_secs(5));
            }
            Ok(headline.clone())
        })
    }

    fn screenshot(&mut self) -> Result<Screenshot, String> {
        self.with_page(|page| {
            let result = page
                .call(
                    "Page.captureScreenshot",
                    json!({"format": "png", "captureBeyondViewport": false}),
                )
                .map_err(|e| e.message)?;
            let data = result
                .get("data")
                .and_then(Value::as_str)
                .ok_or_else(|| "screenshot returned no image data".to_string())?;
            Ok(Screenshot {
                data: data.to_string(),
                mime_type: "image/png".to_string(),
            })
        })
    }

    fn console_logs(&mut self) -> Result<String, String> {
        self.with_page(|page| {
            let raw = page
                .evaluate("JSON.stringify(window.__openproxyConsoleLogs || [])")
                .map_err(|e| e.message)?;
            let logs: Vec<String> = raw
                .as_str()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            if logs.is_empty() {
                Ok("No console logs captured since the page was opened.".to_string())
            } else {
                Ok(logs.join("\n"))
            }
        })
    }

    fn wait(&mut self, seconds: f64) -> Result<String, String> {
        std::thread::sleep(Duration::from_secs_f64(seconds));
        Ok(format!("Waited {seconds} seconds"))
    }

    fn press_key(&mut self, key: &str) -> Result<String, String> {
        let events = key_event_params(key)?;
        self.with_page(|page| {
            for params in events {
                page.call("Input.dispatchKeyEvent", params)
                    .map_err(|e| e.message)?;
            }
            Ok(format!("Pressed {key}"))
        })
    }

    fn go_back(&mut self) -> Result<String, String> {
        self.history_step(-1, "back")
    }

    fn go_forward(&mut self) -> Result<String, String> {
        self.history_step(1, "forward")
    }
}

impl CdpBrowserBackend {
    fn history_step(&mut self, delta: i64, direction: &str) -> Result<String, String> {
        self.with_page(|page| {
            let history = page
                .call("Page.getNavigationHistory", json!({}))
                .map_err(|e| e.message)?;
            let current = history
                .get("currentIndex")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let entries = history
                .get("entries")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let target = current + delta;
            if target < 0 || target as usize >= entries.len() {
                return Err(format!(
                    "no {} page in browser history",
                    if delta < 0 { "previous" } else { "next" }
                ));
            }
            let entry = &entries[target as usize];
            let entry_id = entry.get("id").cloned().unwrap_or(Value::Null);
            page.call("Page.navigateToHistoryEntry", json!({"entryId": entry_id}))
                .map_err(|e| e.message)?;
            wait_for_load(page, Duration::from_secs(10));
            let url = entry
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            Ok(format!("Navigated {direction} to {url}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    async fn status_body(resp: Response) -> (StatusCode, String) {
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn unknown_plugin_404() {
        let (s, b) =
            status_body(message_post(Path("nope".into()), axum::body::Bytes::new()).await).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(b.contains("Unknown plugin: nope"));
    }

    #[tokio::test]
    async fn known_plugin_message_202_native_no_npx() {
        // Native bridge: initialize is accepted and answered
        // in-process; no `npx` spawn, no 502 for a missing Node.
        let body = axum::body::Bytes::from_static(
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        );
        let (s, b) = status_body(message_post(Path("browsermcp".into()), body).await).await;
        assert_eq!(s, StatusCode::ACCEPTED, "body: {b}");
    }

    #[tokio::test]
    async fn known_plugin_bad_json_400() {
        let body = axum::body::Bytes::from_static(b"not-json");
        let (s, b) = status_body(message_post(Path("browsermcp".into()), body).await).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(b.contains("Invalid JSON"));
    }

    #[tokio::test]
    async fn sse_unknown_plugin_404() {
        let (s, b) = status_body(sse_get(Path("nope".into())).await).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(b.contains("Unknown plugin: nope"));
    }

    #[test]
    fn frame_shapes_match_oracle() {
        assert_eq!(
            sse_frame("endpoint", "/api/mcp/browsermcp/message?sessionId=42"),
            "event: endpoint\ndata: /api/mcp/browsermcp/message?sessionId=42\n\n"
        );
        assert_eq!(sse_frame("message", "{}"), "event: message\ndata: {}\n\n");
    }

    // -- bridge round-trip with an injected fake backend ------------

    struct FakeBackend;

    impl BrowserBackend for FakeBackend {
        fn navigate(&mut self, url: &str) -> Result<String, String> {
            Ok(format!("Navigated to {url}"))
        }
        fn snapshot(&mut self) -> Result<String, String> {
            Ok("- Page URL: https://example.com/\n- button \"Go\" [ref=e1]".into())
        }
        fn click(&mut self, _e: Option<&str>, r: &str) -> Result<String, String> {
            Ok(format!("Clicked {r}"))
        }
        fn type_text(
            &mut self,
            _e: Option<&str>,
            _r: &str,
            _t: &str,
            _s: bool,
        ) -> Result<String, String> {
            Ok("Typed".into())
        }
        fn screenshot(&mut self) -> Result<Screenshot, String> {
            Ok(Screenshot {
                data: "AAAA".into(),
                mime_type: "image/png".into(),
            })
        }
        fn console_logs(&mut self) -> Result<String, String> {
            Ok("[log] hi".into())
        }
        fn wait(&mut self, _s: f64) -> Result<String, String> {
            Ok("Waited".into())
        }
        fn press_key(&mut self, k: &str) -> Result<String, String> {
            Ok(format!("Pressed {k}"))
        }
        fn go_back(&mut self) -> Result<String, String> {
            Err("no previous page in browser history".into())
        }
        fn go_forward(&mut self) -> Result<String, String> {
            Err("no next page in browser history".into())
        }
    }

    async fn recv_reply(rx: &mut broadcast::Receiver<String>) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("reply within 5s")
            .expect("broadcast open");
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn bridge_initialize_list_call_round_trip() {
        let entry = new_bridge(|| Ok(Box::new(FakeBackend) as BoxedBackend));
        let (_sid, mut rx) = register_session(&entry).await.unwrap();

        dispatch(
            &entry,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
        )
        .unwrap();
        let init = recv_reply(&mut rx).await;
        assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(init["result"]["serverInfo"]["name"], "browsermcp");

        dispatch(
            &entry,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )
        .unwrap();
        dispatch(
            &entry,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        )
        .unwrap();
        let list = recv_reply(&mut rx).await;
        assert_eq!(list["id"], 2);
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 10);

        dispatch(
            &entry,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
                "name":"browser_navigate","arguments":{"url":"https://example.com/"}}}),
        )
        .unwrap();
        let call = recv_reply(&mut rx).await;
        assert_eq!(call["result"]["isError"], false, "{call}");
        assert!(
            call["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("[ref=e1]"),
            "{call}"
        );
    }

    #[tokio::test]
    async fn bridge_no_browser_tools_call_is_explicit_error() {
        let entry = new_bridge(|| {
            Err("browsermcp requires a Chrome/Chromium browser: none found".to_string())
        });
        let (_sid, mut rx) = register_session(&entry).await.unwrap();
        dispatch(
            &entry,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":"browser_snapshot","arguments":{}}}),
        )
        .unwrap();
        let call = recv_reply(&mut rx).await;
        assert_eq!(call["result"]["isError"], true);
        let text = call["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Chrome/Chromium"), "{text}");
        assert!(!text.contains("npx"), "{text}");
    }

    #[test]
    fn dispatch_queue_is_bounded() {
        // Entry with a 1-deep inbox and no bridge thread draining
        // it: first message queues, second is a precise Full
        // (503 at the route), never an unbounded queue.
        let (tx, _rx) = broadcast::channel::<String>(4);
        let (inbox, _inbox_rx) = mpsc::sync_channel::<Value>(1);
        let entry = BridgeEntry {
            tx,
            sessions: Mutex::new(HashMap::new()),
            inbox,
        };
        assert!(dispatch(&entry, json!({"id": 1})).is_ok());
        assert_eq!(dispatch(&entry, json!({"id": 2})), Err(DispatchError::Full));
    }

    #[tokio::test]
    async fn sse_sessions_are_capped() {
        let entry = new_bridge(|| Ok(Box::new(FakeBackend) as BoxedBackend));
        let mut held = Vec::new();
        for _ in 0..MAX_SESSIONS {
            held.push(register_session(&entry).await.unwrap());
        }
        assert!(register_session(&entry).await.is_none());
    }

    #[test]
    fn key_params_named_combo_and_unknown() {
        let enter = key_event_params("Enter").unwrap();
        assert_eq!(enter[0]["type"], "keyDown");
        assert_eq!(enter[0]["key"], "Enter");
        assert_eq!(enter[0]["windowsVirtualKeyCode"], 13);
        assert_eq!(enter[1]["type"], "keyUp");

        let combo = key_event_params("Control+Shift+P").unwrap();
        assert_eq!(combo[0]["modifiers"], 2 | 8);
        assert_eq!(combo[0]["key"], "P");
        assert_eq!(combo[0]["code"], "KeyP");
        assert!(combo[0].get("text").is_none(), "no text with Ctrl");

        let plain = key_event_params("a").unwrap();
        assert_eq!(plain[0]["text"], "a");

        assert!(key_event_params("Banana")
            .unwrap_err()
            .contains("unknown key"));
        assert!(key_event_params("Hyper+A")
            .unwrap_err()
            .contains("unknown key modifier"));
    }

    #[test]
    fn ref_js_pins_snapshot_attribute() {
        assert!(SNAPSHOT_JS.contains("data-openproxy-browsermcp-ref"));
        assert!(SNAPSHOT_JS.contains("[ref="));
        assert!(click_js("e3").contains("data-openproxy-browsermcp-ref=\\\"e3\\\""));
        assert!(type_js("e1", "hi \"there\"").contains("hi \\\"there\\\""));
    }

    // -- fake CDP fixture: real CdpBrowserBackend over loopback ----

    /// Minimal fake Chromium DevTools endpoint: HTTP `/json/new`
    /// plus a websocket answering CDP methods with canned results.
    fn spawn_fake_cdp() -> String {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                std::thread::spawn(move || {
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                    if head.starts_with("PUT /json/new") {
                        let body = format!(
                            "{{\"webSocketDebuggerUrl\":\"ws://127.0.0.1:{port}/devtools/page/1\"}}"
                        );
                        let _ = stream.write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                                body.len(),
                                body
                            )
                            .as_bytes(),
                        );
                        return;
                    }
                    if head.contains("Upgrade: websocket") {
                        let _ = stream.write_all(
                            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: dummy\r\n\r\n",
                        );
                        fake_cdp_ws_loop(&mut stream);
                    }
                });
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn fake_cdp_ws_loop(stream: &mut std::net::TcpStream) {
        use std::io::{Read as _, Write as _};
        let mut buffer: Vec<u8> = Vec::new();
        let read_exact =
            |stream: &mut std::net::TcpStream, buffer: &mut Vec<u8>, n: usize| -> Option<Vec<u8>> {
                while buffer.len() < n {
                    let mut chunk = [0u8; 16384];
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return None,
                        Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                    }
                }
                Some(buffer.drain(..n).collect())
            };
        loop {
            let Some(header) = read_exact(stream, &mut buffer, 2) else {
                return;
            };
            let opcode = header[0] & 0x0f;
            let masked = header[1] & 0x80 != 0;
            let mut len = (header[1] & 0x7f) as u64;
            if len == 126 {
                let Some(ext) = read_exact(stream, &mut buffer, 2) else {
                    return;
                };
                len = u64::from(u16::from_be_bytes([ext[0], ext[1]]));
            } else if len == 127 {
                let Some(ext) = read_exact(stream, &mut buffer, 8) else {
                    return;
                };
                len = u64::from_be_bytes(ext.try_into().unwrap());
            }
            let mask = if masked {
                match read_exact(stream, &mut buffer, 4) {
                    Some(m) => Some(m),
                    None => return,
                }
            } else {
                None
            };
            let Some(mut payload) = read_exact(stream, &mut buffer, len as usize) else {
                return;
            };
            if let Some(mask) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }
            if opcode == 0x8 {
                return;
            }
            if opcode != 0x1 {
                continue;
            }
            let request: Value = serde_json::from_slice(&payload).unwrap_or(Value::Null);
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            let method = request.get("method").and_then(Value::as_str).unwrap_or("");
            let result = fake_cdp_result(method, &request);
            let reply = json!({"id": id, "result": result}).to_string();
            // Server frames are unmasked.
            let mut frame = vec![0x81u8];
            let bytes = reply.as_bytes();
            if bytes.len() < 126 {
                frame.push(bytes.len() as u8);
            } else if bytes.len() <= 0xffff {
                frame.push(126);
                frame.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
            } else {
                frame.push(127);
                frame.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
            }
            frame.extend_from_slice(bytes);
            if stream.write_all(&frame).is_err() {
                return;
            }
        }
    }

    fn fake_cdp_result(method: &str, request: &Value) -> Value {
        match method {
            "Page.navigate" => json!({"frameId": "F1", "loaderId": "L1"}),
            "Page.captureScreenshot" => json!({"data": "iVBORw0KGgo="}),
            "Page.getNavigationHistory" => json!({
                "currentIndex": 1,
                "entries": [
                    {"id": 1, "url": "https://example.com/a", "title": "A"},
                    {"id": 2, "url": "https://example.com/b", "title": "B"}
                ]
            }),
            "Runtime.evaluate" => {
                let expr = request
                    .pointer("/params/expression")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let value = if expr.contains("__openproxyConsoleHook") {
                    Value::Null
                } else if expr.contains("document.readyState") {
                    json!("complete")
                } else if expr.contains("location.href") && !expr.contains("Page URL") {
                    json!("https://example.com/b")
                } else if expr.contains("Page URL") {
                    json!(
                        "- Page URL: https://example.com/b\n- Page Title: B\n- textbox \"Name\" [ref=e1]\n- button \"Go\" [ref=e2]"
                    )
                } else if expr.contains(".click()") {
                    json!({"ok": true, "label": "Go"})
                } else if expr.contains("insertText") {
                    json!({"ok": true})
                } else if expr.contains("__openproxyConsoleLogs") {
                    json!("[\"[log] fixture ready\"]")
                } else {
                    Value::Null
                };
                json!({"result": {"type": "object", "value": value}})
            }
            _ => json!({}),
        }
    }

    #[test]
    fn cdp_backend_against_fake_cdp_fixture() {
        let endpoint = spawn_fake_cdp();
        let mut backend = CdpBrowserBackend {
            _lease: None,
            endpoint,
            page: None,
        };
        let nav = backend.navigate("https://example.com/b").unwrap();
        assert!(nav.contains("https://example.com/b"), "{nav}");

        let snapshot = backend.snapshot().unwrap();
        assert!(snapshot.contains("[ref=e2]"), "{snapshot}");

        let clicked = backend.click(Some("Go button"), "e2").unwrap();
        assert!(clicked.contains("Go button"), "{clicked}");

        let typed = backend.type_text(None, "e1", "hello", true).unwrap();
        assert!(typed.contains("hello"), "{typed}");

        let shot = backend.screenshot().unwrap();
        assert_eq!(shot.mime_type, "image/png");
        assert_eq!(shot.data, "iVBORw0KGgo=");

        let logs = backend.console_logs().unwrap();
        assert!(logs.contains("fixture ready"), "{logs}");

        backend.press_key("Control+A").unwrap();
        assert!(backend.press_key("Banana").is_err());

        let back = backend.go_back().unwrap();
        assert!(back.contains("https://example.com/a"), "{back}");
    }
}
