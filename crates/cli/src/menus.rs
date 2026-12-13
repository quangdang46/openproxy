//! Pure cores ported from `cli/src/cli/menus/*.js` (static
//! provider tables from `providers.js`, `getAuthType`,
//! `countConnectionsByProvider`, `buildProviderHeader`,
//! `formatModel`, `formatComboLabel`, and the `displayApiKeys`
//! box text from `apiKeys.js`); the five interactive menu loops
//! and all prompts/API calls stay JS. `maskKey`/`formatDate`/
//! `getRelativeTime` used by the box text are already ported in
//! `rust/cli-utils` — here they arrive as formatted strings
//! (parameters), so the box shaping is the only new logic.

// NOTE: raw-mode termios FFI below uses small audited unsafe blocks.

use serde_json::{Value, json};
/// `COLORS` (`providers.js:9-14`, subset used by the header).
pub mod colors {
    pub const RESET: &str = "\u{1b}[0m";
    pub const CYAN: &str = "\u{1b}[36m";
    pub const DIM: &str = "\u{1b}[2m";
}

/// `OAUTH_PROVIDERS` (`providers.js:147-157`): id -> alias.
pub const OAUTH_PROVIDERS: &[(&str, &str)] = &[
    ("claude", "cc"),
    ("codex", "cx"),
    ("gemini-cli", "gc"),
    ("github", "gh"),
    ("antigravity", "ag"),
    ("iflow", "if"),
    ("qwen", "qw"),
    ("kiro", "kr"),
    ("glm", "glm"),
];

/// `APIKEY_PROVIDERS` (`providers.js:159-167`): ids.
pub const APIKEY_PROVIDERS: &[&str] = &[
    "openrouter",
    "glm",
    "minimax",
    "kimi",
    "openai",
    "anthropic",
    "gemini",
];

/// `PROVIDER_MODELS` (`providers.js:17-140`): alias -> model ids,
/// verbatim from the JS static table.
pub const PROVIDER_MODELS: &[(&str, &[&str])] = &[
    (
        "cc",
        &[
            "claude-opus-4-5-20251101",
            "claude-sonnet-4-5-20250929",
            "claude-haiku-4-5-20251001",
        ],
    ),
    (
        "cx",
        &[
            "gpt-5.2-codex",
            "gpt-5.2",
            "gpt-5.1-codex-max",
            "gpt-5.1-codex",
            "gpt-5.1-codex-mini",
            "gpt-5.1",
            "gpt-5-codex",
            "gpt-5-codex-mini",
        ],
    ),
    (
        "gc",
        &[
            "gemini-3-flash-preview",
            "gemini-3-pro-preview",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
        ],
    ),
    (
        "qw",
        &["qwen3-coder-plus", "qwen3-coder-flash", "vision-model"],
    ),
    (
        "if",
        &[
            "qwen3-coder-plus",
            "kimi-k2",
            "kimi-k2-thinking",
            "deepseek-r1",
            "deepseek-v3.2-chat",
            "deepseek-v3.2-reasoner",
            "minimax-m2",
            "glm-4.7",
        ],
    ),
    (
        "ag",
        &[
            "gemini-3.8-flash-high",
            "gemini-3.8-flash-medium",
            "gemini-3.8-flash-low",
            "gemini-3.7-flash-high",
            "gemini-3.7-flash-medium",
            "gemini-3.7-flash-low",
            "gemini-3.6-flash-high",
            "gemini-3.6-flash-medium",
            "gemini-3.6-flash-low",
            "gemini-3-flash-agent",
            "gemini-3.5-flash-low",
            "gemini-3.5-flash-extra-low",
            "gemini-pro-agent",
            "gemini-3.1-pro-low",
            "claude-sonnet-5-5",
            "claude-sonnet-5-5-low",
            "claude-sonnet-5-5-medium",
            "claude-sonnet-5-5-high",
            "claude-opus-5-5",
            "claude-opus-5-5-low",
            "claude-opus-5-5-medium",
            "claude-opus-5-5-high",
            "claude-sonnet-4-6",
            "claude-opus-4-6-thinking",
            "gpt-oss-120b-medium",
            "gemini-3-flash",
        ],
    ),
    (
        "gh",
        &[
            "gpt-5",
            "gpt-5-mini",
            "gpt-5.1-codex",
            "gpt-5.1-codex-max",
            "gpt-4.1",
            "claude-4.5-sonnet",
            "claude-4.5-opus",
            "claude-4.5-haiku",
            "gemini-3-pro",
            "gemini-3-flash",
            "gemini-2.5-pro",
            "grok-code-fast-1",
        ],
    ),
    (
        "kr",
        &["claude-sonnet-5", "claude-sonnet-4.5", "claude-haiku-4.5"],
    ),
    (
        "openai",
        &["gpt-4o", "gpt-4o-mini", "gpt-4-turbo", "o1", "o1-mini"],
    ),
    (
        "anthropic",
        &[
            "claude-sonnet-4-20250514",
            "claude-opus-4-20250514",
            "claude-3-5-sonnet-20241022",
        ],
    ),
    (
        "gemini",
        &[
            "gemini-3.8-flash",
            "gemini-3.7-flash",
            "gemini-3.6-flash",
            "gemini-3.5-flash-lite",
            "gemini-3-pro-preview",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
        ],
    ),
    ("openrouter", &["auto"]),
    ("glm", &["glm-4.7", "glm-4.6v"]),
    ("kimi", &["kimi-latest"]),
    ("minimax", &["MiniMax-M2.1"]),
];

/// `getAuthType` (`providers.js:169-171`): oauth ids -> "oauth".
pub fn get_auth_type(provider_id: &str) -> &'static str {
    if OAUTH_PROVIDERS.iter().any(|(id, _)| *id == provider_id) {
        "oauth"
    } else {
        "apikey"
    }
}

/// `ALL_PROVIDERS[providerId].alias || providerId`
/// (`providers.js:270-271`): oauth table first, api-key table
/// has no alias field (falls back to the id), unknown -> id.
pub fn provider_alias(provider_id: &str) -> String {
    OAUTH_PROVIDERS
        .iter()
        .find(|(id, _)| *id == provider_id)
        .map(|(_, alias)| alias.to_string())
        .unwrap_or_else(|| provider_id.to_string())
}

