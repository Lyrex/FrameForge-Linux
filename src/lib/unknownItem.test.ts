import assert from "node:assert/strict";
import { missingFrom, recipeUnknown, shortId } from "./unknownItem.ts";

assert.deepEqual(missingFrom(["/a/X", "/a/Y", "/a/Z"], [{ unique_name: "/a/Y" }]), ["/a/X", "/a/Z"]);
assert.deepEqual(missingFrom(["/a/X"], []), ["/a/X"]);
assert.equal(shortId("/Lotus/Powersuits/Excalibur/Excalibur"), "Excalibur");
assert.equal(shortId("plain"), "plain");

// A tracked id without a recipe gets a card of its own and stays out of the craftable list the
// Foundry counts. An untracked id without a recipe gets nothing.
const craftable = [{ unique_name: "/a/Braton", name: "Braton" }];
const catalog = [{ unique_name: "/a/Lato", name: "Lato" }, { unique_name: "/a/Kunai", name: "Kunai" }];
assert.deepEqual(recipeUnknown(["/a/Braton", "/a/Lato", "/a/Gone"], craftable, catalog),
  [{ id: "/a/Lato", name: "Lato" }, { id: "/a/Gone", name: "/a/Gone" }]);
