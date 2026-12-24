//! The API, shared by every adapter so the two cannot answer differently.
//!
//! Reads are public. Writes need a signed-in, known player; result recording
//! needs an admin. Other players' picks stay hidden until the season locks.
//!
//! Adapters resolve who the caller is (a verified email, or nobody), supply the
//! clock, and write the [`Reply`] out; everything between is here.

use std::collections::{BTreeSet, HashMap, HashSet};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::access::Subject;
use crate::backup;
use crate::bracket::Bracket;
use crate::history::{self, Finish, Place};
use crate::model::{
    email_hash, Game, GameId, GameResult, GameSlot, Pick, PickDeadline, PlayoffFormat, PlayoffRank, PlayoffSave, ResultSource, Season, SeasonId,
    SlotId, SlotSource, TeamSeason, TeamSeasonId, User, UserId,
};
use crate::season_doc::{load_season, LoadError, SeasonDoc};
use crate::results_feed::{next_poll, refresh, SeasonData, ResultsFeed, Trigger, CALLS_PER_MONTH};
use crate::scoring::{playoff_units, rank_ties, standings, validate_confidence_permutation, validate_ranking};
use crate::storage::{Archive, PickChanges, Storage};

pub struct Reply {
    pub status: u16,
    pub body: String,
}

impl Reply {
    fn json(status: u16, body: &impl Serialize) -> Self {
        Self { status, body: serde_json::to_string(body).expect("response types serialise") }
    }

    pub fn error(status: u16, message: &str) -> Self {
        Self::json(status, &serde_json::json!({ "error": message }))
    }
}

/// Who the adapter has verified the caller to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity<'a> {
    Anonymous,
    /// A signed-in address; whether it belongs to a player is for the route to find out.
    Email(&'a str),
    /// The pool's automation: it manages draft seasons and is not a player.
    Automation,
}

impl<'a> Identity<'a> {
    /// A verified Access subject as a caller. Only the service token named
    /// `automation_client_id` is the automation; any other is as anonymous as no token.
    pub fn from_subject(subject: &'a Subject, automation_client_id: Option<&str>) -> Self {
        match subject {
            Subject::Email(email) => Identity::Email(email),
            Subject::ServiceToken(id) if automation_client_id == Some(id) => Identity::Automation,
            Subject::ServiceToken(_) => Identity::Anonymous,
        }
    }
}

/// What an adapter knows about a request.
pub struct Request<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub identity: Identity<'a>,
    pub content_type: Option<&'a str>,
    pub origin: Option<&'a str>,
    /// The authority the request was sent to (`host[:port]`).
    pub host: Option<&'a str>,
    pub body: &'a [u8],
}

#[derive(Serialize)]
struct SeasonSummary {
    year: u16,
    locked: bool,
    locks_at: Timestamp,
    practice: bool,
    /// Only admins are told of a draft season.
    draft: bool,
}

#[derive(Serialize)]
struct StandingRow<'a> {
    rank: u32,
    id: UserId,
    display_name: &'a str,
    bowls: f64,
    playoff: f64,
    total: f64,
    remaining: f64,
    remaining_bowls: f64,
    remaining_playoff: f64,
    max_possible: f64,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Me<'a> {
    Anonymous { signed_in: bool },
    Unknown { signed_in: bool, known: bool },
    Player { signed_in: bool, known: bool, id: UserId, display_name: &'a str, is_admin: bool },
}

#[derive(Serialize)]
struct SlotView<'a> {
    id: SlotId,
    team_season_id: Option<TeamSeasonId>,
    team: Option<TeamView<'a>>,
    winner_of: Option<GameId>,
    seed: Option<u16>,
    /// Final points, once a feed has supplied them.
    score: Option<u32>,
}

#[derive(Serialize)]
struct TeamView<'a> {
    name: &'a str,
    #[serde(flatten)]
    look: Look<'a>,
    rank: Option<u32>,
    record: Option<&'a str>,
}

#[derive(Serialize)]
struct GameView<'a> {
    id: GameId,
    name: String,
    kickoff_at: Timestamp,
    fixed_wager: Option<u32>,
    slots: Vec<SlotView<'a>>,
    winner_slot_id: Option<SlotId>,
    /// Bracket games only: how many games precede it, and who won it.
    #[serde(skip_serializing_if = "Option::is_none")]
    round: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    winner: Option<TeamSeasonId>,
}

/// How a team is told apart on the page; each is null when unknown.
#[derive(Serialize)]
struct Look<'a> {
    mascot: Option<&'a str>,
    color: Option<&'a str>,
    alt_color: Option<&'a str>,
}

impl<'a> Look<'a> {
    fn of(t: &'a TeamSeason) -> Self {
        Self { mascot: t.mascot.as_deref(), color: t.color.as_deref(), alt_color: t.alt_color.as_deref() }
    }
}

/// A playoff team and its run through the bracket.
#[derive(Serialize)]
struct BracketTeam<'a> {
    team_season_id: TeamSeasonId,
    name: &'a str,
    #[serde(flatten)]
    look: Look<'a>,
    rank: Option<u32>,
    record: Option<&'a str>,
    seed: Option<u16>,
    max_wins: u32,
    wins: u32,
    eliminated: bool,
}

#[derive(Serialize)]
struct PlayerPicks<'a> {
    id: UserId,
    display_name: &'a str,
    is_me: bool,
    picks: Vec<PickView>,
    playoff: Vec<RankView>,
}

/// One team of a playoff ranking as it is submitted and as it is shown.
#[derive(Serialize, Deserialize)]
struct RankView {
    team_season_id: TeamSeasonId,
    rank: u32,
}

/// One pick as it is submitted and as it is shown.
#[derive(Serialize, Deserialize)]
struct PickView {
    game_id: GameId,
    slot_id: Option<SlotId>,
    confidence: Option<u32>,
}

#[derive(Deserialize)]
struct PicksBody {
    picks: Vec<PickView>,
    /// A complete ranking of the playoff teams, for a season that ranks them.
    #[serde(default)]
    playoff: Vec<RankView>,
    /// Whether the player has confirmed that ranking ("I'm done").
    #[serde(default)]
    playoff_done: bool,
    /// The version the entry was based on: absent for an unconditional save,
    /// null for "I had no picks yet".
    #[serde(default, deserialize_with = "Option::deserialize")]
    base_version: Option<Option<String>>,
}

#[derive(Deserialize)]
struct ResultBody {
    winner_slot_id: SlotId,
}

/// Ways a submitted entry can be wrong besides the confidence rule.
#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "problem")]
enum EntryProblem {
    UnknownGame { game_id: GameId },
    DuplicateGame { game_id: GameId },
    SlotNotInGame { game_id: GameId, slot_id: SlotId },
}

fn problem(p: impl Serialize) -> serde_json::Value {
    serde_json::to_value(p).expect("response types serialise")
}

fn is_json(content_type: Option<&str>) -> bool {
    content_type
        .and_then(|t| t.split(';').next())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
}

/// Writes ride on the Access cookie, which a browser attaches to cross-site
/// requests. Requiring JSON forces a CORS preflight, which this API never
/// grants; a present `Origin` must also name this host.
fn csrf_guard(req: &Request) -> Option<Reply> {
    if let Some(origin) = req.origin {
        let authority = origin.split_once("://").map(|(_, a)| a);
        if authority.is_none() || authority != req.host {
            return Some(Reply::error(403, "cross-origin request"));
        }
    }
    (!is_json(req.content_type)).then(|| Reply::error(415, "content type must be application/json"))
}

/// Answer a request. `email_key` is the secret email digests are keyed with.
pub async fn route<S: Storage, F: ResultsFeed>(
    storage: &S,
    feed: Option<&F>,
    req: &Request<'_>,
    email_key: &[u8],
    now: Timestamp,
) -> Result<Reply, S::Error> {
    if req.method != "GET" {
        if let Some(reply) = csrf_guard(req) {
            return Ok(reply);
        }
    }
    let segments: Vec<&str> = req.path.trim_matches('/').split('/').collect();
    let (identity, key) = (req.identity, email_key);
    match (req.method, segments.as_slice()) {
        ("GET", ["api", "me"]) => me(storage, identity, key).await,
        ("PUT", ["api", "me"]) => rename_me(storage, req, key).await,
        ("GET", ["api", "seasons"]) => seasons(storage, identity, key, now).await,
        ("GET", ["api", "history"]) => history_reply(storage, identity, key, now).await,
        ("GET", ["api", "seasons", year, "standings"]) => standings_reply(storage, year, identity, key, now).await,
        ("GET", ["api", "seasons", year, "games"]) => games(storage, year, identity, key).await,
        ("GET", ["api", "seasons", year, "picks"]) => picks(storage, year, identity, key, now).await,
        ("GET", ["api", "seasons", year, "progress"]) => progress(storage, year, identity, key).await,
        ("PUT", ["api", "seasons", year, "picks"]) => put_picks(storage, year, req, key, now).await,
        ("POST", ["api", "admin", "seasons", year, "games", id, "result"]) => {
            record_result(storage, year, id, req, key).await
        }
        ("DELETE", ["api", "admin", "seasons", year, "games", id, "result"]) => clear_result(storage, year, id, req, key).await,
        ("PUT", ["api", "admin", "seasons", year, "draft"]) => put_draft(storage, year, req, key, now, false).await,
        ("POST", ["api", "admin", "seasons", year, "draft", "dry-run"]) => put_draft(storage, year, req, key, now, true).await,
        ("GET", ["api", "admin", "seasons", year, "pick-deadlines"]) => list_deadlines(storage, year, req, key).await,
        ("PUT", ["api", "admin", "seasons", year, "pick-deadlines", user]) => set_deadline(storage, year, user, req, key).await,
        ("DELETE", ["api", "admin", "seasons", year, "pick-deadlines", user]) => remove_deadline(storage, year, user, req, key).await,
        ("POST", ["api", "admin", "seasons", year, "publish"]) => publish_draft(storage, year, req, key).await,
        ("DELETE", ["api", "admin", "seasons", year, "draft"]) => delete_draft(storage, year, req, key).await,
        ("POST", ["api", "feed", "refresh"]) => refresh_results(storage, feed, identity, key, now).await,
        ("GET", ["api", "admin", "seasons", year, "feed"]) => feed_progress(storage, year, req, key, now).await,
        ("GET", ["api", "health", "backup"]) => backup_health(storage, now).await,
        ("GET", ["api", "admin", "backup"]) => backup_detail(storage, req, key).await,
        ("GET", ["api", "requests"]) => my_requests(storage, identity, key).await,
        ("POST", ["api", "requests"]) => add_request(storage, req, key, now).await,
        ("GET", ["api", "admin", "requests"]) => all_requests(storage, false, req, key).await,
        ("GET", ["api", "admin", "requests", "new"]) => all_requests(storage, true, req, key).await,
        ("POST", ["api", "admin", "requests", id, "ingest"]) => ingest_request(storage, id, req, key, now).await,
        (_, ["api", "me" | "seasons" | "history" | "requests"] | ["api", "health", "backup"] | ["api", "admin", "backup"] | ["api", "feed", "refresh"] | ["api", "seasons", _, "standings" | "games" | "picks" | "progress"])
        | (_, ["api", "admin", "requests"] | ["api", "admin", "requests", "new"] | ["api", "admin", "requests", _, "ingest"])
        | (_, ["api", "admin", "seasons", _, "games", _, "result"] | ["api", "admin", "seasons", _, "feed"])
        | (_, ["api", "admin", "seasons", _, "pick-deadlines"] | ["api", "admin", "seasons", _, "pick-deadlines", _])
        | (_, ["api", "admin", "seasons", _, "draft" | "publish"] | ["api", "admin", "seasons", _, "draft", "dry-run"]) => {
            Ok(Reply::error(405, "method not allowed"))
        }
        _ => Ok(Reply::error(404, "not found")),
    }
}

/// Open to anyone so a plain HTTP monitor can poll it; it says only when the
/// nightly backup last ran and last succeeded, and answers 503 unless the last
/// success is recent.
async fn backup_health<S: Storage>(storage: &S, now: Timestamp) -> Result<Reply, S::Error> {
    let status = storage.backup_status().await?;
    let last_success = status.as_ref().and_then(|s| s.last_success);
    let ok = backup::is_fresh(last_success, now);
    let body = serde_json::json!({ "last_success": last_success, "last_attempt": status.map(|s| s.last_attempt), "ok": ok });
    Ok(Reply::json(if ok { 200 } else { 503 }, &body))
}

/// The last backup run in full, error text included; `null` before the first run.
async fn backup_detail<S: Storage>(storage: &S, req: &Request<'_>, email_key: &[u8]) -> Result<Reply, S::Error> {
    if let Err(reply) = require_admin(storage, req.identity, email_key).await? {
        return Ok(reply);
    }
    let status = storage.backup_status().await?;
    Ok(Reply::json(200, &serde_json::json!({ "backup": status.map(|s| serde_json::json!({ "last_attempt": s.last_attempt, "last_success": s.last_success, "last_error": s.last_error })) })))
}

async fn caller<S: Storage>(
    storage: &S,
    identity: Identity<'_>,
    email_key: &[u8],
) -> Result<Option<User>, S::Error> {
    match identity {
        Identity::Email(email) => storage.user_by_email_hash(&email_hash(email_key, email)).await,
        Identity::Anonymous | Identity::Automation => Ok(None),
    }
}

