//! Rate limits and quotas: what platforms report about them, and a record of it in
//! `~/.girdle/usage.json`.
//!
//! No platform offers a common "how much is left" API, so Girdle collects what it can:
//!
//! - When a request is refused with HTTP 429 (or a quota error), the platform is marked
//!   limited until the time it gives (a `Retry-After` header, OpenRouter's
//!   `X-RateLimit-Reset` in the error body, Gemini's `retryDelay`), or a best guess.
//! - Some platforms (Groq, Cerebras) send the requests left and when they reset with every
//!   reply, in `x-ratelimit-*` headers.
//!
//! The model picker shows both, so a platform that has run out is easy to spot and skip.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};

/// Seconds since the Unix epoch.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Requests left, as a platform reported them with a reply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateSnapshot {
    pub remaining: Option<u64>,
    pub limit: Option<u64>,
    /// Seconds until the count resets.
    pub reset_secs: Option<u64>,
}

impl RateSnapshot {
    /// Reads `x-ratelimit-*` headers. Daily counters (Cerebras's `-day` headers) win over
    /// shorter ones. Returns `None` when there are none.
    pub fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let get = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
        let first = |names: &[&str]| names.iter().find_map(|name| get(name));
        let remaining = first(&[
            "x-ratelimit-remaining-requests-day",
            "x-ratelimit-remaining-requests",
            "x-ratelimit-remaining",
        ])
        .and_then(|v| v.trim().parse().ok());
        let limit = first(&[
            "x-ratelimit-limit-requests-day",
            "x-ratelimit-limit-requests",
            "x-ratelimit-limit",
        ])
        .and_then(|v| v.trim().parse().ok());
        let reset_secs = first(&[
            "x-ratelimit-reset-requests-day",
            "x-ratelimit-reset-requests",
        ])
        .and_then(parse_duration_secs);
        let snapshot = RateSnapshot {
            remaining,
            limit,
            reset_secs,
        };
        (snapshot != RateSnapshot::default()).then_some(snapshot)
    }
}

/// Parses a duration such as `34s`, `2m59.56s`, `1h2m`, `250ms` or a bare number of
/// seconds, rounding up to whole seconds.
pub fn parse_duration_secs(text: &str) -> Option<u64> {
    let text = text.trim().trim_matches('"');
    if text.is_empty() {
        return None;
    }
    if let Ok(secs) = text.parse::<f64>() {
        return (secs >= 0.0).then(|| secs.ceil() as u64);
    }
    let mut total = 0.0;
    let mut number = String::new();
    let mut chars = text.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() || c == '.' {
            number.push(c);
            continue;
        }
        let value: f64 = number.parse().ok()?;
        number.clear();
        let unit = match c {
            'h' => 3600.0,
            'm' if chars.peek() == Some(&'s') => {
                chars.next();
                0.001
            }
            'm' => 60.0,
            's' => 1.0,
            _ => return None,
        };
        total += value * unit;
        any = true;
    }
    if !number.is_empty() {
        return None; // a number without a unit after other parts
    }
    any.then(|| total.ceil() as u64)
}

/// How long to wait after a 429, from the response's headers and body, in seconds.
pub fn retry_after_secs(headers: Option<&HeaderMap>, body: &str, now: u64) -> Option<u64> {
    let header = |name: &str| {
        headers
            .and_then(|h| h.get(name))
            .and_then(|value| value.to_str().ok())
    };
    if let Some(secs) = header("retry-after").and_then(parse_duration_secs) {
        return Some(secs);
    }
    // OpenRouter copies the upstream headers into the error body; the reset is in ms.
    if let Some(reset_ms) =
        value_after(body, "X-RateLimit-Reset").and_then(|v| v.parse::<u64>().ok())
    {
        let reset = if reset_ms > 10_000_000_000 {
            reset_ms / 1000
        } else {
            reset_ms
        };
        return Some(reset.saturating_sub(now));
    }
    // Gemini: "retryDelay": "34s".
    if let Some(delay) = value_after(body, "retryDelay").and_then(parse_duration_secs) {
        return Some(delay);
    }
    // Groq and others say "Please try again in 2m59.5s".
    if let Some(at) = body.find("try again in ") {
        let rest = &body[at + "try again in ".len()..];
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
            .unwrap_or(rest.len());
        if let Some(secs) = parse_duration_secs(rest[..end].trim_end_matches('.')) {
            return Some(secs);
        }
    }
    None
}

