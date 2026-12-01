// SPDX-License-Identifier: GPL-3.0-or-later
//! Polling each `[[sports.team]]` and caching its logos.
use crate::hub::Hub;
use crate::state::now_unix;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn sports_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!(
            "walldeck/",
            env!("CARGO_PKG_VERSION"),
            " (self-hosted wall dashboard)"
        ))
        .timeout(Duration::from_secs(20))
        .build()
        .expect("http client")
}

async fn get_json(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
) -> Result<serde_json::Value, String> {
    let mut req = client.get(url);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let r = req
        .send()
        .await
        .map_err(|e| format!("can't reach {}: {e}", host_of(url)))?;
    match r.status().as_u16() {
        200..=299 => r
            .json()
            .await
            .map_err(|e| format!("bad JSON from {}: {e}", host_of(url))),
        401 | 403 if token.is_some() => Err("the token was refused".into()),
        code => Err(format!("{} answered HTTP {code}", host_of(url))),
    }
}

fn host_of(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or(url)
}

/// Fetch one team's games and decide what to show. Err only when nothing could be read.
pub async fn fetch_team(
    client: &reqwest::Client,
    team: &crate::config::SportsTeam,
    sports: &crate::config::Sports,
    now: u64,
) -> Result<crate::sports::TeamView, String> {
    use crate::config::SportsProvider;
    use crate::sports::{TeamView, espn, pandascore, pick};
    let mut view = TeamView {
        name: team.name.clone(),
        short: team.name.clone(),
        ..Default::default()
    };
    let mut games = Vec::new();
    let mut team_logo = None;
    match team.provider {
        SportsProvider::Espn => {
            let mut last_err = None;
            let mut any_ok = false;
            for league in &team.leagues {
                for url in espn::urls(league, &team.id) {
                    match get_json(client, &url, None).await {
                        Ok(v) => {
                            any_ok = true;
                            if let Some((_, short, logo, _)) = espn::team_info(&v) {
                                view.short = short;
                                team_logo = team_logo.or(logo);
                            }
                            games.extend(espn::parse(&v, league));
                        }
                        Err(e) => last_err = Some(e),
                    }
                }
            }
            if !any_ok {
                return Err(last_err.unwrap_or_else(|| "no leagues configured".into()));
            }
        }
        SportsProvider::Pandascore => {
            let Some(token) = std::env::var(pandascore::TOKEN_ENV)
                .ok()
                .filter(|t| !t.is_empty())
            else {
                view.note = Some(format!(
                    "Needs a free PandaScore token ({})",
                    pandascore::TOKEN_ENV
                ));
                return Ok(view);
            };
            for url in pandascore::urls(&sports.pandascore_game, &team.id) {
                let v = get_json(client, &url, Some(&token)).await?;
                games.extend(pandascore::parse(&v, &team.id));
            }
            if let Some(ours) = games.iter().map(|g| g.ours()).find(|s| s.ours) {
                view.short = ours.short.clone();
                team_logo = ours.logo_url.clone();
            }
        }
    }
    // the same game can come from two leagues or endpoints
    games.sort_by(|a, b| a.id.cmp(&b.id));
    games.dedup_by(|a, b| a.id == b.id);
    let (current, next) = pick(&games, now, sports.final_hours);
    if current.is_none() && next.is_none() {
        view.note = Some("No games scheduled".into());
    }
    view.current = current;
    view.next = next;
    view.logo = team_logo; // remote for now; swapped for the local copy below
    Ok(view)
}

/// Swap remote logo URLs for local cached copies (or drop them).
async fn localize_logos(
    client: &reqwest::Client,
    dir: Option<&PathBuf>,
    v: &mut crate::sports::TeamView,
) {
    async fn one(
        client: &reqwest::Client,
        dir: Option<&PathBuf>,
        url: Option<String>,
    ) -> Option<String> {
        crate::sports::logos::ensure(client, dir?, &url?).await
    }
    v.logo = one(client, dir, v.logo.take()).await;
    for g in [v.current.as_mut(), v.next.as_mut()].into_iter().flatten() {
        g.home.logo = one(client, dir, g.home.logo_url.clone()).await;
        g.away.logo = one(client, dir, g.away.logo_url.clone()).await;
    }
}

/// Poll one team forever: hourly normally, every minute around game time.
pub async fn follow_team(hub: Arc<Hub>, team: crate::config::SportsTeam) {
    let client = sports_client();
    let source = format!("sports:{}", team.name);
    loop {
        let cfg = hub.config();
        let s = &cfg.sports;
        let now = now_unix();
        let wait = match fetch_team(&client, &team, s, now).await {
            Ok(mut view) => {
                localize_logos(&client, hub.logo_dir(), &mut view).await;
                let wait =
                    crate::sports::next_poll(&view, now, s.poll_minutes * 60, s.live_seconds);
                hub.update(|st| {
                    if let Some(slot) = st.sports.iter_mut().find(|v| v.name == team.name) {
                        *slot = view;
                    }
                    if let Some(src) = st.sources.get_mut(&source) {
                        src.record(now, Ok(()));
                    }
                });
                wait
            }
            Err(e) => {
                tracing::warn!("sports {}: {e}", team.name);
                hub.update(|st| {
                    if let Some(src) = st.sources.get_mut(&source) {
                        src.record(now, Err(e));
                    }
                });
                (s.poll_minutes * 60).min(600)
            }
        };
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    /// Hits ESPN for real: `cargo test -p walldeck-core live_espn -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "network"]
    async fn live_espn_teams() {
        let cfg: Config =
            toml::from_str(include_str!("../../../../walldeck.example.toml")).unwrap();
        let client = sports_client();
        for t in cfg
            .sports
            .teams
            .iter()
            .filter(|t| t.provider == crate::config::SportsProvider::Espn)
        {
            let v = fetch_team(&client, t, &cfg.sports, now_unix())
                .await
                .unwrap();
            let show = |g: &Option<crate::sports::Game>| {
                g.as_ref().map(|g| {
                    format!(
                        "{} {} @ {} {:?} {:?} t={}",
                        g.competition, g.away.short, g.home.short, g.state, g.detail, g.start
                    )
                })
            };
            println!(
                "{} ({}): current={:?} next={:?} note={:?}",
                v.name,
                v.short,
                show(&v.current),
                show(&v.next),
                v.note
            );
            assert!(
                v.current.is_some() || v.next.is_some(),
                "{}: nothing found",
                t.name
            );
        }
    }
}
