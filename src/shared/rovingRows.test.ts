// Run with: node --experimental-strip-types --test src/shared/rovingRows.test.ts

import assert from "node:assert/strict";
import { test } from "node:test";
import { rowStep } from "./rovingRows.ts";

test("arrows move one row and stop at the ends, Home and End jump, other keys pass", () => {
  assert.equal(rowStep("ArrowDown", 0, 3), 1);
  assert.equal(rowStep("ArrowDown", 2, 3), 2);
  assert.equal(rowStep("ArrowUp", 1, 3), 0);
  assert.equal(rowStep("ArrowUp", 0, 3), 0);
  assert.equal(rowStep("Home", 2, 3), 0);
  assert.equal(rowStep("End", 0, 3), 2);
  assert.equal(rowStep("Tab", 1, 3), null);
  assert.equal(rowStep("ArrowLeft", 1, 3), null);
});