/// `countConnectionsByProvider` (`providers.js:178-185`):
/// `conn.provider || conn.providerId` counted in order.
pub fn count_connections_by_provider(connections: &[Value]) -> Value {
    let mut out = serde_json::Map::new();
    for conn in connections {
        let pid = first_truthy_str(conn, &["provider", "providerId"]);
        let key = pid.unwrap_or_else(|| "undefined".to_string());
        let entry = out.entry(key).or_insert_with(|| json!(0));
        if let Some(n) = entry.as_i64() {
            *entry = json!(n + 1);
        }
    }
    Value::Object(out)
}

fn first_truthy_str(obj: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            let truthy = match v {
                Value::Null | Value::Bool(false) => false,
                Value::String(s) => !s.is_empty(),
                Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
                _ => true,
            };
            if truthy {
                return Some(match v {
                    Value::String(s) => s.clone(),
                    Value::Bool(b) => b.to_string(),
                    Value::Number(n) => n.to_string(),
                    other => serde_json::to_string(other).unwrap_or_default(),
                });
            }
        }
    }
    None
}

/// `buildProviderHeader` (`providers.js:269-290`): alias line +
/// first-5 models line (or the no-models line).
pub fn build_provider_header(provider_id: &str) -> String {
    let alias = provider_alias(provider_id);
    let mut lines = vec![format!("Alias: {}{}{}", colors::CYAN, alias, colors::RESET)];
    let ids: &[&str] = PROVIDER_MODELS
        .iter()
        .find(|(a, _)| *a == alias.as_str())
        .map(|(_, ids)| *ids)
        .unwrap_or(&[]);
    if !ids.is_empty() {
        let model_list = ids[..ids.len().min(5)]
            .iter()
            .map(|id| format!("{alias}/{id}"))
            .collect::<Vec<_>>()
            .join(", ");
        let more = if ids.len() > 5 {
            format!(" (+{} more)", ids.len() - 5)
        } else {
            String::new()
        };
        lines.push(format!(
            "Models: {}{}{}{}",
            colors::DIM,
            model_list,
            more,
            colors::RESET
        ));
    } else {
        lines.push(format!(
            "Models: {}No models configured{}",
            colors::DIM,
            colors::RESET
        ));
    }
    lines.join("\n")
}

/// `formatModel` (`combos.js:12-19`): string passthrough; object
/// -> `id || name || provider/model || JSON`; else `String(model)`.
pub fn format_model(model: &Value) -> String {
    match model {
        Value::String(s) => s.clone(),
        Value::Object(_) => {
            for k in ["id", "name"] {
                if let Some(v) = model.get(k)
                    && let Some(s) = v.as_str().filter(|s| !s.is_empty())
                {
                    return s.to_string();
                }
            }
            let p = model.get("provider");
            let m = model.get("model");
            match (p, m) {
                (Some(Value::String(ps)), Some(Value::String(ms))) => format!("{ps}/{ms}"),
                _ => serde_json::to_string(model).unwrap_or_default(),
            }
        }
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(_) => serde_json::to_string(model).unwrap_or_default(),
    }
}

/// `formatComboLabel` (`combos.js:200-210`): `"name: models"`,
/// models chain truncated to 40 chars (37 + "...").
pub fn format_combo_label(combo: &Value) -> String {
    let name = combo.get("name").and_then(Value::as_str).unwrap_or("");
    let chain = combo
        .get("models")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(format_model)
                .collect::<Vec<_>>()
                .join(" \u{2192} ")
        })
        .unwrap_or_default();
    let display = if chain.chars().count() > 40 {
        let kept: String = chain.chars().take(37).collect();
        format!("{kept}...")
    } else {
        chain
    };
    format!("{name}: {display}")
}

/// `displayApiKeys` box text (`apiKeys.js:14-53`) over
/// already-formatted fields: each key is
/// `{name, masked_key, created, last_used: Option<String>}`.
pub fn display_api_keys_box(keys: &[Value]) -> Vec<String> {
    let mut lines = vec![
        "\u{250c}\u{2500}".to_string() + &"\u{2500}".repeat(55) + "\u{2510}",
        "\u{2502}  \u{1f511} API Keys Management                                 \u{2502}"
            .to_string(),
        "\u{251c}\u{2500}".to_string() + &"\u{2500}".repeat(55) + "\u{251d}",
        "\u{2502}                                                          \u{2502}".to_string(),
    ];
    // Rebuild exact fixed lines from the JS literals.
    lines[0] = "┌─────────────────────────────────────────────────────────┐".to_string();
    lines[1] = "│  🔑 API Keys Management                                 │".to_string();
    lines[2] = "├─────────────────────────────────────────────────────────┤".to_string();
    lines[3] = "│                                                          │".to_string();
    if keys.is_empty() {
        lines.push("│  No API keys found.                                     │".to_string());
    } else {
        let n = keys.len().to_string();
        lines.push(format!(
            "│  Your API Keys ({n}):{}│",
            " ".repeat(42usize.saturating_sub(n.len()))
        ));
        for (i, key) in keys.iter().enumerate() {
            let name = key.get("name").and_then(Value::as_str).unwrap_or("");
            let idx = (i + 1).to_string();
            lines.push("│                                                          │".to_string());
            lines.push(format!(
                "│  {idx}. {name}{}│",
                " ".repeat(52usize.saturating_sub(idx.len() + name.len()))
            ));
            let masked = key.get("masked_key").and_then(Value::as_str).unwrap_or("");
            lines.push(format!(
                "│     Key: {masked}{}│",
                " ".repeat(47usize.saturating_sub(masked.len()))
            ));
            let created = key.get("created").and_then(Value::as_str).unwrap_or("");
            lines.push(format!(
                "│     Created: {created}{}│",
                " ".repeat(43usize.saturating_sub(created.len()))
            ));
            match key.get("last_used").and_then(Value::as_str) {
                Some(last) => lines.push(format!(
                    "│     Last used: {last}{}│",
                    " ".repeat(41usize.saturating_sub(last.len()))
                )),
                None => lines.push(
                    "│     Last used: Never                                    │".to_string(),
                ),
            }
        }
    }
    lines.push("│                                                          │".to_string());
    lines.push("│  Actions:                                               │".to_string());
    lines.push("│  1. Create New API Key                                  │".to_string());
    lines.push("│  2. View Full Key (by number)                           │".to_string());
    lines.push("│  3. Copy Key to Clipboard (by number)                   │".to_string());
    lines.push("│  4. Delete Key (by number)                              │".to_string());
    lines.push("│  0. ← Back to Main Menu                                 │".to_string());
    lines.push("└─────────────────────────────────────────────────────────┘".to_string());
    lines
}

