import assert from "node:assert/strict";
import test from "node:test";

import { parseEvents } from "../playground/events.js";
import { normalizeRenderEvent } from "../renderer/index.js";

test("normalizes qian run --json clear args", () => {
  const source = { type: "render.clear", args: [0.025, 0.035, 0.07, 1] };
  const normalized = normalizeRenderEvent(source);

  assert.deepEqual(normalized, {
    type: "render.clear",
    args: [0.025, 0.035, 0.07, 1],
    color: [0.025, 0.035, 0.07, 1],
  });
  assert.deepEqual(source, { type: "render.clear", args: [0.025, 0.035, 0.07, 1] });
});

test("normalizes qian render args for a complete scene", () => {
  const events = [
    { type: "render.clear", args: [0, 0, 0, 1] },
    { type: "render.cube", args: [0, 0, 0, 2] },
    { type: "render.rotate", args: [1, 0, 1, 0] },
    { type: "render.color", args: [1, 0, 1, 1, 1] },
  ];

  assert.deepEqual(events.map(normalizeRenderEvent), [
    { type: "render.clear", args: [0, 0, 0, 1], color: [0, 0, 0, 1] },
    { type: "render.cube", args: [0, 0, 0, 2], position: [0, 0, 0], size: 2 },
    { type: "render.rotate", args: [1, 0, 1, 0], id: 1, rotation: [0, 1, 0] },
    { type: "render.color", args: [1, 0, 1, 1, 1], id: 1, color: [0, 1, 1, 1] },
  ]);
});

test("supports short event aliases and preserves named fields", () => {
  assert.deepEqual(
    normalizeRenderEvent({ type: "cube", args: [1, 2, 3, 4], frame: 7 }),
    { type: "cube", args: [1, 2, 3, 4], frame: 7, position: [1, 2, 3], size: 4 },
  );

  const named = { type: "render.cube", position: [1, 2, 3], size: 4 };
  assert.strictEqual(normalizeRenderEvent(named), named);
});

test("ignores unknown event types without changing them", () => {
  const event = { type: "vm.step", args: [4, 0, 0] };
  assert.strictEqual(normalizeRenderEvent(event), event);
});

test("normalizes movement for an existing cube", () => {
  assert.deepEqual(
    normalizeRenderEvent({ type: "render.move", args: [2, -2, 0, 1] }),
    { type: "render.move", args: [2, -2, 0, 1], id: 2, position: [-2, 0, 1] },
  );
});

test("parses CLI NDJSON, including a response with only one event", () => {
  const first = { type: "render.present", args: [] };
  const state = { type: "vm.state", status: "paused", instructions: 1 };
  assert.deepEqual(parseEvents(`${JSON.stringify(first)}\r\n\r\n${JSON.stringify(state)}\r\n`), [first, state]);
  assert.deepEqual(parseEvents(JSON.stringify(state)), [state]);
});

test("parses JSON arrays and event envelopes", () => {
  const events = [{ type: "render.cube", position: [0, 0, 0] }];
  assert.deepEqual(parseEvents(JSON.stringify(events)), events);
  assert.deepEqual(parseEvents(JSON.stringify({ events })), events);
});

test("reports malformed input instead of replaying a partial scene", () => {
  assert.throws(() => parseEvents('{"type":"render.present"}\nhello\n'), /第 2 条/);
  assert.throws(() => parseEvents('[{"type":"render.present"}, null]'), /请输入事件数组/);
});
