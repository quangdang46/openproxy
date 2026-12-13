use std::path::{Path, PathBuf};

fn resolve_db_path(data_dir: &Path) -> PathBuf {
    let preferred = data_dir.join("openproxy.db");
    if preferred.exists() {
        return preferred;
    }
    // Compat: 9router/OpenProxy JS layout stores SQLite at <DATA_DIR>/db/data.sqlite.
    let js_layout = data_dir.join("db").join("data.sqlite");
    if js_layout.exists() {
        return js_layout;
    }
    preferred
}

/// `DATA_DIR` env value as a data dir: unset *or empty* means
/// "not configured" (every other env reader in the workspace
/// treats empty as unset; an empty path here would silently put
/// the database in the process cwd).
fn env_data_dir(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Publish the resolved data dir back into `DATA_DIR` before
/// serving. Secret/state resolution across the workspace
/// (jwt-secret, machine-id/cli-secret for the CLI token, MITM /
/// tunnel state, catalog sync) reads the env var, not the
/// `--data-dir` flag or the default-dir choice — without this, an
/// instance started with `--data-dir A` kept its DB in A but
/// shared the JWT secret and CLI token of whatever `~/.9router`
/// (or a stale env value) held, so sessions/CLI tokens crossed
/// between instances with different data dirs and deleting the
/// data dir revoked nothing.
fn propagate_data_dir(data_dir: &Path) {
    std::env::set_var("DATA_DIR", data_dir);
}

fn default_data_dir() -> PathBuf {
    // Windows usually has no HOME; `std::env::home_dir` falls back
    // to USERPROFILE there (settings-crate pattern). Without this
    // the data dir silently became cwd-relative on Windows.
    if let Some(home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
    {
        let openproxy = home.join(".openproxy");
        if openproxy.exists() {
            return openproxy;
        }
        // Compat: 9router JS oracle default is ~/.9router when DATA_DIR unset.
        let nine_router = home.join(".9router");
        if nine_router.exists() {
            return nine_router;
        }
        return openproxy;
    }
    PathBuf::from(".openproxy")
}

pub const USAGE: &str = "\
openproxy-server [--host H] [--port N] [--web-dist DIR] [--data-dir DIR]
openproxy-server --version | --help
openproxy-server <command> [args]   (dashboard CLI commands; see below)

Server flags (environment equivalents in parentheses):
  --host H        bind address (HOST, default 127.0.0.1)
  --port N        bind port (PORT, default 4623)
  --web-dist DIR  built dashboard directory (default web/dist)
  --data-dir DIR  state directory (DATA_DIR, default ~/.openproxy)
";

/// Strict server-flag parsing: unknown arguments, missing values, and
/// invalid ports are errors (exit 2), never silently ignored — a typo
/// like `--port 46233x` must not fall back to binding the default
/// port, and `--help` must not start the server.
fn parse_args(argv: &[String]) -> Result<(String, u16, PathBuf, PathBuf), String> {
    let mut host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let mut port: u16 = match std::env::var("PORT") {
        Ok(v) => v
            .parse()
            .map_err(|_| format!("PORT must be a number 0-65535, got \"{v}\""))?,
        Err(_) => 4623,
    };
    let mut web_dist = PathBuf::from("web/dist");
    // DATA_DIR env, else existing ~/.openproxy / ~/.9router (compat), else ~/.openproxy.
    let mut data_dir = env_data_dir(std::env::var_os("DATA_DIR")).unwrap_or_else(default_data_dir);

    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        // Accept both `--flag value` and `--flag=value`.
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (arg.as_str(), None),
        };
        if !matches!(flag, "--port" | "--host" | "--web-dist" | "--data-dir") {
            return Err(format!("unknown argument \"{arg}\"\n\n{USAGE}"));
        }
        let value = match inline {
            Some(v) if !v.is_empty() => v,
            _ => {
                i += 1;
                argv.get(i)
                    .cloned()
                    .ok_or_else(|| format!("{flag} requires a value\n\n{USAGE}"))?
            }
        };
        match flag {
            "--port" => {
                port = value
                    .parse()
                    .map_err(|_| format!("--port must be a number 0-65535, got \"{value}\""))?;
            }
            "--host" => host = value,
            "--web-dist" => web_dist = PathBuf::from(value),
            "--data-dir" => data_dir = PathBuf::from(value),
            _ => unreachable!(),
        }
        i += 1;
    }
    Ok((host, port, web_dist, data_dir))
}

