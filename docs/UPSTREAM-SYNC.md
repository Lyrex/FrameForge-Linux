# Syncing with upstream

This fork tracks [WyrmStudios/FrameForge](https://github.com/WyrmStudios/FrameForge)
and pulls its releases in for as long as the fork lives. This document is the
procedure for one sync, and the ledger of our changes that upstream has since
absorbed.

## Rules

- **Merge, never rebase.** `main` is published history; it is never rewritten.
  Upstream arrives as a merge commit.
- **Merge upstream release tags only, never `upstream/main`.** Upstream tags
  whatever their tip happens to be, so the tip routinely runs ahead of the
  newest tag. A release states the exact upstream base it was cut from;
  merging an untagged tip would make that unstatable.
- **A sync always merges the tag, even when nothing in it is wanted.**
  GitHub reports the fork as behind for each commit on `upstream/main` that
  `main` lacks. A change taken early from upstream's `dev`, ported by hand or
  left out on purpose must still arrive through the tag merge, resolved to
  our side, or it counts as behind forever. When everything in the tag is
  already in or unwanted, `git merge -s ours --no-commit TAG` records it in
  place of step 3's merge; the version and lock steps still apply. Commits past
  the newest tag count as behind until upstream tags them.
- **Sync when we intend to cut a fork release**, not on every upstream
  release. The fork's value can only be verified in a manual session against
  the live game, and that session happens at release time; a synced-but-
  unverified `main` is a branch nobody has run. Sync early only when upstream
  ships something we specifically want, or when one of our fixes lands
  upstream.
- **Version scheme:** a sync release takes the version of the upstream tag
  it merges (the merge of upstream `v4.9.0` is fork `v4.9.0`). A fork-only
  release between syncs bumps the patch (`v4.8.1` on top of upstream
  `v4.8.0`). The in-app updater only offers a strictly greater version, so
  when upstream's tag is not greater than the fork's current version (the
  fork shipped `4.9.1`, upstream then tags `v4.9.1`), the sync release takes
  the next patch above the fork's version instead (`4.9.2`) and its release
  notes name the upstream tag it is based on. Platform suffixes
  (`+linux.N`, `-linux.N`) were tried and dropped, because the updater
  ignores build metadata and sorts a prerelease below the bare version.

## Procedure

```sh
# one-time, per clone
git config rerere.enabled true
# Upstream's tags share names with ours, so they live outside refs/tags.
git config remote.upstream.tagOpt --no-tags

# 0. preconditions
git status --porcelain              # must be empty

# 1. fetch upstream, pick the newest RELEASE TAG (never main)
# Never `git fetch upstream --tags` (or `git fetch --all --tags`): --tags
# overrides tagOpt and writes upstream's tags into refs/tags beside ours,
# and pushing one to origin starts the release workflow.
git fetch upstream '+refs/tags/*:refs/upstream-tags/*'
git for-each-ref --sort=-version:refname --count=1 \
  --format='%(refname)' 'refs/upstream-tags/v*'
# -> TAG, e.g. refs/upstream-tags/v4.9.0
# This prints any upstream tag that leaked into refs/tags. Remove one with
# `git tag -d <name>`.
comm -12 \
  <(git for-each-ref --format='%(objectname) %(refname:lstrip=2)' refs/tags | sort) \
  <(git for-each-ref --format='%(objectname) %(refname:lstrip=2)' refs/upstream-tags | sort)

# 2. read the delta before touching anything
git log --no-merges --reverse --oneline TAG..HEAD
# Cross-check against the ledger below: commits listed there have been
# absorbed upstream, and their conflicts resolve toward upstream's side.

# 3. merge the tag without committing, so the lock and version land in the
# merge commit itself
git merge --no-commit TAG
```

Resolve conflicts by this playbook:

- **Version files** (`package.json`, `src-tauri/Cargo.toml`,
  `src-tauri/tauri.conf.json`): guaranteed to conflict, since upstream bumps
  the same lines every release. Resolve the version hunk to either side and
  keep upstream's other changes to these files. The bump script below sets
  the version from the rule above.
- **`Cargo.lock`:** keep the fork's side and update it. Upstream's lock pins
  crates older than ours, so taking it downgrades them, and it has shipped
  stale before (v2.8.0's lock still said 2.7.0).
- **Our own code coming back at us:** a conflict where upstream's side
  contains a fix we wrote means it was absorbed into their release squash.
  Take upstream's side, then record the commit in the ledger below — in the
  same commit as the merge.
- **Everything else:** preserve both intents. This tree builds for Linux
  only, so Windows code upstream brings (`cfg(windows)` blocks, `windows_sys`
  calls, Windows-only dependencies) is stripped in the merge.

Once every conflict is resolved (cargo cannot read a conflicted manifest),
update the fork's lock and set the version: TAG's without its `v`, or the
next patch above the fork's when the version rule says so.

```sh
git checkout HEAD -- src-tauri/Cargo.lock
cargo update --manifest-path src-tauri/Cargo.toml
bash scripts/bump-version.sh 4.9.0   # also syncs the README title
git add package.json src-tauri/Cargo.toml src-tauri/tauri.conf.json \
  src-tauri/Cargo.lock README.md
git commit
```

```sh
# 4. after the merge commit: checks that must pass before anything publishes
cargo test --locked --manifest-path src-tauri/Cargo.toml
pnpm build
shellcheck scripts/*.sh
bash scripts/check-version.sh
```

Two known silent hazards to check by hand — neither reliably *conflicts*:

- The test modules in `src-tauri/src/memory_scanner.rs`. The fork and
  upstream each carry test modules the other lacks, so a merge can drop or
  duplicate tests there without a conflict. Diff the modules against
  pre-merge `main`.
- Upstream additions that call Windows APIs ungated (v2.8.0's
  `get_system_locale` called `windows_sys` from shared code). The Linux build
  catches these; the fix is a Linux replacement, or removing the call when
  Linux has no use for it.

```sh
# 5. verify live, then release
# Manual session against Warframe under Proton: inventory scan populates,
# relic overlay over a fullscreen game (click-through, disappears on
# dismiss), riven overlay buttons clickable. Nothing below runs until this
# passes.
git push origin main
git tag v<version>
git push origin v<version>     # triggers the release workflow
```

The workflow drafts a release from the Linux bundles. Publishing that
draft is what writes `latest.json`, so an update only reaches installed copies
once the notes are written and the draft goes live.

## Delta

The current delta is the log in step 2, minus the ledger below.
Under merge, history never shrinks: absorbed commits stay in `git log`
forever, so the ledger is the only record that they no longer count.

## Ledger: absorbed by upstream

Append-only. One line per fork change upstream has absorbed, added in the
same commit as the sync merge that confirmed it. Upstream applies PRs by hand
inside release squashes and closes them unmerged, so PR state is not evidence
— confirm by diffing the PR branch's additions against the release tree.

| Upstream release | Fork change | Upstream PR |
|---|---|---|
| v2.8.0 | UTF-8-safe truncation of log previews (`truncate_chars`) | #22 |
| v2.8.0 | OCR reward matching: exact 4-char words, evenly spaced rarity bars | #23 |
| v2.8.0 | Blob scan seeded at the enclosing brace | #25 |
| v2.8.0 | Market list shows known price instead of loading spinner | #26 |
| v2.8.0 | Riven OCR reads the whole card without its border | #27 |
| v4.7.0 | Arbitrations tab: schedule, alerts, run history | #71 |
| v4.7.2 | Mastery tab replacing Weapons | #101 |
| v4.9.2 | Items the community data lacks are named from DE's Public Export, one name per relic refinement | – |
| v4.9.2 | API session scan reads a nonce on either side of the id and regions of any size | – |
| v4.9.2 | One lock around every inventory cache rewrite | – |
| v4.9.2 | Completed trades match a listing by exact name and rank, and undo adds the sold copies back | – |
| v4.9.2 | A rejected riven listing switch puts the old listing back | – |
| v4.9.2 | An empty required category fails the catalogue build | – |
| v4.9.2 | Relic drops of several copies count as several | – |
| v4.9.2 | Mod max rank on the market popup comes from the catalogue | – |
| v4.9.2 | Image names cannot leave the image cache | – |
| v4.9.2 | The settings load is retried once | – |
| v4.9.2 | Repeated inventory payloads keep the previous objects | – |
