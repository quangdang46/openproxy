//! `openproxy pool deploy *` — deploy relay proxies to serverless hosts.
//!
//! Backed by `POST /api/proxy-pools/{vercel,deno,netlify,cloudflare}-deploy`
//! (`src/server/api/mitm_config.rs`). Each call makes the *server* deploy a
//! small relay worker to the provider and register the resulting URL as a
//! new `ProxyPool` of the matching `type`; the CLI only supplies credentials
//! and optional naming. Provider tokens are passed as flags — never logged,
//! never written to the DB by the CLI.
//!
//! Deploys can take minutes (the server polls the provider until READY), so
//! these calls use a 5-minute client timeout rather than the default 60s.

use std::time::Duration;

use clap::Subcommand;
use serde_json::{json, Value};

use crate::cli::config::ResolvedConfig;
use crate::cli::output::{emit_robot, humanln, OutputCtx};
use crate::cli::runtime::{require_runtime, rt_error_to_exit, Runtime};

/// Deploy calls poll upstream providers server-side for up to ~2 minutes;
/// give the HTTP client headroom beyond that.
const DEPLOY_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Subcommand)]
pub enum DeployCmd {
    /// Deploy a relay to Vercel (`POST /api/proxy-pools/vercel-deploy`).
    Vercel {
        /// Vercel API token.
        #[arg(long, hide_env_values = true)]
        token: String,
        /// Vercel project name (default: server-generated `relay-<ts>`).
        #[arg(long)]
        project_name: Option<String>,
    },
    /// Deploy a relay to Deno Deploy (`POST /api/proxy-pools/deno-deploy`).
    Deno {
        /// Deno Deploy access token.
        #[arg(long, hide_env_values = true)]
        token: String,
        /// Deno Deploy organization slug used in the `*.deno.net` URL.
        #[arg(long)]
        org: Option<String>,
        /// Project name (default: server-generated `relay-<ts>`).
        #[arg(long)]
        project_name: Option<String>,
    },
    /// Deploy a relay to Netlify (`POST /api/proxy-pools/netlify-deploy`).
    Netlify {
        /// Netlify personal access token.
        #[arg(long, hide_env_values = true)]
        token: String,
        /// Project name recorded on the pool (default: server-generated).
        #[arg(long)]
        project_name: Option<String>,
        /// Netlify site name (default: server-generated `relay-<ts>`).
        #[arg(long)]
        site_name: Option<String>,
    },
    /// Deploy a relay Worker to Cloudflare
    /// (`POST /api/proxy-pools/cloudflare-deploy`).
    Cloudflare {
        /// Cloudflare account ID.
        #[arg(long)]
        account_id: String,
        /// Cloudflare API token with Workers edit permission.
        #[arg(long, hide_env_values = true)]
        api_token: String,
        /// Worker/project name (default: server-generated `relay-<ts>`).
        #[arg(long)]
        project_name: Option<String>,
    },
}

pub async fn run(cmd: DeployCmd, cfg: &ResolvedConfig, ctx: OutputCtx) -> anyhow::Result<i32> {
    let rt = match require_runtime(cfg).await {
        Ok(rt) => rt,
        Err(e) => return rt_error_to_exit(ctx, e),
    };
    match cmd {
        DeployCmd::Vercel {
            token,
            project_name,
        } => {
            let mut body = json!({ "vercelToken": token });
            if let Some(name) = project_name {
                body["projectName"] = json!(name);
            }
            deploy(&rt, ctx, "vercel", "/api/proxy-pools/vercel-deploy", &body).await
        }
        DeployCmd::Deno {
            token,
            org,
            project_name,
        } => {
            let mut body = json!({ "denoToken": token });
            if let Some(org) = org {
                body["orgDomain"] = json!(org);
            }
            if let Some(name) = project_name {
                body["projectName"] = json!(name);
            }
            deploy(&rt, ctx, "deno", "/api/proxy-pools/deno-deploy", &body).await
        }
        DeployCmd::Netlify {
            token,
            project_name,
            site_name,
        } => {
            let mut body = json!({ "netlifyToken": token });
            if let Some(name) = project_name {
                body["projectName"] = json!(name);
            }
            if let Some(site) = site_name {
                body["siteName"] = json!(site);
            }
            deploy(
                &rt,
                ctx,
                "netlify",
                "/api/proxy-pools/netlify-deploy",
                &body,
            )
            .await
        }
        DeployCmd::Cloudflare {
            account_id,
            api_token,
            project_name,
        } => {
            let mut body = json!({
                "cloudflareAccountId": account_id,
                "cloudflareApiToken": api_token,
            });
            if let Some(name) = project_name {
                body["projectName"] = json!(name);
            }
            deploy(
                &rt,
                ctx,
                "cloudflare",
                "/api/proxy-pools/cloudflare-deploy",
                &body,
            )
            .await
        }
    }
}

async fn deploy(
    rt: &Runtime,
    ctx: OutputCtx,
    provider: &str,
    path: &str,
    body: &Value,
) -> anyhow::Result<i32> {
    match rt.post_json_with_timeout(path, body, DEPLOY_TIMEOUT).await {
        Ok(payload) => {
            if ctx.is_robot() {
                emit_robot(
                    "openproxy.v1.pool.deploy",
                    json!({
                        "provider": provider,
                        "deployUrl": payload.get("deployUrl").cloned().unwrap_or(Value::Null),
                        "proxyPool": payload.get("proxyPool").cloned().unwrap_or(Value::Null),
                    }),
                )?;
            } else {
                let deploy_url = payload
                    .get("deployUrl")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let pool_name = payload
                    .get("proxyPool")
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                humanln(
                    ctx,
                    format!("deployed {provider} relay: pool '{pool_name}' -> {deploy_url}"),
                );
            }
            Ok(0)
        }
        Err(e) => {
            // Deploy endpoints return plain {"error": "..."} bodies on
            // failure; rt_error_to_exit surfaces the HTTP status + message.
            // Never echo the request body — it carries provider tokens.
            rt_error_to_exit(ctx, e)
        }
    }
}