/// Turns an API error for an HTTP 429 into [`ClientError::RateLimited`], with the wait the
/// response gave.
pub(crate) fn rate_limited(
    err: crate::anthropic::ClientError,
    headers: Option<&HeaderMap>,
    body: &str,
) -> crate::anthropic::ClientError {
    use crate::anthropic::ClientError;
    match err {
        ClientError::Api { kind, message } => ClientError::RateLimited {
            kind,
            message,
            retry_after_secs: retry_after_secs(headers, body, now()),
        },
        other => other,
    }
}

/// The value after `"key":` in a JSON-ish text, without quotes.
fn value_after<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let at = text.find(key)?;
    let rest = text[at + key.len()..].trim_start_matches(['"', '\\']);
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.trim_start_matches(['"', '\\']);
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
        .unwrap_or(rest.len());
    let value = &rest[..end];
    (!value.is_empty()).then_some(value)
}

/// The next midnight UTC after `now`, when OpenRouter's daily free-model count resets.
pub fn next_midnight_utc(now: u64) -> u64 {
    (now / 86_400 + 1) * 86_400
}

/// A platform (or one of its models) that refused requests, and until when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    pub platform: String,
    /// `None` when the whole platform is limited, such as OpenRouter's daily free-model cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Unix time when it should work again.
    pub until: u64,
    pub reason: String,
}

/// Requests left for a model, as last reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remaining {
    pub platform: String,
    pub model: String,
    pub requests: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// Unix time when the count resets, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
}

/// The contents of `usage.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub limits: Vec<Limit>,
    #[serde(default)]
    pub remaining: Vec<Remaining>,
}

/// What a request taught about a platform's limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageReport {
    /// A request was accepted, with the counters it reported, if any.
    Accepted {
        platform: String,
        model: String,
        rate: Option<RateSnapshot>,
    },
    /// A request was refused for a rate limit or quota.
    Limited {
        platform: String,
        model: String,
        /// Seconds until it should work again, if the platform said.
        retry_after_secs: Option<u64>,
        message: String,
    },
}

impl Usage {
    /// Applies a report, as of `now`.
    pub fn apply(&mut self, report: &UsageReport, now: u64) {
        self.prune(now);
        match report {
            UsageReport::Accepted {
                platform,
                model,
                rate,
            } => {
                // It works again: forget limits on this model and on the whole platform.
                self.limits.retain(|limit| {
                    !(limit.platform == *platform
                        && limit.model.as_deref().is_none_or(|m| m == model))
                });
                self.remaining
                    .retain(|r| !(r.platform == *platform && r.model == *model));
                if let Some(RateSnapshot {
                    remaining: Some(requests),
                    limit,
                    reset_secs,
                }) = rate
                {
                    self.remaining.push(Remaining {
                        platform: platform.clone(),
                        model: model.clone(),
                        requests: *requests,
                        limit: *limit,
                        resets_at: reset_secs.map(|secs| now + secs),
                    });
                }
            }
            UsageReport::Limited {
                platform,
                model,
                retry_after_secs,
                message,
            } => {
                let lower = message.to_ascii_lowercase();
                let daily = lower.contains("per-day")
                    || lower.contains("per day")
                    || lower.contains("daily")
                    || lower.contains("perday");
                // OpenRouter's daily cap covers every free model, not just this one.
                let whole_platform = platform == "openrouter" && daily;
                let until = match retry_after_secs {
                    Some(secs) => now + (*secs).max(1),
                    None if daily => next_midnight_utc(now),
                    None => now + 60,
                };
                let model = (!whole_platform).then(|| model.clone());
                self.limits
                    .retain(|l| !(l.platform == *platform && l.model == model));
                self.limits.push(Limit {
                    platform: platform.clone(),
                    model,
                    until,
                    reason: if daily {
                        "daily limit reached".to_owned()
                    } else {
                        "rate-limited".to_owned()
                    },
                });
            }
        }
    }

