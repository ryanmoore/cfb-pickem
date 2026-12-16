//! Game results and final scores from an outside feed.
//!
//! One call returns a whole season's games, so a poll settles every game that
//! has ended by then. A game is polled from a fixed time after kickoff and
//! retried a few times; a schedule run reads storage only and calls out when
//! some game is due, while a request (a player's refresh) calls out whenever a
//! game that has kicked off has no result and polls left. Every call is counted
//! by month and refused past a limit, requests past a lower one, and a feed
//! result never replaces a manual one.

use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};

use crate::bracket::Bracket;
use crate::model::{FeedFlag, FeedState, FeedUpdate, Game, GameId, GameResult, GameSlot, ResultSource, SeasonId, SlotSource, TeamSeason};
use crate::storage::Storage;

/// Outbound calls allowed in a calendar month, shared by schedule and requests.
pub const CALLS_PER_MONTH: u32 = 800;
/// The share of those that requests may use, so presses can't starve the schedule.
const REQUEST_CALLS_PER_MONTH: u32 = 600;

/// Least time between two calls made on request.
const REQUEST_GAP_MINUTES: i64 = 12;

/// The first poll comes this long after kickoff; the retries follow the previous poll by these gaps.
const FIRST_POLL_MINUTES: i64 = 3 * 60 + 45;
const RETRY_GAPS_MINUTES: [i64; 3] = [30, 30, 60];
/// Polls a game gets before the feed gives up on it.
const MAX_POLLS: u32 = RETRY_GAPS_MINUTES.len() as u32 + 1;

/// How far a feed game's start may be from ours and still be the same game; some of our kickoffs are placeholders.
const KICKOFF_SLACK_HOURS: i64 = 36;

/// A game as the feed reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedGame {
    pub id: i64,
    pub completed: bool,
    pub home: String,
    pub away: String,
    pub home_points: Option<u32>,
    pub away_points: Option<u32>,
    /// Both teams are in the top division.
    pub top_division: bool,
    pub start: DateTime<Utc>,
}

impl FeedGame {
    /// The home and away points once the game is over with a winner; a tie or
    /// missing points is for a person to settle.
    fn final_points(&self) -> Option<(u32, u32)> {
        match (self.completed, self.home_points, self.away_points) {
            (true, Some(h), Some(a)) if h != a => Some((h, a)),
            _ => None,
        }
    }
}

#[allow(async_fn_in_trait)]
pub trait ResultsFeed {
    /// Every game of the season's postseason, finished or not.
    async fn games(&self, year: u16) -> Result<Vec<FeedGame>, String>;
}

/// Whether two names are the same school: equal ignoring case, with no looser match, since
/// a near match would put a score on the wrong team.
pub fn same_school(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// When a game is next polled: `None` once its polls are used up.
pub fn next_poll(kickoff: DateTime<Utc>, polls: u32, polled_at: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match polls {
        0 => Some(kickoff + Duration::minutes(FIRST_POLL_MINUTES)),
        n => Some(polled_at? + Duration::minutes(*RETRY_GAPS_MINUTES.get(n as usize - 1)?)),
    }
}

fn is_due(game: &Game, state: &FeedState, now: DateTime<Utc>) -> bool {
    next_poll(game.kickoff_at, state.polls, state.polled_at).is_some_and(|t| t <= now)
}

pub struct SeasonData {
    pub games: Vec<Game>,
    pub slots: Vec<GameSlot>,
    pub teams: Vec<TeamSeason>,
    pub states: Vec<FeedState>,
    pub results: Vec<GameResult>,
}

impl SeasonData {
    pub async fn load<S: Storage>(storage: &S, season: SeasonId) -> Result<Self, S::Error> {
        Ok(Self {
            games: storage.games_for_season(season).await?,
            slots: storage.slots_for_season(season).await?,
            teams: storage.team_seasons_for_season(season).await?,
            states: storage.feed_states(season).await?,
            results: storage.results_for_season(season).await?,
        })
    }

    fn bracket(&self) -> Bracket<'_> {
        let ids: Vec<_> = self.games.iter().map(|g| g.id).collect();
        Bracket::new(&ids, &self.slots, &self.results)
    }

    /// A game's two slots in order and the school in each, where known; later rounds of a bracket are known once their feeders are decided.
    fn sides<'a>(&'a self, bracket: &Bracket, game: GameId) -> Option<[(&'a GameSlot, Option<&'a str>); 2]> {
        let mut slots: Vec<&GameSlot> = self.slots.iter().filter(|s| s.game_id == game).collect();
        slots.sort_by_key(|s| s.slot_index);
        let [a, b] = slots[..] else { return None };
        let name = |slot: &'a GameSlot| {
            let team = match slot.source {
                SlotSource::Team { team_season_id } => Some(team_season_id),
                SlotSource::WinnerOf { game_id } => bracket.winner(game_id),
            }?;
            self.teams.iter().find(|t| t.id == team).map(|t| t.name.as_str())
        };
        Some([(a, name(a)), (b, name(b))])
    }

    /// Games that have kicked off with no result, have polls left, and that the feed can answer for: those
    /// with a feed id, and those whose teams are known, which it may be able to find one for.
    pub fn pending(&self, now: DateTime<Utc>) -> Vec<(&Game, &FeedState)> {
        let bracket = self.bracket();
        self.states
            .iter()
            .filter(|st| st.polls < MAX_POLLS)
            .filter_map(|st| {
                let game = self.games.iter().find(|g| g.id == st.game_id && g.kickoff_at <= now)?;
                let known = || self.sides(&bracket, game.id).is_some_and(|s| s.iter().all(|(_, n)| n.is_some()));
                (!self.results.iter().any(|r| r.game_id == game.id) && (st.external_id.is_some() || known())).then_some((game, st))
            })
            .collect()
    }
}

