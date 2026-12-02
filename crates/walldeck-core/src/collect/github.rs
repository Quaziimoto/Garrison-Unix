// SPDX-License-Identifier: GPL-3.0-or-later
//! Polling GitHub for every `[[github.repo]]` and the PRs waiting on you. One task for all
//! repos, because they share one rate limit.
use crate::config::Github;
use crate::github::{self, GithubView, RepoStatus, TOKEN_ENV};
use crate::hub::Hub;
use crate::state::now_unix;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Without a token GitHub allows 60 requests an hour and counts even unchanged answers.
pub const NO_TOKEN_POLL_SECS: u64 = 600;

pub fn token() -> Option<String> {
    std::env::var(TOKEN_ENV)
        .ok()
        .filter(|t| !t.trim().is_empty())
}

pub fn poll_secs(cfg: &Github, has_token: bool) -> u64 {
    if has_token {
        cfg.poll_seconds
    } else {
        cfg.poll_seconds.max(NO_TOKEN_POLL_SECS)
    }
}

/// Answers by URL with their ETag, so an unchanged answer is a cheap 304.
type Cache = HashMap<String, (String, Value)>;

async fn get(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    cache: &mut Cache,
) -> Result<Value, String> {
    let mut req = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    if let Some((etag, _)) = cache.get(url) {
        req = req.header("If-None-Match", etag);
    }
    let r = req
        .send()
        .await
        .map_err(|e| format!("can't reach GitHub: {e}"))?;
    let status = r.status().as_u16();
    let header = |k: &str| {
        r.headers()
            .get(k)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    match status {
        304 => cache
            .get(url)
            .map(|(_, v)| v.clone())
            .ok_or_else(|| "GitHub said unchanged, but nothing is cached".into()),
        200..=299 => {
            let etag = header("etag");
            let v: Value = r
                .json()
                .await
                .map_err(|e| format!("bad JSON from GitHub: {e}"))?;
            if let Some(e) = etag {
                cache.insert(url.to_string(), (e, v.clone()));
            }
            Ok(v)
        }
        401 => Err("GitHub refused the token (GITHUB_TOKEN)".into()),
        403 | 429 if header("x-ratelimit-remaining").as_deref() == Some("0") => {
            let until = header("x-ratelimit-reset").and_then(|s| s.parse::<u64>().ok());
            let mins = until.map(|t| t.saturating_sub(now_unix()).div_ceil(60));
            Err(match mins {
                Some(m) => format!("GitHub rate limit reached, resets in {m} min"),
                None => "GitHub rate limit reached".into(),
            })
        }
        404 => Err(if token.is_some() {
            "not found (check the name, and that the token can see it)".into()
        } else {
            "not found (private? add GITHUB_TOKEN)".into()
        }),
        code => Err(format!("GitHub answered HTTP {code}")),
    }
}

async fn repo_status(
    client: &reqwest::Client,
    repo: &crate::config::GithubRepo,
    token: Option<&str>,
    cache: &mut Cache,
    default_branches: &mut HashMap<String, String>,
) -> RepoStatus {
    let mut out = RepoStatus {
        repo: repo.name.clone(),
        ..Default::default()
    };
    let branch = match &repo.branch {
        Some(b) => b.clone(),
        None => match default_branches.get(&repo.name) {
            Some(b) => b.clone(),
            None => match get(client, &github::repo_url(&repo.name), token, cache).await {
                Ok(v) => {
                    let b = v
                        .get("default_branch")
                        .and_then(Value::as_str)
                        .unwrap_or("main")
                        .to_string();
                    default_branches.insert(repo.name.clone(), b.clone());
                    b
                }
                Err(e) => {
                    out.error = Some(e);
                    return out;
                }
            },
        },
    };
    out.branch = branch.clone();
    match get(client, &github::runs_url(&repo.name, &branch), token, cache).await {
        Ok(v) => {
            out.workflows = github::parse_runs(&v);
            out.state = Some(github::repo_state(&out.workflows));
        }
        Err(e) => out.error = Some(e),
    }
    out
}

async fn search(
    client: &reqwest::Client,
    who: &str,
    token: &str,
    cache: &mut Cache,
) -> Result<github::PrSummary, String> {
    let v = get(client, &github::search_url(who), Some(token), cache).await?;
    github::parse_search(&v).ok_or_else(|| "unexpected search answer from GitHub".into())
}

/// Check every repo (and with a token, PRs waiting on you), then wait.
pub async fn follow_github(hub: Arc<Hub>) {
    let client = super::api_client();
    let mut cache = Cache::new();
    let mut default_branches = HashMap::new();
    loop {
        let cfg = hub.config();
        let token = token();
        let mut view = GithubView::default();
        for repo in &cfg.github.repos {
            view.repos.push(
                repo_status(
                    &client,
                    repo,
                    token.as_deref(),
                    &mut cache,
                    &mut default_branches,
                )
                .await,
            );
        }
        let mut problems: Vec<String> = view.repos.iter().filter_map(|r| r.error.clone()).collect();
        match &token {
            Some(t) => {
                match search(&client, "review-requested:@me", t, &mut cache).await {
                    Ok(s) => view.review_requested = Some(s),
                    Err(e) => problems.push(e),
                }
                match search(&client, "author:@me", t, &mut cache).await {
                    Ok(s) => view.mine = Some(s),
                    Err(e) => problems.push(e),
                }
            }
            None => {
                view.note = Some(format!(
                    "Public repos only, checked every {} min. Add {TOKEN_ENV} for private repos and pull requests.",
                    NO_TOKEN_POLL_SECS / 60
                ))
            }
        }
        let now = now_unix();
        // the source is healthy if anything came back; one bad repo shows on its own line
        let any_ok =
            view.repos.iter().any(|r| r.error.is_none()) || view.review_requested.is_some();
        let result = if any_ok || problems.is_empty() {
            Ok(())
        } else {
            Err(problems[0].clone())
        };
        hub.update(|s| {
            s.github = view;
            if let Some(src) = s.sources.get_mut("github") {
                src.record(now, result);
            }
        });
        tokio::time::sleep(Duration::from_secs(poll_secs(&cfg.github, token.is_some()))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_token_polls_slowly() {
        let g = Github {
            poll_seconds: 120,
            repos: vec![],
        };
        assert_eq!(poll_secs(&g, true), 120);
        assert_eq!(poll_secs(&g, false), NO_TOKEN_POLL_SECS);
        let slow = Github {
            poll_seconds: 3600,
            repos: vec![],
        };
        assert_eq!(poll_secs(&slow, false), 3600);
    }

    /// Hits GitHub for real (unauthenticated, 2 requests):
    /// `cargo test -p walldeck-core live_github -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "network"]
    async fn live_github_public_repo() {
        let client = super::super::api_client();
        let mut cache = Cache::new();
        let mut branches = HashMap::new();
        let repo = crate::config::GithubRepo {
            name: "rust-lang/rustlings".into(),
            branch: None,
        };
        let st = repo_status(&client, &repo, None, &mut cache, &mut branches).await;
        println!("{st:?}");
        assert_eq!(st.error, None);
        assert_eq!(st.branch, "main");
        assert!(st.state.is_some() && !st.workflows.is_empty());
    }
}
