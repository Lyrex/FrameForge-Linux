import type { QuantityMap } from "../types/items";
import type { ModCopy, RawArchonShard } from "../types/inventory";
import type { BlobRivenEntry, BlobRivenStat } from "../types/market";

export interface CompanionInventory {
  quantities: QuantityMap;
  modCopies: ModCopy[];
  rivens: BlobRivenEntry[];
  /** Highest affinity reported per item, owned or not. */
  xp: Record<string, number>;
  shards: Record<string, RawArchonShard[]>;
  /** Null when the payload has no InfestedFoundry section. */
  consumedSuits: string[] | null;
  pendingRecipes: { unique_name: string; completion_ms: number }[];
  playerLevel: number | null;
}

const OWNED_ARRAYS = [
  "Suits", "LongGuns", "Pistols", "Melee",
  "Sentinels", "SentinelWeapons",
  "SpaceSuits", "SpaceGuns", "SpaceMelee",
  "MechSuits", "KubrowPets",
  "CrewShipWeapons", "OperatorAmps", "OperatorSuits",
];

const isRiven = (t: string) => t.startsWith("/Lotus/") && t.includes("RandomMod");

const blankRiven = (item_type: string): BlobRivenEntry => ({
  item_id: "", item_type, mod_name: "",
  riven_state: "unrevealed",
  compat: null, challenge_type: null, challenge_complication: null,
  lvl_req: null, polarity: null, buffs: [], curses: [],
  mod_rank: 0, count: 1, rerolls: 0,
});

/** Parses an inventory.php response. The payload is DE's and changes without notice, so every section is optional. */
export function parseCompanionInventory(raw: unknown): CompanionInventory {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const data: any = raw ?? {};
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const list = (v: unknown): any[] => (Array.isArray(v) ? v : []);
  const quantities: QuantityMap = {};
  const add = (t: string, n: number) => { quantities[t] = (quantities[t] ?? 0) + n; };
  const xp: Record<string, number> = {};
  const noteXp = (t: string, v: unknown) => {
    if (typeof v === "number") xp[t] = Math.max(xp[t] ?? 0, v);
  };

  for (const key of OWNED_ARRAYS) {
    for (const item of list(data[key])) {
      if (!item.ItemType) continue;
      add(item.ItemType, 1);
      noteXp(item.ItemType, item.XP);
    }
  }
  for (const x of list(data.XPInfo)) if (x.ItemType) noteXp(x.ItemType, x.XP);
  for (const r of [...list(data.Recipes), ...list(data.MiscItems)]) {
    if (r.ItemType) add(r.ItemType, r.ItemCount ?? 1);
  }
  for (const c of [...list(data.FlavourItems), ...list(data.WeaponSkins)]) {
    if (typeof c.ItemType === "string" && c.ItemType.startsWith("/Lotus/")) add(c.ItemType, 1);
  }

  // Unranked RawUpgrades stacks and rank-0 Upgrades are the same copies to the player.
  const byRank: Record<string, Record<number, number>> = {};
  const addCopy = (t: string, rank: number, n: number) => {
    (byRank[t] ??= {})[rank] = (byRank[t][rank] ?? 0) + n;
  };
  const rivens: BlobRivenEntry[] = [];
  for (const r of list(data.RawUpgrades)) {
    const t: string = r.ItemType;
    if (!t) continue;
    const count = r.ItemCount ?? 1;
    if (isRiven(t)) {
      if (count > 0) rivens.push({ ...blankRiven(t), count });
      continue;
    }
    addCopy(t, 0, count);
  }
  const toStats = (arr: unknown): BlobRivenStat[] =>
    list(arr).map(s => ({ tag: s.Tag ?? "", value: s.Value ?? 0 }));
  for (const u of list(data.Upgrades)) {
    const t: string = u.ItemType;
    if (!t) continue;
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    let fp: any;
    try { fp = u.UpgradeFingerprint ? JSON.parse(u.UpgradeFingerprint) : null; } catch { fp = null; }
    if (!isRiven(t)) {
      addCopy(t, fp?.lvl ?? 0, 1);
      continue;
    }
    if (!fp) continue;
    const item_id: string = u.ItemId?.$oid ?? "";
    if (typeof fp.compat === "string") {
      rivens.push({
        ...blankRiven(t), item_id, riven_state: "unlocked",
        compat: fp.compat, lvl_req: fp.lvlReq ?? null, polarity: fp.pol ?? null,
        buffs: toStats(fp.buffs), curses: toStats(fp.curses),
        mod_rank: fp.lvl ?? 0, rerolls: fp.rerolls ?? 0,
      });
    } else if (fp.challenge && typeof fp.challenge === "object") {
      rivens.push({
        ...blankRiven(t), item_id, riven_state: "revealed",
        challenge_type: fp.challenge.Type ?? null,
        challenge_complication: fp.challenge.Complication ?? null,
      });
    }
  }
  const modCopies: ModCopy[] = [];
  for (const [t, ranks] of Object.entries(byRank)) {
    for (const [rank, count] of Object.entries(ranks)) {
      modCopies.push({ uniqueName: t, rank: Number(rank), count });
      add(t, count);
    }
  }

  if (data.RegularCredits != null) quantities["/_currency/Credits"] = data.RegularCredits;
  if (data.FusionPoints != null) quantities["/_currency/Endo"] = data.FusionPoints;
  if (data.PremiumCredits != null) {
    const free = data.PremiumCreditsFree ?? 0;
    quantities["/_currency/Platinum"] = data.PremiumCredits - free;
    quantities["/_currency/PlatinumGift"] = free;
  }

  const shards: Record<string, RawArchonShard[]> = {};
  for (const suit of list(data.Suits)) {
    const upgrades = list(suit.ArchonCrystalUpgrades);
    if (!suit.ItemType || upgrades.length === 0) continue;
    shards[suit.ItemType] = upgrades.map(u => ({ color: u.Color ?? "", upgrade_type: u.UpgradeType ?? "" }));
  }

  const consumed = data.InfestedFoundry?.ConsumedSuits;
  const consumedSuits = Array.isArray(consumed)
    ? consumed.map(e => (typeof e === "string" ? e : e?.s ?? e?.ItemType ?? "")).filter(Boolean)
    : null;

  const pendingRecipes = list(data.PendingRecipes)
    .filter(r => r.ItemType)
    .map(r => ({ unique_name: r.ItemType as string, completion_ms: Number(r.CompletionDate?.$date?.$numberLong ?? 0) }));

  return {
    quantities, modCopies, rivens, xp, shards, consumedSuits, pendingRecipes,
    playerLevel: typeof data.PlayerLevel === "number" ? data.PlayerLevel : null,
  };
}
