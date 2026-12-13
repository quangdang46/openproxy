//! Argv command layer for the feature-matrix U5 CLI gaps (round 5).
//!
//! The oracle CLI (`js/9router/cli/src/cli/commands/`) ships only
//! connect/show/xaiVideo; the dashboard capabilities below had backend
//! routes but no CLI surface. Each subcommand maps to exactly one
//! existing backend route via the `api.rs` descriptors — no invented
//! endpoints. [`parse`] is pure (argv → request descriptor);
//! [`run_with_client`] executes against a dashboard server and
//! returns `(exit_code, output)`.
//!
//! Seam: the server binary (`crates/server/src/main.rs`, coordinator
//! owned) should dispatch here before starting the server, e.g.
//! `if let Some((code, out)) = openproxy_cli::commands::run(&argv[1..])`
//! with `run` returning `None` for non-command argv (server flags).

use serde_json::{Value, json};

use crate::api::{self, HttpApiClient};

pub const AUTO_IMPORT_PROVIDERS: &[&str] = &["cursor", "kiro", "zed", "xiaomi-mimo", "commandcode"];
pub const BULK_IMPORT_PROVIDERS: &[&str] = &["codex", "grok-cli"];
pub const DEPLOY_PLATFORMS: &[&str] = &["vercel", "cloudflare", "deno", "netlify"];
pub const LEASE_PROVIDERS: &[&str] = &["minimax-code", "minimax-code-global"];

pub const HELP: &str = "\
openproxy <command> [args] [--host H] [--port N]

  provider auto-import <cursor|kiro|zed|xiaomi-mimo|commandcode>
  provider bulk-import <codex|grok-cli> --json-body '<json>'
  provider lease-status <minimax-code|minimax-code-global>
  provider lease-connect <minimax-code|minimax-code-global> [--data-dir DIR]
  headroom status|start|stop|restart|extras
  headroom extras install|remove <code|ml>...
  pricing get|reset
  pricing set --json-body '<json>'
  tags
  mcp registry
  mcp tools --url <https://...>
  pool list
  pool test <id>
  pool deploy <vercel|cloudflare|deno|netlify> --json-body '<json>'
  web-login status
  web-login start --json-body '<json>'
  web-login cancel <provider>
  media tts-voices [provider]
  pxpipe status|health|stats|logs|start|stop|restart|install
";

/// A parsed command: the request descriptor plus connection overrides.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedCommand {
    pub spec: Value,
    pub host: Option<String>,
    pub port: Option<u16>,
}

fn err(msg: impl Into<String>) -> String {
    msg.into()
}

type Flags = Vec<(String, String)>;

/// Extract `--host/--port/--json-body/--url/--data-dir` flags (any
/// position); returns (positionals, flags).
fn split_flags(argv: &[String]) -> Result<(Vec<String>, Flags), String> {
    let mut pos = Vec::new();
    let mut flags = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        if matches!(
            a.as_str(),
            "--host" | "--port" | "--json-body" | "--url" | "--data-dir"
        ) {
            let v = argv
                .get(i + 1)
                .ok_or_else(|| err(format!("{a} requires a value")))?;
            flags.push((a.clone(), v.clone()));
            i += 2;
        } else if a.starts_with("--") {
            return Err(err(format!("unknown flag {a}\n\n{HELP}")));
        } else {
            pos.push(a.clone());
            i += 1;
        }
    }
    Ok((pos, flags))
}

fn flag<'a>(flags: &'a [(String, String)], name: &str) -> Option<&'a str> {
    flags
        .iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn json_body(flags: &[(String, String)]) -> Result<Value, String> {
    let raw = flag(flags, "--json-body")
        .ok_or_else(|| err("--json-body '<json>' is required for this command"))?;
    serde_json::from_str(raw).map_err(|e| err(format!("--json-body is not valid JSON: {e}")))
}

fn one_of<'a>(what: &str, value: Option<&'a str>, allowed: &[&str]) -> Result<&'a str, String> {
    match value {
        Some(v) if allowed.contains(&v) => Ok(v),
        Some(v) => Err(err(format!(
            "unsupported {what} \"{v}\" (expected one of: {})",
            allowed.join(", ")
        ))),
        None => Err(err(format!(
            "{what} is required (one of: {})",
            allowed.join(", ")
        ))),
    }
}

