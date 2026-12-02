import { useState, useCallback, useRef } from "react";
import { appScale } from "../lib/uiScale";
import { useClickOutside } from "./useClickOutside";

interface CtxMenuItem {
  label: string;
  action: () => void;
}
interface CtxMenuState {
  x: number;
  y: number;
  items: CtxMenuItem[];
}

export function useContextMenu() {
  const [ctxMenu, setCtxMenu] = useState<CtxMenuState | null>(null);

  // The menu is fixed-positioned inside #root, which is zoomed by the text
  // scale, so its coordinates are in zoomed units while the mouse event and
  // the viewport size are in real pixels.
  const open = useCallback((clientX: number, clientY: number, items: CtxMenuItem[]) => {
    const scale = appScale();
    const menuW = 180;
    const menuH = items.length * 30 + 8;
    const maxX = window.innerWidth / scale - menuW;
    const maxY = window.innerHeight / scale - menuH;
    setCtxMenu({ x: Math.min(clientX / scale, maxX), y: Math.min(clientY / scale, maxY), items });
  }, []);

  const close = useCallback(() => setCtxMenu(null), []);

  return { ctxMenu, open, close };
}

const MENU_CLASS =
  "fixed z-999 min-w-40 rounded-8 border border-border bg-surface shadow-[0_4px_16px_rgba(0,0,0,.5)] hover:border-accent/50";

const ITEM_CLASS =
  "block w-full cursor-default whitespace-nowrap border-none bg-transparent px-3.5 py-1.5 text-left text-foreground hover:bg-accent/15";

const SEP_CLASS = "h-px bg-border";

export function CtxMenu({ state, onClose }: { state: CtxMenuState; onClose: () => void }) {
  const ref = useRef<HTMLDivElement>(null);
  useClickOutside(ref, onClose);
  return (
    <div ref={ref} className={MENU_CLASS} style={{ left: state.x, top: state.y }}>
      {state.items.map((item, i) => (
        <span key={i}>
          {i > 0 && <div className={SEP_CLASS} />}
          <button className={ITEM_CLASS} onClick={() => { item.action(); onClose(); }}>
            {item.label}
          </button>
        </span>
      ))}
    </div>
  );
}
