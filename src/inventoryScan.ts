import type { InventoryUpdate } from "./types/inventory";

/**
 * "Last scan" only moves on full passes: a live pass, or the startup replay of
 * the cache (whose time is the cache's own, or null when it never recorded one).
 * Status and heartbeat updates carry no new scan.
 */
export function nextLastScanAt(
  prev: number | null,
  p: Pick<InventoryUpdate, "is_full_pass" | "scanned_at">,
): number | null {
  return p.is_full_pass ? p.scanned_at : prev;
}

/** A full pass replaces the keyed state wholesale; a partial one merges into it. */
export function applyKeyed<T>(prev: Record<string, T>, next: Record<string, T>, isFullPass: boolean | undefined): Record<string, T> {
  if (isFullPass) return next;
  return Object.keys(next).length > 0 ? { ...prev, ...next } : prev;
}
