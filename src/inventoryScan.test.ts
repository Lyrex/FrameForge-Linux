import { test } from "node:test";
import assert from "node:assert/strict";
import { applyKeyed, keepIfSame, nextLastScanAt } from "./inventoryScan.ts";

test("last scan follows the cache replay, ignores heartbeats, and moves on a live full pass", () => {
  let at = nextLastScanAt(null, { is_full_pass: true, scanned_at: 1000 });
  assert.equal(at, 1000);
  at = nextLastScanAt(at, { is_full_pass: false, scanned_at: 5000 });
  assert.equal(at, 1000);
  at = nextLastScanAt(at, { is_full_pass: true, scanned_at: 6000 });
  assert.equal(at, 6000);
});

test("a replay from a cache without a scan time shows no scan", () => {
  assert.equal(nextLastScanAt(null, { is_full_pass: true, scanned_at: null }), null);
});

test("a full-pass replay replaces keyed state, a partial pass merges", () => {
  assert.deepEqual(applyKeyed({ a: 1, b: 2 }, { c: 3 }, true), { c: 3 });
  assert.deepEqual(applyKeyed({ a: 1 }, { c: 3 }, false), { a: 1, c: 3 });
  assert.deepEqual(applyKeyed({ a: 1 }, {}, false), { a: 1 });
});

test("a repeated payload keeps the previous object and a changed one replaces it", () => {
  const prev = { a: { total: 1 } };
  assert.equal(keepIfSame(prev, { a: { total: 1 } }), prev);
  const next = { a: { total: 2 } };
  assert.equal(keepIfSame(prev, next), next);
});
