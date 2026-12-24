//! [`Storage`] over a D1 binding.
//!
//! Integers are bound as JS numbers: `JsValue::from(i64)` would produce a
//! BigInt, which D1 rejects.

use jiff::Timestamp;
use pickem_core::sql;
use pickem_core::{
    Archive, BackupStatus, EmailHash, Event, EventId, FeatureRequest, FeedFlag, FeedState, FeedUpdate, Game, GameId, GameResult, GameSlot, Pick, PickChanges, PickDeadline, PlayoffFormat, PlayoffRank, PlayoffStatus, ResultSource, Season, SeasonId, SlotId,
    SlotSource, Storage, Team, TeamId, TeamSeason, TeamSeasonId, User, UserId, SeasonDoc,
};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use wasm_bindgen::JsValue;
use worker::{D1Database, D1PreparedStatement, Error, Result};

pub struct D1Storage(pub D1Database);

fn num(n: i64) -> JsValue {
    JsValue::from_f64(n as f64)
}

/// SQL NULL for none; `JsValue::from(None)` is `undefined`, which D1 refuses.
fn opt(n: Option<u32>) -> JsValue {
    n.map_or(JsValue::NULL, |n| num(n.into()))
}

#[derive(Deserialize)]
struct GenerationRow {
    generation: u64,
}

#[derive(Deserialize)]
struct StatusRow {
    user_id: i64,
    done: i64,
    moves: u32,
}

#[derive(Deserialize)]
struct IdRow {
    id: i64,
}

#[derive(Deserialize)]
struct VersionRow {
    version: Option<String>,
}

fn time(text: &str) -> Result<Timestamp> {
    text.parse()
        .map_err(|e| Error::RustError(format!("bad timestamp {text:?}: {e}")))
}

#[derive(Deserialize)]
struct SeasonRow {
    id: i64,
    year: u16,
    locks_at: String,
    generation: u64,
    playoff_format: String,
    practice: i64,
    draft: i64,
}

impl SeasonRow {
    fn into_season(self) -> Result<Season> {
        Ok(Season {
            id: SeasonId(self.id),
            year: self.year,
            locks_at: time(&self.locks_at)?,
            generation: self.generation,
            playoff_format: PlayoffFormat::from_stored(&self.playoff_format),
            practice: self.practice != 0,
            draft: self.draft != 0,
        })
    }
}

#[derive(Deserialize)]
struct GameRow {
    id: i64,
    season_id: i64,
    event_id: i64,
    display_name: Option<String>,
    kickoff_at: String,
    fixed_wager: Option<u32>,
    playoff: i64,
}

#[derive(Deserialize)]
struct SlotRow {
    id: i64,
    game_id: i64,
    slot_index: u8,
    team_season_id: Option<i64>,
    feeder_game_id: Option<i64>,
    seed: Option<u16>,
}

#[derive(Deserialize)]
struct TeamSeasonRow {
    id: i64,
    name: String,
    mascot: Option<String>,
    color: Option<String>,
    alt_color: Option<String>,
    rank: Option<u32>,
    record: Option<String>,
}

#[derive(Deserialize)]
struct SlugRow {
    id: i64,
    slug: String,
    name: String,
}

#[derive(Deserialize)]
struct ResultRow {
    game_id: i64,
    winner_slot_id: i64,
    source: String,
    slot0_score: Option<u32>,
    slot1_score: Option<u32>,
}

#[derive(Deserialize)]
struct FeedStateRow {
    game_id: i64,
    external_id: Option<i64>,
    polls: u32,
    polled_at: Option<String>,
    flag: Option<String>,
}

#[derive(Deserialize)]
struct BackupRow {
    last_attempt_at: String,
    last_success_at: Option<String>,
    last_error: Option<String>,
}

#[derive(Deserialize)]
struct CallsRow {
    calls: u32,
}

#[derive(Deserialize)]
struct PickRow {
    user_id: i64,
    game_id: i64,
    season_id: i64,
    slot_id: Option<i64>,
    confidence: Option<u32>,
}

#[derive(Deserialize)]
struct RankRow {
    user_id: i64,
    team_season_id: i64,
    rank: u32,
}

#[derive(Deserialize)]
struct UserRow {
    id: i64,
    email_hash: Option<String>,
    display_name: String,
    is_admin: i64,
}

