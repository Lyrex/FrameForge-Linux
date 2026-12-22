import { useEffect, useState, type Dispatch, type MutableRefObject, type SetStateAction } from "react";
import { invoke } from "@tauri-apps/api/core";
import { emit } from "@tauri-apps/api/event";
import { notify, ensurePermission } from "./lib/notify";
import { notices, notifyFailure } from "./lib/notices";
import EeLogSettings from "./EeLogSettings";
import StatsDataTransfer from "./statistics/StatsDataTransfer";
import UpdateCheckRow from "./update/UpdateCheck";
import type { UpdateAvailable } from "./update/updater";
import { formatBytes } from "./lib/formatters";
import { hidePickOverlay, hideRewardOverlay, hideRivenOverlay, placePickOverlay, showPickOverlay, showRewardOverlay, showRivenDummy, showRivenOverlay } from "./lib/overlayWindows";
import FilterPresets from "./shared/FilterPresets";
import { ActionButton, DangerButton, SecondaryButton } from "./shared/ui/ActionButton";
import { ModalCloseButton } from "./shared/ui/ModalCloseButton";
import { PREFERENCE_KEYS } from "./constants/preferences";
import { CLOCK_FORMAT_OPTIONS, FOUNDRY_PAGE_SIZE_OPTIONS, MASTERY_EXCLUDE_OPTIONS, RELIC_OVERLAY_PRIORITY_OPTIONS, RELIC_PICK_LINES_OPTIONS, RELIC_PICK_PRIORITY_OPTIONS } from "./constants/settings";
import { TAURI_COMMANDS, TAURI_EVENTS } from "./constants/tauri";
import type { ArchonShard, QuantityMap } from "./types/items";
import type { ChangeLogEntry } from "./types/inventory";
import type { ClockFormat } from "./lib/clockFormat";
import { MODAL_OVERLAY, useModal } from "./shared/useModal";
import type { FoundryPageSize, MasteryExclude, OverlayOffsets, RelicOverlayPriority, RelicPickLines, RelicPickPriority } from "./types/settings";
import type { SettingsPatch } from "./types/tauri";
import { OVERLAY_OFFSET_LIMIT, clampOverlayOffset } from "./types/settings";
import type { FilterPresetModule, FilterPresetSettings } from "./types/filterPresets";
import type { FoundryFilters, InventoryFilters, MarketFilters, RelicFilters } from "./types/filters";
import type { PlatformCapabilities } from "./lib/platform";
import { ROW_CLASS, ROW_INFO_CLASS, ROW_LABEL_CLASS, ROW_DESC_CLASS, SECTION_CLASS, SECTION_TITLE_CLASS, SECTION_MSG_CLASS } from "./shared/settingsStyles";

type SettingsTab = "general" | "overlays" | "market" | "filters" | "accessibility" | "notifications" | "data" | "debugging";
type Setter<T> = Dispatch<SetStateAction<T>>;
type ScannerMods = Record<string, { total: number; by_rank: Record<string, number> }>;
type ArchonShards = Record<string, ArchonShard[]>;

const SELECT_CLASS = "shrink-0 cursor-pointer rounded-5 border border-border bg-surface px-2 py-0.75 text-12 text-foreground [color-scheme:dark] hover:border-accent/50 focus:border-accent focus:outline-none";
const STEP_BTN_CLASS = "flex min-w-0 cursor-pointer items-center justify-center border-0 border-border bg-white/3 p-0 text-6 leading-none text-muted first:border-b hover:bg-accent/18 hover:text-accent focus-visible:outline focus-visible:outline-accent focus-visible:-outline-offset-1";
const DEBUG_TABLE_CLASS = "grid grid-cols-[1fr_auto_auto_auto] items-center gap-x-2 gap-y-3";
const CAPTURE_LABELS = {
  x11: "X11 (the game runs through XWayland or X11, or is not running)",
  kdeWayland: "KDE Wayland (native Wayland game)",
  wlroots: "wlroots Wayland (native Wayland game on sway, Hyprland, niri, river, labwc or COSMIC)",
  portal: "Screen sharing (native Wayland game). Choose the Warframe window here before you play, or the desktop asks over the game at the first capture.",
  unsupportedWayland: "Native Wayland game on a desktop FrameForge cannot capture: it offers no screen-sharing portal. Remove the Proton Wayland launch option.",
};
const TOGGLE_BUTTON_CLASS = "min-w-16";
const toggleButtonClass = (active: boolean) => TOGGLE_BUTTON_CLASS + (active ? " border-accent! bg-accent/15!" : "");
const disabledClass = (disabled: boolean, debugOpacity = false) => disabled ? debugOpacity ? " opacity-40 pointer-events-none" : " opacity-45 pointer-events-none" : "";
const clearButtonClass = (hasData: boolean) => hasData ? "border-[var(--color-danger)]! text-danger!" : "";

export interface SettingsModalProps {
  arbOverlayEnabled: boolean; setArbOverlayEnabled: Setter<boolean>;
  onClose: () => void;
  settingsTab: SettingsTab;
  setSettingsTab: (tab: SettingsTab) => void;
  settingsFilterModule: FilterPresetModule; setSettingsFilterModule: Setter<FilterPresetModule>;
  filterPresets: FilterPresetSettings; setFilterPresets: Setter<FilterPresetSettings>;
  inventoryFilters: InventoryFilters; setInventoryFilters: Setter<InventoryFilters>;
  foundryFilters: FoundryFilters; setFoundryFilters: Setter<FoundryFilters>;
  marketFilters: MarketFilters; setMarketFilters: Setter<MarketFilters>;
  relicFilters: RelicFilters; setRelicFilters: Setter<RelicFilters>;
  foundryPageSize: FoundryPageSize; setFoundryPageSize: Setter<FoundryPageSize>; masteryExclude: MasteryExclude; setMasteryExclude: Setter<MasteryExclude>; saveSettings: (patch: SettingsPatch) => Promise<boolean>;
  memoryScannerEnabled: boolean; setMemoryScannerEnabled: Setter<boolean>; modularPopout: boolean; setModularPopout: Setter<boolean>; overlayStatus: string; overlaysEnabled: boolean; setOverlaysEnabled: Setter<boolean>;
  overlayEnabled: boolean; setOverlayEnabled: Setter<boolean>; overlayPriority: RelicOverlayPriority; setOverlayPriority: Setter<RelicOverlayPriority>;
  overlayOffsets: OverlayOffsets; setOverlayOffsets: Setter<OverlayOffsets>;
  rivenEnabled: boolean; setRivenEnabled: Setter<boolean>;
  relicPickEnabled: boolean; setRelicPickEnabled: Setter<boolean>; relicPickPriority: RelicPickPriority; setRelicPickPriority: Setter<RelicPickPriority>;
  relicPickLines: RelicPickLines; setRelicPickLines: Setter<RelicPickLines>; wfmLoggedIn: boolean;
  wfmInvisibleOnStart: boolean; setWfmInvisibleOnStart: Setter<boolean>; wfmInvisibleOnStartRef: MutableRefObject<boolean>; wfmInvisibleOnClose: boolean; setWfmInvisibleOnClose: Setter<boolean>; wfmInvisibleOnCloseRef: MutableRefObject<boolean>;
  wfmAutoInvisible: boolean; setWfmAutoInvisible: Setter<boolean>; wfmAutoInvisibleMins: number; setWfmAutoInvisibleMins: Setter<number>; wfmRecordSales: boolean; setWfmRecordSales: Setter<boolean>; colorblindMode: boolean; setColorblindMode: Setter<boolean>; textScale: number; setTextScale: Setter<number>;
  clockFormat: ClockFormat; setClockFormat: Setter<ClockFormat>; itemCount: number; recipeCount: number; handleFetch: () => Promise<void>; fetching: boolean; fetchMsg: string;
  fissureNotifications: boolean; onFissureNotificationsChange: (enabled: boolean) => void;
  setQuantities: Setter<QuantityMap>; setScannerMods: Setter<ScannerMods>; setMasteryData: Setter<Record<string, number>>; setArchonShards: Setter<ArchonShards>; setFormaData: Setter<QuantityMap>;
  setChangeLog: Setter<ChangeLogEntry[]>; setLastChanged: Setter<Record<string, number>>; setItemsRefreshKey: Setter<number>;
  blobLogEnabled: boolean; setBlobLogEnabled: Setter<boolean>;
  clearApiInventory: () => void;
  warframeApiEnabled: boolean; setWarframeApiEnabled: Setter<boolean>; apiLogEnabled: boolean; setApiLogEnabled: Setter<boolean>;
  wfmWhisperLogEnabled: boolean; setWfmWhisperLogEnabled: Setter<boolean>;
  setShowInventoryBatchPreview: Setter<boolean>; autoDiagEnabled: boolean; setAutoDiagEnabled: Setter<boolean>;
  appVersion: string;
  onUpdateFound: (update: UpdateAvailable) => void;
}

