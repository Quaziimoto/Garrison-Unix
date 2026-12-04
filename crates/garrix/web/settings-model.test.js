// Run: node --test crates/garrix/web/*.test.js
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const SM = require("./settings-model.js");

test("parsePorts keeps good ports and reports the rest", () => {
  assert.deepEqual(SM.parsePorts("22, 443 80"), { ports: [22, 443, 80], bad: [] });
  assert.deepEqual(SM.parsePorts("22, ssh, 70000, 0"), { ports: [22], bad: ["ssh", "70000", "0"] });
  assert.deepEqual(SM.parsePorts(""), { ports: [], bad: [] });
});

test("splitList", () => {
  assert.deepEqual(SM.splitList(" https://a/ \n\nhttps://b/,https://c/ "), ["https://a/", "https://b/", "https://c/"]);
});

test("move stays in bounds and never mutates", () => {
  const a = ["x", "y", "z"];
  assert.deepEqual(SM.move(a, 0, 1), ["y", "x", "z"]);
  assert.deepEqual(SM.move(a, 0, -1), ["x", "y", "z"]);
  assert.deepEqual(SM.move(a, 2, 1), ["x", "y", "z"]);
  assert.deepEqual(a, ["x", "y", "z"]);
});

test("panel rows: shown in order, then hidden; back again", () => {
  const rows = SM.panelRows(["sports", "servers"], ["servers", "errors", "sports", "github", "news"]);
  assert.deepEqual(rows.map((r) => `${r.name}:${r.on}`), ["sports:true", "servers:true", "errors:false", "github:false", "news:false"]);
  rows[2].on = true;
  assert.deepEqual(SM.panelsFromRows(rows), ["sports", "servers", "errors"]);
});

test("cleanHost: empty optional fields are left out so defaults apply", () => {
  assert.deepEqual(
    SM.cleanHost({ name: " rhel ", address: "", ssh_user: " ", ssh_port: "", metrics: "ssh", ping: true, tcp: "22, 443", http: "https://rhel.lan/\n" }),
    { name: "rhel", metrics: "ssh", ping: true, tcp: [22, 443], http: ["https://rhel.lan/"] });
  assert.deepEqual(
    SM.cleanHost({ name: "pi", address: "192.168.1.5", ssh_user: "you", ssh_port: "2222", metrics: "local", ping: false, tcp: [], http: [] }),
    { name: "pi", metrics: "local", ping: false, tcp: [], http: [], address: "192.168.1.5", ssh_user: "you", ssh_port: 2222 });
});

test("cleanHost keeps outpost only when it is on", () => {
  const on = SM.cleanHost({ name: "rhel", metrics: "ssh", ping: true, tcp: [22], http: [], outpost: true });
  assert.equal(on.outpost, true);
  const off = SM.cleanHost({ name: "nas", metrics: "ssh", ping: true, tcp: [22], http: [] });
  assert.equal("outpost" in off, false);
  const offExplicit = SM.cleanHost({ name: "nas", metrics: "ssh", ping: true, tcp: [22], http: [], outpost: false });
  assert.equal("outpost" in offExplicit, false);
});

test("newHost picks a free name", () => {
  assert.equal(SM.newHost([{ name: "server-2" }]).name, "server-3");
  assert.equal(SM.newHost([]).name, "server-1");
});

test("quickProblems catches the obvious", () => {
  const cfg = {
    display: { panels: [] },
    host: [{ name: "a" }, { name: "a" }, { name: "" }],
    checkin: [],
    sports: { team: [{ name: "Browns", provider: "espn", id: "cle", leagues: [] }, { name: "Spirit", provider: "pandascore", id: " " }] },
  };
  assert.deepEqual(SM.quickProblems(cfg), [
    'Two servers are called "a".',
    "A server has no name.",
    '"Browns" needs at least one league.',
    '"Spirit" needs a team id.',
    "Turn on at least one panel, or the wall will be empty.",
  ]);
});

test("quickProblems checks GitHub repo names", () => {
  const cfg = { display: { panels: ["servers"] }, host: [], checkin: [], sports: { team: [] },
    github: { repo: [{ name: "me/garrix" }, { name: "garrix" }, { name: "me/garrix" }] } };
  assert.deepEqual(SM.quickProblems(cfg), [
    'GitHub repo "garrix" should look like owner/name.',
    'GitHub repo "me/garrix" is listed twice.',
  ]);
});

test("quickProblems checks news feeds", () => {
  const cfg = { display: { panels: ["news"] }, host: [], checkin: [], sports: { team: [] },
    news: { feed: [{ name: "LWN", url: "https://lwn.net/headlines/newrss" }, { name: "Bad", url: "lwn.net" }] } };
  assert.deepEqual(SM.quickProblems(cfg), ['News feed "Bad" needs an address starting with http:// or https://.']);
});

test("league labels", () => {
  assert.equal(SM.leagueLabel("soccer/eng.1"), "Premier League");
  assert.equal(SM.leagueLabel("soccer/fra.1"), "soccer/fra.1");
});

test("caretaker settings round trip keeps the keys the page doesn't edit", () => {
  const cfg = { display: { panels: ["servers"] }, caretaker: { enabled: false, model_url: "http://127.0.0.1:8081", max_steps: 4, max_minutes: 3, outpost_key: "/k/id", daily_recap: "08:00" } };
  const out = SM.withCaretaker(cfg, { enabled: true, daily_recap: " 07:30 " });
  assert.deepEqual(out.caretaker, { ...cfg.caretaker, enabled: true, daily_recap: "07:30" });
  assert.equal(cfg.caretaker.enabled, false);
});

test("daily_recap is checked with the server's message", () => {
  const msg = 'caretaker.daily_recap must be HH:MM (24-hour), like "08:00"';
  const base = (r) => ({ display: { panels: ["servers"] }, caretaker: { daily_recap: r } });
  for (const bad of ["8:00", "24:00", "08:60", "", "noon"]) assert.ok(SM.quickProblems(base(bad)).includes(msg), bad);
  for (const good of ["08:00", "00:00", "23:59"]) assert.ok(!SM.quickProblems(base(good)).includes(msg), good);
});

test("settings has a fixes checkbox bound to caretaker.fixes", () => {
  const src = require("node:fs").readFileSync(require("node:path").join(__dirname, "settings.js"), "utf8");
  assert.match(src, /checkbox\("Let it fix things on its own[^"]*", ct\.fixes, \(v\) => \(ct\.fixes = v\)\)/);
});
