//! Bounded child-process helpers shared by every subsystem that
//! spawns a process tree: sidecars/tunnels (tailscale, pxpipe,
//! headroom, cloudflared, MITM, via the
//! `openproxy_gateway::proc_util` re-export), pooled/capture
//! Chrome over CDP (`providers::browser_pool`,
//! `auth::browser_capture`, plus its private Xvfb), and the Devin
//! ACP subprocess whose MCP bridge/tools are grandchildren
//! (`providers::precise_ide`; the `mcp` crate itself spawns
//! nothing — browsermcp is in-process). Provides a command runner
//! with a hard timeout and capped output, process-group/tree kill
//! so grandchildren do not outlive a stopped process, a
//! detached-child reaper (no zombies), and disk-bounded sidecar
//! logs (writer-side truncation plus capped head/tail reads).
//! Lives in `core` because auth/providers/gateway/server all
//! depend on it; no crate needs a sideways dependency for this.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Default per-stream output cap for [`run_capped`].
pub const DEFAULT_OUTPUT_CAP: usize = 4 * 1024 * 1024;

/// Hard disk cap for one sidecar log file. A sidecar that spews
/// for weeks must not fill the disk: [`drain_to_bounded_log`]
/// truncates back to [`SIDECAR_LOG_KEEP_BYTES`] whenever the file
/// grows past this, so on-disk size stays within
/// `MAX + one write chunk`.
pub const MAX_SIDECAR_LOG_BYTES: u64 = 8 * 1024 * 1024;

/// Tail kept when a sidecar log is truncated at the cap. Recent
/// output is what the log-tail endpoints display/search.
pub const SIDECAR_LOG_KEEP_BYTES: u64 = 1024 * 1024;

/// Put `cmd`'s child in its own process group (unix `setpgid`
/// via `process_group(0)`, so pgid == child pid). Pair with
/// [`kill_process_tree`]/[`kill_child_tree`]/
/// [`terminate_child_tree`]: grandchildren that stay in the group
/// are signalled with the leader instead of being orphaned when
/// only the leader is killed. A grandchild that calls
/// `setpgid`/`setsid` itself still escapes — nothing short of
/// cgroups/job-objects prevents that.
///
/// This is deliberately `setpgid`, not a literal `setsid`: std
/// exposes the former safely, while `setsid` needs
/// `pre_exec` + libc, i.e. `unsafe`, which every crate here
/// forbids (and there is no libc/nix dependency). For tree kill
/// the two are equivalent — both make pgid == child pid, the
/// `killpg` target; `setsid` would additionally drop the
/// controlling terminal/session, which these spawns do not use
/// (stdin is null or a pipe, never a tty).
///
/// Windows has no process groups in this sense; tree kill there
/// is `taskkill /T`, which needs no spawn-time setup.
pub fn own_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Bound on waiting for one `kill`/`taskkill` helper process.
/// These normally return in milliseconds; a wedged helper must
/// not wedge a shutdown path with it.
const SIGNAL_HELPER_TIMEOUT: Duration = Duration::from_secs(3);

/// Bound on one `kill -0` group-existence probe (non-windows).
#[cfg(not(windows))]
const GROUP_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Default grace [`terminate_child_tree`] callers give a tree to
/// exit on `TERM` before escalating to `KILL`. Hot paths (the
/// per-turn Devin ACP subprocess) pass a shorter grace.
pub const DEFAULT_TERMINATE_GRACE: Duration = Duration::from_secs(2);

/// Bound on reaping the leader after the `KILL` escalation (and
/// again after the direct `child.kill()` last resort).
const KILL_REAP_TIMEOUT: Duration = Duration::from_secs(2);

/// Run a signal helper (`kill`/`taskkill`) to completion,
/// bounded by `timeout`: on expiry the helper itself is killed
/// and reaped off-thread, so the caller never blocks unboundedly
/// on it. Returns whether it exited successfully.
fn run_signal_helper(cmd: &mut Command, timeout: Duration) -> bool {
    let Ok(mut helper) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    loop {
        match helper.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = helper.kill();
                reap_detached(helper);
                return false;
            }
        }
    }
}

