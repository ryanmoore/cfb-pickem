use std::fs;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use pickem_core::sql;
use pickem_core::{
    email_hash, Archive, BackupStatus, EmailHash, Event, EventId, FeatureRequest, FeedFlag, FeedState, FeedUpdate, Game, GameId, GameResult, GameSlot, Pick, PickChanges, PickDeadline, PlayoffFormat, PlayoffRank, PlayoffStatus, ResultSource, SeasonId, Season, SlotId, TeamSeason,
    SlotSource, SeasonDoc, Storage, Team, TeamId, TeamSeasonId, User, UserId,
};
use rusqlite::types::{Type, Value};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};

fn migrations_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations")
}

/// Create a fresh database at `path` with every migration applied.
pub fn create(path: &Path) -> rusqlite::Result<SqliteStorage> {
    let conn = Connection::open(path)?;
    let mut files: Vec<_> = fs::read_dir(migrations_dir())
        .expect("migrations directory")
        .map(|e| e.expect("migration entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "sql"))
        .collect();
    files.sort();
    for file in files {
        conn.execute_batch(&fs::read_to_string(file).expect("readable migration"))?;
    }
    Ok(SqliteStorage { conn })
}

pub struct SqliteStorage {
    pub conn: Connection,
}

impl SqliteStorage {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        // Off by default per connection; D1 always enforces them, and a draft's
        // deletion relies on the cascade.
        conn.pragma_update(None, "foreign_keys", true)?;
        Ok(Self { conn })
    }

    fn all<T>(&self, sql: &str, ids: &str, row: fn(&Row) -> rusqlite::Result<T>) -> rusqlite::Result<Vec<T>> {
        self.conn.prepare(sql)?.query_map([ids], row)?.collect()
    }

    /// Set the digest of the account imported from `legacy_username`, so it
    /// can sign in. Returns the digest, which is also what to write to the
    /// same column in D1.
    pub fn attach_email(
        &self,
        key: &[u8],
        legacy_username: &str,
        email: &str,
    ) -> rusqlite::Result<EmailHash> {
        let hash = email_hash(key, email);
        let changed = self.conn.execute(
            "UPDATE app_user SET email_hash = ? WHERE legacy_username = ?",
            params![hash.as_str(), legacy_username],
        )?;
        if changed == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(hash)
    }
}

fn timestamp(row: &Row, idx: usize) -> rusqlite::Result<Timestamp> {
    let text: String = row.get(idx)?;
    text.parse::<Timestamp>()
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, e.to_string().into()))
}

impl Storage for SqliteStorage {
    type Error = rusqlite::Error;

