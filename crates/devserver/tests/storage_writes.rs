use std::env;
use std::fs;

use pickem_core::{GameId, GameResult, Pick, PickChanges, PlayoffRank, PlayoffSave, PlayoffStatus, ResultSource, SeasonId, SlotId, Storage, TeamSeasonId, UserId};
use pickem_devserver::create;

fn pick(game: i64, slot: i64, confidence: u32) -> Pick {
    Pick {
        user_id: UserId(1),
        game_id: GameId(game),
        season_id: SeasonId(1),
        slot_id: Some(SlotId(slot)),
        confidence: Some(confidence),
    }
}

fn rank(team: i64, rank: u32) -> PlayoffRank {
    PlayoffRank { user_id: UserId(1), team_season_id: TeamSeasonId(team), rank }
}

#[test]
fn writes_bump_the_generation_and_failed_writes_change_nothing() {
    let path = env::temp_dir().join(format!("pickem-writes-{}.sqlite3", std::process::id()));
    let _ = fs::remove_file(&path);
    let storage = create(&path).unwrap();
    storage
        .conn
        .execute_batch(
            "INSERT INTO app_user (id, display_name, created_at) VALUES (1, 'p', '2024-01-01T00:00:00Z');
             INSERT INTO season (id, year, locks_at, created_at) VALUES (1, 2024, '2024-12-01T00:00:00Z', '2024-01-01T00:00:00Z');
             INSERT INTO event (id, slug, name) VALUES (1, 'a', 'A'), (2, 'b', 'B');
             INSERT INTO team (id, slug, name) VALUES (1, 't', 'T'), (2, 'u', 'U');
             INSERT INTO team_season (id, season_id, team_id) VALUES (1, 1, 1), (2, 1, 2);
             INSERT INTO game (id, season_id, event_id, kickoff_at) VALUES (1, 1, 1, '2024-12-20T00:00:00Z'), (2, 1, 2, '2024-12-21T00:00:00Z');
             INSERT INTO game_slot (id, game_id, slot_index, team_season_id) VALUES (1, 1, 0, 1), (2, 2, 0, 1);",
        )
        .unwrap();

    let version = || pollster::block_on(storage.picks_version(UserId(1), SeasonId(1))).unwrap();
    let ranks = || pollster::block_on(storage.playoff_ranks_for_season(SeasonId(1))).unwrap();
    let stored = || pollster::block_on(storage.picks_for_season(SeasonId(1))).unwrap();
    let status = || pollster::block_on(storage.playoff_status_for_season(SeasonId(1))).unwrap();
    // As the route saves: the difference from the stored set, against `base`.
    let save = |picks: &[Pick], new_ranks: &[PlayoffRank], playoff: PlayoffSave, v: &str, base: &str| {
        let was_done = status().iter().any(|s| s.done);
        let changes = PickChanges::between(&stored(), &ranks(), was_done, picks, new_ranks, playoff).expect("something to write");
        pollster::block_on(storage.save_picks(UserId(1), SeasonId(1), &changes, v, base))
    };
    let quiet = PlayoffSave { done: false, changed: false };
    let replace_with = |picks: &[Pick], new_ranks: &[PlayoffRank], v: &str, base: &str| save(picks, new_ranks, quiet, v, base);
    let replace = |picks: &[Pick], v: &str, base: &str| replace_with(picks, &[], v, base);
    let good = [pick(1, 1, 1), pick(2, 2, 2)];
    assert_eq!(replace(&good, "v1", "").unwrap(), Some(2));
    assert_eq!(version().as_deref(), Some("v1"));
    assert_eq!(pollster::block_on(storage.picks_for_player(UserId(1), SeasonId(1))).unwrap(), good);
    assert!(pollster::block_on(storage.picks_for_player(UserId(2), SeasonId(1))).unwrap().is_empty());

    // A stale or wrong base changes nothing: not the picks, version or generation.
    assert_eq!(replace(&[pick(1, 2, 2), pick(2, 1, 1)], "v2", "").unwrap(), None);
    assert_eq!(replace(&[pick(1, 2, 2), pick(2, 1, 1)], "v2", "old").unwrap(), None);
    assert_eq!((version().as_deref(), stored()), (Some("v1"), good.to_vec()));

    // A save that only deletes still moves the version.
    assert_eq!(replace(&good[..1], "v2", "v1").unwrap(), Some(3));
    assert_eq!((version().as_deref(), stored()), (Some("v2"), good[..1].to_vec()));
    assert_eq!(replace(&good, "v3", "v2").unwrap(), Some(4));

    // The same confidence twice violates the per-season unique index; the
    // earlier picks and the generation must survive.
    let bad = [pick(1, 1, 1), pick(2, 2, 1)];
    assert!(replace(&bad, "v4", "v3").is_err());
    assert_eq!(stored(), good);

    // A ranking is saved in the same batch, under the same version and guard.
    assert_eq!(replace_with(&good, &[rank(1, 2), rank(2, 1)], "v6", "v3").unwrap(), Some(5));
    assert_eq!((version().as_deref(), ranks()), (Some("v6"), vec![rank(1, 2), rank(2, 1)]));
    // A stale base changes neither the ranking nor the picks.
    assert_eq!(replace_with(&[pick(1, 2, 2), pick(2, 1, 1)], &[rank(1, 1), rank(2, 2)], "v7", "v3").unwrap(), None);
    assert_eq!((version().as_deref(), ranks(), stored()), (Some("v6"), vec![rank(1, 2), rank(2, 1)], good.to_vec()));
    // Ranks can trade places.
    assert_eq!(replace_with(&good, &[rank(1, 1), rank(2, 2)], "v7", "v6").unwrap(), Some(6));
    assert_eq!((version().as_deref(), ranks()), (Some("v7"), vec![rank(2, 2), rank(1, 1)]));
    // One rank twice is refused by the unique index and rolls the whole save back.
    assert!(replace_with(&good, &[rank(1, 1), rank(2, 1)], "v8", "v7").is_err());
    assert_eq!((version().as_deref(), ranks()), (Some("v7"), vec![rank(2, 2), rank(1, 1)]));

    // Picks and ranking at different versions: the player's version is the newer
    // one, and a base naming only the older refuses the whole save.
    storage.conn.execute("UPDATE playoff_rank SET updated_at = 'v9'", []).unwrap();
    assert_eq!(version().as_deref(), Some("v9"));
    assert_eq!(replace_with(&good, &[rank(1, 2), rank(2, 1)], "v91", "v7").unwrap(), None);
    assert_eq!((version().as_deref(), ranks()), (Some("v9"), vec![rank(2, 2), rank(1, 1)]));

    // The status is written with the set and refused with it: a confirmation, and a count of changed rankings.
    let confirm = |done: bool, changed: bool, order: [u32; 2], v: &str, base: &str| {
        save(&good, &[rank(1, order[0]), rank(2, order[1])], PlayoffSave { done, changed }, v, base).unwrap()
    };
    let user = |done, moves| vec![PlayoffStatus { user_id: UserId(1), done, moves }];
    assert_eq!(confirm(true, false, [2, 1], "v91", "v9"), Some(7));
    assert_eq!(status(), user(true, 0));
    assert_eq!(confirm(false, true, [1, 2], "v92", "old"), None);
    assert_eq!(status(), user(true, 0));
    assert_eq!(confirm(true, true, [1, 2], "v92", "v91"), Some(8));
    assert_eq!(confirm(true, true, [2, 1], "v93", "v92"), Some(9));
    assert_eq!(confirm(false, false, [2, 1], "v94", "v93"), Some(10));
    assert_eq!((version().as_deref(), status()), (Some("v94"), user(false, 2)));

    let result = GameResult { game_id: GameId(1), winner_slot_id: SlotId(1), source: ResultSource::Manual, scores: None };
    assert_eq!(pollster::block_on(storage.record_result(SeasonId(1), result)).unwrap(), 11);
    assert_eq!(pollster::block_on(storage.results_for_season(SeasonId(1))).unwrap(), vec![result]);
    fs::remove_file(path).unwrap();
}

