import { fmt } from "../utils";
import type { CraftRow } from "../lib/craftPlan";

const PILL = "shrink-0 rounded-4 px-1.25 py-px text-11 font-semibold";

export function CraftCounts({ row, className }: { row: CraftRow; className: string }) {
  return (
    <span className={className}>
      <span className={row.from_stock >= row.needed ? "text-success" : "text-danger"}>{fmt(row.from_stock)}</span>
      <span className="text-muted">/</span>
      <span className="text-muted">{fmt(row.needed)}</span>
      {row.short > 0 && <span className={`${PILL} bg-danger/12 text-danger`}>−{fmt(row.short)}</span>}
      {row.crafts > 0 && <span className={`${PILL} bg-accent/12 text-accent`} title="Build first">⚒ ×{fmt(row.crafts)}</span>}
    </span>
  );
}
