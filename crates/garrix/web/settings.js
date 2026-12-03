// Garrix settings page: edits a copy of the config and saves it with POST /api/config.
// The server validates and writes garrix.toml; the wall picks it up within ~2 s.
"use strict";

const $ = (id) => document.getElementById(id);
let meta = null; // { path, writable, panels, needs_token }
let saved = null; // the config as last loaded
let draft = null; // the config being edited

const store = {
  get(k) { try { return localStorage.getItem(k) || ""; } catch { return ""; } },
  set(k, v) { try { localStorage.setItem(k, v); } catch {} },
};

// ---- small DOM helpers ------------------------------------------------------

function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (k === "value") e.value = v;
    else if (k === "checked") e.checked = v;
    else e.setAttribute(k, v === true ? "" : v);
  }
  e.append(...kids.flat().filter((k) => k != null));
  return e;
}

/** A labelled field. `hint` explains it; `wide` spans the whole row. */
function field(label, input, hint, wide) {
  return el("label", { class: wide ? "f wide" : "f" }, label, input, hint ? el("span", { class: "hint" }, hint) : null);
}

function text(value, onInput, attrs = {}) {
  return el("input", { type: "text", value: value ?? "", oninput: (e) => { onInput(e.target.value); changed(); }, ...attrs });
}

/** Number input; `int` rounds, empty keeps the old value. */
function number(value, onInput, { min, max, step = 1, int = true } = {}) {
  return el("input", {
    type: "number", value, min, max, step,
    oninput: (e) => {
      if (e.target.value === "") return;
      const n = Number(e.target.value);
      onInput(int ? Math.round(n) : n);
      changed();
    },
  });
}

function checkbox(label, checked, onChange) {
  return el("label", { class: "check" },
    el("input", { type: "checkbox", checked, onchange: (e) => { onChange(e.target.checked); changed(); } }),
    el("span", {}, label));
}

function select(value, options, onChange) {
  return el("select", { onchange: (e) => { onChange(e.target.value); changed(); } },
    options.map(([v, label]) => el("option", { value: v, selected: v === value ? "selected" : null }, label)));
}

function slider(value, { min, max, step, fmt }, onInput) {
  const out = el("output", {}, fmt(value));
  const input = el("input", {
    type: "range", min, max, step, value,
    oninput: (e) => { const n = Number(e.target.value); out.textContent = fmt(n); onInput(n); changed(); },
  });
  return el("div", { class: "range" }, input, out);
}

/** ↑ ↓ remove buttons for item i of list; `redraw` rebuilds the section. */
function itemButtons(list, i, redraw, what) {
  const swap = (dir) => { const next = SM.move(list, i, dir); list.splice(0, list.length, ...next); redraw(); changed(); };
  return [
    el("button", { class: "icon", type: "button", title: "Move up", "aria-label": `Move ${what} up`, disabled: i === 0, onclick: () => swap(-1) }, "↑"),
    el("button", { class: "icon", type: "button", title: "Move down", "aria-label": `Move ${what} down`, disabled: i === list.length - 1, onclick: () => swap(1) }, "↓"),
    el("button", { class: "danger", type: "button", onclick: () => { list.splice(i, 1); redraw(); changed(); } }, "Remove"),
  ];
}

/** A section that can rebuild itself when items are added, removed or reordered. */
function section(title, lead, build) {
  const box = el("section", { class: "card" });
  // replaceChildren would print a null as the text "null", so drop the empty slots
  const redraw = () => box.replaceChildren(
    ...[el("h2", {}, title), lead ? el("p", { class: "lead" }, lead) : null, ...build(redraw)].filter((x) => x != null));
  redraw();
  return box;
}

// ---- sections ---------------------------------------------------------------

