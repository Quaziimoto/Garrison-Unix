// Run: node --test crates/garrix/web/
"use strict";
process.env.TZ = "America/New_York"; // the wall's timezone; makes day names stable
const test = require("node:test");
const assert = require("node:assert/strict");
const WD = require("./logic.js");

const NOW = 1_800_000_000;

function src(lastOk, interval = 20, err = null) {
  return { interval_secs: interval, last_ok: lastOk, last_attempt: lastOk, last_error: err };
}

function host(name, status, extra = {}) {
  return { name, address: name, status, reason: null, checks: [], metrics: null,
    failed_rounds: 0, down_since: null, cpu_history: [], ...extra };
}

function state(hosts, sources = {}) {
  const s = { hosts, sources: {}, down_after: 3,
    thresholds: { disk_warn_pct: 85, mem_warn_pct: 90, cpu_warn_pct: 95 } };
  for (const h of hosts) s.sources[`checks:${h.name}`] = src(NOW - 5);
  Object.assign(s.sources, sources);
  return s;
}

const metrics = (o = {}) => ({ cpu_pct: 12, mem_pct: 40, load1: 0.2, nproc: 4,
  uptime_secs: 3 * 86400 + 4 * 3600, disks: [{ mount: "/", used_pct: 50, size_kb: 1 }], os_id: "rhel", ...o });

test("fmtAgo", () => {
  assert.equal(WD.fmtAgo(3.4), "3 s ago");
  assert.equal(WD.fmtAgo(125), "2 min ago");
  assert.equal(WD.fmtAgo(7500), "2 h 5 min ago");
  assert.equal(WD.fmtAgo(3 * 86400), "3 days ago");
  assert.equal(WD.fmtAgo(null), "never");
  assert.equal(WD.fmtAgo(-4), "0 s ago");
});

test("fmtDuration and uptime", () => {
  assert.equal(WD.fmtDuration(45), "45 s");
  assert.equal(WD.fmtDuration(17 * 60 + 5), "17 min");
  assert.equal(WD.fmtDuration(3 * 3600 + 4 * 60), "3 h 4 min");
  assert.equal(WD.fmtDuration(2 * 86400 + 3600), "2 d 1 h");
  assert.equal(WD.fmtUptime(3 * 86400 + 4 * 3600), "3d 4h");
  assert.equal(WD.fmtUptime(5 * 3600 + 7 * 60), "5h 7m");
});

test("fmtMs", () => {
  assert.equal(WD.fmtMs(0.02), "<0.1 ms");
  assert.equal(WD.fmtMs(0.43), "0.4 ms");
  assert.equal(WD.fmtMs(23.6), "24 ms");
});

test("staleness is past twice the interval", () => {
  assert.equal(WD.isStale(src(NOW - 40, 20), NOW), false);
  assert.equal(WD.isStale(src(NOW - 41, 20), NOW), true);
  assert.equal(WD.isStale(src(null), NOW), true);
  assert.equal(WD.isStale(undefined, NOW), true);
});

test("summary: calm, warn, down, stale, offline", () => {
  assert.deepEqual(WD.summary(null, NOW, false), { level: "unknown", text: "Connecting to Garrix…" });
  assert.equal(WD.summary(state([host("a", "ok")]), NOW, true).text, "All systems normal");
  assert.equal(WD.summary(state([host("a", "ok"), host("b", "warn")]), NOW, true).text, "1 warning");
  const mixed = state([host("a", "down"), host("b", "warn"), host("c", "warn"), host("d", "ok")],
    { "checks:d": src(NOW - 600) });
  assert.deepEqual(WD.summary(mixed, NOW, true), { level: "down", text: "1 down · 2 warnings · 1 stale" });
  assert.deepEqual(WD.summary(state([host("a", "ok")], { "checks:a": src(NOW - 600) }), NOW, true),
    { level: "warn", text: "1 stale" }, "stale never reads as healthy");
  assert.equal(WD.summary(state([host("a", "ok")]), NOW, false).level, "stale");
  assert.equal(WD.summary(state([]), NOW, true).text, "No hosts configured");
});

