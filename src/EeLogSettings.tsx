// Self-contained on purpose: state, persistence and UI all live here so the
// upstream sync only ever sees a two-line touch in App.tsx. Persistence rides
// the existing `save_settings` command, which merges the given keys over the
// settings file, so saving `{ eeLogPath }` alone cannot clobber other
// settings and other saves cannot clobber it.
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ROW_CLASS, ROW_INFO_CLASS, ROW_LABEL_CLASS, ROW_DESC_CLASS, SECTION_CLASS, SECTION_TITLE_CLASS } from "./shared/settingsStyles";

interface EeLogStatus {
  detected: string | null;
  exists: boolean;
}

export default function EeLogSettings() {
  // Committed value and live input are separate so status checks and saves
  // run on blur, not per keystroke. `path === null` means the saved value has
  // not loaded yet.
  const [path, setPath] = useState<string | null>(null);
  const [draft, setDraft] = useState("");
  const [status, setStatus] = useState<EeLogStatus | null>(null);

  useEffect(() => {
    invoke<string>("load_settings")
      .then(json => {
        let saved = "";
        try {
          const s = JSON.parse(json);
          if (typeof s.eeLogPath === "string") saved = s.eeLogPath;
        } catch { /* absent or corrupt settings file; start blank */ }
        setPath(saved);
        setDraft(saved);
      })
      .catch(() => setPath(""));
  }, []);

  useEffect(() => {
    if (path === null) return;
    let stale = false;
    invoke<EeLogStatus>("get_ee_log_status", { path })
      // With an override set the backend skips detection and sends detected:
      // null; keep the last detected path so the placeholder survives the
      // player clearing the field.
      .then(s => { if (!stale) setStatus(prev => ({ ...s, detected: s.detected ?? prev?.detected ?? null })); })
      .catch(() => {});
    return () => { stale = true; };
  }, [path]);

  return (
    <div className={SECTION_CLASS}>
      <div className={SECTION_TITLE_CLASS}>Game Log</div>
      <div className="mb-2 text-11 leading-1.5 text-muted">
        Trade, riven and reward detection all read Warframe's <code className="text-10">EE.log</code>.
        Steam, Flatpak Steam, Lutris and plain Wine prefixes are found automatically; set a path here if yours is somewhere else.
      </div>
      <div className={ROW_CLASS}>
        <div className={`${ROW_INFO_CLASS} flex-1`}>
          <span className={ROW_LABEL_CLASS}>EE.log path</span>
          <input aria-label="EE.log path"
            type="text"
            value={draft}
            spellCheck={false}
            placeholder={status?.detected ?? "Detecting…"}
            className="mt-1 w-full rounded-4 border border-border bg-surface px-1.5 py-1 font-mono text-11 text-foreground focus:border-accent focus:outline-none"
            onChange={e => setDraft(e.target.value)}
            onBlur={e => {
              const next = e.target.value.trim();
              setDraft(next);
              if (next === path) return;
              setPath(next);
              invoke("save_settings", { json: JSON.stringify({ eeLogPath: next }) }).catch(e2 => {
                console.error("Failed to save EE.log path:", e2);
              });
            }}
          />
          <span className={`${ROW_DESC_CLASS} mt-1`}>
            Leave empty to auto-detect. Takes effect after a restart.
            {status && !status.exists && (
              (path ?? "").trim() !== ""
                ? <span className="text-warning"> No file there yet. Expected if Warframe has not run since you set this; otherwise check the path.</span>
                : <span className="text-warning"> Nothing at the detected path. Normal before Warframe's first run; set a path here if the game lives somewhere else.</span>
            )}
          </span>
        </div>
      </div>
    </div>
  );
}
