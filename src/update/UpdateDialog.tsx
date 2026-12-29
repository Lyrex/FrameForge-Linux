import { useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { check } from "@tauri-apps/plugin-updater";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { MODAL_OVERLAY, useModal } from "../shared/useModal";
import { PrimaryButton, SecondaryButton } from "../shared/ui/ActionButton";
import type { UpdateAvailable } from "./updater";
import { advance, errorText, noProgress, type DownloadProgress } from "./updateFlow";

interface Props {
  update: UpdateAvailable;
  onDismiss: () => void;
}

type Phase = "prompt" | "installing" | "installed" | "failed";

// The plugin sets no timeouts, and the dialog cannot be dismissed while a
// stalled download is pending.
const CHECK_TIMEOUT_MS = 30_000;
const INSTALL_TIMEOUT_MS = 600_000;

const OVERLAY = `${MODAL_OVERLAY} z-200 bg-black/60`;
const PANEL = "flex w-130 max-w-[calc(100vw-32px)] max-h-[calc(100vh-32px)] flex-col gap-3 rounded-10 border border-border bg-surface px-5 py-4.5 outline-none";
const RELEASE_NOTES = "overflow-auto min-h-0 [overflow-wrap:anywhere] rounded-6 border border-border bg-black/25 px-3 py-2.5 text-12 leading-1.5 text-foreground [&>:first-child]:mt-0 [&>:last-child]:mb-0 [&_h1,&_h2,&_h3]:mt-3 [&_h1,&_h2,&_h3]:mb-1 [&_h1,&_h2,&_h3]:text-12 [&_h1,&_h2,&_h3]:font-bold [&_p]:my-1.5 [&_ul,&_ol]:my-1 [&_ul,&_ol]:pl-4.5 [&_ul]:list-disc [&_ol]:list-decimal [&_li]:my-0.5 [&_a]:text-accent [&_a]:no-underline hover:[&_a]:underline [&_pre]:whitespace-pre-wrap [&_code]:rounded-3 [&_code]:bg-white/6 [&_code]:px-1 [&_code]:py-px [&_code]:text-11";
const NOTE = "text-12 text-muted";

export default function UpdateDialog({ update, onDismiss }: Props) {
  const [phase, setPhase] = useState<Phase>("prompt");
  const [progress, setProgress] = useState<DownloadProgress>(noProgress);
  const [error, setError] = useState("");

  const dismissable = phase !== "installing";

  const modal = useModal(() => { if (dismissable) onDismiss(); });

  // Rendered once: every download chunk re-renders the dialog, and the
  // Markdown component parses on each render.
  const notes = useMemo(() => update.notes && (
    <div className={RELEASE_NOTES}>
      <Markdown
        remarkPlugins={[remarkGfm]}
        components={{
          // A link that navigated the webview would strand the user: it has no back button.
          a: ({ href, children }) => (
            <a href={href} onClick={e => { e.preventDefault(); if (href) openUrl(href).catch(console.error); }}>
              {children}
            </a>
          ),
        }}
      >
        {update.notes}
      </Markdown>
    </div>
  ), [update.notes]);

  async function install() {
    setPhase("installing");
    setProgress(noProgress);
    try {
      // The launch check reports the new version but keeps no handle on it,
      // so the manifest is fetched again to get one that can be downloaded.
      const handle = await check({ timeout: CHECK_TIMEOUT_MS });
      if (!handle) throw new Error("the release is no longer published");
      await handle.downloadAndInstall(e => setProgress(p => advance(p, e)), { timeout: INSTALL_TIMEOUT_MS });
      // Only Linux gets this far. On Windows the plugin hands the downloaded
      // package to the installer and exits, and the installer starts the new
      // version itself, so there is no restart to offer.
      setPhase("installed");
    } catch (e) {
      setError(errorText(e));
      setPhase("failed");
    }
  }

  return (
    <dialog className={OVERLAY} aria-label={`FrameForge ${update.version} is available`} {...modal}>
      <div className={PANEL} onClick={e => e.stopPropagation()}>
        <div className="flex items-center gap-2 text-14 font-bold text-foreground">
          FrameForge {update.version} is available
        </div>

        <div className={NOTE}>
          You are running {update.currentVersion}.
        </div>

        {notes}

        {phase === "installing" && (
          <div className="flex flex-col gap-1 [&_progress]:h-1.5 [&_progress]:w-full [&_progress]:accent-accent">
            <div className={NOTE}>
              {progress.finished ? "Installing…" : "Downloading…"}
            </div>
            {progress.total !== null && !progress.finished
              ? <progress value={progress.received} max={progress.total} />
              : <progress />}
          </div>
        )}

        {phase === "installed" && (
          <div className="text-12 text-success">
            Installed. FrameForge runs the new version once it restarts.
          </div>
        )}

        {phase === "failed" && (
          <div className="text-12 text-warning">
            Update failed: {error}. The installed version is unchanged.
          </div>
        )}

        <div className="flex justify-end gap-2">
          {phase === "installed" ? (
            <>
              <SecondaryButton onClick={onDismiss}>Restart later</SecondaryButton>
              <PrimaryButton onClick={() => invoke("restart_app")}>
                Restart now
              </PrimaryButton>
            </>
          ) : (
            <>
              <SecondaryButton onClick={onDismiss} disabled={!dismissable}>
                Later
              </SecondaryButton>
              <PrimaryButton onClick={install} disabled={phase === "installing"}>
                {phase === "failed" ? "Try again" : "Install now"}
              </PrimaryButton>
            </>
          )}
        </div>
      </div>
    </dialog>
  );
}
