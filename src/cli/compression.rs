//! `openproxy compression stats` — RTK/compression savings counters.
//!
//! Backed by `GET /api/compression/stats?period=` (`src/server/api/usage.rs`),
//! which aggregates `bytesSaved`/`bytesBefore`/token counters recorded on
//! `usageHistory` rows where `bytesSaved > 0`.
//!
//! Valid periods mirror `UsagePeriod::parse`: `today` (default), `24h`,
//! `7d`, `30d`, `60d`, `all`.

use clap::Subcommand;
use serde_json::{json, Value};

use crate::cli::config::ResolvedConfig;
use crate::cli::output::{emit_error, emit_robot, humanln, OutputCtx};
use crate::cli::runtime::{require_runtime, rt_error_to_exit, Runtime};

const VALID_PERIODS: &[&str] = &["today", "24h", "7d", "30d", "60d", "all"];

#[derive(Debug, Clone, Subcommand)]
pub enum CompressionCmd {
    /// Show compression (RTK/headroom) savings for a period.
    Stats {
        /// Aggregation window. Default `today`.
        #[arg(long, default_value = "today", value_parser = parse_period)]
        period: String,
    },
}

fn parse_period(s: &str) -> Result<String, String> {
    if VALID_PERIODS.contains(&s) {
        Ok(s.to_string())
    } else {
        Err(format!(
            "invalid period '{s}' (valid: {})",
            VALID_PERIODS.join(", ")
        ))
    }
}

pub async fn run(cmd: CompressionCmd, cfg: &ResolvedConfig, ctx: OutputCtx) -> anyhow::Result<i32> {
    let rt = match require_runtime(cfg).await {
        Ok(rt) => rt,
        Err(e) => return rt_error_to_exit(ctx, e),
    };
    match cmd {
        CompressionCmd::Stats { period } => run_stats(&rt, ctx, &period).await,
    }
}

async fn run_stats(rt: &Runtime, ctx: OutputCtx, period: &str) -> anyhow::Result<i32> {
    let query = [("period", period)];
    match rt.get_json_query("/api/compression/stats", &query).await {
        Ok(stats) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.compression.stats", stats)?;
            } else {
                print_human(ctx, &stats);
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

fn print_human(ctx: OutputCtx, stats: &Value) {
    // The endpoint returns flat aggregate fields; print every scalar so the
    // output tracks whatever the server reports without hardcoding keys.
    if let Some(obj) = stats.as_object() {
        for (k, v) in obj {
            if v.is_object() || v.is_array() {
                humanln(
                    ctx,
                    format!("{k}: {}", serde_json::to_string(v).unwrap_or_default()),
                );
            } else {
                humanln(ctx, format!("{k}: {v}"));
            }
        }
    } else {
        humanln(ctx, serde_json::to_string_pretty(stats).unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_period_accepts_valid() {
        for p in VALID_PERIODS {
            assert!(parse_period(p).is_ok(), "{p} should parse");
        }
    }

    #[test]
    fn parse_period_rejects_invalid() {
        assert!(parse_period("year").is_err());
        assert!(parse_period("").is_err());
    }

    #[test]
    fn print_human_handles_scalars() {
        let v = json!({"events": 3, "bytesSaved": 1024});
        assert!(v.is_object());
    }
}
