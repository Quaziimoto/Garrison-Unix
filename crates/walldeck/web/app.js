// walldeck TV page: draws whatever /api/events says. Decisions live in logic.js.
"use strict";

const ICONS = {
  ok: '<circle cx="12" cy="12" r="9.5"/><path d="M7.5 12.5l3 3 6-6.5"/>',
  warn: '<path d="M12 3.5L22 20.5H2z"/><path d="M12 10v4.5"/><circle cx="12" cy="17.6" r=".6" fill="currentColor"/>',
  down: '<path d="M8 2.8h8l5.2 5.2v8L16 21.2H8L2.8 16V8z"/><path d="M9 9l6 6M15 9l-6 6"/>',
  unknown: '<circle cx="12" cy="12" r="9.5"/><path d="M12 7v5l3 2"/>',
  stale: '<circle cx="12" cy="12" r="9.5"/><path d="M12 7v5l3 2"/>',
};

function icon(kind) {
  return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${ICONS[kind] || ICONS.unknown}</svg>`;
}

let state = null;
let lastEventMs = 0;
let skew = 0; // server clock minus ours, seconds
let startedAt = null;
let knownErrorIds = null; // ids shown last render; null until the first
const pulsing = new Map(); // id -> time the pulse ends

const $ = (id) => document.getElementById(id);
const now = () => Date.now() / 1000 + skew;
const connected = () => Date.now() - lastEventMs < WD.OFFLINE_AFTER_MS;

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
}

function renderBar() {
  const sum = WD.summary(state, now(), connected());
  $("bar").className = `bar ${sum.level}`;
  $("sum-icon").innerHTML = icon(sum.level === "stale" ? "stale" : sum.level);
  $("sum-text").textContent = sum.text;
  $("demo").hidden = !(state && state.demo);

  const d = new Date();
  $("clock").textContent = WD.timeOf(d);
  $("date").textContent = d.toLocaleDateString([], { weekday: "long", month: "long", day: "numeric" });

  const off = !!state && !connected();
  $("offline").hidden = !off;
  if (off) $("offline-head").textContent = `No data from walldeck since ${WD.fmtClock(lastEventMs / 1000 + skew)}`;

  $("title").textContent = state ? `${state.display.title} · walldeck ${state.version}` : "walldeck";
  const chores = state ? WD.housekeeping(state) : null;
  $("chores").hidden = !chores;
  $("chores").textContent = chores || "";
  $("heartbeat").textContent = state ? `updated ${WD.fmtAgo(now() - state.generated_at)}` : "";

  const ce = $("config-error");
  ce.hidden = !(state && state.config_error);
  ce.textContent = state && state.config_error ? `walldeck.toml not reloaded, still using the last good one:\n${state.config_error}` : "";
}

function renderBanner() {
  const items = state ? WD.banner(state, now()) : [];
  const b = $("banner");
  b.hidden = !items.length;
  b.replaceChildren(...items.map((i) => {
    const row = el("div", "b-item");
    row.innerHTML = icon("down");
    const strong = el("b", null, i.name);
    row.append(strong, ` ${i.text}`);
    return row;
  }));
}

function meterRow(box, m, spark) {
  const lvl = m.level === "warn" ? " meter-warn" : "";
  // label, picture and value stay together when compact tiles wrap them onto lines
  const pair = el("span", "m-pair");
  pair.append(el("span", `m-label${lvl}`, m.label));
  if (spark && spark.length > 1) {
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    svg.setAttribute("class", `m-spark${lvl}`);
    svg.setAttribute("viewBox", "0 0 100 30");
    svg.setAttribute("preserveAspectRatio", "none");
    const p = document.createElementNS(ns, "path");
    p.setAttribute("d", WD.sparkPath(spark, 100, 30));
    svg.append(p);
    pair.append(svg);
  } else {
    const bar = el("span", `m-bar${lvl}`);
    const fill = el("i");
    fill.style.width = `${Math.min(100, Math.max(0, m.pct)).toFixed(1)}%`;
    bar.append(fill);
    pair.append(bar);
  }
  pair.append(el("span", `m-val${lvl}`, `${Math.round(m.pct)}%`));
  box.append(pair);
}

function serversPanel() {
  const p = el("section", "panel");
  p.style.gridArea = "servers";
  const head = el("div", "panel-head");
  head.append(el("h2", null, "Servers"), el("span", "aside", `${state.hosts.length} hosts`));
  const tiles = el("div", "tiles");
  const lay = WD.layout(WD.visiblePanels(state), state.display.servers_width);
  const narrow = lay.serversShareRow;
  const cols = WD.gridColumns(state.hosts.length, narrow);
  tiles.style.gridTemplateColumns = `repeat(${cols}, minmax(0, 1fr))`;
  // three rows of tiles leave no room for bars: numbers on one line instead
  const density = WD.tileDensity(state.hosts.length, cols, lay.githubUnderServers);
  if (density) tiles.classList.add(...density.split(" "));
  for (const h of state.hosts) {
    const m = WD.tileModel(h, state, now());
    const t = el("div", `tile ${m.status}${m.stale ? " stale" : ""}`);
    const head2 = el("div", "t-head");
    head2.innerHTML = icon(m.stale ? "stale" : m.status);
    head2.append(el("span", "t-name", m.name), el("span", "t-word", m.stale ? "STALE" : m.word));
    t.append(head2);
    if (m.reason) t.append(el("div", "t-reason", m.reason));
    if (m.note) t.append(el("div", "t-note", m.note));
    if (m.meters.length) {
      const box = el("div", "t-meters");
      for (const meter of m.meters) meterRow(box, meter, meter.label === "CPU" ? m.spark : null);
      t.append(box);
    }
    t.append(el("div", "t-foot", m.footer));
    tiles.append(t);
  }
  p.append(head, tiles);
  return p;
}

function errorsPanel() {
  // sharing a column with sports (two-column layout) leaves room for two compact rows
  const lay = WD.layout(WD.visiblePanels(state), state.display.servers_width);
  const fit = WD.errorRowsFor(lay, state);
  const withSports = fit.compact;
  const m = WD.errorsModel(state, now(), fit.rows);
  const p = el("section", `panel errors-panel${m.stale ? " stale" : ""}`);
  p.style.gridArea = "errors";
  const head = el("div", "panel-head");
  const shown = m.more ? ` · newest ${m.rows.length}` : "";
  head.append(el("h2", null, "Errors"), el("span", m.count ? "aside new" : "aside", m.count ? `${m.count} new${withSports ? shown : ""}` : ""));
  p.append(head);

  const t = Date.now();
  for (const id of WD.freshIds(knownErrorIds, m.rows)) pulsing.set(id, t + 3000);
  knownErrorIds = new Set(m.rows.map((r) => r.id));

  const list = el("div", withSports ? "err-list compact" : "err-list");
  if (!m.rows.length) {
    const calm = el("div", "err-calm");
    calm.innerHTML = icon("ok");
    calm.append(el("span", null, "No new errors"));
    list.append(calm);
  }
  for (const r of m.rows) {
    const pulse = (pulsing.get(r.id) || 0) > t;
    const row = el("div", `err-row ${r.level}${pulse ? " pulse" : ""}`);
    const ic = el("span", "err-icon");
    ic.innerHTML = icon(r.level === "warning" ? "warn" : "down");
    const body = el("div", "err-body");
    const top = el("div", "err-top");
    top.append(el("span", "err-where", r.where));
    if (withSports) top.append(el("span", "err-when", r.lastSeen));
    if (r.count) top.append(el("span", "err-count", r.count));
    body.append(top, el("div", "err-msg", r.message));
    if (!withSports) body.append(el("div", "err-when", r.when));
    row.append(ic, body);
    list.append(row);
  }
  if (m.more && !withSports) list.append(el("div", "err-more", `+${m.more} more · walldeck errors or /admin`));
  p.append(list);
  // beside sports there's only room for the footer when it has something to warn about
  if (!withSports || m.footer.warn) p.append(el("div", `err-foot${m.footer.warn ? " warn" : ""}`, m.footer.text));
  return p;
}

/** A team's logo, or its initials in a circle until the logo is cached. */
function badge(side, cls) {
  const b = el("span", `badge-team ${cls || ""}`);
  if (side && side.logo) {
    const img = el("img");
    img.src = side.logo;
    img.alt = "";
    img.onerror = () => { b.replaceChildren(side.short.slice(0, 4)); b.classList.add("mono"); };
    b.append(img);
  } else {
    b.classList.add("mono");
    b.textContent = side ? side.short.slice(0, 4) : "?";
  }
  return b;
}

// The page redraws every second; the sports panel is reused while it shows the same thing,
// so logos aren't recreated (and re-decoded, which flickers) each time.
let sportsCache = { key: null, el: null };

function sportsPanel() {
  const m = WD.sportsModel(state, now());
  const key = JSON.stringify(m);
  if (key === sportsCache.key && sportsCache.el) return sportsCache.el;
  const p = el("section", "panel sports-panel");
  p.style.gridArea = "sports";
  const head = el("div", "panel-head");
  head.append(el("h2", null, "Sports"), el("span", "aside", m.broken.length ? `can't update ${m.broken.join(", ")}` : ""));
  if (m.broken.length) head.lastChild.classList.add("warn-text");
  p.append(head);

  if (m.card) {
    const c = m.card;
    const card = el("div", `game-card ${c.kind}`);
    const side = (s) => {
      const box = el("div", `gc-side${s.ours ? " ours" : ""}`);
      box.append(badge(s, "big"), el("div", "gc-name", s.name));
      return box;
    };
    const mid = el("div", "gc-mid");
    if (c.kind === "live") {
      mid.append(el("span", "live-pill", "LIVE"),
        el("div", "gc-score", `${c.away.score ?? 0} – ${c.home.score ?? 0}`),
        el("div", "gc-when", c.when));
    } else {
      mid.append(el("div", "gc-at", "@"), el("div", "gc-when", c.when));
      if (c.countdown) mid.append(el("div", "gc-count", c.countdown));
    }
    const comp = el("div", "gc-comp", c.competition + (c.detail ? ` · ${c.detail}` : ""));
    const row = el("div", "gc-row");
    row.append(side(c.away), mid, side(c.home));
    card.append(comp, row);
    p.append(card);
  }

  const list = el("div", "team-list");
  for (const r of m.rows) {
    const line = el("div", `team-line ${r.kind}`);
    line.append(badge({ short: r.short, logo: r.logo }, "small"), el("span", "tl-name", r.name),
      el("span", "tl-text", r.text), el("span", "tl-sub", r.sub));
    list.append(line);
  }
  p.append(list);
  sportsCache = { key, el: p };
  return p;
}

