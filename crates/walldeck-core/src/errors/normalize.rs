// SPDX-License-Identifier: GPL-3.0-or-later
//! Turns a message into a template, so repeats that differ only in numbers, ids, times or
//! addresses group together: "worker 4123 died" and "worker 88 died" are one group.

pub const MAX_LEN: usize = 300;

fn is_hex_run(w: &str) -> bool {
    w.len() >= 8
        && w.chars().all(|c| c.is_ascii_hexdigit())
        && w.chars().any(|c| c.is_ascii_digit())
}

fn is_uuid(w: &str) -> bool {
    let parts: Vec<&str> = w.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

fn is_ipv4(w: &str) -> bool {
    let host = w.split(':').next().unwrap_or(w);
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u8>().is_ok())
}

/// Replace one word (no whitespace inside) by a placeholder if it is variable.
fn word(w: &str) -> String {
    // keep punctuation around the token: "(pid=4123)," → "(pid=#),"
    let start = w
        .find(|c: char| c.is_ascii_alphanumeric())
        .unwrap_or(w.len());
    let end = w
        .rfind(|c: char| c.is_ascii_alphanumeric())
        .map(|i| i + 1)
        .unwrap_or(start);
    if start >= end {
        return w.to_string();
    }
    let (pre, core, post) = (&w[..start], &w[start..end], &w[end..]);
    let core_out = if is_uuid(core) {
        "<id>".to_string()
    } else if is_ipv4(core) {
        "<ip>".to_string()
    } else if core
        .strip_prefix("0x")
        .is_some_and(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit()))
        || is_hex_run(core)
    {
        "<hex>".to_string()
    } else {
        digits(core)
    };
    format!("{pre}{core_out}{post}")
}

/// Every run of digits (with . : , between digits, e.g. "12:04:33" or "3.5") becomes "#".
fn digits(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            while i < b.len()
                && (b[i].is_ascii_digit()
                    || (matches!(b[i], b'.' | b':' | b',')
                        && i + 1 < b.len()
                        && b[i + 1].is_ascii_digit()))
            {
                i += 1;
            }
            out.push('#');
        } else {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

pub fn template(message: &str) -> String {
    let mut out = message
        .split_whitespace()
        .map(word)
        .collect::<Vec<_>>()
        .join(" ");
    if out.len() > MAX_LEN {
        let mut cut = MAX_LEN;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_pids() {
        assert_eq!(
            template("worker 4123 died (pid=4123),"),
            "worker # died (pid=#),"
        );
        assert_eq!(
            template("worker 88 died (pid=88),"),
            "worker # died (pid=#),"
        );
    }

    #[test]
    fn ids_addresses_times() {
        assert_eq!(
            template(
                "job 3f2a9c1e-77b0-4c1d-9e2f-0a1b2c3d4e5f failed at 12:04:33 from 192.168.1.20:5432"
            ),
            "job <id> failed at # from <ip>"
        );
        assert_eq!(template("bad block at 0x7ffe12ab"), "bad block at <hex>");
        assert_eq!(template("commit deadbeef1234 broke"), "commit <hex> broke");
    }

    #[test]
    fn words_with_digits_keep_letters() {
        assert_eq!(
            template("sda1: I/O error, sector 123456"),
            "sda#: I/O error, sector #"
        );
        assert_eq!(
            template("nginx.service: Failed with result 'exit-code'."),
            "nginx.service: Failed with result 'exit-code'."
        );
    }

    #[test]
    fn whitespace_collapses_and_long_is_cut() {
        assert_eq!(template("  a   b\n c "), "a b c");
        let long = "é".repeat(400);
        let t = template(&long);
        assert!(t.len() <= MAX_LEN + '…'.len_utf8());
        assert!(t.ends_with('…'));
    }

    #[test]
    fn plain_words_untouched() {
        assert_eq!(
            template("Out of memory: Killed process"),
            "Out of memory: Killed process"
        );
        assert_eq!(
            template("cafe added"),
            "cafe added",
            "short hex-looking words are words"
        );
    }
}
