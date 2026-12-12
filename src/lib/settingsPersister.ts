import { errorMessage, notices } from "./notices.ts";

type Settings = Record<string, unknown>;

// Changes on every frame of a width drag; its owner saves it on release.
const NOT_DIFFED = new Set(["modularWidth"]);

const same = (a: unknown, b: unknown) => a === b || JSON.stringify(a) === JSON.stringify(b);

/**
 * Persists only the keys this window changed. save_settings merges a patch
 * over the file, so a key another window wrote since this one last loaded is
 * never overwritten with this window's stale copy.
 */
export function createSettingsPersister(send: (json: string) => Promise<unknown>) {
  let baseline: Settings | null = null;
  let reloadedFile: Settings | null = null;
  let queued: Settings | null = null;
  let chain: Promise<void> = Promise.resolve();
  // The write that carries the queued patch. A save that joins the queue shares its outcome.
  let flush: Promise<boolean> = Promise.resolve(true);
  let pending = 0;

  /** Resolves to whether the write carrying `patch` landed. */
  const save = (patch: Settings): Promise<boolean> => {
    if (baseline) baseline = { ...baseline, ...patch };
    const startsFlush = queued === null;
    queued = { ...queued, ...patch };
    // One write in flight at a time, so a later value can never land first.
    if (startsFlush) {
      pending++;
      flush = chain.then(() => {
        const sending = queued!;
        queued = null;
        return send(JSON.stringify(sending)).then(() => true, e => {
          console.error("save_settings failed:", e);
          notices.error(`Settings could not be saved: ${errorMessage(e)}`);
          // Forget the keys so the next commit sends them again.
          if (baseline) for (const key of Object.keys(sending)) delete baseline[key];
          return false;
        }).finally(() => { pending--; });
      });
      chain = flush.then(() => {});
    }
    return flush;
  };

  return {
    save,

    /** Call after every render with this window's current settings. */
    commit(current: Settings): Promise<void> {
      if (!baseline) {
        baseline = { ...current };
        return chain;
      }
      if (reloadedFile) {
        // A value equal to the reloaded file came from that reload and needs no save.
        for (const key of Object.keys(current)) {
          if (key in reloadedFile && same(current[key], reloadedFile[key])) baseline[key] = current[key];
        }
        reloadedFile = null;
      }
      const patch: Settings = {};
      for (const key of Object.keys(current)) {
        if (!NOT_DIFFED.has(key) && !same(current[key], baseline[key])) patch[key] = current[key];
      }
      return Object.keys(patch).length ? save(patch).then(() => {}) : chain;
    },

    /**
     * Call before applying a reloaded file. Returns false while a write is
     * pending, because the file may predate that write and applying it would
     * revert the value. The caller then waits for idle() and reloads.
     */
    reloaded(file: Settings): boolean {
      if (pending) return false;
      reloadedFile = file;
      return true;
    },

    async idle() {
      while (pending) await chain;
    },
  };
}