const CI_ICON = { passing: "ok", failing: "down", running: "unknown", cancelled: "unknown", none: "unknown", error: "warn" };

function githubPanel() {
  const m = WD.githubModel(state, now());
  const p = el("section", `panel github-panel${m.broken ? " stale" : ""}`);
  p.style.gridArea = "github";
  const head = el("div", "panel-head");
  head.append(el("h2", null, "GitHub"), el("span", m.failing ? "aside new" : "aside", m.failing ? `${m.failing} failing` : ""));
  p.append(head);
  const list = el("div", "gh-list");
  for (const r of m.rows) {
    const row = el("div", `gh-row ${r.state}`);
    const ic = el("span", "gh-icon");
    ic.innerHTML = icon(CI_ICON[r.state] || "unknown");
    row.append(ic, el("span", "gh-repo", r.repo), el("span", "gh-word", r.word), el("span", "gh-when", r.when));
    if (r.detail) row.append(el("span", "gh-detail", r.detail));
    list.append(row);
  }
  if (!m.rows.length) list.append(el("div", "gh-note", "No repos yet. Add them in Settings."));
  p.append(list);
  const foot = el("div", "gh-foot");
  for (const pr of m.prs) foot.append(el("div", `gh-pr ${pr.kind}`, pr.text));
  if (m.broken) foot.append(el("div", "gh-pr warn-text", `Can't reach GitHub: ${m.error}`));
  else if (m.note) foot.append(el("div", "gh-note", m.note));
  p.append(foot);
  return p;
}

