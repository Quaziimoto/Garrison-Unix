// SPDX-License-Identifier: GPL-3.0-or-later
//! Headlines from RSS/Atom feeds: parse, filter, de-duplicate, rank. Fetching lives in
//! `collect::news`. Tested against real feeds saved on 1 Dec 2026 (tests/fixtures/news_*).
use crate::config::{NewsFeed, Topic};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Headline {
    pub title: String,
    pub link: String,
    /// The feed's name, e.g. "Phoronix".
    pub source: String,
    pub topic: Topic,
    /// Unix seconds; feeds without dates get the time walldeck first saw the item.
    pub published: u64,
    /// Other feeds that carried the same story.
    pub also: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct NewsView {
    pub headlines: Vec<Headline>,
    pub rotate_seconds: u64,
    /// Feeds that couldn't be read last time, with why.
    pub failing: Vec<(String, String)>,
}

/// A parsed entry before dates are settled: `published` is `None` when the feed has none.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub title: String,
    pub link: String,
    pub published: Option<u64>,
}

/// Entities feeds often leave in titles after XML decoding (`&#8217;`, `&amp;`).
fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest[..rest.len().min(10)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Every entry in an RSS or Atom document.
pub fn parse(bytes: &[u8]) -> Result<Vec<Entry>, String> {
    let feed = feed_rs::parser::parse(bytes).map_err(|e| format!("not a feed: {e}"))?;
    Ok(feed
        .entries
        .into_iter()
        .filter_map(|e| {
            let title = decode_entities(&e.title?.content)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let link = e
                .links
                .iter()
                .find(|l| l.rel.as_deref().is_none_or(|r| r == "alternate"))
                .or_else(|| e.links.first())?
                .href
                .clone();
            let published = e
                .published
                .or(e.updated)
                .and_then(|d| u64::try_from(d.timestamp().as_second()).ok());
            (!title.is_empty()).then_some(Entry {
                title,
                link,
                published,
            })
        })
        .collect())
}

/// Case-insensitive include/exclude on the title.
/// Blank words are ignored, so an include list of only blanks keeps everything.
pub fn wanted(feed: &NewsFeed, title: &str) -> bool {
    let t = title.to_lowercase();
    let words = |list: &[String]| -> Vec<String> {
        list.iter()
            .map(|w| w.trim().to_lowercase())
            .filter(|w| !w.is_empty())
            .collect()
    };
    let (include, exclude) = (words(&feed.include), words(&feed.exclude));
    (include.is_empty() || include.iter().any(|w| t.contains(w)))
        && !exclude.iter().any(|w| t.contains(w))
}

/// One story under different URLs (tracking parameters, www., http vs https) is one key.
pub fn link_key(link: &str) -> String {
    let l = link.trim().to_lowercase();
    let l = l.split('#').next().unwrap_or(&l);
    let (base, query) = l.split_once('?').unwrap_or((l, ""));
    let base = base
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.")
        .trim_end_matches('/');
    let kept: Vec<&str> = query
        .split('&')
        .filter(|p| {
            !p.is_empty()
                && !p.starts_with("utm_")
                && !p.starts_with("ref=")
                && !p.starts_with("source=")
        })
        .collect();
    if kept.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    }
}

