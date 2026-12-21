//! Policy for the nightly backup: how the export is polled, what its statuses
//! mean, and when the last backup counts as recent. The worker supplies the
//! fetches and the clock.
//!
//! The poll budget plus a download, an upload and a status write stays under
//! the 50 subrequests a free-plan invocation may make.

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
/// `error` and an answer with no status fail at once. Any other status waits,
/// because the API does not document its in-progress value; when the budget
/// runs out the failure carries the last answer, so an unexpected status shows.
pub fn step(polls_made: u32, result: &Value) -> Step {
    match result.get("status").and_then(Value::as_str) {
        Some("complete") => Step::Complete,
        Some("error") | None => Step::Fail(format!("export failed: {}", excerpt(result))),
        Some(_) if polls_made >= MAX_POLLS => Step::Fail(format!("export not complete after {MAX_POLLS} polls: {}", excerpt(result))),
        Some(_) => Step::Wait,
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

    /// Catches an error or a status-less answer being polled to the end, the
    /// poll budget not being enforced, and a timeout that hides the last status.
    #[test]
    fn errors_fail_at_once_and_a_spent_budget_names_the_last_status() {
        let at = |polls, v: Value| step(polls, &v);
        assert_eq!(at(1, json!({"status": "active"})), Step::Wait);
        assert_eq!(at(MAX_POLLS - 1, json!({"status": "queued"})), Step::Wait);
        assert!(matches!(at(MAX_POLLS, json!({"status": "queued"})), Step::Fail(m) if m.contains("queued")));
        assert_eq!(at(MAX_POLLS, json!({"status": "complete"})), Step::Complete);
        for bad in [json!({"status": "error", "error": "boom"}), json!({"status": 3}), json!({})] {
            assert!(matches!(at(1, bad), Step::Fail(_)));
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
}
