// Run: node --test crates/garrix/web/*.test.js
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
  assert.deepEqual(out[out.length - 1], msgs[13]);
  const long = CM.trimHistory([{ role: "user", content: "x".repeat(5000) }]);
  assert.equal(long[0].content.length, 4000);
});

test("toolLine with and without a host", () => {
  assert.equal(CM.toolLine({ tool: "disk_usage", host: "pi" }), "looking at disk_usage on pi…");
  assert.equal(CM.toolLine({ tool: "disk_usage", host: null }), "looking at disk_usage…");
});

test("fixLine shows what a fix did, and its class says if it worked", () => {
  assert.deepEqual(CM.fixLine({ line: "restarted nginx.service on rhel: ok", ok: true }),
    { text: "restarted nginx.service on rhel: ok", cls: "chat-tool chat-fix" });
  assert.deepEqual(CM.fixLine({ line: "restart_unit on rhel: refused: fixes are turned off", ok: false }),
    { text: "restart_unit on rhel: refused: fixes are turned off", cls: "chat-tool chat-fix bad" });
  assert.deepEqual(CM.fixLine({}), { text: "a fix was called", cls: "chat-tool chat-fix bad" });
});

test("parseSse holds a trailing CR until the next chunk", () => {
  const a = CM.parseSse("data: a\r");
  assert.deepEqual(a.events, []);
  const b = CM.parseSse(a.rest + "\n\r\n");
  assert.deepEqual(b.events, [{ event: "message", data: null }]);
  assert.equal(b.rest, "");
  const c = CM.parseSse('event: text\ndata: {"delta":"x"}\r');
  assert.deepEqual(c.events, []);
  assert.deepEqual(CM.parseSse(c.rest + "\n\r\n").events, [{ event: "text", data: { delta: "x" } }]);
});

test("parseSse: event without data, and multi-line data is joined", () => {
  assert.deepEqual(CM.parseSse("event: done\n\n").events, [{ event: "done", data: null }]);
  assert.deepEqual(CM.parseSse('event: text\ndata: {"delta":\ndata: "y"}\n\n').events,
    [{ event: "text", data: { delta: "y" } }]);
});

test("trimHistory drops a leading assistant message", () => {
  const msgs = [
    { role: "assistant", content: "a" }, { role: "user", content: "u" }, { role: "assistant", content: "b" },
  ];
  assert.deepEqual(CM.trimHistory(msgs), msgs.slice(1));
  const many = Array.from({ length: 13 }, (_, i) => ({ role: i % 2 ? "assistant" : "user", content: `m${i}` }));
  assert.equal(CM.trimHistory(many)[0].role, "user"); // slice(-12) starts on an assistant
});

test("settle commits only on done", () => {
  const h = [{ role: "user", content: "q0" }, { role: "assistant", content: "a0" }];
  assert.deepEqual(CM.settle(h, "q1", "a1", "done"), [...h, { role: "user", content: "q1" }, { role: "assistant", content: "a1" }]);
  assert.deepEqual(CM.settle(h, "q1", "", "done"), [...h, { role: "user", content: "q1" }]);
  assert.deepEqual(CM.settle(h, "q1", "partial", "error"), h);
  assert.deepEqual(CM.settle(h, "q1", "", "ended"), h);
  assert.deepEqual(CM.settle(h, "q1", "partial", "ended"), h);
  assert.notEqual(CM.settle(h, "q1", "x", "error"), h);
});