function FactoryResetButton() {
  const [confirm, setConfirm] = useState(false);
  const [resetting, setResetting] = useState(false);
  if (!confirm) return <DangerButton onClick={() => setConfirm(true)}>Factory Reset</DangerButton>;
  return <div className="flex items-center gap-2"><span className="text-12 text-danger">Are you sure? This cannot be undone.</span><DangerButton disabled={resetting} onClick={() => { setResetting(true); invoke(TAURI_COMMANDS.FACTORY_RESET).catch(e => { setResetting(false); notifyFailure("Factory reset failed")(e); }); }}>{resetting ? "Resetting…" : "Yes, reset"}</DangerButton><SecondaryButton onClick={() => setConfirm(false)}>Cancel</SecondaryButton></div>;
}

// Marks every cache due at once; the background scheduler picks the work up on
// its next tick, so the button reports that it was queued, not that it is done.
function RefreshAllButton() {
  const [state, setState] = useState<"idle" | "loading" | "err">("idle");
  const label = state === "loading" ? "Refreshing…" : state === "err" ? "Failed" : "Refresh Now";
  return (
    <SecondaryButton
      className={`min-w-25 ${state === "err" ? "border-field-error!" : ""}`}
      disabled={state === "loading"}
      onClick={() => {
        setState("loading");
        invoke(TAURI_COMMANDS.REFRESH_ALL_CACHES)
          .then(() => setTimeout(() => setState("idle"), 5000))
          .catch(() => { setState("err"); setTimeout(() => setState("idle"), 4000); });
      }}
    >{label}</SecondaryButton>
  );
}

