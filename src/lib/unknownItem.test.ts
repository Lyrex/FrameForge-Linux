import assert from "node:assert/strict";
import { missingFrom, shortId } from "./unknownItem.ts";

assert.deepEqual(missingFrom(["/a/X", "/a/Y", "/a/Z"], [{ unique_name: "/a/Y" }]), ["/a/X", "/a/Z"]);
assert.deepEqual(missingFrom(["/a/X"], []), ["/a/X"]);
assert.equal(shortId("/Lotus/Powersuits/Excalibur/Excalibur"), "Excalibur");
assert.equal(shortId("plain"), "plain");
