//! Policy for the nightly backup: how the export is polled, what its statuses
//! mean, and when the last backup counts as recent. The worker supplies the
//! fetches and the clock.
//!
//! A scheduled invocation may run 15 minutes of wall time, which waiting on a
//! poll does not use as CPU, and makes at most 50 subrequests on the free plan.
//! The budget of [`MAX_POLLS`] polls, a download, an upload and a status write
//! stays inside both.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde_json::Value;

pub const POLL_INTERVAL: Duration = Duration::from_secs(5);
pub const MAX_POLLS: u32 = 36;

/// The last success is recent for this long.
pub const FRESH_FOR: SignedDuration = SignedDuration::from_hours(36);

/// The longest stored error or logged payload excerpt, in characters.
pub const EXCERPT_CHARS: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Complete,
    Wait,
    Fail(String),
}

/// What to do after the `polls_made`th answer, `result` being the export object the API returned.
/// Only `active` is in progress; every other status that is not `complete` fails at once.
pub fn step(polls_made: u32, result: &Value) -> Step {
    match result.get("status").and_then(Value::as_str) {
        Some("complete") => Step::Complete,
        Some("active") if polls_made >= MAX_POLLS => Step::Fail(format!("export still active after {MAX_POLLS} polls")),
        Some("active") => Step::Wait,
        _ => Step::Fail(format!("export status is not usable: {}", excerpt(result))),
    }
}

/// A payload as bounded log text. Strings holding a URL are replaced, since a
/// finished export's signed download URL grants access to the dump.
pub fn excerpt(payload: &Value) -> String {
    fn redact(v: &Value) -> Value {
        match v {
            Value::String(s) if s.contains("://") => Value::String("[url]".into()),
            Value::Array(a) => Value::Array(a.iter().map(redact).collect()),
            Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), redact(v))).collect()),
            other => other.clone(),
        }
    }
    truncate(&redact(payload).to_string())
}

/// `text` cut to [`EXCERPT_CHARS`] characters.
pub fn truncate(text: &str) -> String {
    match text.char_indices().nth(EXCERPT_CHARS) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_string(),
    }
}

/// Whether the last success, if any, is within [`FRESH_FOR`] of `now`.
pub fn is_fresh(last_success: Option<Timestamp>, now: Timestamp) -> bool {
    last_success.is_some_and(|t| now.duration_since(t) <= FRESH_FOR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Catches an unknown status being read as "still running" again, and a
    /// poll budget that stops being enforced.
    #[test]
    fn only_active_waits_and_everything_unknown_fails() {
        let at = |polls, v: Value| step(polls, &v);
        assert_eq!(at(1, json!({"status": "active"})), Step::Wait);
        assert_eq!(at(MAX_POLLS - 1, json!({"status": "active"})), Step::Wait);
        assert!(matches!(at(MAX_POLLS, json!({"status": "active"})), Step::Fail(m) if m.contains("still active")));
        assert_eq!(at(MAX_POLLS, json!({"status": "complete"})), Step::Complete);
        for odd in [json!({"status": "error", "error": "boom"}), json!({"status": "cancelled"}), json!({"status": "ACTIVE"}), json!({"status": 3}), json!({})] {
            assert!(matches!(at(1, odd), Step::Fail(_)));
        }
    }

    /// Catches a signed URL, or an unbounded payload, reaching the logs or the stored error.
    #[test]
    fn excerpts_hide_urls_and_are_bounded() {
        let payload = json!({"status": "weird", "result": {"signed_url": "https://bucket.example/dump?X-Sig=secret"}, "list": ["http://a.example/x"]});
        let text = excerpt(&payload);
        assert!(!text.contains("secret") && !text.contains("example") && text.contains("weird"));
        let long = "é".repeat(EXCERPT_CHARS + 50);
        assert_eq!(truncate(&long).chars().count(), EXCERPT_CHARS + 3);
        assert_eq!(truncate("short"), "short");
    }

    /// Catches the freshness window moving or a never-run backup reading as fresh.
    #[test]
    fn fresh_means_a_success_within_36_hours() {
        let now: Timestamp = "2030-01-03T00:00:00Z".parse().unwrap();
        let ago = |h| Some(now - SignedDuration::from_hours(h));
        assert!(is_fresh(ago(1), now) && is_fresh(ago(36), now));
        assert!(!is_fresh(ago(37), now) && !is_fresh(None, now));
    }
}
