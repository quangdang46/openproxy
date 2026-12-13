#![forbid(unsafe_code)]

//! Persistent account-failure locks / cooldowns.
//!
//! Oracle state: flat `modelLock_<model>` / `modelLock___all` expiry
//! fields plus `rateLimitedUntil` / `backoffLevel` on the connection
//! record (`open-sse/services/accountFallback.js:87-135`), written
//! through the connection JSON blob. That survives restart only as
//! long as every writer remembers to patch the blob, and selection
//! code has to re-scan JSON per connection.
//!
//! This module gives locks a real table (`accountLocks`, created in
//! `SqliteStore::ensure_tables`) with typed read/write on
//! [`crate::sqlite_store::SqliteStore`], a one-time backfill
//! migration from the legacy flat fields, and timestamp parsing for
//! the legacy ISO/numeric forms so gateway selection can merge both
//! sources during transition. Locks are keyed by
//! `(connectionId, model)`; model `__all` is the account-level lock.

use serde_json::Value;

/// Model key for an account-level (all-models) lock.
pub const ACCOUNT_LOCK_ALL: &str = "__all";

/// One persisted lock row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountLock {
    pub connection_id: String,
    pub provider: String,
    /// Model id, or [`ACCOUNT_LOCK_ALL`].
    pub model: String,
    /// Expiry, epoch milliseconds.
    pub locked_until_ms: i64,
    pub backoff_level: i64,
    pub reason: Option<String>,
    pub updated_at_ms: i64,
}

impl AccountLock {
    pub fn is_active(&self, now_ms: i64) -> bool {
        self.locked_until_ms > now_ms
    }
}

/// DDL for the lock table (also inlined in `ensure_tables` batch).
pub const ACCOUNT_LOCKS_DDL: &str = "CREATE TABLE IF NOT EXISTS accountLocks (\
    connectionId TEXT NOT NULL, provider TEXT NOT NULL DEFAULT '', \
    model TEXT NOT NULL DEFAULT '__all', lockedUntilMs INTEGER NOT NULL, \
    backoffLevel INTEGER NOT NULL DEFAULT 0, reason TEXT, \
    updatedAtMs INTEGER NOT NULL, PRIMARY KEY (connectionId, model)); \
    CREATE INDEX IF NOT EXISTS idx_al_until ON accountLocks(lockedUntilMs); \
    CREATE INDEX IF NOT EXISTS idx_al_provider ON accountLocks(provider);";

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse a legacy lock timestamp: epoch ms (number or numeric
/// string), epoch seconds (< 1e12), or ISO-8601
/// (`2026-12-12T00:20:00.000Z`, offsets allowed). `None` for
/// null/falsy/unparseable — an unreadable lock must not lock.
pub fn parse_lock_timestamp_ms(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => {
            let x = n.as_f64()?;
            if !x.is_finite() || x <= 0.0 {
                return None;
            }
            Some(if x < 1e12 {
                (x * 1000.0) as i64
            } else {
                x as i64
            })
        }
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                return None;
            }
            if let Ok(x) = s.parse::<f64>() {
                if x <= 0.0 || !x.is_finite() {
                    return None;
                }
                return Some(if x < 1e12 {
                    (x * 1000.0) as i64
                } else {
                    x as i64
                });
            }
            parse_iso_ms(s)
        }
        _ => None,
    }
}

fn parse_iso_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if s.len() < 19 || b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') {
        return None;
    }
    let num = |a: usize, z: usize| -> Option<i64> { s.get(a..z)?.parse().ok() };
    let (y, mo, d) = (num(0, 4)?, num(5, 7)? as u32, num(8, 10)? as u32);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    if !matches!(b.get(10), Some(b'T') | Some(b' ')) {
        return None;
    }
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut idx = 19;
    let mut ms = 0i64;
    if b.get(idx) == Some(&b'.') {
        let start = idx + 1;
        let mut end = start;
        while b.get(end).is_some_and(|c| c.is_ascii_digit()) {
            end += 1;
        }
        if end == start {
            return None;
        }
        ms = format!("{:0<3}", &s[start..end]).get(..3)?.parse().ok()?;
        idx = end;
    }
    let naive =
        days_from_civil(y, mo, d) * 86_400_000 + h * 3_600_000 + mi * 60_000 + sec * 1000 + ms;
    let rest = s.get(idx..).unwrap_or("");
    if rest.is_empty() || rest == "Z" || rest == "z" {
        // Legacy writers emit Z; naive is read as UTC here (the
        // flat fields were always `toISOString()` output).
        return Some(naive);
    }
    let (sign, digits) = rest.split_at_checked(1)?;
    if sign != "+" && sign != "-" {
        return None;
    }
    let digits: String = digits.chars().filter(|c| *c != ':').collect();
    if digits.len() != 4 {
        return None;
    }
    let oh: i64 = digits[..2].parse().ok()?;
    let om: i64 = digits[2..].parse().ok()?;
    let off = (oh * 60 + om) * 60_000;
    Some(if sign == "+" {
        naive - off
    } else {
        naive + off
    })
}

