//! Every statement the adapters run, so D1 and SQLite cannot drift apart.
//!
//! Parameters are numbered (`?1`), which both bind by position. Timestamps
//! are written as RFC 3339 UTC, the form [`crate::model`] parses.

use jiff::Timestamp;
use serde::Serialize;

use crate::model::PlayoffFormat;
use crate::season_doc::SeasonDoc;

/// A time as the statements store it.
pub fn stamp(t: Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub const SEASONS: &str = "SELECT id, year, locks_at, generation, playoff_format, practice, draft FROM season";

pub const SEASON_BY_YEAR: &str =
    "SELECT id, year, locks_at, generation, playoff_format, practice, draft FROM season WHERE year = ?1";

/// The same rows as the `*_FOR_SEASON` statements, for the seasons named by
/// the JSON array of ids in `?1` at once, so reading several seasons costs a
/// fixed number of queries.
pub const ARCHIVE_GAMES: &str = "SELECT id, season_id, event_id, display_name, kickoff_at, fixed_wager, playoff
     FROM game WHERE season_id IN (SELECT value FROM json_each(?1))";

pub const ARCHIVE_SLOTS: &str = "SELECT s.id, s.game_id, s.slot_index, s.team_season_id, s.feeder_game_id, s.seed
     FROM game_slot s JOIN game g ON g.id = s.game_id
     WHERE g.season_id IN (SELECT value FROM json_each(?1))";

pub const ARCHIVE_RESULTS: &str = "SELECT r.game_id, r.winner_slot_id, r.source, r.slot0_score, r.slot1_score
     FROM game_result r JOIN game g ON g.id = r.game_id
     WHERE g.season_id IN (SELECT value FROM json_each(?1))";

pub const ARCHIVE_PICKS: &str = "SELECT user_id, game_id, season_id, slot_id, confidence
     FROM pick WHERE season_id IN (SELECT value FROM json_each(?1))";

pub const ARCHIVE_PLAYOFF_RANKS: &str = "SELECT user_id, team_season_id, rank
     FROM playoff_rank WHERE season_id IN (SELECT value FROM json_each(?1))";

pub const GAMES_FOR_SEASON: &str = "SELECT id, season_id, event_id, display_name, kickoff_at, fixed_wager, playoff
     FROM game WHERE season_id = ?1 ORDER BY id";

pub const SLOTS_FOR_SEASON: &str = "SELECT s.id, s.game_id, s.slot_index, s.team_season_id, s.feeder_game_id, s.seed
     FROM game_slot s JOIN game g ON g.id = s.game_id
     WHERE g.season_id = ?1 ORDER BY s.id";

pub const TEAM_SEASONS_FOR_SEASON: &str = "SELECT ts.id, t.name, t.mascot, t.color, t.alt_color, ts.rank, ts.record
     FROM team_season ts JOIN team t ON t.id = ts.team_id
     WHERE ts.season_id = ?1 ORDER BY ts.id";

pub const EVENTS: &str = "SELECT id, slug, name FROM event ORDER BY id";

pub const TEAMS: &str = "SELECT id, slug, name FROM team ORDER BY id";

pub const RESULTS_FOR_SEASON: &str = "SELECT r.game_id, r.winner_slot_id, r.source, r.slot0_score, r.slot1_score
     FROM game_result r JOIN game g ON g.id = r.game_id
     WHERE g.season_id = ?1 ORDER BY r.game_id";

pub const PICKS_FOR_SEASON: &str = "SELECT user_id, game_id, season_id, slot_id, confidence
     FROM pick WHERE season_id = ?1 ORDER BY user_id, game_id";

/// Parameters: user, season.
pub const PICKS_FOR_PLAYER: &str = "SELECT user_id, game_id, season_id, slot_id, confidence
     FROM pick WHERE user_id = ?1 AND season_id = ?2";

/// Parameters: user, season.
pub const PLAYOFF_RANKS_FOR_PLAYER: &str = "SELECT user_id, team_season_id, rank
     FROM playoff_rank WHERE user_id = ?1 AND season_id = ?2 ORDER BY rank DESC";

pub const USER_BY_EMAIL_HASH: &str =
    "SELECT id, email_hash, display_name, is_admin FROM app_user WHERE email_hash = ?1";

pub const USERS: &str = "SELECT id, email_hash, display_name, is_admin FROM app_user ORDER BY id";

/// Parameters: user, name. Changes nothing, returning no row, when another
/// player's name matches it by the unique index.
pub const RENAME_USER: &str = "UPDATE OR IGNORE app_user SET display_name = ?2 WHERE id = ?1 RETURNING id";

/// Parameters: user (or null for everyone's), 1 to leave out ingested ones.
pub const FEATURE_REQUESTS: &str = "SELECT r.id, u.display_name, r.body, r.created_at, r.ingested_at
     FROM feature_request r JOIN app_user u ON u.id = r.user_id
     WHERE (?1 IS NULL OR r.user_id = ?1) AND (?2 = 0 OR r.ingested_at IS NULL)
     ORDER BY r.id DESC";

/// Parameters: user, body, created_at, the most one user may have. Inserts
/// nothing at the limit, so the count and the insert cannot race.
pub const ADD_FEATURE_REQUEST: &str = "INSERT INTO feature_request (user_id, body, created_at)
     SELECT ?1, ?2, ?3 WHERE (SELECT count(*) FROM feature_request WHERE user_id = ?1) < ?4
     RETURNING id";

/// Parameters: id, time. An earlier time is kept.
pub const INGEST_FEATURE_REQUEST: &str =
    "UPDATE feature_request SET ingested_at = COALESCE(ingested_at, ?2) WHERE id = ?1 RETURNING id";

pub const PICK_DEADLINES: &str = "SELECT season_id, user_id, deadline_at FROM pick_deadline ORDER BY season_id, user_id";

/// Parameters: season, user, deadline.
pub const SET_PICK_DEADLINE: &str = "INSERT INTO pick_deadline (season_id, user_id, deadline_at) VALUES (?1, ?2, ?3)
     ON CONFLICT (season_id, user_id) DO UPDATE SET deadline_at = excluded.deadline_at";

/// Parameters: season, user.
pub const REMOVE_PICK_DEADLINE: &str =
    "DELETE FROM pick_deadline WHERE season_id = ?1 AND user_id = ?2 RETURNING user_id AS id";

pub const PLAYOFF_RANKS_FOR_SEASON: &str = "SELECT user_id, team_season_id, rank
     FROM playoff_rank WHERE season_id = ?1 ORDER BY user_id, rank DESC";

/// A player's version for a season: the timestamp every row of their picks and
/// ranking carries, or nothing when they have neither.
pub const PICKS_VERSION: &str = "SELECT max(updated_at) AS version FROM (
         SELECT updated_at FROM pick WHERE user_id = ?1 AND season_id = ?2
         UNION ALL
         SELECT updated_at FROM playoff_rank WHERE user_id = ?1 AND season_id = ?2)";

