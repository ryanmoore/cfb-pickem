//! The CollegeFootballData adapter's pure half: the request and the shape of its answer.
//!
//! `GET {base}/games?year=Y&seasonType=postseason`, with the key as a bearer token, returns
//! every postseason game of the year as a JSON array. The base URL is deployment config
//! (`docs/deploy.md`). Only the fields used are read, so the rest of each game costs nothing
//! to skip.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::results_feed::FeedGame;

pub fn games_url(base: &str, year: u16) -> String {
    format!("{}/games?year={year}&seasonType=postseason", base.trim_end_matches('/'))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Game {
    id: i64,
    start_date: DateTime<Utc>,
    completed: bool,
    home_team: String,
    away_team: String,
    home_points: Option<u32>,
    away_points: Option<u32>,
    home_classification: Option<String>,
    away_classification: Option<String>,
}

pub fn parse_games(body: &str) -> Result<Vec<FeedGame>, serde_json::Error> {
    let games: Vec<Game> = serde_json::from_str(body)?;
    Ok(games
        .into_iter()
        .map(|g| FeedGame {
            id: g.id,
            completed: g.completed,
            top_division: [&g.home_classification, &g.away_classification].iter().all(|c| c.as_deref() == Some("fbs")),
            home: g.home_team,
            away: g.away_team,
            home_points: g.home_points,
            away_points: g.away_points,
            start: g.start_date,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_fields_used_from_finished_and_unplayed_games() {
        let body = r#"[
          {"id": 11, "season": 2030, "startDate": "2030-12-20T20:00:00.000Z", "completed": true, "homeTeam": "North", "homeClassification": "fbs", "homePoints": 31,
           "awayTeam": "South", "awayClassification": "fbs", "awayPoints": 28, "homeLineScores": [7, 7, 7, 10], "notes": "Alpha Bowl"},
          {"id": 12, "season": 2030, "startDate": "2030-12-21T01:00:00.000Z", "completed": false, "homeTeam": "East", "homeClassification": "fbs", "homePoints": null,
           "awayTeam": "West", "awayClassification": "fcs", "awayPoints": null, "notes": null}
        ]"#;
        let games = parse_games(body).unwrap();
        let start = "2030-12-20T20:00:00Z".parse().unwrap();
        assert_eq!(
            games[0],
            FeedGame { id: 11, completed: true, home: "North".into(), away: "South".into(), home_points: Some(31), away_points: Some(28), top_division: true, start }
        );
        assert_eq!((games[1].completed, games[1].home_points, games[1].top_division), (false, None, false));
    }
}