/// The signed-in, known player, or the reply that turns the caller away.
async fn require_user<S: Storage>(
    storage: &S,
    identity: Identity<'_>,
    email_key: &[u8],
) -> Result<Result<User, Reply>, S::Error> {
    Ok(match (identity, caller(storage, identity, email_key).await?) {
        (Identity::Anonymous, _) => Err(Reply::error(401, "sign in required")),
        (Identity::Automation, _) | (Identity::Email(_), None) => Err(Reply::error(403, "not a player in this pool")),
        (Identity::Email(_), Some(user)) => Ok(user),
    })
}

async fn season_by_year<S: Storage>(storage: &S, year: &str) -> Result<Option<Season>, S::Error> {
    match year.parse() {
        Ok(y) => storage.season_by_year(y).await,
        Err(_) => Ok(None),
    }
}

/// Admins and the automation can see draft seasons.
async fn sees_drafts<S: Storage>(storage: &S, identity: Identity<'_>, email_key: &[u8]) -> Result<bool, S::Error> {
    Ok(identity == Identity::Automation || caller(storage, identity, email_key).await?.is_some_and(|u| u.is_admin))
}

/// The season a per-season route works on. A draft exists for admins and the
/// automation only; to everyone else it is no season at all.
async fn season_for<S: Storage>(
    storage: &S,
    year: &str,
    identity: Identity<'_>,
    email_key: &[u8],
) -> Result<Option<Season>, S::Error> {
    let season = season_by_year(storage, year).await?;
    match season {
        Some(s) if s.draft && !sees_drafts(storage, identity, email_key).await? => Ok(None),
        other => Ok(other),
    }
}

async fn seasons<S: Storage>(
    storage: &S,
    identity: Identity<'_>,
    email_key: &[u8],
    now: Timestamp,
) -> Result<Reply, S::Error> {
    let locks = locks_for(storage, identity, email_key).await?;
    let mut seasons = storage.seasons().await?;
    if seasons.iter().any(|s| s.draft) && !sees_drafts(storage, identity, email_key).await? {
        seasons.retain(|s| !s.draft);
    }
    seasons.sort_by_key(|s| std::cmp::Reverse(s.year));
    let seasons: Vec<_> = seasons
        .iter()
        .map(|s| SeasonSummary {
            year: s.year,
            locked: now >= locks.of(s),
            locks_at: locks.of(s),
            practice: s.practice,
            draft: s.draft,
        })
        .collect();
    Ok(Reply::json(200, &serde_json::json!({ "seasons": seasons })))
}

async fn standings_reply<S: Storage>(
    storage: &S,
    year: &str,
    identity: Identity<'_>,
    email_key: &[u8],
    now: Timestamp,
) -> Result<Reply, S::Error> {
    let Some(season) = season_for(storage, year, identity, email_key).await? else {
        return Ok(Reply::error(404, "no such season"));
    };
    let data = Archive {
        games: storage.games_for_season(season.id).await?,
        slots: storage.slots_for_season(season.id).await?,
        results: storage.results_for_season(season.id).await?,
        picks: storage.picks_for_season(season.id).await?,
        ranks: storage.playoff_ranks_for_season(season.id).await?,
    };
    let users = storage.users().await?;
    // No rows until the lock: a figure built from picks still being entered
    // shows how far along each player is and what they have staked.
    let locks = locks_for(storage, identity, email_key).await?;
    let ranked = if now >= locks.of(&season) { ranked_standings(&season, &data, &users) } else { Vec::new() };
    Ok(Reply::json(
        200,
        &serde_json::json!({
            "year": season.year,
            "playoff_ranked": season.playoff_format == PlayoffFormat::Rank,
            "standings": ranked,
        }),
    ))
}

/// A season's standings, leader first.
fn ranked_standings<'a>(season: &Season, data: &Archive, users: &'a [User]) -> Vec<StandingRow<'a>> {
    let (bracket_games, bowls) = split_games(season, data.games.clone());
    let (picks, results) = (&data.picks, &data.results);
    let runs = Bracket::new(&bracket_games.iter().map(|g| g.id).collect::<Vec<_>>(), &data.slots, results).runs();
    // Playoff points are counted in units of 1/n, so ties compare exactly.
    let n = runs.len().max(1) as u32;
    let bowl_standings = standings(&bowls, picks, results);
    // Per player: bowl points, bowl points left, playoff units, playoff units left.
    let mut rows: Vec<(UserId, &str, [u32; 4])> = users
        .iter()
        .filter_map(|u| {
            let bowl = bowl_standings.iter().find(|s| s.user_id == u.id);
            let mine: Vec<PlayoffRank> = data.ranks.iter().filter(|r| r.user_id == u.id).copied().collect();
            if bowl.is_none() && mine.is_empty() {
                return None;
            }
            let (units, units_left) = playoff_units(&mine, &runs);
            let (scored, left) = bowl.map_or((0, 0), |s| (s.scored, s.remaining));
            Some((u.id, u.display_name.as_str(), [scored, left, units, units_left]))
        })
        .collect();
    let totals = |[scored, left, units, units_left]: [u32; 4]| {
        let total = scored * n + units;
        (total, total + left * n + units_left)
    };
    rows.sort_by(|(_, an, a), (_, bn, b)| {
        let ((at, am), (bt, bm)) = (totals(*a), totals(*b));
        bt.cmp(&at).then(bm.cmp(&am)).then(an.cmp(bn))
    });
    let ties: Vec<_> = rows.iter().map(|(_, _, r)| totals(*r)).collect();
    rank_ties(&ties)
        .into_iter()
        .zip(&rows)
        .map(|(rank, (id, name, r))| {
            let (total, max) = totals(*r);
            let of = |units: u32| f64::from(units) / f64::from(n);
            StandingRow {
                rank,
                id: *id,
                display_name: name,
                bowls: f64::from(r[0]),
                playoff: of(r[2]),
                total: of(total),
                remaining: of(max - total),
                remaining_bowls: f64::from(r[1]),
                remaining_playoff: of(r[3]),
                max_possible: of(max),
            }
        })
        .collect()
}

/// The archive cut into one [`Archive`] per season. A ranking names no season
/// of its own, so it goes with the season whose bracket holds its team.
fn by_season(all: Archive) -> HashMap<SeasonId, Archive> {
    let empty = || Archive { games: vec![], slots: vec![], results: vec![], picks: vec![], ranks: vec![] };
    let mut out: HashMap<SeasonId, Archive> = HashMap::new();
    let game_season: HashMap<GameId, SeasonId> = all.games.iter().map(|g| (g.id, g.season_id)).collect();
    let mut team_season: HashMap<TeamSeasonId, SeasonId> = HashMap::new();
    for g in all.games {
        out.entry(g.season_id).or_insert_with(empty).games.push(g);
    }
    for s in all.slots {
        if let SlotSource::Team { team_season_id } = s.source {
            team_season.insert(team_season_id, game_season[&s.game_id]);
        }
        out.entry(game_season[&s.game_id]).or_insert_with(empty).slots.push(s);
    }
    for r in all.results {
        out.entry(game_season[&r.game_id]).or_insert_with(empty).results.push(r);
    }
    for p in all.picks {
        out.entry(p.season_id).or_insert_with(empty).picks.push(p);
    }
    for r in all.ranks {
        out.entry(team_season[&r.team_season_id]).or_insert_with(empty).ranks.push(r);
    }
    out
}

/// Final standings of every locked, non-practice season whose games all have
/// results, as all-time stats. Computed per request, reading only those
/// seasons' rows.
async fn history_reply<S: Storage>(
    storage: &S,
    identity: Identity<'_>,
    email_key: &[u8],
    now: Timestamp,
) -> Result<Reply, S::Error> {
    let locks = locks_for(storage, identity, email_key).await?;
    let mut seasons = storage.seasons().await?;
    seasons.retain(|s| !s.practice && !s.draft && now >= locks.of(s));
    let users = storage.users().await?;
    let ids: Vec<_> = seasons.iter().map(|s| s.id).collect();
    let mut data = by_season(storage.archive(&ids).await?);
    let standings: Vec<_> = seasons
        .iter()
        .filter_map(|s| Some((s, data.remove(&s.id)?)))
        .filter(|(_, d)| !d.games.is_empty() && d.games.iter().all(|g| d.results.iter().any(|r| r.game_id == g.id)))
        .map(|(s, d)| (s.year, ranked_standings(s, &d, &users)))
        .collect();
    let finishes: Vec<_> = standings
        .iter()
        .map(|(year, rows)| Finish {
            year: *year,
            places: rows.iter().map(|r| Place { id: r.id, name: r.display_name, rank: r.rank, total: r.total }).collect(),
        })
        .collect();
    Ok(Reply::json(200, &history::history(&finishes)))
}

/// A season that ranks its playoff teams takes no picks on the bracket's
/// games: they are scored through the rankings alone. Returns the bracket's
/// games and the games players pick winners for.
fn split_games(season: &Season, games: Vec<Game>) -> (Vec<Game>, Vec<Game>) {
    if season.playoff_format == PlayoffFormat::Rank {
        games.into_iter().partition(|g| g.playoff)
    } else {
        (Vec::new(), games)
    }
}

async fn me<S: Storage>(
    storage: &S,
    identity: Identity<'_>,
    email_key: &[u8],
) -> Result<Reply, S::Error> {
    let user = caller(storage, identity, email_key).await?;
    Ok(Reply::json(
        200,
        &match (identity, &user) {
            (Identity::Anonymous | Identity::Automation, _) => Me::Anonymous { signed_in: false },
            (Identity::Email(_), None) => Me::Unknown { signed_in: true, known: false },
            (Identity::Email(_), Some(u)) => Me::Player {
                signed_in: true,
                known: true,
                id: u.id,
                display_name: &u.display_name,
                is_admin: u.is_admin,
            },
        },
    ))
}

async fn games<S: Storage>(
    storage: &S,
    year: &str,
    identity: Identity<'_>,
    email_key: &[u8],
) -> Result<Reply, S::Error> {
    let Some(season) = season_for(storage, year, identity, email_key).await? else {
        return Ok(Reply::error(404, "no such season"));
    };
    let mut games = storage.games_for_season(season.id).await?;
    games.sort_by_key(|g| (g.kickoff_at, g.id));
    let (bracket_games, games) = split_games(&season, games);
    let slots = storage.slots_for_season(season.id).await?;
    let teams = storage.team_seasons_for_season(season.id).await?;
    let events = storage.events().await?;
    let results = storage.results_for_season(season.id).await?;

    let event_names: HashMap<_, _> = events.iter().map(|e| (e.id, e.name.as_str())).collect();
    let winners: HashMap<_, _> = results.iter().map(|r| (r.game_id, r.winner_slot_id)).collect();
    let scores: HashMap<_, _> = results.iter().filter_map(|r| Some((r.game_id, r.scores?))).collect();
    let view = |g: &Game| {
        let mut game_slots: Vec<&GameSlot> = slots.iter().filter(|s| s.game_id == g.id).collect();
        game_slots.sort_by_key(|s| s.slot_index);
        GameView {
            id: g.id,
            name: g.display_name.as_deref().or(event_names.get(&g.event_id).copied()).unwrap_or("").into(),
            kickoff_at: g.kickoff_at,
            fixed_wager: g.fixed_wager,
            slots: game_slots
                .into_iter()
                .map(|s| {
                    let team_season_id = match s.source {
                        SlotSource::Team { team_season_id } => Some(team_season_id),
                        SlotSource::WinnerOf { .. } => None,
                    };
                    SlotView {
                        id: s.id,
                        team_season_id,
                        team: team_season_id.and_then(|id| teams.iter().find(|t| t.id == id)).map(|t| TeamView {
                            name: &t.name,
                            look: Look::of(t),
                            rank: t.rank,
                            record: t.record.as_deref(),
                        }),
                        winner_of: match s.source {
                            SlotSource::WinnerOf { game_id } => Some(game_id),
                            SlotSource::Team { .. } => None,
                        },
                        seed: s.seed,
                        score: scores.get(&g.id).map(|points| points[usize::from(s.slot_index)]),
                    }
                })
                .collect(),
            winner_slot_id: winners.get(&g.id).copied(),
            round: None,
            winner: None,
        }
    };
    let mut reply = serde_json::json!({
        "year": season.year,
        "games": games.iter().map(view).collect::<Vec<_>>(),
    });
    if season.playoff_format == PlayoffFormat::Rank {
        let bracket = Bracket::new(&bracket_games.iter().map(|g| g.id).collect::<Vec<_>>(), &slots, &results);
        let playoff_teams: Vec<BracketTeam> = bracket
            .runs()
            .into_iter()
            .filter_map(|run| {
                let t = teams.iter().find(|t| t.id == run.team)?;
                Some(BracketTeam {
                    team_season_id: t.id,
                    name: &t.name,
                    look: Look::of(t),
                    rank: t.rank,
                    record: t.record.as_deref(),
                    seed: run.seed,
                    max_wins: run.max_wins,
                    wins: run.wins,
                    eliminated: run.eliminated,
                })
            })
            .collect();
        let playoff_games: Vec<GameView> = bracket_games
            .iter()
            .map(|g| GameView { round: Some(bracket.round(g.id)), winner: bracket.winner(g.id), ..view(g) })
            .collect();
        reply["playoff"] = serde_json::json!({ "teams": playoff_teams, "games": playoff_games });
    }
    Ok(Reply::json(200, &reply))
}

