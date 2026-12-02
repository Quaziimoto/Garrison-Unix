// Pure logic for the settings page chat box (no DOM). Tested from node.
"use strict";
(function (root) {
  /** Parse as many complete SSE events as `buffer` holds; `rest` is the unfinished tail. */
  function parseSse(buffer) {
    const text = buffer.replace(/\r\n?/g, "\n");
    const parts = text.split("\n\n");
    const rest = parts.pop();
    const events = [];
    for (const block of parts) {
      let event = "message";
      const data = [];
      for (const line of block.split("\n")) {
        if (line.startsWith("event:")) event = line.slice(6).trim();
        else if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
      }
      if (!data.length && event === "message") continue;
      let parsed = null;
      try { parsed = JSON.parse(data.join("\n")); } catch { parsed = null; }
      events.push({ event, data: parsed });
    }
    return { events, rest };
  }

  /** Newest messages that fit the server's limits, starting on a user message. */
  function trimHistory(messages, maxMessages = 12, maxChars = 4000) {
    const kept = messages.slice(-maxMessages);
    while (kept.length && kept[0].role !== "user") kept.shift();
    return kept.map((m) => ({ role: m.role, content: String(m.content).slice(0, maxChars) }));
  }

  function toolLine({ tool, host }) {
    return host ? `looking at ${tool} on ${host}…` : `looking at ${tool}…`;
  }

  const api = { parseSse, trimHistory, toolLine };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  else root.CM = api;
})(typeof window !== "undefined" ? window : globalThis);