/** Headlines per page: two two-line headlines in the three-column layout, three elsewhere. */
const newsPerPage = (lay) => (lay.threeColumns ? 2 : 3);

function newsPanel() {
  const lay = WD.layout(WD.visiblePanels(state), state.display.servers_width);
  const m = WD.newsModel(state, now(), newsPerPage(lay));
  const p = el("section", `panel news-panel${m.broken ? " stale" : ""}`);
  p.style.gridArea = "news";
  const head = el("div", "panel-head");
  head.append(el("h2", null, "News"), el("span", "aside", m.pages > 1 ? `${m.page + 1} / ${m.pages}` : ""));
  p.append(head);
  const list = el("div", "news-list");
  for (const h of m.items) {
    const row = el("div", "news-row");
    row.append(el("span", `news-tag ${h.topic}`, h.label), el("span", "news-title", h.title),
      el("span", "news-meta", `${h.source} · ${h.ago}`));
    list.append(row);
  }
  if (!m.items.length) list.append(el("div", "gh-note", m.broken ? "" : "No headlines yet."));
  p.append(list);
  if (m.note) p.append(el("div", `err-foot${m.note.warn ? " warn" : ""}`, m.note.text));
  return p;
}

const MAX_CARETAKER_ROWS = 5;

function caretakerPanel() {
  const lay = WD.layout(WD.visiblePanels(state), state.display.servers_width);
  const cap = lay.caretakerUnderErrors ? 2 : MAX_CARETAKER_ROWS;
  const m = WD.caretakerModel(state, now(), cap);
  const p = el("section", "panel caretaker-panel");
  p.style.gridArea = "caretaker";
  const head = el("div", "panel-head");
  const view = WD.caretakerView(m, !!lay.caretakerUnderErrors);
  const aside = el("span", view.aside.warn ? "aside warn" : "aside", view.aside.text);
  head.append(el("h2", null, "Caretaker"), aside);
  p.append(head);
  const list = el("div", view.compact ? "err-list care-list compact" : "err-list care-list");
  const rows = [...m.waiting.map((r) => [r, true]), ...m.recent.map((r) => [r, false])];
  if (!rows.length) {
    const calm = el("div", "err-calm");
    calm.innerHTML = icon("ok");
    calm.append(el("span", null, "Nothing needs you"));
    list.append(calm);
  }
  for (const [r, waiting] of rows) {
    const row = el("div", `err-row care-row${waiting ? " waiting" : ""}`);
    const body = el("div", "err-body");
    const top = el("div", "err-top");
    top.append(el("span", "err-where", r.host));
    if (r.tag) top.append(el("span", `care-tag ${r.outcome}`, r.tag));
    top.append(el("span", "err-when", r.when));
    body.append(top, el("div", "err-msg", r.line));
    row.append(body);
    list.append(row);
  }
  if (m.more && !view.compact) list.append(el("div", "err-more", `+${m.more} more waiting · walldeck incidents`));
  p.append(list);
  for (const text of view.footers) p.append(el("div", "err-foot", text));
  return p;
}