/// Extract legacy locks from a stored connection record: every
/// `modelLock_<model>` field (empty/`__all` suffix = account-level)
/// plus `rateLimitedUntil` / `unavailableUntil` as account-level,
/// with `backoffLevel`. Expired entries are kept (callers filter by
/// `now`); unparseable entries are dropped.
pub fn legacy_locks_from_connection(conn: &Value, now_ms: i64) -> Vec<AccountLock> {
    let Some(obj) = conn.as_object() else {
        return Vec::new();
    };
    let connection_id = obj
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if connection_id.is_empty() {
        return Vec::new();
    }
    let provider = obj
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let backoff_level = obj.get("backoffLevel").and_then(Value::as_i64).unwrap_or(0);
    let mut out: Vec<AccountLock> = Vec::new();
    let mut push = |model: &str, until: i64| {
        let model = if model.is_empty() {
            ACCOUNT_LOCK_ALL
        } else {
            model
        };
        if let Some(existing) = out.iter_mut().find(|l| l.model == model) {
            existing.locked_until_ms = existing.locked_until_ms.max(until);
            return;
        }
        out.push(AccountLock {
            connection_id: connection_id.clone(),
            provider: provider.clone(),
            model: model.to_string(),
            locked_until_ms: until,
            backoff_level,
            reason: Some("legacy-backfill".to_string()),
            updated_at_ms: now_ms,
        });
    };
    for (key, value) in obj {
        if let Some(model) = key.strip_prefix("modelLock_")
            && let Some(until) = parse_lock_timestamp_ms(value)
        {
            push(model, until);
        }
    }
    for key in ["rateLimitedUntil", "unavailableUntil"] {
        if let Some(until) = obj.get(key).and_then(parse_lock_timestamp_ms) {
            push(ACCOUNT_LOCK_ALL, until);
        }
    }
    out
}

/// The lock governing `(connection, model)` at `now_ms` from a lock
/// slice: an active model-specific lock or account-level lock,
/// latest expiry winning. `None` when the account is selectable.
pub fn governing_lock<'a>(
    locks: &'a [AccountLock],
    connection_id: &str,
    model: Option<&str>,
    now_ms: i64,
) -> Option<&'a AccountLock> {
    locks
        .iter()
        .filter(|l| {
            l.connection_id == connection_id
                && l.is_active(now_ms)
                && (l.model == ACCOUNT_LOCK_ALL || model.is_some_and(|m| l.model == m))
        })
        .max_by_key(|l| l.locked_until_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_legacy_timestamps() {
        assert_eq!(
            parse_lock_timestamp_ms(&json!("1970-01-01T00:20:00.000Z")),
            Some(1_200_000)
        );
        assert_eq!(
            parse_lock_timestamp_ms(&json!("1970-01-01T01:20:00+01:00")),
            Some(1_200_000)
        );
        assert_eq!(
            parse_lock_timestamp_ms(&json!(1_200_000_000_000i64)),
            Some(1_200_000_000_000)
        );
        assert_eq!(
            parse_lock_timestamp_ms(&json!(1_200_000)),
            Some(1_200_000_000)
        );
        assert_eq!(
            parse_lock_timestamp_ms(&json!("1200000000000")),
            Some(1_200_000_000_000)
        );
        for bad in [
            json!(null),
            json!(0),
            json!(""),
            json!("soon"),
            json!({}),
            json!(true),
        ] {
            assert_eq!(parse_lock_timestamp_ms(&bad), None, "{bad}");
        }
    }

    #[test]
    fn legacy_extraction_merges_sources() {
        let conn = json!({
            "id": "c1", "provider": "claude", "backoffLevel": 3,
            "modelLock_cc/sonnet": "1970-01-01T00:20:00.000Z",
            "modelLock___all": "1970-01-01T00:10:00.000Z",
            "rateLimitedUntil": "1970-01-01T00:30:00.000Z",
            "modelLock_broken": "not-a-date",
            "modelLock_null": null
        });
        let locks = legacy_locks_from_connection(&conn, 999);
        assert_eq!(locks.len(), 2);
        let all = locks.iter().find(|l| l.model == "__all").unwrap();
        assert_eq!(all.locked_until_ms, 1_800_000); // max of the two
        assert_eq!(all.backoff_level, 3);
        let specific = locks.iter().find(|l| l.model == "cc/sonnet").unwrap();
        assert_eq!(specific.locked_until_ms, 1_200_000);
        assert!(legacy_locks_from_connection(&json!({"provider": "x"}), 0).is_empty());
    }
}