/// Signal a whole process tree rooted at `pid`: unix sends
/// `TERM` (or `KILL` when `force`) to the process group
/// `-pid` (`killpg` semantics via the `kill` binary — this
/// crate forbids `unsafe`, so no direct libc call), falling
/// back to the lone pid when no such group exists (process
/// spawned by an older build, or group already gone but leader
/// alive). Windows runs `taskkill /PID <pid> /T [/F]`. Either
/// helper is waited on for at most [`SIGNAL_HELPER_TIMEOUT`].
///
/// Precondition: `pid` was spawned with [`own_process_group`]
/// (or is a pid-file pid recorded from such a spawn), so
/// pgid == pid identifies *our* tree. Best-effort: an
/// already-dead tree is not an error. `pid <= 1` is refused so
/// a corrupt pid file can never signal init/our own group
/// (`kill -TERM -- -1` would broadcast).
pub fn kill_process_tree(pid: u32, force: bool) {
    if pid <= 1 {
        return;
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T"]);
        if force {
            cmd.arg("/F");
        }
        let _ = run_signal_helper(&mut cmd, SIGNAL_HELPER_TIMEOUT);
    }
    #[cfg(not(windows))]
    {
        let sig = if force { "-KILL" } else { "-TERM" };
        let group = format!("-{pid}");
        let signalled_group = run_signal_helper(
            Command::new("kill").args([sig, "--", &group]),
            SIGNAL_HELPER_TIMEOUT,
        );
        if !signalled_group {
            let _ = run_signal_helper(
                Command::new("kill").args([sig, "--", &pid.to_string()]),
                SIGNAL_HELPER_TIMEOUT,
            );
        }
    }
}

/// [`kill_process_tree`] for a child handle we still own.
/// Caller still reaps with `child.wait()` (or
/// [`reap_detached`]). Same spawn precondition as
/// [`kill_process_tree`].
pub fn kill_child_tree(child: &mut Child, force: bool) {
    kill_process_tree(child.id(), force);
}

/// Whether any process still belongs to group `pid` (unix
/// `kill -0 -- -pid`, bounded). Only meaningful for a group
/// created by [`own_process_group`]; `pid <= 1` is never a
/// group we own.
#[cfg(not(windows))]
fn group_alive(pid: u32) -> bool {
    pid > 1
        && run_signal_helper(
            Command::new("kill").args(["-0", "--", &format!("-{pid}")]),
            GROUP_PROBE_TIMEOUT,
        )
}

/// Poll `child` until it is reaped or `timeout` passes.
fn wait_child(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => return false,
        }
    }
}

/// Poll until the leader is reaped *and* (unix) its process
/// group is empty, or `timeout` passes. The group is only
/// probed once the leader is reaped: while it lives the group
/// is non-empty by construction, and probing is a subprocess.
/// A leader that escaped its own group still counts as alive
/// here until reaped, so the caller's `KILL` escalation (whose
/// lone-pid fallback reaches it) still fires.
#[cfg(not(windows))]
fn wait_tree_gone(child: &mut Child, pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let mut reaped = false;
    loop {
        if !reaped {
            match child.try_wait() {
                Ok(Some(_)) => reaped = true,
                Ok(None) => {}
                Err(_) => return false,
            }
        }
        if reaped && !group_alive(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(if reaped { 25 } else { 10 }));
    }
}

