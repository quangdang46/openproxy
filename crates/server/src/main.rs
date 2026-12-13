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

/// Home dir as every secret/data-dir reader resolves it: non-empty
/// `HOME`, else `std::env::home_dir` (USERPROFILE fallback on
/// Windows, where HOME is usually unset).
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
}

fn default_data_dir() -> PathBuf {
    if let Some(home) = home_dir() {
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

/// Secret files whose pre-`propagate_data_dir` location could differ
/// from the DB's data dir: with `DATA_DIR` unset, `jwt-secret`
/// (`openproxy_core::lib_auth::jwt_data_dir`) and `machine-id` /
/// `auth/cli-secret` (`openproxy_db::sqlite_store::data_dir`, the
/// CLI-token inputs) always resolved under `~/.9router`, even when
/// the default data dir (and DB) was `~/.openproxy`. The SAML SP key
/// is not listed: it already persisted under the resolved data dir.
const LEGACY_SECRET_FILES: &[&[&str]] =
    &[&["jwt-secret"], &["machine-id"], &["auth", "cli-secret"]];

/// Plausible secret files are a few dozen bytes (hex/UUID); anything
/// larger is not a secret this code minted and is not copied.
const LEGACY_SECRET_MAX_BYTES: u64 = 64 * 1024;

/// Legacy secret dir to migrate from, if — and only if — the copy is
/// provably the same instance continuing:
/// - the data dir came from default resolution (no `--data-dir`
///   flag, no `DATA_DIR` env) and resolved to `~/.openproxy`. Before
///   `propagate_data_dir`, that exact install paired its
///   `~/.openproxy` DB with `~/.9router` secrets, so copying
///   preserves its sessions/CLI token across the upgrade.
/// - An explicit `--data-dir`/`DATA_DIR` is *not* migrated: it may
///   be a fresh, intentionally isolated instance, and seeding it
///   with the legacy instance's JWT/CLI secrets would undo the
///   isolation `propagate_data_dir` exists to provide (and a
///   `DATA_DIR`-configured install already kept its secrets in
///   `DATA_DIR`, so there is nothing legacy to copy). Operators
///   deliberately moving their main instance copy the three files
///   by hand while stopped (docs/build-and-release.md).
/// - Default resolution to `~/.9router` needs no copy (source ==
///   destination), and without an absolute home dir the legacy path
///   would be cwd-relative — a shared cwd is not a trust boundary
///   worth copying secrets out of, so migration is skipped.
fn legacy_secret_dir(
    data_dir: &Path,
    data_dir_is_default: bool,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if !data_dir_is_default {
        return None;
    }
    let home = home.filter(|h| h.is_absolute())?;
    if data_dir != home.join(".openproxy") {
        return None;
    }
    Some(home.join(".9router"))
}

/// Outcome of [`migrate_legacy_secrets`]: relative file names only,
/// never secret values.
#[derive(Debug, Default, PartialEq, Eq)]
struct LegacySecretMigration {
    copied: Vec<String>,
    errors: Vec<(String, String)>,
}

/// One-time copy of legacy secret files into the data dir. Safety
/// properties, per file:
/// - destination must be entirely missing (any existing entry —
///   file, empty file, broken symlink — is left untouched, so this
///   is idempotent and can never overwrite a rotated secret);
/// - source must be a regular, non-symlink file under a
///   non-symlink legacy dir (a symlinked `auth/` subdir is also
///   refused), non-empty UTF-8 within a size cap — the shape every
///   loader of these files accepts;
/// - the copy is published atomically-ish: written `create_new`
///   with mode 0600 (Unix) to a temp file in the destination
///   directory, fsynced, then hard-linked into place (link fails
///   if the destination appeared meanwhile — no overwrite race),
///   and the temp name removed. The destination is never visible
///   with looser-than-0600 permissions;
/// - the source is left in place (the standalone CLI still reads
///   `~/.9router` when `DATA_DIR` is unset, and the values now
///   agree), and nothing but file names is reported/logged.
///
/// Failures are collected, not fatal: startup continues and the
/// usual loaders mint fresh secrets, but the caller logs each
/// failure so the fallback is not silent.
fn migrate_legacy_secrets(legacy_dir: &Path, data_dir: &Path) -> LegacySecretMigration {
    let mut report = LegacySecretMigration::default();
    match std::fs::symlink_metadata(legacy_dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            report.errors.push((
                ".9router".to_string(),
                "legacy dir is not a plain directory; skipped".to_string(),
            ));
            return report;
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return report,
        Err(e) => {
            report.errors.push((".9router".to_string(), e.to_string()));
            return report;
        }
    }
    for components in LEGACY_SECRET_FILES {
        let name = components.join("/");
        match migrate_one_legacy_secret(legacy_dir, data_dir, components) {
            Ok(true) => report.copied.push(name),
            Ok(false) => {}
            Err(e) => report.errors.push((name, e)),
        }
    }
    report
}

/// `Ok(true)` copied, `Ok(false)` skipped (missing source or
/// destination already present), `Err` surfaced to the caller.
fn migrate_one_legacy_secret(
    legacy_dir: &Path,
    data_dir: &Path,
    components: &[&str],
) -> Result<bool, String> {
    let mut src = legacy_dir.to_path_buf();
    let mut dst = data_dir.to_path_buf();
    for component in components {
        src.push(component);
        dst.push(component);
    }
    // Never overwrite: any destination entry wins, even an empty
    // file (loaders regenerate over empty; a copy must not race
    // that) or a broken symlink.
    if std::fs::symlink_metadata(&dst).is_ok() {
        return Ok(false);
    }
    // Refuse symlinked intermediate dirs on both sides (`auth/`):
    // following one could read from, or plant a secret into, a
    // directory outside the two data dirs.
    for (root, path) in [(legacy_dir, &src), (data_dir, &dst)] {
        let mut dir = root.to_path_buf();
        for component in &components[..components.len() - 1] {
            dir.push(component);
            match std::fs::symlink_metadata(&dir) {
                Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                    return Err(format!(
                        "{} is not a plain directory; skipped",
                        path.display()
                    ));
                }
                Ok(_) => {}
                // Missing source subdir = no legacy file; missing
                // destination subdir is created below.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    let meta = match std::fs::symlink_metadata(&src) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("legacy file is not a plain file; skipped".to_string());
    }
    if meta.len() == 0 || meta.len() > LEGACY_SECRET_MAX_BYTES {
        return Err(format!(
            "legacy file size {} out of range; skipped",
            meta.len()
        ));
    }
    let contents = std::fs::read(&src).map_err(|e| e.to_string())?;
    // The read above follows symlinks; if the source was swapped
    // for a symlink (or a different file) between the check and
    // the read, refuse what was read rather than copy it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let after = std::fs::symlink_metadata(&src).map_err(|e| e.to_string())?;
        if after.file_type().is_symlink()
            || !after.is_file()
            || after.dev() != meta.dev()
            || after.ino() != meta.ino()
        {
            return Err("legacy file changed while reading; skipped".to_string());
        }
    }
    // Loaders `read_to_string` + trim; copy only what they would
    // have accepted as an existing secret.
    let text = std::str::from_utf8(&contents)
        .map_err(|_| "legacy file is not UTF-8; skipped".to_string())?;
    if text.trim().is_empty() {
        return Err("legacy file is empty; skipped".to_string());
    }
    let parent = dst.parent().unwrap_or(data_dir);
    create_private_dir(parent)?;
    publish_secret_copy(parent, &dst, components[components.len() - 1], &contents)
}

/// Create `dir` (and parents) if missing; on Unix a newly created
/// directory gets mode 0700. An existing directory's permissions
/// are the operator's choice and are not changed.
fn create_private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|e| e.to_string())
}