/// `openproxy settings update --check|--apply` (feature-matrix U2):
/// check = latest vs current; apply = in-process Rust updater
/// (`misc_routes::apply_update`, no Node).
async fn settings_update_cli(args: &[String]) -> Option<i32> {
    if args.len() < 3 || args[1] != "settings" || args[2] != "update" {
        return None;
    }
    let current = env!("CARGO_PKG_VERSION");
    if args.iter().any(|a| a == "--check") {
        // Same feed/shape as GET /api/version (product GitHub
        // releases, not the oracle npm package).
        let v = match openproxy_server::misc_routes::check_for_update().await {
            Ok(info) => serde_json::json!({
                "currentVersion": info.current,
                "latestVersion": info.latest,
                "hasUpdate": info.has_update,
            }),
            Err(e) => serde_json::json!({
                "currentVersion": current,
                "latestVersion": serde_json::Value::Null,
                "hasUpdate": false,
                "error": e,
            }),
        };
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return Some(0);
    }
    if args.iter().any(|a| a == "--apply") {
        match openproxy_server::misc_routes::apply_update().await {
            Ok(v) => {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                Some(0)
            }
            Err(e) => {
                eprintln!("cannot apply update: {e}");
                Some(1)
            }
        }
    } else {
        eprintln!("usage: openproxy settings update --check|--apply");
        Some(2)
    }
}

#[tokio::main]
async fn main() {
    // Devin client-tools MCP bridge: devin spawns this binary as
    // the `clientTools` MCP server (`<exe> devin-client-tools-mcp`,
    // schemas/results via DEVIN_MCP_TOOLS / DEVIN_MCP_RESULTS env).
    // Dispatch before arg parsing / server startup; the stdio loop
    // is blocking but this process exists only for the bridge.
    if std::env::args().nth(1).as_deref()
        == Some(openproxy_providers::devin_mcp_bridge::DEVIN_MCP_SUBCOMMAND)
    {
        let _ = openproxy_providers::devin_mcp_bridge::run_client_tools_mcp_from_env();
        return;
    }
    let raw_args: Vec<String> = std::env::args().collect();
    // `--version` / `-V`: workspace product version (root Cargo.toml
    // [workspace.package], build-time injected via CARGO_PKG_VERSION).
    if matches!(
        raw_args.get(1).map(String::as_str),
        Some("--version" | "-V")
    ) {
        println!("openproxy-server {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if matches!(raw_args.get(1).map(String::as_str), Some("--help" | "-h")) {
        println!("{USAGE}\n{}", openproxy_cli::commands::HELP);
        return;
    }
    // Sudo re-exec MITM proxy child (missing_api_routes, no Node).
    if raw_args.get(1).map(String::as_str) == Some("__mitm-proxy") {
        std::process::exit(openproxy_server::missing_api_routes::run_mitm_proxy_cli().await);
    }
    if let Some(code) = settings_update_cli(&raw_args).await {
        std::process::exit(code);
    }
    // CLI command layer (crates/cli commands.rs) over the dashboard API:
    // provider/headroom/pricing/tags/mcp/pool/web-login/media/pxpipe.
    // Returns None for server-start args, so normal startup is unchanged.
    if let Some((code, output)) = openproxy_cli::commands::run(&raw_args[1..]) {
        if !output.is_empty() {
            if code == 0 {
                println!("{output}");
            } else {
                eprintln!("{output}");
            }
        }
        std::process::exit(code);
    }
    let (host, port, web_dist, data_dir) = match parse_args(&raw_args[1..]) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("openproxy-server: {e}");
            std::process::exit(2);
        }
    };
    // Env-based secret/state readers must agree with the flag /
    // default resolution above (see `propagate_data_dir`).
    propagate_data_dir(&data_dir);
    let addr = format!("{host}:{port}");
    let db_path = resolve_db_path(&data_dir);
    let store = match openproxy_db::sqlite_store::SqliteStore::open(&db_path) {
        Ok(store) => std::sync::Arc::new(store),
        Err(e) => {
            eprintln!(
                "openproxy-server: cannot open settings database {}: {e}",
                db_path.display()
            );
            std::process::exit(1);
        }
    };
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("openproxy-server: cannot bind {addr}: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "openproxy-server listening on http://{addr} (webDist: {}, dataDir: {})",
        web_dist.display(),
        data_dir.display()
    );
    let serve_result = axum::serve(
        listener,
        openproxy_server::build_router_with_state_and_dir(
            Some(web_dist),
            Some(store),
            Some(data_dir),
        )
        .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await;
    // Pooled CDP browsers die with the server, not after it:
    // idle sessions are killed now, leased ones on release.
    openproxy_server::shutdown_browser_pool();
    if let Err(e) = serve_result {
        eprintln!("openproxy-server: serve error: {e}");
        std::process::exit(1);
    }
}