/// Poll until group `pid` is empty or `timeout` passes (the
/// leader is already reaped; only grandchildren can remain).
#[cfg(not(windows))]
fn wait_group_gone(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !group_alive(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Terminate a spawned tree and reap its leader, bounded at
/// every phase — the shutdown counterpart of
/// [`own_process_group`] for browser/CDP/MCP subprocesses whose
/// grandchildren (Chrome renderers/zygote, Xvfb helpers, Devin
/// MCP bridge/tools) must not be orphaned by a leader-only
/// `child.kill()`.
///
/// Unix: `TERM` to the whole group, wait up to `grace` for the
/// leader to be reaped and the group to empty (returns early
/// when the tree dies promptly), then `KILL` to the group and
/// wait up to [`KILL_REAP_TIMEOUT`], then a direct
/// `child.kill()` last resort (covers a missing/failed `kill`
/// helper) with the same reap bound. `grace == 0` skips
/// straight to `KILL`. If the leader was already reaped (it
/// exited on its own, or this is a repeat shutdown), the group
/// is probed first and only signalled if grandchildren remain —
/// a gone group is never signalled by lone pid, so a reused pid
/// cannot be hit.
///
/// Windows: `taskkill /T /F` while the leader is still alive —
/// it enumerates the tree from the leader, so a graceful
/// non-`/F` pass that lets the leader exit first could orphan
/// the very children `/T` was meant to reach; `grace` therefore
/// only extends the bounded reap wait there. An already-reaped
/// leader is not signalled at all (its tree is no longer
/// enumerable, and the pid may have been reused).
///
/// Returns whether the leader was reaped. `false` means it is
/// still unreaped after every bound (e.g. uninterruptible
/// sleep); the caller may retry later — this function itself
/// never waits unboundedly. Same spawn precondition as
/// [`kill_process_tree`].
pub fn terminate_child_tree(child: &mut Child, grace: Duration) -> bool {
    let pid = child.id();
    if matches!(child.try_wait(), Ok(Some(_))) {
        #[cfg(not(windows))]
        if group_alive(pid) {
            kill_process_tree(pid, false);
            if !wait_group_gone(pid, grace) {
                kill_process_tree(pid, true);
                let _ = wait_group_gone(pid, KILL_REAP_TIMEOUT);
            }
        }
        return true;
    }
    #[cfg(windows)]
    {
        kill_process_tree(pid, true);
        if wait_child(child, grace + KILL_REAP_TIMEOUT) {
            return true;
        }
        let _ = child.kill();
        wait_child(child, KILL_REAP_TIMEOUT)
    }
    #[cfg(not(windows))]
    {
        if grace.is_zero() {
            kill_process_tree(pid, true);
        } else {
            kill_process_tree(pid, false);
            if wait_tree_gone(child, pid, grace) {
                return true;
            }
            kill_process_tree(pid, true);
        }
        if wait_tree_gone(child, pid, KILL_REAP_TIMEOUT) {
            return true;
        }
        let _ = child.kill();
        wait_child(child, KILL_REAP_TIMEOUT)
    }
}

pub struct CmdOut {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
    /// True when the deadline fired and the child was killed.
    pub timed_out: bool,
    /// True when stdout or stderr exceeded the cap (excess was
    /// drained and discarded so the child never blocks on a pipe).
    pub truncated: bool,
}

/// Run `program args` (argv array, no shell) collecting stdout and
/// stderr, each capped at `output_cap` bytes. A child still
/// running at `timeout` is killed and reaped; the output collected
/// so far is returned with `timed_out: true` and
/// `success: false`. The child runs in its own process group and
/// a timeout kills the whole tree, so a grandchild cannot
/// outlive the deadline; draining after exit/kill is still
/// graced (500ms), never unbounded, in case a grandchild escaped
/// the group (`setsid`) while holding a pipe. A child that exits
/// normally is *not* tree-killed — it may have daemonized a
/// grandchild on purpose.
pub fn run_capped(
    program: &str,
    args: &[String],
    stdin_data: Option<&str>,
    timeout: Duration,
    output_cap: usize,
    path_env: Option<&str>,
) -> Result<CmdOut, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = path_env {
        cmd.env("PATH", path);
    }
    own_process_group(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;

    if let Some(data) = stdin_data.map(str::to_string)
        && let Some(mut stdin) = child.stdin.take()
    {
        // Write off-thread: a child that never reads stdin must
        // not wedge the caller before the deadline logic runs.
        std::thread::spawn(move || {
            let _ = stdin.write_all(data.as_bytes());
        });
    }

    // (is_stdout, chunk); an empty chunk marks EOF for that stream.
    let (tx, rx) = std::sync::mpsc::sync_channel::<(bool, Vec<u8>)>(64);
    for (is_stdout, pipe) in [
        (
            true,
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        ),
        (
            false,
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        ),
    ] {
        let tx = tx.clone();
        std::thread::spawn(move || {
            if let Some(mut pipe) = pipe {
                let mut buf = [0u8; 8192];
                loop {
                    match pipe.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if tx.send((is_stdout, buf[..n].to_vec())).is_err() {
                                return;
                            }
                        }
                    }
                }
            }
            let _ = tx.send((is_stdout, Vec::new()));
        });
    }
    drop(tx);

    let deadline = Instant::now() + timeout;
    let mut stdout: Vec<u8> = Vec::new();
    let mut stderr: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut eofs = 0usize;
    let mut status = None;
    let mut exited_at: Option<Instant> = None;
    let mut timed_out = false;
    let mut rx_dead = false;
    loop {
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(s)) => {
                    status = Some(s);
                    exited_at = Some(Instant::now());
                }
                Ok(None) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        if status.is_none() && Instant::now() >= deadline {
            timed_out = true;
            kill_child_tree(&mut child, true);
            status = child.wait().ok();
            exited_at = Some(Instant::now());
        }
        if rx_dead {
            // Both pipes hit EOF but the child may not have been
            // reaped yet (or closed its stdio and kept running):
            // keep polling try_wait/deadline above instead of
            // reporting a missing exit status.
            std::thread::sleep(Duration::from_millis(20));
        } else {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok((_, chunk)) if chunk.is_empty() => eofs += 1,
                Ok((is_stdout, chunk)) => {
                    let sink = if is_stdout { &mut stdout } else { &mut stderr };
                    let room = output_cap.saturating_sub(sink.len());
                    if chunk.len() > room {
                        truncated = true;
                    }
                    sink.extend_from_slice(&chunk[..room.min(chunk.len())]);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => rx_dead = true,
            }
        }
        if status.is_some() && eofs >= 2 {
            break;
        }
        // Child is gone but a grandchild holds a pipe open: do not
        // wait for EOF forever.
        if let Some(at) = exited_at
            && at.elapsed() > Duration::from_millis(500)
        {
            break;
        }
    }
    Ok(CmdOut {
        success: !timed_out && status.is_some_and(|s| s.success()),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        code: status.and_then(|s| s.code()),
        timed_out,
        truncated,
    })
}

