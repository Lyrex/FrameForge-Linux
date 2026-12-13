# FrameForge features

Each module in detail. For installation and first steps, see the [README](../README.md).

## Arbitrations

Browse the cached arbitration schedule up to 60 days ahead (seven by default),
filter by farming tier, and favorite nodes. The rotation comes from the
community feed at [browse.wf](https://browse.wf). Optional alerts match
favorites or selected tiers, with a ten-minute default lead time.

Completed runs are recovered from EE.log at startup and tracked live. You can
delete runs from the history and view analytics on it. Vitus values are
estimates, and kill counts require host telemetry. An optional
summary overlay closes after 12 seconds and is disabled by default. Data
sources and parser/model attribution are in the
[third-party notices](../THIRD_PARTY_NOTICES.md).

## Live Inventory

FrameForge reads your inventory from Warframe's process memory (read-only, the same access Overwolf uses). It does not scan for individual items. It finds the full account JSON blob the game client holds in memory and captures that, so it works from the same data the game does.

That covers resources, mods, arcanes, relics, weapons, Warframes, companions, blueprints, cosmetics (glyphs, palettes, emotes, titles, ship skins), sigils, pending Foundry jobs, credits, and more. Items that leave your inventory (traded, consumed, or expired) drop to zero. The inventory is saved to disk and restored on the next launch, and you do not need to log in for that.

The game sometimes leaves only part of the account blob in memory. FrameForge learns which sections your account normally contains and **rejects any capture that has lost one of them**, so a half-read blob does not make items flicker out and back in. A capture identical to the one already applied is skipped, so the changelog only moves when something changed.

There are five **view modes**: Cards (icon + text), Icon grid, Text cards, List with icon, and Compact list (text only, the densest). Each tab remembers its own.

## Foundry

Browse every craftable item with its full ingredient tree. Components are colour-coded by ownership and show which relics drop them. Star an item to track it in the Modular Window. **Operator Weapons** (Amp Prisms) have their own category.

Filters: Prime, Non-Prime, Vaulted/Unvaulted, Owned/Unowned, Ready to build, Mastered/Unmastered, and Lvl > 30 (Kuva/Tenet/Incarnon weapons, Necramechs). The Mastered and Unmastered filters use each item's real level cap (30 for standard gear, higher for Incarnon/Kuva/Tenet weapons) and leave out things that cannot be levelled, such as parts and blueprints. The **Ignore Forma/Kuva** chip in the filter bar treats Forma blueprints and Kuva as always owned, which keeps them out of the Unowned view.

Items with Forma applied show a **Forma badge** with the count, read live from memory.

The **view toggle** in the filter bar switches between Cards (icon + text), Icon grid, Text cards, List (compact row with icon), and Compact list (text only). Each tab remembers its own. Items per page (30, 60 or 100) is set in Settings → General.

## Mastery

Covers every source of mastery: Warframes, Primary, Secondary, Melee, Operator Weapons, Archwing, Companions, Companion Weapons, Vehicles, Intrinsics, and Star Chart nodes and junctions. The toolbar shows overall progress and, for Equipment, Intrinsics, Nodes and Junctions, when each was last read from the account. There are three views.

### Collection

The catalogue by category, grouped by variant (Standard, Prime, Kuva, Tenet, Zaw, Amp, …). Each item shows its earned rank against its cap and the mastery it still has to give. Filter to Mastered, Partial, Missing, Unknown (not yet seen on the account) or Unobtainable.

### What next

Actions that still earn mastery, in three lists:

- **Suggestions** sorts them into stages: *Level, claim or spend*, *Craft* and *Acquire*. Each row names its blockers and whether it is Available, Blocked or of Unknown access.
- **More relics** lists items short a part that drops from relics you own, rated by the chance that every missing part drops when you run them solo at their current refinement. Routes above 85% show up in Suggestions instead.
- **With platinum** prices missing parts and whole items from warframe.market, ranked by Cheapest finish, Mastery per platinum or Full purchase. Click a quote for the market popup.

### Target MR

Enter a rank and the plan fills itself from the chosen result view. It shows the total, the gap and the projected rank. You can reorder, add or remove actions, star crafts for Foundry tracking, and spend owned mastered pieces as ingredients. Plans are saved per player.

### Filters

Category, Progress, Availability, Sort and search. The **Quick gains**, **Early progression** and **Completionist** presets set them together. **Easy mode** hides the filters and shows only what is not blocked.

## Companions

Your Robotic (Sentinel, MOA, Hound), Beast and Infested companions as cards, read from the account: name, body, head and tail type, pattern, colours and the traits each one was bred with. Puppies are marked as such.

## Market Helper

Browse Prime sets and mods with platinum prices from [warframe.market](https://warframe.market). Prices come from the [FrameForgePricing](https://github.com/WyrmStudios/FrameForgePricing) mirror, a bulk cache refreshed twice a day from relics.run and loaded once at startup, so browsing does not make a network call per item.

Click an item for a **live order popup** with sell and buy orders, a 3-week price chart, and one-click listing (requires WFM login). A **rank selector** in the popup filters the orders to one mod or arcane rank. Mod cards show a chip per rank; clicking one pre-fills the listing form with that rank and quantity.

**Sellable duplicates** and the "Has dupes" filter respect recipes that need more than one of a part. Aksomati Prime needs two Barrels, for example, so two Barrels are not counted as a spare.

With a WFM login, FrameForge can also **manage your status**:

- Go Invisible on startup, as soon as FrameForge opens
- Go Invisible on close, before the app exits (X button or taskbar close)
- Go Invisible automatically after a number of minutes you choose

## Trading

Manage your active warframe.market listings, post new orders, and receive trade whispers from in-game chat.

- **Whisper copy.** Every order row has a 📋 button that copies the right WFM trade message to your clipboard: `I want to buy` for sellers, `I want to sell` for buyers.
- **Trade detection.** When a trade completes in game, the matching WFM whisper is marked complete, the sold reply is copied to your clipboard, and the whisper stays visible as a ghost for 5 minutes.
- **Listing updates.** After a sale, the matching WFM sell listing is reduced by one, or deleted if that was the last copy. This works whichever tab is open. The **Auto-updated listings** changelog at the bottom of the Listings tab shows every automatic change, each with an Undo button.
- **Status reconnect.** If WFM drops your status to offline, FrameForge restores it. With **Remember credentials** on, the session token is kept in your desktop keyring.
- **Riven auctions.** View all active riven auctions with AUC/DIR badges, starting price, and buyout price. A popup edits price, visibility, and auction type (AUC↔DIR). The type switch is done on the server, and the auction data is fetched again in full afterwards.
- **Login.** Sign in through a built-in browser popup, or enter your credentials.

## Relic Helper

Browse void fissure drop tables with rarity colours, ownership, and platinum values, at every refinement level (Intact → Radiant). The view modes work here too. A Prime item you mastered and then sold or used up, such as a Bronco crafted into an Akbronco, counts as completed. The **Ignore Forma/Kuva** chip hides Forma and Kuva rewards from the Uncompleted filter.

The **Relic Planner** calculates the expected value of each relic per refinement tier. Pick a metric (Platinum or Ducats) and a squad size (Solo → 4-player radshare), and filter by era, owned, or vaulted. Click a column header (Relic, Owned, Intact, Except., Flawless, Radiant, Refine gain) to sort by it.

## Timers

A live dashboard from DE's worldstate API:

- World cycles (Cetus, Orb Vallis, Cambion Drift, Zariman) with countdowns
- Bounty reset timers per open world
- Daily and weekly resets, Sortie, Archon Hunt, The Circuit, Deep Archimedea
- Baro Ki'Teer, Prime Resurgence, Nightwave, Darvo deal, community events
- Alerts, Invasions and Void Fissures

You can set up **fissure watches**. When a watched fissure appears you get a **desktop notification**, whichever tab is open.

## Statistics

- **Trades** are detected from EE.log. Every item from both sides of a trade is recorded, including item-for-item barters with no platinum involved, and each trade is classified as Sale, Purchase, or Trade.
- **Trade Log** shows one card per trade: what you gave, what you received, with which player, and when. Toggle between Log and Analytics in the Reports tab.
- **Reports** has date-filtered KPIs, platinum charts, a per-item breakdown and your top trading partners.
- **Item Report** tracks any item's quantity over time with daily snapshots. The cards can be dragged into the order you want.

## Riven Analyzer

Rates riven rolls against the community-curated [44bananas spreadsheet](https://docs.google.com/spreadsheets/d/1zbaeJBuBn44cbVKzJins_E3hTDpnmvOk8heYN-G8yy8) (413+ weapons). Click **Check Riven** while the riven screen is open to get a quality rating per stat. After each cycle, **comparison mode** shows the old and new roll side by side. Primary, secondary, melee, and archwing weapons are supported.

**Alt-Tab out of the game before clicking the overlay's buttons.** The game holds the pointer until it loses focus.

## Relic Pick Overlay

When you open the Void Relics / Refinement screen, FrameForge detects the fissure era via OCR and shows a compact overlay at the top right of your screen that ranks your relics by the metric you chose.

The priority modes are **Collect** (probability of getting an item you don't own yet), **Platinum** (expected plat value per run), and **Ducats** (expected ducat yield). The top 3 relics are shown with refinement badge, copy count and score. Each reward lists its vaulted status, ownership, platinum price, ducat value, and a refinement recommendation (REC) based on rarity.

How much is shown per relic is set in Settings → Overlays: **All rewards** (the full 6-item list), **Best pick** (the single highest-value reward), or **Score summary** (one line: plat EV · ducat EV · new items).

The overlay sizes itself to its content and closes when you return to the star map.

## OCR Relic Reward Overlay

When a void fissure reward screen opens, FrameForge captures it through X11, reads it with Tesseract, and shows a transparent overlay with platinum price, ducat value, and set completion for each card. Priority mode: Completion / Plat / Ducats / Set Value.

The catalogue used for OCR matching contains only known relic reward names, so the text cannot match an item that is not a reward. In a Survival fissure with several rounds, the selected relic carries over from one round to the next.

## Modular Window

A customisable sidebar with reorderable sections: tracked crafting items, favourite inventory items, pinned timers, and watched fissures.

## Item Catalogue

The item database (items, recipes, relic drops) is fetched and rebuilt in the background on launch. Every open screen reloads on its own when it finishes, so you do not need to press **Refresh item list**, even right after an update. Source ETags are saved to disk, so unchanged data is not downloaded again. Tabs stay mounted while hidden, so switching between modules keeps your scroll position and filters.

## Settings

Settings has a tab sidebar:

| Tab | Contents |
|---|---|
| General | Foundry page size, Mastery exclusions for Founders, retired event and removed-node sources, scanner, API, account info, pop-out |
| Overlays | Relic Overlay and Relic Pick Overlay settings |
| Market | WFM status automation |
| Filters | Filter presets per module |
| Accessibility | Colorblind mode, text size up to 200% |
| Notifications | Fissure watch desktop alerts |
| Data | Item database, cache |
| Debugging | Loggers, diagnostic tools with folder access and one-click clear |

**Filter presets** can be saved, pinned, and reordered for Inventory, Foundry, Market, and Relic Helper, from each toolbar or from Settings → Filters. Search boxes across the app accept comma-separated terms and match any of them: `braton, soma` shows both.