// ── Interactive menus (oracle cli/menus/*.js + utils/input.js +
// utils/menuHelper.js) ─────────────────────────────────────────────

/// One keypress, as decoded by [`MenuIo::read_key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKey {
    Up,
    Down,
    Enter,
    Escape,
    CtrlC,
    Char(char),
    Eof,
}

/// Injectable terminal IO seam. Real impl: [`StdMenuIo`]
/// (stdin/stdout, `IsTerminal`); tests drive scripted keys.
pub trait MenuIo {
    fn is_tty(&self) -> bool;
    fn write(&mut self, text: &str);
    fn read_key(&mut self) -> MenuKey;
    /// Line prompt (oracle `prompt()`): write question, read a line.
    fn prompt(&mut self, question: &str) -> String {
        self.write(question);
        let mut line = String::new();
        loop {
            match self.read_key() {
                MenuKey::Enter | MenuKey::Eof => break,
                MenuKey::Char(c) => line.push(c),
                _ => {}
            }
        }
        line.trim().to_string()
    }
}

/// Raw-mode terminal guard (oracle `primeRawOnce`/`suspendRawFor`,
/// `utils/input.js:25-52`): prime once for the whole TUI session,
/// suspend for line prompts, restore on drop. Unix termios via FFI
/// (no crossterm dep); non-TTY and Windows fall back to canonical
/// mode honestly (`active() == false`) — menus still work there via
/// line input, and non-TTY `select_menu` resolves -1 per oracle.
pub struct RawMode {
    #[cfg(unix)]
    saved: Option<[u8; 256]>,
    active: bool,
}

impl RawMode {
    pub fn new() -> Self {
        Self {
            #[cfg(unix)]
            saved: None,
            active: false,
        }
    }

    pub fn active(&self) -> bool {
        self.active
    }