export default function SettingsModal(props: SettingsModalProps) {
  const { settingsTab, setSettingsTab, settingsFilterModule, setSettingsFilterModule, filterPresets, setFilterPresets, inventoryFilters, setInventoryFilters, foundryFilters, setFoundryFilters, marketFilters, setMarketFilters, relicFilters, setRelicFilters, foundryPageSize, setFoundryPageSize, saveSettings, memoryScannerEnabled, setMemoryScannerEnabled, modularPopout, setModularPopout, overlayStatus, overlaysEnabled, setOverlaysEnabled, overlayEnabled, setOverlayEnabled, overlayPriority, setOverlayPriority, overlayOffsets, setOverlayOffsets, rivenEnabled, setRivenEnabled, relicPickEnabled, setRelicPickEnabled, relicPickPriority, setRelicPickPriority, relicPickLines, setRelicPickLines, masteryExclude, setMasteryExclude, wfmLoggedIn, wfmInvisibleOnStart, setWfmInvisibleOnStart, wfmInvisibleOnStartRef, wfmInvisibleOnClose, setWfmInvisibleOnClose, wfmInvisibleOnCloseRef, wfmAutoInvisible, setWfmAutoInvisible, wfmAutoInvisibleMins, setWfmAutoInvisibleMins, wfmRecordSales, setWfmRecordSales, colorblindMode, setColorblindMode, textScale, setTextScale, clockFormat, setClockFormat, itemCount, recipeCount, handleFetch, fetching, fetchMsg, fissureNotifications, onFissureNotificationsChange, setQuantities, setScannerMods, setMasteryData, setArchonShards, setFormaData, setChangeLog, setLastChanged, setItemsRefreshKey, clearApiInventory, blobLogEnabled, setBlobLogEnabled, warframeApiEnabled, setWarframeApiEnabled, apiLogEnabled, setApiLogEnabled, wfmWhisperLogEnabled, setWfmWhisperLogEnabled, setShowInventoryBatchPreview, autoDiagEnabled, setAutoDiagEnabled, appVersion, arbOverlayEnabled, setArbOverlayEnabled, onUpdateFound } = props;
  const [clearMsg, setClearMsg] = useState("");
  const [notifyTestResult, setNotifyTestResult] = useState("");
  const [overlayLogCopied, setOverlayLogCopied] = useState(false);
  const [diagCapturing, setDiagCapturing] = useState(false);
  const [diagPath, setDiagPath] = useState<string | null>(null);
  const [memoryProbing, setMemoryProbing] = useState(false);
  const [apiUrlScanning, setApiUrlScanning] = useState(false);
  const [rawScanning, setRawScanning] = useState(false);
  const [relicPickOcrTesting, setRelicPickOcrTesting] = useState(false);
  const [relicPickOcrResult, setRelicPickOcrResult] = useState<string | null>(null);
  const [relicPickTestEra, setRelicPickTestEra] = useState("LITH");
  const [relicPickTestResult, setRelicPickTestResult] = useState<string | null>(null);
  const [eeLogTail, setEeLogTail] = useState<string | null>(null);
  // The game can start or switch driver while Settings is closed, so ask again on each visit.
  const [capture, setCapture] = useState<PlatformCapabilities["capture"]>("x11");
  const [debugCatEnabled, setDebugCatEnabled] = useState(false);
  const [blobLogSize, setBlobLogSize] = useState(0);
  const [apiLogSize, setApiLogSize] = useState(0);
  const [rawScanSize, setRawScanSize] = useState(0);
  const [probeSize, setProbeSize] = useState(0);
  const [unmatchedPathsSize, setUnmatchedPathsSize] = useState(0);
  const [diagFolderSize, setDiagFolderSize] = useState(0);
  // The sizes only label the Clear buttons, so a failed read keeps the last value.
  const reloadDebugSizes = () => {
    invoke<number>(TAURI_COMMANDS.GET_DEBUG_DATA_SIZE, { which: "blobs"           }).then(setBlobLogSize).catch(() => {});
    invoke<number>(TAURI_COMMANDS.GET_DEBUG_DATA_SIZE, { which: "api_logs"        }).then(setApiLogSize).catch(() => {});
    invoke<number>(TAURI_COMMANDS.GET_DEBUG_DATA_SIZE, { which: "raw_scan"        }).then(setRawScanSize).catch(() => {});
    invoke<number>(TAURI_COMMANDS.GET_DEBUG_DATA_SIZE, { which: "probe"           }).then(setProbeSize).catch(() => {});
    invoke<number>(TAURI_COMMANDS.GET_DEBUG_DATA_SIZE, { which: "unmatched_paths" }).then(setUnmatchedPathsSize).catch(() => {});
    invoke<number>(TAURI_COMMANDS.GET_DIAG_FOLDER_SIZE).then(setDiagFolderSize).catch(() => {});
  };
  useEffect(() => {
    if (settingsTab !== "debugging") return;
    reloadDebugSizes();
    invoke<PlatformCapabilities>("get_platform_capabilities").then(c => setCapture(c.capture)).catch(() => {});
    const id = setInterval(reloadDebugSizes, 60_000);
    return () => clearInterval(id);
  }, [settingsTab]); // eslint-disable-line

  // Preview visibility is local to Settings; live game data always takes precedence.
  const [rewardShown, setRewardShown] = useState(false);
  const [pickShown,   setPickShown]   = useState(false);
  const [rivenShown,    setRivenShown]    = useState(false);
  const [notifPermissionDenied, setNotifPermissionDenied] = useState(false);
  const [wfmWhisperLogCopied, setWfmWhisperLogCopied] = useState(false);
  const [logView, setLogView] = useState<{ title: string; text: string } | null>(null);
  const closePreviews = () => {
    // Live game data replaces a stuck preview anyway.
    if (rewardShown) hideRewardOverlay().catch(() => {});
    if (pickShown) hidePickOverlay().catch(() => {});
    if (rivenShown) hideRivenOverlay().catch(() => {});
    setRewardShown(false);
    setPickShown(false);
    setRivenShown(false);
  };
  const closeSettings = () => {
    closePreviews();
    props.onClose();
  };
  const [arbOverlayTestResult, setArbOverlayTestResult] = useState<string | null>(null);
  const modal = useModal(closeSettings);

  // ── Position offset row (Settings → Overlays) ─────────────────────────────
  // Adds a pixel delta on top of the overlay's built-in placement; 0 = default.
  const offsetRow = (keyX: keyof OverlayOffsets, keyY: keyof OverlayOffsets, disabled: boolean) => {
    const saveOffsets = async (next: OverlayOffsets) => {
      setOverlayOffsets(next);
      localStorage.setItem(PREFERENCE_KEYS.OVERLAY_OFFSETS, JSON.stringify(next));
      // Rust reads offsets from settings.json, so wait for the write to land
      // before re-applying placement of an overlay that is currently shown.
      await saveSettings({ overlayOffsets: next });
      try {
        if (rewardShown) await showRewardOverlay();
        if (pickShown)   await placePickOverlay();
        if (rivenShown)  await showRivenOverlay();
      } catch (e) { notifyFailure("Could not move the overlay preview")(e); }
    };
    const setAxis = (key: keyof OverlayOffsets, n: number) => {
      void saveOffsets({ ...overlayOffsets, [key]: clampOverlayOffset(n) });
    };
    const resetOffsets = () => {
      void saveOffsets({ ...overlayOffsets, [keyX]: 0, [keyY]: 0 });
    };
    const axisInput = (key: keyof OverlayOffsets, axis: "X" | "Y") => (
      <div className="grid h-6.5 w-14 grid-cols-[1fr_16px] overflow-hidden rounded-5 border border-border bg-background transition-colors duration-120 hover:border-accent/65 focus-within:border-accent/65">
        <input
          className="h-6 min-w-0 w-full border-0 bg-transparent px-1.25 text-right text-12 text-foreground tabular-nums outline-none [appearance:textfield] [&::-webkit-inner-spin-button]:appearance-none [&::-webkit-outer-spin-button]:appearance-none"
          type="number" min={-OVERLAY_OFFSET_LIMIT} max={OVERLAY_OFFSET_LIMIT} step={10}
          value={overlayOffsets[key]}
          aria-label={`${axis} offset`}
          onChange={e => { const n = e.target.valueAsNumber; if (!Number.isNaN(n)) setAxis(key, n); }}
        />
        <div className="grid grid-rows-2 border-l border-border">
          <button type="button" className={STEP_BTN_CLASS} aria-label={`Increase ${axis} offset`} onClick={() => setAxis(key, overlayOffsets[key] + 10)}>▲</button>
          <button type="button" className={STEP_BTN_CLASS} aria-label={`Decrease ${axis} offset`} onClick={() => setAxis(key, overlayOffsets[key] - 10)}>▼</button>
        </div>
      </div>
    );
    return (
      <div className={`${ROW_CLASS} mt-2${disabledClass(disabled)}`}>
        <div className={ROW_INFO_CLASS}>
          <span className={ROW_LABEL_CLASS}>Position offset</span>
          <span className={ROW_DESC_CLASS}>Moves the overlay this many pixels from its built-in spot. 0 keeps the current placement.</span>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          <span className="w-2.25 text-center text-11 text-muted">X</span>
          {axisInput(keyX, "X")}
          <span className="w-2.25 text-center text-11 text-muted">Y</span>
          {axisInput(keyY, "Y")}
          <SecondaryButton className="min-w-14 h-6.5 leading-none" disabled={overlayOffsets[keyX] === 0 && overlayOffsets[keyY] === 0}
            onClick={resetOffsets}>Reset</SecondaryButton>
        </div>
      </div>
    );
  };

  return (
      <dialog className={`${MODAL_OVERLAY} z-300 bg-black/60 p-5`} aria-label="Settings" {...modal}>
        <div
          className="flex w-[min(849px,95vw)] flex-col rounded-12 border border-border bg-surface shadow-[0_20px_60px_rgba(0,0,0,.6)]"
          style={{ height: "calc(90vh / var(--ff-scale, 1))", maxHeight: "calc(90vh / var(--ff-scale, 1))" }}
          onClick={e => e.stopPropagation()}
        >
          <div className="flex shrink-0 items-center justify-between border-b border-border px-5 py-4">
            <span className="text-15 font-semibold">Settings</span>
            <ModalCloseButton onClick={closeSettings}>✕</ModalCloseButton>
          </div>

          <div className="flex min-h-0 flex-1">
            {/* ── Sidebar nav ── */}
            <nav className="flex min-w-32.5 shrink-0 flex-col gap-0.5 border-r border-border px-2 py-2.5">
              {(["general", "overlays", "market", "filters", "accessibility", "notifications", "data", "debugging"] as const).map(tab => (
                <button
                  key={tab}
                  className={`cursor-pointer rounded-6 border-none px-3 py-1.75 text-left text-13 transition-colors duration-120 ${settingsTab === tab ? "bg-accent/15 font-semibold text-accent" : "bg-transparent text-muted hover:bg-white/6 hover:text-foreground"}`}
                  aria-current={settingsTab === tab ? "page" : undefined}
                  onClick={() => setSettingsTab(tab)}
                >
                  {tab.charAt(0).toUpperCase() + tab.slice(1)}
                </button>
              ))}
            </nav>

            {/* ── Tab content ── */}
            <div className="flex flex-1 flex-col overflow-y-auto py-2">

              {/* ════════════ GENERAL ════════════ */}
              {settingsTab === "general" && <>

                {/* Foundry */}
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Foundry</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Items per page</span>
                      <span className={ROW_DESC_CLASS}>How many items to show per page in the Foundry browser.</span>
                    </div>
                    <select aria-label="Items per page" className={SELECT_CLASS} value={foundryPageSize}
                      onChange={e => {
                        const next = Number(e.target.value) as FoundryPageSize;
                        setFoundryPageSize(next);
                      }}>
                      {FOUNDRY_PAGE_SIZE_OPTIONS.map(size => <option key={size} value={size}>{size}</option>)}
                    </select>
                  </div>
                </div>

                {/* Mastery */}
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Mastery</div>
                  <div className="flex flex-col gap-2.5">
                    {MASTERY_EXCLUDE_OPTIONS.map(({ key, label, desc }) => (
                      <div className={ROW_CLASS} key={key}>
                        <div className={ROW_INFO_CLASS}>
                          <span className={ROW_LABEL_CLASS}>{label}</span>
                          <span className={ROW_DESC_CLASS}>{desc}</span>
                        </div>
                        <SecondaryButton
                          aria-label={label} aria-pressed={masteryExclude[key]} className={toggleButtonClass(masteryExclude[key])}
                          onClick={() => {
                            const next = { ...masteryExclude, [key]: !masteryExclude[key] };
                            setMasteryExclude(next);
                          }}
                        >{masteryExclude[key] ? "On" : "Off"}</SecondaryButton>
                      </div>
                    ))}
                  </div>
                </div>

                {/* Memory Scanner */}
                <div className={`${SECTION_CLASS}${memoryScannerEnabled ? " border-ducat/30" : ""}`}>
                  <div className={`${SECTION_TITLE_CLASS} flex items-center gap-2`}>
                    Memory Scanner
                    <span className="rounded-3 border border-ducat/35 bg-ducat/15 px-1.5 py-px text-10 font-bold text-ducat">
                      EULA GREY AREA
                    </span>
                  </div>
                  <div className="mb-2 text-11 leading-normal text-muted">
                    Reads live inventory, crafting jobs, and mod ranks from Warframe's process memory via <code className="text-10">process_vm_readv</code>. DE has historically tolerated read-only tools, but has not given explicit permission. Enable at your own risk.
                  </div>
                  <div className={ROW_CLASS}>
                    <div>
                      <span className={ROW_LABEL_CLASS}>Enable</span>
                      <span className={ROW_DESC_CLASS}>Required for live inventory, quantity tracking, and mod ranks</span>
                    </div>
                    <SecondaryButton
                      aria-label="Enable memory scanner" aria-pressed={memoryScannerEnabled}
                      className={`${TOGGLE_BUTTON_CLASS}${memoryScannerEnabled ? " border-ducat! bg-ducat/15! text-ducat!" : ""}`}
                        onClick={() => setMemoryScannerEnabled(v => !v)}
                    >
                      {memoryScannerEnabled ? "On" : "Off"}
                    </SecondaryButton>
                  </div>
                </div>

                {/* Warframe API */}
                <div className={`${SECTION_CLASS}${warframeApiEnabled ? " border-ducat/30" : ""}`}>
                  <div className={`${SECTION_TITLE_CLASS} flex items-center gap-2`}>
                    Warframe API
                    <span className="rounded-3 border border-ducat/35 bg-ducat/15 px-1.5 py-px text-10 font-bold text-ducat">
                      AT YOUR OWN RISK
                    </span>
                  </div>
                  <div className="mb-2 text-11 leading-normal text-muted">
                    Reads the session token the running game holds and fetches your inventory from DE's servers, filling in items the memory scanner has not seen. Unlike the memory scanner, DE can see these requests server-side and has not sanctioned them. Your password is never read or sent.
                  </div>
                  <div className={ROW_CLASS}>
                    <div>
                      <span className={ROW_LABEL_CLASS}>Enable</span>
                      <span className={ROW_DESC_CLASS}>Polls every 5 minutes while Warframe is running</span>
                    </div>
                    <SecondaryButton
                      className={`${TOGGLE_BUTTON_CLASS}${warframeApiEnabled ? " border-ducat! bg-ducat/15! text-ducat!" : ""}`}
                        onClick={() => setWarframeApiEnabled(v => !v)}
                    >
                      {warframeApiEnabled ? "On" : "Off"}
                    </SecondaryButton>
                  </div>
                </div>

                {/* Modular Window */}
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Modular Window</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Pop-out</span>
                      <span className={ROW_DESC_CLASS}>Detach the Modular Window into its own floating window.</span>
                    </div>
                    <SecondaryButton
                      aria-label="Pop-out modular window" aria-pressed={modularPopout} className={toggleButtonClass(modularPopout)}
                      onClick={() => {
                        const next = !modularPopout;
                        setModularPopout(next);
                      }}
                    >{modularPopout ? "On" : "Off"}</SecondaryButton>
                  </div>
                </div>

              </>}

              {/* ════════════ OVERLAYS ════════════ */}
              {settingsTab === "overlays" && <>

                <div className={SECTION_CLASS}>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Overlays</span>
                      <span className={ROW_DESC_CLASS}>Enable or disable all automatic overlays.</span>
                    </div>
                    <SecondaryButton aria-label="Overlays" aria-pressed={overlaysEnabled} className={toggleButtonClass(overlaysEnabled)} onClick={async () => {
                      const next = !overlaysEnabled;
                      setOverlaysEnabled(next);
                      localStorage.setItem(PREFERENCE_KEYS.OVERLAYS_ENABLED, String(next));
                      if (!next) {
                        closePreviews();
                        // Emit only fails once the webview is tearing down.
                        emit(TAURI_EVENTS.OVERLAYS_DISABLED, {}).catch(() => {});
                      }
                      await invoke(TAURI_COMMANDS.SET_OVERLAYS_ENABLED, { enabled: next }).catch(notifyFailure("Could not change the overlay setting"));
                      if (!next) emit(TAURI_EVENTS.OVERLAYS_DISABLED, {}).catch(() => {});
                    }}>{overlaysEnabled ? "On" : "Off"}</SecondaryButton>
                  </div>
                  <div className={ROW_CLASS + " mt-2"}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Show all overlays</span>
                      <span className={ROW_DESC_CLASS}>Show every overlay preview at once.</span>
                    </div>
                    <SecondaryButton aria-label="Show all overlays" aria-pressed={rewardShown && pickShown && rivenShown} className={toggleButtonClass(rewardShown && pickShown && rivenShown)} onClick={() => {
                      if (rewardShown && pickShown && rivenShown) {
                        hideRewardOverlay().catch(notifyFailure("Could not hide the overlay preview"));
                        hidePickOverlay().catch(notifyFailure("Could not hide the overlay preview"));
                        hideRivenOverlay().catch(notifyFailure("Could not hide the overlay preview"));
                        setRewardShown(false);
                        setPickShown(false);
                        setRivenShown(false);
                      } else {
                        showRewardOverlay().catch(notifyFailure("Could not show the overlay preview"));
                        showPickOverlay().catch(notifyFailure("Could not show the overlay preview"));
                        showRivenDummy().catch(notifyFailure("Could not show the overlay preview"));
                        setRewardShown(true);
                        setPickShown(true);
                        setRivenShown(true);
                      }
                    }}>{rewardShown && pickShown && rivenShown ? "Hide all overlays" : "Show all overlays"}</SecondaryButton>
                  </div>
                </div>

                {/* Relic Overlay */}
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Relic Reward Overlay</div>
                  {overlayStatus && (
                    <div className="mb-1.5 rounded-4 bg-white/5 px-2 py-1 font-mono text-12 text-connected">
                      {overlayStatus}
                    </div>
                  )}
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Enable</span>
                      <span className={ROW_DESC_CLASS}>Auto-shows reward cards when a Void Fissure screen is detected.</span>
                    </div>
                    <SecondaryButton
                      aria-label="Enable relic reward overlay" aria-pressed={overlayEnabled} className={toggleButtonClass(overlayEnabled)}
                      onClick={() => {
                        const next = !overlayEnabled;
                        setOverlayEnabled(next);
                        localStorage.setItem(PREFERENCE_KEYS.OVERLAY_ENABLED, String(next));
                        if (!next) {
                          // Emit only fails once the webview is tearing down.
                          emit(TAURI_EVENTS.RELIC_SCREEN, true).catch(() => {});
                        }
                      }}
                    >{overlayEnabled ? "On" : "Off"}</SecondaryButton>
                  </div>
                  <div className={ROW_CLASS + " mt-2"}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Pick priority</span>
                      <span className={ROW_DESC_CLASS}>Which card the overlay highlights as the best pick.</span>
                    </div>
                    <select
                      aria-label="Pick priority"
                      className={SELECT_CLASS}
                      value={overlayPriority}
                      disabled={!overlayEnabled}
                      onChange={e => {
                        const next = e.target.value as RelicOverlayPriority;
                        setOverlayPriority(next);
                        localStorage.setItem(PREFERENCE_KEYS.OVERLAY_PRIORITY, next);
                      }}
                    >
                      {RELIC_OVERLAY_PRIORITY_OPTIONS.map(priority => (
                        <option key={priority} value={priority}>{priority === "completion" ? "Item Completion" : priority === "setPlat" ? "Most Set Value (plat)" : priority === "plat" ? "Most Plat (item)" : "Most Ducats"}</option>
                      ))}
                    </select>
                  </div>
                  {offsetRow("relicX", "relicY", !overlayEnabled)}
                  <div className={ROW_CLASS + " mt-2"}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Show</span>
                      <span className={ROW_DESC_CLASS}>Show the overlay with dummy data; real rewards take over during a run.</span>
                    </div>
                    <SecondaryButton aria-label="Show relic reward overlay" aria-pressed={rewardShown} className={toggleButtonClass(rewardShown)}
                      onClick={() => {
                        if (rewardShown) { hideRewardOverlay().catch(notifyFailure("Could not hide the overlay preview")); setRewardShown(false); }
                        else { showRewardOverlay().catch(notifyFailure("Could not show the overlay preview")); setRewardShown(true); }
                      }}>{rewardShown ? "Hide" : "Show"}</SecondaryButton>
                  </div>
                </div>

                <EeLogSettings saveSettings={saveSettings} />

                {/* Relic Pick Overlay */}
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Relic Pick Overlay</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Enable</span>
                      <span className={ROW_DESC_CLASS}>Show the relic pick overlay when opening the relic selection screen.</span>
                    </div>
                    <SecondaryButton
                      aria-label="Enable relic pick overlay" aria-pressed={relicPickEnabled} className={toggleButtonClass(relicPickEnabled)}
                      onClick={() => {
                        const next = !relicPickEnabled;
                        setRelicPickEnabled(next);
                        invoke(TAURI_COMMANDS.SET_RELIC_PICK_ENABLED, { enabled: next });
                      }}
                    >{relicPickEnabled ? "On" : "Off"}</SecondaryButton>
                  </div>
                  <div className={`${ROW_CLASS} mt-2${disabledClass(!relicPickEnabled)}`}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Recommendation Base</span>
                      <span className={ROW_DESC_CLASS}>How relics are ranked in the overlay.</span>
                    </div>
                    <select aria-label="Recommendation base" className={SELECT_CLASS} value={relicPickPriority}
                      onChange={e => {
                        const next = e.target.value as RelicPickPriority;
                        setRelicPickPriority(next);
                      }}>
                      {RELIC_PICK_PRIORITY_OPTIONS.map(priority => (
                        <option key={priority} value={priority}>{priority === "unowned" ? "Unowned / Mastery" : priority === "ducat" ? "Most Ducats (EV)" : "Most Platinum (EV)"}</option>
                      ))}
                    </select>
                  </div>
                  <div className={`${ROW_CLASS} mt-2${disabledClass(!relicPickEnabled)}`}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Shown Lines Per Relic</span>
                      <span className={ROW_DESC_CLASS}>How much reward detail to show per relic card.</span>
                    </div>
                    <select aria-label="Shown lines per relic" className={SELECT_CLASS} value={relicPickLines}
                      onChange={e => {
                        const next = e.target.value as RelicPickLines;
                        setRelicPickLines(next);
                      }}>
                      {RELIC_PICK_LINES_OPTIONS.map(lines => (
                        <option key={lines} value={lines}>{lines === "all" ? "All items" : lines === "best" ? "Only most valuable" : "Score summary only"}</option>
                      ))}
                    </select>
                  </div>
                  {offsetRow("relicPickX", "relicPickY", !relicPickEnabled)}
                  <div className={`${ROW_CLASS} mt-2`}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Show</span>
                      <span className={ROW_DESC_CLASS}>Show the overlay with your relics; dummy data when the inventory has none.</span>
                    </div>
                    <SecondaryButton aria-label="Show relic pick overlay" aria-pressed={pickShown} className={toggleButtonClass(pickShown)}
                      onClick={() => {
                        if (pickShown) { hidePickOverlay().catch(notifyFailure("Could not hide the overlay preview")); setPickShown(false); }
                        else { showPickOverlay().catch(notifyFailure("Could not show the overlay preview")); setPickShown(true); }
                      }}>{pickShown ? "Hide" : "Show"}</SecondaryButton>
                  </div>
                </div>

                {/* Riven Overlay */}
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Riven Overlay</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Enable</span>
                      <span className={ROW_DESC_CLASS}>Show the riven overlay when a riven card screen is detected.</span>
                    </div>
                    <SecondaryButton
                      aria-label="Enable riven overlay" aria-pressed={rivenEnabled} className={toggleButtonClass(rivenEnabled)}
                      onClick={() => {
                        const next = !rivenEnabled;
                        setRivenEnabled(next);
                        localStorage.setItem(PREFERENCE_KEYS.RIVEN_OVERLAY_ENABLED, String(next));
                      }}
                    >{rivenEnabled ? "On" : "Off"}</SecondaryButton>
                  </div>
                  {offsetRow("rivenX", "rivenY", !rivenEnabled)}
                  <div className={`${ROW_CLASS} mt-2`}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Show</span>
                      <span className={ROW_DESC_CLASS}>Show the riven overlay; dummy data unless a real analysis is loaded.</span>
                    </div>
                    <SecondaryButton aria-label="Show riven overlay" aria-pressed={rivenShown} className={toggleButtonClass(rivenShown)}
                      onClick={() => {
                        if (rivenShown) { hideRivenOverlay().catch(notifyFailure("Could not hide the overlay preview")); setRivenShown(false); }
                        else { showRivenDummy().catch(notifyFailure("Could not show the overlay preview")); setRivenShown(true); }
                      }}>{rivenShown ? "Hide" : "Show"}</SecondaryButton>
                  </div>
                </div>

                {/* Arbitration Summary Overlay */}
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Arbitration Summary Overlay</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Enable</span>
                      <span className={ROW_DESC_CLASS}>Briefly show a completed arbitration run's numbers over the game. Runs are recorded either way.</span>
                    </div>
                    <SecondaryButton
                      aria-label="Enable arbitration summary overlay" aria-pressed={arbOverlayEnabled} className={toggleButtonClass(arbOverlayEnabled)}
                      onClick={() => {
                        const next = !arbOverlayEnabled;
                        setArbOverlayEnabled(next);
                        invoke(TAURI_COMMANDS.SET_ARBITRATION_OVERLAY_ENABLED, { enabled: next });
                      }}
                    >{arbOverlayEnabled ? "On" : "Off"}</SecondaryButton>
                  </div>
                </div>

              </>}

              {/* ════════════ MARKET ════════════ */}
              {settingsTab === "market" && <>
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Cached Data</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Force Refresh</span>
                      <span className={ROW_DESC_CLASS}>Re-download prices, the item catalogue, drop tables and riven data right now. Use this if anything looks stale or missing.</span>
                    </div>
                    <RefreshAllButton />
                  </div>
                </div>
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Status Automation</div>
                  {!wfmLoggedIn && (
                    <div className="mb-2.5 rounded-5 bg-white/4 px-2.5 py-1.5 text-11 leading-normal text-muted">
                      Log in to warframe.market in the <strong>Market</strong> tab to enable these features.
                    </div>
                  )}
                  <div className={ROW_CLASS + disabledClass(!wfmLoggedIn)}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Go Invisible on startup</span>
                      <span className={ROW_DESC_CLASS}>When FrameForge opens, immediately set your WFM status to Invisible.</span>
                    </div>
                    <SecondaryButton
                      aria-label="Go invisible on startup" aria-pressed={wfmInvisibleOnStart} className={toggleButtonClass(wfmInvisibleOnStart)}
                      onClick={() => {
                        const next = !wfmInvisibleOnStart;
                        setWfmInvisibleOnStart(next);
                        wfmInvisibleOnStartRef.current = next;
                      }}
                    >{wfmInvisibleOnStart ? "On" : "Off"}</SecondaryButton>
                  </div>

                  <div className={`${ROW_CLASS} mt-2${disabledClass(!wfmLoggedIn)}`}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Go Invisible on close</span>
                      <span className={ROW_DESC_CLASS}>Before FrameForge exits (X button or taskbar close), set your WFM status to Invisible.</span>
                    </div>
                    <SecondaryButton
                      aria-label="Go invisible on close" aria-pressed={wfmInvisibleOnClose} className={toggleButtonClass(wfmInvisibleOnClose)}
                      onClick={() => {
                        const next = !wfmInvisibleOnClose;
                        setWfmInvisibleOnClose(next);
                        wfmInvisibleOnCloseRef.current = next;
                      }}
                    >{wfmInvisibleOnClose ? "On" : "Off"}</SecondaryButton>
                  </div>

                  <div className={`${ROW_CLASS} mt-2${disabledClass(!wfmLoggedIn)}`}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Auto-invisible timer</span>
                      <span className={ROW_DESC_CLASS}>
                        After{" "}
                        <input
                          type="number" min={1} max={480} value={wfmAutoInvisibleMins} aria-label="Auto-invisible minutes"
                          disabled={!wfmAutoInvisible}
                          className="w-12 rounded-4 border border-border bg-surface px-1 py-px text-center text-12 text-foreground"
                          onChange={e => {
                            const v = Math.max(1, Math.min(480, parseInt(e.target.value) || 30));
                            setWfmAutoInvisibleMins(v);
                          }}
                        />{" "}
                        minutes, automatically set status to Invisible.
                      </span>
                    </div>
                    <SecondaryButton
                      aria-label="Auto-invisible timer" aria-pressed={wfmAutoInvisible} className={toggleButtonClass(wfmAutoInvisible)}
                      onClick={() => {
                        const next = !wfmAutoInvisible;
                        setWfmAutoInvisible(next);
                      }}
                    >{wfmAutoInvisible ? "On" : "Off"}</SecondaryButton>
                  </div>
                </div>
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Sale Automation</div>
                  <div className={ROW_CLASS + disabledClass(!wfmLoggedIn)}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Record automatic sales</span>
                      <span className={ROW_DESC_CLASS}>Record automatically detected sales in your warframe.market statistics. When off, FrameForge only reduces or removes the listing. Recorded sales cannot be undone from FrameForge.</span>
                    </div>
                    <SecondaryButton
                      aria-label="Record automatic sales" aria-pressed={wfmRecordSales} className={toggleButtonClass(wfmRecordSales)}
                      onClick={() => {
                        const next = !wfmRecordSales;
                        setWfmRecordSales(next);
                      }}
                    >{wfmRecordSales ? "On" : "Off"}</SecondaryButton>
                  </div>
                </div>
              </>}

              {/* ════════════ FILTERS ════════════ */}
              {settingsTab === "filters" && <>
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Filter Presets</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Page</span>
                      <span className={ROW_DESC_CLASS}>Manage saved and pinned presets for one page.</span>
                    </div>
                    <select aria-label="Filter preset page" className={SELECT_CLASS} value={settingsFilterModule} onChange={event => setSettingsFilterModule(event.target.value as FilterPresetModule)}>
                      <option value="inventory">Inventory</option>
                      <option value="foundry">Foundry</option>
                      <option value="market">Market Sets</option>
                      <option value="relics">Relic Browser</option>
                    </select>
                  </div>
                  <div className={ROW_CLASS + " mt-3"}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Restore previous filters on active preset click</span>
                      <span className={ROW_DESC_CLASS}>When clicking an active pinned preset again, restore the filters from before it was applied instead of clearing filters.</span>
                    </div>
                    <SecondaryButton aria-label="Restore previous filters on active preset click" aria-pressed={filterPresets.restorePreviousFiltersOnPresetClick} className={toggleButtonClass(filterPresets.restorePreviousFiltersOnPresetClick)} onClick={() => setFilterPresets(current => ({ ...current, restorePreviousFiltersOnPresetClick: !current.restorePreviousFiltersOnPresetClick }))}>{filterPresets.restorePreviousFiltersOnPresetClick ? "On" : "Off"}</SecondaryButton>
                  </div>
                </div>
                {settingsFilterModule === "inventory" && <FilterPresets variant="settings" module="inventory" filters={inventoryFilters} onFiltersChange={setInventoryFilters} filterPresets={filterPresets} onFilterPresetsChange={setFilterPresets} />}
                {settingsFilterModule === "foundry" && <FilterPresets variant="settings" module="foundry" filters={foundryFilters} onFiltersChange={setFoundryFilters} filterPresets={filterPresets} onFilterPresetsChange={setFilterPresets} />}
                {settingsFilterModule === "market" && <FilterPresets variant="settings" module="market" filters={marketFilters} onFiltersChange={setMarketFilters} filterPresets={filterPresets} onFilterPresetsChange={setFilterPresets} />}
                {settingsFilterModule === "relics" && <FilterPresets variant="settings" module="relics" filters={relicFilters} onFiltersChange={setRelicFilters} filterPresets={filterPresets} onFilterPresetsChange={setFilterPresets} />}
              </>}

              {/* ════════════ ACCESSIBILITY ════════════ */}
              {settingsTab === "accessibility" && <>
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Appearance</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Colorblind Mode</span>
                      <span className={ROW_DESC_CLASS}>Adds ✓ / ✓✓ symbols to relic reward boxes so status doesn't rely on color alone.</span>
                    </div>
                    <SecondaryButton
                      aria-label="Colorblind mode" aria-pressed={colorblindMode} className={toggleButtonClass(colorblindMode)}
                      onClick={() => {
                        const next = !colorblindMode;
                        setColorblindMode(next);
                        localStorage.setItem(PREFERENCE_KEYS.COLORBLIND_MODE, String(next));
                      }}
                    >{colorblindMode ? "On" : "Off"}</SecondaryButton>
                  </div>
                  <div className={ROW_CLASS + " mt-2"}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Text Size</span>
                      <span className={ROW_DESC_CLASS}>{Math.round(textScale * 100)}%</span>
                    </div>
                    <input type="range" min="0.8" max="2.0" step="0.1" value={textScale} aria-label="Text size"
                      className="w-30"
                      onChange={e => {
                        const v = parseFloat(e.target.value);
                        setTextScale(v);
                        document.documentElement.style.setProperty("--ff-scale", v.toString());
                        localStorage.setItem(PREFERENCE_KEYS.TEXT_SCALE, v.toString());
                      }} />
                  </div>
                  <div className={ROW_CLASS + " mt-2"}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Clock Format</span>
                      <span className={ROW_DESC_CLASS}>How times are displayed throughout the app.{clockFormat === "auto" ? " System locale: " + navigator.language : ""}</span>
                    </div>
                    <div className="flex gap-1">
                      {CLOCK_FORMAT_OPTIONS.map(f => (
                        <SecondaryButton key={f} aria-pressed={clockFormat === f} className={"min-w-11" + (clockFormat === f ? " border-accent! bg-accent/15!" : "")}
                          onClick={() => {
                            setClockFormat(f);
                          }}>
                          {f === "auto" ? "Auto" : f}
                        </SecondaryButton>
                      ))}
                    </div>
                  </div>
                </div>
              </>}

              {/* ════════════ NOTIFICATIONS ════════════ */}
              {settingsTab === "notifications" && <>
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Fissure Watches</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Enable</span>
                      <span className={ROW_DESC_CLASS}>Desktop notification when a fissure matching one of your Timers watches appears.</span>
                    </div>
                    <SecondaryButton
                      aria-label="Enable fissure watches" aria-pressed={fissureNotifications} className={toggleButtonClass(fissureNotifications) + (fissureNotifications ? " text-accent!" : "")}
                      onClick={async () => {
                        if (fissureNotifications) { onFissureNotificationsChange(false); return; }
                        // Turn it back off when the OS refuses, rather than leaving
                        // it on promising alerts that cannot arrive.
                        const granted = await ensurePermission();
                        onFissureNotificationsChange(granted);
                        setNotifPermissionDenied(!granted);
                      }}
                    >
                      {fissureNotifications ? "On" : "Off"}
                    </SecondaryButton>
                  </div>
                  {notifPermissionDenied && (
                    <div className="mt-1.5 text-11 text-danger">Notifications are blocked for FrameForge in your system settings.</div>
                  )}
                </div>

                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Diagnostics</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Test Notification</span>
                      <span className={ROW_DESC_CLASS}>
                        Send a desktop notification now, to check the OS delivers them at all.
                        {notifyTestResult && <span className={"mt-0.5 block text-11 " + (notifyTestResult.startsWith("Sent") ? "text-success" : "text-danger")}>{notifyTestResult}</span>}
                      </span>
                    </div>
                    <SecondaryButton onClick={async () => {
                      setNotifyTestResult("");
                      if (!(await ensurePermission())) {
                        setNotifyTestResult("Permission denied — notifications are blocked for FrameForge in your system settings.");
                        return;
                      }
                      await notify("FrameForge", "Test notification — watched fissure alerts will look like this.");
                      setNotifyTestResult("Sent. If nothing appeared, the OS notification daemon is dropping it.");
                    }}>Send</SecondaryButton>
                  </div>
                </div>
              </>}

              {/* ════════════ DATA ════════════ */}
              {settingsTab === "data" && <>
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Item Database</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Catalog</span>
                      <span className={ROW_DESC_CLASS}>{itemCount.toLocaleString()} items · {recipeCount.toLocaleString()} recipes cached</span>
                    </div>
                    <SecondaryButton onClick={() => { closeSettings(); handleFetch(); }} disabled={fetching}>
                      {fetching ? "Fetching…" : "Refresh"}
                    </SecondaryButton>
                  </div>
                  {fetchMsg && <div className={SECTION_MSG_CLASS}>{fetchMsg}</div>}
                </div>
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Inventory Cache</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Clear Cache</span>
                      <span className={ROW_DESC_CLASS}>Reset all scanned quantities and changelog.</span>
                    </div>
                    <DangerButton
                      onClick={async () => {
                        try {
                          await invoke(TAURI_COMMANDS.CLEAR_CACHE);
                          setQuantities({});
                          setScannerMods({});
                          setMasteryData({});
                          setArchonShards({});
                          setFormaData({});
                          setChangeLog([]);
                          setLastChanged({});
                          clearApiInventory();
                          setItemsRefreshKey(k => k + 1);
                          setClearMsg("Cache cleared.");
                        } catch (e) { setClearMsg("Error: " + e); }
                      }}
                    >Clear Cache</DangerButton>
                  </div>
                  {clearMsg && <div className={SECTION_MSG_CLASS}>{clearMsg}</div>}
                </div>
                <StatsDataTransfer />
                <div className={SECTION_CLASS + " border-field-error/30"}>
                  <div className={SECTION_TITLE_CLASS + " text-danger"}>Factory Reset</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Reset Everything</span>
                      <span className={ROW_DESC_CLASS}>Delete all app data — settings, inventory cache, trade log, market prices, WFM login — and restart. Cannot be undone.</span>
                    </div>
                    <FactoryResetButton />
                  </div>
                </div>
              </>}

              {/* ════════════ DEBUGGING ════════════ */}
              {settingsTab === "debugging" && <>

                {logView && (
                  <div className={SECTION_CLASS}>
                    <div className="flex items-center justify-between">
                      <div className={SECTION_TITLE_CLASS}>{logView.title}</div>
                      <ModalCloseButton aria-label="Close log" onClick={() => setLogView(null)}>✕</ModalCloseButton>
                    </div>
                    <textarea key={logView.title + logView.text.length} readOnly autoFocus aria-label={logView.title} value={logView.text}
                      className="h-60 w-full resize-y rounded-4 border border-border bg-background p-2 font-mono text-11 text-foreground" />
                  </div>
                )}

                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Loggers</div>
                  <div className={DEBUG_TABLE_CLASS}>

                    {/* Inventory Snapshots */}
                    <div className={ROW_INFO_CLASS + disabledClass(!memoryScannerEnabled, true)}>
                      <span className={ROW_LABEL_CLASS}>Inventory Snapshots</span>
                      <span className={ROW_DESC_CLASS}>Saves a JSON snapshot on each memory scan.</span>
                    </div>
                    <SecondaryButton className={disabledClass(!memoryScannerEnabled, true)}
                      onClick={() => invoke(TAURI_COMMANDS.OPEN_DEBUG_FOLDER, { which: "blobs" }).catch(notifyFailure("Could not open the folder"))}>Go To Folder</SecondaryButton>
                    <SecondaryButton
                      aria-label="Inventory snapshots" aria-pressed={blobLogEnabled} className={toggleButtonClass(blobLogEnabled) + disabledClass(!memoryScannerEnabled, true)}
                        onClick={() => setBlobLogEnabled(v => !v)}>{blobLogEnabled ? "On" : "Off"}</SecondaryButton>
                    <SecondaryButton
                      className={clearButtonClass(blobLogSize > 0) + disabledClass(!memoryScannerEnabled, true)}
                      disabled={blobLogSize === 0}
                      onClick={() => invoke(TAURI_COMMANDS.CLEAR_DEBUG_DATA, { which: "blobs" }).then(() => setBlobLogSize(0)).catch(notifyFailure("Could not clear the data"))}
                    >{blobLogSize > 0 ? "Clear (" + formatBytes(blobLogSize) + ")" : "Clear"}</SecondaryButton>

                    {/* API Responses */}
                    <div className={ROW_INFO_CLASS + disabledClass(!warframeApiEnabled, true)}>
                      <span className={ROW_LABEL_CLASS}>API Responses</span>
                      <span className={ROW_DESC_CLASS}>Saves each raw Warframe API response as JSON.</span>
                    </div>
                    <SecondaryButton className={disabledClass(!warframeApiEnabled, true)}
                      onClick={() => invoke(TAURI_COMMANDS.OPEN_DEBUG_FOLDER, { which: "api_logs" }).catch(() => {})}>Go To Folder</SecondaryButton>
                    <SecondaryButton
                      className={toggleButtonClass(apiLogEnabled) + disabledClass(!warframeApiEnabled, true)}
                        onClick={() => setApiLogEnabled(v => !v)}>{apiLogEnabled ? "On" : "Off"}</SecondaryButton>
                    <SecondaryButton
                      className={clearButtonClass(apiLogSize > 0) + disabledClass(!warframeApiEnabled, true)}
                      disabled={apiLogSize === 0}
                      onClick={() => invoke(TAURI_COMMANDS.CLEAR_DEBUG_DATA, { which: "api_logs" }).then(() => setApiLogSize(0)).catch(notifyFailure("Could not clear the data"))}
                    >{apiLogSize > 0 ? "Clear (" + formatBytes(apiLogSize) + ")" : "Clear"}</SecondaryButton>

                    {/* WFM Whisper Log */}
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>WFM Whisper Log</span>
                      <span className={ROW_DESC_CLASS}>Raw EE.log line + parsed result for every suspected trade whisper. Off by default — leave off if you trade a lot.</span>
                    </div>
                    <SecondaryButton
                      aria-label="WFM whisper log" aria-pressed={wfmWhisperLogEnabled} className={toggleButtonClass(wfmWhisperLogEnabled)}
                      onClick={() => setWfmWhisperLogEnabled(v => !v)}>{wfmWhisperLogEnabled ? "On" : "Off"}</SecondaryButton>
                    <SecondaryButton onClick={async () => {
                      try { setLogView({ title: "WFM Whisper Log", text: await invoke<string>(TAURI_COMMANDS.GET_WFM_WHISPER_DEBUG_LOG) }); }
                      catch (e) { notifyFailure("Could not read the log")(e); }
                    }}>View</SecondaryButton>
                    <SecondaryButton onClick={async () => {
                      try {
                        const log = await invoke<string>(TAURI_COMMANDS.GET_WFM_WHISPER_DEBUG_LOG);
                        navigator.clipboard.writeText(log).then(() => {
                          setWfmWhisperLogCopied(true);
                          setTimeout(() => setWfmWhisperLogCopied(false), 1500);
                        }).catch(notifyFailure("Could not copy to the clipboard"));
                      }
                      catch (e) { notifyFailure("Could not read the log")(e); }
                    }}>{wfmWhisperLogCopied ? "✓ Copied" : "Copy"}</SecondaryButton>

                  </div>
                </div>

                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Inventory Preview</div>
                  <div className={ROW_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Incoming Batch</span>
                      <span className={ROW_DESC_CLASS}>Preview gained, lost, crafting, and mod rank changes without modifying your inventory.</span>
                    </div>
                    <SecondaryButton onClick={() => setShowInventoryBatchPreview(true)}>Preview</SecondaryButton>
                  </div>
                </div>

                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Diagnostics</div>
                  <div className={DEBUG_TABLE_CLASS}>

                    {/* Capture backend */}
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Screen Capture</span>
                      <span className={ROW_DESC_CLASS}>{CAPTURE_LABELS[capture]}</span>
                    </div>
                    {capture === "portal"
                      ? <SecondaryButton onClick={() => invoke("choose_shared_window").catch(notifyFailure("Could not open the share dialog"))}>Choose Window</SecondaryButton>
                      : <div />}
                    <div />
                    <div />

                    {/* Overlay Log */}
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Overlay Log</span>
                      <span className={ROW_DESC_CLASS}>Step-by-step log of the last relic overlay attempt.</span>
                    </div>
                    <div />{/* Go To Folder placeholder */}
                    <SecondaryButton onClick={async () => {
                      try { setLogView({ title: "Overlay Log", text: await invoke<string>(TAURI_COMMANDS.GET_OVERLAY_SESSION_LOG) }); }
                      catch (e) { notifyFailure("Could not read the log")(e); }
                    }}>View</SecondaryButton>
                    <SecondaryButton onClick={async () => {
                      try {
                        const log = await invoke<string>(TAURI_COMMANDS.GET_OVERLAY_SESSION_LOG);
                        navigator.clipboard.writeText(log).then(() => {
                          setOverlayLogCopied(true);
                          setTimeout(() => setOverlayLogCopied(false), 1500);
                        }).catch(notifyFailure("Could not copy to the clipboard"));
                      }
                      catch (e) { notifyFailure("Could not read the log")(e); }
                    }}>{overlayLogCopied ? "✓ Copied" : "Copy"}</SecondaryButton>

                    {/* Auto-capture */}
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Auto-capture</span>
                      <span className={ROW_DESC_CLASS}>Automatically saves a screenshot and OCR session log for every relic reward screen. One folder is created per relic in the diagnostics directory.</span>
                    </div>
                    <SecondaryButton onClick={() => invoke(TAURI_COMMANDS.OPEN_DEBUG_FOLDER, { which: "diag" }).catch(notifyFailure("Could not open the folder"))}>Go To Folder</SecondaryButton>
                    <SecondaryButton
                      aria-label="Auto-capture" aria-pressed={autoDiagEnabled} className={toggleButtonClass(autoDiagEnabled)}
                      onClick={() => {
                        const next = !autoDiagEnabled;
                        setAutoDiagEnabled(next);
                        localStorage.setItem(PREFERENCE_KEYS.AUTO_DIAGNOSTICS, String(next));
                      }}>{autoDiagEnabled ? "On" : "Off"}</SecondaryButton>
                    <SecondaryButton
                      className={clearButtonClass(diagFolderSize > 0)}
                      disabled={diagFolderSize === 0}
                      onClick={() => invoke(TAURI_COMMANDS.CLEAR_DIAG_FOLDER).then(() => setDiagFolderSize(0)).catch(notifyFailure("Could not clear the data"))}
                    >{diagFolderSize > 0 ? "Clear (" + formatBytes(diagFolderSize) + ")" : "Clear"}</SecondaryButton>

                    {/* Manual Capture */}
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Manual Capture</span>
                      <span className={ROW_DESC_CLASS}>
                        Take a diagnostic screenshot + scan log right now.
                        {diagPath && <span className="mt-0.5 block text-11 text-success">Saved.</span>}
                      </span>
                    </div>
                    <SecondaryButton onClick={() => invoke(TAURI_COMMANDS.OPEN_DEBUG_FOLDER, { which: "manual_capture" }).catch(notifyFailure("Could not open the folder"))}>Go To Folder</SecondaryButton>
                    <SecondaryButton disabled={diagCapturing}
                      onClick={async () => {
                        setDiagCapturing(true); setDiagPath(null);
                        try { const p = await invoke<string>(TAURI_COMMANDS.CAPTURE_DIAGNOSTICS); setDiagPath(p); reloadDebugSizes(); }
                        catch (e) { setDiagPath(`Error: ${e}`); }
                        finally { setDiagCapturing(false); }
                      }}>{diagCapturing ? "Working…" : "Capture"}</SecondaryButton>
                    <div />{/* Clear placeholder */}

                    {/* Memory Probe */}
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Memory Probe</span>
                      <span className={ROW_DESC_CLASS}>Dumps inventory strings from Warframe's memory.</span>
                    </div>
                    <SecondaryButton onClick={() => invoke(TAURI_COMMANDS.OPEN_DEBUG_FOLDER, { which: "probe" }).catch(notifyFailure("Could not open the folder"))}>Go To Folder</SecondaryButton>
                    <SecondaryButton disabled={memoryProbing} onClick={() => {
                      setMemoryProbing(true);
                      invoke<string>(TAURI_COMMANDS.DUMP_MEMORY_PROBE)
                        .then(result => {
                          notices.info(`Probe complete — ${result.split("\n").filter(l => l.trim()).length} entries written.`);
                          reloadDebugSizes();
                        })
                        .catch(notifyFailure("Memory probe failed"))
                        .finally(() => setMemoryProbing(false));
                    }}>{memoryProbing ? "Running…" : "Run"}</SecondaryButton>
                    <SecondaryButton
                      className={clearButtonClass(probeSize > 0)}
                      disabled={probeSize === 0}
                      onClick={() => invoke(TAURI_COMMANDS.CLEAR_DEBUG_DATA, { which: "probe" }).then(() => setProbeSize(0)).catch(notifyFailure("Could not clear the data"))}
                    >{probeSize > 0 ? "Clear (" + formatBytes(probeSize) + ")" : "Clear"}</SecondaryButton>

                    {/* API URL Probe */}
                    <div className={ROW_INFO_CLASS + disabledClass(!warframeApiEnabled, true)}>
                      <span className={ROW_LABEL_CLASS}>API URL Probe</span>
                      <span className={ROW_DESC_CLASS}>Lists the API endpoints and parameters found in Warframe's memory.</span>
                    </div>
                    <div />{/* Go To Folder placeholder */}
                    <SecondaryButton className={disabledClass(!warframeApiEnabled, true)} disabled={apiUrlScanning} onClick={() => {
                      setApiUrlScanning(true);
                      invoke<string[]>(TAURI_COMMANDS.SCAN_WARFRAME_API_URLS)
                        .then(found => alert(found.length > 0 ? found.join("\n") : "No API strings found."))
                        .catch(e => alert("Probe failed: " + String(e)))
                        .finally(() => setApiUrlScanning(false));
                    }}>{apiUrlScanning ? "Running…" : "Run"}</SecondaryButton>
                    <div />{/* Clear placeholder */}

                    {/* Raw Memory Record */}
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Raw Memory Record</span>
                      <span className={ROW_DESC_CLASS}>{rawScanning ? "Recording — navigate in-game, then click Stop." : "Records all readable memory strings while you navigate in-game."}</span>
                    </div>
                    <SecondaryButton onClick={() => invoke(TAURI_COMMANDS.OPEN_DEBUG_FOLDER, { which: "raw_scan" }).catch(notifyFailure("Could not open the folder"))}>Go To Folder</SecondaryButton>
                    <ActionButton variant={rawScanning ? "danger" : "secondary"}
                      onClick={() => {
                        invoke<string>(TAURI_COMMANDS.TOGGLE_RAW_SCAN)
                          .then(status => { const active = status === "started"; setRawScanning(active); if (!active) reloadDebugSizes(); })
                          .catch(notifyFailure("Raw memory record failed"));
                      }}>{rawScanning ? "Stop" : "Record"}</ActionButton>
                    <SecondaryButton
                      className={clearButtonClass(rawScanSize > 0)}
                      disabled={rawScanSize === 0 || rawScanning}
                      onClick={() => invoke(TAURI_COMMANDS.CLEAR_DEBUG_DATA, { which: "raw_scan" }).then(() => setRawScanSize(0)).catch(notifyFailure("Could not clear the data"))}
                    >{rawScanSize > 0 ? "Clear (" + formatBytes(rawScanSize) + ")" : "Clear"}</SecondaryButton>


                  </div>
                </div>

                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Relic Pick Overlay</div>
                  <div className={DEBUG_TABLE_CLASS}>

                    {/* OCR Era Test */}
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>OCR Era Detect</span>
                      <span className={ROW_DESC_CLASS}>
                        Reads the top-left quarter of the Warframe window and reports which fissure era OCR finds.
                        {relicPickOcrResult && <span className="mt-0.5 block text-11 text-accent">{relicPickOcrResult}</span>}
                      </span>
                    </div>
                    <div />
                    <SecondaryButton disabled={relicPickOcrTesting} onClick={async () => {
                      setRelicPickOcrTesting(true); setRelicPickOcrResult(null);
                      try { setRelicPickOcrResult(await invoke<string>(TAURI_COMMANDS.DEBUG_DETECT_FISSURE_ERA)); }
                      catch (e) { setRelicPickOcrResult(`Error: ${e}`); }
                      finally { setRelicPickOcrTesting(false); }
                    }}>{relicPickOcrTesting ? "Running…" : "Test OCR"}</SecondaryButton>
                    <div />

                    {/* Test Overlay */}
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Test Overlay</span>
                      <span className={ROW_DESC_CLASS}>
                        Manually fire the relic pick overlay with a specific era.
                        {relicPickTestResult && <span className="mt-0.5 block text-11 text-accent">{relicPickTestResult}</span>}
                      </span>
                    </div>
                    <div />
                    <select
                      aria-label="Test overlay era"
                      className={SELECT_CLASS}
                      value={relicPickTestEra}
                      onChange={e => setRelicPickTestEra(e.target.value)}
                    >
                      {["LITH","MESO","NEO","AXI","ALL"].map(e => <option key={e} value={e}>{e}</option>)}
                    </select>
                    <SecondaryButton onClick={async () => {
                      setRelicPickTestResult(null);
                      try { setRelicPickTestResult(await invoke<string>(TAURI_COMMANDS.TEST_RELIC_PICK, { era: relicPickTestEra })); }
                      catch (e) { setRelicPickTestResult(`Error: ${e}`); }
                    }}>Launch</SecondaryButton>

                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Test Arbitration Summary Overlay</span>
                      <span className={ROW_DESC_CLASS}>
                        Fire the post-run overlay with a sample run. Ignores the enable setting.
                        {arbOverlayTestResult && <span className="mt-0.5 block text-11 text-accent">{arbOverlayTestResult}</span>}
                      </span>
                    </div>
                    <div />
                    <SecondaryButton onClick={async () => {
                      setArbOverlayTestResult(null);
                      try { setArbOverlayTestResult(await invoke<string>(TAURI_COMMANDS.TEST_ARBITRATION_OVERLAY)); }
                      catch (e) { setArbOverlayTestResult(`Error: ${e}`); }
                    }}>Launch</SecondaryButton>
                    <div />

                    {/* EE.log tail — reveals what string to trigger on */}
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>EE.log Tail</span>
                      <span className={ROW_DESC_CLASS}>
                        Open the relic screen in-game, then click this to see what EE.log wrote.
                        Paste the result here so we can find the correct trigger string.
                      </span>
                    </div>
                    <div />
                    <SecondaryButton onClick={async () => {
                      setEeLogTail(null);
                      try { setEeLogTail(await invoke<string>(TAURI_COMMANDS.DEBUG_EE_LOG_TAIL)); }
                      catch (e) { setEeLogTail(`Error: ${e}`); }
                    }}>Tail Log</SecondaryButton>
                    <div />
                    {eeLogTail && (
                      <div className="col-span-full mt-1">
                        <textarea
                          readOnly
                          aria-label="EE.log tail"
                          value={eeLogTail}
                          className="box-border h-40 w-full resize-y rounded-4 border border-border bg-background p-1.5 font-mono text-10 text-foreground"
                        />
                      </div>
                    )}

                  </div>
                </div>

                {/* ── Categorization Debug ── */}
                <div className={SECTION_CLASS}>
                  <div className={SECTION_TITLE_CLASS}>Categorization Debug</div>
                  <div className={DEBUG_TABLE_CLASS}>
                    <div className={ROW_INFO_CLASS}>
                      <span className={ROW_LABEL_CLASS}>Unmatched Paths</span>
                      <span className={ROW_DESC_CLASS}>
                        When on, writes a JSON file per scan to the Unmatched Paths folder for any inventory path with no WFCD match or that fell to the Misc catch-all.
                      </span>
                    </div>
                    <SecondaryButton
                      onClick={() => invoke(TAURI_COMMANDS.OPEN_DEBUG_FOLDER, { which: "unmatched_paths" }).catch(notifyFailure("Could not open the folder"))}>Go To Folder</SecondaryButton>
                    <SecondaryButton
                      aria-label="Unmatched paths" aria-pressed={debugCatEnabled} className={toggleButtonClass(debugCatEnabled)}
                      onClick={() => invoke<boolean>(TAURI_COMMANDS.TOGGLE_DEBUG_CATEGORIZATION).then(setDebugCatEnabled).catch(notifyFailure("Could not toggle categorization debugging"))}>
                      {debugCatEnabled ? "On" : "Off"}
                    </SecondaryButton>
                    <SecondaryButton
                      className={clearButtonClass(unmatchedPathsSize > 0)}
                      disabled={unmatchedPathsSize === 0}
                      onClick={() => invoke(TAURI_COMMANDS.CLEAR_DEBUG_DATA, { which: "unmatched_paths" }).then(() => setUnmatchedPathsSize(0)).catch(notifyFailure("Could not clear the data"))}>
                      {unmatchedPathsSize > 0 ? "Clear (" + formatBytes(unmatchedPathsSize) + ")" : "Clear"}
                    </SecondaryButton>
                  </div>
                </div>
                <UpdateCheckRow onUpdateFound={onUpdateFound} />

              </>}

              {/* ════ Shared About footer — always visible ════ */}
              <div className={`${SECTION_CLASS} mt-auto border-t border-b-0 border-border`}>
                <div className={ROW_CLASS}>
                  <div className={ROW_INFO_CLASS}>
                    <span className={ROW_LABEL_CLASS}>FrameForge</span>
                    <span className={ROW_DESC_CLASS}>Version <strong>{appVersion}</strong></span>
                  </div>
                </div>
              </div>

            </div>{/* end tab content */}
          </div>{/* end layout */}
        </div>
      </dialog>
    );


}
