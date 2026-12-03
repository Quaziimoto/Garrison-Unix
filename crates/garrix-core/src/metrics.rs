// SPDX-License-Identifier: GPL-3.0-or-later
//! A single shell snippet that dumps host stats, and pure parsers for its output.
//! Borrowed from labdeck (`src/metrics.rs`).

/// Printed sections are delimited by `@@name` lines. Runs on any Linux with a POSIX shell.
/// `@@mac` is the first physical wired NIC (preferring one that is up), the one Wake-on-LAN can reach.
pub const SNIPPET: &str = r#"export LC_ALL=C
echo @@stat; head -n1 /proc/stat
echo @@meminfo; cat /proc/meminfo
echo @@loadavg; cat /proc/loadavg
echo @@uptime; cat /proc/uptime
echo @@df; df -P -k 2>/dev/null
echo @@nproc; nproc 2>/dev/null || grep -c ^processor /proc/cpuinfo
echo @@mac
best=""
for d in /sys/class/net/*; do
  [ -e "$d/device" ] || continue
  if [ -e "$d/wireless" ] || [ -e "$d/phy80211" ]; then continue; fi
  a=$(cat "$d/address" 2>/dev/null) || continue
  if [ "$(cat "$d/operstate" 2>/dev/null)" = up ]; then best="$a"; break; fi
  [ -z "$best" ] && best="$a"
done
[ -n "$best" ] && echo "$best"
echo @@os
grep -E '^(ID|ID_LIKE)=' /etc/os-release 2>/dev/null
tr -d '\000' </proc/device-tree/model 2>/dev/null | grep -qi 'raspberry pi' && echo model=raspberrypi
true
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuTimes {
    pub total: u64,
    pub idle: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Disk {
    pub mount: String,
    pub used_kb: u64,
    pub size_kb: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    pub cpu: CpuTimes,
    pub mem_total_kb: u64,
    pub mem_avail_kb: u64,
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
    pub load: [f32; 3],
    pub uptime_secs: u64,
    pub disks: Vec<Disk>,
    pub nproc: u32,
    pub mac: Option<String>,
    /// `/etc/os-release` ID, e.g. "debian".
    pub os_id: Option<String>,
    /// `/etc/os-release` ID_LIKE, e.g. ["rhel", "fedora"].
    pub os_like: Vec<String>,
    /// The board says "Raspberry Pi".
    pub pi: bool,
}

const SKIP_FS: &[&str] = &[
    "tmpfs", "devtmpfs", "overlay", "squashfs", "efivarfs", "none", "udev",
];
const SKIP_MOUNT_PREFIX: &[&str] = &[
    "/run",
    "/sys",
    "/dev",
    "/proc",
    "/snap",
    "/var/lib/docker",
    "/tmp",
    "/var/tmp",
];

fn sections(output: &str) -> std::collections::HashMap<&str, Vec<&str>> {
    let mut map = std::collections::HashMap::new();
    let mut current: Option<&str> = None;
    for line in output.lines() {
        if let Some(name) = line.strip_prefix("@@") {
            current = Some(name.trim());
            map.entry(name.trim()).or_insert_with(Vec::new);
        } else if let Some(c) = current
            && let Some(v) = map.get_mut(c)
        {
            v.push(line);
        }
    }
    map
}

fn parse_cpu(line: &str) -> Option<CpuTimes> {
    let nums: Vec<u64> = line
        .strip_prefix("cpu ")?
        .split_whitespace()
        .filter_map(|x| x.parse().ok())
        .collect();
    if nums.len() < 4 {
        return None;
    }
    // user nice system idle iowait irq softirq steal (guest fields are already in user/nice)
    let total = nums.iter().take(8).sum();
    let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
    Some(CpuTimes { total, idle })
}

fn parse_disks(lines: &[&str]) -> Vec<Disk> {
    let mut seen_dev = std::collections::HashSet::new();
    let mut disks = Vec::new();
    for line in lines.iter().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 6 {
            continue;
        }
        let (dev, mount) = (f[0], f[5..].join(" "));
        if SKIP_FS.contains(&dev)
            || SKIP_MOUNT_PREFIX
                .iter()
                .any(|p| mount == *p || mount.starts_with(&format!("{p}/")))
            || !seen_dev.insert(dev.to_string())
        {
            continue;
        }
        let (Ok(size_kb), Ok(used_kb)) = (f[1].parse(), f[2].parse()) else {
            continue;
        };
        if size_kb == 0 {
            continue;
        }
        disks.push(Disk {
            mount,
            used_kb,
            size_kb,
        });
    }
    disks
}

/// `ID` and `ID_LIKE` from `/etc/os-release` lines, unquoted and lowercased.
pub fn os_release_ids<'a>(
    lines: impl IntoIterator<Item = &'a str>,
) -> (Option<String>, Vec<String>) {
    let unquote = |v: &str| {
        v.trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_lowercase()
    };
    let (mut id, mut like) = (None, Vec::new());
    for line in lines {
        if let Some(v) = line.strip_prefix("ID=") {
            id = Some(unquote(v)).filter(|v| !v.is_empty());
        } else if let Some(v) = line.strip_prefix("ID_LIKE=") {
            like = unquote(v).split_whitespace().map(str::to_string).collect();
        }
    }
    (id, like)
}

pub fn parse(output: &str) -> anyhow::Result<Snapshot> {
    let sec = sections(output);
    let get = |k: &str| sec.get(k).map(|v| v.as_slice()).unwrap_or(&[]);
    let cpu = get("stat")
        .first()
        .and_then(|l| parse_cpu(l))
        .ok_or_else(|| anyhow::anyhow!("no /proc/stat in output"))?;
    let mut snap = Snapshot {
        cpu,
        ..Default::default()
    };
    for line in get("meminfo") {
        let mut it = line.split_whitespace();
        let (Some(key), Some(val)) = (it.next(), it.next()) else {
            continue;
        };
        let v: u64 = val.parse().unwrap_or(0);
        match key {
            "MemTotal:" => snap.mem_total_kb = v,
            "MemAvailable:" => snap.mem_avail_kb = v,
            "SwapTotal:" => snap.swap_total_kb = v,
            "SwapFree:" => snap.swap_free_kb = v,
            _ => {}
        }
    }
    if let Some(l) = get("loadavg").first() {
        for (i, x) in l.split_whitespace().take(3).enumerate() {
            snap.load[i] = x.parse().unwrap_or(0.0);
        }
    }
    snap.uptime_secs = get("uptime")
        .first()
        .and_then(|l| l.split_whitespace().next())
        .and_then(|x| x.parse::<f64>().ok())
        .map(|x| x as u64)
        .unwrap_or(0);
    snap.disks = parse_disks(get("df"));
    snap.nproc = get("nproc")
        .first()
        .and_then(|l| l.trim().parse().ok())
        .unwrap_or(1);
    (snap.os_id, snap.os_like) = os_release_ids(get("os").iter().copied());
    snap.pi = get("os").iter().any(|l| l.trim() == "model=raspberrypi");
    snap.mac = get("mac")
        .iter()
        .map(|l| l.trim().to_lowercase())
        .find(|l| {
            // skip empty and locally administered (randomized / virtual) addresses
            l.len() == 17
                && l != "00:00:00:00:00:00"
                && l.get(..2)
                    .and_then(|o| u8::from_str_radix(o, 16).ok())
                    .is_some_and(|b| b & 0x02 == 0)
        });
    Ok(snap)
}

/// Busy CPU percentage between two samples; `None` until there are two distinct samples.
pub fn cpu_percent(prev: Option<&CpuTimes>, cur: &CpuTimes) -> Option<f32> {
    let prev = prev?;
    let dt = cur.total.checked_sub(prev.total)?;
    if dt == 0 {
        return None;
    }
    let di = cur.idle.saturating_sub(prev.idle).min(dt);
    Some((dt - di) as f32 * 100.0 / dt as f32)
}

pub fn human_kb(kb: u64) -> String {
    let units = ["K", "M", "G", "T", "P"];
    let mut v = kb as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{kb}K")
    } else if v < 10.0 {
        format!("{v:.1}{}", units[i])
    } else {
        format!("{:.0}{}", v, units[i])
    }
}

pub fn human_duration(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
    if d > 0 {
        format!("{d}d{h}h")
    } else if h > 0 {
        format!("{h}h{m}m")
    } else {
        format!("{m}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &str = include_str!("../tests/fixtures/metrics_sample.txt");

    #[test]
    fn parse_sample() {
        let s = parse(SAMPLE).unwrap();
        assert_eq!(
            s.cpu,
            CpuTimes {
                total: 10000,
                idle: 8500
            }
        );
        assert_eq!(s.mem_total_kb, 16_000_000);
        assert_eq!(s.mem_avail_kb, 10_000_000);
        assert_eq!(s.swap_total_kb, 8_000_000);
        assert_eq!(s.swap_free_kb, 6_000_000);
        assert!((s.load[0] - 0.84).abs() < 1e-6);
        assert_eq!(s.uptime_secs, 275_000);
        assert_eq!(s.nproc, 8);
        assert_eq!(s.mac.as_deref(), Some("b4:45:06:00:00:01"));
        assert_eq!(s.os_id.as_deref(), Some("debian"));
        assert!(s.os_like.is_empty());
        assert!(s.pi);
        let mounts: Vec<&str> = s.disks.iter().map(|d| d.mount.as_str()).collect();
        // pseudo filesystems dropped; /home is the same device as / (btrfs subvolume) so deduped
        assert_eq!(mounts, vec!["/", "/boot"]);
        assert_eq!(s.disks[0].used_kb, 200_000_000);
        assert_eq!(s.disks[0].size_kb, 500_000_000);
    }

    #[test]
    fn parse_without_mac_section_value() {
        let text = SAMPLE.replace("b4:45:06:00:00:01\n", "");
        assert_eq!(parse(&text).unwrap().mac, None);
    }

    #[test]
    fn parse_ignores_locally_administered_mac() {
        // randomized Wi-Fi / virtual MACs (bit 0x02 of the first octet) can't be woken
        let text = SAMPLE.replace("b4:45:06:00:00:01", "06:00:00:00:00:01");
        assert_eq!(parse(&text).unwrap().mac, None);
    }

    #[cfg(target_os = "linux")] // reads /proc and /sys
    #[test]
    fn snippet_prefers_physical_wired_mac() {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(SNIPPET)
            .output()
            .unwrap();
        let mac = parse(&String::from_utf8_lossy(&out.stdout)).unwrap().mac;
        if let Some(m) = mac {
            let iface = std::fs::read_dir("/sys/class/net")
                .unwrap()
                .flatten()
                .find(|e| {
                    std::fs::read_to_string(e.path().join("address"))
                        .map(|a| a.trim() == m)
                        .unwrap_or(false)
                })
                .expect("mac belongs to an interface");
            let p = iface.path();
            assert!(p.join("device").exists(), "physical");
            assert!(
                !p.join("wireless").exists() && !p.join("phy80211").exists(),
                "not wireless: {p:?}"
            );
        }
    }

    #[test]
    fn parse_survives_non_ascii_mac_line() {
        let text = SAMPLE.replace("b4:45:06:00:00:01", "aé:45:06:00:00:1"); // 17 bytes, byte 2 splits é
        assert_eq!(parse(&text).unwrap().mac, None);
    }

    #[test]
    fn parse_os_like_list_with_quotes() {
        let text = SAMPLE.replace(
            "ID=debian\nID_LIKE=\"\"\nmodel=raspberrypi\n",
            "ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\n",
        );
        let s = parse(&text).unwrap();
        assert_eq!(s.os_id.as_deref(), Some("rocky"));
        assert_eq!(s.os_like, vec!["rhel", "centos", "fedora"]);
        assert!(!s.pi);
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(parse("Permission denied\n").is_err());
    }

    #[test]
    fn cpu_percent_none_without_prev() {
        assert_eq!(cpu_percent(None, &CpuTimes { total: 10, idle: 5 }), None);
    }

    #[test]
    fn cpu_percent_none_without_delta() {
        let t = CpuTimes { total: 10, idle: 5 };
        assert_eq!(cpu_percent(Some(&t), &t), None);
    }

    #[test]
    fn cpu_percent_half() {
        let p = cpu_percent(
            Some(&CpuTimes {
                total: 100,
                idle: 50,
            }),
            &CpuTimes {
                total: 200,
                idle: 100,
            },
        );
        assert_eq!(p, Some(50.0));
    }

    #[test]
    fn human_kb_cases() {
        assert_eq!(human_kb(512), "512K");
        assert_eq!(human_kb(6_396_000), "6.1G");
        assert_eq!(human_kb(500_000_000), "477G");
        assert_eq!(human_kb(2048), "2.0M");
    }

    #[test]
    fn human_duration_cases() {
        assert_eq!(human_duration(42 * 60 + 5), "42m");
        assert_eq!(human_duration(5 * 3600 + 12 * 60), "5h12m");
        assert_eq!(human_duration(3 * 86400 + 4 * 3600 + 59), "3d4h");
        assert_eq!(human_duration(20), "0m");
    }

    #[cfg(target_os = "linux")] // reads /proc and /sys
    #[test]
    fn snippet_output_parses_locally() {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(SNIPPET)
            .output()
            .unwrap();
        let s = parse(&String::from_utf8_lossy(&out.stdout)).unwrap();
        assert!(s.nproc > 0);
        assert!(s.mem_total_kb > 0);
        assert!(s.disks.iter().any(|d| d.mount == "/"));
    }
}
