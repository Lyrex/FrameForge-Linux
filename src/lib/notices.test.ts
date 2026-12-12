// Run with: node --experimental-strip-types --test src/lib/notices.test.ts

import assert from "node:assert/strict";
import { test } from "node:test";
import { createNoticeStore } from "./notices.ts";

const messages = (store: ReturnType<typeof createNoticeStore>) => store.getSnapshot().map(n => n.message);

test("a pushed notice is visible until it auto-dismisses", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const store = createNoticeStore();
  store.error("Save failed: disk full");
  assert.deepEqual(store.getSnapshot().map(n => [n.level, n.message]), [["error", "Save failed: disk full"]]);
  t.mock.timers.tick(5_000);
  assert.deepEqual(messages(store), ["Save failed: disk full"]);
  t.mock.timers.tick(10_000);
  assert.deepEqual(messages(store), []);
});

test("info notices leave sooner than errors", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const store = createNoticeStore();
  store.info("Copied");
  store.error("Failed");
  t.mock.timers.tick(6_000);
  assert.deepEqual(messages(store), ["Failed"]);
});

test("closing a notice removes it and notifies subscribers", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const store = createNoticeStore();
  let calls = 0;
  store.subscribe(() => calls++);
  store.error("a");
  store.error("b");
  const [first] = store.getSnapshot();
  store.dismiss(first.id);
  assert.deepEqual(messages(store), ["b"]);
  assert.equal(calls, 3);
});

test("only the newest notices stay visible past the cap", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const store = createNoticeStore();
  for (const m of ["1", "2", "3", "4", "5"]) store.error(m);
  assert.deepEqual(messages(store), ["3", "4", "5"]);
});

test("a repeated message refreshes the visible notice instead of stacking", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const store = createNoticeStore();
  store.error("Settings could not be saved");
  t.mock.timers.tick(10_000);
  store.error("Settings could not be saved");
  assert.equal(store.getSnapshot().length, 1);
  t.mock.timers.tick(10_000);
  assert.equal(store.getSnapshot().length, 1);
  t.mock.timers.tick(5_000);
  assert.equal(store.getSnapshot().length, 0);
});
