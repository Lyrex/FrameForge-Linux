import { useState, useEffect, useMemo, useCallback, memo, startTransition, useRef, type Dispatch, type SetStateAction } from "react";
import { invoke } from "@tauri-apps/api/core";
import ItemImg from "./ItemImg";
import { MODAL_OVERLAY, useModal } from "./shared/useModal";
import { HelpTip } from "./shared/HelpTip";
import { SecondaryButton } from "./shared/ui/ActionButton";
import { CategoryButton, CAT_COUNT, CAT_TOTAL } from "./shared/ui/CategoryButton";
import { ModalCloseButton } from "./shared/ui/ModalCloseButton";
import { EmptyMessage, FilterBar, FilterChip, FilterSeparator, FoundrySearch } from "./shared/ui/FilterControls";
import FilterPresets from "./shared/FilterPresets";
import { PREFERENCE_KEYS } from "./constants/preferences";
import { matchesSearchTerms, splitSearchTerms } from "./lib/search";
import { WARFRAME_WIKI_BASE } from "./constants/urls";
import { TAURI_COMMANDS } from "./constants/tauri";
import { useCatalog } from "./hooks/useCatalog";
import type { ArchonShard, CatalogItem, CraftingJob, InventoryItem, RecipeComponent, RecipeComponentStatus, RecipeMap, RelicDropMap } from "./types/items";
import type { CraftPlan } from "./types/mastery";
import { missingFrom } from "./lib/unknownItem";
import { componentStatus, craftableNow, craftRows, distinct, type CraftRow } from "./lib/craftPlan";
import { usePlanCrafts } from "./shared/usePlanCrafts";
import { CraftCounts } from "./shared/CraftCounts";
import type { FoundryFilters } from "./types/filters";
import type { FilterPresetModule, FilterPresetSettings } from "./types/filterPresets";
import type { ViewMode } from "./types/ui";
import { ViewToggle } from "./shared/ViewToggle";
import sentientIcon from "./assets/SentientFactionIcon.webp";
import formaIcon from "./assets/forma-icon.png";