    async fn seasons(&self) -> Result<Vec<Season>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::SEASONS)?;
        let seasons = stmt.query_map([], season_row)?;
        seasons.collect()
    }

    async fn season_by_year(&self, year: u16) -> Result<Option<Season>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::SEASON_BY_YEAR)?;
        let mut rows = stmt.query([year])?;
        rows.next()?.map(season_row).transpose()
    }

    async fn games_for_season(&self, season: SeasonId) -> Result<Vec<Game>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::GAMES_FOR_SEASON)?;
        let games = stmt.query_map([season.0], game_row)?;
        games.collect()
    }

    async fn slots_for_season(&self, season: SeasonId) -> Result<Vec<GameSlot>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::SLOTS_FOR_SEASON)?;
        let slots = stmt.query_map([season.0], slot_row)?;
        slots.collect()
    }

    async fn team_seasons_for_season(&self, season: SeasonId) -> Result<Vec<TeamSeason>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::TEAM_SEASONS_FOR_SEASON)?;
        let rows = stmt.query_map([season.0], |r| {
            Ok(TeamSeason {
                id: TeamSeasonId(r.get(0)?),
                name: r.get(1)?,
                mascot: r.get(2)?,
                color: r.get(3)?,
                alt_color: r.get(4)?,
                rank: r.get(5)?,
                record: r.get(6)?,
            })
        })?;
        rows.collect()
    }

    async fn events(&self) -> Result<Vec<Event>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::EVENTS)?;
        let rows = stmt.query_map([], |r| Ok(Event { id: EventId(r.get(0)?), slug: r.get(1)?, name: r.get(2)? }))?;
        rows.collect()
    }

    async fn teams(&self) -> Result<Vec<Team>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::TEAMS)?;
        let rows = stmt.query_map([], |r| Ok(Team { id: TeamId(r.get(0)?), slug: r.get(1)?, name: r.get(2)? }))?;
        rows.collect()
    }

    async fn results_for_season(&self, season: SeasonId) -> Result<Vec<GameResult>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::RESULTS_FOR_SEASON)?;
        let results = stmt.query_map([season.0], result_row)?;
        results.collect()
    }

    async fn picks_for_season(&self, season: SeasonId) -> Result<Vec<Pick>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::PICKS_FOR_SEASON)?;
        let picks = stmt.query_map([season.0], pick_row)?;
        picks.collect()
    }

    async fn playoff_ranks_for_season(&self, season: SeasonId) -> Result<Vec<PlayoffRank>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::PLAYOFF_RANKS_FOR_SEASON)?;
        let ranks = stmt.query_map([season.0], rank_row)?;
        ranks.collect()
    }

    async fn playoff_status_for_season(&self, season: SeasonId) -> Result<Vec<PlayoffStatus>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::PLAYOFF_STATUS_FOR_SEASON)?;
        let rows = stmt.query_map([season.0], |r| Ok(PlayoffStatus { user_id: UserId(r.get(0)?), done: r.get(1)?, moves: r.get(2)? }))?;
        rows.collect()
    }

    async fn picks_for_player(&self, user: UserId, season: SeasonId) -> Result<Vec<Pick>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::PICKS_FOR_PLAYER)?;
        let picks = stmt.query_map([user.0, season.0], pick_row)?;
        picks.collect()
    }

    async fn playoff_ranks_for_player(&self, user: UserId, season: SeasonId) -> Result<Vec<PlayoffRank>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::PLAYOFF_RANKS_FOR_PLAYER)?;
        let ranks = stmt.query_map([user.0, season.0], rank_row)?;
        ranks.collect()
    }

    async fn archive(&self, seasons: &[SeasonId]) -> Result<Archive, Self::Error> {
        let ids = sql::json(&seasons);
        Ok(Archive {
            games: self.all(sql::ARCHIVE_GAMES, &ids, game_row)?,
            slots: self.all(sql::ARCHIVE_SLOTS, &ids, slot_row)?,
            results: self.all(sql::ARCHIVE_RESULTS, &ids, result_row)?,
            picks: self.all(sql::ARCHIVE_PICKS, &ids, pick_row)?,
            ranks: self.all(sql::ARCHIVE_PLAYOFF_RANKS, &ids, rank_row)?,
        })
    }

    async fn user_by_email_hash(&self, hash: &EmailHash) -> Result<Option<User>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::USER_BY_EMAIL_HASH)?;
        let mut rows = stmt.query([hash.as_str()])?;
        rows.next()?.map(user_row).transpose()
    }

    async fn users(&self) -> Result<Vec<User>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::USERS)?;
        let users = stmt.query_map([], user_row)?;
        users.collect()
    }

    async fn picks_version(&self, user: UserId, season: SeasonId) -> Result<Option<String>, Self::Error> {
        self.conn.query_row(sql::PICKS_VERSION, params![user.0, season.0], |r| r.get(0))
    }

    async fn save_picks(
        &self,
        user: UserId,
        season: SeasonId,
        changes: &PickChanges,
        version: &str,
        base: &str,
    ) -> Result<Option<u64>, Self::Error> {
        let tx = self.conn.unchecked_transaction()?;
        let write = |statement: &str, rows: String| tx.execute(statement, params![user.0, season.0, version, base, rows]);
        write(sql::VACATE_PICKS, sql::json(&changes.moved_games))?;
        write(sql::VACATE_RANKS, sql::json(&changes.moved_teams))?;
        write(sql::UPSERT_PICKS, sql::json(&changes.picks))?;
        write(sql::UPSERT_RANKS, sql::json(&changes.ranks))?;
        write(sql::DELETE_PICKS, sql::json(&changes.removed_games))?;
        write(sql::DELETE_RANKS, sql::json(&changes.removed_teams))?;
        let playoff = changes.playoff;
        tx.execute(sql::SAVE_PLAYOFF_STATUS, params![user.0, season.0, version, playoff.changed, playoff.done])?;
        let generation = tx
            .query_row(sql::BUMP_GENERATION_FOR_PICKS, params![season.0, user.0, version], |r| r.get(0))
            .optional()?;
        tx.commit()?;
        Ok(generation)
    }

    async fn replace_draft(&self, doc: &SeasonDoc, created_at: Timestamp) -> Result<(), Self::Error> {
        let tx = self.conn.unchecked_transaction()?;
        for (statement, args) in sql::replace_draft(doc, &sql::stamp(created_at)) {
            let args = args.into_iter().map(|a| match a {
                sql::Arg::Int(n) => Value::Integer(n),
                sql::Arg::Text(t) => Value::Text(t),
            });
            tx.execute(statement, params_from_iter(args))?;
        }
        tx.commit()
    }

    async fn publish_season(&self, year: u16) -> Result<Option<u64>, Self::Error> {
        self.conn.query_row(sql::PUBLISH_SEASON, [year], |r| r.get(0)).optional()
    }

    async fn delete_draft(&self, year: u16) -> Result<(), Self::Error> {
        self.conn.execute(sql::DELETE_DRAFT, [year]).map(drop)
    }

    async fn rename_user(&self, user: UserId, name: &str) -> Result<bool, Self::Error> {
        Ok(self.conn.query_row(sql::RENAME_USER, params![user.0, name], |_| Ok(())).optional()?.is_some())
    }

    async fn feature_requests(&self, user: Option<UserId>, new_only: bool) -> Result<Vec<FeatureRequest>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::FEATURE_REQUESTS)?;
        let rows = stmt.query_map(params![user.map(|u| u.0), new_only], feature_request_row)?;
        rows.collect()
    }

    async fn add_feature_request(&self, user: UserId, body: &str, created_at: Timestamp, limit: u32) -> Result<Option<i64>, Self::Error> {
        self.conn.query_row(sql::ADD_FEATURE_REQUEST, params![user.0, body, sql::stamp(created_at), limit], |r| r.get(0)).optional()
    }

    async fn ingest_feature_request(&self, id: i64, at: Timestamp) -> Result<bool, Self::Error> {
        Ok(self.conn.query_row(sql::INGEST_FEATURE_REQUEST, params![id, sql::stamp(at)], |_| Ok(())).optional()?.is_some())
    }

    async fn pick_deadlines(&self) -> Result<Vec<PickDeadline>, Self::Error> {
        let mut stmt = self.conn.prepare(sql::PICK_DEADLINES)?;
        let rows = stmt.query_map([], |r| Ok(PickDeadline { season_id: SeasonId(r.get(0)?), user_id: UserId(r.get(1)?), deadline_at: timestamp(r, 2)? }))?;
        rows.collect()
    }

    async fn set_pick_deadline(&self, season: SeasonId, user: UserId, at: Timestamp) -> Result<(), Self::Error> {
        self.conn.execute(sql::SET_PICK_DEADLINE, params![season.0, user.0, sql::stamp(at)]).map(drop)
    }

    async fn remove_pick_deadline(&self, season: SeasonId, user: UserId) -> Result<bool, Self::Error> {
        Ok(self.conn.query_row(sql::REMOVE_PICK_DEADLINE, params![season.0, user.0], |_| Ok(())).optional()?.is_some())
    }

    async fn backup_status(&self) -> Result<Option<BackupStatus>, Self::Error> {
        self.conn
            .query_row(sql::BACKUP_STATUS, [], |r| {
                Ok(BackupStatus {
                    last_attempt: timestamp(r, 0)?,
                    last_success: r.get::<_, Option<String>>(1)?.map(|_| timestamp(r, 1)).transpose()?,
                    last_error: r.get(2)?,
                })
            })
            .optional()
    }

    async fn record_backup(&self, attempted: Timestamp, outcome: Result<Timestamp, &str>) -> Result<(), Self::Error> {
        let (succeeded, error) = match outcome {
            Ok(at) => (Some(sql::stamp(at)), None),
            Err(e) => (None, Some(e)),
        };
        self.conn.execute(sql::RECORD_BACKUP, params![sql::stamp(attempted), succeeded, error]).map(drop)
    }

    async fn record_result(&self, season: SeasonId, result: GameResult) -> Result<u64, Self::Error> {
        let tx = self.conn.unchecked_transaction()?;
        upsert_result(&tx, &result)?;
        let generation = bump_generation(&tx, season)?;
        tx.commit()?;
        Ok(generation)
    }

    async fn clear_result(&self, season: SeasonId, game: GameId) -> Result<u64, Self::Error> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(sql::DELETE_RESULT, params![game.0])?;
        let generation = bump_generation(&tx, season)?;
        tx.commit()?;
        Ok(generation)
    }

    async fn feed_seasons(&self, now: Timestamp, max_polls: u32) -> Result<Vec<Season>, Self::Error> {
        self.conn.prepare(sql::FEED_SEASONS)?.query_map(params![sql::stamp(now), max_polls], season_row)?.collect()
    }

    async fn feed_states(&self, season: SeasonId) -> Result<Vec<FeedState>, Self::Error> {
        self.conn
            .prepare(sql::FEED_STATES)?
            .query_map([season.0], |r| {
                Ok(FeedState {
                    game_id: GameId(r.get(0)?),
                    external_id: r.get(1)?,
                    polls: r.get(2)?,
                    polled_at: r.get::<_, Option<String>>(3)?.map(|_| timestamp(r, 3)).transpose()?,
                    flag: r.get::<_, Option<String>>(4)?.as_deref().and_then(FeedFlag::from_stored),
                })
            })?
            .collect()
    }

    async fn reserve_feed_call(&self, month: &str, now: Timestamp, limit: u32, not_after: Timestamp) -> Result<bool, Self::Error> {
        let args = params![month, sql::stamp(now), limit, sql::stamp(not_after)];
        Ok(self.conn.query_row(sql::RESERVE_FEED_CALL, args, |_| Ok(())).optional()?.is_some())
    }

    async fn feed_calls(&self, month: &str) -> Result<u32, Self::Error> {
        Ok(self.conn.query_row(sql::FEED_CALLS, [month], |r| r.get(0)).optional()?.unwrap_or(0))
    }

    async fn apply_feed(&self, season: SeasonId, updates: &[FeedUpdate]) -> Result<(), Self::Error> {
        let tx = self.conn.unchecked_transaction()?;
        for u in updates {
            if let Some(result) = &u.result {
                upsert_result(&tx, result)?;
            }
            let s = &u.state;
            tx.execute(sql::SET_FEED_STATE, params![s.game_id.0, s.polls, s.polled_at.map(sql::stamp), s.flag.map(FeedFlag::as_str), s.external_id])?;
        }
        if updates.iter().any(|u| u.result.is_some()) {
            bump_generation(&tx, season)?;
        }
        tx.commit()
    }
}

