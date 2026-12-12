// Run with: node --experimental-strip-types --test src/lib/settingsPersister.test.ts

import assert from "node:assert/strict";
import { test } from "node:test";
import { createSettingsPersister } from "./settingsPersister.ts";

type Snapshot = Record<string, unknown>;

// Stands in for invoke("save_settings", { json }).
function fakeInvoke(fail = false) {
  const sent: Snapshot[] = [];
  const send = async (json: string) => {
    sent.push(JSON.parse(json));
    if (fail) throw new Error("disk full");
  };
  return { sent, send };
}

const loaded: Snapshot = { textScale: 1, favorites: ["a"], tracked: [], modularWidth: 240 };

test("changing one setting sends only that key", async () => {
  const { sent, send } = fakeInvoke();
  const p = createSettingsPersister(send);
  p.commit(loaded);
  await p.commit({ ...loaded, textScale: 1.2 });
  assert.deepEqual(sent, [{ textScale: 1.2 }]);
});

test("the first commit after load is the baseline and sends nothing", async () => {
  const { sent, send } = fakeInvoke();
  const p = createSettingsPersister(send);
  await p.commit(loaded);
  await p.commit({ ...loaded });
  assert.deepEqual(sent, []);
});

test("values are compared by content, not identity", async () => {
  const { sent, send } = fakeInvoke();
  const p = createSettingsPersister(send);
  p.commit(loaded);
  await p.commit({ ...loaded, favorites: ["a"] });
  assert.deepEqual(sent, []);
});

test("applying a settings-updated reload does not send a save", async () => {
  const { sent, send } = fakeInvoke();
  const p = createSettingsPersister(send);
  p.commit(loaded);
  // Another window favorited "b"; this window re-renders with the file's value.
  const file = { ...loaded, favorites: ["a", "b"], windowX: 10 };
  p.reloaded(file);
  await p.commit({ ...loaded, favorites: ["a", "b"] });
  assert.deepEqual(sent, []);
});

test("a reload does not swallow a local change to another key", async () => {
  const { sent, send } = fakeInvoke();
  const p = createSettingsPersister(send);
  p.commit(loaded);
  p.reloaded({ ...loaded, favorites: ["a", "b"] });
  await p.commit({ ...loaded, favorites: ["a", "b"], textScale: 1.5 });
  assert.deepEqual(sent, [{ textScale: 1.5 }]);
});

test("a reload that changes nothing here does not swallow the next change", async () => {
  const { sent, send } = fakeInvoke();
  const p = createSettingsPersister(send);
  p.commit(loaded);
  p.reloaded({ ...loaded });
  await p.commit({ ...loaded, textScale: 2 });
  assert.deepEqual(sent, [{ textScale: 2 }]);
});

test("modularWidth is not diffed: drag frames are saved on release only", async () => {
  const { sent, send } = fakeInvoke();
  const p = createSettingsPersister(send);
  p.commit(loaded);
  await p.commit({ ...loaded, modularWidth: 300 });
  assert.deepEqual(sent, []);
  await p.save({ modularWidth: 300 });
  assert.deepEqual(sent, [{ modularWidth: 300 }]);
});

test("a direct save advances the baseline so the next commit does not resend it", async () => {
  const { sent, send } = fakeInvoke();
  const p = createSettingsPersister(send);
  p.commit(loaded);
  await p.save({ textScale: 3 });
  await p.commit({ ...loaded, textScale: 3 });
  assert.deepEqual(sent, [{ textScale: 3 }]);
});

test("a direct save resolves to whether its write landed", async () => {
  const p = createSettingsPersister(fakeInvoke().send);
  p.commit(loaded);
  assert.equal(await p.save({ textScale: 2 }), true);
  const failing = createSettingsPersister(fakeInvoke(true).send);
  failing.commit(loaded);
  assert.equal(await failing.save({ textScale: 2 }), false);
});

test("saves queued behind one in flight are coalesced without losing a key", async () => {
  const sent: Snapshot[] = [];
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const p = createSettingsPersister(async json => {
    sent.push(JSON.parse(json));
    if (sent.length === 1) await gate;
  });
  p.commit(loaded);
  const first = p.save({ textScale: 2 });
  await new Promise(resolve => setTimeout(resolve));
  assert.equal(sent.length, 1, "the first write is in flight");
  p.save({ favorites: ["x"] });
  const last = p.save({ textScale: 3 });
  release();
  await Promise.all([first, last]);
  assert.deepEqual(sent, [{ textScale: 2 }, { favorites: ["x"], textScale: 3 }]);
});

test("a failed save is retried on the next commit", async () => {
  const failing = fakeInvoke(true);
  const p = createSettingsPersister(failing.send);
  p.commit(loaded);
  await p.commit({ ...loaded, textScale: 2 });
  await p.commit({ ...loaded, textScale: 2, tracked: ["t"] });
  assert.deepEqual(failing.sent, [{ textScale: 2 }, { textScale: 2, tracked: ["t"] }]);
});

function gatedInvoke() {
  const sent: Snapshot[] = [];
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const send = async (json: string) => {
    sent.push(JSON.parse(json));
    if (sent.length === 1) await gate;
  };
  return { sent, send, release: () => release() };
}

test("a reload is refused while a write is pending and accepted once idle", async () => {
  const { send, release } = gatedInvoke();
  const p = createSettingsPersister(send);
  p.commit(loaded);
  p.commit({ ...loaded, textScale: 2 });
  assert.equal(p.reloaded({ ...loaded }), false);
  release();
  await p.idle();
  assert.equal(p.reloaded({ ...loaded, textScale: 2 }), true);
});

test("the echo of an earlier write cannot vouch for a value changed back", async () => {
  const { sent, send, release } = gatedInvoke();
  const p = createSettingsPersister(send);
  p.commit(loaded);
  p.commit({ ...loaded, textScale: 2 });
  await new Promise(resolve => setTimeout(resolve));
  p.commit({ ...loaded, textScale: 3 });
  p.reloaded({ ...loaded, textScale: 2 });
  const done = p.commit({ ...loaded, textScale: 2 });
  release();
  await done;
  await p.idle();
  assert.deepEqual(sent.at(-1), { textScale: 2 });
});
