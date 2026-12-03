// walldeck settings page: pure helpers (no DOM), shared by settings.js and the Node tests.
"use strict";

(function (root) {
  /** Panels with friendly names, in the order the TV's layout zones expect. */
  const PANEL_LABELS = {
    servers: "Servers",
    errors: "Errors",
    sports: "Sports",
    github: "GitHub",
    news: "News",
    caretaker: "Caretaker",
  };

  /** ESPN league paths people are likely to want. Any other ESPN path also works. */
  const LEAGUES = [
    ["football/nfl", "NFL"],
    ["football/college-football", "College football"],
    ["basketball/nba", "NBA"],
    ["basketball/wnba", "WNBA"],
    ["basketball/mens-college-basketball", "Men's college basketball"],
    ["baseball/mlb", "MLB"],
    ["hockey/nhl", "NHL"],
    ["soccer/usa.1", "MLS"],
    ["soccer/eng.1", "Premier League"],
    ["soccer/eng.fa", "FA Cup"],
    ["soccer/eng.league_cup", "League Cup"],
    ["soccer/uefa.champions", "Champions League"],
    ["soccer/uefa.europa", "Europa League"],
    ["soccer/esp.1", "La Liga"],
    ["soccer/ger.1", "Bundesliga"],
    ["soccer/ita.1", "Serie A"],
  ];

  function leagueLabel(path) {
    const hit = LEAGUES.find(([p]) => p === path);
    return hit ? hit[1] : path;
  }

  /** "22, 443 80" → [22, 443, 80]; anything that isn't a port is reported, not dropped. */
  function parsePorts(text) {
    const ports = [];
    const bad = [];
    for (const part of String(text).split(/[\s,]+/).filter(Boolean)) {
      const n = Number(part);
      if (Number.isInteger(n) && n >= 1 && n <= 65535) ports.push(n);
      else bad.push(part);
    }
    return { ports, bad };
  }

  /** One item per line or comma, trimmed, empties dropped. */
  function splitList(text) {
    return String(text).split(/[\n,]+/).map((s) => s.trim()).filter(Boolean);
  }

  /** Move item i up (-1) or down (+1); a new array, unchanged at the ends. */
  function move(arr, i, dir) {
    const j = i + dir;
    if (j < 0 || j >= arr.length) return arr.slice();
    const out = arr.slice();
    [out[i], out[j]] = [out[j], out[i]];
    return out;
  }

  /**
   * Panels as rows for the editor: shown ones in their order, then the hidden ones.
   * `all` is the server's list of known panels.
   */
  function panelRows(shown, all) {
    return [
      ...shown.map((name) => ({ name, on: true })),
      ...all.filter((p) => !shown.includes(p)).map((name) => ({ name, on: false })),
    ];
  }

  function panelsFromRows(rows) {
    return rows.filter((r) => r.on).map((r) => r.name);
  }

  /** Optional text fields: empty means "use the default", which the config spells as absent. */
  function optional(v) {
    const s = v == null ? "" : String(v).trim();
    return s === "" ? null : s;
  }

  /** A host as the config wants it, from the editor's loose values. */
  function cleanHost(h) {
    const out = {
      name: String(h.name || "").trim(),
      metrics: h.metrics || "ssh",
      ping: h.ping !== false,
      tcp: Array.isArray(h.tcp) ? h.tcp : parsePorts(h.tcp || "").ports,
      http: Array.isArray(h.http) ? h.http : splitList(h.http || ""),
    };
    const address = optional(h.address);
    if (address) out.address = address;
    const user = optional(h.ssh_user);
    if (user) out.ssh_user = user;
    const port = optional(h.ssh_port);
    if (port) out.ssh_port = Number(port);
    // not edited on this page, but must survive a save
    if (h.outpost) out.outpost = true;
    return out;
  }

  function newHost(existing) {
    let n = existing.length + 1;
    while (existing.some((h) => h.name === `server-${n}`)) n++;
    return { name: `server-${n}`, metrics: "ssh", ping: true, tcp: [22], http: [] };
  }

  /** Problems worth showing before saving. The server checks everything again. */
  function quickProblems(cfg) {
    const out = [];
    const dupes = (items, what) => {
      const seen = new Set();
      for (const i of items) {
        const n = (i.name || "").trim();
        if (!n) out.push(`A ${what} has no name.`);
        else if (seen.has(n)) out.push(`Two ${what}s are called "${n}".`);
        seen.add(n);
      }
    };
    dupes(cfg.host || [], "server");
    dupes(cfg.checkin || [], "check-in");
    dupes((cfg.sports && cfg.sports.team) || [], "team");

    for (const t of (cfg.sports && cfg.sports.team) || []) {
      if (t.provider === "espn" && !(t.leagues || []).length) out.push(`"${t.name}" needs at least one league.`);
      if (!String(t.id || "").trim()) out.push(`"${t.name}" needs a team id.`);
    }
    const repos = new Set();
    for (const r of (cfg.github && cfg.github.repo) || []) {
      const n = (r.name || "").trim();
      if (!/^[\w.-]+\/[\w.-]+$/.test(n)) out.push(`GitHub repo "${n}" should look like owner/name.`);
      else if (repos.has(n)) out.push(`GitHub repo "${n}" is listed twice.`);
      repos.add(n);
    }
    dupes((cfg.news && cfg.news.feed) || [], "news feed");
    for (const f of (cfg.news && cfg.news.feed) || []) {
      if (!/^https?:\/\//.test((f.url || "").trim())) out.push(`News feed "${f.name}" needs an address starting with http:// or https://.`);
    }
    if (cfg.caretaker && !dailyRecapOk(cfg.caretaker.daily_recap)) out.push(DAILY_RECAP_PROBLEM);
    if (!(cfg.display.panels || []).length) out.push("Turn on at least one panel, or the wall will be empty.");
    return out;
  }

  const DAILY_RECAP_PROBLEM = 'caretaker.daily_recap must be HH:MM (24-hour), like "08:00"';

  function dailyRecapOk(v) {
    return /^([01]\d|2[0-3]):[0-5]\d$/.test(String(v));
  }

  /** The config with the editable caretaker fields set; every other [caretaker] key stays. */
  function withCaretaker(cfg, { enabled, daily_recap }) {
    return { ...cfg, caretaker: { ...(cfg.caretaker || {}), enabled: !!enabled, daily_recap: String(daily_recap).trim() } };
  }

  /** Stable text for "are there unsaved changes?". */
  function fingerprint(cfg) {
    return JSON.stringify(cfg);
  }

  const TOPICS = [["tech", "Tech"], ["ai", "AI"], ["linux", "Linux"], ["security", "Security"]];

  const api = {
    TOPICS,
    PANEL_LABELS, LEAGUES, leagueLabel, parsePorts, splitList, move,
    dailyRecapOk, withCaretaker, panelRows, panelsFromRows, cleanHost, newHost, quickProblems, fingerprint,
  };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  else root.SM = api;
})(typeof window !== "undefined" ? window : globalThis);
