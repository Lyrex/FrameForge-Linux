// Run with: node --experimental-strip-types --test src/completionist/masteryGroups.test.ts

import assert from "node:assert/strict";
import { test } from "node:test";
import { catalogueLoading, groupSources, matchesSearch, rowNotes, sectionCategories, systemRank } from "./masteryGroups.ts";
import type { MasterySource } from "../types/mastery.ts";

const source = (name: string, group = "Standard", unique_name = `/Lotus/Weapons/Tenno/${name}`): MasterySource => ({
  unique_name, name, category: "Melee", group, image_name: null, mastery_req: null,
  cap: 30, earned_rank: 0, remaining_mastery: 3000, state: "missing", unobtainable: null, excluded: false,
});

test("Intrinsic tracks group by system, Railjack first, with the summed rank over the cap", () => {
  const track = (name: string, field: string, rank: number | null): MasterySource =>
    ({ ...source(name, field.startsWith("LPS_DRIFT_") ? "Drifter" : "Railjack", field), category: "Intrinsics", cap: 10, earned_rank: rank });
  const groups = groupSources([track("Combat", "LPS_DRIFT_COMBAT", 10), track("Piloting", "LPS_PILOTING", 9), track("Tactical", "LPS_TACTICAL", 10)]);
  assert.deepEqual(groups.map(g => g.group), ["Railjack", "Drifter"]);
  assert.equal(systemRank(groups[0].sources), "19/20");
  assert.equal(systemRank([track("Piloting", "LPS_PILOTING", null)]), "?/10");
});

test("star chart rows group by planet in the order they arrive, junctions and mode pairs intact", () => {
  const node = (name: string, key: string, planet: string, mode: "normal" | "steel_path", junction = false): MasterySource => ({
    ...source(name, planet, mode === "normal" ? key : `${key}/steel_path`), category: "Star Chart", cap: 1, node: { key, planet, mode, junction, amount: 18 },
  });
  const rows = [
    node("Mercury Junction", "VenusToMercuryJunction", "Venus", "normal", true),
    node("Mercury Junction", "VenusToMercuryJunction", "Venus", "steel_path", true),
    node("Aphrodite", "SolNode2", "Venus", "normal"),
    node("Aphrodite", "SolNode2", "Venus", "steel_path"),
    node("Apollodorus", "SolNode94", "Mercury", "normal"),
  ];
  const groups = groupSources(rows);
  assert.deepEqual(groups.map(g => g.group), ["Venus", "Mercury"]);
  assert.deepEqual(groups[0].sources.map(s => s.unique_name),
    ["VenusToMercuryJunction", "VenusToMercuryJunction/steel_path", "SolNode2", "SolNode2/steel_path"]);
});

test("groups keep the fixed order and unknown groups trail", () => {
  const groups = groupSources([
    source("Zzz Prime", "Prime"), source("Kuva Karak", "Kuva"), source("Braton"), source("Aaa Prime", "Prime"),
  ]);
  assert.deepEqual(groups.map(g => g.group), ["Standard", "Prime", "Kuva"]);
  assert.deepEqual(groups[1].sources.map(s => s.name), ["Aaa Prime", "Zzz Prime"]);
});

test("search matches inside the name or at the start of the group, case-insensitively", () => {
  const casta: MasterySource = { ...source("Casta", "Ceres", "SolNode1"), category: "Star Chart", cap: 1, node: { key: "SolNode1", planet: "Ceres", mode: "normal", junction: false, amount: 18 } };
  const piloting: MasterySource = { ...source("Piloting", "Railjack", "LPS_PILOTING"), category: "Intrinsics", cap: 10 };
  assert.ok(matchesSearch(source("Braton Prime", "Prime"), "PRIME"));
  assert.ok(matchesSearch(casta, "cer"));
  assert.ok(matchesSearch(piloting, "railjack"));
  assert.ok(matchesSearch(source("Braton"), ""));
  assert.ok(!matchesSearch(source("Braton"), "prime"));
  assert.ok(!matchesSearch(source("Braton"), "an"));
});

const category = (name: string, sources: MasterySource[]) => ({
  category: name, sources, counts: { total: 0, mastered: 0, partial: 0, missing: 0, unknown: 0, unobtainable: 0 },
});
const melee = category("Melee", [source("Braton"), source("Braton Prime", "Prime")]);
const vehicles = category("Vehicles", [source("Bonewidow")]);
const intrinsics = category("Intrinsics", [
  { ...source("Piloting", "Railjack", "LPS_PILOTING"), category: "Intrinsics", cap: 10, earned_rank: 9 },
  { ...source("Combat", "Drifter", "LPS_DRIFT_COMBAT"), category: "Intrinsics", cap: 10, earned_rank: 10 },
]);

test("the catalogue reads as loading until an equipment category arrives", () => {
  const chart = category("Star Chart", [{ ...source("Casta", "Ceres", "SolNode1"), category: "Star Chart", cap: 1 }]);
  assert.ok(catalogueLoading([intrinsics, chart]));
  assert.ok(!catalogueLoading([melee, intrinsics, chart]));
});

test("one category's sections carry group headers, none for a lone group", () => {
  assert.deepEqual(sectionCategories([melee], () => true).map(s => s.header), ["Standard", "Prime"]);
  assert.deepEqual(sectionCategories([vehicles], () => true).map(s => s.header), [null]);
  assert.deepEqual(sectionCategories([intrinsics], () => true).map(s => s.header), ["Railjack 9/10", "Drifter 10/10"]);
});

test("several categories prefix each header with the category, a lone group with the category alone", () => {
  assert.deepEqual(sectionCategories([melee, vehicles, intrinsics], () => true).map(s => s.header),
    ["Melee · Standard", "Melee · Prime", "Vehicles", "Intrinsics · Railjack 9/10", "Intrinsics · Drifter 10/10"]);
});

test("a filter narrows the rows but reads the lone-group test and the system rank off the whole category", () => {
  const sections = sectionCategories([melee, intrinsics], s => s.name === "Braton Prime" || s.name === "Combat");
  assert.deepEqual(sections.map(s => s.header), ["Melee · Prime", "Intrinsics · Drifter 10/10"]);
  assert.deepEqual(sections.map(s => s.sources.map(r => r.name)), [["Braton Prime"], ["Combat"]]);
  assert.deepEqual(sectionCategories([vehicles], () => false), []);
});

test("a row's hover notes name the rank lock, an unknown remainder and an excluded class", () => {
  assert.deepEqual(rowNotes(source("Braton")), []);
  assert.deepEqual(rowNotes({ ...source("Braton"), mastery_req: 0 }), []);
  assert.deepEqual(rowNotes({ ...source("Excalibur Prime", "Prime"), unobtainable: "founders", excluded: true, mastery_req: 8, remaining_mastery: null }),
    ["Not counted toward progress; see Settings › Mastery", "Mastery Rank 8 required", "Remaining mastery unknown: no scan yet"]);
  assert.deepEqual(rowNotes({ ...source("Excalibur Prime", "Prime"), unobtainable: "founders" }), []);
});
