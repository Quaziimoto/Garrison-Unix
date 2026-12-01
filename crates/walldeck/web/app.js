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
  $("clock").textContent = d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  $("date").textContent = d.toLocaleDateString([], { weekday: "long", month: "long", day: "numeric" });

  const off = !!state && !connected();
  $("offline").hidden = !off;
  if (off) $("offline-head").textContent = `No data from walldeck since ${WD.fmtClock(lastEventMs / 1000 + skew)}`;

  $("title").textContent = state ? `${state.title} · walldeck ${state.version}` : "walldeck";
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
  const narrow = WD.layout(state.panels.filter((x) => WD.IMPLEMENTED.includes(x))).columns !== "1fr";
  const cols = WD.gridColumns(state.hosts.length, narrow);
  tiles.style.gridTemplateColumns = `repeat(${cols}, minmax(0, 1fr))`;
  // three rows of tiles leave no room for bars: numbers on one line instead
  const rows = Math.ceil(state.hosts.length / cols);
  if (rows >= 3) tiles.classList.add("dense");
  // four rows: drop the secondary lines; status, reason and stale/down info stay
  if (rows >= 4) tiles.classList.add("tight");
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
  const m = WD.errorsModel(state, now());
  const p = el("section", `panel errors-panel${m.stale ? " stale" : ""}`);
  p.style.gridArea = "errors";
  const head = el("div", "panel-head");
  head.append(el("h2", null, "Errors"), el("span", m.count ? "aside new" : "aside", m.count ? `${m.count} new` : ""));
  p.append(head);

  const t = Date.now();
  for (const id of WD.freshIds(knownErrorIds, m.rows)) pulsing.set(id, t + 3000);
  knownErrorIds = new Set(m.rows.map((r) => r.id));

  const list = el("div", "err-list");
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
    if (r.count) top.append(el("span", "err-count", r.count));
    body.append(top, el("div", "err-msg", r.message), el("div", "err-when", r.when));
    row.append(ic, body);
    list.append(row);
  }
  if (m.more) list.append(el("div", "err-more", `+${m.more} more · walldeck errors or /admin`));
  p.append(list, el("div", `err-foot${m.footer.warn ? " warn" : ""}`, m.footer.text));
  return p;
}

const PANELS = { servers: serversPanel, errors: errorsPanel };

function renderGrid() {
  const grid = $("grid");
  if (!state) return grid.replaceChildren();
  const want = state.panels.filter((p) => WD.IMPLEMENTED.includes(p));
  const lay = WD.layout(want);
  grid.style.gridTemplateAreas = lay.areas;
  grid.style.gridTemplateColumns = lay.columns;
  grid.style.gridTemplateRows = lay.rows;
  grid.replaceChildren(...lay.shown.map((name) => PANELS[name]()));
}

function render() {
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
    skew = state.generated_at - Date.now() / 1000;
    render();
  });
  es.addEventListener("ping", (e) => {
    lastEventMs = Date.now();
    skew = Number(e.data) - Date.now() / 1000;
  });
  // EventSource reconnects by itself; the offline overlay covers the gap.
}

connect();
render();
setInterval(render, 1000);
