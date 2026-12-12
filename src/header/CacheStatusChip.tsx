import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { TAURI_EVENTS } from "../constants/tauri";
import type { CacheStatuses } from "../types/cache";
import { useClickOutside } from "../shared/useClickOutside";
import { formatAge } from "../lib/formatters";
import { CONN_CHIP, CONN_DOT, CONN_LABEL, CONN_STATUS } from "./connStatus";
import { pressable } from "../shared/pressable";
import { notifyFailure } from "../lib/notices";

function overall(statuses: CacheStatuses): "online" | "warn" | "offline" {
  const values = Object.values(statuses);
  if (values.length === 0) return "offline";
  if (values.some((s) => s.source === "fallback")) return "offline";
  if (values.some((s) => s.source === "stale" || s.warning)) return "warn";
  return "online";
}

const DISPLAY: Record<string, string> = {
  "arbitrations-v1.json": "Arbitrations",
  worldstate: "Worldstate",
  "bulk-prices": "Bulk Prices",
  catalogue: "Catalogue",
  "drop-data": "Drop Data",
  "riven-db": "Riven DB",
  "wfm-top": "WFM Top Items",
};

const SOURCE_CLASS: Record<string, string> = {
  fresh: "text-success",
  refreshed: "text-success",
  refreshing: "text-info",
  stale: "text-warning",
  fallback: "text-inactive",
};

export default function CacheStatusChip() {
  const [statuses, setStatuses] = useState<CacheStatuses>({});
  const [open, setOpen] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const chipRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    // The backend only pushes after a refresh finishes, so a running one is
    // invisible without polling.
    // The next poll retries; the chip keeps the last statuses meanwhile.
    const poll = () => invoke<CacheStatuses>("get_cache_statuses").then(setStatuses).catch(() => {});
    poll();
    const timer = setInterval(poll, 5000);
    const unsub = listen<CacheStatuses>(TAURI_EVENTS.CACHE_STATUS, (e) => setStatuses(e.payload));
    return () => { clearInterval(timer); unsub.then((f) => f()); };
  }, []);

  useClickOutside(chipRef, () => setOpen(false), open);

  const state = overall(statuses);
  const s = CONN_STATUS[state];

  const handleRefresh = async () => {
    setRefreshing(true);
    await invoke("refresh_all_caches").catch(notifyFailure("Could not refresh the caches"));
    setTimeout(() => setRefreshing(false), 2000);
  };

  return (
    <div ref={chipRef} className="relative">
      <div
        className={`${CONN_CHIP} ${s.chip}`}
        {...pressable}
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        title="Data cache status"
      >
        <span className={`${CONN_DOT} ${s.dot}`} />
        <span className={CONN_LABEL}>Data</span>
        <span className={s.detail}>
          {state === "online" ? "fresh" : state === "warn" ? "stale" : "offline"}
        </span>
      </div>

      {open && (
        <div className="absolute right-0 top-[calc(100%+6px)] z-999 min-w-55 rounded-8 border border-border bg-surface px-3 py-2.5 shadow-[0_4px_16px_rgba(0,0,0,0.4)]">
          <div className="mb-2.5 flex flex-col gap-1.5">
            {Object.entries(statuses).map(([key, s]) => (
              <div key={key} className="flex items-center justify-between gap-2 text-12">
                <span className="font-medium text-foreground">
                  {DISPLAY[key] ?? key}
                </span>
                <span className={`text-11 tabular-nums ${SOURCE_CLASS[s.source] ?? "text-inactive"}`}>
                  {s.source} · {formatAge(s.last_updated)}
                </span>
              </div>
            ))}
            {Object.keys(statuses).length === 0 && (
              <span className="text-12 text-muted">
                No cache data yet
              </span>
            )}
          </div>
          <button
            onClick={handleRefresh}
            disabled={refreshing}
            className={`w-full cursor-pointer rounded-5 border-none bg-accent px-2.5 py-1.25 text-12 font-semibold text-accent-ink ${refreshing ? "opacity-60" : "opacity-100"}`}
          >
            {refreshing ? "Refreshing…" : "Refresh all data"}
          </button>
        </div>
      )}
    </div>
  );
}
