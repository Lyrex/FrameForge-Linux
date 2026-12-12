import type { KeyboardEvent } from "react";

/** Enter and Space replay the element's own click, so a click handler on an ancestor runs too. */
export const pressable = {
  role: "button",
  tabIndex: 0,
  onKeyDown(e: KeyboardEvent<HTMLElement>) {
    if (e.target !== e.currentTarget || (e.key !== "Enter" && e.key !== " ")) return;
    e.preventDefault();
    e.currentTarget.click();
  },
} as const;
