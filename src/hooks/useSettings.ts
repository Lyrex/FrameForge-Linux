import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { PREFERENCE_KEYS } from "../constants/preferences";
import { TAURI_COMMANDS } from "../constants/tauri";
import {
  CLOCK_FORMAT_OPTIONS,
  DEFAULT_CLOCK_FORMAT,
  DEFAULT_FOUNDRY_PAGE_SIZE,
  DEFAULT_MASTERY_EXCLUDE,
  DEFAULT_RELIC_OVERLAY_PRIORITY,
  DEFAULT_RELIC_PICK_LINES,
  DEFAULT_RELIC_PICK_PRIORITY,
  DEFAULT_RELIC_PICK_REFINEMENT,
  FOUNDRY_PAGE_SIZE_OPTIONS,
  MASTERY_EXCLUDE_OPTIONS,
  RELIC_PICK_LINES_OPTIONS,
  RELIC_PICK_PRIORITY_OPTIONS,
  RELIC_PICK_REFINEMENT_OPTIONS,
} from "../constants/settings";
import type { FoundryPageSize, MasteryExclude, OverlayOffsets, RelicOverlayPriority, RelicPickLines, RelicPickPriority, RelicRefinement, SettingsSnapshot } from "../types/settings";
import { DEFAULT_OVERLAY_OFFSETS, parseOverlayOffsets } from "../types/settings";
import type { ClockFormat } from "../lib/clockFormat";
import type { FilterPresetSettings } from "../types/filterPresets";
import { parseFilterPresetSettings } from "../types/filterPresets";
import type { SettingsFile, SettingsPatch } from "../types/tauri";
import { createSettingsPersister } from "../lib/settingsPersister";
import { notifyFailure } from "../lib/notices";

interface UseSettingsReturn {
  // Settings state
  memoryScannerEnabled: boolean;
  blobLogEnabled: boolean;
  warframeApiEnabled: boolean;
  apiLogEnabled: boolean;
  wfmWhisperLogEnabled: boolean;
  autoDiagEnabled: boolean;
  overlaysEnabled: boolean;
  overlayEnabled: boolean;
  overlayPriority: RelicOverlayPriority;
  overlayOffsets: OverlayOffsets;
  rivenEnabled: boolean;
  textScale: number;
  colorblindMode: boolean;
  clockFormat: ClockFormat;
  foundryPageSize: FoundryPageSize;
  masteryExclude: MasteryExclude;
  relicPickEnabled: boolean;
  relicPickPriority: RelicPickPriority;
  relicPickRefinement: RelicRefinement;
  relicPickLines: RelicPickLines;
  wfmInvisibleOnStart: boolean;
  wfmInvisibleOnClose: boolean;
  wfmAutoInvisible: boolean;
  wfmAutoInvisibleMins: number;
  wfmRecordSales: boolean;
  filterPresets: FilterPresetSettings;

  // Setters
  setMemoryScannerEnabled: React.Dispatch<React.SetStateAction<boolean>>;
  setBlobLogEnabled: React.Dispatch<React.SetStateAction<boolean>>;
  setWarframeApiEnabled: React.Dispatch<React.SetStateAction<boolean>>;
  setApiLogEnabled: React.Dispatch<React.SetStateAction<boolean>>;
  setWfmWhisperLogEnabled: React.Dispatch<React.SetStateAction<boolean>>;
  setAutoDiagEnabled: React.Dispatch<React.SetStateAction<boolean>>;
  setOverlaysEnabled: React.Dispatch<React.SetStateAction<boolean>>;
  setOverlayEnabled: React.Dispatch<React.SetStateAction<boolean>>;
  setOverlayPriority: React.Dispatch<React.SetStateAction<RelicOverlayPriority>>;
  setOverlayOffsets: React.Dispatch<React.SetStateAction<OverlayOffsets>>;
  setRivenEnabled: React.Dispatch<React.SetStateAction<boolean>>;
  setTextScale: React.Dispatch<React.SetStateAction<number>>;
  setColorblindMode: React.Dispatch<React.SetStateAction<boolean>>;
  setClockFormat: React.Dispatch<React.SetStateAction<ClockFormat>>;
  setFoundryPageSize: React.Dispatch<React.SetStateAction<FoundryPageSize>>;
  setMasteryExclude: React.Dispatch<React.SetStateAction<MasteryExclude>>;
  setRelicPickEnabled: React.Dispatch<React.SetStateAction<boolean>>;
  setRelicPickPriority: React.Dispatch<React.SetStateAction<RelicPickPriority>>;
  setRelicPickRefinement: React.Dispatch<React.SetStateAction<RelicRefinement>>;
  setRelicPickLines: React.Dispatch<React.SetStateAction<RelicPickLines>>;
  setWfmInvisibleOnStart: React.Dispatch<React.SetStateAction<boolean>>;
  setWfmInvisibleOnClose: React.Dispatch<React.SetStateAction<boolean>>;
  setWfmAutoInvisible: React.Dispatch<React.SetStateAction<boolean>>;
  setWfmAutoInvisibleMins: React.Dispatch<React.SetStateAction<number>>;
  setWfmRecordSales: React.Dispatch<React.SetStateAction<boolean>>;
  setFilterPresets: React.Dispatch<React.SetStateAction<FilterPresetSettings>>;

