import { useEffect, useRef, type MouseEvent, type SyntheticEvent } from "react";

/**
 * Each modal adds its own z-index, dimming and padding to this. The size
 * resets undo the browser's default `<dialog>` box so the overlay fills the
 * top layer.
 */
export const MODAL_OVERLAY = "fixed inset-0 flex size-auto max-h-none max-w-none items-center justify-center text-inherit backdrop:bg-transparent";

/** The dialog has no close call: the parent unmounts it. */
export function useModal(onClose: () => void) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current;
    dialog?.showModal();
    return () => dialog?.close();
  }, []);
  return {
    ref,
    onCancel: (e: SyntheticEvent) => { e.preventDefault(); onClose(); },
    onClick: (e: MouseEvent) => { if (e.target === e.currentTarget) onClose(); },
  };
}