function displaySection() {
  const d = draft.display;
  return section("Wall", "How the TV page looks.", (redraw) => {
    const rows = SM.panelRows(d.panels, meta.panels);
    const setRows = (r) => { d.panels = SM.panelsFromRows(r); redraw(); changed(); };
    const clock = el("div", { class: "seg", role: "group", "aria-label": "Clock" },
      ["12h", "24h"].map((c) => el("button", { type: "button", "aria-pressed": String(d.clock === c),
        onclick: () => { d.clock = c; redraw(); changed(); } }, c === "12h" ? "7:05 PM" : "19:05")));
    return [
      el("div", { class: "grid" },
        field("Title", text(d.title, (v) => (d.title = v)), "Shown in the footer."),
        field("Text size", slider(d.scale, { min: 0.6, max: 1.6, step: 0.05, fmt: (n) => `${Math.round(n * 100)}%` }, (n) => (d.scale = n)),
          "Bigger for a far couch, smaller to fit more."),
        field("Servers panel width", slider(d.servers_width, { min: 40, max: 80, step: 1, fmt: (n) => `${n}%` }, (n) => (d.servers_width = n)),
          "When errors or sports sit beside it."),
        field("Clock", clock),
        el("div", {}, checkbox("Shift the picture a few pixels every 10 minutes", d.pixel_shift !== false, (v) => (d.pixel_shift = v)),
          el("span", { class: "hint", style: "font-size:12px;color:var(--muted)" }, "Keeps static edges from burning into the TV. Barely visible."))),
      el("h3", { style: "font-size:14px;margin:16px 0 6px" }, "Panels"),
      el("p", { class: "lead", style: "margin:0 0 6px;color:var(--muted)" },
        "Tick the ones to show. Servers sit on the left, errors and sports on the right, GitHub and news along the bottom."),
      el("ul", { class: "panels" }, rows.map((r, i) => el("li", { class: r.on ? "" : "off" },
        checkbox(SM.PANEL_LABELS[r.name] || r.name, r.on, (on) => { rows[i].on = on; setRows(rows); }),
        el("button", { class: "icon", type: "button", "aria-label": `Move ${r.name} up`, disabled: i === 0 || !r.on,
          onclick: () => setRows(SM.move(rows, i, -1)) }, "↑"),
        el("button", { class: "icon", type: "button", "aria-label": `Move ${r.name} down`, disabled: !r.on || !rows[i + 1] || !rows[i + 1].on,
          onclick: () => setRows(SM.move(rows, i, 1)) }, "↓")))),
    ];
  });
}

function serversSection() {
  const hosts = draft.host;
  return section("Servers", "Each machine gets a tile, in this order. A server is marked down after it misses several checks in a row.", (redraw) => [
    hosts.length ? null : el("p", { class: "empty" }, "No servers yet."),
    ...hosts.map((h, i) => {
      const ports = el("input", { type: "text", value: (h.tcp || []).join(", "), placeholder: "22, 443" });
      const portsField = field("Ports that must answer", ports, "TCP ports, separated by commas.");
      ports.addEventListener("input", () => {
        const { ports: p, bad } = SM.parsePorts(ports.value);
        h.tcp = p;
        portsField.classList.toggle("bad", bad.length > 0);
        portsField.querySelector(".hint").textContent = bad.length ? `Not a port: ${bad.join(", ")}` : "TCP ports, separated by commas.";
        changed();
      });
      return el("div", { class: "item" },
        el("div", { class: "item-head" }, el("strong", {}, h.name || "(no name)"), ...itemButtons(hosts, i, redraw, "server")),
        el("div", { class: "grid" },
          field("Name", text(h.name, (v) => (h.name = v))),
          field("Address", text(h.address, (v) => (h.address = v), { placeholder: "same as name" }), "Hostname or IP."),
          field("CPU / memory / disk", select(h.metrics, [["ssh", "Over SSH"], ["local", "This machine"], ["none", "Don't collect"]],
            (v) => { h.metrics = v; redraw(); })),
          h.metrics === "ssh" ? field("SSH user", text(h.ssh_user, (v) => (h.ssh_user = v), { placeholder: "your user" })) : null,
          h.metrics === "ssh" ? field("SSH port", text(h.ssh_port, (v) => (h.ssh_port = v), { placeholder: "22", inputmode: "numeric" })) : null,
          portsField,
          field("Web addresses that must answer", el("textarea", { oninput: (e) => { h.http = SM.splitList(e.target.value); changed(); } },
            (h.http || []).join("\n")), "One per line, http:// or https://.", true),
          checkbox("Ping it", h.ping !== false, (v) => (h.ping = v))));
    }),
    el("button", { type: "button", onclick: () => { hosts.push(SM.newHost(hosts)); redraw(); changed(); } }, "+ Add server"),
  ]);
}

