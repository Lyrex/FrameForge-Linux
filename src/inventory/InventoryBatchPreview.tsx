import { useEffect, useRef, useState } from "react";
import InventoryGrid from "./InventoryGrid";
import { ViewToggle } from "../shared/ViewToggle";
import { useModal } from "../shared/useModal";
import { ModalCloseButton } from "../shared/ui/ModalCloseButton";
import { FilterChip } from "../shared/ui/FilterControls";
import type { ViewMode } from "../types/ui";

interface InventoryBatchPreviewProps {
  onClose: () => void;
}

const PREVIEW_STATES = [
  ["all", "All incoming"],
  ["gained", "Gained"],
  ["lost", "Lost"],
  ["crafting", "Crafting"],
  ["mod-transfer", "Rank transfer"],
  ["mod-gained", "Rank gain"],
  ["expired", "After 5 min"],
] as const;

type PreviewState = typeof PREVIEW_STATES[number][0];

export default function InventoryBatchPreview({ onClose }: InventoryBatchPreviewProps) {
  const [view, setView] = useState<ViewMode>("cards");
  const [favorites, setFavorites] = useState<Set<string>>(new Set());
  const [previewState, setPreviewState] = useState<PreviewState>("all");
  const modal = useModal(onClose);
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const now = Math.floor(Date.now() / 1000);
  const expired = previewState === "expired";
  const changeTimestamp = now - (expired ? 301 : 0);
  const items = [
    { unique_name: "preview-gained", name: "New resource stack", category: "Resources", qty: 12, state: "gained" },
    { unique_name: "preview-lost", name: "Consumed component", category: "Misc", qty: 0, state: "lost" },
    { unique_name: "preview-crafting", name: "Building item", category: "Primary", qty: 1, state: "crafting" },
    { unique_name: "preview-mod-transfer", name: "Rank transfer", category: "Mods", qty: 2, state: "mod-transfer" },
    { unique_name: "preview-mod-gained", name: "Ranked mod gain", category: "Mods", qty: 3, state: "mod-gained" },
  ];

  const changes = new Map<string, { delta: number; rank?: number; timestamp: number }[]>([
    ["preview-gained", [{ delta: 12, timestamp: changeTimestamp }]],
    ["preview-lost", [{ delta: -3, timestamp: changeTimestamp }]],
    ["preview-mod-transfer", [{ rank: 0, delta: -1, timestamp: changeTimestamp }, { rank: 5, delta: 1, timestamp: changeTimestamp }]],
    ["preview-mod-gained", [{ rank: 3, delta: 3, timestamp: changeTimestamp }]],
  ]);

  useEffect(() => closeButtonRef.current?.focus(), []);

  return (
    <dialog className="fixed inset-0 z-350 hidden h-full max-h-none w-full max-w-none items-center justify-center bg-black/70 p-5 text-foreground open:flex backdrop:bg-transparent max-[600px]:p-2" aria-label="Inventory change preview" {...modal}>
      <section className="flex max-h-[min(620px,90vh)] w-[min(760px,95vw)] flex-col overflow-hidden rounded-12 border border-border bg-surface shadow-[0_20px_60px_rgba(0,0,0,0.6)] [&_.item-grid]:min-h-0" onClick={event => event.stopPropagation()}>
        <header className="flex items-center gap-2.5 border-b border-border px-4 py-3 max-[600px]:p-2.5">
          <div className="min-w-0 flex-1">
            <strong className="block text-13">Incoming inventory batch preview</strong>
            <span className="mt-0.5 block text-11 text-muted">{expired ? "Recent indicators have expired." : "This does not change inventory data."}</span>
          </div>
          <ViewToggle view={view} onChange={setView} />
          <ModalCloseButton ref={closeButtonRef} onClick={onClose} aria-label="Close preview">x</ModalCloseButton>
        </header>
        <div className="flex flex-wrap gap-1 border-b border-border px-3 py-2" aria-label="Preview state">
          {PREVIEW_STATES.map(([state, label]) => (
            <FilterChip
              key={state}
              active={previewState === state}
              onClick={() => setPreviewState(state)}
            >{label}</FilterChip>
          ))}
        </div>
        <InventoryGrid
          items={items.filter(item => previewState === "all" || expired || item.state === previewState)}
          loading={false}
          monitoring
          view={view}
          cardColumns={9}
          listTextScale={100}
          inventory={{
            "preview-gained": { mastery_rank: 30 },
            "preview-crafting": { mastery_rank: 14 },
          }}
          modCopies={{
            "preview-mod-transfer": [{ rank: 5, count: 2 }],
            "preview-mod-gained": [{ rank: 3, count: 3 }],
          }}
          favorites={favorites}
          lastChanged={{
            "preview-gained": changeTimestamp,
            "preview-lost": changeTimestamp,
            "preview-mod-transfer": changeTimestamp,
            "preview-mod-gained": changeTimestamp,
          }}
          changes={changes}
          crafting={new Map([["preview-crafting", { item_name: "Building item" }]])}
          filterRank={null}
          onToggleFavorite={id => setFavorites(previous => {
            const next = new Set(previous);
            if (next.has(id)) next.delete(id);
            else next.add(id);
            return next;
          })}
        />
      </section>
    </dialog>
  );
}
