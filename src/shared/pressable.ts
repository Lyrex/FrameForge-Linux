import type { KeyboardEvent } from "react";

/**
 * Spread onto a clickable element that is not a `<button>` so the keyboard
 * reaches it. Enter and Space replay its own click, so the mouse handler
 * (which may sit on an ancestor) stays the only action.
 */
export const pressable = {
  role: "button",
  tabIndex: 0,
  onKeyDown(e: KeyboardEvent<HTMLElement>) {
    if (e.target !== e.currentTarget || (e.key !== "Enter" && e.key !== " ")) return;
    e.preventDefault();
    e.currentTarget.click();
  },
} as const;