/// Write `contents` to a fresh 0600 temp file in `parent` and
/// hard-link it to `dst`. `Ok(false)` if `dst` appeared meanwhile
/// (never overwritten); the temp file is always removed.
fn publish_secret_copy(
    parent: &Path,
    dst: &Path,
    file_name: &str,
    contents: &[u8],
) -> Result<bool, String> {
    use std::io::Write as _;
    let mut attempt = 0u32;
    let (tmp, mut file) = loop {
        let tmp = parent.join(format!(
            ".{file_name}.migrate-{}-{attempt}.tmp",
            std::process::id()
        ));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {
                attempt += 1;
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let result = (|| -> Result<bool, String> {
        file.write_all(contents).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        #[cfg(unix)]
        {
            // Pin the exact mode on the temp file before it is
            // linked into place (creation mode 0600 can only be
            // tightened by umask; the destination must end up
            // exactly 0600, and a failure here must not leave a
            // published copy behind a "not migrated" report).
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())?;
        }
        match std::fs::hard_link(&tmp, dst) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    // Best-effort durability of the new directory
                    // entry; failure does not un-copy the secret.
                    if let Ok(dir) = std::fs::File::open(parent) {
                        let _ = dir.sync_all();
                    }
                }
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    })();
    let _ = std::fs::remove_file(&tmp);
    result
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
/// Returns `(host, port, web_dist, data_dir, data_dir_is_default)`;
/// the last flag is true only when neither `--data-dir` nor a
/// non-empty `DATA_DIR` chose the directory (legacy secret
/// migration eligibility, see `legacy_secret_dir`).
fn parse_args(argv: &[String]) -> Result<(String, u16, PathBuf, PathBuf, bool), String> {
    let mut host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let mut port: u16 = match std::env::var("PORT") {
        Ok(v) => v
            .parse()
            .map_err(|_| format!("PORT must be a number 0-65535, got \"{v}\""))?,
        Err(_) => 4623,
    };
    let mut web_dist = PathBuf::from("web/dist");
    // DATA_DIR env, else existing ~/.openproxy / ~/.9router (compat), else ~/.openproxy.
    let (mut data_dir, mut data_dir_is_default) = match env_data_dir(std::env::var_os("DATA_DIR")) {
        Some(dir) => (dir, false),
        None => (default_data_dir(), true),
    };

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
            "--data-dir" => {
                data_dir = PathBuf::from(value);
                data_dir_is_default = false;
            }
            _ => unreachable!(),
        }
        i += 1;
    }
    Ok((host, port, web_dist, data_dir, data_dir_is_default))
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
                "error": openproxy_core::redact::redact_secrets(&e.to_string()),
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
                eprintln!(
                    "cannot apply update: {}",
                    openproxy_core::redact::redact_secrets(&e.to_string())
                );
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
    let (host, port, web_dist, data_dir, data_dir_is_default) = match parse_args(&raw_args[1..]) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!(
                "openproxy-server: {}",
                openproxy_core::redact::redact_secrets(&e)
            );
            std::process::exit(2);
        }
    };
    // One-time legacy secret copy for the default-dir install whose
    // secrets predate `propagate_data_dir` in ~/.9router (see
    // `legacy_secret_dir` for why explicit dirs are excluded). Runs
    // before propagation/DB open so no loader can mint a fresh
    // secret first. File names only are logged, never values.
    if let Some(legacy_dir) =
        legacy_secret_dir(&data_dir, data_dir_is_default, home_dir().as_deref())
    {
        let report = migrate_legacy_secrets(&legacy_dir, &data_dir);
        if !report.copied.is_empty() {
            eprintln!(
                "openproxy-server: migrated legacy secret file(s) {} from {} to {}",
                report.copied.join(", "),
                legacy_dir.display(),
                data_dir.display()
            );
        }
        for (name, error) in &report.errors {
            eprintln!(
                "openproxy-server: warning: legacy secret {name} not migrated: {error} \
                 (a fresh secret will be generated in the data dir)"
            );
        }
    }
    // Env-based secret/state readers must agree with the flag /
    // default resolution above (see `propagate_data_dir`).
    propagate_data_dir(&data_dir);
    let addr = format!("{host}:{port}");
    let db_path = resolve_db_path(&data_dir);
    let store = match openproxy_db::sqlite_store::SqliteStore::open(&db_path) {
        Ok(store) => std::sync::Arc::new(store),
        Err(e) => {
            eprintln!(
                "openproxy-server: cannot open settings database {}: {}",
                db_path.display(),
                openproxy_core::redact::redact_secrets(&e.to_string())
            );
            std::process::exit(1);
        }
    };
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!(
                "openproxy-server: cannot bind {addr}: {}",
                openproxy_core::redact::redact_secrets(&e.to_string())
            );
            std::process::exit(1);
        }
    };
    // Periodic models.dev catalog auto-sync (staleness-gated;
    // OPENPROXY_CATALOG_AUTO_SYNC=0 disables). Spawned after bind
    // so a bind failure never starts background work; first wake
    // is delayed inside the timer, startup never waits on it.
    openproxy_server::models_extra_routes::spawn_catalog_auto_sync();
    // Warm the version/update check in the background (bounded,
    // single-flight, negative-cached on failure;
    // OPENPROXY_UPDATE_CHECK=0 opts out) so the first dashboard
    // load already knows latestVersion/hasUpdate and can show the
    // update banner without waiting for a reload. Spawned after
    // bind like the catalog sync; startup never waits on it.
    openproxy_server::misc_routes::warm_update_check();
    println!(
        "openproxy-server listening on http://{addr} (webDist: {}, dataDir: {})",
        web_dist.display(),
        data_dir.display()
    );
    // Hardened serve loop (serve.rs): header-read timeout +
    // connection cap; axum::serve leaves hyper's header timeout
    // disabled (no timer) and caps nothing.
    let serve_result = openproxy_server::serve::serve(
        listener,
        openproxy_server::build_router_with_state_and_dir(
            Some(web_dist),
            Some(store),
            Some(data_dir),
        ),
        openproxy_server::serve::ServeConfig::from_env(),
        shutdown_signal(),
    )
    .await;
    // Pooled CDP browsers die with the server, not after it:
    // idle sessions are killed now, leased ones on release.
    openproxy_server::shutdown_browser_pool();
    if let Err(e) = serve_result {
        eprintln!(
            "openproxy-server: serve error: {}",
            openproxy_core::redact::redact_secrets(&e.to_string())
        );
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
    use super::{
        env_data_dir, legacy_secret_dir, migrate_legacy_secrets, parse_args, propagate_data_dir,
    };
    use std::path::{Path, PathBuf};

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_args_accepts_server_flags_and_equals_form() {
        let (host, port, web_dist, data_dir, data_dir_is_default) = parse_args(&argv(&[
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
        // An explicit --data-dir is never legacy-migration eligible.
        assert!(!data_dir_is_default);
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

    /// Unique temp dir removed on drop (no tempfile dependency in
    /// this crate's dev-deps for the binary target).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "openproxy-legacy-secret-{tag}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn join(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    #[test]
    fn legacy_secret_dir_only_for_default_openproxy_dir() {
        let home = Path::new("/home/example");
        // The provably-same-instance case: default ~/.openproxy.
        assert_eq!(
            legacy_secret_dir(&home.join(".openproxy"), true, Some(home)),
            Some(home.join(".9router"))
        );
        // Explicit --data-dir/DATA_DIR (is_default=false): an
        // isolated instance must not inherit legacy secrets, even
        // if it happens to point at ~/.openproxy.
        assert_eq!(
            legacy_secret_dir(&home.join(".openproxy"), false, Some(home)),
            None
        );
        // Default ~/.9router: source == destination, nothing to do.
        assert_eq!(
            legacy_secret_dir(&home.join(".9router"), true, Some(home)),
            None
        );
        // No/relative home: legacy path would be cwd-relative.
        assert_eq!(
            legacy_secret_dir(&home.join(".openproxy"), true, None),
            None
        );
        assert_eq!(
            legacy_secret_dir(Path::new(".openproxy"), true, Some(Path::new("."))),
            None
        );
    }

    #[test]
    fn migrate_legacy_secrets_copies_all_three_with_0600() {
        let root = TempDir::new("copy");
        let legacy = root.join(".9router");
        let data = root.join(".openproxy");
        write(&legacy.join("jwt-secret"), "jwt-value\n");
        write(&legacy.join("machine-id"), "machine-value\n");
        write(&legacy.join("auth/cli-secret"), "cli-value\n");
        #[cfg(unix)]
        {
            // Even a world-readable legacy file lands 0600.
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                legacy.join("jwt-secret"),
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
        }
        std::fs::create_dir_all(&data).unwrap();

        let report = migrate_legacy_secrets(&legacy, &data);
        assert_eq!(report.errors, Vec::new());
        assert_eq!(
            report.copied,
            ["jwt-secret", "machine-id", "auth/cli-secret"]
        );
        for (rel, expected) in [
            ("jwt-secret", "jwt-value\n"),
            ("machine-id", "machine-value\n"),
            ("auth/cli-secret", "cli-value\n"),
        ] {
            assert_eq!(
                std::fs::read_to_string(data.join(rel)).unwrap(),
                expected,
                "{rel}"
            );
            // Source left in place (standalone CLI still reads it).
            assert_eq!(
                std::fs::read_to_string(legacy.join(rel)).unwrap(),
                expected,
                "{rel} source"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(data.join(rel))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(mode, 0o600, "{rel} mode");
            }
        }
        // No temp files left behind.
        let names: Vec<String> = std::fs::read_dir(&data)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|n| !n.contains(".migrate-")), "{names:?}");
    }

    #[test]
    fn migrate_legacy_secrets_never_overwrites_and_is_idempotent() {
        let root = TempDir::new("no-overwrite");
        let legacy = root.join(".9router");
        let data = root.join(".openproxy");
        write(&legacy.join("jwt-secret"), "legacy-jwt");
        write(&legacy.join("machine-id"), "legacy-machine");
        write(&legacy.join("auth/cli-secret"), "legacy-cli");
        // Destination already has its own (rotated/fresh) secrets,
        // including an empty file a loader would regenerate over.
        write(&data.join("jwt-secret"), "current-jwt");
        write(&data.join("machine-id"), "");
        write(&data.join("auth/cli-secret"), "current-cli");

        let report = migrate_legacy_secrets(&legacy, &data);
        assert_eq!(report.copied, Vec::<String>::new());
        assert_eq!(report.errors, Vec::new());
        assert_eq!(
            std::fs::read_to_string(data.join("jwt-secret")).unwrap(),
            "current-jwt"
        );
        assert_eq!(
            std::fs::read_to_string(data.join("machine-id")).unwrap(),
            ""
        );
        assert_eq!(
            std::fs::read_to_string(data.join("auth/cli-secret")).unwrap(),
            "current-cli"
        );

        // Idempotent: a first copy wins over later legacy changes.
        let root = TempDir::new("idempotent");
        let legacy = root.join(".9router");
        let data = root.join(".openproxy");
        write(&legacy.join("jwt-secret"), "first-jwt");
        std::fs::create_dir_all(&data).unwrap();
        assert_eq!(
            migrate_legacy_secrets(&legacy, &data).copied,
            ["jwt-secret"]
        );
        write(&legacy.join("jwt-secret"), "changed-jwt");
        let second = migrate_legacy_secrets(&legacy, &data);
        assert_eq!(second.copied, Vec::<String>::new());
        assert_eq!(second.errors, Vec::new());
        assert_eq!(
            std::fs::read_to_string(data.join("jwt-secret")).unwrap(),
            "first-jwt"
        );
    }

    #[test]
    fn migrate_legacy_secrets_missing_legacy_is_noop() {
        let root = TempDir::new("missing");
        let data = root.join(".openproxy");
        let report = migrate_legacy_secrets(&root.join(".9router"), &data);
        assert_eq!(report.copied, Vec::<String>::new());
        assert_eq!(report.errors, Vec::new());
        // Nothing created in the destination either.
        assert!(!data.exists());
    }

    #[test]
    fn migrate_legacy_secrets_refuses_unusable_sources() {
        let root = TempDir::new("refuse");
        let legacy = root.join(".9router");
        let data = root.join(".openproxy");
        // Empty/whitespace, oversized, and non-UTF-8 sources are
        // not secrets a loader would have accepted; they are
        // reported, not copied.
        write(&legacy.join("jwt-secret"), "  \n");
        write(&legacy.join("machine-id"), &"x".repeat(64 * 1024 + 1));
        std::fs::create_dir_all(legacy.join("auth")).unwrap();
        std::fs::write(legacy.join("auth/cli-secret"), [0xff, 0xfe]).unwrap();
        std::fs::create_dir_all(&data).unwrap();

        let report = migrate_legacy_secrets(&legacy, &data);
        assert_eq!(report.copied, Vec::<String>::new());
        assert_eq!(report.errors.len(), 3, "{report:?}");
        assert!(!data.join("jwt-secret").exists());
        assert!(!data.join("machine-id").exists());
        assert!(!data.join("auth/cli-secret").exists());
    }

    #[cfg(unix)]
    #[test]
    fn migrate_legacy_secrets_refuses_symlinked_source() {
        let root = TempDir::new("symlink");
        let legacy = root.join(".9router");
        let data = root.join(".openproxy");
        let outside = root.join("outside-secret");
        write(&outside, "outside-value");
        std::fs::create_dir_all(&legacy).unwrap();
        std::os::unix::fs::symlink(&outside, legacy.join("jwt-secret")).unwrap();
        std::fs::create_dir_all(&data).unwrap();

        let report = migrate_legacy_secrets(&legacy, &data);
        assert_eq!(report.copied, Vec::<String>::new());
        assert_eq!(report.errors.len(), 1, "{report:?}");
        assert!(!data.join("jwt-secret").exists());
    }
}
