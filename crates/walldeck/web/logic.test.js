// Run: node --test crates/walldeck/web/
"use strict";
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
  assert.deepEqual(WD.summary(null, NOW, false), { level: "unknown", text: "Connecting to walldeck…" });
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
    message: "msg 1", count: "×36", when: "2 min ago, first 40 min ago" });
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
  assert.equal(full.areas, '"servers errors" "servers sports" "github news"');
  assert.equal(full.columns, "1.7fr 1fr");
  assert.equal(WD.layout(["servers", "news"]).areas, '"servers" "news"');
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