const PANELS = { servers: serversPanel, errors: errorsPanel, caretaker: caretakerPanel, sports: sportsPanel, github: githubPanel, news: newsPanel };

function renderGrid() {
  const grid = $("grid");
  if (!state) return grid.replaceChildren();
  const want = WD.visiblePanels(state);
  const lay = WD.layout(want, state.display.servers_width);
  grid.style.gridTemplateAreas = lay.areas;
  grid.style.gridTemplateColumns = lay.columns;
  grid.style.gridTemplateRows = lay.rows;
  grid.replaceChildren(...lay.shown.map((name) => PANELS[name]()));
}

/** Text size and clock format from display settings. The page is designed at 1920×1080;
 *  scaling draws it at that size divided by the scale, then zooms it to fill the screen. */
function applyDisplay() {
  const d = state ? state.display : null;
  WD.setClock(d ? d.clock : "12h");
  const s = d && d.scale ? d.scale : 1;
  const [dx, dy] = WD.pixelShift(now(), !d || d.pixel_shift !== false);
  const screen = $("screen");
  screen.style.width = `${100 / s}vw`;
  screen.style.height = `${100 / s}vh`;
  screen.style.transform = `translate(${dx}px, ${dy}px)${s === 1 ? "" : ` scale(${s})`}`;
  screen.style.transformOrigin = "top left";
}

function render() {
  applyDisplay();
  renderBar();
  renderBanner();
  renderGrid();
}

function connect() {
  const es = new EventSource("/api/events");
  es.addEventListener("state", (e) => {
    const next = JSON.parse(e.data);
    // walldeck restarted (maybe upgraded): load the new page code
    if (startedAt !== null && next.started_at !== startedAt) return location.reload();
    startedAt = next.started_at;
    state = next;
    lastEventMs = Date.now();
    safeRender();
  });
  es.addEventListener("ping", (e) => {
    lastEventMs = Date.now();
    skew = Number(e.data) - Date.now() / 1000;
  });
  // EventSource reconnects by itself; the offline overlay covers the gap.
}

// A bug in this page must never look like a quiet, healthy wall: say so on screen.
let pageError = null;
window.addEventListener("error", (e) => showPageError(e.message + (e.lineno ? ` (line ${e.lineno})` : "")));
window.addEventListener("unhandledrejection", (e) => showPageError(String(e.reason)));
function showPageError(msg) {
  pageError = msg;
  const ce = $("config-error");
  ce.hidden = false;
  ce.textContent = `This page hit an error and may be out of date: ${msg}`;
}

const loadedAt = Date.now();

function safeRender() {
  if (WD.reloadDue(loadedAt, Date.now())) return location.reload();
  try {
    render();
  } catch (e) {
    showPageError(`${e.message}${e.stack ? " @ " + e.stack.split("\n")[1]?.trim() : ""}`);
  }
}

connect();
safeRender();
setInterval(safeRender, 1000);