function errorsSection() {
  const e = draft.errors;
  const jobs = draft.checkin;
  const origin = location.origin;
  return section("Errors", "Errors from journals, scripts and check-ins. New ones stay on the wall until acknowledged or quiet for 24 hours.", (redraw) => [
    el("div", { class: "grid" },
      el("div", {},
        checkbox("This machine's journal", e.journals.includes("local"), (on) => toggle(e.journals, "local", on)),
        checkbox("Journals other machines send (on the Pi)", e.journals.includes("remote"), (on) => { toggle(e.journals, "remote", on); redraw(); })),
      e.journals.includes("remote") ? field("Where received journals are", text(e.remote_dir, (v) => (e.remote_dir = v))) : null,
      field("Keep error history (days)", number(e.retention_days, (v) => (e.retention_days = v), { min: 1, max: 3650 }))),
    el("h3", { style: "font-size:14px;margin:16px 0 6px" }, "Check-ins"),
    el("p", { class: "lead", style: "margin:0 0 8px;color:var(--muted)" }, "Jobs that must report in on time, like a nightly backup. Late means an error on the wall."),
    jobs.length ? null : el("p", { class: "empty" }, "No check-ins."),
    ...jobs.map((j, i) => el("div", { class: "item" },
      el("div", { class: "item-head" }, el("strong", {}, j.name || "(no name)"), ...itemButtons(jobs, i, redraw, "check-in")),
      el("div", { class: "grid" },
        field("Name", text(j.name, (v) => { j.name = v; }), "Letters, digits, - _ ."),
        field("Expected every (hours)", number(j.every_hours, (v) => (j.every_hours = v), { min: 0.05, step: 0.5, int: false })),
        field("Grace (minutes)", number(j.grace_minutes, (v) => (j.grace_minutes = v), { min: 0 })),
        field("Runs on", text(j.host, (v) => (j.host = v || null), { placeholder: "garrix" }), "Machine name shown with the error.")),
      el("code", { class: "snippet" }, `curl -fsS -X POST ${meta.needs_token ? '-H "Authorization: Bearer $GARRIX_TOKEN" ' : ""}${origin}/api/checkin/${j.name || "<name>"}`))),
    el("button", { type: "button", onclick: () => {
      jobs.push({ name: `job-${jobs.length + 1}`, every_hours: 24, grace_minutes: 60, host: null }); redraw(); changed();
    } }, "+ Add check-in"),
  ]);
}

function toggle(list, item, on) {
  const i = list.indexOf(item);
  if (on && i < 0) list.push(item);
  if (!on && i >= 0) list.splice(i, 1);
}

