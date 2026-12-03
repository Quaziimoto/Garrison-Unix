// SPDX-License-Identifier: GPL-3.0-or-later
//! ESPN's public site API (undocumented, no key):
//! `https://site.api.espn.com/apis/site/v2/sports/<sport>/<league>/teams/<id>/schedule`.
//! Verified against live responses on 1 Dec 2026; fixtures in tests/fixtures/espn_*.json.
//! Soccer schedules list only results unless `?fixture=true`, so both are fetched.
use super::{Game, GameState, Side, parse_utc};
use serde_json::Value;

pub const BASE: &str = "https://site.api.espn.com/apis/site/v2/sports";

/// URLs to fetch for one league path such as "football/nfl" or "soccer/eng.1".
pub fn urls(league: &str, team_id: &str) -> Vec<String> {
    let base = format!("{BASE}/{league}/teams/{team_id}/schedule");
    if league.starts_with("soccer/") {
        vec![format!("{base}?fixture=true"), base]
    } else {
        vec![base]
    }
}

/// League path → short competition name when the event doesn't carry one.
fn league_name(league: &str) -> String {
    match league {
        "football/nfl" => "NFL".into(),
        "basketball/nba" => "NBA".into(),
        "baseball/mlb" => "MLB".into(),
        "hockey/nhl" => "NHL".into(),
        "soccer/eng.1" => "Premier League".into(),
        "soccer/uefa.champions" => "Champions League".into(),
        "soccer/uefa.europa" => "Europa League".into(),
        "soccer/eng.fa" => "FA Cup".into(),
        "soccer/eng.league_cup" => "League Cup".into(),
        other => other.rsplit('/').next().unwrap_or(other).to_uppercase(),
    }
}

/// Our team as the schedule describes it: (name, short name, logo URL, ESPN id).
pub fn team_info(v: &Value) -> Option<(String, String, Option<String>, String)> {
    let t = v.get("team")?;
    Some((
        t.get("displayName")?.as_str()?.to_string(),
        t.get("abbreviation")?.as_str()?.to_string(),
        // the wall is dark: ESPN's dark-background variant keeps navy crests visible
        t.get("logoDark")
            .or_else(|| t.get("logo"))
            .and_then(Value::as_str)
            .map(str::to_string),
        t.get("id")?.as_str()?.to_string(),
    ))
}