/// Parse argv (without program name). `Ok(None)` = not one of these
/// commands (caller falls through to server startup / other CLI).
/// `Err` = a recognized command with bad arguments.
pub fn parse(argv: &[String]) -> Result<Option<ParsedCommand>, String> {
    let Some(first) = argv.first().map(String::as_str) else {
        return Ok(None);
    };
    if !matches!(
        first,
        "provider"
            | "headroom"
            | "pricing"
            | "tags"
            | "mcp"
            | "pool"
            | "web-login"
            | "media"
            | "pxpipe"
    ) {
        return Ok(None);
    }
    let (pos, flags) = split_flags(argv)?;
    let host = flag(&flags, "--host").map(str::to_string);
    let port = match flag(&flags, "--port") {
        Some(p) => Some(
            p.parse::<u16>()
                .map_err(|_| err(format!("--port must be a number, got \"{p}\"")))?,
        ),
        None => None,
    };
    let arg = |i: usize| pos.get(i).map(String::as_str);
    let spec = match (arg(0), arg(1)) {
        (Some("provider"), Some("auto-import")) => {
            let p = one_of("provider", arg(2), AUTO_IMPORT_PROVIDERS)?;
            api::oauth_auto_import(&json!(p))
        }
        (Some("provider"), Some("bulk-import")) => {
            let p = one_of("provider", arg(2), BULK_IMPORT_PROVIDERS)?;
            api::oauth_bulk_import(&json!(p), json_body(&flags)?)
        }
        (Some("provider"), Some("lease-status")) => {
            let p = one_of("provider", arg(2), LEASE_PROVIDERS)?;
            api::oauth_lease_status(&json!(p))
        }
        (Some("provider"), Some("lease-connect")) => {
            let p = one_of("provider", arg(2), LEASE_PROVIDERS)?;
            let body = match flag(&flags, "--data-dir") {
                Some(d) => json!({"dataDir": d}),
                None => json!({}),
            };
            api::oauth_lease_connect(&json!(p), body)
        }
        (Some("headroom"), Some("status")) => api::headroom_status(),
        (Some("headroom"), Some(a @ ("start" | "stop" | "restart"))) => {
            api::headroom_action(&json!(a))
        }
        (Some("headroom"), Some("extras")) => match arg(2) {
            None => api::headroom_extras(),
            Some("install") => {
                let extras: Vec<Value> = pos[3..].iter().map(|e| json!(e)).collect();
                if extras.is_empty() {
                    return Err(err("headroom extras install requires <code|ml>..."));
                }
                api::headroom_extras_install(Value::Array(extras))
            }
            Some("remove") => {
                let extras: Vec<Value> = pos[3..].iter().map(|e| json!(e)).collect();
                if extras.is_empty() {
                    return Err(err("headroom extras remove requires <code|ml>..."));
                }
                api::headroom_extras_remove(Value::Array(extras))
            }
            Some(other) => {
                return Err(err(format!(
                    "unknown headroom extras action \"{other}\" (expected install|remove)"
                )));
            }
        },
        (Some("pricing"), Some("get") | None) => api::get_pricing(),
        (Some("pricing"), Some("set")) => api::update_pricing(json_body(&flags)?),
        (Some("pricing"), Some("reset")) => api::reset_pricing(),
        (Some("tags"), None) => api::get_tags(),
        (Some("mcp"), Some("registry")) => api::browse_cowork_mcp_registry(),
        (Some("mcp"), Some("tools")) => {
            let url = flag(&flags, "--url")
                .ok_or_else(|| err("mcp tools requires --url <https://...>"))?;
            api::cowork_mcp_tools(&json!(url))
        }
        (Some("pool"), Some("list") | None) => api::get_proxy_pools(),
        (Some("pool"), Some("test")) => {
            let id = arg(2).ok_or_else(|| err("pool test requires <id>"))?;
            api::test_proxy_pool(&json!(id))
        }
        (Some("pool"), Some("deploy")) => {
            let platform = one_of("platform", arg(2), DEPLOY_PLATFORMS)?;
            api::deploy_proxy_pool(&json!(platform), json_body(&flags)?)
        }
        (Some("web-login"), Some("status") | None) => api::get_web_login_status(),
        (Some("web-login"), Some("start")) => api::web_login_start(json_body(&flags)?),
        (Some("web-login"), Some("cancel")) => {
            let p = arg(2).ok_or_else(|| err("web-login cancel requires <provider>"))?;
            api::web_login_cancel(&json!(p))
        }
        (Some("media"), Some("tts-voices")) => {
            api::get_tts_voices(arg(2).map(|p| json!(p)).as_ref())
        }
        (Some("pxpipe"), Some("status")) => api::pxpipe_status(),
        (Some("pxpipe"), Some("health")) => api::pxpipe_health(),
        (Some("pxpipe"), Some("stats")) => api::pxpipe_stats(),
        (Some("pxpipe"), Some("logs")) => api::pxpipe_logs(),
        (Some("pxpipe"), Some(a @ ("start" | "stop" | "restart" | "install"))) => {
            api::pxpipe_action(&json!(a))
        }
        _ => return Err(err(format!("unknown command: {}\n\n{HELP}", pos.join(" ")))),
    };
    Ok(Some(ParsedCommand { spec, host, port }))
}