function sportsSection() {
  const s = draft.sports;
  const teams = s.team;
  return section("Sports", "The next game for each team, live scores, and results. The soonest or live game gets the big card.", (redraw) => [
    teams.length ? null : el("p", { class: "empty" }, "No teams yet."),
    ...teams.map((t, i) => {
      const leagues = t.leagues || (t.leagues = []);
      const espn = t.provider === "espn";
      const addLeague = select("", [["", "Add a league…"], ...SM.LEAGUES.filter(([p]) => !leagues.includes(p))], (v) => {
        if (v) { leagues.push(v); redraw(); }
      });
      const custom = el("input", { type: "text", placeholder: "other ESPN path, e.g. soccer/fra.1",
        onchange: (e) => { const v = e.target.value.trim(); if (v && !leagues.includes(v)) { leagues.push(v); redraw(); changed(); } } });
      return el("div", { class: "item" },
        el("div", { class: "item-head" }, el("strong", {}, t.name || "(no name)"), ...itemButtons(teams, i, redraw, "team")),
        el("div", { class: "grid" },
          field("Name", text(t.name, (v) => (t.name = v))),
          field("Short name on the wall", text(t.label, (v) => (t.label = v.trim() || null), { placeholder: t.name || "" }),
            "e.g. Cavs. Leave empty to use the name."),
          field("Data from", select(t.provider, [["espn", "ESPN (NFL, NBA, MLB, NHL, soccer)"], ["pandascore", "PandaScore (esports)"]],
            (v) => { t.provider = v; redraw(); })),
          field("Team id", text(t.id, (v) => (t.id = v)), espn ? "Abbreviation like cle, or ESPN's number (Tottenham is 367)." : "PandaScore slug, e.g. team-spirit."),
          espn ? field("Leagues", el("div", {},
            el("div", { class: "chips" }, leagues.map((l, k) => el("span", { class: "chip" }, SM.leagueLabel(l),
              el("button", { type: "button", "aria-label": `Remove ${SM.leagueLabel(l)}`, onclick: () => { leagues.splice(k, 1); redraw(); changed(); } }, "×")))),
            el("div", { class: "grid", style: "margin-top:8px" }, addLeague, custom)),
          "Add cups while the team is in them.", true) : null,
          espn ? null : el("p", { class: "lead", style: "grid-column:1/-1;color:var(--muted);margin:0" },
            "Needs a free PandaScore token in PANDASCORE_TOKEN on the Garrix machine.")));
    }),
    el("button", { type: "button", onclick: () => {
      teams.push({ name: "New team", provider: "espn", id: "", leagues: [] }); redraw(); changed();
    } }, "+ Add team"),
    el("h3", { style: "font-size:14px;margin:16px 0 6px" }, "Timing"),
    el("div", { class: "grid" },
      field("Check every (minutes)", number(s.poll_minutes, (v) => (s.poll_minutes = v), { min: 5 })),
      field("While live (seconds)", number(s.live_seconds, (v) => (s.live_seconds = v), { min: 15 })),
      field("Show results for (hours)", number(s.final_hours, (v) => (s.final_hours = v), { min: 0 }))),
  ]);
}

function githubSection() {
  const g = draft.github;
  const repos = g.repo;
  return section("GitHub", "Whether CI on each repo's main branch is passing, and pull requests waiting on you.", (redraw) => [
    repos.length ? null : el("p", { class: "empty" }, "No repos yet."),
    ...repos.map((r, i) => el("div", { class: "item" },
      el("div", { class: "item-head" }, el("strong", {}, r.name || "(no name)"), ...itemButtons(repos, i, redraw, "repo")),
      el("div", { class: "grid" },
        field("Repo", text(r.name, (v) => (r.name = v.trim()), { placeholder: "owner/name" })),
        field("Branch", text(r.branch, (v) => (r.branch = v.trim() || null), { placeholder: "the repo's default" })))),
    ),
    el("button", { type: "button", onclick: () => { repos.push({ name: "", branch: null }); redraw(); changed(); } }, "+ Add repo"),
    el("div", { class: "grid", style: "margin-top:14px" },
      field("Check every (seconds)", number(g.poll_seconds, (v) => (g.poll_seconds = v), { min: 60 }),
        "With a token. Without one, at most every 10 minutes (GitHub's limit is 60 requests an hour).")),
    el("p", { class: "lead", style: "margin:10px 0 0;color:var(--muted)" },
      "Private repos and pull requests need a read-only GITHUB_TOKEN on the Garrix machine (a fine-grained token with Actions and Pull requests read access)."),
  ]);
}

