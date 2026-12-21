//! Results from the feed, through the API and the schedule over a real SQLite database.

use std::cell::{Cell, RefCell};

use jiff::{SignedDuration, Timestamp};
use pickem_core::api::{route, Identity, Request};
use pickem_core::email_hash;
use pickem_core::results_feed::{refresh, FeedGame, ResultsFeed, Trigger};
use pickem_devserver::{create, SqliteStorage};
use serde_json::{json, Value};

const KEY: &[u8] = b"k";
const ADMIN: &str = "ann@example.com";
const PLAYER: &str = "bo@example.com";
const KICKOFF: &str = "2030-12-20T20:00:00Z";

struct Feed {
    games: RefCell<Vec<FeedGame>>,
    calls: Cell<u32>,
}

impl ResultsFeed for Feed {
    async fn games(&self, _: u16) -> Result<Vec<FeedGame>, String> {
        self.calls.set(self.calls.get() + 1);
        Ok(self.games.borrow().clone())
    }
}

fn played(id: i64, home: &str, home_points: u32, away: &str, away_points: u32) -> FeedGame {
    FeedGame {
        id,
        completed: true,
        home: home.into(),
        away: away.into(),
        home_points: Some(home_points),
        away_points: Some(away_points),
        top_division: true,
        start: KICKOFF.parse().unwrap(),
    }
}

fn unplayed(id: i64, home: &str, away: &str, days_late: i64) -> FeedGame {
    let game = played(id, home, 0, away, 0);
    FeedGame { completed: false, home_points: None, away_points: None, start: game.start + SignedDuration::from_hours(24 * days_late), ..game }
}

/// What the feed knows once the games have been played, except those it has not finished.
fn feed() -> Feed {
    Feed {
        games: RefCell::new(vec![
            played(11, "north", 31, "South", 28),
            played(12, "East", 20, "West", 10),
            played(13, "Pine", 14, "Elm", 7),
            unplayed(14, "Ivy", "Oak", 0),
            played(16, "Fig", 3, "Ash", 0),
            unplayed(17, "Moss", "Reed", 0),
            unplayed(18, "Gum", "Bay", 5),
        ]),
        calls: Cell::new(0),
    }
}

/// Nine games that kicked off a few hours before the tests' clocks, in a published season. Game 1 has no
/// result, 2 a manual result the feed will contradict, 3 a manual result it agrees with, 4 no result and no
/// final score from the feed, 5 no feed id and no feed game, 6 a feed id whose feed game is between other
/// teams, 7 no feed id but one feed game fits, 8 no feed id and a feed game on the wrong day, and 9 a side
/// still to be decided. Team N's slots are 2N-1 and 2N.
fn database() -> SqliteStorage {
    let storage = create(std::path::Path::new(":memory:")).unwrap();
    let (ann, bo) = (email_hash(KEY, ADMIN), email_hash(KEY, PLAYER));
    let mut sql = format!(
        "INSERT INTO app_user (id, email_hash, display_name, is_admin, created_at) VALUES (1, '{ann}', 'Ann', 1, 't'), (2, '{bo}', 'Bo', 0, 't');
         INSERT INTO season (id, year, locks_at, created_at) VALUES (5, 2030, '2030-12-01T00:00:00Z', 't');"
    );
    let schools = ["North", "South", "East", "West", "Pine", "Elm", "Ivy", "Oak", "Cedar", "Dune", "Fir", "Ash", "Reed", "Moss", "Gum", "Bay"];
    let external = ["11", "12", "13", "14", "NULL", "16", "NULL", "NULL"];
    for (i, school) in schools.iter().enumerate() {
        let n = i + 1;
        sql += &format!("INSERT INTO team (id, slug, name) VALUES ({n}, 't{n}', '{school}');");
        sql += &format!("INSERT INTO team_season (id, season_id, team_id) VALUES ({n}, 5, {n});");
        if n % 2 == 1 {
            let game = n / 2 + 1;
            sql += &format!("INSERT INTO event (id, slug, name) VALUES ({game}, 'e{game}', 'Bowl {game}');");
            sql += &format!("INSERT INTO game (id, season_id, event_id, kickoff_at, external_id) VALUES ({game}, 5, {game}, '{KICKOFF}', {});", external[game - 1]);
        }
        let (game, index) = (i / 2 + 1, i % 2);
        sql += &format!("INSERT INTO game_slot (id, game_id, slot_index, team_season_id) VALUES ({n}, {game}, {index}, {n});");
    }
    sql += &format!(
        "INSERT INTO team (id, slug, name) VALUES (17, 't17', 'Cove'); INSERT INTO team_season (id, season_id, team_id) VALUES (17, 5, 17);
         INSERT INTO event (id, slug, name) VALUES (9, 'e9', 'Bowl 9');
         INSERT INTO game (id, season_id, event_id, kickoff_at) VALUES (9, 5, 9, '{KICKOFF}');
         INSERT INTO game_slot (id, game_id, slot_index, team_season_id) VALUES (17, 9, 0, 17);
         INSERT INTO game_slot (id, game_id, slot_index, feeder_game_id) VALUES (18, 9, 1, 8);
         INSERT INTO game_result (game_id, winner_slot_id, source, recorded_at) VALUES (2, 4, 'manual', 't'), (3, 5, 'manual', 't');"
    );
    storage.conn.execute_batch(&sql).unwrap();
    storage
}