/// Parameters: user, season, expected version. Deletes nothing unless the
/// expectation is null (unconditional) or equals the player's current version
/// (as in [`PICKS_VERSION`], the empty string when they have neither), so a
/// refused save deletes from neither table.
pub const DELETE_PICKS: &str = "DELETE FROM pick WHERE user_id = ?1 AND season_id = ?2
     AND (?3 IS NULL OR ?3 = IFNULL((SELECT max(updated_at) FROM (
         SELECT updated_at FROM pick WHERE user_id = ?1 AND season_id = ?2
         UNION ALL
         SELECT updated_at FROM playoff_rank WHERE user_id = ?1 AND season_id = ?2)), ''))";

/// Parameters as [`DELETE_PICKS`].
pub const DELETE_RANKS: &str = "DELETE FROM playoff_rank WHERE user_id = ?1 AND season_id = ?2
     AND (?3 IS NULL OR ?3 = IFNULL((SELECT max(updated_at) FROM (
         SELECT updated_at FROM pick WHERE user_id = ?1 AND season_id = ?2
         UNION ALL
         SELECT updated_at FROM playoff_rank WHERE user_id = ?1 AND season_id = ?2)), ''))";

/// True while no row of a player's season carries a version other than ?3. Two
/// range seeks on the `updated_at` indexes stand in for `<>`, which would walk
/// every row of the player's season; D1 bills rows scanned.
macro_rules! no_other_version {
    () => {
        "NOT EXISTS (SELECT 1 FROM pick WHERE user_id = ?1 AND season_id = ?2 AND updated_at < ?3)
       AND NOT EXISTS (SELECT 1 FROM pick WHERE user_id = ?1 AND season_id = ?2 AND updated_at > ?3)
       AND NOT EXISTS (SELECT 1 FROM playoff_rank WHERE user_id = ?1 AND season_id = ?2 AND updated_at < ?3)
       AND NOT EXISTS (SELECT 1 FROM playoff_rank WHERE user_id = ?1 AND season_id = ?2 AND updated_at > ?3)"
    };
}