test("tile density", () => {
  assert.equal(WD.tileDensity(4, 2, false), "");
  assert.equal(WD.tileDensity(5, 2, false), "dense");
  assert.equal(WD.tileDensity(12, 3, false), "dense tight");
  assert.equal(WD.tileDensity(4, 2, true), "dense", "GitHub underneath costs a row");
  assert.equal(WD.tileDensity(5, 2, true), "dense tight");
});

test("grid columns", () => {
  assert.deepEqual([1, 2, 4, 5, 9, 10, 12, 13].map((n) => WD.gridColumns(n)), [1, 2, 2, 3, 3, 4, 4, 5]);
  assert.deepEqual([1, 2, 5, 6, 7, 12, 13].map((n) => WD.gridColumns(n, true)), [1, 2, 2, 2, 3, 3, 4]);
});

function group(id, extra = {}) {
  return { id, host: "rhel", source: "php-fpm.service", level: "error", template: "t",
    message: `msg ${id}`, samples: [], count: 1, first_seen: NOW - 600, last_seen: NOW - 30,
    state: "new", acked_at: null, ...extra };
}

test("summary counts new errors and turns amber", () => {
  const s = state([host("a", "ok")]);
  s.errors = { active: [group(1)], active_count: 3 };
  assert.deepEqual(WD.summary(s, NOW, true), { level: "warn", text: "3 new errors" });
  s.hosts[0].status = "down";
  assert.equal(WD.summary(s, NOW, true).text, "1 down · 3 new errors");
});

test("errors panel rows, more and journal footer", () => {
  const s = state([], { "errors:local": src(NOW - 5, 30), "errors:remote": src(NOW - 5, 30) });
  const groups = Array.from({ length: 8 }, (_, i) => group(i + 1));
  groups[0] = group(1, { count: 36, source: "checkin:nightly-backup", last_seen: NOW - 120, first_seen: NOW - 2400 });
  s.errors = { active: groups, active_count: 11 };
  const m = WD.errorsModel(s, NOW);
  assert.equal(m.rows.length, WD.MAX_ERROR_ROWS);
  assert.equal(m.more, 11 - WD.MAX_ERROR_ROWS);
  assert.deepEqual(m.rows[0], { id: 1, level: "error", where: "rhel · check-in nightly-backup",
    message: "msg 1", count: "×36", lastSeen: "2 min ago", when: "2 min ago, first 40 min ago" });
  assert.equal(m.rows[1].count, "");
  assert.equal(m.rows[1].when, "30 s ago");
  assert.deepEqual(m.footer, { warn: false, text: "Watching local and remote journals" });
  assert.equal(m.stale, false);
});

test("errors panel: broken journal is amber, all broken is stale", () => {
  const s = state([], { "errors:remote": src(null, 30, "/var/log/journal/remote does not exist") });
  s.errors = { active: [], active_count: 0 };
  const m = WD.errorsModel(s, NOW);
  assert.deepEqual(m.footer, { warn: true, text: "remote journal: /var/log/journal/remote does not exist" });
  assert.equal(m.stale, true);
  const off = WD.errorsModel(state([]), NOW);
  assert.equal(off.footer.text, "Journal reading off · ingest and check-ins only");
  assert.equal(off.stale, false);
});

test("freshIds: nothing on first load, then only new ids", () => {
  const rows = [{ id: 1 }, { id: 2 }];
  assert.deepEqual([...WD.freshIds(null, rows)], []);
  assert.deepEqual([...WD.freshIds(new Set([1]), rows)], [2]);
});