    /// Drops limits that have passed and counters that have reset.
    pub fn prune(&mut self, now: u64) {
        self.limits.retain(|limit| limit.until > now);
        self.remaining
            .retain(|r| r.resets_at.is_none_or(|at| at > now));
    }

    /// The limit on the whole platform, if any is in force.
    pub fn platform_limit(&self, platform: &str, now: u64) -> Option<&Limit> {
        self.limits
            .iter()
            .find(|l| l.platform == platform && l.model.is_none() && l.until > now)
    }

    /// The limit on this model (or its whole platform), if any is in force.
    pub fn model_limit(&self, platform: &str, model: &str, now: u64) -> Option<&Limit> {
        self.platform_limit(platform, now).or_else(|| {
            self.limits.iter().find(|l| {
                l.platform == platform && l.model.as_deref() == Some(model) && l.until > now
            })
        })
    }

    /// The last reported requests left for this model, if still current.
    pub fn remaining_for(&self, platform: &str, model: &str, now: u64) -> Option<&Remaining> {
        self.remaining.iter().find(|r| {
            r.platform == platform && r.model == model && r.resets_at.is_none_or(|at| at > now)
        })
    }
}

/// Says how long until `until`, such as `6h`, `14m` or `40s`.
pub fn describe_wait(until: u64, now: u64) -> String {
    let secs = until.saturating_sub(now);
    if secs >= 3600 {
        let hours = secs / 3600;
        let minutes = (secs % 3600) / 60;
        if minutes > 0 && hours < 10 {
            format!("{hours}h{minutes}m")
        } else {
            format!("{hours}h")
        }
    } else if secs >= 60 {
        format!("{}m", secs.div_ceil(60))
    } else {
        format!("{secs}s")
    }
}

/// Reads and writes `usage.json`.
#[derive(Debug, Clone)]
pub struct UsageStore {
    path: Option<PathBuf>,
}

impl UsageStore {
    /// `usage.json` next to the settings file (by default `~/.girdle/usage.json`).
    pub fn beside(settings_path: Option<&Path>) -> Self {
        UsageStore {
            path: settings_path
                .and_then(Path::parent)
                .map(|dir| dir.join("usage.json")),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The record, with expired entries dropped. A missing or unreadable file is empty:
    /// this is a cache, not settings.
    pub fn load(&self) -> Usage {
        let mut usage: Usage = self
            .path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        usage.prune(now());
        usage
    }

    /// Applies a report to the file.
    pub fn record(&self, report: &UsageReport) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let mut usage = self.load();
        usage.apply(report, now());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut json = serde_json::to_string_pretty(&usage).map_err(std::io::Error::other)?;
        json.push('\n');
        std::fs::write(path, json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderName, HeaderValue};

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration_secs("34s"), Some(34));
        assert_eq!(parse_duration_secs("2m59.56s"), Some(180));
        assert_eq!(parse_duration_secs("1h2m"), Some(3720));
        assert_eq!(parse_duration_secs("250ms"), Some(1));
        assert_eq!(parse_duration_secs("120"), Some(120));
        assert_eq!(parse_duration_secs("soon"), None);
    }

    #[test]
    fn reads_groq_and_cerebras_headers() {
        let groq = RateSnapshot::from_headers(&headers(&[
            ("x-ratelimit-remaining-requests", "812"),
            ("x-ratelimit-limit-requests", "1000"),
            ("x-ratelimit-reset-requests", "2m59.56s"),
        ]));
        assert_eq!(
            groq,
            Some(RateSnapshot {
                remaining: Some(812),
                limit: Some(1000),
                reset_secs: Some(180)
            })
        );
        let cerebras = RateSnapshot::from_headers(&headers(&[
            ("x-ratelimit-remaining-requests-day", "14000"),
            ("x-ratelimit-remaining-requests", "29"),
            ("x-ratelimit-reset-requests-day", "33011.4"),
        ]));
        assert_eq!(cerebras.unwrap().remaining, Some(14000));
        assert_eq!(RateSnapshot::from_headers(&HeaderMap::new()), None);
    }