/// Parameters: user, season, new version, the picks as a JSON array of
/// [`crate::model::Pick`]s. Inserts only while no row of another version is
/// left, so a refused delete stops the inserts too.
pub const INSERT_PICKS: &str = concat!(
    "INSERT INTO pick (user_id, game_id, season_id, slot_id, confidence, updated_at)
     SELECT ?1, json_extract(j.value, '$.game_id'), ?2, json_extract(j.value, '$.slot_id'),
            json_extract(j.value, '$.confidence'), ?3
     FROM json_each(?4) j
     WHERE ",
    no_other_version!()
);

/// Parameters: user, season, new version, the ranking as a JSON array of
/// [`crate::model::PlayoffRank`]s; guarded like [`INSERT_PICKS`].
pub const INSERT_RANKS: &str = concat!(
    "INSERT INTO playoff_rank (user_id, season_id, team_season_id, rank, updated_at)
     SELECT ?1, ?2, json_extract(j.value, '$.team_season_id'), json_extract(j.value, '$.rank'), ?3
     FROM json_each(?4) j
     WHERE ",
    no_other_version!()
);

pub const PLAYOFF_STATUS_FOR_SEASON: &str =
    "SELECT user_id, playoff_done_at IS NOT NULL AS done, playoff_moves AS moves FROM player_season WHERE season_id = ?1 ORDER BY user_id";

/// Parameters: user, season, new version, ranking changed (0 or 1), done (0 or 1).
/// Writes only when the new set was; an earlier confirmation keeps its time.
pub const SAVE_PLAYOFF_STATUS: &str = "INSERT INTO player_season (user_id, season_id, playoff_done_at, playoff_moves)
     SELECT ?1, ?2, CASE WHEN ?5 THEN ?3 END, ?4
     WHERE EXISTS (SELECT 1 FROM pick WHERE user_id = ?1 AND season_id = ?2 AND updated_at = ?3
                   UNION ALL
                   SELECT 1 FROM playoff_rank WHERE user_id = ?1 AND season_id = ?2 AND updated_at = ?3)
     ON CONFLICT (user_id, season_id) DO UPDATE SET
         playoff_done_at = CASE WHEN ?5 THEN COALESCE(playoff_done_at, ?3) END,
         playoff_moves = playoff_moves + ?4";

/// Parameters: season, user, new version. Bumps only when the new set was written.
pub const BUMP_GENERATION_FOR_PICKS: &str = "UPDATE season SET generation = generation + 1
     WHERE id = ?1 AND EXISTS (
         SELECT 1 FROM pick WHERE user_id = ?2 AND season_id = ?1 AND updated_at = ?3
         UNION ALL
         SELECT 1 FROM playoff_rank WHERE user_id = ?2 AND season_id = ?1 AND updated_at = ?3)
     RETURNING generation";

/// Parameters: game, winning slot, source, the scores of slots 0 and 1 (null for none).
pub const UPSERT_RESULT: &str = "INSERT OR REPLACE INTO game_result (game_id, winner_slot_id, source, recorded_at, slot0_score, slot1_score)
     VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), ?4, ?5)";

/// Parameters: now, polls a game gets. The published, real seasons with a game
/// that has kicked off and has no result, and either a feed id or polls left
/// to find one.
pub const FEED_SEASONS: &str = "SELECT DISTINCT s.id, s.year, s.locks_at, s.generation, s.playoff_format, s.practice, s.draft
     FROM season s JOIN game g ON g.season_id = s.id
     WHERE s.draft = 0 AND s.practice = 0 AND g.kickoff_at <= ?1
       AND g.feed_polls < ?2
       AND NOT EXISTS (SELECT 1 FROM game_result r WHERE r.game_id = g.id)";

