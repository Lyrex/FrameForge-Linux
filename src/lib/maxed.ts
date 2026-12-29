import type { CatalogItem } from "../types/items";
import type { ModCopy } from "../types/inventory";

/** Whether the item reached its max rank: earned mastery for gear, a max-rank copy for mods and arcanes.
 *  Null for items that have no rank. */
export function isMaxed(
  item: Pick<CatalogItem, "masterable" | "max_level_cap" | "fusion_limit">,
  masteryRank = 0,
  copies: Pick<ModCopy, "rank" | "count">[] = [],
): boolean | null {
  if (item.masterable && item.max_level_cap) return masteryRank >= item.max_level_cap;
  if (item.fusion_limit != null) return copies.some(c => c.rank === item.fusion_limit && c.count > 0);
  return null;
}
