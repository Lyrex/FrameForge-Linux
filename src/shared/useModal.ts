import { useEffect, useRef, type MouseEvent, type SyntheticEvent } from "react";

/**
 * Each modal adds its own z-index, dimming and padding to this. The size
 * resets undo the browser's default `<dialog>` box so the overlay fills the
 * top layer.
 */
export const MODAL_OVERLAY = "fixed inset-0 flex size-auto max-h-none max-w-none items-center justify-center text-inherit backdrop:bg-transparent";

// Open modals, newest last. A modal dialog makes everything outside it inert,
// so content that must stay usable (the notice stack) renders into the newest one.
let openModals: readonly HTMLDialogElement[] = [];
const modalListeners = new Set<() => void>();
const setOpenModals = (next: readonly HTMLDialogElement[]) => {
  openModals = next;
  for (const l of modalListeners) l();
};
export const subscribeTopModal = (listener: () => void) => {
  modalListeners.add(listener);
  return () => { modalListeners.delete(listener); };
};
export const getTopModal = (): HTMLDialogElement | null => openModals[openModals.length - 1] ?? null;

/** Shows the dialog and returns its close. Closing refocuses the opener. */
export function openModal(dialog: HTMLDialogElement, opener: Element | null) {
  dialog.showModal();
  setOpenModals([...openModals, dialog]);
  return () => {
    dialog.close();
    setOpenModals(openModals.filter(d => d !== dialog));
    // The dialog is already detached when this runs, so the browser's own focus restore cannot be relied on.
    if (opener?.isConnected) (opener as HTMLElement).focus?.();
  };
}

/** The dialog has no close call: the parent unmounts it. */
export function useModal(onClose: () => void) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    return openModal(dialog, document.activeElement);
  }, []);
  return {
    ref,
    onCancel: (e: SyntheticEvent) => { e.preventDefault(); onClose(); },
    onClick: (e: MouseEvent) => { if (e.target === e.currentTarget) onClose(); },
  };
}