fn season_row(r: &Row) -> rusqlite::Result<Season> {
    Ok(Season {
        id: SeasonId(r.get(0)?),
        year: r.get(1)?,
        locks_at: timestamp(r, 2)?,
        generation: r.get(3)?,
        playoff_format: PlayoffFormat::from_stored(&r.get::<_, String>(4)?),
        practice: r.get(5)?,
        draft: r.get(6)?,
    })
}

fn game_row(r: &Row) -> rusqlite::Result<Game> {
    Ok(Game {
        id: GameId(r.get(0)?),
        season_id: SeasonId(r.get(1)?),
        event_id: EventId(r.get(2)?),
        display_name: r.get(3)?,
        kickoff_at: timestamp(r, 4)?,
        fixed_wager: r.get(5)?,
        playoff: r.get(6)?,
    })
}

fn slot_row(r: &Row) -> rusqlite::Result<GameSlot> {
    let team: Option<i64> = r.get(3)?;
    let feeder: Option<i64> = r.get(4)?;
    Ok(GameSlot {
        id: SlotId(r.get(0)?),
        game_id: GameId(r.get(1)?),
        slot_index: r.get(2)?,
        source: match (team, feeder) {
            (Some(t), None) => SlotSource::Team { team_season_id: TeamSeasonId(t) },
            (None, Some(g)) => SlotSource::WinnerOf { game_id: GameId(g) },
            _ => unreachable!("game_slot CHECK admits exactly one source"),
        },
        seed: r.get(5)?,
    })
}

