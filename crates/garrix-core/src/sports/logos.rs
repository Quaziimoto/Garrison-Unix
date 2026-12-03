// SPDX-License-Identifier: GPL-3.0-or-later
//! Team logos, downloaded once into a local folder and served from `/logos/`, so the
//! TV never loads anything from the internet.
use std::path::{Path, PathBuf};

pub const MAX_BYTES: usize = 1024 * 1024;

/// A stable file name for a logo URL: FNV-1a hash plus the image extension.
pub fn file_name(url: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in url.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let path = url.split(['?', '#']).next().unwrap_or(url).to_lowercase();
    let ext = [".png", ".svg", ".jpg", ".jpeg", ".webp"]
        .into_iter()
        .find(|e| path.ends_with(e))
        .unwrap_or(".png");
    format!("{h:016x}{ext}")
}

/// Only names `file_name` makes are served, so no path can escape the folder.
pub fn is_safe_name(name: &str) -> bool {
    let Some((stem, ext)) = name.split_once('.') else {
        return false;
    };
    stem.len() == 16
        && stem
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && ["png", "svg", "jpg", "jpeg", "webp"].contains(&ext)
}

pub fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next() {
        Some("svg") => "image/svg+xml",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => "image/png",
    }
}

/// The local URL for `url`, downloading it first if needed. `None` on any failure:
/// the page then draws the team's initials instead.
pub async fn ensure(client: &reqwest::Client, dir: &Path, url: &str) -> Option<String> {
    if !url.starts_with("https://") {
        return None;
    }
    let name = file_name(url);
    let path: PathBuf = dir.join(&name);
    if !path.exists() {
        let resp = client.get(url).send().await.ok()?.error_for_status().ok()?;
        let is_image = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("image/"));
        if !is_image
            || resp
                .content_length()
                .is_some_and(|n| n as usize > MAX_BYTES)
        {
            return None;
        }
        let bytes = resp.bytes().await.ok()?;
        if bytes.len() > MAX_BYTES {
            return None;
        }
        std::fs::create_dir_all(dir).ok()?;
        let tmp = dir.join(format!(".{name}.tmp"));
        std::fs::write(&tmp, &bytes).ok()?;
        std::fs::rename(&tmp, &path).ok()?;
    }
    Some(format!("/logos/{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_stable_and_safe() {
        let a = file_name("https://a.espncdn.com/i/teamlogos/nfl/500/cle.png");
        assert_eq!(
            a,
            file_name("https://a.espncdn.com/i/teamlogos/nfl/500/cle.png")
        );
        assert_ne!(
            a,
            file_name("https://a.espncdn.com/i/teamlogos/nfl/500/cin.png")
        );
        assert!(a.ends_with(".png") && is_safe_name(&a), "{a}");
        assert!(file_name("https://x/y.SVG?v=2").ends_with(".svg"));
        assert!(file_name("https://x/noext").ends_with(".png"));
    }

    #[test]
    fn unsafe_names_rejected() {
        for bad in [
            "../etc/passwd",
            "abc.png",
            "0123456789abcdef.exe",
            "0123456789ABCDEF.png",
            "0123456789abcdef",
        ] {
            assert!(!is_safe_name(bad), "{bad}");
        }
        assert_eq!(content_type("0123456789abcdef.svg"), "image/svg+xml");
    }

    #[tokio::test]
    async fn only_https_is_fetched() {
        let c = reqwest::Client::new();
        assert_eq!(
            ensure(&c, Path::new("/nonexistent"), "http://x/y.png").await,
            None
        );
    }
}
