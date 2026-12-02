// SPDX-License-Identifier: GPL-3.0-or-later
//! Fetching every `[[news.feed]]` and merging them into the wall's headline list.
use crate::config::{News, NewsFeed};
use crate::hub::Hub;
use crate::news::{self, Headline, NewsView};
use crate::state::now_unix;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

/// A feed bigger than this is refused rather than parsed.
pub const MAX_FEED_BYTES: usize = 5 * 1024 * 1024;
/// Headlines on the wall at most (it pages through them).
pub const MAX_HEADLINES: usize = 50;

async fn fetch(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let host = url
        .split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or(url)
        .to_string();
    let r = client
        .get(url)
        .header(
            "Accept",
            "application/rss+xml, application/atom+xml, application/xml;q=0.9, */*;q=0.5",
        )
        .send()
        .await
        .map_err(|e| format!("can't reach {host}: {e}"))?;
    if !r.status().is_success() {
        return Err(format!("{host} answered HTTP {}", r.status().as_u16()));
    }
    if r.content_length()
        .is_some_and(|n| n as usize > MAX_FEED_BYTES)
    {
        return Err(format!("{host}: feed is over 5 MB"));
    }
    let body = r.bytes().await.map_err(|e| format!("{host}: {e}"))?;
    if body.len() > MAX_FEED_BYTES {
        return Err(format!("{host}: feed is over 5 MB"));
    }
    Ok(body.to_vec())
}

/// One feed's newest wanted headlines. Items without a date keep the time walldeck first
/// saw them (`first_seen`), so they age out instead of looking new on every fetch.
pub fn headlines(
    feed: &NewsFeed,
    entries: Vec<news::Entry>,
    per_feed: usize,
    now: u64,
    first_seen: &mut HashMap<String, u64>,
) -> Vec<Headline> {
    let mut out: Vec<Headline> = entries
        .into_iter()
        .filter(|e| news::wanted(feed, &e.title))
        .map(|e| {
            let seen = *first_seen.entry(news::link_key(&e.link)).or_insert(now);
            Headline {
                published: e.published.unwrap_or(seen),
                title: e.title,
                link: e.link,
                source: feed.name.clone(),
                topic: feed.topic,
                also: Vec::new(),
            }
        })
        .collect();
    out.sort_by_key(|h| std::cmp::Reverse(h.published));
    out.truncate(per_feed);
    out
}

pub fn poll_secs(cfg: &News) -> u64 {
    cfg.poll_minutes * 60
}

/// Fetch every feed (at once), merge, update the wall, wait.
pub async fn follow_news(hub: Arc<Hub>) {
    let client = super::api_client();
    let mut first_seen: HashMap<String, u64> = HashMap::new();
    loop {
        let cfg = hub.config();
        let n = &cfg.news;
        let mut set = JoinSet::new();
        for (i, f) in n.feeds.iter().enumerate() {
            let (c, url) = (client.clone(), f.url.clone());
            set.spawn(async move { (i, fetch(&c, &url).await.and_then(|b| news::parse(&b))) });
        }
        let mut results = set.join_all().await;
        results.sort_by_key(|(i, _)| *i);
        let now = now_unix();
        let mut lists = Vec::new();
        let mut failing = Vec::new();
        for (i, res) in results {
            let feed = &n.feeds[i];
            match res {
                Ok(entries) => {
                    lists.push(headlines(feed, entries, n.per_feed, now, &mut first_seen))
                }
                Err(e) => failing.push((feed.name.clone(), e)),
            }
        }
        // forget links not seen for a week, so the map can't grow forever
        first_seen.retain(|_, t| now.saturating_sub(*t) < 7 * 86400);
        let all_failed = !n.feeds.is_empty() && failing.len() == n.feeds.len();
        let view = NewsView {
            headlines: news::merge(lists, now, n.max_age_hours * 3600, MAX_HEADLINES),
            rotate_seconds: n.rotate_seconds,
            failing: failing.clone(),
        };
        hub.update(|s| {
            // keep the last good headlines if every feed failed this time
            if all_failed {
                s.news.failing = failing.clone();
            } else {
                s.news = view;
            }
            if let Some(src) = s.sources.get_mut("news") {
                src.record(
                    now,
                    if all_failed {
                        Err(failing[0].1.clone())
                    } else {
                        Ok(())
                    },
                );
            }
        });
        tokio::time::sleep(Duration::from_secs(poll_secs(n))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Topic;

    /// Fetches every feed in walldeck.example.toml for real:
    /// `cargo test -p walldeck-core live_news -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "network"]
    async fn live_news_example_feeds() {
        let cfg: crate::config::Config =
            toml::from_str(include_str!("../../../../walldeck.example.toml")).unwrap();
        let client = super::super::api_client();
        let mut seen = HashMap::new();
        let mut lists = Vec::new();
        for f in &cfg.news.feeds {
            let entries = fetch(&client, &f.url)
                .await
                .and_then(|b| news::parse(&b))
                .unwrap_or_else(|e| panic!("{}: {e}", f.name));
            let h = headlines(f, entries, cfg.news.per_feed, now_unix(), &mut seen);
            println!(
                "{:<18} {:>2} kept  newest: {}",
                f.name,
                h.len(),
                h.first().map(|h| h.title.as_str()).unwrap_or("-")
            );
            lists.push(h);
        }
        let merged = news::merge(
            lists,
            now_unix(),
            cfg.news.max_age_hours * 3600,
            MAX_HEADLINES,
        );
        println!(
            "merged: {} headlines; shared: {:?}",
            merged.len(),
            merged
                .iter()
                .filter(|h| !h.also.is_empty())
                .map(|h| (&h.title, &h.also))
                .collect::<Vec<_>>()
        );
        assert!(merged.len() >= 10);
    }

    #[test]
    fn undated_items_keep_their_first_sighting() {
        let feed = NewsFeed {
            name: "f".into(),
            url: "https://f".into(),
            topic: Topic::Linux,
            include: vec![],
            exclude: vec![],
        };
        let entry = |t: &str, p| news::Entry {
            title: t.into(),
            link: format!("https://f/{t}"),
            published: p,
        };
        let mut seen = HashMap::new();
        let a = headlines(
            &feed,
            vec![entry("undated", None), entry("dated", Some(500))],
            6,
            1000,
            &mut seen,
        );
        assert_eq!(
            a.iter()
                .map(|h| (h.title.as_str(), h.published))
                .collect::<Vec<_>>(),
            vec![("undated", 1000), ("dated", 500)]
        );
        let b = headlines(&feed, vec![entry("undated", None)], 6, 5000, &mut seen);
        assert_eq!(b[0].published, 1000, "same item an hour later is not new");
        assert_eq!(b[0].topic, Topic::Linux);
        let many: Vec<_> = (0..10).map(|i| entry(&format!("t{i}"), Some(i))).collect();
        let c = headlines(&feed, many, 3, 1000, &mut seen);
        assert_eq!(
            c.iter().map(|h| h.published).collect::<Vec<_>>(),
            vec![9, 8, 7],
            "newest per_feed only"
        );
    }
}
