//! Bounded child-process helpers shared by the sidecar/tunnel
//! subsystems (tailscale, pxpipe, headroom, cloudflared): a
//! command runner with a hard timeout and capped output, a
//! detached-child reaper (no zombies), and capped head/tail file
//! reads for ever-growing sidecar logs.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Default per-stream output cap for [`run_capped`].
pub const DEFAULT_OUTPUT_CAP: usize = 4 * 1024 * 1024;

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
/// `success: false`. Only the direct child is killed — a
/// grandchild that inherited the pipes can keep them open, so
/// draining after exit/kill is graced (500ms), never unbounded.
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
            let _ = child.kill();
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
