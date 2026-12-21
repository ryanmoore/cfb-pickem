//! The timestamp forms the system stores, emits and accepts, and the lock and
//! deadline comparisons at their boundaries. Everything is written as literal
//! strings so the checks do not depend on the time library.

use pickem_core::access::Subject;
use pickem_core::api::{route, Identity, Request};
use pickem_core::email_hash;
use pickem_core::season_doc::validate;
use pickem_core::SeasonDoc;
use pickem_devserver::feed::FileFeed;
use pickem_devserver::{create, SqliteStorage};
use serde_json::{json, Value};

const KEY: &[u8] = b"k";
const ADMIN: &str = "ann@example.com";

fn database(locks_at: &str) -> SqliteStorage {
    let storage = create(std::path::Path::new(":memory:")).unwrap();
    storage
        .conn
        .execute_batch(&format!(
            "INSERT INTO app_user (id, email_hash, display_name, is_admin, created_at) VALUES
               (1, '{}', 'Ann', 1, 't'), (2, NULL, 'Bo', 0, 't');
             INSERT INTO season (id, year, locks_at, created_at) VALUES (5, 2030, '{locks_at}', 't');",
            email_hash(KEY, ADMIN)
        ))
        .unwrap();
    storage
}

fn call(db: &SqliteStorage, now: &str, method: &str, path: &str, who: Option<&str>, body: &Value) -> (u16, Value) {
    let body = body.to_string();
    let identity = who.map_or(Identity::Anonymous, Identity::Email);
    let req = Request {
        method,
        path,
        identity,
        content_type: Some("application/json"),
        origin: None,
        host: Some("pool.test"),
        body: body.as_bytes(),
    };
    let reply = pollster::block_on(route(db, None::<&FileFeed>, &req, KEY, now.parse().unwrap())).unwrap();
    (reply.status, serde_json::from_str(&reply.body).unwrap())
}

#[test]
fn stored_lock_times_are_emitted_as_utc_and_compared_at_the_second() {
    // (stored, now, emitted, locked)
    for (stored, now, emitted, locked) in [
        ("2030-12-20T20:00:00Z", "2030-12-20T19:59:59Z", "2030-12-20T20:00:00Z", false),
        ("2030-12-20T20:00:00Z", "2030-12-20T20:00:00Z", "2030-12-20T20:00:00Z", true),
        ("2030-12-20T20:00:00Z", "2030-12-20T20:00:01Z", "2030-12-20T20:00:00Z", true),
        ("2030-12-20T20:00:00+00:00", "2030-12-20T19:59:59Z", "2030-12-20T20:00:00Z", false),
        ("2030-12-20T20:00:00+00:00", "2030-12-20T20:00:00Z", "2030-12-20T20:00:00Z", true),
        ("2030-12-20T15:00:00-05:00", "2030-12-20T19:59:59Z", "2030-12-20T20:00:00Z", false),
        ("2030-12-20T15:00:00-05:00", "2030-12-20T20:00:00Z", "2030-12-20T20:00:00Z", true),
        ("2030-12-20T20:00:00.500Z", "2030-12-20T20:00:00Z", "2030-12-20T20:00:00.500Z", false),
        ("2030-12-20T20:00:00.500Z", "2030-12-20T20:00:01Z", "2030-12-20T20:00:00.500Z", true),
    ] {
        let db = database(stored);
        let (status, body) = call(&db, now, "GET", "/api/seasons", None, &json!({}));
        assert_eq!(status, 200, "{stored}");
        let season = &body["seasons"][0];
        assert_eq!((season["locks_at"].as_str(), season["locked"].as_bool()), (Some(emitted), Some(locked)), "{stored} at {now}");
    }
}