function newsSection() {
  const n = draft.news;
  const feeds = n.feed;
  return section("News", "Headlines from RSS or Atom feeds, newest first. A story several feeds carry is shown once.", (redraw) => [
    feeds.length ? null : el("p", { class: "empty" }, "No feeds yet."),
    ...feeds.map((f, i) => el("div", { class: "item" },
      el("div", { class: "item-head" }, el("strong", {}, f.name || "(no name)"), ...itemButtons(feeds, i, redraw, "feed")),
      el("div", { class: "grid" },
        field("Name", text(f.name, (v) => (f.name = v))),
        field("Topic", select(f.topic || "tech", SM.TOPICS, (v) => (f.topic = v))),
        field("Feed address", text(f.url, (v) => (f.url = v.trim()), { placeholder: "https://…/feed" }), "The RSS or Atom link, not the website.", true),
        field("Only headlines containing", text((f.include || []).join(", "), (v) => (f.include = SM.splitList(v))),
          "Comma-separated, any case. Empty keeps everything."),
        field("Skip headlines containing", text((f.exclude || []).join(", "), (v) => (f.exclude = SM.splitList(v))),
          "Comma-separated, any case.")))),
    el("button", { type: "button", onclick: () => {
      feeds.push({ name: "New feed", url: "", topic: "tech", include: [], exclude: [] }); redraw(); changed();
    } }, "+ Add feed"),
    el("div", { class: "grid", style: "margin-top:14px" },
      field("Check every (minutes)", number(n.poll_minutes, (v) => (n.poll_minutes = v), { min: 5 })),
      field("Hide after (hours)", number(n.max_age_hours, (v) => (n.max_age_hours = v), { min: 1 })),
      field("Headlines per feed", number(n.per_feed, (v) => (n.per_feed = v), { min: 1, max: 50 }), "So a busy feed can't crowd out the rest."),
      field("Turn the page every (seconds)", number(n.rotate_seconds, (v) => (n.rotate_seconds = v), { min: 5, max: 120 }))),
  ]);
}

function caretakerSection() {
  return section("Caretaker", "A local model that looks into trouble on its own and tells you what it found. It only reads unless you let it fix things below.", () => {
    const ct = draft.caretaker;
    return [
      el("div", { class: "grid" },
        el("div", {}, checkbox("Turn the caretaker on", ct.enabled, (v) => (ct.enabled = v)),
          checkbox("Let it fix things on its own (restart failed services, free disk space, rerun missed jobs)", ct.fixes, (v) => (ct.fixes = v))),
        field("Daily summary at", text(ct.daily_recap, (v) => (ct.daily_recap = v), { placeholder: "08:00" }),
          "Local time, 24-hour HH:MM.")),
    ];
  });
}

function housekeepingSection() {
  const dm = draft.deadman;
  const b = draft.backup;
  return section("Housekeeping", "Problems here show quietly in the wall's footer.", () => [
    el("div", { class: "grid" },
      field("Dead-man check address", text(dm.url, (v) => (dm.url = v.trim() || null), { placeholder: "https://hc-ping.com/…" }),
        "Garrix pings this while it runs, so a service like healthchecks.io can tell you when the wall box dies. Empty turns it off.", true),
      field("Ping every (seconds)", number(dm.every_seconds, (v) => (dm.every_seconds = v), { min: 30 })),
      field("Back up to folder", text(b.dir, (v) => (b.dir = v.trim() || null), { placeholder: "/mnt/nas/garrix" }),
        "Daily copy of garrix.toml and the error history. A mounted share keeps it off the Pi. Empty turns it off.", true),
      field("Backups to keep", number(b.keep, (v) => (b.keep = v), { min: 1, max: 365 }))),
  ]);
}

function advancedSection() {
  const i = draft.intervals;
  const t = draft.thresholds;
  return section("Advanced", "Timings and limits. The defaults suit most homelabs.", () => [
    el("div", { class: "grid" },
      field("Check servers every (s)", number(i.checks_seconds, (v) => (i.checks_seconds = v), { min: 1 })),
      field("Collect stats every (s)", number(i.metrics_seconds, (v) => (i.metrics_seconds = v), { min: 1 })),
      field("Down after missed checks", number(i.down_after, (v) => (i.down_after = v), { min: 1 })),
      field("SSH connect timeout (s)", number(i.ssh_connect_timeout, (v) => (i.ssh_connect_timeout = v), { min: 1 })),
      field("Command timeout (s)", number(i.command_timeout_seconds, (v) => (i.command_timeout_seconds = v), { min: 1 })),
      field("Warn at disk %", number(t.disk_warn_pct, (v) => (t.disk_warn_pct = v), { min: 1, max: 100, int: false })),
      field("Warn at memory %", number(t.mem_warn_pct, (v) => (t.mem_warn_pct = v), { min: 1, max: 100, int: false })),
      field("Warn at CPU %", number(t.cpu_warn_pct, (v) => (t.cpu_warn_pct = v), { min: 1, max: 100, int: false })),
      field("Listen on", text(draft.server.listen, (v) => (draft.server.listen = v)),
        "127.0.0.1:8080 for this machine only, 0.0.0.0:8080 on the Pi. Takes effect after a restart.")),
  ]);
}

