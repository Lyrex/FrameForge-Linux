// Run with: node --experimental-strip-types --test src/lib/companionInventory.test.ts

import assert from "node:assert/strict";
import { test } from "node:test";
import { parseCompanionInventory } from "./companionInventory.ts";

const SERRATION = "/Lotus/Upgrades/Mods/Rifle/WeaponDamageAmountMod";
const RIFLE_RIVEN = "/Lotus/Upgrades/Mods/Randomized/LotusRifleRandomModRare";
const RAW_RIVEN = "/Lotus/Upgrades/Mods/Randomized/RawRifleRandomMod";
const MAG = "/Lotus/Powersuits/Mag/Mag";
const BRATON = "/Lotus/Weapons/Tenno/Rifle/Braton";

const payload = {
  Suits: [{
    ItemType: MAG,
    XP: 900_000,
    ArchonCrystalUpgrades: [{ Color: "ACC_RED", UpgradeType: "/Lotus/Upgrades/Invigorations/ArchonCrystalUpgrades/ArchonCrystalUpgradeWarframeMeleeCritDamage" }],
  }],
  LongGuns: [{ ItemType: BRATON, XP: 1_000 }, { ItemType: BRATON }],
  MiscItems: [{ ItemType: "/Lotus/Types/Items/MiscItems/Circuits", ItemCount: 120 }],
  Recipes: [{ ItemType: "/Lotus/Types/Recipes/WarframeRecipes/MagBlueprint", ItemCount: 2 }],
  RawUpgrades: [
    { ItemType: SERRATION, ItemCount: 3 },
    { ItemType: RAW_RIVEN, ItemCount: 1 },
  ],
  Upgrades: [
    { ItemType: SERRATION, UpgradeFingerprint: '{"lvl":10}' },
    { ItemType: SERRATION, UpgradeFingerprint: '{"lvl":10}' },
    { ItemType: SERRATION, UpgradeFingerprint: '{"lvl":0}' },
    {
      ItemType: RIFLE_RIVEN,
      ItemId: { $oid: "abc123" },
      UpgradeFingerprint: JSON.stringify({ compat: BRATON, lvlReq: 9, pol: "AP_ATTACK", lvl: 8, rerolls: 4, buffs: [{ Tag: "WeaponCritChanceMod", Value: 120 }], curses: [] }),
    },
  ],
  XPInfo: [{ ItemType: "/Lotus/Weapons/Tenno/Pistol/Lato", XP: 450_000 }, { ItemType: BRATON, XP: 500 }],
  RegularCredits: 1_000,
  FusionPoints: 300,
  PremiumCredits: 50,
  PremiumCreditsFree: 20,
  PlayerLevel: 25,
  InfestedFoundry: { ConsumedSuits: [{ s: "/Lotus/Powersuits/Ember/Ember" }, "/Lotus/Powersuits/Volt/Volt"] },
  PendingRecipes: [{ ItemType: "/Lotus/Types/Recipes/WarframeRecipes/MagBlueprint", CompletionDate: { $date: { $numberLong: "1700000000000" } } }],
};

test("counts owned items, resources, recipes and currency", () => {
  const inv = parseCompanionInventory(payload);
  assert.equal(inv.quantities[MAG], 1);
  assert.equal(inv.quantities[BRATON], 2);
  assert.equal(inv.quantities["/Lotus/Types/Items/MiscItems/Circuits"], 120);
  assert.equal(inv.quantities["/Lotus/Types/Recipes/WarframeRecipes/MagBlueprint"], 2);
  assert.equal(inv.quantities["/_currency/Credits"], 1_000);
  assert.equal(inv.quantities["/_currency/Endo"], 300);
  assert.equal(inv.quantities["/_currency/Platinum"], 30);
  assert.equal(inv.quantities["/_currency/PlatinumGift"], 20);
  assert.equal(inv.playerLevel, 25);
});

test("splits mod copies by rank, raw copies at rank 0", () => {
  const inv = parseCompanionInventory(payload);
  const serration = inv.modCopies.filter(c => c.uniqueName === SERRATION).sort((a, b) => a.rank - b.rank);
  assert.deepEqual(serration, [
    { uniqueName: SERRATION, rank: 0, count: 4 },
    { uniqueName: SERRATION, rank: 10, count: 2 },
  ]);
  assert.equal(inv.quantities[SERRATION], 6);
});

test("reads veiled and unlocked rivens", () => {
  const inv = parseCompanionInventory(payload);
  const veiled = inv.rivens.find(r => r.item_type === RAW_RIVEN);
  assert.equal(veiled?.riven_state, "unrevealed");
  assert.equal(veiled?.count, 1);
  const unlocked = inv.rivens.find(r => r.item_type === RIFLE_RIVEN);
  assert.equal(unlocked?.riven_state, "unlocked");
  assert.equal(unlocked?.item_id, "abc123");
  assert.equal(unlocked?.compat, BRATON);
  assert.equal(unlocked?.mod_rank, 8);
  assert.equal(unlocked?.rerolls, 4);
  assert.deepEqual(unlocked?.buffs, [{ tag: "WeaponCritChanceMod", value: 120 }]);
});

test("keeps the highest XP seen per item across owned arrays and XPInfo", () => {
  const inv = parseCompanionInventory(payload);
  assert.equal(inv.xp[MAG], 900_000);
  assert.equal(inv.xp[BRATON], 1_000);
  assert.equal(inv.xp["/Lotus/Weapons/Tenno/Pistol/Lato"], 450_000);
});

test("reads shards, subsumed warframes and pending recipes", () => {
  const inv = parseCompanionInventory(payload);
  assert.deepEqual(inv.shards[MAG], [{ color: "ACC_RED", upgrade_type: "/Lotus/Upgrades/Invigorations/ArchonCrystalUpgrades/ArchonCrystalUpgradeWarframeMeleeCritDamage" }]);
  assert.deepEqual(inv.consumedSuits, ["/Lotus/Powersuits/Ember/Ember", "/Lotus/Powersuits/Volt/Volt"]);
  assert.deepEqual(inv.pendingRecipes, [{ unique_name: "/Lotus/Types/Recipes/WarframeRecipes/MagBlueprint", completion_ms: 1_700_000_000_000 }]);
});

test("tolerates a payload missing every section", () => {
  const inv = parseCompanionInventory({});
  assert.deepEqual(inv.quantities, {});
  assert.deepEqual(inv.modCopies, []);
  assert.deepEqual(inv.consumedSuits, []);
  assert.equal(inv.playerLevel, null);
});