/// What to do about a game with no feed id: take the one feed game that is between its teams and starts
/// about when it does; or, when the teams fit but not that way, say so.
#[derive(Debug, PartialEq, Eq)]
enum Adoption {
    Id(i64),
    Ambiguous,
}

fn adoption(names: [&str; 2], kickoff: DateTime<Utc>, feed: &[FeedGame], used: &HashSet<i64>) -> Option<Adoption> {
    let mut fits = feed.iter().filter(|f| {
        f.top_division
            && !used.contains(&f.id)
            && ((same_school(names[0], &f.home) && same_school(names[1], &f.away)) || (same_school(names[0], &f.away) && same_school(names[1], &f.home)))
    });
    match (fits.next(), fits.next()) {
        (None, _) => None,
        (Some(f), None) if (f.start - kickoff).abs() <= Duration::hours(KICKOFF_SLACK_HOURS) => Some(Adoption::Id(f.id)),
        _ => Some(Adoption::Ambiguous),
    }
}

/// Points per side (indexed by slot) when the feed game is between these two teams in either order.
fn scores_by_slot(names: [Option<&str>; 2], feed: &FeedGame, (home, away): (u32, u32)) -> Option<[u32; 2]> {
    let [Some(a), Some(b)] = names else { return None };
    if same_school(a, &feed.home) && same_school(b, &feed.away) {
        Some([home, away])
    } else if same_school(a, &feed.away) && same_school(b, &feed.home) {
        Some([away, home])
    } else {
        None
    }
}

