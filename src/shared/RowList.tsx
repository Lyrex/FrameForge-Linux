import { useId, type HTMLAttributes, type ReactNode } from "react";
import { useRovingRows } from "./rovingRows";

export function RowList({ className, children }: { className: string; children: ReactNode }) {
  return <div className={className} {...useRovingRows<HTMLDivElement>()}>{children}</div>;
}

/** A RowList row. Its `notes` repeat the hover text of its badges and become its accessible description. */
export function Row({ notes = [], children, ...props }: HTMLAttributes<HTMLDivElement> & { notes?: string[] }) {
  const id = useId();
  return (
    <div {...props} data-row tabIndex={-1} aria-describedby={notes.length > 0 ? id : undefined}>
      {children}
      {notes.length > 0 && <span id={id} hidden>{notes.join(". ")}</span>}
    </div>
  );
}