test("layout zones", () => {
  assert.equal(WD.layout(["servers", "errors"]).areas, '"servers errors"');
  assert.equal(WD.layout(["servers"]).areas, '"servers"');
  const full = WD.layout(["servers", "errors", "sports", "github", "news"]);
  assert.equal(full.areas, '"servers errors sports" "servers github news"', "all five: three columns");
  assert.equal(full.columns, "43fr 28.5fr 28.5fr");
  assert.equal(full.rows, "fit-content(60%) 1fr");
  assert.equal(full.threeColumns, true);
  assert.equal(WD.layout(["servers", "errors", "sports"]).threeColumns, false);
  assert.deepEqual(full.shown.sort(), ["errors", "github", "news", "servers", "sports"]);
  assert.equal(WD.layout(["servers", "sports", "github", "news"]).areas, '"servers github sports" "servers github news"');
  assert.equal(WD.layout(["servers", "news"]).areas, '"servers" "news"');
  assert.equal(WD.layout(["servers", "errors", "news"]).areas, '"servers errors" "news errors"', "news alone goes under servers too");
  assert.equal(WD.layout(["servers", "github", "news"]).areas, '"servers servers" "github news"');
  assert.equal(WD.layout(["news", "sports"]).areas, '"sports" "news"');
  assert.deepEqual(WD.layout([]).shown, []);
});

test("tile: calm host", () => {
  const h = host("a", "ok", { metrics: metrics(), checks: [{ name: "ping", ok: true, latency_ms: 0.43 }] });
  const s = state([h], { "metrics:a": src(NOW - 2, 30) });
  const m = WD.tileModel(h, s, NOW);
  assert.equal(m.word, "OK");
  assert.equal(m.reason, null);
  assert.deepEqual(m.meters.map((x) => [x.label, x.level]), [["CPU", "normal"], ["RAM", "normal"], ["Disk", "normal"]]);
  assert.equal(m.footer, "ping 0.4 ms · up 3d 4h · 2 s ago");
});

test("tile: fullest disk shown and over threshold is warn", () => {
  const h = host("a", "warn", { reason: "disk /srv at 91%",
    metrics: metrics({ disks: [{ mount: "/", used_pct: 40, size_kb: 1 }, { mount: "/srv", used_pct: 91, size_kb: 1 }] }) });
  const m = WD.tileModel(h, state([h]), NOW);
  assert.equal(m.reason, "disk /srv at 91%");
  assert.deepEqual(m.meters.at(-1), { label: "Disk /srv", pct: 91, level: "warn" });
});

test("tile: down host", () => {
  const h = host("nas", "down", { down_since: NOW - 17 * 60, reason: "unreachable: No route to host", failed_rounds: 3 });
  const m = WD.tileModel(h, state([h]), NOW);
  assert.equal(m.reason, "Down for 17 min");
  assert.equal(m.note, "No route to host");
  assert.deepEqual(m.meters, []);
});

test("tile: not answering yet but not down", () => {
  const h = host("a", "warn", { failed_rounds: 1, reason: "ping failing" });
  assert.equal(WD.tileModel(h, state([h]), NOW).reason, "Not answering (1 of 3 before down)");
});

test("tile: stale checks say since when", () => {
  const h = host("a", "ok", { metrics: metrics() });
  const s = state([h], { "checks:a": src(NOW - 600) });
  const m = WD.tileModel(h, s, NOW);
  assert.equal(m.stale, true);
  assert.match(m.footer, /^No data since \d{1,2}:\d\d/);
});

test("tile: SSH stats failing", () => {
  const h = host("a", "ok");
  const s = state([h], { "metrics:a": src(null, 30, "SSH key not accepted") });
  assert.equal(WD.tileModel(h, s, NOW).note, "Stats unavailable: SSH key not accepted");
});

test("banner lists down hosts, longest first", () => {
  const s = state([host("a", "down", { down_since: NOW - 60 }), host("b", "ok"), host("c", "down", { down_since: NOW - 3600 })]);
  assert.deepEqual(WD.banner(s, NOW), [
    { name: "c", text: "down for 1 h 0 min" },
    { name: "a", text: "down for 1 min" },
  ]);
});

test("sparkPath", () => {
  assert.equal(WD.sparkPath([0, 100], 10, 20), "M0.0 20.0 L10.0 0.0");
  assert.equal(WD.sparkPath([5], 10, 20), "");
});

// --- sports ---------------------------------------------------------------
// 2026-12-01 20:00 New York (Tuesday) = 2026-12-02T01:00Z
const TUE_8PM = Date.UTC(2026, 11, 2, 1, 0) / 1000;

