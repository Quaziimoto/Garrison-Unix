// "Ask the caretaker" card on the settings page. The conversation lives only in memory.
"use strict";
(function () {
  const OFF = "The caretaker is off. Turn it on with [caretaker] enabled = true once the model service is installed (see README, 'Caretaker model').";
  const card = document.getElementById("chat-card");
  if (!card) return;

  function mk(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = text;
    return e;
  }

  function showOff() {
    card.replaceChildren(mk("h2", "", "Ask the caretaker"), mk("p", "empty", OFF));
  }

  function build() {
    let history = [];
    const list = mk("div", "chat-log");
    list.setAttribute("aria-live", "polite");
    const input = mk("textarea");
    input.rows = 3;
    input.maxLength = 4000;
    input.placeholder = "Ask about your servers, e.g. why is the disk on the NAS filling up?";
    input.setAttribute("aria-label", "Your question");
    const send = mk("button", "primary", "Send");
    send.type = "button";
    const status = mk("span", "chat-status", "");
    status.setAttribute("role", "status");
    const actions = mk("div", "chat-actions");
    actions.append(send, status);
    card.replaceChildren(
      mk("h2", "", "Ask the caretaker"),
      mk("p", "lead", "A model on this Pi looks at your servers (read-only) and answers in plain words."),
      list, input, actions);

    const setStatus = (msg, err) => {
      status.textContent = msg || "";
      status.className = err ? "chat-status err" : "chat-status";
    };
    const scroll = () => { list.scrollTop = list.scrollHeight; };

    async function ask() {
      const q = input.value.trim();
      if (!q) return;
      list.append(mk("div", "chat-msg user", q));
      input.value = "";
      send.disabled = true;
      setStatus("thinking…");
      const bubble = mk("div", "chat-msg assistant", "");
      let answer = "";
      let outcome = "ended"; // only a "done" event commits the exchange
      const headers = { "content-type": "application/json" };
      const token = (document.getElementById("token") || {}).value;
      if (token && token.trim()) headers.Authorization = `Bearer ${token.trim()}`;
      try {
        const r = await fetch("/api/caretaker/ask", {
          method: "POST", headers, body: JSON.stringify({ messages: CM.trimHistory([...history, { role: "user", content: q }]) }),
        });
        if (!r.ok) {
          const msg = (await r.text().catch(() => "")).trim();
          setStatus(msg || `The caretaker answered HTTP ${r.status}.`, true);
          outcome = "error";
        } else {
          const reader = r.body.getReader();
          const dec = new TextDecoder();
          let buf = "";
          let done = false;
          while (!done) {
            const { value, done: end } = await reader.read();
            buf += dec.decode(value || new Uint8Array(), { stream: !end });
            const parsed = CM.parseSse(buf);
            buf = parsed.rest;
            for (const ev of parsed.events) {
              const d = ev.data || {};
              if (ev.event === "tool") {
                list.append(mk("div", "chat-tool", CM.toolLine(d)));
              } else if (ev.event === "fix") {
                const f = CM.fixLine(d);
                list.append(mk("div", f.cls, f.text));
              } else if (ev.event === "text") {
                if (!bubble.isConnected) list.append(bubble);
                answer += d.delta || "";
                bubble.textContent = answer;
              } else if (ev.event === "error") {
                setStatus(d.message || "The caretaker hit an error.", true);
                outcome = "error";
              } else if (ev.event === "done") {
                if (outcome !== "error") outcome = "done";
                done = true;
              }
              scroll();
            }
            if (end) break;
          }
          if (outcome === "done") setStatus("");
          else if (outcome === "ended") setStatus("The caretaker stopped early.", true);
        }
      } catch (e) {
        setStatus("Can't reach Garrix.", true);
        outcome = "error";
      }
      history = CM.settle(history, q, answer, outcome);
      send.disabled = false;
      scroll();
    }

    send.addEventListener("click", ask);
    input.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && (e.ctrlKey || e.metaKey) && !send.disabled) { e.preventDefault(); ask(); }
    });
  }

  (async () => {
    try {
      const r = await fetch("/api/config");
      const body = await r.json();
      const on = body && body.config && body.config.caretaker && body.config.caretaker.enabled;
      card.hidden = false;
      if (on) build(); else showOff();
    } catch {
      /* settings.js already reports that Garrix is unreachable */
    }
  })();
})();
