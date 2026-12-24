//! The seam between the rules and wherever the data happens to live.
//!
//! `worker` implements this over D1 and is what CI deploys; `devserver`
//! implements it over a local SQLite file and is what runs in development.
//! Because both sit behind this one trait, the two build paths differ only in
//! their adapter — there is no second copy of the rules to drift.

use crate::model::{BackupStatus, EmailHash, Event, FeatureRequest, FeedState, FeedUpdate, Game, GameId, GameResult, GameSlot, Pick, PlayoffRank, PickDeadline, PlayoffSave, PlayoffStatus, Season, SeasonId, Team, TeamSeason, TeamSeasonId, User, UserId};
use jiff::Timestamp;
use crate::season_doc::SeasonDoc;
use std::collections::HashSet;

/// Several seasons' games, results, picks and rankings, as the per-season reads
/// below would return them.
pub struct Archive {
    pub games: Vec<Game>,
    pub slots: Vec<GameSlot>,
    pub results: Vec<GameResult>,
    pub picks: Vec<Pick>,
    pub ranks: Vec<PlayoffRank>,
}

/// The rows one save of a player's season has to write.
#[derive(Debug)]
pub struct PickChanges {
    /// Rows to insert or overwrite.
    pub picks: Vec<Pick>,
    pub ranks: Vec<PlayoffRank>,
    /// Games whose stored confidence is given up, deleted games included.
    pub moved_games: Vec<GameId>,
    /// Teams whose stored rank is given up, removed teams included.
    pub moved_teams: Vec<TeamSeasonId>,
    pub removed_games: Vec<GameId>,
    pub removed_teams: Vec<TeamSeasonId>,
    pub playoff: PlayoffSave,
}

impl PickChanges {
    /// What turns the stored set into the submitted one, or `None` when the
    /// stored set already says the same. `playoff.done` differing from
    /// `was_done` is a change too.
    ///
    /// A save must stamp a row for the player's version to move, so one that
    /// only deletes or only changes `done` rewrites a row that stays.
    pub fn between(
        stored_picks: &[Pick],
        stored_ranks: &[PlayoffRank],
        was_done: bool,
        picks: &[Pick],
        ranks: &[PlayoffRank],
        playoff: PlayoffSave,
    ) -> Option<Self> {
        let kept: HashSet<GameId> = picks.iter().map(|p| p.game_id).collect();
        let teams: HashSet<TeamSeasonId> = ranks.iter().map(|r| r.team_season_id).collect();
        let removed_games: Vec<GameId> = stored_picks.iter().map(|p| p.game_id).filter(|g| !kept.contains(g)).collect();
        let removed_teams: Vec<TeamSeasonId> =
            stored_ranks.iter().map(|r| r.team_season_id).filter(|t| !teams.contains(t)).collect();
        let mut moved_games = removed_games.clone();
        moved_games.extend(
            stored_picks
                .iter()
                .filter(|s| picks.iter().any(|p| p.game_id == s.game_id && p.confidence != s.confidence))
                .map(|s| s.game_id),
        );
        let mut write: Vec<Pick> = picks.iter().filter(|p| !stored_picks.contains(p)).copied().collect();
        let mut write_ranks: Vec<PlayoffRank> = ranks.iter().filter(|r| !stored_ranks.contains(r)).copied().collect();
        if write.is_empty() && write_ranks.is_empty() {
            if removed_games.is_empty() && removed_teams.is_empty() && playoff.done == was_done {
                return None;
            }
            write.extend(picks.first());
            if write.is_empty() {
                write_ranks.extend(ranks.first());
            }
        }
        let moved_teams = write_ranks.iter().map(|r| r.team_season_id).chain(removed_teams.iter().copied()).collect();
        Some(Self { picks: write, ranks: write_ranks, moved_games, moved_teams, removed_games, removed_teams, playoff })
    }
}

/// Reads and writes the app needs.
///
/// `async fn` in a trait yields a non-`Send` future, which is correct here:
/// Workers isolates are single-threaded and the dev server is too.
#[allow(async_fn_in_trait)]
pub trait Storage {
    type Error: core::fmt::Debug;

    async fn seasons(&self) -> Result<Vec<Season>, Self::Error>;
    async fn season_by_year(&self, year: u16) -> Result<Option<Season>, Self::Error>;

    async fn games_for_season(&self, season: SeasonId) -> Result<Vec<Game>, Self::Error>;
    async fn slots_for_season(&self, season: SeasonId) -> Result<Vec<GameSlot>, Self::Error>;
    async fn team_seasons_for_season(&self, season: SeasonId) -> Result<Vec<TeamSeason>, Self::Error>;
    async fn events(&self) -> Result<Vec<Event>, Self::Error>;
    async fn teams(&self) -> Result<Vec<Team>, Self::Error>;
    async fn results_for_season(&self, season: SeasonId) -> Result<Vec<GameResult>, Self::Error>;

    /// Every player's picks for the season — standings need all of them, and
    /// a pool's player count stays small enough that this beats per-user
    /// queries.
    async fn picks_for_season(&self, season: SeasonId) -> Result<Vec<Pick>, Self::Error>;

    /// One player's picks for the season; while picks are private, the only
    /// read that touches no one else's rows.
    async fn picks_for_player(&self, user: UserId, season: SeasonId) -> Result<Vec<Pick>, Self::Error>;

    /// One player's playoff ranking for the season.
    async fn playoff_ranks_for_player(&self, user: UserId, season: SeasonId) -> Result<Vec<PlayoffRank>, Self::Error>;