function sideOf(short, ours, score = null, winner = null) {
  return { name: short, short, logo: null, score, winner, ours };
}
function g(start, state, extra = {}) {
  return { id: "x" + start, competition: "NFL", start, time_known: true, state, detail: null,
    home: sideOf("CLE", true), away: sideOf("CIN", false), ...extra };
}

test("fmtWhen and countdown in the wall's timezone", () => {
  assert.equal(WD.fmtWhen(TUE_8PM + 3600, TUE_8PM, true), "Today 9:00 PM");
  assert.equal(WD.fmtWhen(TUE_8PM + 17 * 3600, TUE_8PM, true), "Tomorrow 1:00 PM");
  assert.equal(WD.fmtWhen(TUE_8PM + 4 * 86400 + 17 * 3600, TUE_8PM, true), "Sun 1:00 PM");
  assert.equal(WD.fmtWhen(TUE_8PM + 13 * 86400, TUE_8PM, true), "Dec 14 8:00 PM");
  assert.equal(WD.fmtWhen(TUE_8PM + 114 * 86400, TUE_8PM, false), "Mar 25");
  WD.setClock("24h");
  assert.equal(WD.fmtWhen(TUE_8PM + 17 * 3600, TUE_8PM, true), "Tomorrow 13:00");
  assert.equal(WD.fmtClock(TUE_8PM), "20:00");
  WD.setClock("12h");
  assert.equal(WD.fmtClock(TUE_8PM), "8:00 PM");
  assert.equal(WD.countdown(TUE_8PM + 45 * 60, TUE_8PM), "in 45 min");
  assert.equal(WD.countdown(TUE_8PM + 3 * 3600 + 720, TUE_8PM), "in 3 h 12 min");
  assert.equal(WD.countdown(TUE_8PM + 4 * 86400, TUE_8PM), "in 4 days");
  assert.equal(WD.countdown(TUE_8PM - 5, TUE_8PM), "starting");
});

test("team lines: live, won, lost, next away, off, nothing", () => {
  const now = TUE_8PM;
  const live = { name: "Cavs", short: "CLE", current: g(now - 100, "live", { detail: "Q3 - 4:12",
    home: sideOf("CLE", true, "88"), away: sideOf("IND", false, "81") }) };
  assert.deepEqual(
    (({ kind, text, sub }) => ({ kind, text, sub }))(WD.teamLine(live, now)),
    { kind: "live", text: "88–81 vs IND", sub: "Q3 - 4:12" });
  const won = { name: "Spurs", current: g(now - 4 * 3600, "final", {
    home: sideOf("TOT", true, "2", true), away: sideOf("FUL", false, "1", false) }) };
  assert.equal(WD.teamLine(won, now).text, "W 2–1 vs FUL");
  const lost = { name: "Cavs", current: g(now - 4 * 3600, "final", {
    home: sideOf("MIA", false, "124", true), away: sideOf("CLE", true, "119", false) }) };
  assert.equal(WD.teamLine(lost, now).text, "L 119–124 @ MIA");
  assert.equal(WD.teamLine(lost, now).kind, "lost");
  const away = { name: "Guardians", next: g(now + 114 * 86400, "scheduled", { time_known: false,
    home: sideOf("CHC", false), away: sideOf("CLE", true) }) };
  assert.deepEqual([WD.teamLine(away, now).text, WD.teamLine(away, now).sub], ["@ CHC", "Mar 25"]);
  const off = { name: "Browns", next: g(now + 86400, "off", { detail: "Postponed" }) };
  assert.deepEqual([WD.teamLine(off, now).kind, WD.teamLine(off, now).sub], ["off", "Postponed"]);
  assert.equal(WD.teamLine({ ...live, label: "Cavs" }, now).name, "Cavs", "label wins on the wall");
  const none = { name: "Spirit", note: "Needs a free PandaScore token (PANDASCORE_TOKEN)" };
  assert.equal(WD.teamLine(none, now).text, "Needs a free PandaScore token (PANDASCORE_TOKEN)");
});

