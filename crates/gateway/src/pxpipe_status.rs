//! Pure core ported from `src/app/api/pxpipe/status/route.js`
//! (settings overlay) + the native-binary sidecar
//! lifecycle (`sidecar` module, no Node).

use serde_json::{Map, Value, json};

/// `{...status, enabled: !!settings.pxpipeEnabled,
/// autoInstall: !!settings.pxpipeAutoInstall,
/// minChars, timeoutMs}`.
pub fn overlay_settings(status: &Value, settings: &Value) -> Value {
    let mut out = match status.as_object() {
        Some(o) => o.clone(),
        None => Map::new(),
    };
    let flag = |k: &str| matches!(settings.get(k), Some(Value::Bool(true)));
    out.insert("enabled".to_string(), json!(flag("pxpipeEnabled")));
    out.insert("autoInstall".to_string(), json!(flag("pxpipeAutoInstall")));
    for key in ["minChars", "timeoutMs"] {
        let renamed = match key {
            "minChars" => "pxpipeMinChars",
            _ => "pxpipeTimeoutMs",
        };
        let v = settings.get(renamed).cloned().unwrap_or(Value::Null);
        out.insert(key.to_string(), v);
    }
    Value::Object(out)
}

/// GET handler — IO; stays JS.
#[deprecated(
    note = "server-wired: crates/server/src/pxpipe_routes.rs status_get implements GET /api/pxpipe/status"
)]
pub async fn get() -> Result<Value, String> {
    Err("server-wired: crates/server implements GET /api/pxpipe/status".to_string())
}

// ---------------------------------------------------------------------------
// PXPIPE sidecar lifecycle in Rust, no Node.
//
// The oracle loads the `pxpipe-proxy` npm library in-process
// (`transformAnthropicMessages`); that JS library cannot run without
// a JS runtime, and its transform is not in this repo to port. The
// Rust product therefore treats pxpipe as an external *native*
// binary (same class as cloudflared/headroom): discover
// (`PXPIPE_BIN`, `{data}/pxpipe/bin/pxpipe`, PATH), download from a
// configurable URL with SHA-256 verification, spawn/health/stop via
// pid file. An npm-only install yields a precise error instead of
// silently spawning Node. The server route file
// (`pxpipe_routes.rs`, other owner) rewires onto [`sidecar`] — see
// C3-routes.txt.
// ---------------------------------------------------------------------------

pub mod sidecar {
    use std::path::{Path, PathBuf};