/// The logo meant for dark backgrounds, else the default one.
fn dark_logo(team: &Value) -> Option<String> {
    let logos = team.get("logos")?.as_array()?;
    let has = |l: &Value, want: &[&str]| {
        l.get("rel").and_then(Value::as_array).is_some_and(|r| {
            r.len() == want.len()
                && want
                    .iter()
                    .all(|w| r.iter().any(|x| x.as_str() == Some(*w)))
        })
    };
    logos
        .iter()
        .find(|l| has(l, &["full", "dark"]))
        .or_else(|| logos.iter().find(|l| has(l, &["full", "default"])))
        .or_else(|| logos.first())
        .and_then(|l| l.get("href"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn side(c: &Value, our_id: &str) -> Option<Side> {
    let t = c.get("team")?;
    let score = c.get("score").and_then(|s| match s {
        Value::Object(o) => o
            .get("displayValue")
            .and_then(Value::as_str)
            .map(str::to_string),
        Value::String(x) => Some(x.clone()),
        _ => None,
    });
    Some(Side {
        name: t
            .get("shortDisplayName")
            .or_else(|| t.get("displayName"))?
            .as_str()?
            .to_string(),
        short: t.get("abbreviation")?.as_str()?.to_string(),
        logo_url: dark_logo(t),
        logo: None,
        score,
        winner: c.get("winner").and_then(Value::as_bool).or_else(|| {
            c.get("score")
                .and_then(|s| s.get("winner"))
                .and_then(Value::as_bool)
        }),
        ours: t.get("id").and_then(Value::as_str) == Some(our_id),
    })
}

/// All games in one schedule response.
pub fn parse(v: &Value, league: &str) -> Vec<Game> {
    let Some((_, _, _, our_id)) = team_info(v) else {
        return Vec::new();
    };
    let events = v
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    events
        .iter()
        .filter_map(|e| {
            let comp = e.get("competitions")?.get(0)?;
            let competitors = comp.get("competitors")?.as_array()?;
            let mut home = None;
            let mut away = None;
            for c in competitors {
                let s = side(c, &our_id)?;
                match c.get("homeAway").and_then(Value::as_str) {
                    Some("away") => away = Some(s),
                    _ => home = Some(s),
                }
            }
            let st = comp.get("status")?.get("type")?;
            let name = st.get("name").and_then(Value::as_str).unwrap_or("");
            let state = match st.get("state").and_then(Value::as_str) {
                Some("in") => GameState::Live,
                Some("post") if st.get("completed").and_then(Value::as_bool) == Some(true) => {
                    GameState::Final
                }
                _ if name.contains("POSTPONED")
                    || name.contains("CANCELED")
                    || name.contains("CANCELLED")
                    || name.contains("SUSPENDED") =>
                {
                    GameState::Off
                }
                Some("post") => GameState::Off,
                _ => GameState::Scheduled,
            };
            let detail = match state {
                GameState::Scheduled => None,
                _ => st
                    .get("shortDetail")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            };
            Some(Game {
                id: e.get("id")?.as_str()?.to_string(),
                competition: e
                    .get("league")
                    .and_then(|l| l.get("abbreviation").or_else(|| l.get("name")))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| league_name(league)),
                start: parse_utc(e.get("date")?.as_str()?)?,
                time_known: e.get("timeValid").and_then(Value::as_bool).unwrap_or(true),
                home: home?,
                away: away?,
                state,
                detail,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn soccer_gets_fixtures_and_results() {
        assert_eq!(
            urls("soccer/eng.1", "367"),
            vec![
                "https://site.api.espn.com/apis/site/v2/sports/soccer/eng.1/teams/367/schedule?fixture=true",
                "https://site.api.espn.com/apis/site/v2/sports/soccer/eng.1/teams/367/schedule"
            ]
        );
        assert_eq!(urls("football/nfl", "cle").len(), 1);
    }

    #[test]
    fn nfl_final_and_upcoming() {
        let v = fixture("espn_nfl.json");
        let (name, short, logo, id) = team_info(&v).unwrap();
        assert_eq!(
            (name.as_str(), short.as_str(), id.as_str()),
            ("Cleveland Browns", "CLE", "5")
        );
        assert!(
            logo.unwrap().ends_with("/nfl/500-dark/cle.png"),
            "dark variant for a dark wall"
        );
        let g = parse(&v, "football/nfl");
        assert_eq!(g.len(), 3);
        assert_eq!(g[0].state, GameState::Final);
        assert!(g[0].home.score.is_some() && g[0].away.score.is_some());
        assert_eq!(g[0].competition, "NFL");
        let next = &g[1];
        assert_eq!(next.state, GameState::Scheduled);
        assert_eq!(next.start, parse_utc("2026-12-06T18:00Z").unwrap());
        assert_eq!(
            (next.away.short.as_str(), next.home.short.as_str()),
            ("CIN", "CLE")
        );
        assert!(next.home.ours && !next.away.ours);
        assert_eq!(next.ours().short, "CLE");
        assert!(
            next.away
                .logo_url
                .as_deref()
                .unwrap()
                .ends_with("/500-dark/cin.png")
        );
    }

    #[test]
    fn nba_scores_and_winner() {
        let g = parse(&fixture("espn_nba.json"), "basketball/nba");
        let f = &g[0];
        assert_eq!(f.state, GameState::Final);
        let scores: Vec<_> = [&f.home, &f.away]
            .iter()
            .map(|s| (s.short.clone(), s.score.clone(), s.winner))
            .collect();
        assert!(
            scores.contains(&("CLE".into(), Some("119".into()), Some(false))),
            "{scores:?}"
        );
        assert!(
            scores.contains(&("MIA".into(), Some("124".into()), Some(true))),
            "{scores:?}"
        );
        assert_eq!(f.detail.as_deref(), Some("Final"));
    }

    #[test]
    fn mlb_offseason_time_unknown() {
        let g = parse(&fixture("espn_mlb_offseason.json"), "baseball/mlb");
        assert_eq!(g.len(), 1);
        assert!(!g[0].time_known);
        assert_eq!(g[0].state, GameState::Scheduled);
        assert!(g[0].away.ours, "Guardians at Cubs");
    }

    #[test]
    fn soccer_results_and_fixtures_with_league_name() {
        let r = parse(&fixture("espn_soccer_results.json"), "soccer/eng.1");
        assert_eq!(r[0].state, GameState::Final);
        assert_eq!(r[0].competition, "Premier League");
        let tot = r[0].ours();
        assert_eq!(tot.short, "TOT");
        assert_eq!(tot.score.as_deref(), Some("0"));
        assert_eq!(tot.winner, Some(false));
        let f = parse(&fixture("espn_soccer_fixtures.json"), "soccer/eng.1");
        assert_eq!(f.len(), 2);
        assert!(
            f.iter()
                .all(|g| g.state == GameState::Scheduled && g.home.score.is_none())
        );
    }

    #[test]
    fn live_game_detail() {
        // a scheduled fixture turned live by hand: ESPN marks live games state "in"
        let mut v = fixture("espn_nfl.json");
        let st = &mut v["events"][1]["competitions"][0]["status"]["type"];
        st["state"] = "in".into();
        st["name"] = "STATUS_IN_PROGRESS".into();
        st["shortDetail"] = "Q3 - 4:12".into();
        for c in v["events"][1]["competitions"][0]["competitors"]
            .as_array_mut()
            .unwrap()
        {
            c["score"] = serde_json::json!({"value": 17.0, "displayValue": "17"});
        }
        let g = &parse(&v, "football/nfl")[1];
        assert_eq!(g.state, GameState::Live);
        assert_eq!(g.detail.as_deref(), Some("Q3 - 4:12"));
        assert_eq!(g.home.score.as_deref(), Some("17"));
    }

    #[test]
    fn postponed_is_off() {
        let mut v = fixture("espn_nfl.json");
        let st = &mut v["events"][1]["competitions"][0]["status"]["type"];
        st["name"] = "STATUS_POSTPONED".into();
        st["state"] = "post".into();
        st["completed"] = false.into();
        st["shortDetail"] = "Postponed".into();
        let g = &parse(&v, "football/nfl")[1];
        assert_eq!(g.state, GameState::Off);
        assert_eq!(g.detail.as_deref(), Some("Postponed"));
    }

    #[test]
    fn junk_is_empty() {
        assert!(parse(&serde_json::json!({"oops": 1}), "football/nfl").is_empty());
    }
}