test("featured: live beats soonest upcoming; nothing when empty", () => {
  const now = TUE_8PM;
  const a = { name: "A", next: g(now + 3 * 3600, "scheduled") };
  const b = { name: "B", next: g(now + 3600, "scheduled") };
  assert.equal(WD.featured([a, b], now).team.name, "B");
  const c = { name: "C", current: g(now - 60, "live") };
  assert.equal(WD.featured([a, b, c], now).kind, "live");
  assert.equal(WD.featured([{ name: "D", note: "x" }], now), null);
});

test("sportsModel card and broken sources", () => {
  const now = TUE_8PM;
  const s = { sources: { "sports:A": { interval_secs: 3600, last_ok: now - 9000, last_error: "api.example answered HTTP 500" } },
    sports: [{ name: "A", short: "CLE", next: g(now + 3600, "scheduled", { detail: "Bo3" }) }] };
  const m = WD.sportsModel(s, now);
  assert.equal(m.card.kind, "next");
  assert.equal(m.card.when, "Today 9:00 PM");
  assert.equal(m.card.countdown, "in 1 h");
  assert.equal(m.card.detail, "Bo3");
  assert.deepEqual(m.broken, ["A"]);
  assert.equal(m.rows.length, 1);
});

// --- github ---------------------------------------------------------------
function ghState(repos, extra = {}) {
  return { sources: {}, hosts: [], github: { repos, review_requested: null, mine: null, note: null, ...extra } };
}
function wf(name, state, title, minAgo) {
  return { name, state, title, run_number: 1, url: "u", updated_at: NOW - minAgo * 60 };
}

test("github rows: failing first, names the workflow and commit, passing stays quiet", () => {
  const s = ghState([
    { repo: "you/garrix", branch: "main", state: "passing", workflows: [wf("CI", "passing", "x", 52)], error: null },
    { repo: "you/labdeck", branch: "main", state: "failing", workflows: [wf("CI", "failing", "Retry WoL", 14), wf("Release", "passing", "v0.3", 4000)], error: null },
    { repo: "you/private", branch: "", state: null, workflows: [], error: "not found (private? add GITHUB_TOKEN)" },
    { repo: "you/new", branch: "main", state: "none", workflows: [], error: null },
  ]);
  const m = WD.githubModel(s, NOW);
  assert.deepEqual(m.rows.map((r) => [r.repo, r.state, r.word, r.detail, r.when]), [
    ["labdeck", "failing", "CI failing", "Retry WoL", "14 min ago"],
    ["garrix", "passing", "passing", "", "52 min ago"],
    ["private", "error", "can't check", "not found (private? add GITHUB_TOKEN)", ""],
    ["new", "none", "no runs yet", "", ""],
  ]);
  assert.equal(m.failing, 1);
});

test("github PR lines", () => {
  const s = ghState([], {
    review_requested: { count: 2, oldest: { title: "Resume cursor", repo: "you/garrix", number: 12, url: "u", created_at: NOW - 3 * 86400 } },
    mine: { count: 1, oldest: null },
  });
  assert.deepEqual(WD.githubModel(s, NOW).prs, [
    { kind: "review", text: "2 reviews waiting on you · 1 of yours open · oldest waiting 3 days: Resume cursor (garrix #12)" },
  ]);
  const none = ghState([], { review_requested: { count: 0, oldest: null }, mine: { count: 0, oldest: null } });
  assert.deepEqual(WD.githubModel(none, NOW).prs, [{ kind: "calm", text: "No reviews waiting on you" }]);
  assert.deepEqual(WD.githubModel(ghState([]), NOW).prs, [], "no token: no PR lines");
  const noItem = ghState([], { review_requested: { count: 3, oldest: null } });
  assert.equal(WD.githubModel(noItem, NOW).prs[0].text, "3 reviews waiting on you");
});

test("failing CI turns the top line amber", () => {
  const s = state([host("a", "ok")]);
  s.github = { repos: [{ repo: "you/x", state: "failing", workflows: [], error: null }] };
  assert.deepEqual(WD.summary(s, NOW, true), { level: "warn", text: "1 CI failing" });
});