fn pick_views(all: &[Pick], user: UserId) -> Vec<PickView> {
    let mut views: Vec<_> = all
        .iter()
        .filter(|p| p.user_id == user)
        .map(|p| PickView { game_id: p.game_id, slot_id: p.slot_id, confidence: p.confidence })
        .collect();
    views.sort_by_key(|v| v.game_id);
    views
}

fn rank_views(all: &[PlayoffRank], user: UserId) -> Vec<RankView> {
    all.iter()
        .filter(|r| r.user_id == user)
        .map(|r| RankView { team_season_id: r.team_season_id, rank: r.rank })
        .collect()
}

async fn picks<S: Storage>(
    storage: &S,
    year: &str,
    identity: Identity<'_>,
    email_key: &[u8],
    now: Timestamp,
) -> Result<Reply, S::Error> {
    let Some(season) = season_for(storage, year, identity, email_key).await? else {
        return Ok(Reply::error(404, "no such season"));
    };
    let me = caller(storage, identity, email_key).await?.map(|u| u.id);
    let locked = now >= locks_for_user(storage, me).await?.of(&season);
    // Before the lock only the caller's own rows are shown, so only they are read.
    let (all, all_ranks) = match me {
        _ if locked => (storage.picks_for_season(season.id).await?, storage.playoff_ranks_for_season(season.id).await?),
        Some(user) => (storage.picks_for_player(user, season.id).await?, storage.playoff_ranks_for_player(user, season.id).await?),
        None => (Vec::new(), Vec::new()),
    };
    let users = storage.users().await?;
    let mut players: Vec<PlayerPicks> = Vec::new();
    for user in &users {
        let is_me = me == Some(user.id);
        if !locked && !is_me {
            continue;
        }
        let picks = pick_views(&all, user.id);
        let playoff = rank_views(&all_ranks, user.id);
        if !picks.is_empty() || !playoff.is_empty() {
            players.push(PlayerPicks { id: user.id, display_name: &user.display_name, is_me, picks, playoff });
        }
    }
    players.sort_by(|a, b| a.display_name.cmp(b.display_name));
    let (version, playoff_done) = match me {
        Some(user) => (storage.picks_version(user, season.id).await?, playoff_done(storage, season.id, user).await?),
        None => (None, false),
    };
    Ok(Reply::json(
        200,
        &serde_json::json!({
            "year": season.year, "locked": locked, "version": version, "playoff_done": playoff_done, "players": players,
        }),
    ))
}

/// Each season's lock as one caller sees it: the season's own, or the
/// caller's personal deadline when that is later. Everything the caller is
/// shown or may change before "the lock" is decided by this, so a player with
/// extra time sees the season exactly as it was while open.
struct Locks(Vec<PickDeadline>);

impl Locks {
    fn of(&self, season: &Season) -> Timestamp {
        self.0.iter().filter(|d| d.season_id == season.id).fold(season.locks_at, |lock, d| lock.max(d.deadline_at))
    }
}

async fn locks_for_user<S: Storage>(storage: &S, user: Option<UserId>) -> Result<Locks, S::Error> {
    let Some(user) = user else { return Ok(Locks(Vec::new())) };
    Ok(Locks(storage.pick_deadlines().await?.into_iter().filter(|d| d.user_id == user).collect()))
}

async fn locks_for<S: Storage>(storage: &S, identity: Identity<'_>, email_key: &[u8]) -> Result<Locks, S::Error> {
    let me = caller(storage, identity, email_key).await?.map(|u| u.id);
    locks_for_user(storage, me).await
}

async fn playoff_done<S: Storage>(storage: &S, season: SeasonId, user: UserId) -> Result<bool, S::Error> {
    Ok(storage.playoff_status_for_season(season).await?.iter().any(|s| s.user_id == user && s.done))
}

/// Changes to a ranking after its first save that make a player "started" in
/// the progress view; fewer means they left the auto-shuffled order alone.
const STARTED_MOVES: u32 = 3;

/// How many winners each player has chosen and, in a ranked-playoff season,
/// how far they got with the playoff ranking: `done` once they confirmed a
/// ranking that is complete for the current bracket, `started` after a few
/// changes to it, else `untouched`. Reveals no picks or rankings, so it is public before the lock.
async fn progress<S: Storage>(
    storage: &S,
    year: &str,
    identity: Identity<'_>,
    email_key: &[u8],
) -> Result<Reply, S::Error> {
    let Some(season) = season_for(storage, year, identity, email_key).await? else {
        return Ok(Reply::error(404, "no such season"));
    };
    let (bracket_games, games) = split_games(&season, storage.games_for_season(season.id).await?);
    let total = games.len();
    let picks = storage.picks_for_season(season.id).await?;
    let ranked = season.playoff_format == PlayoffFormat::Rank;
    let teams: Vec<TeamSeasonId> = if ranked {
        let slots = storage.slots_for_season(season.id).await?;
        let ids: Vec<GameId> = bracket_games.iter().map(|g| g.id).collect();
        Bracket::new(&ids, &slots, &[]).runs().iter().map(|t| t.team).collect()
    } else {
        Vec::new()
    };
    let ranks = storage.playoff_ranks_for_season(season.id).await?;
    let statuses = if ranked { storage.playoff_status_for_season(season.id).await? } else { Vec::new() };
    let mut players: Vec<_> = storage
        .users()
        .await?
        .iter()
        // A player who can sign in, or who played this season; old accounts
        // that can do neither would only add rows of zeros.
        .filter(|u| u.email_hash.is_some() || picks.iter().any(|p| p.user_id == u.id))
        .map(|u| {
            let picked = picks.iter().filter(|p| p.user_id == u.id && p.slot_id.is_some()).count();
            let mut row = serde_json::json!({ "id": u.id, "display_name": u.display_name, "picked": picked, "total": total });
            if ranked {
                let mine: Vec<PlayoffRank> = ranks.iter().filter(|r| r.user_id == u.id).copied().collect();
                let status = statuses.iter().find(|s| s.user_id == u.id);
                row["playoff_state"] = if status.is_some_and(|s| s.done) && validate_ranking(&teams, &mine).is_ok() {
                    "done"
                } else if status.is_some_and(|s| s.moves >= STARTED_MOVES) {
                    "started"
                } else {
                    "untouched"
                }
                .into();
            }
            row
        })
        .collect();
    players.sort_by(|a, b| a["display_name"].as_str().cmp(&b["display_name"].as_str()));
    Ok(Reply::json(200, &serde_json::json!({ "year": season.year, "players": players })))
}

async fn put_picks<S: Storage>(
    storage: &S,
    year: &str,
    req: &Request<'_>,
    email_key: &[u8],
    now: Timestamp,
) -> Result<Reply, S::Error> {
    let user = match require_user(storage, req.identity, email_key).await? {
        Ok(user) => user,
        Err(reply) => return Ok(reply),
    };
    let Some(season) = season_for(storage, year, req.identity, email_key).await? else {
        return Ok(Reply::error(404, "no such season"));
    };
    if now >= locks_for_user(storage, Some(user.id)).await?.of(&season) {
        return Ok(Reply::error(409, "picks are locked"));
    }
    let Ok(body) = serde_json::from_slice::<PicksBody>(req.body) else {
        return Ok(Reply::error(400, "body must be {\"picks\": [{game_id, slot_id, confidence}]}"));
    };

    let (bracket_games, games) = split_games(&season, storage.games_for_season(season.id).await?);
    let slots = storage.slots_for_season(season.id).await?;
    let known: HashSet<GameId> = games.iter().map(|g| g.id).collect();
    let mut seen = HashSet::new();
    let mut problems = Vec::new();
    let mut picks = Vec::new();
    for p in &body.picks {
        if !known.contains(&p.game_id) {
            problems.push(problem(EntryProblem::UnknownGame { game_id: p.game_id }));
        } else if !seen.insert(p.game_id) {
            problems.push(problem(EntryProblem::DuplicateGame { game_id: p.game_id }));
        } else {
            if let Some(slot_id) = p.slot_id {
                if !slots.iter().any(|s| s.id == slot_id && s.game_id == p.game_id) {
                    problems.push(problem(EntryProblem::SlotNotInGame { game_id: p.game_id, slot_id }));
                }
            }
            picks.push(Pick {
                user_id: user.id,
                game_id: p.game_id,
                season_id: season.id,
                slot_id: p.slot_id,
                confidence: p.confidence,
            });
        }
    }
    if let Err(errors) = validate_confidence_permutation(&games, &picks) {
        problems.extend(errors.into_iter().map(problem));
    }
    let ranks: Vec<PlayoffRank> = body
        .playoff
        .iter()
        .map(|r| PlayoffRank { user_id: user.id, team_season_id: r.team_season_id, rank: r.rank })
        .collect();
    let bracket_ids: Vec<GameId> = bracket_games.iter().map(|g| g.id).collect();
    let teams: Vec<TeamSeasonId> = Bracket::new(&bracket_ids, &slots, &[]).runs().iter().map(|r| r.team).collect();
    if let Err(errors) = validate_ranking(&teams, &ranks) {
        problems.extend(errors.into_iter().map(problem));
    }
    if !problems.is_empty() {
        return Ok(Reply::json(422, &serde_json::json!({ "error": "invalid picks", "problems": problems })));
    }
    // Read ahead of the rows the changes are worked out from: the write is
    // refused if the version has moved since, so it never applies a stale difference.
    let current = storage.picks_version(user.id, season.id).await?;
    let expected = current.as_deref().unwrap_or("");
    if body.base_version.as_ref().is_some_and(|b| b.as_deref().unwrap_or("") != expected) {
        return picks_conflict(storage, season.id, user.id).await;
    }
    let stored = storage.picks_for_player(user.id, season.id).await?;
    let stored_ranks = storage.playoff_ranks_for_player(user.id, season.id).await?;
    let was_done = playoff_done(storage, season.id, user.id).await?;
    // Saves are debounced, so several quick moves arrive as one save: this
    // counts saves that changed the ranking, not individual moves.
    let order = |all: &[PlayoffRank]| -> BTreeSet<_> { all.iter().map(|r| (r.team_season_id.0, r.rank)).collect() };
    let changed = !stored_ranks.is_empty() && order(&stored_ranks) != order(&ranks);
    let playoff = PlayoffSave { done: body.playoff_done && !teams.is_empty(), changed };
    let Some(changes) = PickChanges::between(&stored, &stored_ranks, was_done, &picks, &ranks, playoff) else {
        return Ok(Reply::json(200, &serde_json::json!({ "generation": season.generation, "version": current })));
    };
    // The version is the newest stamp on any row, so a new one must sort after
    // the old even when this clock is behind the one that wrote it.
    let after = expected.parse::<Timestamp>().ok().and_then(|t| t.checked_add(SignedDuration::from_millis(1)).ok());
    let version = after.map_or(now, |t| t.max(now)).strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    match storage.save_picks(user.id, season.id, &changes, &version, expected).await? {
        Some(generation) => Ok(Reply::json(200, &serde_json::json!({ "generation": generation, "version": version }))),
        None => picks_conflict(storage, season.id, user.id).await,
    }
}

/// The refusal of a save made from an out-of-date set, carrying the current one.
async fn picks_conflict<S: Storage>(storage: &S, season: SeasonId, user: UserId) -> Result<Reply, S::Error> {
    let version = storage.picks_version(user, season).await?;
    let all = storage.picks_for_player(user, season).await?;
    let all_ranks = storage.playoff_ranks_for_player(user, season).await?;
    let playoff_done = playoff_done(storage, season, user).await?;
    Ok(Reply::json(
        412,
        &serde_json::json!({
            "error": "picks changed since your copy",
            "version": version,
            "playoff_done": playoff_done,
            "picks": pick_views(&all, user),
            "playoff": rank_views(&all_ranks, user),
        }),
    ))
}

/// Ask the feed for results if a game awaits one. Any player may; with no feed configured
/// nothing happens. The answer says whether a call was made, and the client then rereads the games.
async fn refresh_results<S: Storage, F: ResultsFeed>(
    storage: &S,
    feed: Option<&F>,
    identity: Identity<'_>,
    email_key: &[u8],
    now: Timestamp,
) -> Result<Reply, S::Error> {
    if let Err(reply) = require_user(storage, identity, email_key).await? {
        return Ok(reply);
    }
    let outcome = match feed {
        Some(feed) => refresh(storage, feed, Trigger::Request, now).await?,
        None => Default::default(),
    };
    Ok(Reply::json(200, &serde_json::json!({ "called": outcome.called, "failed": outcome.failure.is_some() })))
}

