// SPDX-License-Identifier: GPL-3.0-or-later
//! PandaScore (esports), free tier with a token in `PANDASCORE_TOKEN`:
//! `https://api.pandascore.co/<game>/matches/{upcoming,running,past}?filter[opponent_id]=<team>`.
//!
//! UNVERIFIED against a live response: without a token the API answers 403, so this
//! follows PandaScore's documented match object and tolerates missing fields. Check it
//! with a real token (README, "Sports") before trusting it.
use super::{Game, GameState, Side, parse_utc};
use serde_json::Value;

pub const BASE: &str = "https://api.pandascore.co";
pub const TOKEN_ENV: &str = "PANDASCORE_TOKEN";

/// (kind, url): running first, then upcoming, then the latest result.
pub fn urls(game: &str, team: &str) -> Vec<String> {
    let t = urlencode(team);
    vec![
        format!("{BASE}/{game}/matches/running?filter[opponent_id]={t}&per_page=5"),
        format!("{BASE}/{game}/matches/upcoming?filter[opponent_id]={t}&sort=begin_at&per_page=5"),
        format!("{BASE}/{game}/matches/past?filter[opponent_id]={t}&sort=-begin_at&per_page=1"),
    ]
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn is_ours(team: &Value, ours: &str) -> bool {
    let ours = ours.to_lowercase();
    team.get("slug")
        .and_then(Value::as_str)
        .is_some_and(|s| s == ours)
        || team
            .get("id")
            .and_then(Value::as_u64)
            .is_some_and(|id| id.to_string() == ours)
        || team
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.to_lowercase() == ours)
}

pub fn parse(v: &Value, ours: &str) -> Vec<Game> {
    let Some(arr) = v.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|m| {
            let opps = m.get("opponents")?.as_array()?;
            let team = |i: usize| opps.get(i).and_then(|o| o.get("opponent"));
            let (a, b) = (team(0)?, team(1)?);
            let score_of = |t: &Value| {
                let id = t.get("id")?.as_u64()?;
                m.get("results")?
                    .as_array()?
                    .iter()
                    .find(|r| r.get("team_id").and_then(Value::as_u64) == Some(id))
                    .and_then(|r| r.get("score"))
                    .and_then(Value::as_u64)
                    .map(|s| s.to_string())
            };
            let winner_id = m.get("winner_id").and_then(Value::as_u64);
            let status = m
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("not_started");
            let state = match status {
                "running" => GameState::Live,
                "finished" => GameState::Final,
                "canceled" | "postponed" => GameState::Off,
                _ => GameState::Scheduled,
            };
            let mk = |t: &Value| -> Option<Side> {
                Some(Side {
                    name: t.get("name")?.as_str()?.to_string(),
                    short: t
                        .get("acronym")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .or_else(|| t.get("name").and_then(Value::as_str))?
                        .to_string(),
                    logo_url: t
                        .get("image_url")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    logo: None,
                    score: if state == GameState::Scheduled {
                        None
                    } else {
                        score_of(t)
                    },
                    winner: winner_id.map(|w| Some(w) == t.get("id").and_then(Value::as_u64)),
                    ours: is_ours(t, ours),
                })
            };
            let bo = m.get("number_of_games").and_then(Value::as_u64);
            let detail = match state {
                GameState::Off => Some(
                    if status == "canceled" {
                        "Cancelled"
                    } else {
                        "Postponed"
                    }
                    .into(),
                ),
                _ => bo.map(|n| format!("Bo{n}")),
            };
            let when = m
                .get("begin_at")
                .and_then(Value::as_str)
                .or_else(|| m.get("scheduled_at").and_then(Value::as_str))?;
            let competition = m
                .get("league")
                .and_then(|l| l.get("name"))
                .and_then(Value::as_str)
                .map(|l| {
                    match m
                        .get("serie")
                        .and_then(|s| s.get("full_name"))
                        .and_then(Value::as_str)
                    {
                        Some(s) if !s.is_empty() => format!("{l} {s}"),
                        _ => l.to_string(),
                    }
                })
                .unwrap_or_else(|| "CS2".into());
            Some(Game {
                id: format!("ps-{}", m.get("id")?),
                competition,
                start: parse_utc(when)?,
                time_known: true,
                // esports has no home side; keep the configured team on the left
                home: mk(a)?,
                away: mk(b)?,
                state,
                detail,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        serde_json::json!([{
            "id": 1234567,
            "begin_at": "2026-12-02T15:00:00Z",
            "scheduled_at": "2026-12-02T15:00:00Z",
            "status": "running",
            "number_of_games": 3,
            "winner_id": null,
            "league": {"name": "PGL"},
            "serie": {"full_name": "Major Singapore 2026"},
            "opponents": [
                {"type": "Team", "opponent": {"id": 3216, "name": "Team Spirit", "acronym": "Spirit", "slug": "team-spirit", "image_url": "https://cdn.pandascore.co/images/team/image/3216/spirit.png"}},
                {"type": "Team", "opponent": {"id": 3212, "name": "Natus Vincere", "acronym": "NAVI", "slug": "natus-vincere", "image_url": null}}
            ],
            "results": [{"team_id": 3216, "score": 1}, {"team_id": 3212, "score": 0}]
        }])
    }

    #[test]
    fn running_match() {
        let g = &parse(&sample(), "team-spirit")[0];
        assert_eq!(g.state, GameState::Live);
        assert_eq!(g.id, "ps-1234567");
        assert_eq!(g.competition, "PGL Major Singapore 2026");
        assert_eq!(g.detail.as_deref(), Some("Bo3"));
        assert_eq!(g.home.short, "Spirit");
        assert!(g.home.ours && !g.away.ours);
        assert_eq!(g.home.score.as_deref(), Some("1"));
        assert_eq!(g.away.logo_url, None);
        assert_eq!(g.start, parse_utc("2026-12-02T15:00:00Z").unwrap());
    }

    #[test]
    fn ours_by_id_or_name_and_finished_winner() {
        let mut v = sample();
        v[0]["status"] = "finished".into();
        v[0]["winner_id"] = 3212.into();
        let g = &parse(&v, "3216")[0];
        assert!(g.home.ours);
        assert_eq!(g.state, GameState::Final);
        assert_eq!((g.home.winner, g.away.winner), (Some(false), Some(true)));
        assert!(parse(&v, "Team Spirit")[0].home.ours);
    }

    #[test]
    fn upcoming_has_no_score_and_tbd_teams_are_skipped() {
        let mut v = sample();
        v[0]["status"] = "not_started".into();
        assert_eq!(parse(&v, "team-spirit")[0].home.score, None);
        v[0]["opponents"] = serde_json::json!([]);
        assert!(parse(&v, "team-spirit").is_empty());
        assert!(parse(&serde_json::json!({"error": "forbidden"}), "x").is_empty());
    }

    #[test]
    fn url_shape() {
        let u = urls("csgo", "team spirit");
        assert!(u[1].contains("/csgo/matches/upcoming?filter[opponent_id]=team%20spirit"));
        assert_eq!(u.len(), 3);
    }
}