  // Refs
  settingsLoadedRef: React.MutableRefObject<boolean>;
  settingsRef: React.MutableRefObject<SettingsSnapshot>;
  wfmInvisibleOnStartRef: React.MutableRefObject<boolean>;
  wfmInvisibleOnCloseRef: React.MutableRefObject<boolean>;

  // Callbacks
  saveSettings: (patch: SettingsPatch) => Promise<boolean>;
  settingsLoaded: () => void;
  settingsReloaded: (file: SettingsFile) => boolean;
  settingsIdle: () => Promise<void>;
  loadSettings: () => Promise<SettingsFile | null>;
}

export function useSettings(): UseSettingsReturn {
  // ── Settings state ──────────────────────────────────────────────────────────
  const [memoryScannerEnabled, setMemoryScannerEnabled] = useState(false);
  const [blobLogEnabled, setBlobLogEnabled] = useState(false);
  const [warframeApiEnabled, setWarframeApiEnabled] = useState(false);
  const [apiLogEnabled, setApiLogEnabled] = useState(false);
  const [wfmWhisperLogEnabled, setWfmWhisperLogEnabled] = useState(false);
  const [autoDiagEnabled, setAutoDiagEnabled] = useState(false);
  const [overlaysEnabled, setOverlaysEnabled] = useState<boolean>(
    () => localStorage.getItem(PREFERENCE_KEYS.OVERLAYS_ENABLED) !== "false"
  );
  const [overlayEnabled, setOverlayEnabled] = useState<boolean>(
    () => localStorage.getItem(PREFERENCE_KEYS.OVERLAY_ENABLED) !== "false"
  );
  const [overlayPriority, setOverlayPriority] = useState<RelicOverlayPriority>(
    () => (localStorage.getItem(PREFERENCE_KEYS.OVERLAY_PRIORITY) ?? DEFAULT_RELIC_OVERLAY_PRIORITY) as RelicOverlayPriority
  );
  const [overlayOffsets, setOverlayOffsets] = useState<OverlayOffsets>(DEFAULT_OVERLAY_OFFSETS);
  const [rivenEnabled, setRivenEnabled] = useState<boolean>(
    () => localStorage.getItem(PREFERENCE_KEYS.RIVEN_OVERLAY_ENABLED) !== "false"
  );
  const [textScale, setTextScale] = useState(() => {
    const s = parseFloat(localStorage.getItem(PREFERENCE_KEYS.TEXT_SCALE) ?? "1");
    document.documentElement.style.setProperty("--ff-scale", s.toString());
    return s;
  });
  const [colorblindMode, setColorblindMode] = useState(() =>
    localStorage.getItem(PREFERENCE_KEYS.COLORBLIND_MODE) === "true"
  );
  const [clockFormat, setClockFormat] = useState<ClockFormat>(DEFAULT_CLOCK_FORMAT);
  const [foundryPageSize, setFoundryPageSize] = useState<FoundryPageSize>(DEFAULT_FOUNDRY_PAGE_SIZE);
  const [masteryExclude, setMasteryExclude] = useState<MasteryExclude>(DEFAULT_MASTERY_EXCLUDE);
  const [relicPickEnabled, setRelicPickEnabled] = useState<boolean>(true);
  const [relicPickPriority, setRelicPickPriority] = useState<RelicPickPriority>(DEFAULT_RELIC_PICK_PRIORITY);
  const [relicPickRefinement, setRelicPickRefinement] = useState<RelicRefinement>(DEFAULT_RELIC_PICK_REFINEMENT);
  const [relicPickLines, setRelicPickLines] = useState<RelicPickLines>(DEFAULT_RELIC_PICK_LINES);
  const [wfmInvisibleOnStart, setWfmInvisibleOnStart] = useState(false);
  const [wfmInvisibleOnClose, setWfmInvisibleOnClose] = useState(false);
  const [wfmAutoInvisible, setWfmAutoInvisible] = useState(false);
  const [wfmAutoInvisibleMins, setWfmAutoInvisibleMins] = useState(30);
  const [wfmRecordSales, setWfmRecordSales] = useState(false);
  const [filterPresets, setFilterPresets] = useState<FilterPresetSettings>(() => parseFilterPresetSettings(undefined));

  // ── Refs ────────────────────────────────────────────────────────────────────
  const settingsLoadedRef = useRef(false);
  // App assigns the snapshot during every render, before the commit effect reads it.
  const settingsRef = useRef<SettingsSnapshot>(null!);
  const wfmInvisibleOnStartRef = useRef(false);
  const wfmInvisibleOnCloseRef = useRef(false);

  // ── Save settings ───────────────────────────────────────────────────────────
  const [persister] = useState(() => createSettingsPersister(json => invoke(TAURI_COMMANDS.SAVE_SETTINGS, { json })));
  const saveSettings = useCallback((patch: SettingsPatch) => {
    if (!settingsLoadedRef.current) {
      console.error("save_settings skipped: settings not loaded yet, saving now would clobber the file");
      return Promise.resolve(false);
    }
    return persister.save(patch);
  }, [persister]);

  // The first commit after load becomes the baseline, so loading must render
  // even when it changed no state; otherwise the user's first change would be
  // taken as the baseline and never saved.
  const [, setLoadCount] = useState(0);
  const settingsLoaded = useCallback(() => setLoadCount(n => n + 1), []);

  // Runs after every render, when settingsRef holds the snapshot App assigned during it.
  useEffect(() => {
    if (settingsLoadedRef.current) void persister.commit({ ...settingsRef.current });
  });

  // ── Load settings from file ─────────────────────────────────────────────────
  const loadSettings = useCallback(async (): Promise<SettingsFile | null> => {
    try {
      const load = () => invoke<string>(TAURI_COMMANDS.LOAD_SETTINGS);
      const json = await load().catch(load);
      if (!json) {
        const overlaysEnabled = localStorage.getItem(PREFERENCE_KEYS.OVERLAYS_ENABLED) !== "false";
        invoke(TAURI_COMMANDS.SET_OVERLAYS_ENABLED, { enabled: overlaysEnabled });
        invoke(TAURI_COMMANDS.SET_RELIC_PICK_ENABLED, { enabled: true });
        settingsLoadedRef.current = true;
        return null;
      }
      try {
        const s = JSON.parse(json) as SettingsFile;
        if (typeof s.memoryScannerEnabled === "boolean") setMemoryScannerEnabled(s.memoryScannerEnabled);
        if (typeof s.blobLogEnabled === "boolean") setBlobLogEnabled(s.blobLogEnabled);
        // This reads a new key, so a `companionApiEnabled` value left by a past
        // version cannot opt anyone back in.
        if (typeof s.warframeApiEnabled === "boolean") setWarframeApiEnabled(s.warframeApiEnabled);
        if (typeof s.apiLogEnabled === "boolean") setApiLogEnabled(s.apiLogEnabled);
        if (typeof s.wfmWhisperLogEnabled === "boolean") setWfmWhisperLogEnabled(s.wfmWhisperLogEnabled);
        if (typeof s.autoDiagEnabled === "boolean") {
          setAutoDiagEnabled(s.autoDiagEnabled);
          localStorage.setItem(PREFERENCE_KEYS.AUTO_DIAGNOSTICS, String(s.autoDiagEnabled));
        }
        const overlaysEnabled = typeof s.overlaysEnabled === "boolean" ? s.overlaysEnabled : true;
        setOverlaysEnabled(overlaysEnabled);
        localStorage.setItem(PREFERENCE_KEYS.OVERLAYS_ENABLED, String(overlaysEnabled));
        invoke(TAURI_COMMANDS.SET_OVERLAYS_ENABLED, { enabled: overlaysEnabled });
        if (typeof s.overlayEnabled === "boolean") {
          setOverlayEnabled(s.overlayEnabled);
          localStorage.setItem(PREFERENCE_KEYS.OVERLAY_ENABLED, String(s.overlayEnabled));
        }
        if (typeof s.overlayPriority === "string") {
          setOverlayPriority(s.overlayPriority as RelicOverlayPriority);
          localStorage.setItem(PREFERENCE_KEYS.OVERLAY_PRIORITY, s.overlayPriority);
        }
        if (s.overlayOffsets) {
          const offsets = parseOverlayOffsets(s.overlayOffsets);
          setOverlayOffsets(offsets);
          // Mirror for overlay windows, which read localStorage directly.
          localStorage.setItem(PREFERENCE_KEYS.OVERLAY_OFFSETS, JSON.stringify(offsets));
        }
        if (typeof s.rivenEnabled === "boolean") {
          setRivenEnabled(s.rivenEnabled);
          localStorage.setItem(PREFERENCE_KEYS.RIVEN_OVERLAY_ENABLED, String(s.rivenEnabled));
        }
        if (typeof s.textScale === "number") {
          setTextScale(s.textScale);
          document.documentElement.style.setProperty("--ff-scale", s.textScale.toString());
          localStorage.setItem(PREFERENCE_KEYS.TEXT_SCALE, s.textScale.toString());
        }
        if (typeof s.colorblindMode === "boolean") {
          setColorblindMode(s.colorblindMode);
          localStorage.setItem(PREFERENCE_KEYS.COLORBLIND_MODE, String(s.colorblindMode));
        }
        if (typeof s.clockFormat === "string" && CLOCK_FORMAT_OPTIONS.includes(s.clockFormat)) {
          setClockFormat(s.clockFormat as ClockFormat);
        }
        if (typeof s.foundryPageSize === "number" && FOUNDRY_PAGE_SIZE_OPTIONS.includes(s.foundryPageSize)) {
          setFoundryPageSize(s.foundryPageSize);
        }
        if (typeof s.masteryExclude === "object" && s.masteryExclude != null) {
          const stored = s.masteryExclude as Partial<MasteryExclude>;
          setMasteryExclude(Object.fromEntries(MASTERY_EXCLUDE_OPTIONS.map(o =>
            [o.key, typeof stored[o.key] === "boolean" ? stored[o.key] : DEFAULT_MASTERY_EXCLUDE[o.key]])) as MasteryExclude);
        }
        const relicPickEnabled = typeof s.relicPickEnabled === "boolean" ? s.relicPickEnabled : true;
        setRelicPickEnabled(relicPickEnabled);
        invoke(TAURI_COMMANDS.SET_RELIC_PICK_ENABLED, { enabled: relicPickEnabled });
        if (RELIC_PICK_PRIORITY_OPTIONS.includes(s.relicPickPriority)) setRelicPickPriority(s.relicPickPriority);
        if (RELIC_PICK_REFINEMENT_OPTIONS.includes(s.relicPickRefinement)) setRelicPickRefinement(s.relicPickRefinement);
        if (RELIC_PICK_LINES_OPTIONS.includes(s.relicPickLines)) setRelicPickLines(s.relicPickLines);
        if (typeof s.wfmInvisibleOnStart === "boolean") {
          setWfmInvisibleOnStart(s.wfmInvisibleOnStart);
          wfmInvisibleOnStartRef.current = s.wfmInvisibleOnStart;
        }
        if (typeof s.wfmInvisibleOnClose === "boolean") {
          setWfmInvisibleOnClose(s.wfmInvisibleOnClose);
          wfmInvisibleOnCloseRef.current = s.wfmInvisibleOnClose;
        }
        if (typeof s.wfmAutoInvisible === "boolean") setWfmAutoInvisible(s.wfmAutoInvisible);
        if (typeof s.wfmAutoInvisibleMins === "number") setWfmAutoInvisibleMins(s.wfmAutoInvisibleMins);
        if (typeof s.wfmRecordSales === "boolean") setWfmRecordSales(s.wfmRecordSales);
        setFilterPresets(parseFilterPresetSettings(s.filterPresets));
        return s;
      } catch {
        // Unblock saving even if the file failed to parse, since the backend
        // merges patches into the existing file.
        const overlaysEnabled = localStorage.getItem(PREFERENCE_KEYS.OVERLAYS_ENABLED) !== "false";
        invoke(TAURI_COMMANDS.SET_OVERLAYS_ENABLED, { enabled: overlaysEnabled });
        invoke(TAURI_COMMANDS.SET_RELIC_PICK_ENABLED, { enabled: true });
        settingsLoadedRef.current = true;
        return null;
      }
    } catch (e) {
      // Saving stays blocked: writing now would replace the unread file's values with defaults.
      notifyFailure("Could not load settings, so changes made now will not be saved")(e);
      return null;
    }
  }, []);

  // ── Blob log toggle ─────────────────────────────────────────────────────────
  useEffect(() => {
    invoke(TAURI_COMMANDS.SET_BLOB_LOG, { enabled: blobLogEnabled }).catch(notifyFailure("Could not change the blob log setting"));
  }, [blobLogEnabled]); // eslint-disable-line

  useEffect(() => {
    invoke(TAURI_COMMANDS.SET_COMPANION_API_ENABLED, { enabled: warframeApiEnabled }).catch(notifyFailure("Could not change the Warframe API setting"));
  }, [warframeApiEnabled]);

  useEffect(() => {
    invoke(TAURI_COMMANDS.SET_API_LOG, { enabled: apiLogEnabled }).catch(notifyFailure("Could not change the API log setting"));
  }, [apiLogEnabled]);

  useEffect(() => {
    invoke(TAURI_COMMANDS.SET_AUTO_CAPTURE_ENABLED, { enabled: autoDiagEnabled }).catch(notifyFailure("Could not change the auto-capture setting"));
  }, [autoDiagEnabled]);

  // ── WFM whisper log toggle ───────────────────────────────────────────────────
  useEffect(() => {
    invoke(TAURI_COMMANDS.SET_WFM_WHISPER_LOG, { enabled: wfmWhisperLogEnabled }).catch(notifyFailure("Could not change the whisper log setting"));
  }, [wfmWhisperLogEnabled]); // eslint-disable-line

  return {
    // Settings state
    memoryScannerEnabled,
    blobLogEnabled,
    warframeApiEnabled,
    apiLogEnabled,
    wfmWhisperLogEnabled,
    autoDiagEnabled,
    overlaysEnabled,
    overlayEnabled,
    overlayPriority,
    overlayOffsets,
    rivenEnabled,
    textScale,
    colorblindMode,
    clockFormat,
    foundryPageSize,
    masteryExclude,
    relicPickEnabled,
    relicPickPriority,
    relicPickRefinement,
    relicPickLines,
    wfmInvisibleOnStart,
    wfmInvisibleOnClose,
    wfmAutoInvisible,
    wfmAutoInvisibleMins,
    wfmRecordSales,
    filterPresets,

    // Setters
    setMemoryScannerEnabled,
    setBlobLogEnabled,
    setWarframeApiEnabled,
    setApiLogEnabled,
    setWfmWhisperLogEnabled,
    setAutoDiagEnabled,
    setOverlaysEnabled,
    setOverlayEnabled,
    setOverlayPriority,
    setOverlayOffsets,
    setRivenEnabled,
    setTextScale,
    setColorblindMode,
    setClockFormat,
    setFoundryPageSize,
    setMasteryExclude,
    setRelicPickEnabled,
    setRelicPickPriority,
    setRelicPickRefinement,
    setRelicPickLines,
    setWfmInvisibleOnStart,
    setWfmInvisibleOnClose,
    setWfmAutoInvisible,
    setWfmAutoInvisibleMins,
    setWfmRecordSales,
    setFilterPresets,

    // Refs
    settingsLoadedRef,
    settingsRef,
    wfmInvisibleOnStartRef,
    wfmInvisibleOnCloseRef,

    // Callbacks
    saveSettings,
    settingsLoaded,
    settingsReloaded: persister.reloaded,
    settingsIdle: persister.idle,
    loadSettings,
  };
}
