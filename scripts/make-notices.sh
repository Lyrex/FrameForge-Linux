#!/usr/bin/env bash
# Write the third-party notices every Linux bundle ships as a resource:
# the hand-written notices, the bundled Tesseract model, and every Rust crate
# the Linux binary is built from.
#
# Needs cargo-about. It fails when a crate's licence is not in the `accepted`
# list of src-tauri/about.toml, so a new dependency under a licence nobody has
# looked at stops the release instead of shipping.
set -euo pipefail

root="$(dirname "$0")/.."
out="$root/src-tauri/notices/THIRD_PARTY_NOTICES.txt"

# The fetch script holds the pinned URL, so reading the commit from it keeps
# this notice naming the model that was actually bundled.
url=$(sed -n 's/^readonly URL="\(.*\)"$/\1/p' "$root/scripts/fetch-tessdata.sh")
commit=$(cut -d/ -f6 <<< "$url")
[[ $commit =~ ^[0-9a-f]{40}$ ]]

mkdir -p "$(dirname "$out")"
crates=$(mktemp)
trap 'rm -f "$crates"' EXIT
cargo about generate --locked --fail \
  --manifest-path "$root/src-tauri/Cargo.toml" \
  --output-file "$crates" "$root/src-tauri/about.hbs"

{
  cat "$root/THIRD_PARTY_NOTICES.md"
  cat << NOTICE

Tesseract English model
=======================

eng.traineddata is bundled unmodified from https://github.com/tesseract-ocr/tessdata
at commit $commit, under the Apache License 2.0:

NOTICE
  cat "$root/LICENSES/Apache-2.0.txt"
  echo
  cat "$crates"
} > "$out"
