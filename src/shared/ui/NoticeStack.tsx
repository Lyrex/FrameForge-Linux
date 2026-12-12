import { useSyncExternalStore } from "react";
import { createPortal } from "react-dom";
import { notices } from "../../lib/notices";
import { getTopModal, subscribeTopModal } from "../useModal";
import { ModalCloseButton } from "./ModalCloseButton";

const LEVEL_STYLE = {
  error: "border-danger/60 text-danger",
  info: "border-info/60 text-info",
} as const;

export function NoticeStack() {
  const list = useSyncExternalStore(notices.subscribe, notices.getSnapshot);
  const modal = useSyncExternalStore(subscribeTopModal, getTopModal);
  // The live region stays mounted while empty: screen readers skip regions that appear with their content.
  const stack = (
    <div role="status" aria-live="polite" className="pointer-events-none fixed right-4 bottom-4 z-50 flex w-90 flex-col gap-2">
      {list.map(n => (
        <div key={n.id} className={`pointer-events-auto flex items-start gap-2 rounded-6 border bg-surface px-3 py-2 text-13 shadow-lg ${LEVEL_STYLE[n.level]}`}>
          <span className="flex-1 wrap-break-word whitespace-pre-wrap text-foreground">{n.message}</span>
          <ModalCloseButton aria-label="Dismiss" onClick={() => notices.dismiss(n.id)}>✕</ModalCloseButton>
        </div>
      ))}
    </div>
  );
  return modal ? createPortal(stack, modal) : stack;
}
