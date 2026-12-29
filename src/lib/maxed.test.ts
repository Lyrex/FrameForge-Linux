import assert from "node:assert/strict";
import { test } from "node:test";
import { isMaxed } from "./maxed.ts";

test("gear is maxed at its own cap, and never-scanned gear is not", () => {
  assert.equal(isMaxed({ masterable: true, max_level_cap: 30 }, 30), true);
  assert.equal(isMaxed({ masterable: true, max_level_cap: 40 }, 30), false);
  assert.equal(isMaxed({ masterable: true, max_level_cap: 30 }), false);
});

test("a mod is maxed by one copy at its max rank", () => {
  assert.equal(isMaxed({ fusion_limit: 10 }, 0, [{ rank: 10, count: 1 }, { rank: 0, count: 4 }]), true);
  assert.equal(isMaxed({ fusion_limit: 10 }, 0, [{ rank: 9, count: 1 }]), false);
  assert.equal(isMaxed({ fusion_limit: 10 }), false);
});

test("an item without a rank matches neither filter", () => {
  assert.equal(isMaxed({ masterable: false, max_level_cap: null }), null);
});