    /// Everything scoring needs for the given seasons, in a fixed number of
    /// queries: Workers cap the queries one request may make.
    async fn archive(&self, seasons: &[SeasonId]) -> Result<Archive, Self::Error>;

    /// Takes a digest rather than an address: the adapter hashes the verified
    /// address from the request before it reaches storage.
    async fn user_by_email_hash(&self, hash: &EmailHash) -> Result<Option<User>, Self::Error>;
    async fn users(&self) -> Result<Vec<User>, Self::Error>;

    /// Every player's playoff ranking for the season.
    async fn playoff_ranks_for_season(&self, season: SeasonId) -> Result<Vec<PlayoffRank>, Self::Error>;

    /// Each player's confirmation and change count for the season; players who
    /// never saved have no entry.
    async fn playoff_status_for_season(&self, season: SeasonId) -> Result<Vec<PlayoffStatus>, Self::Error>;

    /// The version of a player's picks and ranking for a season; `None` when
    /// they have neither.
    async fn picks_version(&self, user: UserId, season: SeasonId) -> Result<Option<String>, Self::Error>;

    /// Write a player's changes for a season, stamped `version`, atomically,
    /// and record what the save says about the ranking. Nothing changes unless
    /// `base` is still the player's version (the empty string when they have
    /// none); that is `Ok(None)`. `version` must sort after `base`.
    ///
    /// Returns the season's new generation, so the caller can use it
    /// directly for read-your-own-writes instead of re-reading the pointer,
    /// which may not have propagated yet.
    async fn save_picks(
        &self,
        user: UserId,
        season: SeasonId,
        changes: &PickChanges,
        version: &str,
        base: &str,
    ) -> Result<Option<u64>, Self::Error>;

    /// Replace the draft season of `doc.year`, or create it, from a validated
    /// document, all or nothing; fails without changes if that year has a
    /// published season. Events and teams the document declares new are
    /// created unless their slug already exists.
    async fn replace_draft(&self, doc: &SeasonDoc, created_at: Timestamp) -> Result<(), Self::Error>;

    /// Make a draft season visible to everyone. Returns its new generation,
    /// or `None` when `year` has no draft.
    async fn publish_season(&self, year: u16) -> Result<Option<u64>, Self::Error>;

    /// Delete a draft season with everything in it; a published season is left alone.
    async fn delete_draft(&self, year: u16) -> Result<(), Self::Error>;

    /// Set a player's display name; `false` when another player's name already
    /// matches it, ignoring case and surrounding spaces.
    async fn rename_user(&self, user: UserId, name: &str) -> Result<bool, Self::Error>;

    /// Feature requests newest first: one player's (`user`) or everyone's,
    /// and with `new_only` just those not yet ingested.
    async fn feature_requests(&self, user: Option<UserId>, new_only: bool) -> Result<Vec<FeatureRequest>, Self::Error>;

    /// Store a request unless `user` already has `limit` of them; the new id,
    /// or `None` at the limit.
    async fn add_feature_request(&self, user: UserId, body: &str, created_at: Timestamp, limit: u32) -> Result<Option<i64>, Self::Error>;

    /// Mark a request ingested, keeping an earlier time; `false` when there is no such request.
    async fn ingest_feature_request(&self, id: i64, at: Timestamp) -> Result<bool, Self::Error>;

    /// Every personal pick deadline, across seasons; there are only a few.
    async fn pick_deadlines(&self) -> Result<Vec<PickDeadline>, Self::Error>;

    /// Set or replace a player's personal pick deadline for the season.
    async fn set_pick_deadline(&self, season: SeasonId, user: UserId, at: Timestamp) -> Result<(), Self::Error>;

    /// Remove a player's personal pick deadline; `false` when they had none.
    async fn remove_pick_deadline(&self, season: SeasonId, user: UserId) -> Result<bool, Self::Error>;

    /// The latest backup record, or `None` before the first run.
    async fn backup_status(&self) -> Result<Option<BackupStatus>, Self::Error>;

    /// Record a backup run begun at `attempted`: finished at the time in `Ok`,
    /// or failed with the error in `Err`, which leaves the last success as it was.
    async fn record_backup(&self, attempted: Timestamp, outcome: Result<Timestamp, &str>) -> Result<(), Self::Error>;

    /// Record a winner and bump the season's generation in one transaction.
    async fn record_result(&self, season: SeasonId, result: GameResult) -> Result<u64, Self::Error>;

    /// Remove a game's result and bump the season's generation in one transaction.
    async fn clear_result(&self, season: SeasonId, game: GameId) -> Result<u64, Self::Error>;

    /// The published, real seasons holding a game that has kicked off by `now` with no result, and either a
    /// feed id or fewer than `max_polls` polls.
    async fn feed_seasons(&self, now: Timestamp, max_polls: u32) -> Result<Vec<Season>, Self::Error>;

    /// The feed's progress on each game of the season.
    async fn feed_states(&self, season: SeasonId) -> Result<Vec<FeedState>, Self::Error>;

    /// Count an outbound call in `month` ("YYYY-MM") and say whether it may be
    /// made: not when the month already has `limit` calls, or its previous call
    /// was made after `not_after`.
    async fn reserve_feed_call(&self, month: &str, now: Timestamp, limit: u32, not_after: Timestamp) -> Result<bool, Self::Error>;

    /// How many calls `month` has used.
    async fn feed_calls(&self, month: &str) -> Result<u32, Self::Error>;

    /// Store each update's feed state and result together, bumping the season's generation
    /// when any carries a result.
    async fn apply_feed(&self, season: SeasonId, updates: &[FeedUpdate]) -> Result<(), Self::Error>;
}
