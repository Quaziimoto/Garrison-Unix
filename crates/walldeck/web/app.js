// walldeck TV page (phase 2 view: servers only). Renders whatever /api/events sends.
"use strict";

const WORD = { ok: "OK", warn: "WARN", down: "DOWN", unknown: "…" };
let state = null;
let lastMessage = 0;
// Server clock minus ours, so ages are right even if the TV box's clock drifts.
let skew = 0;

const $ = (id) => document.getElementById(id);
const nowUnix = () => Date.now() / 1000 + skew;

function ago(t) {
  if (t == null) return "never";
  const s = Math.max(0, Math.round(nowUnix() - t));
  if (s < 60) return `${s} s ago`;
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min ago`;
}

function since(t) {
  const s = Math.max(0, Math.round(nowUnix() - t));
  if (s < 3600) return `${Math.floor(s / 60)} min`;
  return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
}

function isStale(src) {
  if (!src || src.last_ok == null) return true;
  return nowUnix() - src.last_ok > src.interval_secs * 2;
}

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
}

function renderBar() {
  const bar = $("bar");
  const connected = Date.now() - lastMessage < 40000;
  document.body.classList.toggle("disconnected", !connected);
  if (!state || !connected) {
    bar.className = "bar";
    $("overall-dot").className = "dot";
    $("headline").textContent = state ? "No data from walldeck" : "Connecting…";
    $("updated").textContent = state ? `last update ${ago(state.generated_at)}` : "";
    return;
  }
  const hosts = state.hosts;
  const down = hosts.filter((h) => h.status === "down").length;
  const warn = hosts.filter((h) => h.status === "warn").length;
  bar.className = `bar ${state.overall}`;
  $("overall-dot").className = `dot ${state.overall}`;
  let text = "All systems normal";
  if (!hosts.length) text = "No hosts configured";
  else if (down) text = `${down} down` + (warn ? `, ${warn} warning${warn > 1 ? "s" : ""}` : "");
  else if (warn) text = `${warn} warning${warn > 1 ? "s" : ""}`;
  else if (state.overall === "unknown") text = "Checking…";
  $("headline").textContent = text;
  $("updated").textContent = `updated ${ago(state.generated_at)}`;
  $("demo").hidden = !state.demo;
  const ce = $("config-error");
  ce.hidden = !state.config_error;
  ce.textContent = state.config_error ? `Config not reloaded: ${state.config_error}` : "";
}

function renderTiles() {
  const box = $("tiles");
  box.replaceChildren();
  if (!state) return;
  for (const h of state.hosts) {
    const checks = state.sources[`checks:${h.name}`];
    const metrics = state.sources[`metrics:${h.name}`];
    const stale = isStale(checks);
    const t = el("div", `tile ${h.status}${stale ? " stale-hatch" : ""}`);
    const top = el("div", "top");
    top.append(el("span", `dot ${h.status}`), el("span", "name", h.name), el("span", "word", WORD[h.status]));
    t.append(top);
    if (h.status === "down" && h.down_since) {
      t.append(el("div", "reason", `Down for ${since(h.down_since)} · ${h.reason || ""}`));
    } else if (h.reason) {
      t.append(el("div", "reason", h.reason));
    }
    const m = h.metrics;
    if (m) {
      const stats = el("div", "stats");
      const stat = (label, v) => {
        const s = el("span");
        s.append(`${label} `, el("b", null, v));
        stats.append(s);
      };
      stat("CPU", m.cpu_pct == null ? "…" : `${Math.round(m.cpu_pct)}%`);
      stat("RAM", `${Math.round(m.mem_pct)}%`);
      const root = m.disks.find((d) => d.mount === "/") || m.disks[0];
      if (root) stat("Disk", `${Math.round(root.used_pct)}%`);
      t.append(stats);
    }
    const ageSrc = metrics && metrics.last_ok != null ? metrics : checks;
    const age = el("div", `age${stale ? " stale" : ""}`,
      stale ? `stale · no data since ${checks && checks.last_ok ? ago(checks.last_ok) : "start"}` : ago(ageSrc && ageSrc.last_ok));
    t.append(age);
    box.append(t);
  }
}

function render() {
  renderBar();
  renderTiles();
}

function tickClock() {
  $("clock").textContent = new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

function connect() {
  const es = new EventSource("/api/events");
  es.addEventListener("state", (e) => {
    state = JSON.parse(e.data);
    lastMessage = Date.now();
    skew = state.generated_at - Date.now() / 1000;
    render();
  });
  // EventSource reconnects by itself; keep the page honest meanwhile.
  es.onerror = () => renderBar();
}

connect();
tickClock();
setInterval(tickClock, 1000);
setInterval(render, 1000);
