// SPDX-License-Identifier: GPL-3.0-or-later
//! Upcoming and live games for the teams in `walldeck.toml`.
//!
//! Providers (ESPN's public site API, PandaScore for esports) sit behind small parse
//! functions, so swapping one only touches its own file.
pub mod espn;
pub mod logos;
pub mod pandascore;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GameState {
    Scheduled,
    Live,
    Final,
    /// Postponed, cancelled, delayed: shown with its detail text.
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Side {
    pub name: String,
    pub short: String,
    /// Remote logo; the page never loads it directly.
    #[serde(skip)]
    pub logo_url: Option<String>,
    /// Local copy, e.g. "/logos/1a2b3c.png", once cached.
    pub logo: Option<String>,
    pub score: Option<String>,
    pub winner: Option<bool>,
    /// This is the team from the config.
    pub ours: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Game {
    pub id: String,
    /// "Premier League", "NFL", "BLAST Rivals Fall 2026".
    pub competition: String,
    /// Unix seconds.
    pub start: u64,
    /// False when only the date is known (MLB schedules months out say "TBD").
    pub time_known: bool,
    pub home: Side,
    pub away: Side,
    pub state: GameState,
    /// "Q3 - 4:12", "Top 7th", "65'", "Postponed", "Bo3".
    pub detail: Option<String>,
}

impl Game {
    pub fn ours(&self) -> &Side {
        if self.away.ours {
            &self.away
        } else {
            &self.home
        }
    }
}

/// What the wall shows for one team.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct TeamView {
    /// The config's name: the key that ties this view to its `[[sports.team]]`.
    pub name: String,
    /// What the wall shows: the team's `label`, else its name.
    pub label: String,
    pub short: String,
    pub logo: Option<String>,
    /// A live game, or one that finished within `final_hours`.
    pub current: Option<Game>,
    /// The next scheduled game.
    pub next: Option<Game>,
    /// Why there's nothing to show, e.g. "Add a PandaScore token".
    pub note: Option<String>,
}

/// Pick the live/just-finished game and the next one. Pure, so the rules are tested.
pub fn pick(games: &[Game], now: u64, final_hours: u64) -> (Option<Game>, Option<Game>) {
    let live = games.iter().find(|g| g.state == GameState::Live);
    let recent_final = games
        .iter()
        .filter(|g| g.state == GameState::Final)
        // a game ends a few hours after it starts; measure from the start to be safe
        .filter(|g| g.start + 4 * 3600 + final_hours * 3600 >= now)
        .max_by_key(|g| g.start);
    let current = live.or(recent_final).cloned();
    let next = games
        .iter()
        .filter(|g| matches!(g.state, GameState::Scheduled | GameState::Off))
        .filter(|g| g.start + 3 * 3600 >= now)
        .filter(|g| current.as_ref().is_none_or(|c| c.id != g.id))
        .min_by_key(|g| g.start)
        .cloned();
    (current, next)
}

/// How long to wait before polling again: often around game time, rarely otherwise.
pub fn next_poll(view: &TeamView, now: u64, normal: u64, live: u64) -> u64 {
    if view
        .current
        .as_ref()
        .is_some_and(|g| g.state == GameState::Live)
    {
        return live;
    }
    match &view.next {
        // wake up shortly before kick-off
        Some(g) if g.start > now => (g.start - now).saturating_sub(600).clamp(live, normal),
        Some(_) => live, // should have started: watch for it going live
        None => normal,
    }
}

/// "2026-12-06T18:00Z", "2026-12-06T18:00:00Z" or with "+00:00" → unix seconds.
pub fn parse_utc(s: &str) -> Option<u64> {
    let s = s.trim();
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let time = time
        .trim_end_matches('Z')
        .trim_end_matches("+00:00")
        .split('.')
        .next()?;
    let mut t = time.split(':').map(|x| x.parse::<i64>());
    let (hh, mm) = (t.next()?.ok()?, t.next()?.ok()?);
    let ss = t.next().and_then(|x| x.ok()).unwrap_or(0);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // days from civil (Howard Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86400 + hh * 3600 + mm * 60 + ss;
    u64::try_from(secs).ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn side(short: &str, ours: bool) -> Side {
        Side {
            name: short.into(),
            short: short.into(),
            logo_url: None,
            logo: None,
            score: None,
            winner: None,
            ours,
        }
    }

    pub fn game(id: &str, start: u64, state: GameState) -> Game {
        Game {
            id: id.into(),
            competition: "NFL".into(),
            start,
            time_known: true,
            home: side("CLE", true),
            away: side("CIN", false),
            state,
            detail: None,
        }
    }

    #[test]
    fn utc_parsing() {
        assert_eq!(parse_utc("1970-01-01T00:00Z"), Some(0));
        assert_eq!(parse_utc("2026-12-06T18:00Z"), Some(1_796_580_000));
        assert_eq!(parse_utc("2026-12-06T18:00:30Z"), Some(1_796_580_030));
        assert_eq!(parse_utc("2026-12-06T18:00:30.000Z"), Some(1_796_580_030));
        assert_eq!(parse_utc("2024-02-29T12:00:00+00:00"), Some(1_709_208_000));
        assert_eq!(parse_utc("2026-13-01T00:00Z"), None);
        assert_eq!(parse_utc("soon"), None);
    }

    #[test]
    fn pick_live_beats_everything() {
        let now = 1_000_000;
        let g = [
            game("a", now - 3600, GameState::Live),
            game("b", now + 3600, GameState::Scheduled),
            game("c", now - 86400, GameState::Final),
        ];
        let (cur, next) = pick(&g, now, 12);
        assert_eq!(cur.unwrap().id, "a");
        assert_eq!(next.unwrap().id, "b");
    }

    #[test]
    fn pick_recent_final_then_ages_out() {
        let start = 1_000_000;
        let g = [
            game("old", start - 7 * 86400, GameState::Final),
            game("last", start, GameState::Final),
            game("next", start + 7 * 86400, GameState::Scheduled),
            game("later", start + 14 * 86400, GameState::Scheduled),
        ];
        let (cur, next) = pick(&g, start + 5 * 3600, 12);
        assert_eq!(cur.unwrap().id, "last");
        assert_eq!(next.unwrap().id, "next");
        let (cur, _) = pick(&g, start + 17 * 3600, 12);
        assert_eq!(cur, None, "a final leaves after 4 h + final_hours");
    }

    #[test]
    fn pick_keeps_a_late_starting_game_as_next() {
        let now = 1_000_000;
        let g = [game("late", now - 600, GameState::Scheduled)];
        assert_eq!(pick(&g, now, 12).1.unwrap().id, "late");
        assert_eq!(pick(&g, now + 4 * 3600, 12).1, None);
    }

    #[test]
    fn polling_speeds_up_near_games() {
        let now = 1_000_000;
        let mut v = TeamView::default();
        assert_eq!(next_poll(&v, now, 3600, 60), 3600);
        v.next = Some(game("n", now + 86400, GameState::Scheduled));
        assert_eq!(next_poll(&v, now, 3600, 60), 3600);
        v.next = Some(game("n", now + 1200, GameState::Scheduled));
        assert_eq!(next_poll(&v, now, 3600, 60), 600, "wake 10 min before");
        v.next = Some(game("n", now + 300, GameState::Scheduled));
        assert_eq!(next_poll(&v, now, 3600, 60), 60);
        v.current = Some(game("l", now - 100, GameState::Live));
        assert_eq!(next_poll(&v, now, 3600, 60), 60);
    }
}