impl From<UserRow> for User {
    fn from(r: UserRow) -> Self {
        User {
            id: UserId(r.id),
            email_hash: r.email_hash.map(EmailHash::from_encoded),
            display_name: r.display_name,
            is_admin: r.is_admin != 0,
        }
    }
}

fn games(rows: Vec<GameRow>) -> Result<Vec<Game>> {
    rows.into_iter()
        .map(|r| {
            Ok(Game {
                id: GameId(r.id),
                season_id: SeasonId(r.season_id),
                event_id: EventId(r.event_id),
                display_name: r.display_name,
                kickoff_at: time(&r.kickoff_at)?,
                fixed_wager: r.fixed_wager,
                playoff: r.playoff != 0,
            })
        })
        .collect()
}

fn slots(rows: Vec<SlotRow>) -> Vec<GameSlot> {
    rows.into_iter()
        .map(|r| GameSlot {
            id: SlotId(r.id),
            game_id: GameId(r.game_id),
            slot_index: r.slot_index,
            source: match (r.team_season_id, r.feeder_game_id) {
                (Some(t), _) => SlotSource::Team { team_season_id: TeamSeasonId(t) },
                (None, Some(g)) => SlotSource::WinnerOf { game_id: GameId(g) },
                (None, None) => unreachable!("game_slot CHECK admits exactly one source"),
            },
            seed: r.seed,
        })
        .collect()
}

fn results(rows: Vec<ResultRow>) -> Vec<GameResult> {
    rows.into_iter()
        .map(|r| GameResult {
            game_id: GameId(r.game_id),
            winner_slot_id: SlotId(r.winner_slot_id),
            source: match r.source.as_str() {
                "manual" => ResultSource::Manual,
                "feed" => ResultSource::Feed,
                _ => ResultSource::Import,
            },
            scores: r.slot0_score.zip(r.slot1_score).map(|(a, b)| [a, b]),
        })
        .collect()
}

fn picks(rows: Vec<PickRow>) -> Vec<Pick> {
    rows.into_iter()
        .map(|r| Pick {
            user_id: UserId(r.user_id),
            game_id: GameId(r.game_id),
            season_id: SeasonId(r.season_id),
            slot_id: r.slot_id.map(SlotId),
            confidence: r.confidence,
        })
        .collect()
}

fn ranks(rows: Vec<RankRow>) -> Vec<PlayoffRank> {
    rows.into_iter()
        .map(|r| PlayoffRank { user_id: UserId(r.user_id), team_season_id: TeamSeasonId(r.team_season_id), rank: r.rank })
        .collect()
}

impl D1Storage {
    fn upsert_result(&self, r: &GameResult) -> Result<D1PreparedStatement> {
        let args = [num(r.game_id.0), num(r.winner_slot_id.0), r.source.as_str().into(), opt(r.scores.map(|s| s[0])), opt(r.scores.map(|s| s[1]))];
        self.0.prepare(sql::UPSERT_RESULT).bind(&args)
    }

    async fn query<T: DeserializeOwned>(&self, sql: &str, args: &[JsValue]) -> Result<Vec<T>> {
        self.0.prepare(sql).bind(args)?.all().await?.results()
    }

    /// Run `statements` as one transaction; the last must be the generation
    /// bump, whose row (absent when it matched no season, or
    /// when a picks save wrote nothing) is returned.
    async fn batch_generation(&self, statements: Vec<D1PreparedStatement>) -> Result<Option<u64>> {
        let results = self.0.batch(statements).await?;
        let rows: Vec<GenerationRow> = results.last().ok_or_else(|| Error::RustError("empty batch".into()))?.results()?;
        Ok(rows.first().map(|r| r.generation))
    }
}

impl Storage for D1Storage {
    type Error = Error;

    async fn seasons(&self) -> Result<Vec<Season>> {
        let rows: Vec<SeasonRow> = self.query(sql::SEASONS, &[]).await?;
        rows.into_iter().map(SeasonRow::into_season).collect()
    }

    async fn season_by_year(&self, year: u16) -> Result<Option<Season>> {
        let rows: Vec<SeasonRow> = self.query(sql::SEASON_BY_YEAR, &[year.into()]).await?;
        rows.into_iter().next().map(SeasonRow::into_season).transpose()
    }

    async fn games_for_season(&self, season: SeasonId) -> Result<Vec<Game>> {
        games(self.query(sql::GAMES_FOR_SEASON, &[num(season.0)]).await?)
    }