/// The month's call count and, for each game, whether it has a feed id, when the feed next polls it
/// (`null` once it has given up; meaningful while the game has no result) and what it flagged.
async fn feed_progress<S: Storage>(storage: &S, year: &str, req: &Request<'_>, email_key: &[u8], now: Timestamp) -> Result<Reply, S::Error> {
    if let Err(reply) = require_admin_or_automation(storage, req, email_key).await? {
        return Ok(reply);
    }
    let Some(season) = season_by_year(storage, year).await? else {
        return Ok(Reply::error(404, "no such season"));
    };
    let data = SeasonData::load(storage, season.id).await?;
    let games: Vec<_> = data
        .states
        .iter()
        .filter_map(|st| {
            let game = data.games.iter().find(|g| g.id == st.game_id)?;
            Some(serde_json::json!({ "game_id": st.game_id, "has_id": st.external_id.is_some(), "next_poll_at": next_poll(game.kickoff_at, st.polls, st.polled_at), "flag": st.flag }))
        })
        .collect();
    let calls = storage.feed_calls(&now.strftime("%Y-%m").to_string()).await?;
    Ok(Reply::json(200, &serde_json::json!({ "calls": calls, "limit": CALLS_PER_MONTH, "games": games })))
}

/// The signed-in admin, or the reply that turns the caller away.
async fn require_admin<S: Storage>(
    storage: &S,
    identity: Identity<'_>,
    email_key: &[u8],
) -> Result<Result<User, Reply>, S::Error> {
    Ok(match require_user(storage, identity, email_key).await? {
        Ok(user) if !user.is_admin => Err(Reply::error(403, "admin only")),
        other => other,
    })
}

async fn record_result<S: Storage>(
    storage: &S,
    year: &str,
    game_id: &str,
    req: &Request<'_>,
    email_key: &[u8],
) -> Result<Reply, S::Error> {
    let (season, game_id) = match game_in_season(storage, year, game_id, req, email_key).await? {
        Ok(found) => found,
        Err(reply) => return Ok(reply),
    };
    let Ok(body) = serde_json::from_slice::<ResultBody>(req.body) else {
        return Ok(Reply::error(400, "body must be {\"winner_slot_id\": id}"));
    };
    let slots = storage.slots_for_season(season.id).await?;
    if !slots.iter().any(|s| s.id == body.winner_slot_id && s.game_id == game_id) {
        return Ok(Reply::error(422, "winner_slot_id is not a slot of this game"));
    }
    let result = GameResult { game_id, winner_slot_id: body.winner_slot_id, source: ResultSource::Manual, scores: None };
    let generation = storage.record_result(season.id, result).await?;
    Ok(Reply::json(200, &serde_json::json!({ "generation": generation })))
}

async fn clear_result<S: Storage>(
    storage: &S,
    year: &str,
    game_id: &str,
    req: &Request<'_>,
    email_key: &[u8],
) -> Result<Reply, S::Error> {
    let (season, game_id) = match game_in_season(storage, year, game_id, req, email_key).await? {
        Ok(found) => found,
        Err(reply) => return Ok(reply),
    };
    let generation = storage.clear_result(season.id, game_id).await?;
    Ok(Reply::json(200, &serde_json::json!({ "generation": generation })))
}

/// The season and game a result route names, after the admin check.
async fn game_in_season<S: Storage>(
    storage: &S,
    year: &str,
    game_id: &str,
    req: &Request<'_>,
    email_key: &[u8],
) -> Result<Result<(Season, GameId), Reply>, S::Error> {
    if let Err(reply) = require_admin_or_automation(storage, req, email_key).await? {
        return Ok(Err(reply));
    }
    let Some(season) = season_by_year(storage, year).await? else {
        return Ok(Err(Reply::error(404, "no such season")));
    };
    let game_id = GameId(game_id.parse().unwrap_or(-1));
    if !storage.games_for_season(season.id).await?.iter().any(|g| g.id == game_id) {
        return Ok(Err(Reply::error(404, "no such game in this season")));
    }
    Ok(Ok((season, game_id)))
}

/// The admin or the automation, or the reply that turns the caller away. The
/// automation reaches only the routes that call this.
async fn require_admin_or_automation<S: Storage>(
    storage: &S,
    req: &Request<'_>,
    email_key: &[u8],
) -> Result<Result<(), Reply>, S::Error> {
    if req.identity == Identity::Automation {
        return Ok(Ok(()));
    }
    Ok(require_admin(storage, req.identity, email_key).await?.map(|_| ()))
}

async fn list_deadlines<S: Storage>(storage: &S, year: &str, req: &Request<'_>, email_key: &[u8]) -> Result<Reply, S::Error> {
    if let Err(reply) = require_admin_or_automation(storage, req, email_key).await? {
        return Ok(reply);
    }
    let Some(season) = season_by_year(storage, year).await? else {
        return Ok(Reply::error(404, "no such season"));
    };
    let deadlines: Vec<_> = storage.pick_deadlines().await?.into_iter().filter(|d| d.season_id == season.id).collect();
    Ok(Reply::json(200, &serde_json::json!({ "deadlines": deadlines })))
}

#[derive(Deserialize)]
struct DeadlineBody {
    deadline_at: Timestamp,
}

/// Give a player until `deadline_at` to save picks, though the season has locked.
async fn set_deadline<S: Storage>(
    storage: &S,
    year: &str,
    user: &str,
    req: &Request<'_>,
    email_key: &[u8],
) -> Result<Reply, S::Error> {
    if let Err(reply) = require_admin_or_automation(storage, req, email_key).await? {
        return Ok(reply);
    }
    let Some(season) = season_by_year(storage, year).await? else {
        return Ok(Reply::error(404, "no such season"));
    };
    let user = UserId(user.parse().unwrap_or(-1));
    if !storage.users().await?.iter().any(|u| u.id == user) {
        return Ok(Reply::error(404, "no such player"));
    }
    let Ok(DeadlineBody { deadline_at }) = serde_json::from_slice(req.body) else {
        return Ok(Reply::error(400, "body must be {\"deadline_at\": an RFC 3339 time}"));
    };
    if deadline_at <= season.locks_at {
        return Ok(Reply::error(422, "the deadline must be after the season's lock"));
    }
    storage.set_pick_deadline(season.id, user, deadline_at).await?;
    Ok(Reply::json(200, &serde_json::json!({ "user_id": user, "deadline_at": deadline_at })))
}

async fn remove_deadline<S: Storage>(
    storage: &S,
    year: &str,
    user: &str,
    req: &Request<'_>,
    email_key: &[u8],
) -> Result<Reply, S::Error> {
    if let Err(reply) = require_admin_or_automation(storage, req, email_key).await? {
        return Ok(reply);
    }
    let Some(season) = season_by_year(storage, year).await? else {
        return Ok(Reply::error(404, "no such season"));
    };
    let removed = storage.remove_pick_deadline(season.id, UserId(user.parse().unwrap_or(-1))).await?;
    Ok(if removed { Reply::json(200, &serde_json::json!({})) } else { Reply::error(404, "no such deadline") })
}

/// Check or store a season document for `year`; a stored one is a draft.
async fn put_draft<S: Storage>(
    storage: &S,
    year: &str,
    req: &Request<'_>,
    email_key: &[u8],
    now: Timestamp,
    dry_run: bool,
) -> Result<Reply, S::Error> {
    if let Err(reply) = require_admin_or_automation(storage, req, email_key).await? {
        return Ok(reply);
    }
    let mut doc = match serde_json::from_slice::<SeasonDoc>(req.body) {
        Ok(doc) => doc,
        Err(e) => return Ok(Reply::error(400, &format!("malformed season document: {e}"))),
    };
    if year.parse() != Ok(doc.year) {
        return Ok(Reply::error(422, &format!("the document is for {}, not {year}", doc.year)));
    }
    Ok(match load_season(storage, &mut doc, dry_run, now).await? {
        Ok(summary) => Reply::json(200, &serde_json::json!({ "dry_run": dry_run, "summary": summary })),
        Err(LoadError::Published) => Reply::error(409, "that season is published; only a draft can be replaced"),
        Err(LoadError::Invalid(problems)) => {
            Reply::json(422, &serde_json::json!({ "error": "invalid season document", "problems": problems }))
        }
    })
}

/// The year's draft season, or the reply that explains why not.
async fn require_draft<S: Storage>(storage: &S, year: &str) -> Result<Result<Season, Reply>, S::Error> {
    Ok(match season_by_year(storage, year).await? {
        None => Err(Reply::error(404, "no such season")),
        Some(s) if !s.draft => Err(Reply::error(409, "that season is published")),
        Some(s) => Ok(s),
    })
}

async fn publish_draft<S: Storage>(
    storage: &S,
    year: &str,
    req: &Request<'_>,
    email_key: &[u8],
) -> Result<Reply, S::Error> {
    if let Err(reply) = require_admin(storage, req.identity, email_key).await? {
        return Ok(reply);
    }
    let season = match require_draft(storage, year).await? {
        Ok(season) => season,
        Err(reply) => return Ok(reply),
    };
    Ok(match storage.publish_season(season.year).await? {
        Some(generation) => Reply::json(200, &serde_json::json!({ "generation": generation })),
        None => Reply::error(409, "that season is published"),
    })
}

async fn delete_draft<S: Storage>(
    storage: &S,
    year: &str,
    req: &Request<'_>,
    email_key: &[u8],
) -> Result<Reply, S::Error> {
    if let Err(reply) = require_admin_or_automation(storage, req, email_key).await? {
        return Ok(reply);
    }
    let season = match require_draft(storage, year).await? {
        Ok(season) => season,
        Err(reply) => return Ok(reply),
    };
    storage.delete_draft(season.year).await?;
    Ok(Reply::json(200, &serde_json::json!({ "deleted": season.year })))
}

const MAX_NAME_CHARS: usize = 30;

#[derive(Deserialize)]
struct NameBody {
    display_name: String,
}

/// Change the caller's own name; the unique index on names decides whether it is taken.
async fn rename_me<S: Storage>(storage: &S, req: &Request<'_>, email_key: &[u8]) -> Result<Reply, S::Error> {
    let user = match require_user(storage, req.identity, email_key).await? {
        Ok(user) => user,
        Err(reply) => return Ok(reply),
    };
    let Ok(NameBody { display_name }) = serde_json::from_slice(req.body) else {
        return Ok(Reply::error(400, "body must be {\"display_name\": text}"));
    };
    if display_name.chars().any(char::is_control) {
        return Ok(Reply::error(422, "Names can't contain control characters."));
    }
    let name = display_name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Ok(Reply::error(422, &format!("Use 1 to {MAX_NAME_CHARS} characters.")));
    }
    Ok(if storage.rename_user(user.id, &name).await? {
        Reply::json(200, &serde_json::json!({ "display_name": name }))
    } else {
        Reply::error(409, "That name is taken.")
    })
}

const MAX_REQUEST_CHARS: u32 = 2000;
const REQUESTS_PER_PLAYER: u32 = 100;

async fn my_requests<S: Storage>(storage: &S, identity: Identity<'_>, email_key: &[u8]) -> Result<Reply, S::Error> {
    let user = match require_user(storage, identity, email_key).await? {
        Ok(user) => user,
        Err(reply) => return Ok(reply),
    };
    let requests = storage.feature_requests(Some(user.id), false).await?;
    Ok(Reply::json(200, &serde_json::json!({ "requests": requests })))
}

#[derive(Deserialize)]
struct RequestBody {
    body: String,
}

async fn add_request<S: Storage>(
    storage: &S,
    req: &Request<'_>,
    email_key: &[u8],
    now: Timestamp,
) -> Result<Reply, S::Error> {
    let user = match require_user(storage, req.identity, email_key).await? {
        Ok(user) => user,
        Err(reply) => return Ok(reply),
    };
    let Ok(RequestBody { body }) = serde_json::from_slice(req.body) else {
        return Ok(Reply::error(400, "body must be {\"body\": text}"));
    };
    let body = body.trim();
    if body.is_empty() {
        return Ok(Reply::error(422, "write something first"));
    }
    if body.chars().count() > MAX_REQUEST_CHARS as usize {
        return Ok(Reply::error(422, &format!("keep it under {MAX_REQUEST_CHARS} characters")));
    }
    Ok(match storage.add_feature_request(user.id, body, now, REQUESTS_PER_PLAYER).await? {
        Some(id) => Reply::json(201, &serde_json::json!({ "id": id })),
        None => Reply::error(429, "You've reached the limit for requests."),
    })
}

/// Everyone's requests, those not yet ingested first; `new_only` drops the rest.
async fn all_requests<S: Storage>(
    storage: &S,
    new_only: bool,
    req: &Request<'_>,
    email_key: &[u8],
) -> Result<Reply, S::Error> {
    if let Err(reply) = require_admin_or_automation(storage, req, email_key).await? {
        return Ok(reply);
    }
    let mut requests = storage.feature_requests(None, new_only).await?;
    requests.sort_by_key(|r| r.ingested_at.is_some());
    Ok(Reply::json(200, &serde_json::json!({ "requests": requests })))
}