/// Reap a detached long-lived child (sidecar/tunnel daemon) on a
/// waiter thread so it never becomes a zombie when it eventually
/// exits. Dropping a `Child` handle alone does not reap it.
pub fn reap_detached(mut child: Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// Clamp `(max, keep)` to sane values: a zero max would truncate
/// on every write, and keep must leave headroom below max or the
/// next chunk re-truncates immediately.
fn log_caps(max_bytes: u64, keep_bytes: u64) -> (u64, u64) {
    let max = max_bytes.max(1024);
    let keep = keep_bytes.min(max / 2);
    (max, keep)
}

/// If the log at `path` exceeds `max_bytes`, truncate it in
/// place to its last `keep_bytes`. Returns true when truncated.
/// For append sites without a live writer (install logs) and as
/// a pre-spawn bound on a log left huge by an older build; a
/// *running* sidecar's log is bounded by
/// [`drain_to_bounded_log`] instead, since renaming/truncating
/// under a foreign fd either strands the writer on an unlinked
/// inode or races its appends. Missing file is not an error.
pub fn bound_log_file(path: &Path, max_bytes: u64, keep_bytes: u64) -> std::io::Result<bool> {
    let (max, keep) = log_caps(max_bytes, keep_bytes);
    let Ok(mut file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
    else {
        return Ok(false);
    };
    truncate_log_to_tail(&mut file, max, keep)
}

/// Shared core of [`bound_log_file`]/[`drain_to_bounded_log`]:
/// if `file` is longer than `max`, rewrite it in place as its
/// last `keep` bytes (same inode, so path readers keep working).
fn truncate_log_to_tail(
    file: &mut std::fs::File,
    max_bytes: u64,
    keep_bytes: u64,
) -> std::io::Result<bool> {
    let len = file.metadata()?.len();
    if len <= max_bytes {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(len - keep_bytes))?;
    let mut tail = Vec::with_capacity(keep_bytes as usize);
    file.take(keep_bytes).read_to_end(&mut tail)?;
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&tail)?;
    file.flush()?;
    Ok(true)
}

/// Append `msg` to the log at `path`, bounding the file to
/// `max_bytes` (keeping the last `keep_bytes`) afterwards.
/// For low-rate append sites (install logs) where a writer
/// thread would be overkill. Best-effort like the appends it
/// replaces: failures are swallowed by callers' existing
/// `let _ =` pattern, but returned here for testability.
pub fn append_bounded_log(
    path: &Path,
    msg: &[u8],
    max_bytes: u64,
    keep_bytes: u64,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(msg)?;
    drop(file);
    bound_log_file(path, max_bytes, keep_bytes)?;
    Ok(())
}

/// Drain a sidecar's piped stdout/stderr into the log file at
/// `path`, bounding its disk growth: whenever the file exceeds
/// `max_bytes` it is truncated in place to its last
/// `keep_bytes`, so a spewing sidecar's log stays within
/// `max + one 8KiB chunk` no matter how long it runs. This
/// replaces handing the child the log fd directly (append-only,
/// unbounded). Spawn the sidecar with `Stdio::piped()` for both
/// streams and pass the taken handles here right after spawn.
///
/// Reader threads feed a bounded channel (64 chunks); a full
/// channel back-pressures the sidecar instead of buffering
/// unboundedly in memory or on disk. Chunks are flushed as
/// written so log-tail/URL polling readers see output promptly.
/// If the log cannot be opened, output is drained and discarded
/// (the old `Stdio::null()` fallback) so the sidecar never
/// blocks on a full pipe. Threads end when both pipes EOF
/// (sidecar tree exit); a grandchild holding a pipe keeps its
/// reader — and the bound — alive, which is the point.
pub fn drain_to_bounded_log(
    stdout: Option<std::process::ChildStdout>,
    stderr: Option<std::process::ChildStderr>,
    path: PathBuf,
    max_bytes: u64,
    keep_bytes: u64,
) {
    let (max, keep) = log_caps(max_bytes, keep_bytes);
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(64);
    let mut readers = 0usize;
    for pipe in [
        stdout.map(|p| Box::new(p) as Box<dyn Read + Send>),
        stderr.map(|p| Box::new(p) as Box<dyn Read + Send>),
    ] {
        let Some(mut pipe) = pipe else { continue };
        readers += 1;
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }
    drop(tx);
    if readers == 0 {
        return;
    }
    std::thread::spawn(move || {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // read+append: reads for tail-keep, appends always land
        // at EOF (which is 0 right after a truncation).
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)
            .ok();
        if let Some(f) = file.as_mut() {
            // Bound a log left oversized by an older build or a
            // previous run before adding to it.
            let _ = truncate_log_to_tail(f, max, keep);
        }
        let mut size = file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len())
            .unwrap_or(0);
        while let Ok(chunk) = rx.recv() {
            let Some(f) = file.as_mut() else {
                continue; // discard, but keep draining
            };
            if f.write_all(&chunk).is_err() {
                // Disk full / log unlinked under us: drop the
                // handle and keep draining to /dev/null semantics
                // rather than wedging the sidecar on its pipe.
                file = None;
                continue;
            }
            let _ = f.flush();
            size += chunk.len() as u64;
            if size > max {
                match truncate_log_to_tail(f, max, keep) {
                    Ok(_) => {
                        size = f.metadata().map(|m| m.len()).unwrap_or(keep);
                    }
                    Err(_) => file = None,
                }
            }
        }
    });
}

