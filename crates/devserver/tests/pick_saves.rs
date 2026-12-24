//! What a save through the API writes, over a real SQLite database.

use pickem_core::api::{route, Identity, Request};
use pickem_core::email_hash;
use pickem_devserver::feed::FileFeed;
use pickem_devserver::{create, SqliteStorage};
use serde_json::{json, Value};

const PATH: &str = "/api/seasons/2030/picks";
const EARLY: &str = "2030-12-01T10:00:00Z";
const LATER: &str = "2030-12-01T11:00:00Z";

/// Winner's slot (or none) and confidence for each of games 1 to 3; game 3 has a fixed wager.
type Entry = [(Option<i64>, Option<u32>); 3];

const SAVED: Entry = [(Some(1), Some(1)), (Some(3), Some(2)), (None, None)];

fn put(db: &SqliteStorage, entry: Entry, base: &Value, now: &str) -> (u16, Value) {
    let picks: Vec<Value> = (1..).zip(entry).map(|(g, (slot, c))| json!({ "game_id": g, "slot_id": slot, "confidence": c })).collect();
    let body = json!({ "picks": picks, "base_version": base }).to_string();
    let req = Request {
        method: "PUT",
        path: PATH,
        identity: Identity::Email("p@example.com"),
        content_type: Some("application/json"),
        origin: None,
        host: Some("pool.test"),
        body: body.as_bytes(),
    };
    let reply = pollster::block_on(route(db, None::<&FileFeed>, &req, b"k", now.parse().unwrap())).unwrap();
    (reply.status, serde_json::from_str(&reply.body).unwrap())
}

fn stored(db: &SqliteStorage) -> Vec<(Option<i64>, Option<u32>)> {
    let mut rows = db.conn.prepare("SELECT slot_id, confidence FROM pick ORDER BY game_id").unwrap();
    rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

#[test]
fn a_save_writes_only_what_changed() {
    let mut one_change = SAVED;
    one_change[0].0 = Some(2);
    let mut swap = SAVED;
    (swap[0].1, swap[1].1) = (Some(2), Some(1));
    let mut cleared = SAVED;
    cleared[1].0 = None;
    let mut added = SAVED;
    added[2].0 = Some(5);
    // Rows changed count the season's generation bump, but not index entries.
    let cases = [
        ("no change", SAVED, LATER, false, 200, 0),
        ("one winner changed", one_change, LATER, false, 200, 2),
        ("two games swap confidence", swap, LATER, false, 200, 5),
        ("a winner cleared", cleared, LATER, false, 200, 2),
        ("a winner added", added, LATER, false, 200, 2),
        ("a clock behind the last save's", one_change, "2030-12-01T09:00:00Z", false, 200, 2),
        ("a stale version", one_change, LATER, true, 412, 0),
        ("after the lock", one_change, "2030-12-02T00:00:00Z", false, 409, 0),
    ];
    for (name, entry, now, stale, status, written) in cases {
        let db = create(std::path::Path::new(":memory:")).unwrap();
        db.conn
            .execute_batch(&format!(
                "INSERT INTO app_user (id, email_hash, display_name, created_at) VALUES (1, '{}', 'p', 't');
                 INSERT INTO season (id, year, locks_at, created_at) VALUES (1, 2030, '2030-12-02T00:00:00Z', 't');
                 INSERT INTO event (id, slug, name) VALUES (1, 'a', 'A'), (2, 'b', 'B'), (3, 'c', 'C');
                 INSERT INTO team (id, slug, name) VALUES (1, 't', 'T');
                 INSERT INTO team_season (id, season_id, team_id) VALUES (1, 1, 1);
                 INSERT INTO game (id, season_id, event_id, kickoff_at, fixed_wager) VALUES
                   (1, 1, 1, '2030-12-20T00:00:00Z', NULL), (2, 1, 2, '2030-12-21T00:00:00Z', NULL), (3, 1, 3, '2030-12-22T00:00:00Z', 9);
                 INSERT INTO game_slot (id, game_id, slot_index, team_season_id) VALUES
                   (1, 1, 0, 1), (2, 1, 1, 1), (3, 2, 0, 1), (4, 2, 1, 1), (5, 3, 0, 1);",
                email_hash(b"k", "p@example.com")
            ))
            .unwrap();
        let (code, first) = put(&db, SAVED, &Value::Null, EARLY);
        assert_eq!(code, 200, "{first}");
        let base = if stale { json!("2030-12-01T09:59:00.000Z") } else { first["version"].clone() };

        let before = db.conn.total_changes();
        let (code, reply) = put(&db, entry, &base, now);
        assert_eq!((code, db.conn.total_changes() - before), (status, written), "{name}: {reply}");
        assert_eq!(stored(&db), if status == 200 { entry } else { SAVED }, "{name}");
        if status == 200 {
            // The version moves with the rows, and only then.
            let version = reply["version"].as_str().unwrap();
            assert_eq!(version > first["version"].as_str().unwrap(), written > 0, "{name}");
            assert_eq!(put(&db, entry, &reply["version"], now).0, 200, "{name}: the returned version");
        }
    }
}