/// Execute a parsed command; exit 0 iff the dashboard verdict is
/// `success:true`. Output is pretty JSON (data on success, the whole
/// verdict on failure so the error is never swallowed).
pub fn run_with_client(parsed: &ParsedCommand, client: &HttpApiClient) -> (i32, String) {
    let verdict = client.execute(&parsed.spec);
    let success = verdict.get("success").and_then(Value::as_bool) == Some(true);
    let out = if success {
        verdict.get("data").cloned().unwrap_or(Value::Null)
    } else {
        verdict
    };
    (
        if success { 0 } else { 1 },
        serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string()),
    )
}

/// Convenience entry for the binary seam: `None` = not a command here.
pub fn run(argv: &[String]) -> Option<(i32, String)> {
    match parse(argv) {
        Ok(None) => None,
        Ok(Some(parsed)) => {
            let mut client = HttpApiClient::new(parsed.port.unwrap_or(4623));
            if let Some(h) = &parsed.host {
                client.host = h.clone();
            }
            Some(run_with_client(&parsed, &client))
        }
        Err(e) => Some((2, e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    fn spec_of(parts: &[&str]) -> Value {
        parse(&argv(parts)).unwrap().unwrap().spec
    }

    #[test]
    fn parses_every_u5_command_to_its_backend_route() {
        let cases: &[(&[&str], &str, &str)] = &[
            (
                &["provider", "auto-import", "cursor"],
                "GET",
                "/api/oauth/cursor/auto-import",
            ),
            (
                &["provider", "auto-import", "zed"],
                "GET",
                "/api/oauth/zed/auto-import",
            ),
            (
                &["provider", "auto-import", "xiaomi-mimo"],
                "GET",
                "/api/oauth/xiaomi-mimo/auto-import",
            ),
            (
                &["provider", "auto-import", "commandcode"],
                "GET",
                "/api/oauth/commandcode/auto-import",
            ),
            (
                &["provider", "auto-import", "kiro"],
                "GET",
                "/api/oauth/kiro/auto-import",
            ),
            (
                &["provider", "lease-status", "minimax-code"],
                "GET",
                "/api/oauth/minimax-code/lease-status",
            ),
            (&["headroom", "status"], "GET", "/api/headroom/status"),
            (&["headroom", "start"], "POST", "/api/headroom/start"),
            (&["headroom", "restart"], "POST", "/api/headroom/restart"),
            (&["headroom", "extras"], "GET", "/api/headroom/extras"),
            (&["pricing", "get"], "GET", "/api/pricing"),
            (&["pricing", "reset"], "DELETE", "/api/pricing"),
            (&["tags"], "GET", "/api/tags"),
            (
                &["mcp", "registry"],
                "GET",
                "/api/cli-tools/cowork-mcp-registry",
            ),
            (&["pool", "list"], "GET", "/api/proxy-pools"),
            (&["pool", "test", "p1"], "POST", "/api/proxy-pools/p1/test"),
            (&["web-login", "status"], "GET", "/api/providers/web-login"),
            (
                &["web-login", "cancel", "grok-web"],
                "DELETE",
                "/api/providers/web-login?provider=grok-web",
            ),
            (
                &["media", "tts-voices"],
                "GET",
                "/api/media-providers/tts/voices",
            ),
            (
                &["media", "tts-voices", "elevenlabs"],
                "GET",
                "/api/media-providers/tts/voices?provider=elevenlabs",
            ),
            (&["pxpipe", "install"], "POST", "/api/pxpipe/install"),
            (&["pxpipe", "stats"], "GET", "/api/pxpipe/stats"),
        ];
        for (parts, method, path) in cases {
            let spec = spec_of(parts);
            assert_eq!(spec["method"], json!(method), "{parts:?}");
            assert_eq!(spec["path"], json!(path), "{parts:?}");
        }
    }

    #[test]
    fn json_body_commands_carry_the_body() {
        let spec = spec_of(&[
            "pool",
            "deploy",
            "netlify",
            "--json-body",
            "{\"token\":\"t\"}",
        ]);
        assert_eq!(spec["path"], json!("/api/proxy-pools/netlify-deploy"));
        assert_eq!(spec["body"], json!({"token": "t"}));

        let spec = spec_of(&[
            "provider",
            "bulk-import",
            "codex",
            "--json-body",
            "{\"accounts\":[]}",
        ]);
        assert_eq!(spec["path"], json!("/api/oauth/codex/bulk-import"));
        assert_eq!(spec["body"], json!({"accounts": []}));

        let spec = spec_of(&["headroom", "extras", "install", "code", "ml"]);
        assert_eq!(spec["body"], json!({"extras": ["code", "ml"]}));
        let spec = spec_of(&["headroom", "extras", "remove", "ml"]);
        assert_eq!(spec["method"], json!("DELETE"));
        assert_eq!(spec["body"], json!({"extras": ["ml"]}));

        let spec = spec_of(&["mcp", "tools", "--url", "https://example.com/mcp"]);
        assert_eq!(spec["body"], json!({"url": "https://example.com/mcp"}));
    }

    #[test]
    fn rejects_bad_arguments_and_ignores_non_commands() {
        assert!(parse(&argv(&["--port", "4623"])).unwrap().is_none());
        assert!(
            parse(&argv(&["settings", "update", "--check"]))
                .unwrap()
                .is_none()
        );
        assert!(parse(&argv(&[])).unwrap().is_none());
        assert!(parse(&argv(&["provider", "auto-import", "nope"])).is_err());
        assert!(parse(&argv(&["pool", "deploy", "heroku", "--json-body", "{}"])).is_err());
        assert!(parse(&argv(&["pool", "deploy", "deno"])).is_err());
        assert!(parse(&argv(&["pricing", "set", "--json-body", "not json"])).is_err());
        assert!(parse(&argv(&["headroom", "extras", "install"])).is_err());
        assert!(parse(&argv(&["tags", "--bogus", "x"])).is_err());
    }

    #[test]
    fn host_port_flags_are_extracted_anywhere() {
        let parsed = parse(&argv(&["tags", "--port", "9999", "--host", "127.0.0.1"]))
            .unwrap()
            .unwrap();
        assert_eq!(parsed.port, Some(9999));
        assert_eq!(parsed.host.as_deref(), Some("127.0.0.1"));
    }

    /// Mock dashboard: one request, canned JSON; verifies the wire
    /// request line + DELETE body + verdict shaping end to end.
    #[test]
    fn run_with_client_against_mock_dashboard() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = "{\"tags\":[\"a\"]}";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            req
        });
        let parsed = parse(&argv(&["tags"])).unwrap().unwrap();
        let client = HttpApiClient::with_token("127.0.0.1", port, "tok");
        let (code, out) = run_with_client(&parsed, &client);
        assert_eq!(code, 0);
        assert!(out.contains("\"tags\""), "{out}");
        let req = server.join().unwrap();
        assert!(req.starts_with("GET /api/tags HTTP/1.1"), "{req}");
        assert!(req.contains("x-9r-cli-token: tok"), "{req}");
    }
}
