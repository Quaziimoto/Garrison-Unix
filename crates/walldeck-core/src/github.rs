// SPDX-License-Identifier: GPL-3.0-or-later
//! GitHub: the state of each repo's workflows on its main branch, and pull requests
//! waiting on you. Parsing only; polling lives in `collect::github`.
//!
//! Shapes verified against api.github.com on 1 Dec 2026 (fixtures: tests/fixtures/github_*.json).
use crate::sports::parse_utc;
use serde::Serialize;
use serde_json::Value;

pub const API: &str = "https://api.github.com";
pub const TOKEN_ENV: &str = "GITHUB_TOKEN";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CiState {
    /// No runs on the branch yet.
    None,
    Passing,
    Cancelled,
    Running,
    Failing,
}

/// The latest run of one workflow.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Workflow {
    pub name: String,
    pub state: CiState,
    /// The commit message or PR title the run was for.
    pub title: String,
    pub run_number: u64,
    pub url: String,
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct RepoStatus {
    /// "owner/name".
    pub repo: String,
    pub branch: String,
    /// The worst of the workflows below.
    pub state: Option<CiState>,
    /// Latest run per workflow, worst first.
    pub workflows: Vec<Workflow>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PullRequest {
    pub title: String,
    /// "owner/name".
    pub repo: String,
    pub number: u64,
    pub url: String,
    pub created_at: u64,
}

/// A search for open PRs: how many, and the one waiting longest.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PrSummary {
    pub count: u64,
    pub oldest: Option<PullRequest>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct GithubView {
    pub repos: Vec<RepoStatus>,
    /// Open PRs where your review is requested. `None` without a token.
    pub review_requested: Option<PrSummary>,
    /// Your own open PRs. `None` without a token.
    pub mine: Option<PrSummary>,
    pub note: Option<String>,
}

fn run_state(status: &str, conclusion: Option<&str>) -> CiState {
    match status {
        "completed" => match conclusion {
            Some("success" | "neutral" | "skipped") => CiState::Passing,
            Some("cancelled" | "stale") => CiState::Cancelled,
            // failure, timed_out, startup_failure, action_required
            _ => CiState::Failing,
        },
        // queued, in_progress, waiting, requested, pending
        _ => CiState::Running,
    }
}

/// Latest run per workflow from `GET /repos/{repo}/actions/runs?branch=…`, worst first.
/// Pull-request runs are skipped: `branch=main` also matches PRs whose head is a
/// branch called main (forks), and a contributor's failing PR isn't main being broken.
pub fn parse_runs(v: &Value) -> Vec<Workflow> {
    let runs = v
        .get("workflow_runs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut latest: Vec<Workflow> = Vec::new();
    // the API lists newest first, so the first run seen per workflow is its latest
    for r in &runs {
        let s = |k: &str| r.get(k).and_then(Value::as_str);
        if s("event").is_some_and(|e| e.starts_with("pull_request")) {
            continue;
        }
        let Some(name) = s("name") else { continue };
        if latest.iter().any(|w| w.name == name) {
            continue;
        }
        latest.push(Workflow {
            name: name.to_string(),
            state: run_state(s("status").unwrap_or(""), s("conclusion")),
            title: s("display_title")
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("")
                .to_string(),
            run_number: r.get("run_number").and_then(Value::as_u64).unwrap_or(0),
            url: s("html_url").unwrap_or("").to_string(),
            updated_at: s("updated_at").and_then(parse_utc).unwrap_or(0),
        });
    }
    latest.sort_by(|a, b| b.state.cmp(&a.state).then(a.name.cmp(&b.name)));
    latest
}

pub fn repo_state(workflows: &[Workflow]) -> CiState {
    workflows
        .iter()
        .map(|w| w.state)
        .max()
        .unwrap_or(CiState::None)
}

/// `GET /search/issues?q=…&sort=created&order=asc&per_page=1` → count and oldest.
pub fn parse_search(v: &Value) -> Option<PrSummary> {
    let count = v.get("total_count")?.as_u64()?;
    let oldest = v
        .get("items")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|i| {
            let repo = i
                .get("repository_url")?
                .as_str()?
                .rsplitn(3, '/')
                .take(2)
                .collect::<Vec<_>>();
            Some(PullRequest {
                title: i.get("title")?.as_str()?.to_string(),
                repo: format!("{}/{}", repo.get(1)?, repo.first()?),
                number: i.get("number")?.as_u64()?,
                url: i.get("html_url")?.as_str()?.to_string(),
                created_at: parse_utc(i.get("created_at")?.as_str()?)?,
            })
        });
    Some(PrSummary { count, oldest })
}

pub fn runs_url(repo: &str, branch: &str) -> String {
    format!("{API}/repos/{repo}/actions/runs?branch={branch}&per_page=30")
}

pub fn repo_url(repo: &str) -> String {
    format!("{API}/repos/{repo}")
}

/// Search for open PRs; `who` is "review-requested:@me" or "author:@me".
pub fn search_url(who: &str) -> String {
    format!(
        "{API}/search/issues?q=is:pr+is:open+archived:false+{who}&sort=created&order=asc&per_page=1"
    )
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
    fn real_runs_skip_pull_requests_and_keep_latest_per_workflow() {
        // the real response has failing pull_request runs; main itself is green
        let w = parse_runs(&fixture("github_runs.json"));
        let names: Vec<&str> = w.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, vec!["Check", "Website"], "Crabwatch only ran on PRs");
        assert!(w.iter().all(|w| w.state == CiState::Passing));
        assert_eq!(repo_state(&w), CiState::Passing);
        assert!(
            w[0].url
                .starts_with("https://github.com/rust-lang/rustlings/actions/runs/")
        );
        assert!(w[0].updated_at > 1_700_000_000);
    }

    #[test]
    fn worst_workflow_wins_and_order_is_worst_first() {
        let v = serde_json::json!({"workflow_runs": [
            {"name": "Deploy", "event": "push", "status": "in_progress", "conclusion": null, "display_title": "x", "run_number": 9, "html_url": "u", "updated_at": "2026-12-01T10:00:00Z"},
            {"name": "CI", "event": "push", "status": "completed", "conclusion": "failure", "display_title": "Break things\n\nbody", "run_number": 8, "html_url": "u", "updated_at": "2026-12-01T09:00:00Z"},
            {"name": "CI", "event": "push", "status": "completed", "conclusion": "success", "display_title": "older", "run_number": 7, "html_url": "u", "updated_at": "2026-12-01T08:00:00Z"},
            {"name": "Nightly", "event": "schedule", "status": "completed", "conclusion": "cancelled", "display_title": "n", "run_number": 3, "html_url": "u", "updated_at": "2026-12-01T07:00:00Z"}
        ]});
        let w = parse_runs(&v);
        let got: Vec<(&str, CiState)> = w.iter().map(|w| (w.name.as_str(), w.state)).collect();
        assert_eq!(
            got,
            vec![
                ("CI", CiState::Failing),
                ("Deploy", CiState::Running),
                ("Nightly", CiState::Cancelled)
            ]
        );
        assert_eq!(w[0].title, "Break things", "first line only");
        assert_eq!(repo_state(&w), CiState::Failing);
        assert_eq!(repo_state(&[]), CiState::None);
    }

    #[test]
    fn run_states() {
        assert_eq!(run_state("completed", Some("timed_out")), CiState::Failing);
        assert_eq!(run_state("completed", Some("skipped")), CiState::Passing);
        assert_eq!(run_state("queued", None), CiState::Running);
    }

    #[test]
    fn search_count_and_oldest() {
        let s = parse_search(&fixture("github_search.json")).unwrap();
        assert!(s.count >= 1);
        let o = s.oldest.unwrap();
        assert_eq!(o.repo, "rust-lang/rustlings");
        assert!(o.url.ends_with(&format!("/pull/{}", o.number)));
        let empty = parse_search(&serde_json::json!({"total_count": 0, "items": []})).unwrap();
        assert_eq!((empty.count, empty.oldest), (0, None));
        assert_eq!(
            parse_search(&serde_json::json!({"message": "Bad credentials"})),
            None
        );
    }

    #[test]
    fn urls() {
        assert_eq!(
            runs_url("me/walldeck", "main"),
            "https://api.github.com/repos/me/walldeck/actions/runs?branch=main&per_page=30"
        );
        assert!(
            search_url("review-requested:@me")
                .contains("is:pr+is:open+archived:false+review-requested:@me")
        );
    }
}