fn result_row(r: &Row) -> rusqlite::Result<GameResult> {
    Ok(GameResult {
        game_id: GameId(r.get(0)?),
        winner_slot_id: SlotId(r.get(1)?),
        source: match r.get::<_, String>(2)?.as_str() {
            "manual" => ResultSource::Manual,
            "feed" => ResultSource::Feed,
            _ => ResultSource::Import,
        },
        scores: r.get::<_, Option<u32>>(3)?.zip(r.get::<_, Option<u32>>(4)?).map(|(a, b)| [a, b]),
    })
}

fn upsert_result(tx: &rusqlite::Transaction, r: &GameResult) -> rusqlite::Result<usize> {
    tx.execute(sql::UPSERT_RESULT, params![r.game_id.0, r.winner_slot_id.0, r.source.as_str(), r.scores.map(|s| s[0]), r.scores.map(|s| s[1])])
}

fn pick_row(r: &Row) -> rusqlite::Result<Pick> {
    Ok(Pick {
        user_id: UserId(r.get(0)?),
        game_id: GameId(r.get(1)?),
        season_id: SeasonId(r.get(2)?),
        slot_id: r.get::<_, Option<i64>>(3)?.map(SlotId),
        confidence: r.get(4)?,
    })
}

fn rank_row(r: &Row) -> rusqlite::Result<PlayoffRank> {
    Ok(PlayoffRank { user_id: UserId(r.get(0)?), team_season_id: TeamSeasonId(r.get(1)?), rank: r.get(2)? })
}

fn feature_request_row(r: &Row) -> rusqlite::Result<FeatureRequest> {
    Ok(FeatureRequest { id: r.get(0)?, display_name: r.get(1)?, body: r.get(2)?, created_at: r.get(3)?, ingested_at: r.get(4)? })
}

fn user_row(r: &Row) -> rusqlite::Result<User> {
    Ok(User {
        id: UserId(r.get(0)?),
        email_hash: r.get::<_, Option<String>>(1)?.map(EmailHash::from_encoded),
        display_name: r.get(2)?,
        is_admin: r.get(3)?,
    })
}

fn bump_generation(tx: &rusqlite::Transaction, season: SeasonId) -> rusqlite::Result<u64> {
    tx.query_row(sql::BUMP_GENERATION, [season.0], |r| r.get(0))
}