/// Parameters: season.
pub const FEED_STATES: &str = "SELECT id AS game_id, external_id, feed_polls AS polls, feed_polled_at AS polled_at, feed_flag AS flag
     FROM game WHERE season_id = ?1 ORDER BY id";

/// Parameters: game, polls, last poll, flag, feed id. A feed id is set only where there is none.
pub const SET_FEED_STATE: &str = "UPDATE game SET feed_polls = ?2, feed_polled_at = ?3, feed_flag = ?4, external_id = COALESCE(external_id, ?5) WHERE id = ?1";

/// Parameters: month.
pub const FEED_CALLS: &str = "SELECT calls FROM feed_call WHERE month = ?1";

/// Parameters: month, now, the month's call limit, the latest time the month's
/// previous call may have been made. Counts a call and returns the new total,
/// or returns no row when the limit is reached or the previous call is too recent.
pub const RESERVE_FEED_CALL: &str = "INSERT INTO feed_call (month, calls, last_call_at) VALUES (?1, 1, ?2)
     ON CONFLICT (month) DO UPDATE SET calls = calls + 1, last_call_at = ?2
     WHERE calls < ?3 AND last_call_at <= ?4
     RETURNING calls";

pub const BACKUP_STATUS: &str = "SELECT last_attempt_at, last_success_at, last_error FROM backup_status WHERE id = 1";

/// Parameters: attempt time, success time (null for a failed run, which keeps the earlier one), error (null after a success).
pub const RECORD_BACKUP: &str = "INSERT INTO backup_status (id, last_attempt_at, last_success_at, last_error) VALUES (1, ?1, ?2, ?3)
     ON CONFLICT (id) DO UPDATE SET last_attempt_at = excluded.last_attempt_at,
         last_success_at = COALESCE(excluded.last_success_at, last_success_at), last_error = excluded.last_error";

/// Parameters: game.
pub const DELETE_RESULT: &str = "DELETE FROM game_result WHERE game_id = ?1";

pub const BUMP_GENERATION: &str =
    "UPDATE season SET generation = generation + 1 WHERE id = ?1 RETURNING generation";

pub const PUBLISH_SEASON: &str = "UPDATE season SET draft = 0, generation = generation + 1
     WHERE year = ?1 AND draft = 1 RETURNING generation";

pub const DELETE_DRAFT: &str = "DELETE FROM season WHERE year = ?1 AND draft = 1";

/// A statement parameter.
pub enum Arg {
    Int(i64),
    Text(String),
}

/// A value as the JSON text a statement's `json_each` expands.
pub fn json(v: &impl Serialize) -> String {
    serde_json::to_string(v).expect("documents serialise")
}

fn json_arg(v: &impl Serialize) -> Arg {
    Arg::Text(json(v))
}

/// The statements that replace a year's draft season with `doc`, in order,
/// with their arguments. Rows are found by slug and year rather than id, so
/// the whole set runs as one batch of a fixed length however large the
/// season is, and the document's JSON is expanded by `json_each`.
pub fn replace_draft(doc: &SeasonDoc, created_at: &str) -> Vec<(&'static str, Vec<Arg>)> {
    let year = || Arg::Int(doc.year.into());
    let format = if doc.playoff_format == PlayoffFormat::Rank { "rank" } else { "fixed" };
    vec![
        (DELETE_DRAFT, vec![year()]),
        (
            INSERT_DRAFT_SEASON,
            vec![year(), Arg::Text(doc.locks_at.clone().expect("validated")), Arg::Text(format.into()), Arg::Int(doc.practice.into()), Arg::Text(created_at.into())],
        ),
        (INSERT_NEW_EVENTS, vec![json_arg(&doc.new_bowls)]),
        (INSERT_NEW_TEAMS, vec![json_arg(&doc.new_teams)]),
        (INSERT_DRAFT_TEAM_SEASONS, vec![year(), json_arg(&doc.teams)]),
        (INSERT_DRAFT_GAMES, vec![year(), json_arg(&doc.games)]),
        (INSERT_DRAFT_SLOTS, vec![year(), json_arg(&doc.games)]),
    ]
}

const INSERT_DRAFT_SEASON: &str = "INSERT INTO season (year, locks_at, playoff_format, practice, draft, generation, created_at)
     VALUES (?1, ?2, ?3, ?4, 1, 1, ?5)";