// --- news -----------------------------------------------------------------
function headline(i, extra = {}) {
  return { title: `Story ${i}`, link: "u", source: "Phoronix", topic: "linux", published: NOW - i * 600, also: [], ...extra };
}

test("news pages turn with the clock and wrap around", () => {
  const s = { sources: {}, news: { headlines: Array.from({ length: 10 }, (_, i) => headline(i)), rotate_seconds: 10, failing: [] } };
  const at = (t) => WD.newsModel(s, t, 4);
  const base = Math.floor(NOW / 30) * 30; // a time where page 0 starts
  assert.deepEqual([at(base).page, at(base + 10).page, at(base + 20).page], [0, 1, 2]);
  assert.equal(at(base).pages, 3);
  assert.deepEqual(at(base + 20).items.map((h) => h.title), ["Story 8", "Story 9"], "last page is short");
  assert.equal(at(base + 30).page, 0, "wraps");
  const first = at(base).items[0];
  assert.deepEqual([first.label, first.source, first.ago], ["Linux", "Phoronix", "0 s ago"]);
});

test("news: shared stories and failing feeds", () => {
  const s = { sources: {}, news: { headlines: [headline(1, { also: ["LWN", "HN"] })], rotate_seconds: 12, failing: [["Krebs", "HTTP 503"]] } };
  const m = WD.newsModel(s, NOW, 4);
  assert.equal(m.items[0].source, "Phoronix +2");
  assert.deepEqual(m.note, { warn: true, text: "Not updating: Krebs" });
  const empty = WD.newsModel({ sources: {} }, NOW, 4);
  assert.deepEqual([empty.items, empty.pages], [[], 1]);
});

// --- phase 8: burn-in, nightly reload, housekeeping --------------------------
test("pixel shift walks a small circle, one step per 10 minutes", () => {
  const base = Math.floor(NOW / 4800) * 4800; // start of an 8-step cycle
  const pts = Array.from({ length: 8 }, (_, i) => WD.pixelShift(base + i * 600, true));
  assert.deepEqual(pts[0], [4, 0]);
  assert.deepEqual(pts[2], [0, 4]);
  assert.equal(new Set(pts.map(String)).size, 8, "eight different spots");
  assert.ok(pts.every(([x, y]) => Math.abs(x) <= 4 && Math.abs(y) <= 4));
  assert.deepEqual(WD.pixelShift(base + 599, true), pts[0], "still within the 10 minutes");
  assert.deepEqual(WD.pixelShift(base, false), [0, 0]);
});

test("reload once, just after 04:30 local", () => {
  const at = (d, h, m) => new Date(2026, 11, d, h, m).getTime();
  assert.equal(WD.reloadDue(at(1, 20, 0), at(2, 4, 29)), false);
  assert.equal(WD.reloadDue(at(1, 20, 0), at(2, 4, 31)), true);
  assert.equal(WD.reloadDue(at(2, 4, 31), at(2, 9, 0)), false, "loaded after today's reload time");
  assert.equal(WD.reloadDue(at(2, 4, 31), at(3, 4, 30)), true, "next night");
});

test("housekeeping line only when something failed", () => {
  assert.equal(WD.housekeeping({ sources: { deadman: { last_error: null }, backup: { last_error: null } } }), null);
  assert.equal(WD.housekeeping({ sources: {} }), null);
  assert.equal(WD.housekeeping({ sources: { backup: { last_error: "can't create /mnt/nas" } } }), "Backup failed: can't create /mnt/nas");
});

const careState = (c) => ({ caretaker: c });
const careBase = { enabled: true, model_ok: null, investigating: null, waiting: [], recent: [], quiet_24h: 0, daily: null };

test("caretakerModel hides when disabled", () => {
  assert.equal(WD.caretakerModel(careState({ ...careBase, enabled: false }), 1000).show, false);
  assert.equal(WD.caretakerModel({}, 1000).show, false);
  const st = { display: { panels: ["servers", "caretaker"] }, caretaker: { ...careBase, enabled: false } };
  assert.deepEqual(WD.visiblePanels(st), ["servers"]);
  st.caretaker.enabled = true;
  assert.deepEqual(WD.visiblePanels(st), ["servers", "caretaker"]);
});