    async fn slots_for_season(&self, season: SeasonId) -> Result<Vec<GameSlot>> {
        Ok(slots(self.query(sql::SLOTS_FOR_SEASON, &[num(season.0)]).await?))
    }

    async fn team_seasons_for_season(&self, season: SeasonId) -> Result<Vec<TeamSeason>> {
        let rows: Vec<TeamSeasonRow> = self.query(sql::TEAM_SEASONS_FOR_SEASON, &[num(season.0)]).await?;
        Ok(rows
            .into_iter()
            .map(|r| TeamSeason {
                id: TeamSeasonId(r.id),
                name: r.name,
                mascot: r.mascot,
                color: r.color,
                alt_color: r.alt_color,
                rank: r.rank,
                record: r.record,
            })
            .collect())
    }

    async fn events(&self) -> Result<Vec<Event>> {
        let rows: Vec<SlugRow> = self.query(sql::EVENTS, &[]).await?;
        Ok(rows.into_iter().map(|r| Event { id: EventId(r.id), slug: r.slug, name: r.name }).collect())
    }

    async fn teams(&self) -> Result<Vec<Team>> {
        let rows: Vec<SlugRow> = self.query(sql::TEAMS, &[]).await?;
        Ok(rows.into_iter().map(|r| Team { id: TeamId(r.id), slug: r.slug, name: r.name }).collect())
    }

    async fn results_for_season(&self, season: SeasonId) -> Result<Vec<GameResult>> {
        Ok(results(self.query(sql::RESULTS_FOR_SEASON, &[num(season.0)]).await?))
    }

    async fn picks_for_season(&self, season: SeasonId) -> Result<Vec<Pick>> {
        Ok(picks(self.query(sql::PICKS_FOR_SEASON, &[num(season.0)]).await?))
    }

    async fn playoff_ranks_for_season(&self, season: SeasonId) -> Result<Vec<PlayoffRank>> {
        Ok(ranks(self.query(sql::PLAYOFF_RANKS_FOR_SEASON, &[num(season.0)]).await?))
    }

    async fn picks_for_player(&self, user: UserId, season: SeasonId) -> Result<Vec<Pick>> {
        Ok(picks(self.query(sql::PICKS_FOR_PLAYER, &[num(user.0), num(season.0)]).await?))
    }

    async fn playoff_ranks_for_player(&self, user: UserId, season: SeasonId) -> Result<Vec<PlayoffRank>> {
        Ok(ranks(self.query(sql::PLAYOFF_RANKS_FOR_PLAYER, &[num(user.0), num(season.0)]).await?))
    }

    async fn archive(&self, seasons: &[SeasonId]) -> Result<Archive> {
        let ids = [sql::json(&seasons).into()];
        Ok(Archive {
            games: games(self.query(sql::ARCHIVE_GAMES, &ids).await?)?,
            slots: slots(self.query(sql::ARCHIVE_SLOTS, &ids).await?),
            results: results(self.query(sql::ARCHIVE_RESULTS, &ids).await?),
            picks: picks(self.query(sql::ARCHIVE_PICKS, &ids).await?),
            ranks: ranks(self.query(sql::ARCHIVE_PLAYOFF_RANKS, &ids).await?),
        })
    }

    async fn user_by_email_hash(&self, hash: &EmailHash) -> Result<Option<User>> {
        let rows: Vec<UserRow> = self.query(sql::USER_BY_EMAIL_HASH, &[hash.as_str().into()]).await?;
        Ok(rows.into_iter().next().map(Into::into))
    }