/// What a feed response changes: a game with no feed id may get one; a finished game gets its result (or,
/// beside a manual result that agrees, its scores; beside one that disagrees, a flag); and a game that was
/// due but is not finished uses up a poll.
fn settle(data: &SeasonData, feed: &[FeedGame], now: DateTime<Utc>) -> Vec<FeedUpdate> {
    let bracket = data.bracket();
    let mut used: HashSet<i64> = data.states.iter().filter_map(|s| s.external_id).collect();
    data.states
        .iter()
        .filter_map(|state| {
            let game = data.games.iter().find(|g| g.id == state.game_id)?;
            let [(a, name_a), (b, name_b)] = data.sides(&bracket, game.id)?;
            let names = [name_a, name_b];
            let result = data.results.iter().find(|r| r.game_id == game.id);
            let mut new = *state;
            if let (None, [Some(x), Some(y)]) = (new.external_id, names) {
                match adoption([x, y], game.kickoff_at, feed, &used) {
                    Some(Adoption::Id(id)) => {
                        used.insert(id);
                        new.external_id = Some(id);
                        new.flag = None;
                    }
                    Some(Adoption::Ambiguous) => new.flag = Some(FeedFlag::Ambiguous),
                    None => {}
                }
            }
            if game.kickoff_at > now {
                return (new != *state).then_some(FeedUpdate { state: new, result: None });
            }

            let mut new_result = None;
            let eligible = !result.is_some_and(|r| r.source != ResultSource::Manual || r.scores.is_some());
            let finished = new.external_id.and_then(|id| feed.iter().find(|f| f.id == id)).and_then(|f| Some((f, f.final_points()?)));
            if let (true, Some((feed_game, points))) = (eligible, finished) {
                match scores_by_slot(names, feed_game, points) {
                    None => new.flag = Some(FeedFlag::Unmapped),
                    Some(scores) => {
                        let winner = if scores[0] > scores[1] { a.id } else { b.id };
                        match result {
                            None => {
                                new.flag = None;
                                new_result = Some(GameResult { game_id: game.id, winner_slot_id: winner, source: ResultSource::Feed, scores: Some(scores) });
                            }
                            Some(r) if r.winner_slot_id == winner => {
                                new.flag = None;
                                new_result = Some(GameResult { scores: Some(scores), ..*r });
                            }
                            Some(_) => new.flag = Some(FeedFlag::Disagrees),
                        }
                    }
                }
            }
            let answerable = state.external_id.is_some() || names.iter().all(Option::is_some);
            if result.is_none() && new_result.is_none() && answerable && is_due(game, state, now) {
                new.polls += 1;
                new.polled_at = Some(now);
            }
            (new_result.is_some() || new != *state).then_some(FeedUpdate { state: new, result: new_result })
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// The timer: calls out only for a game that is due.
    Schedule,
    /// A player's refresh: calls out for any game awaiting a result, but not twice in a short while.
    Request,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub called: bool,
    /// Why the call failed, when it did; the call still counts, and due games still use up a poll.
    pub failure: Option<String>,
}

/// Call the feed if `trigger` and the games call for it, and store what it says.
pub async fn refresh<S: Storage, F: ResultsFeed>(storage: &S, feed: &F, trigger: Trigger, now: DateTime<Utc>) -> Result<Outcome, S::Error> {
    let month = now.format("%Y-%m").to_string();
    let (not_after, limit) = match trigger {
        Trigger::Schedule => (now, CALLS_PER_MONTH),
        Trigger::Request => (now - Duration::minutes(REQUEST_GAP_MINUTES), REQUEST_CALLS_PER_MONTH),
    };
    let mut outcome = Outcome::default();
    for season in storage.feed_seasons(now, MAX_POLLS).await? {
        let data = SeasonData::load(storage, season.id).await?;
        let wanted = match trigger {
            Trigger::Schedule => data.pending(now).iter().any(|(g, st)| is_due(g, st, now)),
            Trigger::Request => !data.pending(now).is_empty(),
        };
        if !wanted {
            continue;
        }
        if !storage.reserve_feed_call(&month, now, limit, not_after).await? {
            break;
        }
        outcome.called = true;
        let games = match feed.games(season.year).await {
            Ok(games) => games,
            Err(e) => {
                outcome.failure = Some(e);
                Vec::new()
            }
        };
        storage.apply_feed(season.id, &settle(&data, &games, now)).await?;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polls_start_after_kickoff_then_retry_at_fixed_gaps_and_stop() {
        let kickoff: DateTime<Utc> = "2030-12-20T20:00:00Z".parse().unwrap();
        let at = |s: &str| Some(s.parse::<DateTime<Utc>>().unwrap());
        for (polls, polled_at, expected) in [
            (0, None, at("2030-12-20T23:45:00Z")),
            (1, at("2030-12-20T23:50:00Z"), at("2030-12-21T00:20:00Z")),
            (2, at("2030-12-21T00:25:00Z"), at("2030-12-21T00:55:00Z")),
            (3, at("2030-12-21T01:00:00Z"), at("2030-12-21T02:00:00Z")),
            (4, at("2030-12-21T02:00:00Z"), None),
            (9, at("2030-12-21T02:00:00Z"), None),
        ] {
            assert_eq!(next_poll(kickoff, polls, polled_at), expected, "{polls} polls");
        }
    }
}