interface Props {
  inventory: Record<string, InventoryItem>;
  refreshKey: number;
  crafting: CraftingJob[];
  colorblindMode?: boolean;
  subsummedWarframes?: Set<string>;
  tracked: string[];
  onTrackToggle: (id: string) => void;
  pageSize?: number;
  filters: FoundryFilters;
  onFiltersChange: Dispatch<SetStateAction<FoundryFilters>>;
  filterPresets: FilterPresetSettings;
  onFilterPresetsChange: Dispatch<SetStateAction<FilterPresetSettings>>;
  onOpenSettings: (module: FilterPresetModule) => void;
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

const isReady = (plan: CraftPlan | undefined) => !!plan && craftableNow(plan);

function isLichWeapon(item: CatalogItem): boolean {
  return item.name.startsWith("Kuva ") || item.name.startsWith("Tenet ");
}


const LEVELABLE_CATS = new Set(["Warframes", "Primary", "Secondary", "Melee", "Companions", "Archwing", "Operator Weapons"]);

/** Effective max rank for an item. Masterable items carry their cap. Levelable-category
 *  items without one default to 30. Non-levelable items return null. */
function effectiveMaxCap(item: CatalogItem): number | null {
  if (item.max_level_cap != null && item.max_level_cap > 0) return item.max_level_cap;
  return LEVELABLE_CATS.has(item.category) ? 30 : null;
}

// ─── Tailwind class constants ──────────────────────────────────────────────

const FY_ROOT = "flex flex-1 overflow-hidden min-w-0 min-h-0";
const FY_SIDEBAR = "flex w-40 shrink-0 flex-col overflow-hidden border-r border-border min-h-0";
const FY_SIDEBAR_CAT = "text-12! px-2.5! min-w-0";
const FY_CAT_LABEL = "overflow-hidden text-ellipsis whitespace-nowrap min-w-0";
const FY_SEARCH_WRAP = "px-2 pt-1.5 pb-1 shrink-0";
const FY_MAIN = "flex flex-1 flex-col overflow-hidden border-r border-border min-w-0 min-h-0";

const FY_GRID_SHELL = "flex-1 min-h-0 overflow-y-auto overflow-x-hidden content-start";
const FY_GRID = `${FY_GRID_SHELL} grid gap-1.5 p-2 grid-cols-[repeat(auto-fill,minmax(min(200px,100%),1fr))]`;
const FY_GRID_ICONS = `${FY_GRID_SHELL} grid gap-1.5 p-2 grid-cols-[repeat(auto-fill,88px)]`;
const FY_GRID_TEXT = `${FY_GRID_SHELL} grid gap-1.5 p-2 grid-cols-[repeat(auto-fill,minmax(160px,1fr))]`;
const FY_GRID_LIST = "flex-1 min-h-0 overflow-y-auto overflow-x-hidden flex flex-col gap-0.25 py-1";

function craftGridClass(view: ViewMode): string {
  if (view === "icons") return FY_GRID_ICONS;
  if (view === "list" || view === "list-compact") return FY_GRID_LIST;
  if (view === "text-cards") return FY_GRID_TEXT;
  return FY_GRID;
}

const FY_PAGINATION = "flex items-center justify-center gap-2.5 px-2 py-2.5";
const FY_PG_LABEL = "min-w-20 text-center text-12 text-muted";

const FY_CARD_SHELL = "relative grid h-42 min-w-50 cursor-pointer rounded-8 border transition-colors grid-cols-[88px_1fr] grid-rows-[96px_24px_24px_24px]";
const FY_CARD = `${FY_CARD_SHELL} border-border bg-surface hover:border-accent/50 hover:z-5`;
const FY_CARD_OWNED = `${FY_CARD_SHELL} border-ducat/60 bg-ducat/4 hover:border-accent/50 hover:z-5`;
const FY_CARD_READY = `${FY_CARD_SHELL} border-accent/55 bg-accent/4 hover:border-accent/50 hover:z-5`;

const FY_CC_IMAGE = "col-start-1 row-start-1 relative overflow-hidden bg-black/15 border-r border-border [&_img]:block! [&_img]:h-24! [&_img]:w-22! [&_img]:rounded-none! [&_img]:object-cover! [&_.img-fallback]:h-24! [&_.img-fallback]:w-22! [&_.img-fallback]:rounded-none!";
const FY_CC_STAR = "absolute top-0.75 left-1.25 z-2 cursor-pointer border-0 bg-transparent p-0 text-14 leading-none text-white/45 hover:text-ducat";
const FY_CC_STAR_TRACKED = "absolute top-0.75 left-1.25 z-2 cursor-pointer border-0 bg-transparent p-0 text-14 leading-none text-ducat";
const FY_CC_WIKI = "absolute top-0.75 right-1 z-2 cursor-pointer rounded-3 border border-accent/40 bg-black/50 px-1 py-px text-8 font-bold text-wiki-link hover:bg-accent/25";
const FY_CC_NAME = "absolute inset-x-0 bottom-0 z-2 overflow-hidden text-ellipsis whitespace-nowrap bg-black/70 px-1 py-0.5 text-center text-9 font-bold text-white";
const FY_CC_MR = "col-start-1 row-start-2 flex items-center justify-center overflow-hidden border-r border-border";
const FY_CC_SUBSUMED = "pointer-events-none box-content h-4 w-4 shrink-0 rounded-3 bg-foundry-subsumed/25 p-0.5 object-contain drop-shadow-[0_0_2px_rgba(0,0,0,.8)]";
const FY_CC_BADGES = "col-start-1 row-start-3 flex items-center justify-center gap-0.75 overflow-hidden border-r border-r-border border-t border-t-border/40 px-0.75";
const FY_CC_TAGS = "col-start-1 row-start-4 flex flex-nowrap items-center justify-center gap-0.5 overflow-hidden border-r border-r-border border-t border-t-border/40 px-0.5";
const FY_CC_ING = "col-start-2 row-start-1 row-span-4 flex flex-col overflow-hidden";

const FY_COMP_SHELL = "flex h-5.25 min-h-0 min-w-0 items-center justify-between rounded-none border-b border-b-border/30 px-1.25 flex-[1_1_0]";
const FY_COMP_ROW: Record<RecipeComponentStatus, string> = {
  none: `${FY_COMP_SHELL} bg-white/2`,
  blueprint: `${FY_COMP_SHELL} bg-accent/12`,
  part: `${FY_COMP_SHELL} bg-ducat/12`,
};
const FY_COMP_NAME_BASE = "min-w-0 flex-1 overflow-hidden text-ellipsis whitespace-nowrap text-11";
const FY_COMP_NAME: Record<RecipeComponentStatus, string> = {
  none: `${FY_COMP_NAME_BASE} text-muted`,
  blueprint: `${FY_COMP_NAME_BASE} text-blueprint`,
  part: `${FY_COMP_NAME_BASE} text-ducat`,
};
const FY_COMP_BADGE = "ml-0.75 shrink-0 text-9 font-bold";
const FY_COMP_LOADING = "flex flex-1 items-center px-1.5 text-10 text-muted";
const FY_COMP_ACQUIRED = "flex flex-1 items-center justify-center px-1.5 text-center text-10 italic text-accent opacity-85";

const FY_MR_REQ = "whitespace-nowrap rounded-3 bg-white/7 px-1 py-px text-9 font-bold text-muted";
const FY_ROW_MR = "shrink-0 whitespace-nowrap rounded-3 bg-white/7 px-1 py-px text-10 font-bold text-muted";

const FY_ICON_SHELL = "relative flex h-22 w-22 cursor-pointer items-center justify-center overflow-hidden rounded-8 border bg-surface transition-colors [&_img]:size-20! [&_img]:object-cover!";
const FY_ICON_CARD = `${FY_ICON_SHELL} border-border hover:border-accent/50`;
const FY_ICON_CARD_OWNED = `${FY_ICON_SHELL} border-ducat/60`;
const FY_ICON_CARD_READY = `${FY_ICON_SHELL} border-accent/55`;
const FY_ICON_BADGE = "absolute bottom-0.5 right-0.75 rounded-3 px-0.75 py-px text-9 font-bold";
const FY_ICON_BADGE_OWNED = `${FY_ICON_BADGE} bg-ducat/20 text-ducat`;
const FY_ICON_BADGE_READY = `${FY_ICON_BADGE} bg-accent/20 text-accent`;

const FY_ROW_SHELL = "flex min-h-8.5 cursor-pointer items-center gap-2 border-b border-b-border/35 px-3 py-1.25 transition-colors duration-100 hover:bg-white/3";
const FY_ROW_OWNED = `${FY_ROW_SHELL} border-l-2 border-l-ducat/70`;
const FY_ROW_READY = `${FY_ROW_SHELL} border-l-2 border-l-accent/70`;
const FY_ROW_ICON = "flex h-6.5 w-6.5 shrink-0 items-center justify-center [&_img]:size-6! [&_img]:rounded-3! [&_img]:object-cover!";
const FY_ROW_NAME = "min-w-0 flex-1 overflow-hidden text-ellipsis whitespace-nowrap text-12 font-medium text-foreground";
const FY_ROW_STATUS = "flex shrink-0 gap-0.75";
const FY_ROW_PARTS = "shrink-0 text-10 text-muted";
const FY_ROW_ACQUIRED = "shrink-0 cursor-help text-10 italic text-muted";

const FY_TEXT_SHELL = "flex min-h-17.5 cursor-pointer flex-col gap-1 rounded-8 border bg-surface px-2.5 py-2 transition-colors";
const FY_TEXT_CARD = `${FY_TEXT_SHELL} border-border hover:border-accent/50`;
const FY_TEXT_CARD_OWNED = `${FY_TEXT_SHELL} border-ducat/60 bg-ducat/4`;
const FY_TEXT_CARD_READY = `${FY_TEXT_SHELL} border-accent/55 bg-accent/4`;
const FY_CTC_NAME = "text-12 font-semibold leading-1.3 text-foreground";
const FY_CTC_META = "flex flex-wrap items-center gap-1";
const FY_CTC_TAGS = "flex flex-wrap gap-0.75";
const FY_VAULT_BADGE = "whitespace-nowrap rounded-3 px-1 py-px text-9 font-bold tracking-0.02";
const FY_VAULT_YES = `${FY_VAULT_BADGE} border border-vaulted/35 bg-vaulted/15 text-vaulted`;
const FY_VAULT_NO = `${FY_VAULT_BADGE} border border-mastered/30 bg-mastered/12 text-mastered`;
const FY_RELIC_ICON_WRAP =
  "relative mr-0.5 flex shrink-0 cursor-help " +
  "after:absolute after:bottom-full after:left-1/2 after:-translate-x-1/2 after:mb-1 after:z-[100] " +
  "after:whitespace-pre after:rounded-5 after:border after:border-[#ffdc6466] after:bg-[#1a1f2e] " +
  "after:px-1.75 after:py-1 after:text-10 after:text-[#ffdc64e6] after:pointer-events-none " +
  "after:content-[attr(title)] after:opacity-0 hover:after:opacity-100";
const FY_RELIC_ICON = "shrink-0 opacity-90";

const FY_TAG = "inline-flex h-4.5 w-4.5 shrink-0 items-center justify-center rounded-3 text-10 font-bold cursor-default";
const FY_TAG_MASTERED = `${FY_TAG} bg-mastered/15 text-mastered`;
const FY_TAG_OWNED = `${FY_TAG} bg-ducat/12 text-ducat`;
const FY_TAG_READY = `${FY_TAG} bg-accent/12 text-accent`;
const FY_TAG_FOUNDRY = `${FY_TAG} bg-foundry-status/15 text-foundry-status`;
const FY_TAG_KUVA = `${FY_TAG} bg-kuva/15 text-kuva`;
const FY_TAG_RANK = "inline-flex h-4.5 w-4.5 shrink-0 items-center justify-center rounded-3 text-8 font-bold cursor-default bg-white/7 text-muted";
const FY_TAG_ARCHON = "inline-flex h-4.5 w-auto shrink-0 items-center justify-center rounded-3 p-0 text-10 font-bold cursor-help border border-archon/40 bg-archon-bg/70";
const FY_TAG_FORMA = "relative inline-flex h-5.5 w-5.5 shrink-0 items-center justify-center rounded-3 text-10 font-bold cursor-help";
const FY_FORMA_WRAP = "absolute inset-0 flex items-center justify-center";
const FY_FORMA_IMG = "h-full w-full mix-blend-screen opacity-90";
const FY_FORMA_COUNT = "pointer-events-none absolute inset-0 flex items-center justify-center text-9 font-extrabold leading-none text-white [text-shadow:0_0_4px_#000,0_0_2px_#000]";
const FY_CB_BADGE = "shrink-0 rounded-3 px-1 py-px text-9 font-black leading-1.4";
const FY_CB_OWNED = `${FY_CB_BADGE} border border-ducat/40 bg-ducat/20 text-ducat`;
const FY_CB_READY = `${FY_CB_BADGE} border border-accent/40 bg-accent/20 text-wiki-link`;

const FY_MODAL_OVERLAY = `${MODAL_OVERLAY} z-200 bg-black/72 p-5`;
const FY_MODAL = "flex max-h-[calc(82vh_/_var(--ff-scale,1))] w-[min(680px,95vw)] flex-col overflow-hidden rounded-12 border border-border bg-surface shadow-[0_20px_60px_rgba(0,0,0,.6)]";
const FY_MODAL_HEADER = "flex shrink-0 items-center gap-2.5 border-b border-border px-4.5 py-3.5";
const FY_MODAL_TITLE = "min-w-0 flex-1 overflow-hidden text-ellipsis whitespace-nowrap text-15 font-semibold";
const FY_MODAL_BADGE = "shrink-0 rounded-4 border border-foundry-status/30 bg-foundry-status/15 px-1.75 py-0.5 text-11 text-foundry-status";
const FY_MODAL_TABS = "flex shrink-0 gap-0 border-b border-border px-4.5 pt-2";
const FY_MODE_TOGGLE = "px-2.5 py-0.75 rounded-6 border cursor-pointer text-11 transition-all duration-150";
const FY_MODE_TOGGLE_ON = "border-accent! text-accent! bg-accent/10!";
const FY_MODE_TOGGLE_OFF = "border-border bg-transparent text-muted hover:border-accent hover:text-accent";
const FY_MODAL_BODY = "flex-1 overflow-y-auto px-4.5 py-3";
const FY_KUVA_NOTICE = "flex items-start gap-3 rounded-8 border border-kuva/25 bg-kuva/8 p-4 text-13 leading-1.6 text-foreground";
const FY_KUVA_ICON = "shrink-0 text-20";
const FY_TRACK_BTN = "shrink-0 cursor-pointer whitespace-nowrap rounded-6 border border-border bg-transparent px-2 py-0.5 text-11 text-muted transition-colors duration-150 hover:border-ducat hover:text-ducat";
const FY_TRACK_BTN_ON = "shrink-0 cursor-pointer whitespace-nowrap rounded-6 border border-ducat bg-ducat/10 px-2 py-0.5 text-11 text-ducat transition-colors duration-150";

const FY_NEEDS_LIST = "px-2 py-1";
const FY_NEEDS_ROW = "flex items-center justify-between gap-3 border-b border-b-border/50 px-2 py-1.5 text-13";
const FY_NEEDS_NAME = "min-w-0 flex-1 text-foreground";
const FY_NEEDS_COUNTS = "flex shrink-0 items-center gap-1 tabular-nums";
const FY_REC_ROW = "mx-2 my-px flex items-center gap-1.5 rounded-4 px-3 py-1.25 text-13 transition-colors duration-100 hover:bg-white/4";
const FY_CHEVRON = "w-3 shrink-0 text-11 text-muted";
const FY_CHEVRON_LEAF = "w-3 shrink-0 text-11 text-border";
const FY_REC_NAME = "min-w-0 flex-1 overflow-hidden text-ellipsis whitespace-nowrap text-foreground";
const FY_REC_COUNTS = "flex shrink-0 items-center gap-0.5 tabular-nums text-12";

// ─── Relic helpers ────────────────────────────────────────────────────────────

// Pentagon where each of the 5 sides represents one shard slot.
// Filled slot → side drawn in shard color; empty slot → dim grey.
function ArchonCrystalIcon({ shards }: { shards: ArchonShard[] }) {
  try {
    const hasAny = shards && shards.length > 0;
    const lines = hasAny
      ? shards.map(s => `${s.tauforged ? "✦ " : ""}${s.type}${s.boost ? ` · ${s.boost}` : ""}`).join("\n")
      : "No Archon Shards";

    const R = 6.5;
    const cx = 8, cy = 8.2; // slight down-shift so top vertex sits at ~y=1.7
    // 5 vertices starting from the top (270°), going clockwise
    const verts = Array.from({ length: 5 }, (_, i) => {
      const a = (Math.PI / 180) * (270 + i * 72);
      return { x: cx + R * Math.cos(a), y: cy + R * Math.sin(a) };
    });

    const pts = verts.map(v => `${v.x.toFixed(2)},${v.y.toFixed(2)}`).join(" ");
    return (
      <span
        className={FY_TAG_ARCHON}
        title={`Archon Shards:\n${lines}`}
      >
        <svg width="18" height="18" viewBox="0 0 16 16" fill="none" className="block">
          {/* 1. Tauforged wedge fills — drawn first so outline goes on top */}
          {Array.from({ length: 5 }, (_, i) => {
            const s = shards?.[i];
            if (!s?.tauforged) return null;
            const a = verts[i], b = verts[(i + 1) % 5];
            const wpts = `${a.x.toFixed(2)},${a.y.toFixed(2)} ${b.x.toFixed(2)},${b.y.toFixed(2)} ${cx.toFixed(2)},${cy.toFixed(2)}`;
            return <polygon key={i} points={wpts} fill={s.color} fillOpacity={0.8} />;
          })}
          {/* 2. Dividing lines from each vertex to center */}
          {verts.map((v, i) => (
            <line key={`div-${i}`}
              x1={v.x.toFixed(2)} y1={v.y.toFixed(2)}
              x2={cx.toFixed(2)} y2={cy.toFixed(2)}
              stroke="rgba(0,0,0,0.45)" strokeWidth={0.6}
            />
          ))}
          {/* 3. Normal shard edge lines */}
          {Array.from({ length: 5 }, (_, i) => {
            const s = shards?.[i];
            if (!s || s.tauforged) return null;
            const a = verts[i], b = verts[(i + 1) % 5];
            return (
              <line key={`edge-${i}`}
                x1={a.x.toFixed(2)} y1={a.y.toFixed(2)}
                x2={b.x.toFixed(2)} y2={b.y.toFixed(2)}
                stroke={s.color} strokeWidth={2.4} strokeLinecap="butt"
              />
            );
          })}
          {/* 4. Outer pentagon outline drawn last — always on top, always one clean connected shape */}
          <polygon points={pts} fill="none" stroke="rgba(255,255,255,0.45)" strokeWidth={0.8} />
        </svg>
      </span>
    );
  } catch {
    return null;
  }
}


function RelicIcon() {
  return (
    <svg viewBox="0 0 20 26" width="11" height="14" fill="none" xmlns="http://www.w3.org/2000/svg" className={FY_RELIC_ICON}>
      <ellipse cx="10" cy="13" rx="8.5" ry="11.5" fill="rgba(255,220,100,.15)" stroke="rgba(255,220,100,.7)" strokeWidth="1.2"/>
      <path d="M10 4 C7 7 6 10 8 13 C10 16 9 19 10 22" stroke="rgba(255,220,100,.9)" strokeWidth="1.3" strokeLinecap="round" fill="none"/>
      <path d="M10 4 C13 7 14 10 12 13 C10 16 11 19 10 22" stroke="rgba(255,220,100,.6)" strokeWidth="0.9" strokeLinecap="round" fill="none"/>
    </svg>
  );
}

function FormaIcon({ count }: { count: number }) {
  return (
    <span className={FY_TAG_FORMA} title={`${count} Forma applied`}>
      <span className={FY_FORMA_WRAP}>
        <img src={formaIcon} alt="" className={FY_FORMA_IMG} />
      </span>
      <span className={FY_FORMA_COUNT}>{count}</span>
    </span>
  );
}

const RELIC_SUFFIXES = ["Bronze", "Silver", "Gold", "Platinum"];
function ownsRelicVariant(relicUnique: string, inventory: Record<string, InventoryItem>): boolean {
  const base = relicUnique.replace(/(Bronze|Silver|Gold|Platinum)$/, "");
  return RELIC_SUFFIXES.some(s => (inventory[`${base}${s}`]?.quantity ?? 0) > 0);
}

// ─── Comp row (used inside modal tree) ───────────────────────────────────────

function CompRow({ comp, plan, inventory, relicDrops, relicNames }: {
  comp: RecipeComponent; plan: CraftPlan | undefined; inventory: Record<string, InventoryItem>;
  relicDrops: RelicDropMap; relicNames: Record<string, string>;
}) {
  const status = plan ? componentStatus(comp, plan) : "none";
  const ownedRelics = [...new Set(
    (relicDrops[comp.unique_name] ?? [])
      .filter(r => ownsRelicVariant(r, inventory))
      .map(r => {
        const base = r.replace(/(Bronze|Silver|Gold|Platinum)$/, "");
        const owned = RELIC_SUFFIXES.find(s => (inventory[`${base}${s}`]?.quantity ?? 0) > 0);
        const key = owned ? `${base}${owned}` : r;
        return relicNames[key] ?? relicNames[r] ?? r.split("/").pop() ?? r;
      })
  )];
  return (
    <div className={FY_COMP_ROW[status]}>
      {ownedRelics.length > 0 && (
        <span className={FY_RELIC_ICON_WRAP} title={ownedRelics.join("\n")}><RelicIcon /></span>
      )}
      <span className={FY_COMP_NAME[status]}>{comp.name}</span>
      {status === "part"      && <span className={`${FY_COMP_BADGE} text-ducat`}>✓</span>}
      {status === "blueprint" && <span className={`${FY_COMP_BADGE} text-accent`}>BP</span>}
    </div>
  );
}

// ─── Tree node (modal recipe tree) ───────────────────────────────────────────

/** A node the plan never reached (its parent came out of stock, or waits on a reusable
 *  blueprint) keeps its place in the tree but shows no counts. */
function TreeNode({ node, rows, depth }: {
  node: RecipeComponent; rows: CraftRow[]; depth: number;
}) {
  const row = rows.find(r => r.unique_name === node.unique_name);
  const hasChildren = node.components.length > 0;
  // Only a built intermediate has children the plan counted, so only those open by default.
  const [open, setOpen] = useState(depth < 3 && (row?.crafts ?? 0) > 0);
  return (
    <div style={{ marginLeft: depth * 16 }}>
      <div
        className={`${FY_REC_ROW}${row && row.short === 0 ? " opacity-70" : ""} ${hasChildren ? "cursor-pointer" : "cursor-default"}`}
        onClick={() => hasChildren && setOpen(o => !o)}
      >
        {hasChildren
          ? <span className={FY_CHEVRON}>{open ? "▾" : "▸"}</span>
          : <span className={FY_CHEVRON_LEAF}>·</span>}
        <span className={FY_REC_NAME}>{node.name}</span>
        {row && <CraftCounts row={row} className={FY_REC_COUNTS} />}
      </div>
      {hasChildren && open && distinct(node.components).map((child, i) => (
        <TreeNode key={i} node={child} rows={rows} depth={depth + 1} />
      ))}
    </div>
  );
}

// ─── Recipe modal ─────────────────────────────────────────────────────────────

function RecipeModal({ item, recipe, inventory, isTracked, onTrack, onClose, building }: {
  item: CatalogItem; recipe: RecipeComponent[] | null;
  inventory: Record<string, InventoryItem>; isTracked: boolean;
  onTrack: () => void; onClose: () => void; building: Set<string>;
}) {
  const [mode, setMode] = useState<"tree" | "needs">("tree");
  const isKuva     = isLichWeapon(item);
  const isAcquired = !!item.source_type;
  const isCrafting = building.has(item.unique_name);

  const targets = useMemo(() => [item.unique_name], [item.unique_name]);
  const plan = usePlanCrafts(targets, inventory)[item.unique_name];
  const rows = useMemo(() => plan ? craftRows(plan) : [], [plan]);
  const needs = useMemo(() => rows.filter(r => r.short > 0 || r.crafts > 0), [rows]);

  const modal = useModal(onClose);
  return (
    <dialog className={FY_MODAL_OVERLAY} {...modal}>
      <div className={FY_MODAL} onClick={e => e.stopPropagation()}>

        {/* Header */}
        <div className={FY_MODAL_HEADER}>
          <ItemImg imageName={item.image_name} category={item.category} size={36} />
          <span className={FY_MODAL_TITLE}>{item.name}</span>
          {isCrafting && <span className={FY_MODAL_BADGE} title={`Building — ${item.name}`}>⚒ Building</span>}
          <button className={isTracked ? FY_TRACK_BTN_ON : FY_TRACK_BTN} onClick={onTrack}>
            {isTracked ? "★ Tracked" : "☆ Track"}
          </button>
          <ModalCloseButton onClick={onClose}>✕</ModalCloseButton>
        </div>

        {isKuva ? (
          <div className={FY_MODAL_BODY}>
            <div className={FY_KUVA_NOTICE}>
              <span className={FY_KUVA_ICON}>🔱</span>
              <div>
                <strong>{item.name}</strong> is obtained by converting a{" "}
                {item.name.startsWith("Kuva ") ? <strong>Kuva Lich</strong> : <strong>Tenet Sister</strong>},
                not crafted from a Blueprint.
              </div>
            </div>
          </div>
        ) : isAcquired ? (
          <div className={FY_MODAL_BODY}>
            <div className={FY_KUVA_NOTICE}>
              <span className={FY_KUVA_ICON}>🎮</span>
              <div>
                <strong>{item.name}</strong> is acquired in-game and cannot be crafted in the Foundry.
              </div>
            </div>
          </div>
        ) : (
          <>
            <div className={FY_MODAL_TABS}>
              <button className={`${FY_MODE_TOGGLE} ${mode === "tree" ? FY_MODE_TOGGLE_ON : FY_MODE_TOGGLE_OFF}`} onClick={() => setMode("tree")}>Full tree</button>
              <button className={`${FY_MODE_TOGGLE} ${mode === "needs" ? FY_MODE_TOGGLE_ON : FY_MODE_TOGGLE_OFF}`} onClick={() => setMode("needs")}>What I need</button>
            </div>
            <div className={FY_MODAL_BODY}>
              {!recipe || !plan ? (
                <EmptyMessage>Loading…</EmptyMessage>
              ) : recipe.length === 0 ? (
                <EmptyMessage>No recipe data.</EmptyMessage>
              ) : mode === "tree" ? (
                distinct(recipe).map((node, i) => <TreeNode key={i} node={node} rows={rows} depth={0} />)
              ) : needs.length === 0 ? (
                <EmptyMessage>✓ You have everything needed.</EmptyMessage>
              ) : (
                <div className={FY_NEEDS_LIST}>
                  {needs.map(r => (
                    <div key={r.unique_name} className={FY_NEEDS_ROW}>
                      <span className={FY_NEEDS_NAME}>{r.name}</span>
                      <CraftCounts row={r} className={FY_NEEDS_COUNTS} />
                    </div>
                  ))}
                </div>
              )}
            </div>
          </>
        )}
      </div>
    </dialog>
  );
}

// ─── Craft card ───────────────────────────────────────────────────────────────

const CraftCard = memo(function CraftCard({ item, recipe, plan, inventory, relicDrops, relicNames, building, isTracked, onTrack, onOpen, subsummedWarframes, view }: {
  item: CatalogItem; recipe: RecipeComponent[] | null; plan: CraftPlan | undefined;
  inventory: Record<string, InventoryItem>; relicDrops: RelicDropMap;
  relicNames: Record<string, string>;
  building: Set<string>; isTracked: boolean;
  onTrack: (item: CatalogItem) => void;
  onOpen: (item: CatalogItem) => void;
  subsummedWarframes: Set<string>;
  view: ViewMode;
}) {
  const invEntry   = inventory[item.unique_name];
  const isOwned    = (invEntry?.quantity ?? 0) > 0;
  const rank       = invEntry?.mastery_rank;
  const effCap     = effectiveMaxCap(item);
  const isMastered = rank != null && effCap != null && rank >= effCap;
  const isSubsumed  = item.category === "Warframes" && subsummedWarframes.has(item.unique_name);
  const shards      = item.category === "Warframes" ? (invEntry?.archon_shards ?? []) : [];
  const formaCount  = invEntry?.forma_count ?? 0;
  const isCrafting = building.has(item.unique_name);
  const isKuva     = isLichWeapon(item);
  const parts = recipe ? distinct(recipe) : null;
  const ready = isReady(plan);

  if (view === "icons") {
    return (
      <div className={isOwned ? FY_ICON_CARD_OWNED : ready ? FY_ICON_CARD_READY : FY_ICON_CARD}
        title={`${item.name}${isOwned ? " (owned)" : ready ? " (ready)" : ""}`}
        onClick={() => onOpen(item)}>
        <ItemImg imageName={item.image_name} category={item.category} size={72} />
        {isOwned && <span className={FY_ICON_BADGE_OWNED}>✓✓</span>}
        {!isOwned && ready && <span className={FY_ICON_BADGE_READY}>⚡</span>}
      </div>
    );
  }

  if (view === "list" || view === "list-compact") {
    return (
      <div
        className={isOwned ? FY_ROW_OWNED : ready ? FY_ROW_READY : FY_ROW_SHELL}
        onClick={() => onOpen(item)}>
        {view === "list" && (
          <div className={FY_ROW_ICON}>
            <ItemImg imageName={item.image_name} category={item.category} size={24} />
          </div>
        )}
        <div className={FY_ROW_NAME}>{item.name}</div>
        {item.mastery_req != null && item.mastery_req > 0 &&
          <span className={FY_ROW_MR}>MR {item.mastery_req}</span>}
        <div className={FY_ROW_STATUS}>
          {isMastered && <span className={FY_TAG_MASTERED} title="Mastered">★</span>}
          {isOwned && !isMastered && <span className={FY_TAG_OWNED}>✓✓</span>}
          {!isOwned && ready && <span className={FY_TAG_READY}>⚡</span>}
          {isCrafting && <span className={FY_TAG_FOUNDRY} title="Building">⚒</span>}
          {formaCount > 0 && <FormaIcon count={formaCount} />}
        </div>
        {item.source_type
          ? <span className={FY_ROW_ACQUIRED}>{item.source_type === "founders" ? "Founders Item" : "Acquired in-game"}</span>
          : parts && parts.length > 0
            ? <span className={FY_ROW_PARTS}>{parts.length} part{parts.length !== 1 ? "s" : ""}</span>
            : null}
      </div>
    );
  }

  if (view === "text-cards") {
    return (
      <div
        className={isOwned ? FY_TEXT_CARD_OWNED : ready ? FY_TEXT_CARD_READY : FY_TEXT_CARD}
        onClick={() => onOpen(item)}>
        <div className={FY_CTC_NAME}>{item.name}</div>
        <div className={FY_CTC_META}>
          {item.vaulted === true  && <span className={FY_VAULT_YES}>🔒 Vaulted</span>}
          {item.vaulted === false && <span className={FY_VAULT_NO}>🔓 Unvaulted</span>}
          {item.mastery_req != null && item.mastery_req > 0 &&
            <span className={FY_MR_REQ}>MR {item.mastery_req}</span>}
        </div>
        <div className={FY_CTC_TAGS}>
          {isMastered && <span className={FY_TAG_MASTERED} title="Mastered">★</span>}
          {isOwned && !isMastered && <span className={FY_TAG_OWNED}>✓✓</span>}
          {!isOwned && ready && <span className={FY_TAG_READY}>⚡</span>}
          {isCrafting && <span className={FY_TAG_FOUNDRY} title="Building">⚒</span>}
          {formaCount > 0 && <FormaIcon count={formaCount} />}
        </div>
      </div>
    );
  }

  return (
    <div
      className={isOwned ? FY_CARD_OWNED : ready ? FY_CARD_READY : FY_CARD}
      onClick={() => onOpen(item)}
    >
      {/* Col 1, rows 1-4: image block with star/wiki/name overlaid */}
      <div className={FY_CC_IMAGE}>
        <ItemImg imageName={item.image_name} category={item.category} size={78} />
        <button className={isTracked ? FY_CC_STAR_TRACKED : FY_CC_STAR}
          onClick={e => { e.stopPropagation(); onTrack(item); }}>{isTracked ? "★" : "☆"}</button>
        <button className={FY_CC_WIKI}
          onClick={e => { e.stopPropagation(); invoke(TAURI_COMMANDS.OPEN_URL, { url:`${WARFRAME_WIKI_BASE}/${item.name.replace(" Blueprint","").replace(/\s+/g,"_")}` }).catch(()=>{}); }}>wiki</button>
        <span className={FY_CC_NAME}>{item.name}</span>
      </div>

      {/* Col 1, row 5: MR requirement + subsumed indicator */}
      <div className={FY_CC_MR}>
        {isSubsumed && <img src={sentientIcon} className={FY_CC_SUBSUMED} title="Subsumed into Helminth" alt="Subsumed" />}
        {item.mastery_req != null && item.mastery_req > 0 &&
          <span className={FY_MR_REQ}>MR {item.mastery_req}</span>}
      </div>

      {/* Col 1, row 6: vault / kuva / acquired badges */}
      <div className={FY_CC_BADGES}>
        {item.vaulted === true  && <span className={FY_VAULT_YES}>🔒 Vaulted</span>}
        {item.vaulted === false && <span className={FY_VAULT_NO}>🔓 Unvaulted</span>}
        {isKuva && <span className={FY_TAG_KUVA} title="Lich/Sister">🔱</span>}
      </div>

      {/* Col 1, row 7: status tags */}
      <div className={FY_CC_TAGS}>
        {isMastered && <span className={FY_TAG_MASTERED} title="Mastered">★</span>}
        {isOwned && !isMastered && rank != null && <span className={FY_TAG_RANK}>R{rank}</span>}
        {isCrafting  && <span className={FY_TAG_FOUNDRY} title="Building">⚒</span>}
        {formaCount > 0 && <FormaIcon count={formaCount} />}
        {shards.length > 0 && <ArchonCrystalIcon shards={shards} />}
        {isOwned     && <span className={FY_CB_OWNED}>✓✓</span>}
        {!isOwned && ready && <span className={FY_CB_READY}>⚡</span>}
      </div>

      {/* Col 2, rows 1-7: ingredient list — rows grow to fill available height */}
      <div className={FY_CC_ING}>
        {recipe === null ? (
          <div className={FY_COMP_LOADING}>Loading…</div>
        ) : item.source_type ? (
          <div className={FY_COMP_ACQUIRED}>{item.source_type === "founders" ? "Founders Item" : "Acquired in-game"}</div>
        ) : recipe.length === 0 ? (
          <div className={FY_COMP_LOADING}>No recipe</div>
        ) : (
          parts!.map((comp, i) => (
            <CompRow key={i} comp={comp} plan={plan} inventory={inventory} relicDrops={relicDrops} relicNames={relicNames} />
          ))
        )}
      </div>
    </div>
  );
}, (prev, next) => {
  // Only re-render when props that affect this card's display actually change.
  // Avoids re-rendering all cards on every 10-second inventory scan.
  if (prev.view          !== next.view)          return false;
  if (prev.item          !== next.item)          return false;
  if (prev.recipe        !== next.recipe)        return false;
  if (prev.isTracked     !== next.isTracked)     return false;
  if (prev.building      !== next.building)      return false;
  if (prev.onTrack       !== next.onTrack)       return false;
  if (prev.onOpen        !== next.onOpen)        return false;
  if (prev.relicDrops    !== next.relicDrops)    return false;
  if (prev.relicNames    !== next.relicNames)    return false;
  if (prev.subsummedWarframes !== next.subsummedWarframes) return false;
  // Every re-plan yields fresh plan objects, so compare by content.
  if (JSON.stringify(prev.plan) !== JSON.stringify(next.plan)) return false;
  const k = prev.item.unique_name;
  if ((prev.inventory[k]?.quantity    ?? 0)    !== (next.inventory[k]?.quantity    ?? 0))    return false;
  if ((prev.inventory[k]?.mastery_rank ?? null) !== (next.inventory[k]?.mastery_rank ?? null)) return false;
  const pShards = prev.inventory[prev.item.unique_name]?.archon_shards;
  const nShards = next.inventory[next.item.unique_name]?.archon_shards;
  if ((pShards?.length ?? 0) !== (nShards?.length ?? 0)) return false;
  if ((prev.inventory[prev.item.unique_name]?.forma_count ?? 0) !== (next.inventory[next.item.unique_name]?.forma_count ?? 0)) return false;
  return true;
});

// ─── Foundry ─────────────────────────────────────────────────────────────────

const CRAFT_CATEGORIES = [
  "All", "Warframes", "Primary", "Secondary", "Melee",
  "Companions", "Archwing", "Operator Weapons", "Parts", "Blueprints", "Miscellaneous",
];

export default function Foundry({ inventory, refreshKey, crafting, subsummedWarframes = new Set(), tracked, onTrackToggle, pageSize = 30, filters, onFiltersChange, filterPresets, onFilterPresetsChange, onOpenSettings }: Props) {
  const { catalog, relicDropMap } = useCatalog();
  const [craftable, setCraftable] = useState<CatalogItem[]>([]);
  const [recipes, setRecipes]     = useState<Map<string, RecipeComponent[]>>(new Map());
  const [blueprintResults, setBlueprintResults] = useState<Record<string, string>>({});
  const [modalItem, setModalItem] = useState<CatalogItem | null>(null);
  const [inputSearch, setInputSearch] = useState(filters.search);
  const [page, setPage] = useState(0);
  const [craftView, setCraftView] = useState<ViewMode>(() =>
    (localStorage.getItem(PREFERENCE_KEYS.FOUNDRY_VIEW) as ViewMode | null) ?? "cards"
  );

  // Refs so debounce closure always reads latest values without stale captures
  const filtersRef = useRef(filters);
  filtersRef.current = filters;
  const onFiltersChangeRef = useRef(onFiltersChange);
  onFiltersChangeRef.current = onFiltersChange;
  const lastCommittedSearchRef = useRef(filters.search);

  const trackedSet = useMemo(() => new Set(tracked), [tracked]);

  // Sync local input when parent resets search through Clear filters. Skip when
  // filters.search is just catching up to a commit we ourselves just sent — otherwise
  // a keystroke typed in the gap between that commit firing and this effect running
  // would get clobbered back to the stale pre-keystroke value.
  useEffect(() => {
    if (filters.search === lastCommittedSearchRef.current) return;
    setInputSearch(filters.search);
    lastCommittedSearchRef.current = filters.search;
  }, [filters.search]); // eslint-disable-line

  // Wait 150 ms after last keystroke before propagating to parent filters
  useEffect(() => {
    if (inputSearch === filtersRef.current.search) return;
    const id = setTimeout(() => {
      const f = filtersRef.current;
      lastCommittedSearchRef.current = inputSearch;
      onFiltersChangeRef.current({ ...f, search: inputSearch, ...(inputSearch ? { activeCat: "All" as any } : {}) });
    }, 150);
    return () => clearTimeout(id);
  }, [inputSearch]); // eslint-disable-line

  const { search, activeCat, filterPrime, filterNonPrime, filterVaulted, filterUnvaulted, filterMastered, filterUnmastered, filterOwned, filterUnowned, filterReady, filterLvlCap, ignoreFormaKuva } = filters;
  const set = <K extends keyof FoundryFilters>(k: K, v: FoundryFilters[K]) => onFiltersChange({ ...filters, [k]: v });

  useEffect(() => {
    let cancelled = false;
    invoke<CatalogItem[]>(TAURI_COMMANDS.GET_CRAFTABLE_ITEMS)
      .then(items => { if (!cancelled) setCraftable(items); })
      .catch(() => { if (!cancelled) setCraftable([]); });
    invoke<Record<string, string>>(TAURI_COMMANDS.GET_BLUEPRINT_RESULTS)
      .then(results => { if (!cancelled) setBlueprintResults(results); })
      .catch(() => {});
    return () => { cancelled = true; };
  }, [refreshKey]);

  const relicDrops = relicDropMap;
  const relicNames = useMemo(() => {
    const map: Record<string, string> = {};
    for (const i of catalog) if (i.category === "Relics") map[i.unique_name] = i.name;
    return map;
  }, [catalog]);

  // A Foundry job carries the blueprint path, so it is resolved to the item it builds before matching catalog items.
  const building = useMemo(() =>
    new Set(crafting.map(c => blueprintResults[c.unique_name] ?? c.unique_name)),
    [crafting, blueprintResults]);

  const candidates = useMemo(() => {
    const searchTerms = splitSearchTerms(search);
    return craftable
      .filter(i => i.category === activeCat || activeCat === "All")
      .filter(i => matchesSearchTerms(searchTerms, i.name))
      .filter(i => !filterPrime    || i.name.includes("Prime") || i.vaulted != null)
      .filter(i => !filterNonPrime || (!i.name.includes("Prime") && i.vaulted == null))
      .filter(i => !filterVaulted   || i.vaulted === true)
      .filter(i => !filterUnvaulted || i.vaulted === false)
      .filter(i => {
        if (!filterMastered && !filterUnmastered) return true;
        if (!i.masterable) return false; // WFCD says not masterable → exclude from both filters
        const rank = inventory[i.unique_name]?.mastery_rank ?? 0;
        const cap = effectiveMaxCap(i) ?? 30;
        return filterMastered ? rank >= cap : rank < cap;
      })
      .filter(i => {
        if (!filterOwned && !filterUnowned) return true;
        if (ignoreFormaKuva && (i.name.includes("Forma") || i.name === "Kuva")) return filterOwned;
        const owned = (inventory[i.unique_name]?.quantity ?? 0) > 0;
        return filterOwned ? owned : !owned;
      })
      .filter(i => !filterReady || (inventory[i.unique_name]?.quantity ?? 0) === 0)
      .filter(i => !filterLvlCap || (i.max_level_cap != null && i.max_level_cap > 30));
  }, [craftable, activeCat, search, filterPrime, filterNonPrime, filterVaulted, filterUnvaulted,
      filterMastered, filterUnmastered, filterOwned, filterUnowned, filterReady, filterLvlCap, ignoreFormaKuva,
      // Only pull in inventory when a filter that actually reads it is active.
      // Without this guard, every 10-second scanner update re-renders all 100+ cards.
      (filterMastered || filterUnmastered || filterOwned || filterUnowned || filterReady) ? inventory : null,
  ]);

  // Tracked ids with no recipe stay visible so tracking never looks like data loss.
  // They are rendered apart from `visible`, so they never count toward craftable totals.
  const unknownTracked = useMemo(() => {
    if (activeCat !== "All") return [];
    const terms = splitSearchTerms(search);
    const nameOf = (id: string) => catalog.find(c => c.unique_name === id)?.name ?? id;
    return missingFrom(tracked, craftable)
      .map(id => ({ id, name: nameOf(id) }))
      .filter(u => matchesSearchTerms(terms, u.name));
  }, [tracked, craftable, catalog, activeCat, search]);

  const PAGE_SIZE = pageSize;
  const pageOf = useCallback((items: CatalogItem[]) => items.slice(page * PAGE_SIZE, (page + 1) * PAGE_SIZE), [page, PAGE_SIZE]);

  // One standalone plan per card, so a badge agrees with the modal, which plans its item alone.
  // When the ⚡ filter is on every candidate needs a plan, and otherwise only the page does.
  const planTargets = useMemo(() => (filterReady ? candidates : pageOf(candidates)).map(i => i.unique_name), [candidates, filterReady, pageOf]);
  const plans = usePlanCrafts(planTargets, inventory, true);

  const visible = useMemo(() => filterReady ? candidates.filter(i => isReady(plans[i.unique_name])) : candidates, [candidates, filterReady, plans]);

  // Reset to page 1 when the user changes a filter, search, or category —
  // but NOT when inventory or recipes update in the background.
  // Without this guard, every 10-second scan resets the page mid-browse.
  useEffect(() => { setPage(0); }, [ // eslint-disable-line
    activeCat, search, filterPrime, filterNonPrime, filterVaulted, filterUnvaulted,
    filterMastered, filterUnmastered, filterOwned, filterUnowned, filterReady, filterLvlCap, ignoreFormaKuva,
    craftable, pageSize,
  ]);
  const pageCount = Math.ceil(visible.length / PAGE_SIZE);
  const pagedItems = useMemo(() => pageOf(visible), [visible, pageOf]);

  // Only fetch recipes for cards on the current page; the previous full-catalog
  // request retained every recipe while this page was hidden.
  useEffect(() => {
    const toLoad = pagedItems.filter(i => !recipes.has(i.unique_name));
    if (toLoad.length === 0) return;
    let cancelled = false;
    invoke<RecipeMap>(TAURI_COMMANDS.GET_RECIPES_BULK, {
      uniqueNames: toLoad.map(i => i.unique_name),
    }).then(result => {
      if (cancelled) return;
      startTransition(() => {
        setRecipes(prev => {
          const next = new Map(prev);
          for (const item of toLoad) {
            next.set(item.unique_name, result[item.unique_name] ?? []);
          }
          return next;
        });
      });
    }).catch(() => {});
    return () => { cancelled = true; };
  }, [pagedItems, recipes]);

  // Load recipe for modal item
  useEffect(() => {
    if (!modalItem || recipes.has(modalItem.unique_name)) return;
    invoke<RecipeComponent[]>(TAURI_COMMANDS.GET_RECIPE, { uniqueName: modalItem.unique_name })
      .then(r => setRecipes(prev => new Map(prev).set(modalItem.unique_name, r ?? [])))
      .catch(() => {});
  }, [modalItem]);

  const handleTrack = useCallback((item: CatalogItem) => {
    onTrackToggle(item.unique_name);
  }, [onTrackToggle]);

  const handleOpen = useCallback((item: CatalogItem) => {
    setModalItem(item);
  }, []);

  const categoryCounts = useMemo(() => {
    const counts: Record<string, number> = { All: craftable.length };
    for (const i of craftable) counts[i.category] = (counts[i.category] ?? 0) + 1;
    return counts;
  }, [craftable]);

  const modalRecipe = modalItem ? (recipes.get(modalItem.unique_name) ?? null) : null;

  return (
    <div className={FY_ROOT}>

      {/* ── Modal overlay ── */}
      {modalItem && (
        <RecipeModal
          item={modalItem}
          recipe={modalRecipe}
          inventory={inventory}
          isTracked={tracked.includes(modalItem.unique_name)}
          onTrack={() => handleTrack(modalItem)}
          onClose={() => setModalItem(null)}
          building={building}
        />
      )}

      {/* ── Col 1: Category sidebar ── */}
      <div className={FY_SIDEBAR}>
        <div className={FY_SEARCH_WRAP}>
          <FoundrySearch placeholder="Search (comma-separated)…" value={inputSearch}
            onChange={e => setInputSearch(e.target.value)} />
        </div>
        {CRAFT_CATEGORIES.map(cat => (
          <CategoryButton key={cat} active={activeCat === cat} label={cat}
            className={FY_SIDEBAR_CAT} labelClassName={FY_CAT_LABEL}
            onClick={() => onFiltersChange({ ...filters, activeCat: cat, search: "" })}>
            {categoryCounts[cat] ? (
              <span className={CAT_COUNT}><span className={CAT_TOTAL}>{categoryCounts[cat]}</span></span>
            ) : null}
          </CategoryButton>
        ))}
      </div>

      {/* ── Col 2: Card grid ── */}
      <div className={FY_MAIN}>
        <FilterBar>
          <FilterChip active={filterPrime} onClick={() => set("filterPrime", !filterPrime)}>Prime</FilterChip>
          <FilterChip active={filterNonPrime} onClick={() => set("filterNonPrime", !filterNonPrime)}>Non-Prime</FilterChip>
          <FilterChip active={filterVaulted} onClick={() => set("filterVaulted", !filterVaulted)}>🔒 Vaulted</FilterChip>
          <FilterChip active={filterUnvaulted} onClick={() => set("filterUnvaulted", !filterUnvaulted)}>🔓 Unvaulted</FilterChip>
          <FilterSeparator />
          <FilterChip active={filterOwned} onClick={() => set("filterOwned", !filterOwned)}>✓ Owned</FilterChip>
          <FilterChip active={filterUnowned} onClick={() => set("filterUnowned", !filterUnowned)}>✕ Unowned</FilterChip>
          <FilterChip active={ignoreFormaKuva} onClick={() => set("ignoreFormaKuva", !ignoreFormaKuva)} title="Treat Forma and Kuva as always owned when filtering">Ignore Forma/Kuva</FilterChip>
          <FilterChip active={filterReady} onClick={() => set("filterReady", !filterReady)}>⚡ Ready</FilterChip>
          <FilterSeparator />
          <FilterChip active={filterMastered} onClick={() => onFiltersChange({ ...filters, filterMastered: !filterMastered, filterUnmastered: false })}>★ Mastered</FilterChip>
          <FilterChip active={filterUnmastered} onClick={() => onFiltersChange({ ...filters, filterUnmastered: !filterUnmastered, filterMastered: false })}>☆ Unmastered</FilterChip>
          <FilterSeparator />
          <FilterChip active={filterLvlCap} onClick={() => onFiltersChange({ ...filters, filterLvlCap: !filterLvlCap, ...(!filterLvlCap ? { activeCat: "All" } : {}) })}>Lvl &gt; 30</FilterChip>
          <FilterSeparator />
          <FilterPresets module="foundry" {...{ filters, onFiltersChange, filterPresets, onFilterPresetsChange, onOpenSettings }} />
          <span className="ml-auto text-11 text-muted">{visible.length} items</span>
          <ViewToggle view={craftView} onChange={v => { setCraftView(v); localStorage.setItem(PREFERENCE_KEYS.FOUNDRY_VIEW, v); }} />
          <HelpTip items={[
            { swatch: "rgba(240,192,64,.5)", icon: "✓✓", label: "Owned",          desc: "Gold border + ✓✓ — item built and in inventory" },
            { swatch: "rgba(56,139,253,.5)", icon: "⚡",  label: "Ready to craft", desc: "Blue border + ⚡ — all parts collected" },
            { swatch: "rgba(240,192,64,.4)", icon: "BP",  label: "Blueprint",      desc: "Gold comp row — blueprint in inventory" },
            { swatch: "rgba(63,185,80,.4)",  icon: "✓",   label: "Part owned",     desc: "Green comp row — component in inventory" },
            { icon: "★",  label: "★ Mastered", desc: "Item levelled to its max rank" },
            { icon: "⚒",  label: "⚒ Building", desc: "Currently crafting in the Foundry" },
            { icon: "MR", label: "MR{n}",       desc: "Required Mastery Rank to use" },
          ]} />
        </FilterBar>

        <div className={craftGridClass(craftView)}>
          {visible.length === 0 && (
            <EmptyMessage>
              {craftable.length === 0 ? "No recipes loaded — refresh item list first." : "No items match."}
            </EmptyMessage>
          )}
          {page === 0 && unknownTracked.map(u => (
            <div key={u.id} className={FY_TEXT_CARD} title={u.id}>
              <div className={FY_CTC_NAME}>{u.name}</div>
              <div className={FY_CTC_META}><span className="italic text-muted">Recipe unknown</span></div>
              <button className="ml-auto text-muted hover:text-foreground cursor-pointer" title="Untrack" onClick={() => onTrackToggle(u.id)}>★</button>
            </div>
          ))}
          {pagedItems.map(item => (
            <CraftCard
              key={item.unique_name}
              item={item}
              recipe={recipes.has(item.unique_name) ? recipes.get(item.unique_name)! : null}
              plan={plans[item.unique_name]}
              inventory={inventory}
              relicDrops={relicDrops}
              relicNames={relicNames}
              building={building}
              isTracked={trackedSet.has(item.unique_name)}
              onTrack={handleTrack}
              onOpen={handleOpen}
              subsummedWarframes={subsummedWarframes}
              view={craftView}
            />
          ))}
        </div>
        {pageCount > 1 && (
          <div className={FY_PAGINATION}>
            <SecondaryButton disabled={page === 0} onClick={() => setPage(p => p - 1)}>← Prev</SecondaryButton>
            <span className={FY_PG_LABEL}>Page {page + 1} of {pageCount}</span>
            <SecondaryButton disabled={page >= pageCount - 1} onClick={() => setPage(p => p + 1)}>Next →</SecondaryButton>
          </div>
        )}
      </div>

    </div>
  );
}