const INSERT_NEW_EVENTS: &str = "INSERT OR IGNORE INTO event (slug, name) SELECT key, value FROM json_each(?1)";

const INSERT_NEW_TEAMS: &str = "INSERT OR IGNORE INTO team (slug, name, mascot, color, alt_color)
     SELECT key, json_extract(value, '$.name'), json_extract(value, '$.mascot'),
            json_extract(value, '$.color'), json_extract(value, '$.alt_color')
     FROM json_each(?1)";

const INSERT_DRAFT_TEAM_SEASONS: &str = "INSERT INTO team_season (season_id, team_id, rank, record)
     SELECT s.id, t.id, json_extract(j.value, '$.rank'), json_extract(j.value, '$.record')
     FROM season s, json_each(?2) j JOIN team t ON t.slug = j.key
     WHERE s.year = ?1";

const INSERT_DRAFT_GAMES: &str = "INSERT INTO game (season_id, event_id, display_name, kickoff_at, fixed_wager, playoff, external_id)
     SELECT s.id, e.id, json_extract(g.value, '$.name'), json_extract(g.value, '$.kickoff_at'),
            json_extract(g.value, '$.fixed_wager'), COALESCE(json_extract(g.value, '$.playoff'), 0),
            json_extract(g.value, '$.external_id')
     FROM season s, json_each(?2) g JOIN event e ON e.slug = json_extract(g.value, '$.bowl')
     WHERE s.year = ?1";

const INSERT_DRAFT_SLOTS: &str = "INSERT INTO game_slot (game_id, slot_index, team_season_id, feeder_game_id, seed)
     SELECT gm.id, sl.key, ts.id, fg.id, json_extract(sl.value, '$.seed')
     FROM season s
     JOIN json_each(?2) g
     JOIN json_each(g.value, '$.slots') sl
     JOIN event ge ON ge.slug = json_extract(g.value, '$.bowl')
     JOIN game gm ON gm.season_id = s.id AND gm.event_id = ge.id
     LEFT JOIN team t ON t.slug = json_extract(sl.value, '$.team')
     LEFT JOIN team_season ts ON ts.season_id = s.id AND ts.team_id = t.id
     LEFT JOIN event fe ON fe.slug = json_extract(sl.value, '$.winner_of')
     LEFT JOIN game fg ON fg.season_id = s.id AND fg.event_id = fe.id
     WHERE s.year = ?1";

pub const ALL: &[&str] = &[
    SEASONS,
    SEASON_BY_YEAR,
    ARCHIVE_GAMES,
    ARCHIVE_SLOTS,
    ARCHIVE_RESULTS,
    ARCHIVE_PICKS,
    ARCHIVE_PLAYOFF_RANKS,
    GAMES_FOR_SEASON,
    SLOTS_FOR_SEASON,
    TEAM_SEASONS_FOR_SEASON,
    EVENTS,
    RESULTS_FOR_SEASON,
    PICKS_FOR_SEASON,
    PICKS_FOR_PLAYER,
    PLAYOFF_RANKS_FOR_PLAYER,
    USER_BY_EMAIL_HASH,
    USERS,
    RENAME_USER,
    FEATURE_REQUESTS,
    ADD_FEATURE_REQUEST,
    INGEST_FEATURE_REQUEST,
    PLAYOFF_RANKS_FOR_SEASON,
    PICKS_VERSION,
    DELETE_PICKS,
    DELETE_RANKS,
    INSERT_PICKS,
    INSERT_RANKS,
    PLAYOFF_STATUS_FOR_SEASON,
    SAVE_PLAYOFF_STATUS,
    BUMP_GENERATION_FOR_PICKS,
    UPSERT_RESULT,
    FEED_SEASONS,
    FEED_STATES,
    SET_FEED_STATE,
    FEED_CALLS,
    RESERVE_FEED_CALL,
    BUMP_GENERATION,
    TEAMS,
    PUBLISH_SEASON,
    DELETE_DRAFT,
    INSERT_DRAFT_SEASON,
    INSERT_NEW_EVENTS,
    INSERT_NEW_TEAMS,
    INSERT_DRAFT_TEAM_SEASONS,
    INSERT_DRAFT_GAMES,
    INSERT_DRAFT_SLOTS,
];