#[test]
fn deadlines_must_be_after_the_lock_and_are_stored_as_utc_to_the_second() {
    let admin = Some(ADMIN);
    let path = "/api/admin/seasons/2030/pick-deadlines/2";
    let now = "2030-12-01T00:00:00Z";
    // (body deadline_at, status, response deadline_at, stored)
    for (given, status, echoed, stored) in [
        ("2030-12-20T20:00:00Z", 422, None, None),
        ("2030-12-20T19:59:59Z", 422, None, None),
        ("2030-12-20T20:00:00+00:00", 422, None, None),
        ("2030-12-20T15:00:00-05:00", 422, None, None),
        ("2030-12-20T20:00:01Z", 200, Some("2030-12-20T20:00:01Z"), Some("2030-12-20T20:00:01Z")),
        ("2030-12-21T20:00:00+00:00", 200, Some("2030-12-21T20:00:00Z"), Some("2030-12-21T20:00:00Z")),
        ("2030-12-21T15:30:00-05:00", 200, Some("2030-12-21T20:30:00Z"), Some("2030-12-21T20:30:00Z")),
        ("2030-12-21T20:00:00.750Z", 200, Some("2030-12-21T20:00:00.750Z"), Some("2030-12-21T20:00:00Z")),
        ("2030-12-21 20:00:00Z", 200, Some("2030-12-21T20:00:00Z"), Some("2030-12-21T20:00:00Z")),
        ("2030-12-21t20:00:00z", 200, Some("2030-12-21T20:00:00Z"), Some("2030-12-21T20:00:00Z")),
        ("2030-12-21T20:00:00", 400, None, None),
        ("2030-12-21", 400, None, None),
        ("not a time", 400, None, None),
    ] {
        let db = database("2030-12-20T20:00:00Z");
        let (code, body) = call(&db, now, "PUT", path, admin, &json!({ "deadline_at": given }));
        assert_eq!(code, status, "{given}");
        assert_eq!(body["deadline_at"].as_str(), echoed, "{given}");
        let row: Option<String> = db.conn.query_row("SELECT deadline_at FROM pick_deadline", [], |r| r.get(0)).ok();
        assert_eq!(row.as_deref(), stored, "{given}");
        if let Some(stored) = stored {
            let (_, list) = call(&db, now, "GET", "/api/admin/seasons/2030/pick-deadlines", admin, &json!({}));
            assert_eq!(list["deadlines"][0]["deadline_at"], stored, "{given}");
        }
    }
}

fn document(kickoff: &str, locks_at: Option<&str>) -> SeasonDoc {
    let mut doc = json!({
        "year": 2030,
        "new_bowls": {"b": "B"},
        "new_teams": {"a": "A", "c": "C"},
        "teams": {"a": {}, "c": {}},
        "games": [{"bowl": "b", "kickoff_at": kickoff, "slots": [{"team": "a"}, {"team": "c"}]}],
    });
    if let Some(at) = locks_at {
        doc["locks_at"] = json!(at);
    }
    serde_json::from_value(doc).unwrap()
}

#[test]
fn season_documents_normalize_times_to_utc_seconds() {
    // (kickoff given, kickoff normalized or None if refused)
    for (given, normalized) in [
        ("2030-12-20T17:00:00Z", Some("2030-12-20T17:00:00Z")),
        ("2030-12-20T17:00:00+00:00", Some("2030-12-20T17:00:00Z")),
        ("2030-12-20T12:00:00-05:00", Some("2030-12-20T17:00:00Z")),
        ("2030-12-20T17:00:00.750Z", Some("2030-12-20T17:00:00Z")),
        ("2030-12-20T17:00:00", None),
        ("2030-12-20", None),
        ("soon", None),
    ] {
        let mut doc = document(given, None);
        let result = validate(&mut doc, &[], &[]);
        assert_eq!(result.is_ok(), normalized.is_some(), "{given}: {result:?}");
        if let Some(normalized) = normalized {
            assert_eq!(doc.games[0].kickoff_at, normalized, "{given}");
            assert_eq!(doc.locks_at.as_deref(), Some(normalized), "{given}: defaults to the earliest kickoff");
        }
    }
}

#[test]
fn a_season_lock_may_equal_the_first_kickoff_but_not_follow_it() {
    // (locks_at given, normalized or None if refused)
    for (given, normalized) in [
        ("2030-12-20T16:59:59Z", Some("2030-12-20T16:59:59Z")),
        ("2030-12-20T17:00:00Z", Some("2030-12-20T17:00:00Z")),
        ("2030-12-20T17:00:01Z", None),
        ("2030-12-20T12:00:00-05:00", Some("2030-12-20T17:00:00Z")),
        ("2030-12-20T12:00:01-05:00", None),
        ("2030-12-20T16:59:59.900+00:00", Some("2030-12-20T16:59:59Z")),
        ("2030-12-20T17:00:00", None),
    ] {
        let mut doc = document("2030-12-20T17:00:00Z", Some(given));
        let result = validate(&mut doc, &[], &[]);
        assert_eq!(result.is_ok(), normalized.is_some(), "{given}: {result:?}");
        if let Some(normalized) = normalized {
            assert_eq!(doc.locks_at.as_deref(), Some(normalized), "{given}");
        }
    }
}

#[test]
fn a_token_is_valid_until_its_expiry_second() {
    use pickem_core::access::Claims;
    let claims = |exp: i64| -> Claims {
        serde_json::from_value(json!({"aud": "a", "iss": "https://t", "exp": exp, "email": "x@example.com"})).unwrap()
    };
    let now = "2030-12-20T20:00:00Z";
    let secs = 1_924_027_200; // the same instant
    for (exp, ok) in [(secs - 1, false), (secs, false), (secs + 1, true)] {
        let verdict = claims(exp).verified_subject("a", "t", now.parse().unwrap());
        assert_eq!(verdict.is_ok(), ok, "exp {exp}");
        if ok {
            assert_eq!(verdict, Ok(Subject::Email("x@example.com".into())));
        }
    }
}