    #[test]
    fn finds_retry_times_in_headers_and_bodies() {
        let now = 1_800_000_000;
        assert_eq!(
            retry_after_secs(Some(&headers(&[("retry-after", "30")])), "", now),
            Some(30)
        );
        let openrouter = r#"{"error":{"message":"Rate limit exceeded: free-models-per-day","code":429,"metadata":{"headers":{"X-RateLimit-Limit":"50","X-RateLimit-Remaining":"0","X-RateLimit-Reset":"1800003600000"}}}}"#;
        assert_eq!(retry_after_secs(None, openrouter, now), Some(3600));
        let gemini = r#"[{"error":{"code":429,"details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"34s"}]}}]"#;
        assert_eq!(retry_after_secs(None, gemini, now), Some(34));
        let groq = "Rate limit reached for model `x` on requests per day (RPD): Limit 1000, Used 1000. Please try again in 2m59.5s.";
        assert_eq!(retry_after_secs(None, groq, now), Some(180));
        assert_eq!(retry_after_secs(None, "slow down", now), None);
    }

    #[test]
    fn records_limits_and_clears_them_when_requests_work_again() {
        let now = 1_000_000;
        let mut usage = Usage::default();

        // OpenRouter's daily cap limits the whole platform until midnight UTC.
        usage.apply(
            &UsageReport::Limited {
                platform: "openrouter".into(),
                model: "a:free".into(),
                retry_after_secs: None,
                message: "Rate limit exceeded: free-models-per-day".into(),
            },
            now,
        );
        let limit = usage.model_limit("openrouter", "b:free", now).unwrap();
        assert_eq!(limit.until, next_midnight_utc(now));
        assert_eq!(limit.reason, "daily limit reached");

        // A per-minute limit on one Groq model leaves the others alone.
        usage.apply(
            &UsageReport::Limited {
                platform: "groq".into(),
                model: "llama".into(),
                retry_after_secs: Some(30),
                message: "Rate limit reached".into(),
            },
            now,
        );
        assert!(usage.model_limit("groq", "llama", now).is_some());
        assert!(usage.model_limit("groq", "qwen", now).is_none());
        assert!(usage.platform_limit("groq", now).is_none());
        // Limits expire.
        assert!(usage.model_limit("groq", "llama", now + 31).is_none());

        // A working request clears the limit and records what is left.
        usage.apply(
            &UsageReport::Accepted {
                platform: "openrouter".into(),
                model: "b:free".into(),
                rate: None,
            },
            now,
        );
        assert!(usage.platform_limit("openrouter", now).is_none());
        usage.apply(
            &UsageReport::Accepted {
                platform: "groq".into(),
                model: "qwen".into(),
                rate: Some(RateSnapshot {
                    remaining: Some(812),
                    limit: Some(1000),
                    reset_secs: Some(60),
                }),
            },
            now,
        );
        assert_eq!(
            usage.remaining_for("groq", "qwen", now).unwrap().requests,
            812
        );
        assert!(usage.remaining_for("groq", "qwen", now + 61).is_none());
    }

    #[test]
    fn describes_waits() {
        assert_eq!(describe_wait(100 + 6 * 3600, 100), "6h");
        assert_eq!(describe_wait(100 + 3600 + 600, 100), "1h10m");
        assert_eq!(describe_wait(100 + 130, 100), "3m");
        assert_eq!(describe_wait(100 + 40, 100), "40s");
    }

    #[test]
    fn the_store_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::beside(Some(&dir.path().join("settings.json")));
        assert_eq!(store.load(), Usage::default());
        store
            .record(&UsageReport::Limited {
                platform: "gemini".into(),
                model: "flash".into(),
                retry_after_secs: Some(600),
                message: "Resource exhausted".into(),
            })
            .unwrap();
        assert!(store.load().model_limit("gemini", "flash", now()).is_some());
        assert_eq!(store.path().unwrap(), dir.path().join("usage.json"));
    }
}
