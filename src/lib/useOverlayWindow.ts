import { useCallback, useEffect, useRef } from "react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { TAURI_COMMANDS, TAURI_EVENTS } from "../constants/tauri";
import { parseOverlayOffsets, type OverlayOffsets } from "../types/settings";
import { getCurrentWindow, LogicalPosition, LogicalSize } from "@tauri-apps/api/window";
import { gameRectOrMonitor } from "./overlayWindows";
import { scaleFactorAt } from "./rivenWindow";
import { overlayScale } from "./uiScale";

export type OverlayAnchor = "top-right" | "top-center";

const TOP_MARGIN = 20;
const RIGHT_MARGIN = 100;

/**
 * Fits a transparent overlay window to its content and parks it at `anchor`
 * over the game, or on a monitor when there is no game window. The backend
 * only shows the window; it cannot place it, because the overlay scale that
 * decides the rendered size is a frontend setting.
 *
 * Returns a callback ref for the overlay's root element. It has to be a
 * callback ref: the root does not exist until a payload arrives, so a
 * mount-time effect would have nothing to observe.
 */
export function useOverlayWindow(
  width: number,
  anchor: OverlayAnchor,
  offsetKeys?: [keyof OverlayOffsets, keyof OverlayOffsets],
) {
  const roRef     = useRef<ResizeObserver | null>(null);
  const rootRef   = useRef<HTMLDivElement | null>(null);
  const offsetRef = useRef<[number, number]>([0, 0]);
  const placeRun  = useRef(0);
  const [offX, offY] = offsetKeys ?? [];

  // offsetHeight is the pre-zoom layout size; the drawn size is × scale.
  const place = useCallback(async (layoutHeight: number) => {
    if (layoutHeight <= 0) return;
    const s = overlayScale();
    try {
      const run = ++placeRun.current;
      const [gx, gy, gw, gh] = await gameRectOrMonitor();
      const f = await scaleFactorAt(gx, gy);
      if (run !== placeRun.current) return;
      const w = Math.min(width * s, gw / f);
      const h = Math.min(layoutHeight * s, gh / f);
      const x = gx / f + (anchor === "top-right" ? gw / f - w - RIGHT_MARGIN : (gw / f - w) / 2);
      const win = getCurrentWindow();
      await win.setSize(new LogicalSize(Math.round(w), Math.round(h)));
      const [dx, dy] = offsetRef.current;
      await win.setPosition(new LogicalPosition(
        Math.round(Math.max(0, x + dx)),
        Math.round(Math.max(0, gy / f + TOP_MARGIN + dy)),
      ));
    } catch {}
  }, [width, anchor]);

  const root = useCallback((el: HTMLDivElement | null) => {
    if (roRef.current) { roRef.current.disconnect(); roRef.current = null; }
    rootRef.current = el;
    if (!el) return;
    // offsetHeight is the border box; contentRect leaves out the root's
    // padding and border, which clipped the bottom of the window.
    const ro = new ResizeObserver(() => {
      if (rootRef.current) place(Math.ceil(rootRef.current.offsetHeight));
    });
    ro.observe(el);
    roRef.current = ro;
  }, [place]);

  useEffect(() => {
    const refit = async () => {
      if (offX && offY) {
        try {
          const json = await invoke<string>(TAURI_COMMANDS.LOAD_SETTINGS);
          const o = parseOverlayOffsets(json ? JSON.parse(json).overlayOffsets : undefined);
          offsetRef.current = [o[offX], o[offY]];
        } catch {
          // Keep the last offset; a bad settings file should not move the overlay.
        }
      }
      const el = rootRef.current;
      if (el) place(Math.ceil(el.offsetHeight));
    };
    void refit();
    const un = listen(TAURI_EVENTS.SETTINGS_UPDATED, () => { void refit(); });
    return () => { un.then(f => f()); };
  }, [place, offX, offY]);

  return root;
}