/// Titles compared on letters and digits only, so punctuation and quotes don't matter.
fn title_key(t: &str) -> String {
    t.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// A story carried by several feeds ranks as if it were this much newer, per extra feed.
pub const SHARED_BOOST_SECS: u64 = 6 * 3600;

/// All feeds' headlines into the wall's list: fresh ones only, duplicates folded into
/// `also`, ranked newest first with shared stories lifted, at most `max` of them.
pub fn merge(lists: Vec<Vec<Headline>>, now: u64, max_age_secs: u64, max: usize) -> Vec<Headline> {
    let mut out: Vec<Headline> = Vec::new();
    for h in lists.into_iter().flatten() {
        if h.published + max_age_secs < now {
            continue;
        }
        let (lk, tk) = (link_key(&h.link), title_key(&h.title));
        match out
            .iter_mut()
            .find(|o| link_key(&o.link) == lk || title_key(&o.title) == tk)
        {
            Some(o) => {
                if o.source != h.source && !o.also.contains(&h.source) {
                    o.also.push(h.source.clone());
                }
                o.published = o.published.max(h.published);
            }
            None => out.push(h),
        }
    }
    let rank = |h: &Headline| h.published + SHARED_BOOST_SECS * h.also.len() as u64;
    out.sort_by(|a, b| rank(b).cmp(&rank(a)).then(a.title.cmp(&b.title)));
    out.truncate(max);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .unwrap()
    }

    fn feed(include: &[&str], exclude: &[&str]) -> NewsFeed {
        NewsFeed {
            name: "x".into(),
            url: "https://x".into(),
            topic: Topic::Tech,
            include: include.iter().map(|s| s.to_string()).collect(),
            exclude: exclude.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn real_rss_and_atom_parse() {
        for (f, min) in [
            ("news_hn.xml", 5),
            ("news_record.xml", 3),
            ("news_verge_atom.xml", 5),
            ("news_cisa.xml", 10),
        ] {
            let e = parse(&fixture(f)).unwrap();
            assert!(e.len() >= min, "{f}: {} entries", e.len());
            assert!(e.iter().all(|x| x.link.starts_with("http")), "{f}: links");
            assert!(e.iter().all(|x| x.published.is_some()), "{f}: dates");
            assert!(
                e.iter()
                    .all(|x| !x.title.contains("&#") && !x.title.contains("&amp;")),
                "{f}: entities"
            );
        }
    }

    #[test]
    fn cisa_filter_keeps_only_major_items() {
        let entries = parse(&fixture("news_cisa.xml")).unwrap();
        let f = feed(&["Known Exploited", "Emergency Directive"], &[]);
        let kept: Vec<&str> = entries
            .iter()
            .filter(|e| wanted(&f, &e.title))
            .map(|e| e.title.as_str())
            .collect();
        assert!(!kept.is_empty());
        assert!(
            kept.iter().all(|t| t.contains("Known Exploited")),
            "{kept:?}"
        );
        assert!(entries.len() > kept.len(), "ICS advisories dropped");
    }

    #[test]
    fn include_exclude_any_case() {
        assert!(wanted(&feed(&[], &[]), "Anything"));
        assert!(wanted(&feed(&["linux"], &[]), "LINUX 7.5 released"));
        assert!(!wanted(&feed(&["linux"], &[]), "Windows news"));
        assert!(!wanted(&feed(&[], &["sponsored"]), "Sponsored: buy this"));
        assert!(
            wanted(&feed(&["  "], &[]), "Anything"),
            "an include list of only blanks filters nothing"
        );
    }

    #[test]
    fn entities_decode() {
        assert_eq!(
            decode_entities("Russia&#8217;s VK &amp; friends &lt;3 &#x2014; ok &bogus; &"),
            "Russia\u{2019}s VK & friends <3 \u{2014} ok &bogus; &"
        );
    }

    #[test]
    fn link_keys_ignore_tracking_and_www() {
        assert_eq!(
            link_key("https://www.Example.com/a/b/?utm_source=rss&id=3#top"),
            "example.com/a/b?id=3"
        );
        assert_eq!(
            link_key("http://example.com/a/b"),
            link_key("https://www.example.com/a/b/?utm_medium=x")
        );
    }

    fn h(title: &str, link: &str, source: &str, published: u64) -> Headline {
        Headline {
            title: title.into(),
            link: link.into(),
            source: source.into(),
            topic: Topic::Tech,
            published,
            also: vec![],
        }
    }

    #[test]
    fn merge_ages_out_folds_duplicates_and_lifts_shared_stories() {
        let now = 1_000_000;
        let merged = merge(
            vec![
                vec![
                    h(
                        "Linux 7.5 adds QUIC",
                        "https://phoronix.com/q",
                        "Phoronix",
                        now - 3600,
                    ),
                    h("Old news", "https://x/old", "Phoronix", now - 49 * 3600),
                ],
                vec![
                    h(
                        "Linux 7.5 adds QUIC!",
                        "https://lwn.net/q",
                        "LWN",
                        now - 2 * 3600,
                    ),
                    h("Fresh thing", "https://y/f", "LWN", now - 600),
                ],
                vec![h(
                    "Something else",
                    "https://www.phoronix.com/q/?utm_source=hn",
                    "HN",
                    now - 60,
                )],
            ],
            now,
            48 * 3600,
            10,
        );
        let titles: Vec<&str> = merged.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(
            titles,
            vec!["Linux 7.5 adds QUIC", "Fresh thing"],
            "old dropped, 3 copies folded, shared one first"
        );
        assert_eq!(merged[0].also, vec!["LWN", "HN"]);
        assert_eq!(merged[0].published, now - 60, "newest sighting");
        assert_eq!(
            merge(vec![vec![h("a", "https://a", "s", now)]; 3], now, 3600, 10).len(),
            1
        );
        assert_eq!(
            merge(
                vec![
                    (0..20)
                        .map(|i| h(&format!("t{i}"), &format!("https://x/{i}"), "s", now))
                        .collect()
                ],
                now,
                3600,
                5
            )
            .len(),
            5
        );
    }
}