#[test]
fn feature_requests_stop_at_the_limit_and_keep_the_first_ingest_time() {
    let storage = create(std::path::Path::new(":memory:")).unwrap();
    storage.conn.execute_batch("INSERT INTO app_user (id, display_name, created_at) VALUES (1, 'p', 't'), (2, 'q', 't');").unwrap();
    let at = |s: &str| s.parse().unwrap();
    let add = |user: i64, limit| pollster::block_on(storage.add_feature_request(UserId(user), "idea", at("2024-01-01T00:00:00Z"), limit)).unwrap();
    assert_eq!(add(1, 2), Some(1));
    assert_eq!(add(1, 2), Some(2));
    assert_eq!(add(1, 2), None);
    assert_eq!(add(2, 2), Some(3));

    let ingest = |id, time| pollster::block_on(storage.ingest_feature_request(id, at(time))).unwrap();
    assert!(ingest(1, "2024-02-01T00:00:00Z"));
    assert!(ingest(1, "2024-03-01T00:00:00Z"));
    assert!(!ingest(9, "2024-03-01T00:00:00Z"));
    let list = |user, new_only| pollster::block_on(storage.feature_requests(user, new_only)).unwrap();
    let all = list(None, false);
    assert_eq!(all.iter().map(|r| r.id).collect::<Vec<_>>(), [3, 2, 1]);
    assert_eq!(all[2].ingested_at.as_deref(), Some("2024-02-01T00:00:00Z"));
    assert_eq!(list(None, true).len(), 2);
    assert_eq!(list(Some(UserId(2)), false).len(), 1);
}

#[test]
fn names_stay_unique_ignoring_case_and_spaces_and_a_player_may_recase_their_own() {
    let storage = create(std::path::Path::new(":memory:")).unwrap();
    storage.conn.execute_batch("INSERT INTO app_user (id, display_name, created_at) VALUES (1, 'Ann', 't'), (2, 'Bo', 't');").unwrap();
    let rename = |user: i64, name: &str| pollster::block_on(storage.rename_user(UserId(user), name)).unwrap();
    assert!(!rename(2, "ann"));
    assert!(!rename(2, " ANN "));
    assert!(rename(1, "ANN"));
    assert!(rename(2, "Bo Peep"));
    let names: Vec<String> = pollster::block_on(storage.users()).unwrap().into_iter().map(|u| u.display_name).collect();
    assert_eq!(names, ["ANN", "Bo Peep"]);
}