fn at(minutes: i64) -> Timestamp {
    KICKOFF.parse::<Timestamp>().unwrap() + SignedDuration::from_mins(minutes)
}

fn run(db: &SqliteStorage, feed: &Feed, trigger: Trigger, now: Timestamp) -> bool {
    pollster::block_on(refresh(db, feed, trigger, now)).unwrap().called
}

fn call(db: &SqliteStorage, feed: &Feed, method: &str, path: &str, who: &str, now: Timestamp) -> (u16, Value) {
    let req = Request { method, path, identity: Identity::Email(who), content_type: Some("application/json"), origin: None, host: None, body: b"{}" };
    let reply = pollster::block_on(route(db, Some(feed), &req, KEY, now)).unwrap();
    (reply.status, serde_json::from_str(&reply.body).unwrap())
}

fn rows(db: &SqliteStorage, sql: &str) -> Vec<(i64, String, Option<i64>, Option<i64>)> {
    let mut stmt = db.conn.prepare(sql).unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

const RESULTS: &str = "SELECT game_id, source || ':' || winner_slot_id, slot0_score, slot1_score FROM game_result ORDER BY game_id";
const STATES: &str = "SELECT id, coalesce(feed_flag, '') || ':' || feed_polls, external_id, NULL FROM game ORDER BY id";

#[test]
fn a_poll_records_finished_games_flags_conflicts_and_gives_up_on_the_rest() {
    let (db, feed) = (database(), feed());
    assert!(!run(&db, &feed, Trigger::Schedule, at(225 - 1)), "nothing is due before 3h45m");
    assert!(run(&db, &feed, Trigger::Schedule, at(225)));

    let scored = |game, winner: &str, a, b| (game, winner.to_string(), Some(a), Some(b));
    assert_eq!(
        rows(&db, RESULTS),
        [scored(1, "feed:1", 31, 28), (2, "manual:4".into(), None, None), scored(3, "manual:5", 14, 7)],
        "game 2's manual winner stands and its scores are not added"
    );
    let states = rows(&db, STATES);
    let state = |id| states.iter().find(|s| s.0 == id).map(|s| (s.1.as_str(), s.2));
    assert_eq!((state(2), state(4), state(6)), (Some(("disagrees:0", Some(12))), Some((":1", Some(14))), Some(("unmapped:1", Some(16)))));
    assert_eq!(state(7), Some((":1", Some(17))), "the one feed game that fits is adopted");
    assert_eq!(state(8), Some(("ambiguous:1", None)), "a fit on the wrong day is flagged and not adopted");
    assert_eq!(state(5), Some((":1", None)));
    assert_eq!(state(9), Some((":0", None)), "a game with a side to be decided is left alone");

    assert!(!run(&db, &feed, Trigger::Schedule, at(226)), "the retry is not due yet");
    let calls = (0..8).filter(|k| run(&db, &feed, Trigger::Schedule, at(225 + 30 * (k + 1)))).count();
    assert_eq!(calls, 3, "two retries 30 minutes apart, one an hour after, then it gives up");
    assert_eq!(feed.calls.get(), 4);
    assert!(!run(&db, &feed, Trigger::Request, at(900)), "a refresh does not call for games the feed gave up on");

    let (status, games) = call(&db, &feed, "GET", "/api/seasons/2030/games", ADMIN, at(900));
    assert_eq!(status, 200);
    let scores: Vec<Value> = games["games"][0]["slots"].as_array().unwrap().iter().map(|s| s["score"].clone()).collect();
    assert_eq!(scores, [json!(31), json!(28)]);
    let (_, view) = call(&db, &feed, "GET", "/api/admin/seasons/2030/feed", ADMIN, at(900));
    assert_eq!(view["calls"], 4);
    let flags: Vec<_> = view["games"].as_array().unwrap().iter().map(|g| (g["game_id"].as_i64().unwrap(), g["flag"].as_str(), g["next_poll_at"].is_null())).collect();
    let expected = [
        (1, None, false),
        (2, Some("disagrees"), false),
        (3, None, false),
        (4, None, true),
        (5, None, true),
        (6, Some("unmapped"), true),
        (7, None, true),
        (8, Some("ambiguous"), true),
        (9, None, false),
    ];
    assert_eq!(flags, expected);
    assert_eq!(call(&db, &feed, "GET", "/api/admin/seasons/2030/feed", PLAYER, at(900)).0, 403);
}

#[test]
fn a_refresh_calls_at_most_every_twelve_minutes_and_only_for_players_with_a_game_waiting() {
    let (db, feed) = (database(), feed());
    let press = |minutes| call(&db, &feed, "POST", "/api/feed/refresh", PLAYER, at(minutes));
    assert_eq!(press(30).1["called"], true, "a game awaits a result, due or not");
    assert_eq!(press(35).1["called"], false);
    assert_eq!(feed.calls.get(), 1);
    assert_eq!(press(43).1["called"], true);

    let anonymous = Request { method: "POST", path: "/api/feed/refresh", identity: Identity::Anonymous, content_type: Some("application/json"), origin: None, host: None, body: b"{}" };
    assert_eq!(pollster::block_on(route(&db, Some(&feed), &anonymous, KEY, at(100))).unwrap().status, 401);

    db.conn.execute_batch("INSERT OR REPLACE INTO game_result (game_id, winner_slot_id, source, recorded_at) VALUES (1, 1, 'manual', 't'), (4, 7, 'manual', 't'), (5, 9, 'manual', 't'), (6, 11, 'manual', 't'), (7, 13, 'manual', 't'), (8, 15, 'manual', 't'), (9, 17, 'manual', 't');").unwrap();
    assert_eq!(press(200).1["called"], false, "nothing is left without a result");
    assert_eq!(feed.calls.get(), 2);
}

#[test]
fn refreshes_stop_before_the_monthly_limit_and_the_schedule_at_it() {
    let (db, feed) = (database(), feed());
    db.conn.execute("INSERT INTO feed_call (month, calls, last_call_at) VALUES ('2030-12', 600, '2030-12-01T00:00:00Z')", []).unwrap();
    assert!(!run(&db, &feed, Trigger::Request, at(225)));
    assert!(run(&db, &feed, Trigger::Schedule, at(225)), "the schedule keeps the last 200");
    db.conn.execute("UPDATE feed_call SET calls = 800", []).unwrap();
    assert!(!run(&db, &feed, Trigger::Schedule, at(255)));
    assert_eq!(feed.calls.get(), 1);
    assert!(run(&db, &feed, Trigger::Schedule, at(225 + 60 * 24 * 13)), "a new month starts again");
}
