// Run with: node --experimental-strip-types --test src/lib/deferredWrite.test.ts

import assert from "node:assert/strict";
import { test } from "node:test";
import { deferredWrite } from "./deferredWrite.ts";

test("typing two digits writes the last value once after the delay", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const written: string[] = [];
  const write = deferredWrite<string>(v => written.push(v), 500);
  write.later("2");
  t.mock.timers.tick(200);
  write.later("25");
  t.mock.timers.tick(499);
  assert.deepEqual(written, []);
  t.mock.timers.tick(1);
  assert.deepEqual(written, ["25"]);
});

test("a write now supersedes a pending one, and flush writes a pending value exactly once", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const written: string[] = [];
  const write = deferredWrite<string>(v => written.push(v), 500);
  write.later("2");
  write.now("cleared");
  t.mock.timers.tick(1000);
  assert.deepEqual(written, ["cleared"]);
  write.later("3");
  write.flush();
  write.flush();
  t.mock.timers.tick(1000);
  assert.deepEqual(written, ["cleared", "3"]);
});