// ---- load, dirty state, save ------------------------------------------------

function changed() {
  const dirty = SM.fingerprint(draft) !== SM.fingerprint(saved);
  const st = $("save-state");
  st.textContent = !meta.writable ? "Read-only (demo mode)" : dirty ? "Unsaved changes" : "No changes";
  st.className = dirty ? "state dirty" : "state";
  $("save").disabled = !dirty || !meta.writable;
  $("revert").disabled = !dirty;
}

function notice(kind, title, items) {
  const box = $("notices");
  box.replaceChildren();
  if (!title) return;
  box.append(el("div", { class: `notice ${kind}`, role: kind === "err" ? "alert" : "status" },
    el("strong", {}, title), items && items.length ? el("ul", {}, items.map((x) => el("li", {}, x))) : null));
  box.scrollIntoView({ block: "nearest" });
}

function render() {
  $("form").replaceChildren(displaySection(), serversSection(), errorsSection(), sportsSection(), githubSection(), newsSection(), caretakerSection(), housekeepingSection(), advancedSection());
  changed();
}

async function load() {
  try {
    const r = await fetch("/api/config");
    const body = await r.json();
    meta = body;
    saved = body.config;
    draft = structuredClone(saved);
    $("token-wrap").hidden = !body.needs_token;
    if (!body.writable) notice("warn", "Demo mode: you can look around, but settings can't be saved.");
    render();
  } catch (e) {
    notice("err", `Can't reach Garrix: ${e}`);
  }
}

function cleaned() {
  const out = SM.withCaretaker(structuredClone(draft), draft.caretaker);
  out.host = out.host.map(SM.cleanHost);
  out.checkin = out.checkin.map((j) => ({ ...j, name: j.name.trim(), host: j.host ? String(j.host).trim() || null : null }));
  out.github.repo = out.github.repo.map((r) => ({ name: r.name.trim(), branch: r.branch ? r.branch.trim() || null : null }));
  out.sports.team = out.sports.team.map((t) => ({ ...t, name: t.name.trim(), id: String(t.id).trim(), leagues: t.provider === "espn" ? t.leagues : [] }));
  return out;
}

async function save() {
  const cfg = cleaned();
  const quick = SM.quickProblems(cfg);
  if (quick.length) return notice("err", "Fix these first:", quick);
  $("save").disabled = true;
  $("save-state").textContent = "Saving…";
  const headers = { "content-type": "application/json" };
  const token = $("token").value.trim();
  if (token) headers.Authorization = `Bearer ${token}`;
  try {
    const r = await fetch("/api/config", { method: "POST", headers, body: JSON.stringify(cfg) });
    const body = await r.json().catch(() => ({}));
    if (r.status === 401 || r.status === 403) {
      notice("err", meta.needs_token ? "The token was missing or wrong." : "Saving is only allowed from the Garrix machine itself, or with a token (GARRIX_TOKEN).");
    } else if (!r.ok) {
      notice("err", "Not saved. Garrix found these problems:", body.problems || [`HTTP ${r.status}`]);
    } else {
      saved = cfg;
      draft = structuredClone(cfg);
      render();
      notice("ok", "Saved. The wall updates within a few seconds.",
        body.restart_needed ? ["The listen address changed: restart Garrix for that part to apply."] : []);
    }
  } catch (e) {
    notice("err", `Can't reach Garrix: ${e}`);
  }
  changed();
}

$("token").value = store.get("garrix-token");
$("token").addEventListener("change", (e) => store.set("garrix-token", e.target.value));
$("save").addEventListener("click", save);
$("revert").addEventListener("click", () => { draft = structuredClone(saved); notice(); render(); });
window.addEventListener("beforeunload", (e) => {
  if (draft && SM.fingerprint(draft) !== SM.fingerprint(saved)) e.preventDefault();
});
load();