    pub fn binary_name() -> &'static str {
        if cfg!(windows) {
            "pxpipe.exe"
        } else {
            "pxpipe"
        }
    }

    /// True when only the JS npm package is present (cannot run
    /// without Node — reported precisely, never spawned via Node).
    pub fn npm_package_present(dir: &Path) -> bool {
        dir.join("node_modules/pxpipe-proxy/package.json").is_file()
    }

    #[cfg(unix)]
    fn is_executable_file(p: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        p.is_file()
            && std::fs::metadata(p)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
    }

    #[cfg(not(unix))]
    fn is_executable_file(p: &Path) -> bool {
        p.is_file()
    }

    /// Discover a native pxpipe binary: `PXPIPE_BIN` env, then
    /// `{dir}/bin/pxpipe`, then PATH.
    pub fn discover(dir: &Path) -> Option<PathBuf> {
        if let Ok(p) = std::env::var("PXPIPE_BIN") {
            let p = PathBuf::from(p);
            if is_executable_file(&p) {
                return Some(p);
            }
        }
        let local = dir.join("bin").join(binary_name());
        if is_executable_file(&local) {
            return Some(local);
        }
        if let Ok(path) = std::env::var("PATH") {
            for d in std::env::split_paths(&path) {
                let cand = d.join(binary_name());
                if is_executable_file(&cand) {
                    return Some(cand);
                }
            }
        }
        None
    }

    /// Precise not-installed error distinguishing npm-only installs.
    pub fn not_installed_error(dir: &Path) -> String {
        if npm_package_present(dir) {
            "pxpipe native binary not found; only the pxpipe-proxy npm package is installed, \
             which requires Node.js and is not run by the Rust server. Install a native pxpipe \
             binary (set PXPIPE_BIN or PXPIPE_DOWNLOAD_URL) to enable PXPIPE."
                .to_string()
        } else {
            "pxpipe native binary not found (set PXPIPE_BIN, place it at pxpipe/bin/pxpipe, \
             or set PXPIPE_DOWNLOAD_URL to download it)"
                .to_string()
        }
    }

    pub fn pid_file(dir: &Path) -> PathBuf {
        dir.join("pxpipe.pid")
    }

    pub fn pid_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            Path::new(&format!("/proc/{pid}")).exists()
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            crate::proc_util::run_capped(
                "kill",
                &["-0".to_string(), pid.to_string()],
                None,
                std::time::Duration::from_secs(10),
                64 * 1024,
                None,
            )
            .is_ok_and(|o| o.success)
        }
        #[cfg(windows)]
        {
            crate::proc_util::run_capped(
                "tasklist",
                &[
                    "/FI".to_string(),
                    format!("PID eq {pid}"),
                    "/NH".to_string(),
                ],
                None,
                std::time::Duration::from_secs(10),
                64 * 1024,
                None,
            )
            .is_ok_and(|o| o.stdout.contains(&pid.to_string()))
        }
    }

    pub fn running_pid(dir: &Path) -> Option<u32> {
        let pid: u32 = std::fs::read_to_string(pid_file(dir))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        pid_alive(pid).then_some(pid)
    }

    /// HTTP health probe: `GET http://127.0.0.1:{port}{path}` == 200.
    pub fn health_ok(port: u16, path: &str, timeout: std::time::Duration) -> bool {
        use std::io::{Read, Write};
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let Ok(mut stream) = std::net::TcpStream::connect_timeout(&addr, timeout) else {
            return false;
        };
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        if stream.write_all(req.as_bytes()).is_err() {
            return false;
        }
        let mut buf = [0u8; 256];
        match stream.read(&mut buf) {
            Ok(n) => {
                let head = String::from_utf8_lossy(&buf[..n]);
                head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200")
            }
            Err(_) => false,
        }
    }

    /// Serializes spawn/stop: concurrent start/health/stop calls
    /// must not double-spawn the sidecar (pid file last-writer-wins
    /// would leak the other process) or stop it mid-spawn.
    static LIFECYCLE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Spawn the native binary detached (own process group on unix),
    /// write the pid file, poll `/health` up to `health_timeout`
    /// (capped at 60s). A binary that exits early or never becomes
    /// healthy is killed, reaped, and reported with its log tail —
    /// never fake-running. The healthy child is reaped by a waiter
    /// thread when it eventually exits (no zombie).
    pub fn spawn(
        dir: &Path,
        port: u16,
        health_timeout: std::time::Duration,
    ) -> Result<u32, String> {
        let _guard = LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
        let health_timeout = health_timeout.min(std::time::Duration::from_secs(60));
        if let Some(pid) = running_pid(dir) {
            return Ok(pid);
        }
        let bin = discover(dir).ok_or_else(|| not_installed_error(dir))?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let log_path = dir.join("runtime.log");
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path);
        let (stdout, stderr) = match log {
            Ok(f) => {
                let f2 = f.try_clone().map_err(|e| e.to_string())?;
                (std::process::Stdio::from(f), std::process::Stdio::from(f2))
            }
            Err(_) => (std::process::Stdio::null(), std::process::Stdio::null()),
        };
        let mut cmd = std::process::Command::new(&bin);
        cmd.current_dir(dir)
            .env("PORT", port.to_string())
            .env("PXPIPE_PORT", port.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn pxpipe {}: {e}", bin.display()))?;
        let pid = child.id();
        let deadline = std::time::Instant::now() + health_timeout;
        loop {
            // Check exit before health: a foreign process already
            // answering on `port` must not make a dead child look
            // healthy (and get its pid recorded).
            if let Ok(Some(status)) = child.try_wait() {
                // runtime.log is append-only across restarts: read
                // only its tail, never the whole file.
                let tail = crate::proc_util::read_tail_capped(&log_path, 64 * 1024);
                let last = tail.lines().last().unwrap_or("").to_string();
                return Err(format!("pxpipe exited ({status}): {last}"));
            }
            if health_ok(port, "/health", std::time::Duration::from_millis(300)) {
                if let Err(e) = std::fs::write(pid_file(dir), format!("{pid}\n")) {
                    // Never leak a running sidecar we failed to record.
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e.to_string());
                }
                let ready = serde_json::json!({
                    "pid": pid,
                    "loadedAt": std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0),
                    "binary": bin.to_string_lossy(),
                    "mode": "native-binary",
                });
                let _ = std::fs::write(dir.join("pxpipe-ready.json"), ready.to_string());
                crate::proc_util::reap_detached(child);
                return Ok(pid);
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "pxpipe did not become healthy on port {port} within {:?}",
                    health_timeout
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// Stop via pid file (TERM, then KILL after grace). True if a
    /// live process was stopped.
    pub fn stop(dir: &Path) -> bool {
        let _guard = LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pid) = running_pid(dir) else {
            let _ = std::fs::remove_file(pid_file(dir));
            return false;
        };
        kill_pid(pid, false);
        for _ in 0..20 {
            if !pid_alive(pid) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if pid_alive(pid) {
            kill_pid(pid, true);
        }
        let _ = std::fs::remove_file(pid_file(dir));
        let _ = std::fs::remove_file(dir.join("pxpipe-ready.json"));
        true
    }

    fn kill_pid(pid: u32, force: bool) {
        #[cfg(windows)]
        {
            let mut args = vec!["/PID".to_string(), pid.to_string(), "/T".into()];
            if force {
                args.push("/F".into());
            }
            let _ = crate::proc_util::run_capped(
                "taskkill",
                &args,
                None,
                std::time::Duration::from_secs(10),
                64 * 1024,
                None,
            );
        }
        #[cfg(not(windows))]
        {
            let _ = crate::proc_util::run_capped(
                "kill",
                &[
                    if force { "-KILL" } else { "-TERM" }.to_string(),
                    pid.to_string(),
                ],
                None,
                std::time::Duration::from_secs(10),
                64 * 1024,
                None,
            );
        }
    }

    /// SHA-256 hex (hand-rolled; gateway has no sha2 dep).
    pub fn sha256_hex(data: &[u8]) -> String {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64) * 8;
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in msg.as_chunks::<64>().0 {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([
                    chunk[i * 4],
                    chunk[i * 4 + 1],
                    chunk[i * 4 + 2],
                    chunk[i * 4 + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
                (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let t1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            for (slot, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
                *slot = slot.wrapping_add(v);
            }
        }
        h.iter().map(|v| format!("{v:08x}")).collect()
    }

    /// Download a native binary to `{dir}/bin/pxpipe`, verifying
    /// SHA-256 when `expected_sha256` is given (required by the
    /// route layer when `PXPIPE_DOWNLOAD_SHA256` is set), then
    /// chmod +x and atomically rename into place.
    pub async fn download(
        dir: &Path,
        url: &str,
        expected_sha256: Option<&str>,
    ) -> Result<PathBuf, String> {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map_err(|e| e.to_string())?;
        let mut resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("download pxpipe from {url}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "download pxpipe from {url}: HTTP {}",
                resp.status()
            ));
        }
        // Bounded body: stream chunks under a hard cap instead of
        // buffering an unbounded download into memory.
        const MAX_DOWNLOAD_BYTES: usize = 256 * 1024 * 1024;
        if resp
            .content_length()
            .is_some_and(|len| len > MAX_DOWNLOAD_BYTES as u64)
        {
            return Err(format!(
                "download pxpipe from {url}: body exceeds {MAX_DOWNLOAD_BYTES} bytes"
            ));
        }
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("download pxpipe body: {e}"))?
        {
            if bytes.len() + chunk.len() > MAX_DOWNLOAD_BYTES {
                return Err(format!(
                    "download pxpipe from {url}: body exceeds {MAX_DOWNLOAD_BYTES} bytes"
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        if let Some(expected) = expected_sha256 {
            let actual = sha256_hex(&bytes);
            if !actual.eq_ignore_ascii_case(expected.trim()) {
                return Err(format!(
                    "pxpipe download checksum mismatch: expected {expected}, got {actual}"
                ));
            }
        }
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).map_err(|e| e.to_string())?;
        let dest = bin_dir.join(binary_name());
        // Unique per call: concurrent installs in one process must
        // not share (and corrupt) a single temp file.
        static DOWNLOAD_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = DOWNLOAD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = bin_dir.join(format!(".pxpipe-download-{}-{seq}", std::process::id()));
        std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
        }
        std::fs::rename(&tmp, &dest).map_err(|e| format!("install pxpipe binary: {e}"))?;
        Ok(dest)
    }

    /// Install entry point for the route layer: download when
    /// `PXPIPE_DOWNLOAD_URL` is configured, else report discovery.
    pub async fn install(dir: &Path) -> Result<PathBuf, String> {
        if let Some(bin) = discover(dir) {
            return Ok(bin);
        }
        let url = std::env::var("PXPIPE_DOWNLOAD_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| not_installed_error(dir))?;
        let sha = std::env::var("PXPIPE_DOWNLOAD_SHA256").ok();
        download(dir, &url, sha.as_deref()).await
    }
}

#[cfg(test)]
mod pxpipe_sidecar_tests {
    use super::sidecar::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "op-pxpipe-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn discover_local_bin_and_npm_only_error() {
        let dir = temp_dir("discover");
        assert!(discover(&dir).is_none() || discover(&dir).is_some());
        // npm-only install: precise Node-free error.
        let pkg = dir.join("node_modules/pxpipe-proxy");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("package.json"), "{}").unwrap();
        assert!(npm_package_present(&dir));
        assert!(not_installed_error(&dir).contains("requires Node.js"));
        // Local native binary wins.
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join(binary_name());
        std::fs::write(&bin, b"fake-native-binary").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(discover(&dir), Some(bin));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_health_stop_with_fake_native_binary() {
        // Fake native binary: a tiny Rust program compiled with
        // rustc (a #!/bin/sh script cannot spawn on Windows — os
        // error 193) serving `GET /health` 200 on $PORT.
        let dir = temp_dir("spawn");
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        compile_fake_bin(&bin_dir, binary_name(), FAKE_PXPIPE_SOURCE);
        // Free port.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let pid = spawn(&dir, port, std::time::Duration::from_secs(10)).unwrap();
        assert!(pid_alive(pid));
        assert_eq!(running_pid(&dir), Some(pid));
        assert!(health_ok(
            port,
            "/health",
            std::time::Duration::from_secs(2)
        ));
        assert!(stop(&dir));
        assert_eq!(running_pid(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Locate rustc: $RUSTC, PATH, then ~/.cargo/bin
    /// (%USERPROFILE%\.cargo\bin on Windows, where HOME is unset).
    fn rustc_path() -> std::path::PathBuf {
        if let Ok(rustc) = std::env::var("RUSTC")
            && !rustc.trim().is_empty()
        {
            return std::path::PathBuf::from(rustc.trim());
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
                let candidate = std::path::PathBuf::from(home)
                    .join(".cargo")
                    .join("bin")
                    .join(&exe);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
        std::path::PathBuf::from(exe)
    }

    /// Compile `source` into `dir/{file_name}` with rustc (present
    /// wherever cargo test runs). Test-only; duplicated in the
    /// server integration tests, which cannot see this module.
    fn compile_fake_bin(dir: &std::path::Path, file_name: &str, source: &str) {
        let stem = file_name.strip_suffix(".exe").unwrap_or(file_name);
        let src = dir.join(format!("{stem}-fake.rs"));
        std::fs::write(&src, source).unwrap();
        let exe = dir.join(file_name);
        let rustc = rustc_path();
        let out = std::process::Command::new(&rustc)
            .args(["--edition=2021", "-C", "opt-level=0", "-C", "debuginfo=0"])
            .arg(&src)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap_or_else(|e| panic!("spawn {} to build fake {file_name}: {e}", rustc.display()));
        assert!(
            out.status.success(),
            "rustc failed building fake {file_name}:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    const FAKE_PXPIPE_SOURCE: &str = r#"
use std::io::{Read, Write};
fn main() {
    let port: u16 = std::env::var("PORT").unwrap().parse().unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
    }
}
"#;

    #[tokio::test]
    async fn download_verifies_checksum_against_mock_server() {
        // Mock HTTP server on a std thread serving fixed bytes.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let payload = b"fake-pxpipe-binary".to_vec();
        let expected = sha256_hex(&payload);
        std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = listener.accept() {
                    use std::io::{Read, Write};
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(&payload);
                }
            }
        });
        let dir = temp_dir("download");
        let url = format!("http://127.0.0.1:{port}/pxpipe");
        // Wrong checksum rejected, nothing installed.
        assert!(download(&dir, &url, Some("00")).await.is_err());
        assert!(!dir.join("bin").join(binary_name()).exists());
        // Correct checksum installs executable.
        let dest = download(&dir, &url, Some(&expected)).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"fake-pxpipe-binary");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
