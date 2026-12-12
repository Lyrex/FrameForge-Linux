import assert from "node:assert/strict";
import { test } from "node:test";
import { getTopModal, openModal } from "./useModal.ts";

const fakeDialog = () => ({ open: false, showModal() { this.open = true; }, close() { this.open = false; } }) as unknown as HTMLDialogElement;
const fakeOpener = (isConnected: boolean) => ({ isConnected, focused: 0, focus() { this.focused++; } });

test("closing a modal returns focus to the element that opened it", () => {
  const dialog = fakeDialog();
  const opener = fakeOpener(true);
  const close = openModal(dialog, opener as unknown as Element);
  assert.equal(dialog.open, true);
  assert.equal(getTopModal(), dialog);
  close();
  assert.equal(dialog.open, false);
  assert.equal(getTopModal(), null);
  assert.equal(opener.focused, 1);
});

test("an opener that left the page is not refocused", () => {
  const opener = fakeOpener(false);
  openModal(fakeDialog(), opener as unknown as Element)();
  assert.equal(opener.focused, 0);
});