async fn ingest_request<S: Storage>(
    storage: &S,
    id: &str,
    req: &Request<'_>,
    email_key: &[u8],
    now: Timestamp,
) -> Result<Reply, S::Error> {
    if let Err(reply) = require_admin_or_automation(storage, req, email_key).await? {
        return Ok(reply);
    }
    let found = match id.parse() {
        Ok(id) => storage.ingest_feature_request(id, now).await?,
        Err(_) => false,
    };
    Ok(if found { Reply::json(200, &serde_json::json!({})) } else { Reply::error(404, "no such request") })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use pollster::block_on;
    use std::cell::{Cell, RefCell};

    const KEY: &[u8] = b"test-key";
    const NOW: &str = "2023-12-21T00:00:00Z";

    /// Two seasons over the same two games: 2023 is open, 2022 is locked.
    /// Game 1 is slots 10/11, game 2 is slots 20/21.
    struct Fake {
        users: RefCell<Vec<User>>,
        picks: RefCell<Vec<Pick>>,
        ranks: RefCell<Vec<PlayoffRank>>,
        status: RefCell<Vec<PlayoffStatus>>,
        requests: RefCell<Vec<(UserId, FeatureRequest)>>,
        deadlines: RefCell<Vec<PickDeadline>>,
        results: RefCell<Vec<GameResult>>,
        format: PlayoffFormat,
        /// Bracket games, their slots and teams, on top of the two bowls.
        bracket: (Vec<Game>, Vec<GameSlot>, Vec<TeamSeason>),
        generation: Cell<u64>,
        versions: RefCell<std::collections::HashMap<i64, String>>,
    }

    fn user(id: i64, name: &str, email: Option<&str>, is_admin: bool) -> User {
        User {
            id: UserId(id),
            email_hash: email.map(|e| email_hash(KEY, e)),
            display_name: name.into(),
            is_admin,
        }
    }

    fn game(id: i64) -> Game {
        Game {
            id: GameId(id),
            season_id: SeasonId(1),
            event_id: EventId(id),
            display_name: (id == 2).then(|| "Renamed Bowl".into()),
            kickoff_at: format!("2023-12-2{}T00:00:00Z", 3 - id).parse().unwrap(),
            fixed_wager: None,
            playoff: false,
        }
    }

    enum Side {
        Team(i64),
        Win(i64),
    }

    /// A bracket of `size` teams (team id = 100 + seed) where seeds 1..=byes
    /// skip the first round; games are 100, 101, ... in round order and a game's slots
    /// are `game * 10` and `game * 10 + 1`.
    fn field(size: usize, byes: usize) -> (Vec<Game>, Vec<GameSlot>, Vec<TeamSeason>) {
        let mut specs: Vec<(i64, [Side; 2])> = Vec::new();
        let mut add = |a: Side, b: Side| {
            let id = 100 + specs.len() as i64;
            specs.push((id, [a, b]));
            id
        };
        let first = (size - byes) / 2;
        let mut pairs: Vec<[Side; 2]> = if first > 0 {
            let winners: Vec<i64> =
                (0..first).map(|k| add(Side::Team((byes + 1 + k) as i64), Side::Team((size - k) as i64))).collect();
            (0..byes).map(|k| [Side::Team(k as i64 + 1), Side::Win(winners[byes - 1 - k])]).collect()
        } else {
            (0..size / 2).map(|k| [Side::Team(k as i64 + 1), Side::Team((size - k) as i64)]).collect()
        };
        loop {
            let ids: Vec<i64> = pairs.into_iter().map(|[a, b]| add(a, b)).collect();
            if ids.len() == 1 {
                break;
            }
            pairs = (0..ids.len() / 2).map(|k| [Side::Win(ids[k]), Side::Win(ids[ids.len() - 1 - k])]).collect();
        }
        let mut games = Vec::new();
        let mut slots = Vec::new();
        for (id, sides) in specs {
            games.push(Game {
                id: GameId(id),
                season_id: SeasonId(1),
                event_id: EventId(id),
                display_name: Some(format!("Playoff {id}")),
                kickoff_at: "2023-12-30T00:00:00Z".parse().unwrap(),
                fixed_wager: None,
                playoff: true,
            });
            for (k, side) in sides.into_iter().enumerate() {
                let (source, seed) = match side {
                    Side::Team(t) => (SlotSource::Team { team_season_id: TeamSeasonId(100 + t) }, Some(t as u16)),
                    Side::Win(g) => (SlotSource::WinnerOf { game_id: GameId(g) }, None),
                };
                slots.push(GameSlot { id: SlotId(id * 10 + k as i64), game_id: GameId(id), slot_index: k as u8, source, seed });
            }
        }
        let teams = (1..=size as i64)
            .map(|seed| TeamSeason { id: TeamSeasonId(100 + seed), name: format!("Team {seed}"), mascot: None, color: None, alt_color: None, rank: None, record: None })
            .collect();
        (games, slots, teams)
    }

    fn pick(user: i64, game: i64, slot: i64, confidence: u32) -> Pick {
        Pick {
            user_id: UserId(user),
            game_id: GameId(game),
            season_id: SeasonId(1),
            slot_id: Some(SlotId(slot)),
            confidence: Some(confidence),
        }
    }

    fn fake(users: Vec<User>, picks: Vec<Pick>, results: Vec<GameResult>) -> Fake {
        Fake {
            users: RefCell::new(users),
            picks: RefCell::new(picks),
            ranks: RefCell::new(vec![]),
            results: RefCell::new(results),
            format: PlayoffFormat::Fixed,
            bracket: Default::default(),
            generation: Cell::new(1),
            status: RefCell::new(vec![]),
            requests: RefCell::new(vec![]),
            deadlines: RefCell::new(vec![]),
            versions: RefCell::new([(2, "v0".to_string())].into()),
        }
    }

    struct NoFeed;

    impl ResultsFeed for NoFeed {
        async fn games(&self, _: u16) -> Result<Vec<crate::results_feed::FeedGame>, String> {
            Err("no feed".into())
        }
    }

    impl Storage for Fake {
        type Error = ();
        async fn seasons(&self) -> Result<Vec<Season>, ()> {
            let at = |y: u16, locks: &str| Season {
                id: SeasonId(y as i64 - 2022),
                year: y,
                locks_at: locks.parse().unwrap(),
                generation: self.generation.get(),
                playoff_format: self.format,
                practice: false,
                draft: false,
            };
            Ok(vec![at(2022, "2022-12-01T00:00:00Z"), at(2023, "2024-01-01T00:00:00Z")])
        }
        async fn season_by_year(&self, year: u16) -> Result<Option<Season>, ()> {
            Ok(self.seasons().await?.into_iter().find(|s| s.year == year).map(|mut s| {
                s.id = SeasonId(1);
                s
            }))
        }
        async fn games_for_season(&self, _: SeasonId) -> Result<Vec<Game>, ()> {
            Ok([vec![game(1), game(2)], self.bracket.0.clone()].concat())
        }
        async fn slots_for_season(&self, _: SeasonId) -> Result<Vec<GameSlot>, ()> {
            let slot = |id: i64, game_id: i64, slot_index: u8, source: SlotSource| GameSlot {
                id: SlotId(id),
                game_id: GameId(game_id),
                slot_index,
                source,
                seed: None,
            };
            let team = |t: i64| SlotSource::Team { team_season_id: TeamSeasonId(t) };
            let bowls = vec![
                slot(21, 2, 1, SlotSource::WinnerOf { game_id: GameId(1) }),
                slot(10, 1, 0, team(1)),
                slot(11, 1, 1, team(2)),
                slot(20, 2, 0, team(1)),
            ];
            Ok([bowls, self.bracket.1.clone()].concat())
        }
        async fn team_seasons_for_season(&self, _: SeasonId) -> Result<Vec<TeamSeason>, ()> {
            let ts = |id: i64, name: &str| TeamSeason {
                id: TeamSeasonId(id),
                name: name.into(),
                mascot: (id == 1).then(|| "Owls".into()),
                color: (id == 1).then(|| "#102030".into()),
                alt_color: None,
                rank: (id == 1).then_some(3),
                record: Some("10-2".into()),
            };
            Ok([vec![ts(1, "Alpha"), ts(2, "Beta")], self.bracket.2.clone()].concat())
        }
        async fn playoff_ranks_for_season(&self, _: SeasonId) -> Result<Vec<PlayoffRank>, ()> {
            Ok(self.ranks.borrow().clone())
        }
        async fn events(&self) -> Result<Vec<Event>, ()> {
            Ok(vec![Event { id: EventId(1), slug: "first".into(), name: "First Bowl".into() }])
        }
        async fn teams(&self) -> Result<Vec<Team>, ()> {
            Ok(vec![])
        }
        async fn replace_draft(&self, _: &SeasonDoc, _: Timestamp) -> Result<(), ()> {
            unimplemented!("season loading is tested against SQLite")
        }
        async fn publish_season(&self, _: u16) -> Result<Option<u64>, ()> {
            unimplemented!("season loading is tested against SQLite")
        }
        async fn delete_draft(&self, _: u16) -> Result<(), ()> {
            unimplemented!("season loading is tested against SQLite")
        }
        async fn results_for_season(&self, _: SeasonId) -> Result<Vec<GameResult>, ()> {
            Ok(self.results.borrow().clone())
        }
        async fn picks_for_season(&self, _: SeasonId) -> Result<Vec<Pick>, ()> {
            Ok(self.picks.borrow().clone())
        }
        async fn picks_for_player(&self, user: UserId, _: SeasonId) -> Result<Vec<Pick>, ()> {
            Ok(self.picks.borrow().iter().filter(|p| p.user_id == user).copied().collect())
        }
        async fn playoff_ranks_for_player(&self, user: UserId, _: SeasonId) -> Result<Vec<PlayoffRank>, ()> {
            Ok(self.ranks.borrow().iter().filter(|r| r.user_id == user).copied().collect())
        }
        async fn archive(&self, _: &[SeasonId]) -> Result<Archive, ()> {
            let id = SeasonId(1);
            Ok(Archive {
                games: self.games_for_season(id).await?,
                slots: self.slots_for_season(id).await?,
                results: self.results_for_season(id).await?,
                picks: self.picks_for_season(id).await?,
                ranks: self.playoff_ranks_for_season(id).await?,
            })
        }
        async fn user_by_email_hash(&self, hash: &EmailHash) -> Result<Option<User>, ()> {
            Ok(self.users.borrow().iter().find(|u| u.email_hash.as_ref() == Some(hash)).cloned())
        }
        async fn users(&self) -> Result<Vec<User>, ()> {
            Ok(self.users.borrow().clone())
        }
        async fn playoff_status_for_season(&self, _: SeasonId) -> Result<Vec<PlayoffStatus>, ()> {
            Ok(self.status.borrow().clone())
        }
        async fn picks_version(&self, user: UserId, _: SeasonId) -> Result<Option<String>, ()> {
            Ok(self.versions.borrow().get(&user.0).cloned())
        }
        async fn save_picks(&self, user: UserId, _: SeasonId, changes: &PickChanges, version: &str, base: &str) -> Result<Option<u64>, ()> {
            let mut versions = self.versions.borrow_mut();
            if base != versions.get(&user.0).map_or("", String::as_str) {
                return Ok(None);
            }
            let playoff = changes.playoff;
            let mut status = self.status.borrow_mut();
            if !status.iter().any(|s| s.user_id == user) {
                status.push(PlayoffStatus { user_id: user, done: false, moves: 0 });
            }
            let mine = status.iter_mut().find(|s| s.user_id == user).unwrap();
            mine.done = playoff.done;
            mine.moves += u32::from(playoff.changed);
            versions.insert(user.0, version.into());
            let mut all = self.picks.borrow_mut();
            all.retain(|p| {
                p.user_id != user || !(changes.removed_games.contains(&p.game_id) || changes.picks.iter().any(|n| n.game_id == p.game_id))
            });
            all.extend_from_slice(&changes.picks);
            let mut ranks = self.ranks.borrow_mut();
            ranks.retain(|r| {
                r.user_id != user
                    || !(changes.removed_teams.contains(&r.team_season_id) || changes.ranks.iter().any(|n| n.team_season_id == r.team_season_id))
            });
            ranks.extend_from_slice(&changes.ranks);
            self.generation.set(self.generation.get() + 1);
            Ok(Some(self.generation.get()))
        }
        async fn rename_user(&self, user: UserId, name: &str) -> Result<bool, ()> {
            let mut users = self.users.borrow_mut();
            let same = |a: &str| a.trim().to_lowercase() == name.trim().to_lowercase();
            if users.iter().any(|u| u.id != user && same(&u.display_name)) {
                return Ok(false);
            }
            users.iter_mut().find(|u| u.id == user).unwrap().display_name = name.into();
            Ok(true)
        }
        async fn feature_requests(&self, user: Option<UserId>, new_only: bool) -> Result<Vec<FeatureRequest>, ()> {
            let all = self.requests.borrow();
            let wanted = all.iter().filter(|(u, r)| user.is_none_or(|w| w == *u) && !(new_only && r.ingested_at.is_some()));
            Ok(wanted.map(|(_, r)| r.clone()).rev().collect())
        }
        async fn add_feature_request(&self, user: UserId, body: &str, at: Timestamp, limit: u32) -> Result<Option<i64>, ()> {
            let mut all = self.requests.borrow_mut();
            if all.iter().filter(|(u, _)| *u == user).count() >= limit as usize {
                return Ok(None);
            }
            let id = all.len() as i64 + 1;
            let display_name = self.users.borrow().iter().find(|u| u.id == user).unwrap().display_name.clone();
            all.push((user, FeatureRequest { id, display_name, body: body.into(), created_at: at.to_string(), ingested_at: None }));
            Ok(Some(id))
        }
        async fn ingest_feature_request(&self, id: i64, at: Timestamp) -> Result<bool, ()> {
            let mut all = self.requests.borrow_mut();
            let Some((_, r)) = all.iter_mut().find(|(_, r)| r.id == id) else { return Ok(false) };
            r.ingested_at.get_or_insert(at.to_string());
            Ok(true)
        }
        async fn pick_deadlines(&self) -> Result<Vec<PickDeadline>, ()> {
            Ok(self.deadlines.borrow().clone())
        }
        async fn set_pick_deadline(&self, season: SeasonId, user: UserId, at: Timestamp) -> Result<(), ()> {
            let mut all = self.deadlines.borrow_mut();
            all.retain(|d| d.user_id != user);
            all.push(PickDeadline { season_id: season, user_id: user, deadline_at: at });
            Ok(())
        }
        async fn remove_pick_deadline(&self, _: SeasonId, user: UserId) -> Result<bool, ()> {
            let mut all = self.deadlines.borrow_mut();
            let before = all.len();
            all.retain(|d| d.user_id != user);
            Ok(all.len() < before)
        }
        async fn record_result(&self, _: SeasonId, result: GameResult) -> Result<u64, ()> {
            let mut all = self.results.borrow_mut();
            all.retain(|r| r.game_id != result.game_id);
            all.push(result);
            self.generation.set(self.generation.get() + 1);
            Ok(self.generation.get())
        }
        async fn backup_status(&self) -> Result<Option<BackupStatus>, ()> {
            Ok(None)
        }
        async fn record_backup(&self, _: Timestamp, _: Result<Timestamp, &str>) -> Result<(), ()> {
            Ok(())
        }
        async fn feed_seasons(&self, _: Timestamp, _: u32) -> Result<Vec<Season>, ()> {
            Ok(vec![])
        }
        async fn feed_states(&self, _: SeasonId) -> Result<Vec<FeedState>, ()> {
            Ok(vec![])
        }
        async fn reserve_feed_call(&self, _: &str, _: Timestamp, _: u32, _: Timestamp) -> Result<bool, ()> {
            Ok(false)
        }
        async fn feed_calls(&self, _: &str) -> Result<u32, ()> {
            Ok(0)
        }
        async fn apply_feed(&self, _: SeasonId, _: &[FeedUpdate]) -> Result<(), ()> {
            Ok(())
        }
        async fn clear_result(&self, _: SeasonId, game: GameId) -> Result<u64, ()> {
            self.results.borrow_mut().retain(|r| r.game_id != game);
            self.generation.set(self.generation.get() + 1);
            Ok(self.generation.get())
        }
    }

    impl<'a> From<Option<&'a str>> for Identity<'a> {
        fn from(email: Option<&'a str>) -> Self {
            email.map_or(Identity::Anonymous, Identity::Email)
        }
    }

    fn send<'a>(fake: &Fake, method: &str, path: &str, identity: impl Into<Identity<'a>>, body: &str) -> (u16, serde_json::Value) {
        send_at(fake, NOW, method, path, identity, body)
    }

    fn send_at<'a>(
        fake: &Fake,
        now: &str,
        method: &str,
        path: &str,
        identity: impl Into<Identity<'a>>,
        body: &str,
    ) -> (u16, serde_json::Value) {
        let req = Request {
            method,
            path,
            identity: identity.into(),
            content_type: Some("application/json"),
            origin: None,
            host: Some("pool.test"),
            body: body.as_bytes(),
        };
        let r = block_on(route(fake, None::<&NoFeed>, &req, KEY, now.parse().unwrap())).unwrap();
        (r.status, serde_json::from_str(&r.body).unwrap())
    }

    fn get<'a>(fake: &Fake, path: &str, identity: impl Into<Identity<'a>>) -> (u16, serde_json::Value) {
        send(fake, "GET", path, identity, "")
    }

    const ANN: &str = "ann@example.com";
    const BO: &str = "bo@example.com";

    fn pool() -> Fake {
        fake(
            vec![
                user(1, "Ann", Some(ANN), true),
                user(2, "Bo", Some(BO), false),
            ],
            vec![pick(2, 1, 10, 1), pick(2, 2, 20, 2)],
            vec![],
        )
    }

    #[test]
    fn standings_rank_ties_and_order() {
        // Game 1 won by slot 10, game 2 undecided. Ann and Bo tie on both
        // numbers; Cy has fewer points banked; Di banked the same as Ann/Bo
        // but can still reach more.
        let fake = fake(
            vec![
                user(1, "Bo", None, false),
                user(2, "Ann", None, false),
                user(3, "Cy", None, false),
                user(4, "Di", None, false),
            ],
            vec![
                pick(1, 1, 10, 1), pick(1, 2, 20, 2),
                pick(2, 1, 10, 1), pick(2, 2, 20, 2),
                pick(3, 1, 11, 2), pick(3, 2, 20, 1),
                pick(4, 1, 10, 1), pick(4, 2, 20, 5),
            ],
            vec![GameResult { game_id: GameId(1), winner_slot_id: SlotId(10), source: ResultSource::Manual, scores: None }],
        );
        let (status, body) = send_at(&fake, LOCKED, "GET", "/api/seasons/2023/standings", None, "");
        assert_eq!(status, 200);
        let rows: Vec<(u64, String, u64, u64, u64)> = body["standings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let n = |k: &str| r[k].as_f64().unwrap() as u64;
                (n("rank"), r["display_name"].as_str().unwrap().into(), n("total"), n("remaining"), n("max_possible"))
            })
            .collect();
        assert_eq!(
            rows,
            [
                (1, "Di".into(), 1, 5, 6),
                (2, "Ann".into(), 1, 2, 3),
                (2, "Bo".into(), 1, 2, 3),
                (4, "Cy".into(), 0, 1, 1),
            ]
        );
        assert_eq!(get(&fake, "/api/seasons/1999/standings", None).0, 404);
        assert_eq!(get(&fake, "/api/seasons/x/standings", None).0, 404);
    }

    #[test]
    fn seasons_newest_first_with_lock_state() {
        let (_, body) = get(&pool(), "/api/seasons", None);
        assert_eq!(body, serde_json::json!({"seasons": [{"year": 2023, "locked": false, "locks_at": "2024-01-01T00:00:00Z", "practice": false, "draft": false}, {"year": 2022, "locked": true, "locks_at": "2022-12-01T00:00:00Z", "practice": false, "draft": false}]}));
    }

    #[test]
    fn me_cases_and_unknown_paths() {
        let fake = pool();
        for (identity, expected) in [
            (None, r#"{"signed_in":false}"#),
            (Some("stranger@example.com"), r#"{"signed_in":true,"known":false}"#),
            (Some(" ANN@example.com"), r#"{"signed_in":true,"known":true,"id":1,"display_name":"Ann","is_admin":true}"#),
        ] {
            assert_eq!(get(&fake, "/api/me", identity), (200, serde_json::from_str(expected).unwrap()));
        }
        assert_eq!(get(&fake, "/api/nope", None).0, 404);
        assert_eq!(send(&fake, "POST", "/api/me", None, "{}").0, 405);
    }

    #[test]
    fn games_come_in_kickoff_order_with_slots_resolved() {
        let (status, body) = get(&pool(), "/api/seasons/2023/games", None);
        assert_eq!(status, 200);
        // Game 2 kicks off first; its own display name wins over the event's.
        let games = body["games"].as_array().unwrap();
        assert_eq!(games.iter().map(|g| g["id"].as_i64().unwrap()).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(games[0]["name"], "Renamed Bowl");
        assert_eq!(games[1]["name"], "First Bowl");
        // Slots in slot_index order: a team, or a feeder game.
        assert_eq!(games[0]["slots"][0]["team"], serde_json::json!({
            "name": "Alpha", "mascot": "Owls", "color": "#102030", "alt_color": null, "rank": 3, "record": "10-2"
        }));
        assert_eq!(games[0]["slots"][1]["winner_of"], 1);
        assert!(games[0]["slots"][1]["team"].is_null());
        assert!(games[0]["winner_slot_id"].is_null());
    }

    #[test]
    fn other_players_picks_stay_hidden_until_the_season_locks() {
        let fake = pool();
        let names = |body: &serde_json::Value| {
            body["players"].as_array().unwrap().iter().map(|p| p["display_name"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        // Open season: Bo sees only Bo, Ann (no picks) and anonymous see nothing.
        assert_eq!(names(&get(&fake, "/api/seasons/2023/picks", Some(BO)).1), ["Bo"]);
        assert!(names(&get(&fake, "/api/seasons/2023/picks", Some(ANN)).1).is_empty());
        assert!(names(&get(&fake, "/api/seasons/2023/picks", None).1).is_empty());
        // Locked season: everyone's picks are public, including to anonymous.
        let (_, body) = get(&fake, "/api/seasons/2022/picks", None);
        assert_eq!(names(&body), ["Bo"]);
        assert_eq!(body["locked"], true);
        assert_eq!(body["players"][0]["picks"][0], serde_json::json!({"game_id": 1, "slot_id": 10, "confidence": 1}));
    }

    #[test]
    fn writes_need_a_known_player_and_results_an_admin() {
        let fake = pool();
        let entry = r#"{"picks":[{"game_id":1,"slot_id":11,"confidence":2},{"game_id":2,"slot_id":20,"confidence":1}]}"#;
        let result = r#"{"winner_slot_id":10}"#;
        let picks = "/api/seasons/2023/picks";
        let game1 = "/api/admin/seasons/2023/games/1/result";
        assert_eq!(send(&fake, "PUT", picks, None, entry).0, 401);
        assert_eq!(send(&fake, "PUT", picks, Some("stranger@example.com"), entry).0, 403);
        assert_eq!(send(&fake, "POST", game1, None, result).0, 401);
        assert_eq!(send(&fake, "POST", game1, Some(BO), result).0, 403);
        assert_eq!(send(&fake, "DELETE", game1, Some(BO), "").0, 403);
        assert!(fake.results.borrow().is_empty());

        assert_eq!(send(&fake, "PUT", picks, Some(BO), entry), (200, serde_json::json!({"generation": 2, "version": "2023-12-21T00:00:00.000Z"})));
        assert_eq!(fake.picks.borrow()[0], pick(2, 1, 11, 2));
        // The automation records and clears results too.
        assert_eq!(send(&fake, "POST", game1, BOT, result).0, 200);
        assert_eq!(fake.results.borrow().len(), 1);
        assert_eq!(send(&fake, "DELETE", game1, BOT, "").0, 200);
        assert!(fake.results.borrow().is_empty());
        assert_eq!(send(&fake, "POST", game1, Some(ANN), result).0, 200);
        // An admin can fix a mistake by recording again.
        assert_eq!(send(&fake, "POST", game1, Some(ANN), r#"{"winner_slot_id":11}"#).0, 200);
        assert_eq!(fake.results.borrow().len(), 1);
        assert_eq!(fake.results.borrow()[0].source, ResultSource::Manual);
        // The result shows in the games list and moves the standings.
        assert_eq!(get(&fake, "/api/seasons/2023/games", None).1["games"][1]["winner_slot_id"], 11);
        assert_eq!(send_at(&fake, LOCKED, "GET", "/api/seasons/2023/standings", None, "").1["standings"][0]["total"], 2.0);
        assert_eq!(send(&fake, "DELETE", game1, Some(ANN), "").0, 200);
        assert_eq!(get(&fake, "/api/seasons/2023/games", None).1["games"][1]["winner_slot_id"], serde_json::Value::Null);
    }

    #[test]
    fn a_save_based_on_a_stale_version_is_refused_with_the_current_set() {
        let fake = pool();
        let picks = "/api/seasons/2023/picks";
        let entry = |base: &str| {
            format!(r#"{{{base}"picks":[{{"game_id":1,"slot_id":11,"confidence":2}},{{"game_id":2,"slot_id":20,"confidence":1}}]}}"#)
        };
        let (_, body) = get(&fake, picks, Some(BO));
        assert_eq!(body["version"], "v0");
        assert_eq!(get(&fake, picks, Some(ANN)).1["version"], serde_json::Value::Null);

        let (status, body) = send(&fake, "PUT", picks, Some(BO), &entry(r#""base_version":"old","#));
        assert_eq!(status, 412);
        assert_eq!(body["version"], "v0");
        assert_eq!(body["picks"][0], serde_json::json!({"game_id": 1, "slot_id": 10, "confidence": 1}));
        assert_eq!(fake.picks.borrow()[0], pick(2, 1, 10, 1), "a refused save changes nothing");
        // Someone with no picks expects null, not a version.
        assert_eq!(send(&fake, "PUT", picks, Some(ANN), &entry(r#""base_version":"v0","#)).0, 412);

        assert_eq!(send(&fake, "PUT", picks, Some(BO), &entry(r#""base_version":"v0","#)).0, 200);
        assert_eq!(send(&fake, "PUT", picks, Some(ANN), &entry(r#""base_version":null,"#)).0, 200);
        assert_eq!(send(&fake, "PUT", picks, Some(BO), &entry("")).0, 200, "no base is unconditional");
    }

    #[test]
    fn invalid_entries_get_the_whole_problem_list() {
        let fake = pool();
        let put = |body: &str| send(&fake, "PUT", "/api/seasons/2023/picks", Some(BO), body);
        let problems = |body: &str| {
            let (status, reply) = put(body);
            assert_eq!(status, 422, "{reply}");
            reply["problems"].as_array().unwrap().iter().map(|p| p["problem"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        // Slot 20 belongs to game 2, and game 3 is not in the season.
        assert_eq!(
            problems(r#"{"picks":[{"game_id":1,"slot_id":20,"confidence":1},{"game_id":2,"slot_id":20,"confidence":2},{"game_id":3,"slot_id":1,"confidence":3}]}"#),
            ["slot_not_in_game", "unknown_game"]
        );
        // Duplicate confidence, reported with the value left unused, and a repeated game.
        assert_eq!(
            problems(r#"{"picks":[{"game_id":1,"slot_id":10,"confidence":1},{"game_id":2,"slot_id":20,"confidence":1},{"game_id":2,"slot_id":21,"confidence":2}]}"#),
            ["duplicate_game", "duplicate", "unused"]
        );
        assert_eq!(problems(r#"{"picks":[{"game_id":1,"slot_id":10,"confidence":1}]}"#), ["missing_pick", "unused"]);
        assert_eq!(put("not json").0, 400);
        assert_eq!(fake.picks.borrow().len(), 2, "rejected entries change nothing");
    }

    #[test]
    fn unset_winners_save_read_back_score_nothing_and_show_in_progress() {
        let fake = pool();
        let picks = "/api/seasons/2023/picks";
        // Game 1 has no winner chosen yet; every game is still present.
        let entry = r#"{"picks":[{"game_id":1,"slot_id":null,"confidence":2},{"game_id":2,"slot_id":20,"confidence":1}]}"#;
        assert_eq!(send(&fake, "PUT", picks, Some(BO), entry).0, 200);
        let (_, body) = get(&fake, picks, Some(BO));
        assert_eq!(body["players"][0]["picks"][0], serde_json::json!({"game_id": 1, "slot_id": null, "confidence": 2}));

        // Progress is public before the lock and counts only chosen winners.
        let (status, body) = get(&fake, "/api/seasons/2023/progress", None);
        assert_eq!(status, 200);
        assert_eq!(
            body["players"],
            serde_json::json!([
                {"id": 1, "display_name": "Ann", "picked": 0, "total": 2},
                {"id": 2, "display_name": "Bo", "picked": 1, "total": 2},
            ])
        );

        // The unset game scores 0 even once decided, and was never in play.
        send(&fake, "POST", "/api/admin/seasons/2023/games/1/result", Some(ANN), r#"{"winner_slot_id":10}"#);
        let after = send_at(&fake, LOCKED, "GET", "/api/seasons/2023/standings", None, "").1["standings"][0].clone();
        assert_eq!((after["total"].clone(), after["max_possible"].clone()), (0.0.into(), 1.0.into()));
        assert_eq!(get(&fake, "/api/seasons/1999/progress", None).0, 404);
    }

    #[test]
    fn cross_site_writes_are_refused() {
        let fake = pool();
        let attempt = |content_type, origin| {
            let req = Request {
                method: "POST",
                path: "/api/admin/seasons/2023/games/1/result",
                identity: Identity::Email(ANN),
                content_type,
                origin,
                host: Some("pool.test"),
                body: br#"{"winner_slot_id":10}"#,
            };
            block_on(route(&fake, None::<&NoFeed>, &req, KEY, NOW.parse().unwrap())).unwrap().status
        };
        let json = Some("application/json; charset=utf-8");
        assert_eq!(attempt(Some("text/plain"), None), 415);
        assert_eq!(attempt(None, None), 415);
        assert_eq!(attempt(json, Some("https://evil.test")), 403);
        assert_eq!(attempt(json, Some("null")), 403);
        assert_eq!(attempt(json, Some("https://pool.test")), 200);
        assert_eq!(attempt(json, None), 200);
    }

    /// Both seasons rank a playoff of `size` teams over the two bowls.
    fn rank_pool(size: usize, byes: usize) -> Fake {
        Fake { format: PlayoffFormat::Rank, bracket: field(size, byes), ..pool() }
    }

    const PUT_PICKS: &str = "/api/seasons/2023/picks";

    fn entry(playoff: &str) -> String {
        format!(
            r#"{{"picks":[{{"game_id":1,"slot_id":10,"confidence":1}},{{"game_id":2,"slot_id":20,"confidence":2}}],"playoff":[{playoff}]}}"#
        )
    }

    /// Team `100 + seed` ranked `size + 1 - seed`: the best seed is the most confident.
    fn by_seed(size: usize) -> Vec<String> {
        (1..=size).map(|s| format!(r#"{{"team_season_id":{},"rank":{}}}"#, 100 + s, size + 1 - s)).collect()
    }

    fn win(fake: &Fake, game: i64, slot: i64) {
        let path = format!("/api/admin/seasons/2023/games/{game}/result");
        assert_eq!(send(fake, "POST", &path, Some(ANN), &format!(r#"{{"winner_slot_id":{slot}}}"#)).0, 200);
    }

    /// After the 2023 season's lock, when rankings count.
    const LOCKED: &str = "2024-01-02T00:00:00Z";

    fn bo_standing(fake: &Fake) -> Vec<f64> {
        let (_, body) = send_at(fake, LOCKED, "GET", "/api/seasons/2023/standings", None, "");
        let row = &body["standings"][0];
        assert_eq!(row["display_name"], "Bo");
        ["bowls", "playoff", "total", "remaining", "max_possible", "remaining_bowls", "remaining_playoff"].map(|k| row[k].as_f64().unwrap()).into()
    }

    #[test]
    fn playoff_teams_score_rank_times_wins_and_the_bracket_says_what_is_left() {
        let fake = rank_pool(12, 4);
        assert_eq!(send(&fake, "PUT", PUT_PICKS, Some(BO), &entry(&by_seed(12).join(","))).0, 200);
        // Ranks 12..1 by seed: seeds 1-4 can win 3 games, the rest 4, besides the bowls' 1 + 2.
        assert_eq!(bo_standing(&fake), [0.0, 0.0, 0.0, 273.0, 273.0, 3.0, 270.0]);

        // Seed 5 beats 12, 9 beats 8, 1 beats 9, 5 beats 4, then 1 beats 5.
        for (game, slot) in [(100, 1000), (103, 1031), (104, 1040), (107, 1071), (108, 1080)] {
            win(&fake, game, slot);
        }
        // Seed 1 won twice at rank 12, seed 5 twice at rank 8, seed 9 once at rank 4. Seeds
        // 1, 2, 3, 6, 7, 10 and 11 are alive; the bowls' 3 points are still open.
        assert_eq!(bo_standing(&fake), [0.0, 44.0, 44.0, 150.0, 194.0, 3.0, 147.0]);

        let (_, body) = get(&fake, "/api/seasons/2023/games", None);
        assert_eq!(body["games"].as_array().unwrap().len(), 2, "bracket games are not pick games");
        let playoff = &body["playoff"];
        let run = |seed: usize| {
            let t = &playoff["teams"][seed - 1];
            (t["seed"].as_u64().unwrap(), t["max_wins"].as_u64().unwrap(), t["wins"].as_u64().unwrap(), t["eliminated"].as_bool().unwrap())
        };
        assert_eq!([run(1), run(5), run(9), run(12)], [(1, 3, 2, false), (5, 4, 2, true), (9, 4, 1, true), (12, 4, 0, true)]);
        let rounds: Vec<u64> = playoff["games"].as_array().unwrap().iter().map(|g| g["round"].as_u64().unwrap()).collect();
        assert_eq!(rounds, [0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3]);
        let semi = &playoff["games"][8];
        assert_eq!((semi["winner"].clone(), semi["slots"][0]["winner_of"].clone()), (101.into(), 104.into()));
    }

    #[test]
    fn playoff_points_weigh_the_same_at_any_field_size() {
        // (size, byes, wins for the best seed, wins for the first seed to play)
        for (size, byes, top, first) in [(12, 4, 3, 4), (24, 8, 4, 5)] {
            let fake = rank_pool(size, byes);
            assert_eq!(send(&fake, "PUT", PUT_PICKS, Some(BO), &entry(&by_seed(size).join(","))).0, 200);
            let (_, body) = get(&fake, "/api/seasons/2023/games", None);
            let teams = &body["playoff"]["teams"];
            assert_eq!(teams.as_array().unwrap().len(), size);
            assert_eq!((teams[0]["max_wins"].clone(), teams[byes]["max_wins"].clone()), (top.into(), first.into()));

            // The first seed to play wins its opener, at rank size - byes, scaled by 12/size.
            win(&fake, 100, 1000);
            let [bowls, playoff, total, ..] = bo_standing(&fake)[..] else { unreachable!() };
            assert_eq!((bowls, playoff, total), (0.0, 8.0, 8.0), "{size} teams");
        }
    }

    #[test]
    fn a_ranking_must_be_a_complete_permutation_of_the_playoff_teams() {
        let fake = rank_pool(12, 4);
        let with_last = |last: &str| {
            let mut all = by_seed(12);
            *all.last_mut().unwrap() = last.to_string();
            all.join(",")
        };
        let mut missing = by_seed(12);
        missing.pop();
        for (case, playoff, expected) in [
            ("one team missing", missing.join(","), vec!["missing_team"]),
            ("no ranking", String::new(), vec!["missing_team"; 12]),
            ("a team twice", with_last(r#"{"team_season_id":101,"rank":1}"#), vec!["duplicate_team", "missing_team"]),
            ("a team outside the bracket", with_last(r#"{"team_season_id":1,"rank":1}"#), vec!["unknown_team", "missing_team"]),
            ("rank above N", with_last(r#"{"team_season_id":112,"rank":13}"#), vec!["bad_rank"]),
            ("rank zero", with_last(r#"{"team_season_id":112,"rank":0}"#), vec!["bad_rank"]),
            ("a rank used twice", with_last(r#"{"team_season_id":112,"rank":2}"#), vec!["bad_rank"]),
        ] {
            let (status, reply) = send(&fake, "PUT", PUT_PICKS, Some(BO), &entry(&playoff));
            assert_eq!(status, 422, "{case}: {reply}");
            let problems: Vec<_> = reply["problems"].as_array().unwrap().iter().map(|p| p["problem"].as_str().unwrap()).collect();
            assert_eq!(problems, expected, "{case}");
        }
        // A bracket game takes no pick of its own.
        let body = r#"{"picks":[{"game_id":1,"slot_id":10,"confidence":1},{"game_id":2,"slot_id":20,"confidence":2},{"game_id":100,"slot_id":1000,"confidence":3}],"playoff":[]}"#;
        let (status, reply) = send(&fake, "PUT", PUT_PICKS, Some(BO), body);
        assert_eq!((status, reply["problems"][0]["problem"].clone()), (422, "unknown_game".into()));
        assert!(fake.ranks.borrow().is_empty(), "rejected entries change nothing");

        // A season that does not rank its playoff has no teams to rank.
        let (status, reply) = send(&pool(), "PUT", PUT_PICKS, Some(BO), &entry(r#"{"team_season_id":1,"rank":1}"#));
        assert_eq!((status, reply["problems"][0]["problem"].clone()), (422, "unknown_team".into()));
    }

    #[test]
    fn rankings_are_hidden_until_the_lock_and_save_under_the_version_check() {
        let fake = rank_pool(12, 4);
        let ranks = by_seed(12).join(",");
        let ranking = |who, path| get(&fake, path, who).1["players"][0]["playoff"].as_array().map(Vec::len);
        let (status, saved) = send(&fake, "PUT", PUT_PICKS, Some(BO), &entry(&ranks));
        assert_eq!(status, 200, "{saved}");
        assert_eq!(fake.ranks.borrow().len(), 12);
        // Open season: only Bo sees them. Locked: everyone does, signed in or not.
        assert_eq!((ranking(Some(BO), PUT_PICKS), ranking(Some(ANN), PUT_PICKS), ranking(None, PUT_PICKS)), (Some(12), None, None));
        assert_eq!(ranking(None, "/api/seasons/2022/picks"), Some(12));

        // A save from a stale copy is refused and answered with the current ranking.
        let stale = entry(&ranks).replace(r#""playoff""#, r#""base_version":"old","playoff""#);
        let (status, reply) = send(&fake, "PUT", PUT_PICKS, Some(BO), &stale);
        assert_eq!((status, reply["playoff"].as_array().map(Vec::len)), (412, Some(12)));

        // Once locked, a ranking is refused and the saved one stands.
        let swapped = by_seed(12).into_iter().rev().collect::<Vec<_>>().join(",");
        assert_eq!(send(&fake, "PUT", "/api/seasons/2022/picks", Some(BO), &entry(&swapped)).0, 409);
        assert_eq!(fake.ranks.borrow().iter().find(|r| r.team_season_id == TeamSeasonId(101)).unwrap().rank, 12);
    }

    #[test]
    fn standings_are_empty_until_the_lock() {
        let fake = rank_pool(12, 4);
        assert_eq!(send(&fake, "PUT", PUT_PICKS, Some(BO), &entry(&by_seed(12).join(","))).0, 200);
        let reversed = (1..=12).map(|s| format!(r#"{{"team_season_id":{},"rank":{s}}}"#, 100 + s)).collect::<Vec<_>>().join(",");
        assert_eq!(send(&fake, "PUT", PUT_PICKS, Some(ANN), &entry(&reversed)).0, 200);
        assert_eq!(get(&fake, "/api/seasons/2023/standings", None).1["standings"], serde_json::json!([]));
        let locked = send_at(&fake, LOCKED, "GET", "/api/seasons/2023/standings", None, "").1["standings"].clone();
        assert_ne!(locked[0]["max_possible"], locked[1]["max_possible"]);
    }

    #[test]
    fn progress_tells_untouched_started_and_done_playoff_rankings() {
        let fake = rank_pool(12, 4);
        let states = |fake: &Fake| {
            let (_, body) = get(fake, "/api/seasons/2023/progress", None);
            body["players"].as_array().unwrap().iter().map(|p| p["playoff_state"].clone()).collect::<Vec<_>>()
        };
        let mine = |fake: &Fake| get(fake, PUT_PICKS, Some(BO)).1["playoff_done"].clone();
        let forward = entry(&by_seed(12).join(","));
        let backward = entry(&(1..=12).map(|s| format!(r#"{{"team_season_id":{},"rank":{s}}}"#, 100 + s)).collect::<Vec<_>>().join(","));
        let done = |entry: &str| entry.replace(r#""playoff""#, r#""playoff_done":true,"playoff""#);
        let save = |body: &str| assert_eq!(send(&fake, "PUT", PUT_PICKS, Some(BO), body).0, 200);
        assert_eq!(states(&fake), ["untouched", "untouched"]);

        // The first save is the auto-shuffle, and saving the same ranking again changes nothing.
        save(&forward);
        save(&forward);
        // Two changes are not yet enough, the third is.
        save(&backward);
        save(&forward);
        assert_eq!(states(&fake), ["untouched", "untouched"]);
        save(&backward);
        assert_eq!(states(&fake), ["untouched", "started"]);

        // Confirming makes it done; editing afterwards keeps it, saving without the flag withdraws it.
        save(&done(&backward));
        assert_eq!((states(&fake), mine(&fake)), (vec!["untouched".into(), "done".into()], true.into()));
        save(&done(&forward));
        assert_eq!(states(&fake), ["untouched", "done"]);
        save(&forward);
        assert_eq!((states(&fake), mine(&fake)), (vec!["untouched".into(), "started".into()], false.into()));

        // A refused (stale) save changes nothing and the answer carries the confirmation.
        save(&done(&forward));
        let stale = forward.replace(r#""playoff""#, r#""base_version":"old","playoff""#);
        assert_eq!(send(&fake, "PUT", PUT_PICKS, Some(BO), &stale).1["playoff_done"], true);
        assert_eq!(states(&fake), ["untouched", "done"]);

        // A confirmed ranking naming a team the bracket no longer has is not complete.
        fake.ranks.borrow_mut()[0].team_season_id = TeamSeasonId(1);
        assert_eq!(states(&fake), ["untouched", "started"]);
        let (_, plain) = get(&pool(), "/api/seasons/2023/progress", None);
        assert!(plain["players"][0].get("playoff_state").is_none());
    }

    #[test]
    fn a_playoff_flag_means_nothing_in_a_season_that_does_not_rank() {
        let fake = Fake { bracket: field(12, 4), ..pool() };
        let (_, body) = get(&fake, "/api/seasons/2023/games", None);
        assert_eq!(body["games"].as_array().unwrap().len(), 13);
        assert!(body.get("playoff").is_none());
        assert_eq!(get(&fake, "/api/seasons/2023/standings", None).1["playoff_ranked"], false);
    }

    const BOT: Identity = Identity::Automation;

    #[test]
    fn a_player_renames_themself_and_the_new_name_is_everywhere() {
        let fake = pool();
        let rename = |who, name: &str| send(&fake, "PUT", "/api/me", who, &serde_json::json!({ "display_name": name }).to_string());
        assert_eq!(rename(Identity::Email(BO), "  Bo   Peep "), (200, serde_json::json!({"display_name": "Bo Peep"})));
        let progress = get(&fake, "/api/seasons/2023/progress", None).1;
        assert_eq!(progress["players"][0]["display_name"], "Ann");
        assert_eq!(progress["players"][1]["display_name"], "Bo Peep");
        // Only their own capitalisation: allowed; someone else's name in any case: taken.
        assert_eq!(rename(Identity::Email(BO), "bo PEEP").0, 200);
        assert_eq!(rename(Identity::Email(BO), "ann"), (409, serde_json::json!({"error": "That name is taken."})));
        assert_eq!(get(&fake, "/api/me", Identity::Email(BO)).1["display_name"], "bo PEEP");
    }

    #[test]
    fn renames_are_validated_and_for_known_players_only() {
        let fake = pool();
        let rename = |who, name: &str| send(&fake, "PUT", "/api/me", who, &serde_json::json!({ "display_name": name }).to_string()).0;
        for name in ["", &"x".repeat(31), "Bo\u{7}"] {
            assert_eq!(rename(Identity::Email(BO), name), 422, "{name:?}");
        }
        assert_eq!(rename(Identity::Email(BO), &"x".repeat(30)), 200);
        assert_eq!(send(&fake, "PUT", "/api/me", Identity::Email(BO), "{}").0, 400);
        for (who, status) in [(Identity::Anonymous, 401), (Identity::Email("stranger@example.com"), 403), (BOT, 403)] {
            assert_eq!(rename(who, "Zed"), status);
        }
        assert_eq!(fake.users.borrow().iter().map(|u| u.display_name.clone()).collect::<Vec<_>>(), ["Ann".to_string(), "x".repeat(30)]);
    }

    #[test]
    fn requests_are_for_known_players_only() {
        let fake = pool();
        let body = r#"{"body":"Dark mode"}"#;
        for (who, status) in [(Identity::Anonymous, 401), (Identity::Email("stranger@example.com"), 403), (BOT, 403)] {
            assert_eq!(send(&fake, "POST", "/api/requests", who, body).0, status);
            assert_eq!(get(&fake, "/api/requests", who).0, status);
        }
        assert!(fake.requests.borrow().is_empty());
    }

    #[test]
    fn a_request_is_trimmed_bounded_and_listed_newest_first() {
        let fake = pool();
        let post = |body: &str| send(&fake, "POST", "/api/requests", Some(BO), &serde_json::json!({ "body": body }).to_string());
        assert_eq!(post("  First idea \n").0, 201);
        assert_eq!(post("Second idea").0, 201);
        assert_eq!(post(" \n ").0, 422);
        assert_eq!(post(&"x".repeat(2001)).0, 422);
        assert_eq!(post(&"é".repeat(2000)).0, 201);
        assert_eq!(send(&fake, "POST", "/api/requests", Some(BO), "{}").0, 400);

        let (_, mine) = get(&fake, "/api/requests", Some(BO));
        let bodies: Vec<_> = mine["requests"].as_array().unwrap().iter().map(|r| r["body"].as_str().unwrap().chars().take(6).collect::<String>()).collect();
        assert_eq!(bodies, ["éééééé", "Second", "First "]);
        assert!(get(&fake, "/api/requests", Some(ANN)).1["requests"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_player_can_have_a_hundred_requests_in_all_and_ingested_ones_count() {
        let fake = pool();
        let post = |who| send(&fake, "POST", "/api/requests", Some(who), r#"{"body":"idea"}"#);
        for _ in 0..100 {
            assert_eq!(post(BO).0, 201);
        }
        let (status, body) = post(BO);
        assert_eq!(status, 429);
        assert!(!body["error"].as_str().unwrap().contains("100"));
        assert_eq!(send(&fake, "POST", "/api/admin/requests/1/ingest", BOT, "{}").0, 200);
        assert_eq!(post(BO).0, 429);
        assert_eq!(post(ANN).0, 201);
    }

    #[test]
    fn the_admin_and_the_automation_read_and_ingest_requests_and_others_cannot() {
        let fake = pool();
        send(&fake, "POST", "/api/requests", Some(BO), r#"{"body":"one"}"#);
        send(&fake, "POST", "/api/requests", Some(BO), r#"{"body":"two"}"#);
        for path in ["/api/admin/requests", "/api/admin/requests/new"] {
            assert_eq!(get(&fake, path, None).0, 401);
            assert_eq!(get(&fake, path, Some(BO)).0, 403);
        }
        assert_eq!(send(&fake, "POST", "/api/admin/requests/1/ingest", Some(BO), "{}").0, 403);
        assert_eq!(send(&fake, "POST", "/api/admin/requests/1/ingest", None, "{}").0, 401);
        assert_eq!(fake.requests.borrow()[0].1.ingested_at, None);

        let listed = |who: Identity, path| {
            let (status, body) = get(&fake, path, who);
            assert_eq!(status, 200);
            body["requests"].as_array().unwrap().iter().map(|r| (r["body"].as_str().unwrap().to_string(), r["display_name"].as_str().unwrap().to_string(), r["ingested_at"].is_null())).collect::<Vec<_>>()
        };
        let row = |body: &str, new| (body.to_string(), "Bo".to_string(), new);
        assert_eq!(listed(BOT, "/api/admin/requests"), [row("two", true), row("one", true)]);

        assert_eq!(send(&fake, "POST", "/api/admin/requests/1/ingest", BOT, "{}").0, 200);
        let first = fake.requests.borrow()[0].1.ingested_at.clone();
        assert!(first.is_some());
        assert_eq!(send(&fake, "POST", "/api/admin/requests/9/ingest", BOT, "{}").0, 404);

        assert_eq!(listed(Some(ANN).into(), "/api/admin/requests"), [row("two", true), row("one", false)]);
        assert_eq!(listed(BOT, "/api/admin/requests/new"), [row("two", true)]);
        let (_, mine) = get(&fake, "/api/requests", Some(BO));
        assert_eq!(mine["requests"][1]["ingested_at"], first.unwrap());
    }

    #[test]
    fn a_personal_deadline_reopens_picks_for_that_player_only() {
        let fake = pool();
        let entry = r#"{"picks":[{"game_id":1,"slot_id":11,"confidence":2},{"game_id":2,"slot_id":20,"confidence":1}]}"#;
        let (picks, deadlines) = ("/api/seasons/2023/picks", "/api/admin/seasons/2023/pick-deadlines");
        let bo = format!("{deadlines}/2");
        let until = |t: &str| serde_json::json!({ "deadline_at": t }).to_string();
        let put = |who: Identity, path: &str, t: &str| send(&fake, "PUT", path, who, &until(t)).0;

        assert_eq!(put(Some(BO).into(), &bo, "2024-01-03T00:00:00Z"), 403);
        assert_eq!(put(None.into(), &bo, "2024-01-03T00:00:00Z"), 401);
        assert_eq!(put(Some(ANN).into(), &bo, "2024-01-01T00:00:00Z"), 422);
        assert_eq!(put(Some(ANN).into(), &format!("{deadlines}/9"), "2024-01-03T00:00:00Z"), 404);
        assert_eq!(get(&fake, deadlines, Some(BO)).0, 403);
        assert!(fake.deadlines.borrow().is_empty());

        assert_eq!(put(Some(ANN).into(), &bo, "2024-01-03T00:00:00Z"), 200);
        assert_eq!(put(BOT, &bo, "2024-01-03T00:00:00Z"), 200);
        assert_eq!(get(&fake, deadlines, BOT).1["deadlines"][0]["deadline_at"], "2024-01-03T00:00:00Z");

        // Past the season lock, the late player sees and saves the season as if it were open.
        let at = |who: Option<&str>, path: &str| send_at(&fake, LOCKED, "GET", path, who, "").1;
        let names = |body: &serde_json::Value| body["players"].as_array().unwrap().iter().map(|p| p["display_name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(send_at(&fake, LOCKED, "PUT", picks, Some(BO), entry).0, 200);
        assert_eq!(send_at(&fake, LOCKED, "PUT", picks, Some(ANN), entry).0, 409);
        let late = at(Some(BO), picks);
        assert_eq!(late["locked"], false);
        assert_eq!(names(&late), ["Bo"]);
        assert_eq!(at(Some(BO), "/api/seasons/2023/standings")["standings"], serde_json::json!([]));
        assert_eq!(at(Some(BO), "/api/seasons")["seasons"][0]["locks_at"], "2024-01-03T00:00:00Z");
        assert_eq!(at(Some(BO), "/api/seasons")["seasons"][0]["locked"], false);
        let other = at(Some(ANN), picks);
        assert_eq!(other["locked"], true);
        assert_eq!(names(&other), ["Bo"]);
        assert_eq!(at(Some(ANN), "/api/seasons")["seasons"][0]["locked"], true);
        assert_ne!(at(Some(ANN), "/api/seasons/2023/standings")["standings"], serde_json::json!([]));
        assert_eq!(send_at(&fake, "2024-01-03T00:00:00Z", "PUT", picks, Some(BO), entry).0, 409);

        assert_eq!(send(&fake, "DELETE", &bo, Some(BO), "").0, 403);
        assert_eq!(send(&fake, "DELETE", &bo, BOT, "").0, 200);
        assert_eq!(send(&fake, "DELETE", &bo, BOT, "").0, 404);
        assert_eq!(send_at(&fake, LOCKED, "PUT", picks, Some(BO), entry).0, 409);
    }
}
