//! Test-only fake-binary fixtures, cross-platform.
//!
//! The fixtures these replace were `#!/bin/sh` scripts: spawnable on
//! unix, but on Windows `CreateProcess` rejects them with os error
//! 193 ("%1 is not a valid Win32 application") — the CI windows
//! failure in `precise_ide::tests::devin_acp_fake_binary`. A `.bat`
//! fixture would spawn (std routes batch files through `cmd.exe`),
//! but batch stdin/echo handling mangles JSON-RPC lines (quotes,
//! `&`, `|`, `%` expansion), so instead each fixture is a tiny Rust
//! program compiled with `rustc` at test time. That is the most
//! faithful fake: a real native executable (`devin.exe` on Windows)
//! speaking the same stdio protocol as the real CLI. `rustc` is
//! guaranteed present wherever `cargo test` runs.

use std::path::{Path, PathBuf};

/// Locate `rustc`: `$RUSTC`, then `PATH`, then `~/.cargo/bin`
/// (`%USERPROFILE%\.cargo\bin` on Windows — `HOME` is usually unset
/// there). Falls back to the bare name so the spawn error names it.
fn rustc_path() -> PathBuf {
    if let Ok(rustc) = std::env::var("RUSTC")
        && !rustc.trim().is_empty()
    {
        return PathBuf::from(rustc.trim());
    }
    let exe = format!("rustc{}", std::env::consts::EXE_SUFFIX);
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(&exe);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(home) = std::env::var(var)
            && !home.is_empty()
        {
            let candidate = PathBuf::from(home).join(".cargo").join("bin").join(&exe);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(exe)
}

/// Compile `source` (a complete std-only Rust program) into
/// `dir/{name}{EXE_SUFFIX}` and return the executable path.
pub(crate) fn compile_fake_bin(dir: &Path, name: &str, source: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let src = dir.join(format!("{name}-fake.rs"));
    std::fs::write(&src, source).unwrap();
    let exe = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let out = std::process::Command::new(rustc_path())
        .args(["--edition=2021", "-C", "opt-level=0", "-C", "debuginfo=0"])
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap_or_else(|e| panic!("spawn rustc to build fake {name}: {e}"));
    assert!(
        out.status.success(),
        "rustc failed building fake {name}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    exe
}

/// Fake `devin acp`: ACP JSON-RPC over stdio. `initialize` → id 1,
/// `session/new` → session `s1`, `session/prompt` → one
/// `agent_message_chunk` update per entry in `chunks`, then the
/// id-3 `end_turn` result. Mirrors the old shell fixture exactly.
pub(crate) fn fake_devin_acp(dir: &Path, chunks: &[&str]) -> PathBuf {
    let chunks_literal = chunks
        .iter()
        .map(|c| format!("{c:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let source = FAKE_DEVIN_ACP_SOURCE.replace("__CHUNKS__", &chunks_literal);
    compile_fake_bin(dir, "devin", &source)
}

const FAKE_DEVIN_ACP_SOURCE: &str = r##"
use std::io::{BufRead, Write};
fn main() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.contains(r#""method":"initialize""#) {
            writeln!(stdout, "{}", r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"0.3"}}"#).unwrap();
        } else if line.contains(r#""method":"session/new""#) {
            writeln!(stdout, "{}", r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}"#).unwrap();
        } else if line.contains(r#""method":"session/prompt""#) {
            for chunk in [__CHUNKS__] {
                let msg = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"__CHUNK__"}}}}"#.replace("__CHUNK__", chunk);
                writeln!(stdout, "{msg}").unwrap();
            }
            writeln!(stdout, "{}", r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}"#).unwrap();
        }
        stdout.flush().unwrap();
    }
}
"##;
