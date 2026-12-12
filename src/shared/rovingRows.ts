import { useLayoutEffect, useRef, type FocusEvent, type KeyboardEvent } from "react";

const ROW = "[data-row]";
const CONTROLS = "button, input, select, textarea, a[href]";

export function rowStep(key: string, index: number, count: number): number | null {
  switch (key) {
    case "ArrowDown": return Math.min(index + 1, count - 1);
    case "ArrowUp": return Math.max(index - 1, 0);
    case "Home": return 0;
    case "End": return count - 1;
    default: return null;
  }
}

// An item is a direct child of the list. A plan item wraps its row with controls and inputs beside it.
const itemsOf = (list: HTMLElement | null) => [...list?.children ?? []] as HTMLElement[];
const rowOf = (item: HTMLElement) => item.matches(ROW) ? item : item.querySelector<HTMLElement>(ROW);

function activate(items: HTMLElement[], active: HTMLElement | undefined) {
  for (const item of items) {
    const tabIndex = item === active ? 0 : -1;
    const row = rowOf(item);
    if (row) row.tabIndex = tabIndex;
    for (const control of item.querySelectorAll<HTMLElement>(CONTROLS)) control.tabIndex = tabIndex;
  }
}

/**
 * Makes a row list one tab stop. Tab reaches the active row and that row's own controls, and the
 * arrows, Home and End move between rows. Each row marks itself with `data-row`.
 */
export function useRovingRows<T extends HTMLElement>() {
  const ref = useRef<T>(null);
  // Rows come and go with every filter and edit, so each render re-picks the tab stop once the active row has left.
  useLayoutEffect(() => {
    const items = itemsOf(ref.current);
    activate(items, items.find(item => rowOf(item)?.tabIndex === 0) ?? items[0]);
  });
  return {
    ref,
    onFocus: (e: FocusEvent) => {
      const items = itemsOf(ref.current);
      activate(items, items.find(item => item.contains(e.target as Node)));
    },
    onKeyDown: (e: KeyboardEvent) => {
      const rows = itemsOf(ref.current).map(rowOf);
      // Keys pressed in a control stay with it, so an allowance input keeps its arrows.
      const index = rows.indexOf(e.target as HTMLElement);
      const next = index === -1 ? null : rowStep(e.key, index, rows.length);
      if (next == null) return;
      e.preventDefault();
      rows[next]?.focus();
    },
  };
}
