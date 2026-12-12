export type NoticeLevel = "error" | "info";
export interface Notice { id: number; level: NoticeLevel; message: string }

const LIFETIME_MS: Record<NoticeLevel, number> = { error: 12_000, info: 5_000 };
const MAX_VISIBLE = 3;

export function createNoticeStore() {
  let notices: readonly Notice[] = [];
  let nextId = 1;
  const timers = new Map<number, ReturnType<typeof setTimeout>>();
  const listeners = new Set<() => void>();

  const set = (next: readonly Notice[]) => {
    for (const id of timers.keys()) {
      if (!next.some(n => n.id === id)) { clearTimeout(timers.get(id)); timers.delete(id); }
    }
    notices = next;
    for (const l of listeners) l();
  };

  const dismiss = (id: number) => set(notices.filter(n => n.id !== id));

  const push = (level: NoticeLevel, message: string) => {
    // A failure that repeats (a save retried on every change) restarts its
    // notice rather than filling the stack with copies.
    const others = notices.filter(n => !(n.level === level && n.message === message));
    const notice = { id: nextId++, level, message };
    set([...others, notice].slice(-MAX_VISIBLE));
    const timer = setTimeout(() => dismiss(notice.id), LIFETIME_MS[level]);
    // Under Node (the unit tests) a pending dismiss would otherwise hold the process open.
    (timer as { unref?: () => void }).unref?.();
    timers.set(notice.id, timer);
  };

  return {
    error: (message: string) => push("error", message),
    info: (message: string) => push("info", message),
    dismiss,
    getSnapshot: () => notices,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
  };
}

/** Notices for this window. Only the main window renders them. */
export const notices = createNoticeStore();

/** The message of a rejected `invoke`, which is usually a bare string. */
export const errorMessage = (e: unknown) => e instanceof Error ? e.message : String(e);

export const notifyFailure = (action: string) => (e: unknown) => {
  console.error(`${action}:`, e);
  notices.error(`${action}: ${errorMessage(e)}`);
};