    async fn users(&self) -> Result<Vec<User>> {
        let rows: Vec<UserRow> = self
            .query(sql::USERS, &[]).await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn playoff_status_for_season(&self, season: SeasonId) -> Result<Vec<PlayoffStatus>> {
        let rows: Vec<StatusRow> = self.query(sql::PLAYOFF_STATUS_FOR_SEASON, &[num(season.0)]).await?;
        Ok(rows.into_iter().map(|r| PlayoffStatus { user_id: UserId(r.user_id), done: r.done != 0, moves: r.moves }).collect())
    }

    async fn picks_version(&self, user: UserId, season: SeasonId) -> Result<Option<String>> {
        let rows: Vec<VersionRow> = self.query(sql::PICKS_VERSION, &[num(user.0), num(season.0)]).await?;
        Ok(rows.into_iter().next().and_then(|r| r.version))
    }

    async fn save_picks(
        &self,
        user: UserId,
        season: SeasonId,
        changes: &PickChanges,
        version: &str,
        base: &str,
    ) -> Result<Option<u64>> {
        let write = |statement: &str, rows: String| {
            self.0.prepare(statement).bind(&[num(user.0), num(season.0), version.into(), base.into(), rows.into()])
        };
        let playoff = changes.playoff;
        let status = [num(user.0), num(season.0), version.into(), num(playoff.changed.into()), num(playoff.done.into())];
        let bump = [num(season.0), num(user.0), version.into()];
        let statements = vec![
            write(sql::VACATE_PICKS, sql::json(&changes.moved_games))?,
            write(sql::VACATE_RANKS, sql::json(&changes.moved_teams))?,
            write(sql::UPSERT_PICKS, sql::json(&changes.picks))?,
            write(sql::UPSERT_RANKS, sql::json(&changes.ranks))?,
            write(sql::DELETE_PICKS, sql::json(&changes.removed_games))?,
            write(sql::DELETE_RANKS, sql::json(&changes.removed_teams))?,
            self.0.prepare(sql::SAVE_PLAYOFF_STATUS).bind(&status)?,
            self.0.prepare(sql::BUMP_GENERATION_FOR_PICKS).bind(&bump)?,
        ];
        self.batch_generation(statements).await
    }

    async fn replace_draft(&self, doc: &SeasonDoc, created_at: Timestamp) -> Result<()> {
        let mut statements = Vec::new();
        for (statement, args) in sql::replace_draft(doc, &sql::stamp(created_at)) {
            let args: Vec<JsValue> = args
                .into_iter()
                .map(|a| match a {
                    sql::Arg::Int(n) => num(n),
                    sql::Arg::Text(t) => t.into(),
                })
                .collect();
            statements.push(self.0.prepare(statement).bind(&args)?);
        }
        self.0.batch(statements).await.map(drop)
    }

    async fn publish_season(&self, year: u16) -> Result<Option<u64>> {
        self.batch_generation(vec![self.0.prepare(sql::PUBLISH_SEASON).bind(&[year.into()])?]).await
    }

    async fn delete_draft(&self, year: u16) -> Result<()> {
        self.0.prepare(sql::DELETE_DRAFT).bind(&[year.into()])?.run().await.map(drop)
    }

    async fn rename_user(&self, user: UserId, name: &str) -> Result<bool> {
        let rows: Vec<IdRow> = self.query(sql::RENAME_USER, &[num(user.0), name.into()]).await?;
        Ok(!rows.is_empty())
    }

    async fn feature_requests(&self, user: Option<UserId>, new_only: bool) -> Result<Vec<FeatureRequest>> {
        self.query(sql::FEATURE_REQUESTS, &[user.map_or(JsValue::NULL, |u| num(u.0)), num(new_only.into())]).await
    }

    async fn add_feature_request(&self, user: UserId, body: &str, created_at: Timestamp, limit: u32) -> Result<Option<i64>> {
        let args = [num(user.0), body.into(), sql::stamp(created_at).into(), num(limit.into())];
        let rows: Vec<IdRow> = self.query(sql::ADD_FEATURE_REQUEST, &args).await?;
        Ok(rows.first().map(|r| r.id))
    }

    async fn ingest_feature_request(&self, id: i64, at: Timestamp) -> Result<bool> {
        let rows: Vec<IdRow> = self.query(sql::INGEST_FEATURE_REQUEST, &[num(id), sql::stamp(at).into()]).await?;
        Ok(!rows.is_empty())
    }

    async fn pick_deadlines(&self) -> Result<Vec<PickDeadline>> {
        self.query(sql::PICK_DEADLINES, &[]).await
    }

    async fn set_pick_deadline(&self, season: SeasonId, user: UserId, at: Timestamp) -> Result<()> {
        let args = [num(season.0), num(user.0), sql::stamp(at).into()];
        self.0.prepare(sql::SET_PICK_DEADLINE).bind(&args)?.run().await.map(drop)
    }

    async fn remove_pick_deadline(&self, season: SeasonId, user: UserId) -> Result<bool> {
        let rows: Vec<IdRow> = self.query(sql::REMOVE_PICK_DEADLINE, &[num(season.0), num(user.0)]).await?;
        Ok(!rows.is_empty())
    }

    async fn backup_status(&self) -> Result<Option<BackupStatus>> {
        let rows: Vec<BackupRow> = self.query(sql::BACKUP_STATUS, &[]).await?;
        rows.into_iter()
            .next()
            .map(|r| {
                Ok(BackupStatus {
                    last_attempt: time(&r.last_attempt_at)?,
                    last_success: r.last_success_at.as_deref().map(time).transpose()?,
                    last_error: r.last_error,
                })
            })
            .transpose()
    }

    async fn record_backup(&self, attempted: Timestamp, outcome: core::result::Result<Timestamp, &str>) -> Result<()> {
        let (succeeded, error) = match outcome {
            Ok(at) => (JsValue::from_str(&sql::stamp(at)), JsValue::NULL),
            Err(e) => (JsValue::NULL, JsValue::from_str(e)),
        };
        let args = [sql::stamp(attempted).into(), succeeded, error];
        self.0.prepare(sql::RECORD_BACKUP).bind(&args)?.run().await.map(drop)
    }

    async fn record_result(&self, season: SeasonId, result: GameResult) -> Result<u64> {
        self.batch_generation(vec![
            self.upsert_result(&result)?,
            self.0.prepare(sql::BUMP_GENERATION).bind(&[num(season.0)])?,
        ])
        .await?
        .ok_or_else(|| Error::RustError("season not found".into()))
    }

    async fn clear_result(&self, season: SeasonId, game: GameId) -> Result<u64> {
        self.batch_generation(vec![
            self.0.prepare(sql::DELETE_RESULT).bind(&[num(game.0)])?,
            self.0.prepare(sql::BUMP_GENERATION).bind(&[num(season.0)])?,
        ])
        .await?
        .ok_or_else(|| Error::RustError("season not found".into()))
    }

    async fn feed_seasons(&self, now: Timestamp, max_polls: u32) -> Result<Vec<Season>> {
        let rows: Vec<SeasonRow> = self.query(sql::FEED_SEASONS, &[sql::stamp(now).into(), num(max_polls.into())]).await?;
        rows.into_iter().map(SeasonRow::into_season).collect()
    }

    async fn feed_states(&self, season: SeasonId) -> Result<Vec<FeedState>> {
        let rows: Vec<FeedStateRow> = self.query(sql::FEED_STATES, &[num(season.0)]).await?;
        rows.into_iter()
            .map(|r| {
                Ok(FeedState {
                    game_id: GameId(r.game_id),
                    external_id: r.external_id,
                    polls: r.polls,
                    polled_at: r.polled_at.as_deref().map(time).transpose()?,
                    flag: r.flag.as_deref().and_then(FeedFlag::from_stored),
                })
            })
            .collect()
    }

    async fn reserve_feed_call(&self, month: &str, now: Timestamp, limit: u32, not_after: Timestamp) -> Result<bool> {
        let args = [month.into(), sql::stamp(now).into(), num(limit.into()), sql::stamp(not_after).into()];
        let rows: Vec<CallsRow> = self.query(sql::RESERVE_FEED_CALL, &args).await?;
        Ok(!rows.is_empty())
    }

    async fn feed_calls(&self, month: &str) -> Result<u32> {
        let rows: Vec<CallsRow> = self.query(sql::FEED_CALLS, &[month.into()]).await?;
        Ok(rows.first().map_or(0, |r| r.calls))
    }

    async fn apply_feed(&self, season: SeasonId, updates: &[FeedUpdate]) -> Result<()> {
        let mut statements = Vec::new();
        for u in updates {
            if let Some(result) = &u.result {
                statements.push(self.upsert_result(result)?);
            }
            let s = &u.state;
            let args = [
                num(s.game_id.0),
                num(s.polls.into()),
                s.polled_at.map_or(JsValue::NULL, |t| sql::stamp(t).into()),
                s.flag.map_or(JsValue::NULL, |f| f.as_str().into()),
                s.external_id.map_or(JsValue::NULL, num),
            ];
            statements.push(self.0.prepare(sql::SET_FEED_STATE).bind(&args)?);
        }
        if updates.iter().any(|u| u.result.is_some()) {
            statements.push(self.0.prepare(sql::BUMP_GENERATION).bind(&[num(season.0)])?);
        }
        if statements.is_empty() {
            return Ok(());
        }
        self.0.batch(statements).await.map(drop)
    }
}
