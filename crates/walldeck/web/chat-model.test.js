// Run: node --test crates/walldeck/web/*.test.js
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const CM = require("./chat-model.js");

test("parseSse handles events split across chunks", () => {
  const a = CM.parseSse('event: text\ndata: {"delta":"Hi"}\n\nevent: do');
  assert.deepEqual(a.events, [{ event: "text", data: { delta: "Hi" } }]);
  assert.ok(a.rest.startsWith("event: do"));
  const b = CM.parseSse(a.rest + "ne\ndata: {}\n\n");
  assert.deepEqual(b.events, [{ event: "done", data: {} }]);
  assert.equal(b.rest, "");
});

test("parseSse accepts CRLF line endings", () => {
  const r = CM.parseSse('event: text\r\ndata: {"delta":"x"}\r\n\r\n');
  assert.deepEqual(r.events, [{ event: "text", data: { delta: "x" } }]);
});

test("parseSse gives null data for invalid JSON", () => {
  const r = CM.parseSse("event: text\ndata: {nope\n\n");
  assert.deepEqual(r.events, [{ event: "text", data: null }]);
});

test("trimHistory keeps the newest, starts on a user message, cuts long content", () => {
  const msgs = Array.from({ length: 14 }, (_, i) => ({ role: i % 2 ? "assistant" : "user", content: `m${i}` }));
  const out = CM.trimHistory(msgs);
  assert.ok(out.length <= 12);
  assert.equal(out[0].role, "user");
  assert.deepEqual(out[out.length - 1], msgs[13 - 0]);
  const long = CM.trimHistory([{ role: "user", content: "x".repeat(5000) }]);
  assert.equal(long[0].content.length, 4000);
});

test("toolLine with and without a host", () => {
  assert.equal(CM.toolLine({ tool: "disk_usage", host: "pi" }), "looking at disk_usage on pi…");
  assert.equal(CM.toolLine({ tool: "disk_usage", host: null }), "looking at disk_usage…");
});
