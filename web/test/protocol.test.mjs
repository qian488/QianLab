import assert from "node:assert/strict";
import test from "node:test";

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