    /// `primeRawOnce`: enable raw mode if stdin is a TTY.
    pub fn prime(&mut self) -> bool {
        if self.active {
            return true;
        }
        use std::io::IsTerminal;
        if !std::io::stdin().is_terminal() {
            return false;
        }
        #[cfg(unix)]
        {
            if let Some(saved) = termios_get() {
                if self.saved.is_none() {
                    self.saved = Some(saved);
                }
                let mut raw = saved;
                termios_make_raw(&mut raw);
                if termios_set(&raw) {
                    self.active = true;
                    return true;
                }
            }
            false
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// `suspendRawFor` first half: restore canonical mode.
    pub fn suspend(&mut self) {
        if !self.active {
            return;
        }
        #[cfg(unix)]
        {
            if let Some(saved) = self.saved {
                termios_set(&saved);
            }
        }
        self.active = false;
    }

    /// `suspendRawFor` second half: re-prime after a line prompt.
    pub fn resume(&mut self) {
        if self.saved_is_some() {
            self.prime();
        }
    }

    fn saved_is_some(&self) -> bool {
        #[cfg(unix)]
        {
            self.saved.is_some()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

impl Default for RawMode {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        self.suspend();
    }
}

#[cfg(unix)]
fn termios_get() -> Option<[u8; 256]> {
    unsafe extern "C" {
        fn tcgetattr(fd: i32, termios: *mut u8) -> i32;
    }
    let mut buf = [0u8; 256];
    // SAFETY: buf is 256 bytes, larger than any platform termios
    // (linux 60, macos 72); fd 0 is stdin.
    let rc = unsafe { tcgetattr(0, buf.as_mut_ptr()) };
    (rc == 0).then_some(buf)
}

#[cfg(unix)]
fn termios_set(buf: &[u8; 256]) -> bool {
    unsafe extern "C" {
        fn tcsetattr(fd: i32, action: i32, termios: *const u8) -> i32;
    }
    // SAFETY: buf came from tcgetattr (possibly flag-masked below);
    // TCSANOW = 0 on linux/macos.
    unsafe { tcsetattr(0, 0, buf.as_ptr()) == 0 }
}

/// cfmakeraw equivalent on the opaque termios buffer: clear
/// ICANON/ECHO/ISIG in c_lflag, set VMIN=1 VTIME=0.
#[cfg(unix)]
fn termios_make_raw(buf: &mut [u8; 256]) {
    #[cfg(target_os = "macos")]
    {
        // tcflag_t is unsigned long; c_lflag at offset 24, c_cc at 32.
        let lflag = u64::from_ne_bytes(buf[24..32].try_into().unwrap());
        let cleared = lflag & !(0x0100 | 0x0008 | 0x0080); // ICANON|ECHO|ISIG
        buf[24..32].copy_from_slice(&cleared.to_ne_bytes());
        buf[32 + 16] = 1; // VMIN
        buf[32 + 17] = 0; // VTIME
    }
    #[cfg(not(target_os = "macos"))]
    {
        // linux: tcflag_t u32; c_lflag at offset 12, c_cc at 17.
        let lflag = u32::from_ne_bytes(buf[12..16].try_into().unwrap());
        let cleared = lflag & !(0x0002 | 0x0008 | 0x0001); // ICANON|ECHO|ISIG
        buf[12..16].copy_from_slice(&cleared.to_ne_bytes());
        buf[17 + 6] = 1; // VMIN
        buf[17 + 5] = 0; // VTIME
    }
}

/// stdin/stdout IO with raw-mode keypress decoding (arrows arrive as
/// ESC [ A/B; lone ESC is Escape; Ctrl-C byte is CtrlC).
pub struct StdMenuIo {
    raw: RawMode,
}

impl StdMenuIo {
    pub fn new() -> Self {
        Self {
            raw: RawMode::new(),
        }
    }
}

impl Default for StdMenuIo {
    fn default() -> Self {
        Self::new()
    }
}

impl MenuIo for StdMenuIo {
    fn is_tty(&self) -> bool {
        use std::io::IsTerminal;
        std::io::stdin().is_terminal()
    }
    fn write(&mut self, text: &str) {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
    }
    fn read_key(&mut self) -> MenuKey {
        use std::io::Read;
        self.raw.prime();
        let mut first = [0u8; 1];
        match std::io::stdin().lock().read(&mut first) {
            Ok(0) | Err(_) => return MenuKey::Eof,
            Ok(_) => {}
        }
        if first[0] != 0x1b {
            return decode_key(&first);
        }
        // ESC: arrow sequences follow immediately in raw mode; a
        // lone ESC (nothing within a short poll) is Escape.
        if !self.raw.active() {
            let mut rest = [0u8; 2];
            return match std::io::stdin().lock().read(&mut rest) {
                Ok(n) if n > 0 => decode_key(&[0x1b, rest[0], *rest.get(1).unwrap_or(&0)]),
                _ => MenuKey::Escape,
            };
        }
        #[cfg(unix)]
        {
            // Poll stdin for 50ms for the rest of the sequence.
            unsafe extern "C" {
                fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
            }
            #[repr(C)]
            struct PollFd {
                fd: i32,
                events: i16,
                revents: i16,
            }
            let mut pfd = PollFd {
                fd: 0,
                events: 1, // POLLIN
                revents: 0,
            };
            // SAFETY: single pollfd on the stack, fd 0.
            let ready = unsafe { poll(&mut pfd, 1, 50) };
            if ready <= 0 || pfd.revents & 1 == 0 {
                return MenuKey::Escape;
            }
        }
        let mut rest = [0u8; 2];
        match std::io::stdin().lock().read(&mut rest) {
            Ok(n) if n > 0 => decode_key(&[0x1b, rest[0], *rest.get(1).unwrap_or(&0)]),
            _ => MenuKey::Escape,
        }
    }
    fn prompt(&mut self, question: &str) -> String {
        use std::io::BufRead;
        // suspendRawFor: line input needs canonical mode + echo.
        self.raw.suspend();
        self.write(question);
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        self.raw.resume();
        line.trim().to_string()
    }
}

fn decode_key(bytes: &[u8]) -> MenuKey {
    match bytes {
        [0x1b, b'[', b'A', ..] | [0x1b, b'O', b'A', ..] => MenuKey::Up,
        [0x1b, b'[', b'B', ..] | [0x1b, b'O', b'B', ..] => MenuKey::Down,
        [0x1b, ..] => MenuKey::Escape,
        [b'\r', ..] | [b'\n', ..] => MenuKey::Enter,
        [0x03, ..] => MenuKey::CtrlC,
        [b'k', ..] => MenuKey::Up,
        [b'j', ..] => MenuKey::Down,
        [b, ..] => MenuKey::Char(*b as char),
        [] => MenuKey::Eof,
    }
}

/// Scripted IO for tests / non-TTY embedding.
pub struct ScriptedMenuIo {
    pub keys: std::collections::VecDeque<MenuKey>,
    pub output: String,
    pub tty: bool,
}

impl ScriptedMenuIo {
    pub fn new(keys: Vec<MenuKey>) -> Self {
        Self {
            keys: keys.into(),
            output: String::new(),
            tty: true,
        }
    }
    pub fn non_tty() -> Self {
        Self {
            keys: Default::default(),
            output: String::new(),
            tty: false,
        }
    }
}

impl MenuIo for ScriptedMenuIo {
    fn is_tty(&self) -> bool {
        self.tty
    }
    fn write(&mut self, text: &str) {
        self.output.push_str(text);
    }
    fn read_key(&mut self) -> MenuKey {
        self.keys.pop_front().unwrap_or(MenuKey::Eof)
    }
}

/// `selectMenu(title, items, ...)` (`utils/input.js:96-150`):
/// non-TTY resolves -1 immediately; arrows move (wrapping), Enter
/// selects, Escape/EOF resolves -1, Ctrl-C exits the process in the
/// oracle — here it also resolves -1 so embedders stay in control
/// (documented deviation; the binary entrypoint may exit on -1).
pub fn select_menu(
    io: &mut dyn MenuIo,
    title: &str,
    labels: &[String],
    default_index: usize,
    subtitle: &str,
    header: &str,
    breadcrumb: &[String],
) -> i64 {
    if !io.is_tty() || labels.is_empty() {
        return -1;
    }
    let mut selected = default_index.min(labels.len() - 1);
    loop {
        // renderMenu: clear, rule, title, subtitle, breadcrumb, header, items
        let width = 40usize;
        let mut out = String::from("\u{1b}[2J\u{1b}[H");
        out.push_str(&format!(
            "\n\u{1b}[38;2;217;119;87m{}\u{1b}[0m\n",
            "=".repeat(width)
        ));
        out.push_str(&format!(
            "  \u{1b}[1m\u{1b}[38;2;217;119;87m{title}\u{1b}[0m\n"
        ));
        if !subtitle.is_empty() {
            out.push_str(&format!("  \u{1b}[2m{subtitle}\u{1b}[0m\n"));
        }
        out.push_str(&format!(
            "\u{1b}[38;2;217;119;87m{}\u{1b}[0m\n",
            "=".repeat(width)
        ));
        if !breadcrumb.is_empty() {
            out.push_str(&format!("  \u{1b}[2m{}\u{1b}[0m\n", breadcrumb.join(" > ")));
        }
        out.push('\n');
        if !header.is_empty() {
            out.push_str(header);
            out.push_str("\n\n");
        }
        for (i, label) in labels.iter().enumerate() {
            if i == selected {
                out.push_str(&format!(" \u{1b}[7m\u{1b}[1m\u{2605} {label}\u{1b}[0m\n"));
            } else {
                out.push_str(&format!("  \u{2606} {label}\n"));
            }
        }
        io.write(&out);
        match io.read_key() {
            MenuKey::Up => {
                selected = (selected + labels.len() - 1) % labels.len();
            }
            MenuKey::Down => {
                selected = (selected + 1) % labels.len();
            }
            MenuKey::Enter => return selected as i64,
            MenuKey::Escape | MenuKey::CtrlC | MenuKey::Eof => return -1,
            MenuKey::Char(_) => {}
        }
    }
}

/// One `(label, action)` menu entry; the action returns continue?.
pub type MenuItem<'a> = (String, &'a mut dyn FnMut(&mut dyn MenuIo) -> bool);

/// `showMenuWithBack` (`utils/menuHelper.js`): back item at top;
/// loop until back/Escape or an action returns `false`.
/// `items` = (label, action) pairs; action returns continue?.
pub fn show_menu_with_back(
    io: &mut dyn MenuIo,
    title: &str,
    header: &str,
    breadcrumb: &[String],
    back_label: &str,
    items: &mut [MenuItem<'_>],
) {
    loop {
        let mut labels: Vec<String> = vec![back_label.to_string()];
        labels.extend(items.iter().map(|(l, _)| l.clone()));
        let selected = select_menu(io, title, &labels, 0, "", header, breadcrumb);
        if selected <= 0 {
            return;
        }
        let idx = (selected - 1) as usize;
        if idx >= items.len() {
            return;
        }
        if !items[idx].1(io) {
            return;
        }
    }
}

fn breadcrumb_or(b: Option<Vec<String>>, fallback: &[&str]) -> Vec<String> {
    b.unwrap_or_else(|| fallback.iter().map(|s| s.to_string()).collect())
}

/// `showApiKeysMenu(port, breadcrumb)` (`menus/apiKeys.js:205`).
pub fn show_api_keys_menu_with_io(
    io: &mut dyn MenuIo,
    port: f64,
    breadcrumb: Option<Vec<String>>,
) -> Result<Value, String> {
    let mut api = HttpMenuApi::new(default_port(port));
    show_api_keys_menu_with_api(io, &mut api, breadcrumb)
}
pub fn show_api_keys_menu(port: f64, breadcrumb: Option<Vec<String>>) -> Result<Value, String> {
    show_api_keys_menu_with_io(&mut StdMenuIo::new(), port, breadcrumb)
}

/// `showCliToolsMenu(port, breadcrumb)` (`menus/cliTools.js:684`).
pub fn show_cli_tools_menu_with_io(
    io: &mut dyn MenuIo,
    port: f64,
    breadcrumb: Option<Vec<String>>,
) -> Result<Value, String> {
    let mut api = HttpMenuApi::new(default_port(port));
    show_cli_tools_menu_with_api(io, &mut api, breadcrumb)
}
pub fn show_cli_tools_menu(port: f64, breadcrumb: Option<Vec<String>>) -> Result<Value, String> {
    show_cli_tools_menu_with_io(&mut StdMenuIo::new(), port, breadcrumb)
}

/// `showCombosMenu(breadcrumb)` (`menus/combos.js:124`).
pub fn show_combos_menu_with_io(
    io: &mut dyn MenuIo,
    breadcrumb: Option<Vec<String>>,
) -> Result<Value, String> {
    let mut api = HttpMenuApi::new(default_port(0.0));
    show_combos_menu_with_api(io, &mut api, breadcrumb)
}
pub fn show_combos_menu(breadcrumb: Option<Vec<String>>) -> Result<Value, String> {
    show_combos_menu_with_io(&mut StdMenuIo::new(), breadcrumb)
}

/// `showProvidersMenu(breadcrumb)` (`menus/providers.js:242`).
pub fn show_providers_menu_with_io(
    io: &mut dyn MenuIo,
    breadcrumb: Option<Vec<String>>,
) -> Result<Value, String> {
    let mut api = HttpMenuApi::new(default_port(0.0));
    show_providers_menu_with_api(io, &mut api, breadcrumb)
}
pub fn show_providers_menu(breadcrumb: Option<Vec<String>>) -> Result<Value, String> {
    show_providers_menu_with_io(&mut StdMenuIo::new(), breadcrumb)
}

/// `showSettingsMenu(breadcrumb)` (`menus/settings.js:23`).
pub fn show_settings_menu_with_io(
    io: &mut dyn MenuIo,
    breadcrumb: Option<Vec<String>>,
) -> Result<Value, String> {
    let mut api = HttpMenuApi::new(default_port(0.0));
    show_settings_menu_with_api(io, &mut api, breadcrumb)
}
pub fn show_settings_menu(breadcrumb: Option<Vec<String>>) -> Result<Value, String> {
    show_settings_menu_with_io(&mut StdMenuIo::new(), breadcrumb)
}

// ---------------------------------------------------------------------------
// Round 3: real submenu actions (oracle `menus/*.js`) over an
// injectable API seam. `HttpMenuApi` executes the request
// descriptors from `crate::api` against the local dashboard;
// tests drive a fake. Non-TTY still resolves -1 before any API
// call (oracle `selectMenu`).
// ---------------------------------------------------------------------------

/// API seam for menu actions: execute a `crate::api` descriptor,
/// return the shaped verdict `{success, data|error}`.
pub trait MenuApi {
    fn call(&mut self, spec: Value) -> Value;
}

pub struct HttpMenuApi {
    pub client: crate::api::HttpApiClient,
}

impl HttpMenuApi {
    pub fn new(port: u16) -> Self {
        Self {
            client: crate::api::HttpApiClient::new(port),
        }
    }
}

impl MenuApi for HttpMenuApi {
    fn call(&mut self, spec: Value) -> Value {
        self.client.execute(&spec)
    }
}

fn api_error_text(result: &Value) -> String {
    match result.get("error") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => "unknown error".to_string(),
    }
}

fn report(io: &mut dyn MenuIo, result: &Value, ok_message: &str) -> bool {
    if result.get("success") == Some(&Value::Bool(true)) {
        io.write(&format!("\n{ok_message}\n"));
    } else {
        io.write(&format!("\nError: {}\n", api_error_text(result)));
    }
    true
}

fn confirm(io: &mut dyn MenuIo, question: &str) -> bool {
    loop {
        let answer = io
            .prompt(&format!("{question} (y/n): "))
            .to_ascii_lowercase();
        match answer.as_str() {
            "y" | "yes" => return true,
            "n" | "no" | "" => return false,
            _ => io.write("Please answer 'y' or 'n'\n"),
        }
    }
}

fn pause(io: &mut dyn MenuIo) {
    let _ = io.prompt("Press Enter to continue...");
}

/// Copy to the system clipboard when a tool exists (oracle
/// clipboardy); otherwise print the value with a precise note.
fn copy_to_clipboard(io: &mut dyn MenuIo, text: &str) -> bool {
    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else if cfg!(windows) {
        &[("clip", &[])]
    } else {
        &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    };
    for (bin, args) in candidates {
        let spawned = std::process::Command::new(bin)
            .args(*args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Ok(mut child) = spawned {
            use std::io::Write;
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().map(|s| s.success()).unwrap_or(false) {
                io.write("\nCopied to clipboard.\n");
                return true;
            }
        }
    }
    io.write(&format!(
        "\nNo clipboard tool found; copy manually:\n{text}\n"
    ));
    false
}

type MenuAction<'a> = Box<dyn FnMut(&mut dyn MenuIo) -> bool + 'a>;

fn run_menu(
    io: &mut dyn MenuIo,
    title: &str,
    breadcrumb: &[String],
    mut actions: Vec<(String, MenuAction<'_>)>,
) -> Result<Value, String> {
    if !io.is_tty() {
        return Ok(json!(-1));
    }
    let mut items: Vec<MenuItem<'_>> = actions
        .iter_mut()
        .map(|(label, f)| {
            (
                label.clone(),
                f.as_mut() as &mut dyn FnMut(&mut dyn MenuIo) -> bool,
            )
        })
        .collect();
    show_menu_with_back(io, title, "", breadcrumb, "\u{2190} Back", &mut items);
    Ok(json!(-1))
}

fn default_port(port: f64) -> u16 {
    if port > 0.0 {
        port as u16
    } else {
        std::env::var("PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(20128)
    }
}

/// API Keys menu with actions (oracle `menus/apiKeys.js`): list,
/// create, view full, copy, delete.
pub fn show_api_keys_menu_with_api(
    io: &mut dyn MenuIo,
    api: &mut dyn MenuApi,
    breadcrumb: Option<Vec<String>>,
) -> Result<Value, String> {
    if !io.is_tty() {
        return Ok(json!(-1));
    }
    let bc = breadcrumb_or(breadcrumb, &["OpenProxy", "API Keys"]);
    // Shared mutable API handle for the action closures.
    let api = std::rc::Rc::new(std::cell::RefCell::new(api));
    let fetch_keys = {
        let api = api.clone();
        move || -> Vec<Value> {
            let result = api.borrow_mut().call(crate::api::get_api_keys());
            result
                .pointer("/data/keys")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        }
    };
    let keys = fetch_keys();
    let mut actions: Vec<(String, MenuAction<'_>)> = Vec::new();
    {
        let api = api.clone();
        actions.push((
            "Create New API Key".into(),
            Box::new(move |io: &mut dyn MenuIo| {
                let name = io.prompt("Enter key name: ");
                if name.is_empty() {
                    io.write("\nName is required.\n");
                    return true;
                }
                let result = api
                    .borrow_mut()
                    .call(crate::api::create_api_key(json!(name)));
                if result.get("success") == Some(&Value::Bool(true)) {
                    let key = result
                        .pointer("/data/key")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    io.write(&format!(
                        "\nAPI Key created successfully!\nIMPORTANT: Save this key now.\nKey: {key}\n"
                    ));
                    if confirm(io, "Copy key to clipboard?") {
                        copy_to_clipboard(io, key);
                    }
                } else {
                    io.write(&format!("\nError: {}\n", api_error_text(&result)));
                }
                pause(io);
                true
            }),
        ));
    }
    for key in &keys {
        let name = key
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("(unnamed)")
            .to_string();
        let key_clone = key.clone();
        let api2 = api.clone();
        actions.push((
            format!("Key: {name}"),
            Box::new(move |io: &mut dyn MenuIo| {
                let full = key_clone
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let id = key_clone.get("id").cloned().unwrap_or(Value::Null);
                let labels = vec![
                    "View Full Key".to_string(),
                    "Copy Key to Clipboard".to_string(),
                    "Delete Key".to_string(),
                ];
                let selected = select_menu(io, "API Key Actions", &labels, 0, "", "", &[]);
                match selected {
                    0 => {
                        io.write(&format!(
                            "\nName: {name}\nKey: {full}\nID: {}\n",
                            id.as_str().unwrap_or("")
                        ));
                        pause(io);
                    }
                    1 => {
                        copy_to_clipboard(io, &full);
                        pause(io);
                    }
                    2 if confirm(io, &format!("Delete key \"{name}\"?")) => {
                        let result = api2.borrow_mut().call(crate::api::delete_api_key(&id));
                        report(io, &result, "API key deleted.");
                        pause(io);
                        return false; // list is stale; back out
                    }
                    _ => {}
                }
                true
            }),
        ));
    }
    run_menu(io, "\u{1f511} API Keys Management", &bc, actions)
}

/// Combos menu with actions (oracle `menus/combos.js`): create,
/// edit models, delete.
pub fn show_combos_menu_with_api(
    io: &mut dyn MenuIo,
    api: &mut dyn MenuApi,
    breadcrumb: Option<Vec<String>>,
) -> Result<Value, String> {
    if !io.is_tty() {
        return Ok(json!(-1));
    }
    let bc = breadcrumb_or(breadcrumb, &["OpenProxy", "Combos"]);
    let api = std::rc::Rc::new(std::cell::RefCell::new(api));
    let combos = {
        let result = api.borrow_mut().call(crate::api::get_combos());
        result
            .pointer("/data/combos")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut actions: Vec<(String, MenuAction<'_>)> = Vec::new();
    {
        let api = api.clone();
        actions.push((
            "Create New Combo".into(),
            Box::new(move |io: &mut dyn MenuIo| {
                let name = io.prompt("Enter combo name: ");
                if name.is_empty() {
                    io.write("\nName is required.\n");
                    return true;
                }
                let models_raw = io.prompt("Models (comma-separated): ");
                let models: Vec<Value> = models_raw
                    .split(',')
                    .map(|m| m.trim())
                    .filter(|m| !m.is_empty())
                    .map(|m| json!(m))
                    .collect();
                if models.is_empty() {
                    io.write("\nAt least one model is required.\n");
                    return true;
                }
                let result = api.borrow_mut().call(crate::api::create_combo(
                    json!({"name": name, "models": models}),
                ));
                report(io, &result, "Combo created.");
                pause(io);
                true
            }),
        ));
    }
    for combo in &combos {
        let name = combo
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("(unnamed)")
            .to_string();
        let combo_clone = combo.clone();
        let api2 = api.clone();
        actions.push((
            format!("Combo: {}", format_combo_label(combo)),
            Box::new(move |io: &mut dyn MenuIo| {
                let id = combo_clone.get("id").cloned().unwrap_or(Value::Null);
                let labels = vec!["Edit Models".to_string(), "Delete Combo".to_string()];
                let selected = select_menu(io, "Combo Actions", &labels, 0, "", "", &[]);
                match selected {
                    0 => {
                        let current = combo_clone
                            .get("models")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .unwrap_or_default();
                        io.write(&format!("\nCurrent models: {current}\n"));
                        let models_raw = io.prompt("New models (comma-separated): ");
                        let models: Vec<Value> = models_raw
                            .split(',')
                            .map(|m| m.trim())
                            .filter(|m| !m.is_empty())
                            .map(|m| json!(m))
                            .collect();
                        if !models.is_empty() {
                            let result = api2.borrow_mut().call(crate::api::update_combo(
                                &id,
                                json!({"name": name, "models": models}),
                            ));
                            report(io, &result, "Combo updated.");
                        }
                        pause(io);
                    }
                    1 if confirm(io, &format!("Delete combo \"{name}\"?")) => {
                        let result = api2.borrow_mut().call(crate::api::delete_combo(&id));
                        report(io, &result, "Combo deleted.");
                        pause(io);
                        return false;
                    }
                    _ => {}
                }
                true
            }),
        ));
    }
    run_menu(io, "\u{1f500} Combos Management", &bc, actions)
}

/// Settings menu with actions (oracle `menus/settings.js`): tunnel
/// on/off, RTK/headroom toggles, reset auth mode, reset password.
pub fn show_settings_menu_with_api(
    io: &mut dyn MenuIo,
    api: &mut dyn MenuApi,
    breadcrumb: Option<Vec<String>>,
) -> Result<Value, String> {
    if !io.is_tty() {
        return Ok(json!(-1));
    }
    let bc = breadcrumb_or(breadcrumb, &["OpenProxy", "Settings"]);
    let api = std::rc::Rc::new(std::cell::RefCell::new(api));
    let settings = {
        let result = api.borrow_mut().call(crate::api::get_settings());
        result.get("data").cloned().unwrap_or_else(|| json!({}))
    };
    let flag = |k: &str| settings.get(k) == Some(&Value::Bool(true));
    let mut actions: Vec<(String, MenuAction<'_>)> = Vec::new();
    {
        let api = api.clone();
        actions.push((
            "Tunnel ON".into(),
            Box::new(move |io: &mut dyn MenuIo| {
                let result = api.borrow_mut().call(crate::api::enable_tunnel());
                report(io, &result, "Tunnel enabled.");
                pause(io);
                true
            }),
        ));
    }
    {
        let api = api.clone();
        actions.push((
            "Tunnel OFF".into(),
            Box::new(move |io: &mut dyn MenuIo| {
                let result = api.borrow_mut().call(crate::api::disable_tunnel());
                report(io, &result, "Tunnel disabled.");
                pause(io);
                true
            }),
        ));
    }
    for (label, key, current) in [
        ("Toggle RTK", "rtkEnabled", flag("rtkEnabled")),
        (
            "Toggle Headroom",
            "headroomEnabled",
            flag("headroomEnabled"),
        ),
    ] {
        let api = api.clone();
        actions.push((
            format!("{label} (currently {})", if current { "ON" } else { "OFF" }),
            Box::new(move |io: &mut dyn MenuIo| {
                let next = !current;
                let result = api
                    .borrow_mut()
                    .call(crate::api::update_settings(json!({key: next})));
                report(
                    io,
                    &result,
                    &format!("{key} set to {}.", if next { "ON" } else { "OFF" }),
                );
                pause(io);
                true
            }),
        ));
    }
    {
        let api = api.clone();
        actions.push((
            "Reset Auth Mode to Password".into(),
            Box::new(move |io: &mut dyn MenuIo| {
                if confirm(io, "Reset auth mode to PASSWORD (disable OIDC)?") {
                    let result = api
                        .borrow_mut()
                        .call(crate::api::update_settings(json!({"authMode": "password"})));
                    report(io, &result, "Auth mode reset to password.");
                    pause(io);
                }
                true
            }),
        ));
    }
    {
        let api = api.clone();
        actions.push((
            "\u{1f511} Reset Password to Default".into(),
            Box::new(move |io: &mut dyn MenuIo| {
                if confirm(io, "Reset dashboard password to default?") {
                    let result = api.borrow_mut().call(crate::api::reset_password());
                    report(io, &result, "Password reset to default.");
                    pause(io);
                }
                true
            }),
        ));
    }
    run_menu(io, "\u{2699}\u{fe0f}  Settings", &bc, actions)
}

/// Providers menu with actions (oracle `menus/providers.js` subset):
/// per-provider model list + connection test/delete. OAuth login
/// flows and API-key creation prompts remain dashboard flows
/// (documented gap; the menu reports that precisely).
pub fn show_providers_menu_with_api(
    io: &mut dyn MenuIo,
    api: &mut dyn MenuApi,
    breadcrumb: Option<Vec<String>>,
) -> Result<Value, String> {
    if !io.is_tty() {
        return Ok(json!(-1));
    }
    let bc = breadcrumb_or(breadcrumb, &["OpenProxy", "Providers"]);
    let api = std::rc::Rc::new(std::cell::RefCell::new(api));
    let connections = {
        let result = api.borrow_mut().call(crate::api::get_providers());
        result
            .pointer("/data/connections")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let counts = count_connections_by_provider(&connections);
    let mut ids: Vec<String> = OAUTH_PROVIDERS
        .iter()
        .map(|(id, _)| id.to_string())
        .collect();
    ids.extend(APIKEY_PROVIDERS.iter().map(|s| s.to_string()));
    let mut actions: Vec<(String, MenuAction<'_>)> = Vec::new();
    for id in ids {
        let count = counts.get(&id).and_then(Value::as_u64).unwrap_or(0);
        let api2 = api.clone();
        let conns: Vec<Value> = connections
            .iter()
            .filter(|c| c.get("provider").and_then(Value::as_str) == Some(id.as_str()))
            .cloned()
            .collect();
        actions.push((
            format!("{id} ({count} connection{})", if count == 1 { "" } else { "s" }),
            Box::new(move |io: &mut dyn MenuIo| {
                io.write(&format!("\n{}", build_provider_header(&id)));
                let alias = provider_alias(&id);
                if let Some((_, models)) = PROVIDER_MODELS.iter().find(|(a, _)| *a == alias) {
                    io.write(&format!("Models: {}\n", models.join(", ")));
                }
                if conns.is_empty() {
                    io.write(
                        "No connections. Add one from the dashboard (OAuth/API-key flows are not in the CLI menu).\n",
                    );
                    pause(io);
                    return true;
                }
                let labels: Vec<String> = conns
                    .iter()
                    .map(|c| {
                        format!(
                            "Test {}",
                            c.get("name").and_then(Value::as_str).unwrap_or(&id)
                        )
                    })
                    .collect();
                let selected = select_menu(io, "Provider Actions", &labels, 0, "", "", &[]);
                if selected >= 0 {
                    let conn = &conns[selected as usize];
                    let conn_id = conn.get("id").cloned().unwrap_or(Value::Null);
                    let result = api2
                        .borrow_mut()
                        .call(crate::api::test_provider(&conn_id));
                    report(io, &result, "Connection test finished.");
                    pause(io);
                }
                true
            }),
        ));
    }
    run_menu(io, "\u{1f50c} Providers Management", &bc, actions)
}

/// CLI Tools menu with actions (oracle `menus/cliTools.js` subset):
/// view/reset per-tool settings via API. Writing tool config files
/// (apply flows) stays in `connect`/`show` commands — documented.
pub fn show_cli_tools_menu_with_api(
    io: &mut dyn MenuIo,
    api: &mut dyn MenuApi,
    breadcrumb: Option<Vec<String>>,
) -> Result<Value, String> {
    if !io.is_tty() {
        return Ok(json!(-1));
    }
    let bc = breadcrumb_or(breadcrumb, &["OpenProxy", "CLI Tools"]);
    let api = std::rc::Rc::new(std::cell::RefCell::new(api));
    const TOOLS: &[(&str, &str)] = &[
        ("claude", "Claude Code"),
        ("codex", "Codex CLI"),
        ("droid", "Factory Droid"),
        ("openclaw", "Open Claw"),
        ("opencode", "OpenCode"),
        ("hermes", "Hermes"),
    ];
    let mut actions: Vec<(String, MenuAction<'_>)> = Vec::new();
    for (tool, label) in TOOLS {
        let api2 = api.clone();
        actions.push((
            label.to_string(),
            Box::new(move |io: &mut dyn MenuIo| {
                let labels = vec!["View Settings".to_string(), "Reset Settings".to_string()];
                let selected = select_menu(io, label, &labels, 0, "", "", &[]);
                match selected {
                    0 => {
                        let result = api2
                            .borrow_mut()
                            .call(crate::api::get_cli_tool_settings(&json!(tool), None));
                        if result.get("success") == Some(&Value::Bool(true)) {
                            io.write(&format!(
                                "\n{}\n",
                                serde_json::to_string_pretty(
                                    result.get("data").unwrap_or(&Value::Null)
                                )
                                .unwrap_or_default()
                            ));
                        } else {
                            io.write(&format!("\nError: {}\n", api_error_text(&result)));
                        }
                        pause(io);
                    }
                    1 if confirm(io, &format!("Reset {label} settings?")) => {
                        let result = api2
                            .borrow_mut()
                            .call(crate::api::reset_cli_tool_settings(&json!(tool), None));
                        report(io, &result, "Settings reset.");
                        pause(io);
                    }
                    _ => {}
                }
                true
            }),
        ));
    }
    run_menu(io, "\u{1f527} CLI Tools", &bc, actions)
}

#[cfg(test)]
mod menu_action_tests {
    use super::*;

    struct FakeApi {
        calls: Vec<Value>,
        responses: std::collections::VecDeque<Value>,
    }

    impl MenuApi for FakeApi {
        fn call(&mut self, spec: Value) -> Value {
            self.calls.push(spec);
            self.responses
                .pop_front()
                .unwrap_or_else(|| json!({"success": true, "data": {}}))
        }
    }

    #[test]
    fn non_tty_menus_return_minus_one_without_api_calls() {
        let mut io = ScriptedMenuIo::non_tty();
        let mut api = FakeApi {
            calls: vec![],
            responses: Default::default(),
        };
        assert_eq!(
            show_api_keys_menu_with_api(&mut io, &mut api, None).unwrap(),
            json!(-1)
        );
        assert_eq!(
            show_settings_menu_with_api(&mut io, &mut api, None).unwrap(),
            json!(-1)
        );
        assert!(api.calls.is_empty(), "non-TTY must not call the API");
    }

    #[test]
    fn api_keys_create_action_calls_api() {
        // Keys: Down (past Back) -> Enter on "Create New API Key",
        // prompt answers via scripted chars + Enter, confirm copy? n,
        // pause Enter, then Escape to leave menu.
        let mut keys = vec![MenuKey::Down, MenuKey::Enter];
        for c in "mykey".chars() {
            keys.push(MenuKey::Char(c));
        }
        keys.push(MenuKey::Enter); // name prompt
        keys.push(MenuKey::Char('n'));
        keys.push(MenuKey::Enter); // confirm prompt
        keys.push(MenuKey::Enter); // pause
        keys.push(MenuKey::Escape);
        let mut io = ScriptedMenuIo::new(keys);
        let mut api = FakeApi {
            calls: vec![],
            responses: [
                json!({"success": true, "data": {"keys": []}}),
                json!({"success": true, "data": {"id": "k1", "key": "sk-test", "name": "mykey"}}),
            ]
            .into(),
        };
        show_api_keys_menu_with_api(&mut io, &mut api, None).unwrap();
        assert_eq!(api.calls.len(), 2);
        assert_eq!(api.calls[1]["method"], "POST");
        assert_eq!(api.calls[1]["path"], "/api/keys");
        assert_eq!(api.calls[1]["body"]["name"], "mykey");
        assert!(io.output.contains("sk-test"), "{}", io.output);
    }

    #[test]
    fn settings_tunnel_on_action_calls_api() {
        let keys = vec![
            MenuKey::Down,
            MenuKey::Enter, // Tunnel ON
            MenuKey::Enter, // pause
            MenuKey::Escape,
        ];
        let mut io = ScriptedMenuIo::new(keys);
        let mut api = FakeApi {
            calls: vec![],
            responses: [
                json!({"success": true, "data": {"rtkEnabled": true}}),
                json!({"success": true, "data": {"enabled": true}}),
            ]
            .into(),
        };
        show_settings_menu_with_api(&mut io, &mut api, None).unwrap();
        assert_eq!(api.calls[1]["path"], "/api/tunnel/enable");
        assert!(io.output.contains("Tunnel enabled"));
    }

    #[test]
    fn raw_mode_non_tty_fallback() {
        // Test stdin is not a TTY: prime must fail soft, not hang.
        let mut raw = RawMode::new();
        if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            assert!(!raw.prime());
            assert!(!raw.active());
        }
        raw.suspend(); // no-op, must not panic
    }

    #[test]
    fn decode_key_arrows_and_ctrl_c() {
        assert_eq!(decode_key(&[0x1b, b'[', b'A']), MenuKey::Up);
        assert_eq!(decode_key(&[0x1b, b'[', b'B']), MenuKey::Down);
        assert_eq!(decode_key(&[0x1b]), MenuKey::Escape);
        assert_eq!(decode_key(&[0x03]), MenuKey::CtrlC);
        assert_eq!(decode_key(b"\r"), MenuKey::Enter);
    }
}
