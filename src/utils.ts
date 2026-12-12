import type { WfmItem } from "./types/market";

/** Format a number with locale-appropriate separators (e.g. 1234 → "1,234"). */
export function fmt(n: number) { return n.toLocaleString(); }

/** CSS class for a positive or negative delta. */
export function deltaClass(d: number) { return d > 0 ? "delta-pos" : "delta-neg"; }

/** Render a signed delta string (e.g. +5 / -3). */
export function deltaText(d: number) { return d > 0 ? `+${fmt(d)}` : fmt(d); }

export function toggle<T>(arr: T[], val: T): T[] {
  return arr.includes(val) ? arr.filter(x => x !== val) : [...arr, val];
}

/** Swaps the item at `index` with its neighbour. Past either end it returns `arr` itself. */
export function moved<T>(arr: T[], index: number, by: -1 | 1): T[] {
  const to = index + by;
  if (index < 0 || to < 0 || to >= arr.length) return arr;
  const next = [...arr];
  [next[index], next[to]] = [next[to], next[index]];
  return next;
}

export function moveBy<T>(arr: T[], val: T, delta: -1 | 1): T[] | null {
  const next = moved(arr, arr.indexOf(val), delta);
  return next === arr ? null : next;
}

export function normalizeForWfm(name: string): string {
  return name.toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_|_$/g, "");
}

/**
 * Normalised item name → warframe.market slug. Exact names win; a Blueprint ↔
 * no-Blueprint alias fills the gaps, since WFM is inconsistent about which
 * component blueprints keep the suffix.
 */
export function wfmSlugLookup(items: WfmItem[]): Map<string, string> {
  const map = new Map<string, string>();
  for (const w of items) map.set(normalizeForWfm(w.item_name), w.url_name);
  for (const w of items) {
    const key = normalizeForWfm(w.item_name);
    const alias = key.endsWith("_blueprint") ? key.slice(0, -"_blueprint".length) : key + "_blueprint";
    if (!map.has(alias)) map.set(alias, w.url_name);
  }
  return map;
}
