// Garrix TV page: pure functions (no DOM), shared by app.js and the Node tests.
"use strict";

(function (root) {
  const WORD = { ok: "OK", warn: "WARN", down: "DOWN", unknown: "CHECKING" };

  /** Panels the page knows how to draw; later phases add to this. */
  const IMPLEMENTED = ["servers", "errors", "caretaker", "sports", "github", "news"];

  /** Error rows that fit the panel; the rest are counted as "+N more". */
  const MAX_ERROR_ROWS = 6;

  /** The page treats Garrix as gone after this long without any event (pings come every 10 s). */
  const OFFLINE_AFTER_MS = 25000;

  function plural(n, word) {
    return `${n} ${word}${n === 1 ? "" : "s"}`;
  }

  /** "12 s ago", "4 min ago", "2 h 5 min ago". */
  function fmtAgo(secs) {
    if (secs == null || !isFinite(secs)) return "never";
    const s = Math.max(0, Math.round(secs));
    if (s < 60) return `${s} s ago`;
    if (s < 3600) return `${Math.floor(s / 60)} min ago`;
    const h = Math.floor(s / 3600);
    if (h >= 48) return `${Math.floor(h / 24)} days ago`;
    return `${h} h ${Math.floor((s % 3600) / 60)} min ago`;
  }

  /** "45 s", "17 min", "3 h 4 min", "2 d 1 h". */
  function fmtDuration(secs) {
    const s = Math.max(0, Math.round(secs));
    if (s < 60) return `${s} s`;
    if (s < 3600) return `${Math.floor(s / 60)} min`;
    if (s < 86400) return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
    return `${Math.floor(s / 86400)} d ${Math.floor((s % 86400) / 3600)} h`;
  }

  /** "3d 4h" style uptime. */
  function fmtUptime(secs) {
    const d = Math.floor(secs / 86400);
    const h = Math.floor((secs % 86400) / 3600);
    if (d > 0) return `${d}d ${h}h`;
    return `${h}h ${Math.floor((secs % 3600) / 60)}m`;
  }

  /** "4:57 PM" or "16:57", following the TV's locale. */
  // display.clock from the config; every time on the page follows it
  let hour12 = true;
  function setClock(format) {
    hour12 = format !== "24h";
  }

  function timeOf(d) {
    return d.toLocaleTimeString(hour12 ? "en-US" : "en-GB", { hour: "numeric", minute: "2-digit", hour12 });
  }

  function fmtClock(unix) {
    return timeOf(new Date(unix * 1000));
  }

  function fmtMs(ms) {
    if (ms < 0.1) return "<0.1 ms";
    return ms < 10 ? `${ms.toFixed(1)} ms` : `${Math.round(ms)} ms`;
  }

  function isStale(src, now) {
    if (!src || src.last_ok == null) return true;
    return now - src.last_ok > src.interval_secs * 2;
  }

  /** Top bar: one level and one line of text. */
  function summary(state, now, connected) {
    if (!state) return { level: "unknown", text: "Connecting to Garrix…" };
    if (!connected) return { level: "stale", text: "No data from Garrix" };
    const hosts = state.hosts;
    if (!hosts.length) return { level: "unknown", text: "No hosts configured" };
    const down = hosts.filter((h) => h.status === "down").length;
    const warn = hosts.filter((h) => h.status === "warn").length;
    const stale = hosts.filter((h) => isStale(state.sources[`checks:${h.name}`], now)).length;
    const errs = (state.errors && state.errors.active_count) || 0;
    const ciFailing = ((state.github && state.github.repos) || []).filter((r) => r.state === "failing").length;
    const parts = [];
    if (down) parts.push(`${down} down`);
    if (warn) parts.push(plural(warn, "warning"));
    if (stale) parts.push(`${stale} stale`);
    if (errs) parts.push(`${errs} new error${errs === 1 ? "" : "s"}`);
    if (ciFailing) parts.push(`${ciFailing} CI failing`);
    if (down) return { level: "down", text: parts.join(" · ") };
    if (warn || stale || errs || ciFailing) return { level: "warn", text: parts.join(" · ") };
    if (hosts.every((h) => h.status === "unknown")) return { level: "unknown", text: "Checking…" };
    return { level: "ok", text: "All systems normal" };
  }

  /** How compact server tiles must be: "" (bars), "dense" (numbers on a line) or "tight" too. */
  function tileDensity(hosts, cols, githubUnderServers) {
    const rows = Math.ceil(hosts / cols);
    const effective = githubUnderServers ? rows + 1 : rows;
    if (effective >= 4) return "dense tight";
    if (effective >= 3) return "dense";
    return "";
  }

  /** Columns for n server tiles, so they fill the panel without scrolling. */
  function gridColumns(n, narrow) {
    if (narrow) {
      if (n <= 1) return 1;
      if (n <= 6) return 2;
      if (n <= 12) return 3;
      return 4;
    }
    if (n <= 1) return 1;
    if (n <= 4) return 2;
    if (n <= 9) return 3;
    if (n <= 12) return 4;
    return 5;
  }

  /**
   * CSS grid for the panels to show. Fixed zones from the plan: servers on the left,
   * errors and sports stacked on the right, GitHub and news along the bottom.
   */
  function layout(panels, serversWidth = 63) {
    const has = (p) => panels.includes(p);
    // errors and the caretaker share a column whenever the servers sit beside them
    const caretakerUnderErrors = has("servers") && has("errors") && has("caretaker");
    const right = ["errors", "caretaker", "sports"].filter(has);
    let bottom = ["github", "news"].filter(has);

    // Servers beside both a right-hand panel and both bottom panels don't fit 1080 rows:
    // three columns instead, servers full height, then errors over GitHub, sports over news.
    if (has("servers") && right.length && bottom.length === 2) {
      const stacked = has("errors") && has("caretaker");
      const mid = has("errors") ? "errors" : has("caretaker") ? "caretaker" : "github";
      const far = has("sports") ? "sports" : "news";
      const serversShare = Math.max(30, serversWidth - 20);
      const rest = (100 - serversShare) / 2;
      // errors over the caretaker over GitHub in the middle; sports (or news) spans the two top rows
      const areas = stacked
        ? `"servers errors ${far}" "servers caretaker ${far}" "servers github news"`
        : `"servers ${mid} ${far}" "servers github news"`;
      return {
        areas,
        columns: `${serversShare}fr ${rest}fr ${rest}fr`,
        // the top row fits errors and sports (sports needs its whole card and team list),
        // up to 60%; GitHub and news share what's left
        rows: stacked ? "fit-content(36%) fit-content(34%) 1fr" : "fit-content(60%) 1fr",
        shown: ["servers", ...new Set([mid, ...(stacked ? ["caretaker"] : []), far, "github", "news"])],
        serversShareRow: true,
        githubUnderServers: false,
        threeColumns: true,
        caretakerUnderErrors,
      };
    }

    // GitHub or news on its own goes under the servers: a full-width bottom row for one
    // panel would squeeze the right column, while the servers column has room to spare
    const underServers = has("servers") && right.length > 0 && bottom.length === 1 ? bottom[0] : null;
    const githubUnderServers = underServers !== null;
    if (underServers) bottom = [];

    const rows = []; // [cells, size]
    let cols = 1;
    if (has("servers") && right.length) {
      cols = 2;
      // sports sizes to its content when it shares the right column; the rest share what's left
      for (const r of right) rows.push([["servers", r], r === "sports" && right.length > 1 ? "auto" : "1fr"]);
      if (underServers) rows.push([[underServers, right[right.length - 1]], "auto"]);
    } else if (has("servers")) {
      cols = bottom.length > 1 ? 2 : 1;
      rows.push([Array(cols).fill("servers"), "1fr"]);
    } else if (right.length) {
      cols = Math.max(right.length, bottom.length, 1);
      rows.push([right.length === cols ? right : Array(cols).fill(right[0]), "1fr"]);
    } else {
      cols = Math.max(bottom.length, 1);
    }
    if (bottom.length) rows.push([bottom.length === cols ? bottom : Array(cols).fill(bottom[0]), rows.length ? "0.55fr" : "1fr"]);
    if (!rows.length) return { areas: "", columns: "1fr", rows: "1fr", shown: [], serversShareRow: false, githubUnderServers: false, threeColumns: false, caretakerUnderErrors: false };

    return {
      areas: rows.map(([cells]) => `"${cells.join(" ")}"`).join(" "),
      columns: cols === 2 && right.length && has("servers") ? `${serversWidth}fr ${100 - serversWidth}fr` : `repeat(${cols}, 1fr)`,
      rows: rows.map(([, size]) => size).join(" "),
      shown: [...new Set(rows.flatMap(([cells]) => cells))],
      // servers get fewer tile columns when another panel sits beside them
      serversShareRow: rows.some(([cells]) => cells.includes("servers") && new Set(cells).size > 1),
      // a panel sits under the servers, so their tiles need to be compact sooner
      githubUnderServers,
      threeColumns: false,
      caretakerUnderErrors,
    };
  }


  function level(pct, warnAt) {
    if (pct >= warnAt) return "warn";
    return "normal";
  }

  /** Everything one server tile shows, decided without touching the DOM. */
  function tileModel(host, state, now) {
    const checks = state.sources[`checks:${host.name}`];
    const metricsSrc = state.sources[`metrics:${host.name}`];
    const stale = isStale(checks, now);
    const t = state.thresholds || { disk_warn_pct: 85, mem_warn_pct: 90, cpu_warn_pct: 95 };
    const m = {
      name: host.name,
      status: host.status,
      word: WORD[host.status] || host.status.toUpperCase(),
      stale,
      reason: null,
      meters: [],
      spark: host.cpu_history || [],
      note: null,
      footer: "",
    };
    if (host.status === "down") {
      const dur = host.down_since ? fmtDuration(now - host.down_since) : null;
      m.reason = dur ? `Down for ${dur}` : "Down";
      m.note = host.reason ? host.reason.replace(/^unreachable: /, "") : null;
    } else if (host.status === "warn" && host.failed_rounds > 0) {
      // every check failed, but not for long enough to call it down yet
      m.reason = `Not answering (${host.failed_rounds} of ${state.down_after} before down)`;
    } else if (host.status === "warn") {
      m.reason = host.reason;
    }
    const mx = host.metrics;
    if (mx && host.status !== "down") {
      if (mx.cpu_pct != null) {
        m.meters.push({ label: "CPU", pct: mx.cpu_pct, level: level(mx.cpu_pct, t.cpu_warn_pct) });
      }
      m.meters.push({ label: "RAM", pct: mx.mem_pct, level: level(mx.mem_pct, t.mem_warn_pct) });
      const disk = mx.disks.reduce((a, d) => (a && a.used_pct >= d.used_pct ? a : d), null);
      if (disk) {
        m.meters.push({
          label: disk.mount === "/" ? "Disk" : `Disk ${disk.mount}`,
          pct: disk.used_pct,
          level: level(disk.used_pct, t.disk_warn_pct),
        });
      }
    }
    if (!mx && metricsSrc && metricsSrc.last_error && host.status !== "down") {
      m.note = `Stats unavailable: ${metricsSrc.last_error}`;
    }
    if (stale) {
      m.footer = checks && checks.last_ok != null
        ? `No data since ${fmtClock(checks.last_ok)}`
        : "No data yet";
    } else {
      const ping = (host.checks || []).find((c) => c.name === "ping" && c.ok);
      const bits = [];
      if (ping && ping.latency_ms != null) bits.push(`ping ${fmtMs(ping.latency_ms)}`);
      if (mx && host.status !== "down") bits.push(`up ${fmtUptime(mx.uptime_secs)}`);
      const newest = Math.max(checks.last_ok || 0, (metricsSrc && metricsSrc.last_ok) || 0);
      bits.push(host.status === "down" ? `checked ${fmtAgo(now - newest)}` : fmtAgo(now - newest));
      m.footer = bits.join(" · ");
    }
    return m;
  }

  /** Down hosts for the red banner, longest-down first. */
  function banner(state, now) {
    return state.hosts
      .filter((h) => h.status === "down")
      .sort((a, b) => (a.down_since || now) - (b.down_since || now))
      .map((h) => ({
        name: h.name,
        text: h.down_since ? `down for ${fmtDuration(now - h.down_since)}` : "down",
      }));
  }

  /** The errors panel: rows to draw, how many more there are, and journal health. */
  function errorsModel(state, now, maxRows = MAX_ERROR_ROWS) {
    const view = state.errors || { active: [], active_count: 0 };
    const rows = view.active.slice(0, maxRows).map((g) => ({
      id: g.id,
      level: g.level,
      where: `${g.host} · ${g.source.replace(/^checkin:/, "check-in ")}`,
      message: g.message,
      count: g.count > 1 ? `×${g.count}` : "",
      lastSeen: fmtAgo(now - g.last_seen),
      when: g.count > 1 ? `${fmtAgo(now - g.last_seen)}, first ${fmtAgo(now - g.first_seen)}` : fmtAgo(now - g.last_seen),
    }));
    const more = Math.max(0, view.active_count - rows.length);
    const journals = Object.entries(state.sources)
      .filter(([k]) => k.startsWith("errors:"))
      .map(([k, src]) => ({ name: k.slice(7), stale: isStale(src, now), error: src.last_error, last_ok: src.last_ok }));
    const broken = journals.filter((j) => j.stale);
    let footer;
    if (!journals.length) footer = { warn: false, text: "Journal reading off · ingest and check-ins only" };
    else if (broken.length) {
      const j = broken[0];
      footer = { warn: true, text: `${j.name} journal: ${j.error || (j.last_ok ? `no data since ${fmtClock(j.last_ok)}` : "not started")}` };
    } else footer = { warn: false, text: `Watching ${journals.map((j) => j.name).join(" and ")} journal${journals.length > 1 ? "s" : ""}` };
    return { rows, more, count: view.active_count, footer, stale: journals.length > 0 && broken.length === journals.length };
  }

  /** Panels to draw: the ones the page knows, and the caretaker only while it's switched on. */
  function visiblePanels(state) {
    const on = !!(state.caretaker && state.caretaker.enabled);
    return state.display.panels.filter((p) => IMPLEMENTED.includes(p) && (p !== "caretaker" || on));
  }

  const OUTCOME_WORD = { needs_you: "needs you", recommend: "suggestion", no_action: "nothing to do", fixed: "fixed" };
  const OUTCOME_TAG = { needs_you: "needs you", recommend: "suggestion", fixed: "fixed" };

  /** A recap's first line is "{host}: {word} — {diagnosis}"; the row shows host and tag itself. */
  function diagnosisOf(i) {
    const prefix = `${i.host}: ${OUTCOME_WORD[i.outcome] || ""} — `;
    return OUTCOME_WORD[i.outcome] && i.line.startsWith(prefix) ? i.line.slice(prefix.length) : i.line;
  }

  /** How many error rows fit: beside sports or over the caretaker there's room for two. */
  function errorRowsFor(lay, state) {
    const beside = (!lay.threeColumns && lay.shown.includes("sports") && (state.sports || []).length > 0) || lay.caretakerUnderErrors;
    return { compact: beside, rows: beside ? 2 : MAX_ERROR_ROWS };
  }

  /** The caretaker panel: what waits for a person, what was handled, and the quiet count. */
  function caretakerModel(state, now, maxRows = Infinity) {
    const c = state.caretaker;
    if (!c || !c.enabled) {
      return { show: false, offline: false, waiting: [], recent: [], more: 0, quiet: "", daily: null, investigating: null, checking: false };
    }
    const row = (i) => ({
      id: i.id,
      host: i.host,
      line: diagnosisOf(i),
      when: fmtAgo(now - i.at),
      outcome: i.outcome,
      tag: OUTCOME_TAG[i.outcome] || "",
    });
    const allWaiting = (c.waiting || []).map(row);
    const seen = new Set(allWaiting.map((r) => r.id));
    const allRecent = (c.recent || []).filter((i) => !seen.has(i.id)).map(row);
    // waiting rows come first; recent ones fill what's left
    const waiting = allWaiting.slice(0, maxRows);
    const recent = allRecent.slice(0, Math.max(0, maxRows - waiting.length));
    // "more" counts only what waits on a person, including what the server didn't send
    const waitingTotal = Math.max(c.waiting_total || 0, allWaiting.length);
    const more = waitingTotal - waiting.length;
    const n = c.quiet_24h || 0;
    return {
      show: true,
      offline: c.model_ok === false,
      waiting,
      recent,
      more,
      quiet: n > 0 ? `${plural(n, "routine check")}, nothing to do` : "",
      daily: c.daily || null,
      investigating: c.investigating || null,
      checking: !!c.checking,
    };
  }

  /**
   * Header aside and footer lines for the caretaker panel. Stacked under errors there is
   * room for one footer line and no "+N more" row, so those fold into the aside and one footer.
   */
  function caretakerView(m, compact) {
    const doing = m.checking ? "checking" : "looking at";
    const status = m.investigating ? `${doing} ${m.investigating}…` : m.offline ? "model offline" : "";
    const more = compact && m.more ? `+${m.more} more waiting` : "";
    const aside = { text: [status, more].filter(Boolean).join(" · "), warn: !m.investigating && m.offline };
    const lines = [m.quiet, m.daily].filter(Boolean);
    return { compact, aside, footers: compact ? (lines.length ? [lines.join(" · ")] : []) : lines };
  }

  /** Ids that weren't there last time: these pulse once. Nothing pulses on the first load. */
  function freshIds(prevIds, rows) {
    if (prevIds === null) return new Set();
    return new Set(rows.map((r) => r.id).filter((id) => !prevIds.has(id)));
  }

  const DAY = 86400;

  /** Local midnight (unix seconds) of the day containing t. */
  function dayStart(t) {
    const d = new Date(t * 1000);
    d.setHours(0, 0, 0, 0);
    return d.getTime() / 1000;
  }

  /** "Today 7:00 PM", "Tomorrow 1:00 PM", "Sun 1:00 PM", "Dec 14 3:00 PM"; date only when the time isn't known. */
  function fmtWhen(start, now, timeKnown) {
    const d = new Date(start * 1000);
    const time = timeOf(d);
    const days = Math.round((dayStart(start) - dayStart(now)) / DAY);
    let day;
    if (days === 0) day = "Today";
    else if (days === 1) day = "Tomorrow";
    else if (days > 1 && days < 7) day = d.toLocaleDateString("en-US", { weekday: "short" });
    else day = d.toLocaleDateString("en-US", { month: "short", day: "numeric" });
    return timeKnown ? `${day} ${time}` : day;
  }

  /** "in 45 min", "in 3 h 12 min", "in 4 days"; "starting" once the time has come. */
  function countdown(start, now) {
    const s = start - now;
    if (s <= 0) return "starting";
    if (s < 3600) return `in ${Math.max(1, Math.round(s / 60))} min`;
    if (s < 2 * DAY) {
      const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60);
      return m ? `in ${h} h ${m} min` : `in ${h} h`;
    }
    return `in ${Math.round(s / DAY)} days`;
  }

  function ours(g) {
    return g.away.ours ? g.away : g.home;
  }
  function theirs(g) {
    return g.away.ours ? g.home : g.away;
  }

  /** One line per team: result, live score or next game. */
  function teamLine(t, now) {
    const base = { name: t.label || t.name, short: t.short, logo: t.logo };
    const cur = t.current;
    if (cur && cur.state === "live") {
      const o = ours(cur), x = theirs(cur);
      return { ...base, kind: "live", text: `${o.score ?? 0}–${x.score ?? 0} ${cur.away.ours ? "@" : "vs"} ${x.short}`, sub: cur.detail || "Live" };
    }
    if (cur && cur.state === "final") {
      const o = ours(cur), x = theirs(cur);
      const wl = o.winner === true ? "W" : x.winner === true ? "L" : "D";
      return { ...base, kind: wl === "W" ? "won" : wl === "L" ? "lost" : "final", text: `${wl} ${o.score ?? ""}–${x.score ?? ""} ${cur.away.ours ? "@" : "vs"} ${x.short}`, sub: "Final" };
    }
    const n = t.next;
    if (n) {
      const x = theirs(n);
      const off = n.state === "off";
      return { ...base, kind: off ? "off" : "next", text: `${n.away.ours ? "@" : "vs"} ${x.short}`, sub: off ? (n.detail || "Postponed") : fmtWhen(n.start, now, n.time_known) };
    }
    return { ...base, kind: "none", text: t.note || "No games scheduled", sub: "" };
  }

  /** The big card: a live game first, else the soonest upcoming one. */
  function featured(teams, now) {
    const live = teams.filter((t) => t.current && t.current.state === "live").map((t) => ({ team: t, game: t.current }));
    if (live.length) return { kind: "live", ...live[0] };
    const next = teams
      .filter((t) => t.next && t.next.state === "scheduled" && t.next.start + 3 * 3600 >= now)
      .map((t) => ({ team: t, game: t.next }))
      .sort((a, b) => a.game.start - b.game.start);
    return next.length ? { kind: "next", ...next[0] } : null;
  }

  function sportsModel(state, now) {
    const teams = state.sports || [];
    const f = featured(teams, now);
    let card = null;
    if (f) {
      const g = f.game;
      card = {
        kind: f.kind,
        competition: g.competition,
        home: g.home,
        away: g.away,
        joiner: "vs",
        when: f.kind === "live" ? (g.detail || "Live") : fmtWhen(g.start, now, g.time_known),
        countdown: f.kind === "live" ? null : (g.time_known ? countdown(g.start, now) : null),
        detail: f.kind === "live" ? null : g.detail,
      };
    }
    const broken = teams.filter((t) => {
      const s = state.sources[`sports:${t.name}`];
      return s && s.last_error && isStale(s, now);
    });
    return { card, rows: teams.map((t) => teamLine(t, now)), broken: broken.map((t) => t.name) };
  }

  const CI_WORD = { failing: "failing", running: "running", passing: "passing", cancelled: "cancelled", none: "no runs yet" };

  /** One line per repo plus the pull-request lines. */
  function githubModel(state, now) {
    const gh = state.github || { repos: [] };
    const rows = gh.repos.map((r) => {
      const short = r.repo.split("/")[1] || r.repo;
      if (r.error) return { repo: short, full: r.repo, state: "error", word: "can't check", detail: r.error, when: "" };
      const top = r.workflows[0];
      const st = r.state || "none";
      return {
        repo: short,
        full: r.repo,
        state: st,
        word: top && st !== "passing" ? `${top.name} ${CI_WORD[st]}` : CI_WORD[st],
        detail: top && st !== "passing" ? top.title : "",
        when: top ? fmtAgo(now - top.updated_at) : "",
      };
    });
    // failing first: when the panel is short of room, the rows that don't fit are the calm ones
    rows.sort((a, b) => (b.state === "failing") - (a.state === "failing"));
    // one line, counts first, so the repos above keep the room
    const parts = [];
    const rr = gh.review_requested;
    let oldestText = "";
    if (rr && rr.count) {
      const o = rr.oldest;
      if (o) {
        const age = now - o.created_at;
        const waited = age >= DAY ? `${Math.floor(age / DAY)} day${age >= 2 * DAY ? "s" : ""}` : fmtDuration(age);
        oldestText = `oldest waiting ${waited}: ${o.title} (${o.repo.split("/")[1] || o.repo} #${o.number})`;
      }
      parts.push(`${rr.count} review${rr.count === 1 ? "" : "s"} waiting on you`);
    } else if (rr) {
      parts.push("No reviews waiting on you");
    }
    if (gh.mine && gh.mine.count) parts.push(`${gh.mine.count} of yours open`);
    if (oldestText) parts.push(oldestText);
    const prs = parts.length ? [{ kind: rr && rr.count ? "review" : "calm", text: parts.join(" · ") }] : [];
    const src = state.sources.github;
    const broken = !!(src && src.last_error && isStale(src, now));
    return { rows, prs, note: gh.note, broken, error: broken ? src.last_error : null,
      failing: rows.filter((r) => r.state === "failing").length };
  }

  const TOPIC_LABEL = { tech: "Tech", ai: "AI", linux: "Linux", security: "Security" };

  /**
   * One page of headlines. Pages turn every rotate_seconds, worked out from the clock so
   * a redraw never resets it and no headline sits still for long.
   */
  function newsModel(state, now, perPage) {
    const n = state.news || { headlines: [], rotate_seconds: 12, failing: [] };
    const all = n.headlines;
    const pages = Math.max(1, Math.ceil(all.length / perPage));
    const page = Math.floor(now / Math.max(5, n.rotate_seconds || 12)) % pages;
    const items = all.slice(page * perPage, page * perPage + perPage).map((h) => ({
      title: h.title,
      source: h.also && h.also.length ? `${h.source} +${h.also.length}` : h.source,
      topic: h.topic,
      label: TOPIC_LABEL[h.topic] || h.topic,
      ago: fmtAgo(now - h.published),
    }));
    const src = state.sources.news;
    const broken = !!(src && src.last_error && isStale(src, now));
    let note = null;
    if (broken) note = { warn: true, text: `Can't read the feeds: ${src.last_error}` };
    else if (n.failing && n.failing.length) note = { warn: true, text: `Not updating: ${n.failing.map(([name]) => name).join(", ")}` };
    return { items, page, pages, total: all.length, note, broken };
  }

  /**
   * Burn-in guard: every 10 minutes the whole picture moves to the next of 8 points on a
   * 4 px circle, so no edge sits on the same pixels for long. [dx, dy] in CSS px.
   */
  function pixelShift(now, enabled) {
    if (!enabled) return [0, 0];
    const step = Math.floor(now / 600) % 8;
    const a = (step * Math.PI) / 4;
    return [Math.round(4 * Math.cos(a)), Math.round(4 * Math.sin(a))];
  }

  /** The page reloads itself once a night, at 04:30 local, to clear any browser leaks. */
  const RELOAD_AT = [4, 30];
  function reloadDue(loadedAtMs, nowMs) {
    const mark = new Date(nowMs);
    mark.setHours(RELOAD_AT[0], RELOAD_AT[1], 0, 0);
    return loadedAtMs < mark.getTime() && mark.getTime() <= nowMs;
  }

  /** Background chores that failed (dead-man ping, backup): one quiet line for the footer. */
  function housekeeping(state) {
    const out = [];
    const d = state.sources.deadman;
    if (d && d.last_error) out.push(`Dead-man check failing: ${d.last_error}`);
    const b = state.sources.backup;
    if (b && b.last_error) out.push(`Backup failed: ${b.last_error}`);
    return out.length ? out.join(" · ") : null;
  }

  /** SVG path for a sparkline in a w×h box, 0 to 100 %. */
  function sparkPath(values, w, h) {
    if (!values || values.length < 2) return "";
    const step = w / (values.length - 1);
    return values
      .map((v, i) => {
        const y = h - (Math.min(100, Math.max(0, v)) / 100) * h;
        return `${i ? "L" : "M"}${(i * step).toFixed(1)} ${y.toFixed(1)}`;
      })
      .join(" ");
  }

  const api = {
    WORD, IMPLEMENTED, OFFLINE_AFTER_MS,
    fmtAgo, fmtDuration, fmtMs, fmtUptime, fmtClock, setClock, timeOf, isStale, summary,
    gridColumns, tileDensity, layout, tileModel, banner, sparkPath, errorsModel, errorRowsFor, caretakerView, visiblePanels, caretakerModel, freshIds, MAX_ERROR_ROWS,
    fmtWhen, countdown, teamLine, featured, sportsModel, githubModel, newsModel,
    pixelShift, reloadDue, housekeeping,
  };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  else root.WD = api;
})(typeof window !== "undefined" ? window : globalThis);