/// Ctrl-C (SIGINT) everywhere, plus SIGTERM on Unix: graceful
/// shutdown so `main` can shut the browser pool down on exit.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::{env_data_dir, parse_args, propagate_data_dir};

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_args_accepts_server_flags_and_equals_form() {
        let (host, port, web_dist, data_dir) = parse_args(&argv(&[
            "--host",
            "0.0.0.0",
            "--port=8080",
            "--web-dist",
            "dist",
            "--data-dir=/tmp/data",
        ]))
        .unwrap();
        assert_eq!(host, "0.0.0.0");
        assert_eq!(port, 8080);
        assert_eq!(web_dist.to_str(), Some("dist"));
        assert_eq!(data_dir.to_str(), Some("/tmp/data"));
    }

    #[test]
    fn parse_args_rejects_unknown_missing_and_invalid() {
        assert!(parse_args(&argv(&["--bogus"])).is_err());
        assert!(parse_args(&argv(&["positional"])).is_err());
        assert!(parse_args(&argv(&["--port"])).is_err());
        assert!(parse_args(&argv(&["--port", "notanumber"])).is_err());
        assert!(parse_args(&argv(&["--port", "70000"])).is_err());
    }

    #[test]
    fn empty_data_dir_env_is_unset_not_cwd() {
        // `DATA_DIR=` must not resolve to the empty path (DB in cwd);
        // it is "not configured", like every other env reader.
        assert_eq!(env_data_dir(None), None);
        assert_eq!(env_data_dir(Some(std::ffi::OsString::new())), None);
        assert_eq!(
            env_data_dir(Some(std::ffi::OsString::from("/tmp/data"))),
            Some(std::path::PathBuf::from("/tmp/data"))
        );
    }

    #[test]
    fn propagate_data_dir_publishes_resolved_dir_to_env_readers() {
        // jwt-secret / machine-id / cli-secret resolution reads
        // DATA_DIR; after propagation it must see the resolved
        // --data-dir, not a stale env value or ~/.9router.
        let before = std::env::var_os("DATA_DIR");
        propagate_data_dir(std::path::Path::new("/tmp/openproxy-propagate-test"));
        assert_eq!(
            std::env::var_os("DATA_DIR").as_deref(),
            Some(std::ffi::OsStr::new("/tmp/openproxy-propagate-test"))
        );
        match before {
            Some(v) => std::env::set_var("DATA_DIR", v),
            None => std::env::remove_var("DATA_DIR"),
        }
    }
}
