//! The public backup health route over a real SQLite database.

use jiff::Timestamp;
use pickem_core::api::{route, Identity, Request};
use pickem_core::{email_hash, Storage};
use pickem_devserver::feed::FileFeed;
use pickem_devserver::{create, SqliteStorage};
use serde_json::{json, Value};

fn at(t: &str) -> Timestamp {
    t.parse().unwrap()
}

fn health(db: &SqliteStorage, now: &str) -> (u16, Value) {
    let req = Request {
        method: "GET",
        path: "/api/health/backup",
        identity: Identity::Anonymous,
        content_type: None,
        origin: None,
        host: Some("pool.test"),
        body: b"",
    };
    let reply = pollster::block_on(route(db, None::<&FileFeed>, &req, b"k", at(now))).unwrap();
    (reply.status, serde_json::from_str(&reply.body).unwrap())
}

fn record(db: &SqliteStorage, attempted: &str, outcome: Result<&str, &str>) {
    pollster::block_on(db.record_backup(at(attempted), outcome.map(at))).unwrap();
}

/// Catches an absent row being read as healthy, or erroring instead of answering 503.
#[test]
fn never_run_is_unhealthy() {
    let db = create(std::path::Path::new(":memory:")).unwrap();
    let (status, body) = health(&db, "2030-01-02T00:00:00Z");
    assert_eq!(status, 503);
    assert_eq!(body, json!({ "last_success": null, "last_attempt": null, "ok": false }));
}

/// Catches the 36-hour window moving, and the route leaking more than the three fields
/// (the stored error stays out of the public body).
#[test]
fn a_success_is_healthy_for_36_hours_and_the_body_has_only_times_and_ok() {
    let db = create(std::path::Path::new(":memory:")).unwrap();
    record(&db, "2030-01-01T09:00:00Z", Ok("2030-01-01T09:01:00Z"));
    let (status, body) = health(&db, "2030-01-02T21:01:00Z");
    assert_eq!(status, 200);
    assert_eq!(body, json!({ "last_success": "2030-01-01T09:01:00Z", "last_attempt": "2030-01-01T09:00:00Z", "ok": true }));
    assert_eq!(health(&db, "2030-01-02T21:01:01Z").0, 503);
}

/// Catches a failed run erasing the last success, or a failure after a success
/// hiding the newer attempt.
#[test]
fn a_failure_after_a_success_keeps_the_success_time_and_moves_the_attempt() {
    let db = create(std::path::Path::new(":memory:")).unwrap();
    record(&db, "2030-01-01T09:00:00Z", Ok("2030-01-01T09:01:00Z"));
    record(&db, "2030-01-02T09:00:00Z", Err("S3 PUT answered 403"));
    let (status, body) = health(&db, "2030-01-02T10:00:00Z");
    assert_eq!(status, 200);
    assert_eq!(body, json!({ "last_success": "2030-01-01T09:01:00Z", "last_attempt": "2030-01-02T09:00:00Z", "ok": true }));
    assert_eq!(health(&db, "2030-01-03T10:00:00Z").0, 503);
    let stored = pollster::block_on(db.backup_status()).unwrap().unwrap();
    assert_eq!(stored.last_error.as_deref(), Some("S3 PUT answered 403"));
}

/// Catches the error text being readable without an admin login, or not at all by an admin.
#[test]
fn only_an_admin_reads_the_error() {
    let db = create(std::path::Path::new(":memory:")).unwrap();
    db.conn
        .execute_batch(&format!(
            "INSERT INTO app_user (id, email_hash, display_name, is_admin, created_at) VALUES
               (1, '{}', 'Ann', 1, 't'), (2, '{}', 'Bo', 0, 't');",
            email_hash(b"k", "ann@example.com"),
            email_hash(b"k", "bo@example.com")
        ))
        .unwrap();
    record(&db, "2030-01-01T09:00:00Z", Err("S3 PUT answered 403"));
    let detail = |identity| {
        let req = Request { method: "GET", path: "/api/admin/backup", identity, content_type: None, origin: None, host: Some("pool.test"), body: b"" };
        let reply = pollster::block_on(route(&db, None::<&FileFeed>, &req, b"k", at("2030-01-01T10:00:00Z"))).unwrap();
        (reply.status, serde_json::from_str::<Value>(&reply.body).unwrap())
    };
    assert_eq!(detail(Identity::Anonymous).0, 401);
    assert_eq!(detail(Identity::Email("bo@example.com")).0, 403);
    assert_eq!(detail(Identity::Automation).0, 403);
    let (status, body) = detail(Identity::Email("ann@example.com"));
    assert_eq!((status, &body["backup"]["last_error"]), (200, &json!("S3 PUT answered 403")));
}

/// Catches a first-ever failure being stored as a success, and a later success not clearing the error.
#[test]
fn a_first_failure_is_unhealthy_and_a_later_success_clears_the_error() {
    let db = create(std::path::Path::new(":memory:")).unwrap();
    record(&db, "2030-01-01T09:00:00Z", Err("export status is not usable"));
    let (status, body) = health(&db, "2030-01-01T10:00:00Z");
    assert_eq!((status, &body["last_success"], &body["last_attempt"]), (503, &Value::Null, &json!("2030-01-01T09:00:00Z")));
    record(&db, "2030-01-02T09:00:00Z", Ok("2030-01-02T09:01:00Z"));
    assert_eq!(health(&db, "2030-01-02T10:00:00Z").0, 200);
    assert_eq!(pollster::block_on(db.backup_status()).unwrap().unwrap().last_error, None);
}