/// Read at most the last `cap` bytes of a file as lossy UTF-8.
/// For append-only sidecar logs that grow without rotation: the
/// tail is what callers display/search, and the read stays
/// bounded no matter how large the log gets.
pub fn read_tail_capped(path: &Path, cap: usize) -> String {
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > cap as u64 {
        let _ = file.seek(SeekFrom::Start(len - cap as u64));
    }
    let mut buf = Vec::new();
    let _ = file.take(cap as u64).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Read at most the first `cap` bytes of a file as lossy UTF-8
/// (e.g. a freshly truncated tunnel log whose URL appears early).
pub fn read_head_capped(path: &Path, cap: usize) -> String {
    let Ok(file) = std::fs::File::open(path) else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = file.take(cap as u64).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn run_capped_times_out_and_reaps() {
        let started = Instant::now();
        let out = run_capped(
            "/bin/sh",
            &["-c".to_string(), "sleep 30".to_string()],
            None,
            Duration::from_millis(150),
            1024,
            None,
        )
        .unwrap();
        assert!(out.timed_out);
        assert!(!out.success);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "timeout must not wait for the child: {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_capped_caps_output_but_drains() {
        // 1MiB of output through a 4KiB cap: child must not block
        // on a full pipe, collected output is exactly the cap.
        let out = run_capped(
            "/bin/sh",
            &[
                "-c".to_string(),
                "head -c 1048576 /dev/zero | tr '\\0' a; echo err >&2".to_string(),
            ],
            None,
            Duration::from_secs(10),
            4096,
            None,
        )
        .unwrap();
        assert!(out.success, "stderr: {}", out.stderr);
        assert_eq!(out.stdout.len(), 4096);
        assert!(out.truncated);
        assert!(out.stderr.contains("err"));
    }

    #[cfg(unix)]
    #[test]
    fn reap_detached_leaves_no_zombie() {
        let child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        reap_detached(child);
        #[cfg(target_os = "linux")]
        {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Path::new(&format!("/proc/{pid}")).exists() {
                assert!(Instant::now() < deadline, "child {pid} not reaped");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = pid;
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("op-proc-util-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(target_os = "linux")]
    fn wait_dead(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Path::new(&format!("/proc/{pid}")).exists() {
            assert!(Instant::now() < deadline, "process {pid} still alive");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn kill_process_tree_reaches_grandchildren() {
        // Grandchild ignores TERM: leader dies on TERM, the
        // unconditional KILL escalation must still reach it.
        // This is the stop-path sequence every sidecar uses.
        let dir = temp_dir("tree");
        let gc_file = dir.join("gc.pid");
        let script = format!(
            "(trap '' TERM; exec sleep 30) & echo $! > {}; sleep 30",
            gc_file.display()
        );
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        own_process_group(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let leader = child.id();
        let deadline = Instant::now() + Duration::from_secs(5);
        let gc: u32 = loop {
            if let Ok(text) = std::fs::read_to_string(&gc_file)
                && let Ok(pid) = text.trim().parse()
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "grandchild pid not written");
            std::thread::sleep(Duration::from_millis(20));
        };
        kill_process_tree(leader, false);
        let _ = child.wait();
        #[cfg(target_os = "linux")]
        assert!(
            Path::new(&format!("/proc/{gc}")).exists(),
            "TERM-ignoring grandchild should survive TERM (test premise)"
        );
        kill_process_tree(leader, true);
        #[cfg(target_os = "linux")]
        wait_dead(gc);
        #[cfg(not(target_os = "linux"))]
        let _ = gc;
        // Refused pids must be no-ops, never a broadcast signal.
        kill_process_tree(0, true);
        kill_process_tree(1, true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn run_capped_timeout_kills_grandchildren() {
        let dir = temp_dir("capped-tree");
        let gc_file = dir.join("gc.pid");
        let script = format!("sleep 30 & echo $! > {}; wait", gc_file.display());
        let out = run_capped(
            "/bin/sh",
            &["-c".to_string(), script],
            None,
            Duration::from_millis(500),
            1024,
            None,
        )
        .unwrap();
        assert!(out.timed_out);
        let gc: u32 = std::fs::read_to_string(&gc_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        #[cfg(target_os = "linux")]
        wait_dead(gc);
        #[cfg(not(target_os = "linux"))]
        let _ = gc;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Spawn `/bin/sh -c script` in its own process group (the
    /// browser/CDP/MCP spawn shape) and wait for the grandchild
    /// pid file the script writes.
    #[cfg(unix)]
    fn spawn_tree(tag: &str, script: &str) -> (Child, u32, std::path::PathBuf) {
        let dir = temp_dir(tag);
        let gc_file = dir.join("gc.pid");
        let script = script.replace("{gc}", &gc_file.display().to_string());
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        own_process_group(&mut cmd);
        let child = cmd.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let gc: u32 = loop {
            if let Ok(text) = std::fs::read_to_string(&gc_file)
                && let Ok(pid) = text.trim().parse()
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "grandchild pid not written");
            std::thread::sleep(Duration::from_millis(20));
        };
        (child, gc, dir)
    }

    #[cfg(unix)]
    #[test]
    fn terminate_child_tree_term_kills_whole_tree_promptly() {
        // Leader and grandchild both die on TERM: terminate must
        // reap the leader, kill the grandchild, and return well
        // before the grace expires (group-empty probe, not a
        // full-grace sleep).
        let (mut child, gc, dir) = spawn_tree("term-tree", "sleep 30 & echo $! > {gc}; wait");
        let started = Instant::now();
        assert!(terminate_child_tree(&mut child, Duration::from_secs(10)));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "prompt tree death must not burn the grace: {:?}",
            started.elapsed()
        );
        #[cfg(target_os = "linux")]
        wait_dead(gc);
        #[cfg(not(target_os = "linux"))]
        let _ = gc;
        // Repeat shutdown (e.g. Drop after explicit shutdown) is
        // a fast no-op: the group is gone, so nothing is
        // signalled by lone (possibly reused) pid.
        let started = Instant::now();
        assert!(terminate_child_tree(&mut child, Duration::from_secs(10)));
        assert!(started.elapsed() < Duration::from_secs(2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn terminate_child_tree_escalates_to_kill_after_grace() {
        // Leader and grandchild both ignore TERM: the grace must
        // actually elapse, then KILL must reach both, bounded.
        let (mut child, gc, dir) = spawn_tree(
            "escalate-tree",
            "(trap '' TERM; exec sleep 30) & echo $! > {gc}; trap '' TERM; sleep 30",
        );
        // Give the traps a beat to install before signalling.
        std::thread::sleep(Duration::from_millis(200));
        let started = Instant::now();
        assert!(terminate_child_tree(&mut child, Duration::from_millis(300)));
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(300),
            "TERM-ignoring tree must get its grace: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "escalation must stay bounded: {elapsed:?}"
        );
        #[cfg(target_os = "linux")]
        wait_dead(gc);
        #[cfg(not(target_os = "linux"))]
        let _ = gc;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn terminate_child_tree_zero_grace_force_kills() {
        let (mut child, gc, dir) = spawn_tree(
            "zero-grace-tree",
            "(trap '' TERM; exec sleep 30) & echo $! > {gc}; trap '' TERM; sleep 30",
        );
        std::thread::sleep(Duration::from_millis(200));
        let started = Instant::now();
        assert!(terminate_child_tree(&mut child, Duration::ZERO));
        assert!(started.elapsed() < Duration::from_secs(5));
        #[cfg(target_os = "linux")]
        wait_dead(gc);
        #[cfg(not(target_os = "linux"))]
        let _ = gc;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn terminate_child_tree_reaches_grandchild_of_exited_leader() {
        // Leader exits immediately, orphaning a grandchild that
        // stays in the leader's process group (Chrome renderer
        // outliving a crashed browser leader). The leader is
        // reaped before terminate runs; the group probe must
        // still find and kill the grandchild.
        let (mut child, gc, dir) = spawn_tree("orphan-tree", "sleep 30 & echo $! > {gc}; exit 0");
        let _ = child.wait();
        #[cfg(target_os = "linux")]
        assert!(
            Path::new(&format!("/proc/{gc}")).exists(),
            "grandchild should outlive the leader (test premise)"
        );
        assert!(terminate_child_tree(&mut child, Duration::from_millis(500)));
        #[cfg(target_os = "linux")]
        wait_dead(gc);
        #[cfg(not(target_os = "linux"))]
        let _ = gc;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bound_and_append_keep_log_tail_within_cap() {
        let dir = temp_dir("bound");
        let path = dir.join("sidecar.log");
        // Under cap: untouched.
        std::fs::write(&path, "small\n").unwrap();
        assert!(!bound_log_file(&path, 4096, 1024).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "small\n");
        // Over cap: truncated in place to the tail.
        std::fs::write(&path, format!("{}TAIL", "a".repeat(100_000))).unwrap();
        assert!(bound_log_file(&path, 4096, 1024).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.len(), 1024);
        assert!(text.ends_with("TAIL"));
        // Missing file is fine.
        assert!(!bound_log_file(&dir.join("missing.log"), 4096, 1024).unwrap());
        // Appends stay bounded across many writes.
        for _ in 0..50 {
            append_bounded_log(&path, "b".repeat(1024).as_bytes(), 4096, 1024).unwrap();
            assert!(std::fs::metadata(&path).unwrap().len() <= 4096);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn drain_to_bounded_log_caps_spewing_sidecar() {
        let dir = temp_dir("drain");
        let path = dir.join("runtime.log");
        // Pre-existing oversized log from a previous run.
        std::fs::write(&path, "x".repeat(100_000)).unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "head -c 200000 /dev/zero | tr '\\0' a; echo DONE_MARKER >&2",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        own_process_group(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        drain_to_bounded_log(
            child.stdout.take(),
            child.stderr.take(),
            path.clone(),
            16 * 1024,
            4096,
        );
        assert!(child.wait().unwrap().success());
        // Writer is async: poll for the final marker, then the
        // file must be within cap + one chunk and keep the tail.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.contains("DONE_MARKER") {
                assert!(
                    text.len() as u64 <= 16 * 1024 + 8192,
                    "log exceeded bound: {} bytes",
                    text.len()
                );
                break;
            }
            assert!(Instant::now() < deadline, "log writer never flushed tail");
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tail_and_head_reads_are_capped() {
        let dir = std::env::temp_dir().join(format!("op-proc-util-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("log.txt");
        std::fs::write(&path, "0123456789".repeat(1000)).unwrap();
        assert_eq!(read_tail_capped(&path, 10), "0123456789");
        assert_eq!(read_head_capped(&path, 5), "01234");
        assert_eq!(read_tail_capped(&dir.join("missing"), 10), "");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
