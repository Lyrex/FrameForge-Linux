import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { SecondaryButton } from "../shared/ui/ActionButton";

const ROW_CLASS = "flex items-center justify-between gap-4";
const ROW_INFO_CLASS = "flex min-w-0 flex-col gap-0.5";
const ROW_LABEL_CLASS = "text-13 font-medium text-foreground";
const ROW_DESC_CLASS = "text-11 leading-1.4 text-muted";

type ImportCounts = {
  trades_added: number;
  trades_skipped: number;
  snapshots_added: number;
  snapshots_skipped: number;
  tracked_added: number;
  tracked_skipped: number;
  runs_added: number;
  runs_skipped: number;
};

/** Both commands return null when the user dismisses the file dialog, which
 *  must not read as a failure. */
export default function StatsDataTransfer() {
  const [busy, setBusy] = useState<"export" | "import" | null>(null);
  const [msg, setMsg] = useState("");

  async function run(which: "export" | "import") {
    setBusy(which);
    setMsg("");
    try {
      if (which === "export") {
        const path = await invoke<string | null>("export_stats");
        if (path) setMsg(`Exported to ${path}`);
      } else {
        const c = await invoke<ImportCounts | null>("import_stats");
        if (c) setMsg(
          `Imported — trades ${c.trades_added} added, ${c.trades_skipped} already present · ` +
          `snapshots ${c.snapshots_added} added, ${c.snapshots_skipped} already present · ` +
          `tracked items ${c.tracked_added} added, ${c.tracked_skipped} already present · ` +
          `arbitration runs ${c.runs_added} added, ${c.runs_skipped} already present.`
        );
      }
    } catch (e) {
      setMsg(`Error: ${e}`);
    } finally {
      setBusy(null);
    }
  }

  return (
    <div className="border-b border-border/60 px-5 py-3 last:border-b-0">
      <div className="mb-2.5 text-10 font-bold uppercase tracking-0.07 text-muted">Statistics Backup</div>
      <div className="flex flex-col gap-2.5">
        <div className={ROW_CLASS}>
          <div className={ROW_INFO_CLASS}>
            <span className={ROW_LABEL_CLASS}>Export</span>
            <span className={ROW_DESC_CLASS}>Save trade history, item snapshots, tracked items and arbitration runs to a JSON file.</span>
          </div>
          <SecondaryButton onClick={() => run("export")} disabled={busy !== null}>
            {busy === "export" ? "Exporting…" : "Export"}
          </SecondaryButton>
        </div>
        <div className={ROW_CLASS}>
          <div className={ROW_INFO_CLASS}>
            <span className={ROW_LABEL_CLASS}>Import</span>
            <span className={ROW_DESC_CLASS}>Merge a previously exported file. Existing entries are kept; nothing is deleted.</span>
          </div>
          <SecondaryButton onClick={() => run("import")} disabled={busy !== null}>
            {busy === "import" ? "Importing…" : "Import"}
          </SecondaryButton>
        </div>
      </div>
      {msg && <div className="mt-2 text-11 text-success">{msg}</div>}
    </div>
  );
}
