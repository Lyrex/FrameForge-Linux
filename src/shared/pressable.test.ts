import assert from "node:assert/strict";
import { test } from "node:test";
import { pressable } from "./pressable.ts";

function press(key: string, fromChild = false) {
  let clicked = 0, prevented = false;
  const el = { click: () => { clicked++; } };
  pressable.onKeyDown({ key, target: fromChild ? {} : el, currentTarget: el, preventDefault: () => { prevented = true; } } as never);
  return { clicked, prevented };
}

test("Enter and Space click the element, other keys and keys from nested controls do not", () => {
  assert.deepEqual(press("Enter"), { clicked: 1, prevented: true });
  assert.deepEqual(press(" "), { clicked: 1, prevented: true });
  assert.deepEqual(press("a"), { clicked: 0, prevented: false });
  assert.deepEqual(press("Enter", true), { clicked: 0, prevented: false });
});