test("caretakerModel lists waiting first and counts quiet ones", () => {
  const w = { id: 1, host: "nas", outcome: "recommend", at: 940, line: "nas: suggestion — nginx keeps failing" };
  const n = { id: 2, host: "pi", outcome: "needs_you", at: 900, line: "pi: needs you — disk" };
  const m = WD.caretakerModel(careState({ ...careBase, waiting: [w], recent: [w, n], quiet_24h: 5, daily: "Yesterday: calm" }), 1000);
  assert.equal(m.show, true);
  assert.deepEqual(m.waiting.map((r) => [r.id, r.tag, r.when, r.line]), [[1, "suggestion", WD.fmtAgo(60), "nginx keeps failing"]]);
  assert.deepEqual(m.recent.map((r) => [r.id, r.tag, r.when]), [[2, "needs you", WD.fmtAgo(100)]]);
  assert.equal(m.quiet, "5 routine checks, nothing to do");
  assert.equal(m.daily, "Yesterday: calm");
  assert.equal(WD.caretakerModel(careState({ ...careBase, quiet_24h: 0 }), 1000).quiet, "");
  assert.equal(WD.caretakerModel(careState({ ...careBase, quiet_24h: 1 }), 1000).quiet, "1 routine check, nothing to do");
});

test("caretakerModel tags fixed rows and diagnosisOf strips the prefix", () => {
  const f = { id: 3, host: "h", outcome: "fixed", at: 900, line: "h: fixed — restarted nginx" };
  const m = WD.caretakerModel(careState({ ...careBase, recent: [f] }), 1000);
  assert.deepEqual(m.recent.map((r) => [r.id, r.tag, r.line]), [[3, "fixed", "restarted nginx"]]);
});

test("caretakerModel says model offline", () => {
  assert.equal(WD.caretakerModel(careState({ ...careBase, model_ok: false }), 1000).offline, true);
  assert.equal(WD.caretakerModel(careState({ ...careBase, model_ok: null }), 1000).offline, false);
  assert.equal(WD.caretakerModel(careState({ ...careBase, model_ok: true }), 1000).offline, false);
  assert.equal(WD.caretakerModel(careState({ ...careBase, investigating: "nas" }), 1000).investigating, "nas");
  assert.equal(WD.caretakerModel(careState({ ...careBase, investigating: "nas" }), 1000).checking, false);
  assert.equal(WD.caretakerModel(careState({ ...careBase, investigating: "nas", checking: true }), 1000).checking, true);
});

test("layout with caretaker", () => {
  assert.equal(WD.layout(["servers", "errors", "caretaker"]).areas, '"servers errors" "servers caretaker"');
  assert.equal(WD.layout(["servers", "errors", "caretaker", "sports", "github", "news"]).areas,
    '"servers errors sports" "servers caretaker sports" "servers github news"');
  assert.equal(WD.layout(["servers", "caretaker"]).areas, '"servers caretaker"');
  const l = WD.layout(["servers", "errors", "caretaker", "sports", "github", "news"]);
  assert.equal(l.rows.split(" ").length >= 3, true);
  assert.deepEqual([...l.shown].sort(), ["caretaker", "errors", "github", "news", "servers", "sports"]);
});

test("layout flags the caretaker under errors only when they stack", () => {
  assert.equal(WD.layout(["servers", "errors", "caretaker"]).caretakerUnderErrors, true);
  assert.equal(WD.layout(["servers", "errors", "caretaker", "sports", "github", "news"]).caretakerUnderErrors, true);
  assert.equal(WD.layout(["servers", "errors", "caretaker", "github"]).caretakerUnderErrors, true);
  assert.equal(WD.layout(["servers", "caretaker"]).caretakerUnderErrors, false);
  assert.equal(WD.layout(["servers", "errors"]).caretakerUnderErrors, false);
  assert.equal(WD.layout(["errors", "caretaker"]).caretakerUnderErrors, false);
  assert.equal(WD.layout([]).caretakerUnderErrors, false);
});

test("errorRowsFor uses the compact count beside sports or the caretaker", () => {
  const st = { sports: [] };
  assert.deepEqual(WD.errorRowsFor(WD.layout(["servers", "errors"]), st), { compact: false, rows: WD.MAX_ERROR_ROWS });
  assert.deepEqual(WD.errorRowsFor(WD.layout(["servers", "errors", "caretaker"]), st), { compact: true, rows: 2 });
  const big = WD.layout(["servers", "errors", "caretaker", "sports", "github", "news"]);
  assert.deepEqual(WD.errorRowsFor(big, st), { compact: true, rows: 2 });
  assert.deepEqual(WD.errorRowsFor(WD.layout(["servers", "errors", "sports"]), { sports: [{}] }), { compact: true, rows: 2 });
});

test("caretakerModel respects maxRows, waiting first", () => {
  const mk = (id, outcome, at) => ({ id, host: "h", outcome, at, line: `h: x ${id}` });
  const c = { ...careBase, waiting: [mk(1, "needs_you", 990), mk(2, "recommend", 980), mk(3, "recommend", 970)], recent: [mk(4, "recommend", 900), mk(5, "recommend", 800)] };
  let m = WD.caretakerModel(careState(c), 1000, 2);
  assert.deepEqual([m.waiting.map((r) => r.id), m.recent.map((r) => r.id), m.more], [[1, 2], [], 1]);
  // only waiting items count as more: handled ones that don't fit are just older news
  m = WD.caretakerModel(careState({ ...c, waiting: [c.waiting[0]] }), 1000, 2);
  assert.deepEqual([m.waiting.map((r) => r.id), m.recent.map((r) => r.id), m.more], [[1], [4], 0]);
  assert.equal(WD.caretakerModel(careState(c), 1000).more, 0);
});

test("caretakerModel counts waiting items the server didn't send", () => {
  const mk = (id) => ({ id, host: "h", outcome: "needs_you", at: 990, line: `h: x ${id}` });
  const c = { ...careBase, waiting: [1, 2, 3, 4, 5].map(mk), waiting_total: 30 };
  assert.equal(WD.caretakerModel(careState(c), 1000).more, 25);
  assert.equal(WD.caretakerModel(careState(c), 1000, 2).more, 28);
});

test("caretakerModel shows only the diagnosis part of the recap line", () => {
  const i = { id: 1, host: "nas", outcome: "recommend", at: 900, line: "nas: suggestion — nginx keeps failing on a bad config" };
  assert.equal(WD.caretakerModel(careState({ ...careBase, waiting: [i] }), 1000).waiting[0].line, "nginx keeps failing on a bad config");
  const odd = { ...i, line: "something else entirely" };
  assert.equal(WD.caretakerModel(careState({ ...careBase, waiting: [odd] }), 1000).waiting[0].line, "something else entirely");
});

test("caretakerView folds the extras into the aside and one footer when stacked", () => {
  const m = { investigating: null, offline: true, more: 3, quiet: "5 routine checks, nothing to do", daily: "Last 24 h: calm" };
  const v = WD.caretakerView(m, true);
  assert.equal(v.compact, true);
  assert.deepEqual(v.aside, { text: "model offline · +3 more waiting", warn: true });
  assert.deepEqual(v.footers, ["5 routine checks, nothing to do · Last 24 h: calm"]);
  const w = WD.caretakerView(m, false);
  assert.deepEqual(w.aside, { text: "model offline", warn: true });
  assert.deepEqual(w.footers, [m.quiet, m.daily]);
  assert.deepEqual(WD.caretakerView({ ...m, investigating: "nas", more: 0, quiet: "", daily: null }, true),
    { compact: true, aside: { text: "looking at nas…", warn: false }, footers: [] });
  assert.deepEqual(WD.caretakerView({ ...m, investigating: "nas", checking: true, more: 0, quiet: "", daily: null }, true).aside,
    { text: "checking nas…", warn: false });
});
