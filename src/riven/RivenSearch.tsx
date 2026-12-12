import { useState, useEffect, useMemo } from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { ALL_STATS, verdictColor } from "./rivenTypes";
import { PlatIcon } from "../shared/icons";
import type { AuctionQuery, GradedAuction, GradedStat } from "./rivenTypes";
import { FilterBar, FilterChip, FilterLabel, FilterSeparator, FoundrySearch } from "../shared/ui/FilterControls";
import { RIV_BUFF, RIV_CARD, RIV_CARD_HDR, RIV_CARD_META, RIV_CURSE, RIV_LIST, RIV_MOD_NAME, RIV_SELL, RIV_WEAPON } from "./rivenStyles";

const RS_NUM = "w-12 bg-surface border border-border rounded-4 text-foreground text-11 px-1 py-px outline-none focus:border-accent";
// The stat pickers list every riven stat. They scroll on their own so the
// results stay on screen.
const RS_FILTERS = "max-h-19 overflow-y-auto";
const RS_MESSAGE = "flex flex-col items-center gap-1.5 px-5 py-10 text-center text-12 text-muted [&_strong]:text-13 [&_strong]:text-foreground";
const RS_VERDICT = "text-11 font-semibold";
const SELLER_DOT: Record<string, string> = { ingame: "bg-success", online: "bg-ducat" };

const POLARITIES = ["madurai", "vazarin", "naramon"];

function StatRow({ stat }: { stat: GradedStat }) {
  return (
    <div className={`flex items-center gap-1.5 text-11 rounded-3 px-1.5 py-px ${stat.positive ? RIV_BUFF : RIV_CURSE}`}>
      <span className="flex-1">{stat.label}</span>
      <span className="tabular-nums">{stat.display}</span>
      <span className="w-15 h-1 rounded-2 bg-white/12 shrink-0">
        <span className="block h-full rounded-2 bg-current" style={{ width: `${Math.min(100, Math.round(stat.position * 100))}%` }} />
      </span>
    </div>
  );
}

function nullableInt(s: string): number | null {
  const n = parseInt(s, 10);
  return Number.isFinite(n) ? n : null;
}

export default function RivenSearch() {
  const [weapons, setWeapons] = useState<string[]>([]);
  const [weapon, setWeapon] = useState("");
  const [positives, setPositives] = useState<string[]>([]);
  const [negative, setNegative] = useState<string | null>(null);
  const [polarity, setPolarity] = useState<string | null>(null);
  const [masteryMin, setMasteryMin] = useState("");
  const [masteryMax, setMasteryMax] = useState("");
  const [rerollsMin, setRerollsMin] = useState("");
  const [rerollsMax, setRerollsMax] = useState("");
  const [buyoutOnly, setBuyoutOnly] = useState(false);
  const [sort, setSort] = useState<"price" | "score">("price");

  const [results, setResults] = useState<GradedAuction[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [searching, setSearching] = useState(false);

  useEffect(() => {
    invoke<string[]>("get_riven_weapons").then(setWeapons).catch(() => setWeapons([]));
  }, []);

  // The typed text is searched as-is, so the suggestions only save typing; they
  // stop once the text already names a weapon exactly.
  const suggestions = useMemo(() => {
    const q = weapon.trim().toLowerCase();
    if (!q || weapons.includes(q)) return [];
    return weapons.filter(w => w.includes(q)).slice(0, 8);
  }, [weapon, weapons]);

  const runSearch = async () => {
    const query: AuctionQuery = {
      weapon,
      positive_stats: positives,
      negative_stat: negative,
      polarity,
      mastery_min: nullableInt(masteryMin),
      mastery_max: nullableInt(masteryMax),
      rerolls_min: nullableInt(rerollsMin),
      rerolls_max: nullableInt(rerollsMax),
      buyout_only: buyoutOnly,
    };
    setSearching(true);
    setError(null);
    try {
      setResults(await invoke<GradedAuction[]>("search_riven_auctions", { query }));
    } catch (e) {
      setResults(null);
      setError(typeof e === "string" ? e : "The market could not be reached.");
    } finally {
      setSearching(false);
    }
  };

  // An auction without a buyout price is ranked by its starting price; one with
  // neither sorts last rather than as free.
  const sorted = useMemo(() => {
    if (!results) return [];
    const price = (a: GradedAuction) => a.buyout_price ?? a.starting_price ?? Infinity;
    const score = (a: GradedAuction) => a.riven.analysis?.score ?? -1;
    return [...results].sort((a, b) =>
      sort === "price" ? price(a) - price(b) : score(b) - score(a));
  }, [results, sort]);

  const toggle = (arr: string[], v: string) =>
    arr.includes(v) ? arr.filter(x => x !== v) : [...arr, v];

  return (
    <div className="flex-1 flex flex-col min-h-0">
      <div className="relative px-2 pt-1.5 pb-1 shrink-0">
        <FoundrySearch aria-label="Weapon name"
          placeholder="Weapon name — leave empty to search all…"
          value={weapon}
          onChange={e => setWeapon(e.target.value)}
        />
        {suggestions.length > 0 && (
          <div className="absolute z-20 left-2 right-2 bg-surface border border-border rounded-6 max-h-50 overflow-y-auto">
            {suggestions.map(w => (
              <div key={w} className="px-2 py-1 text-12 text-foreground cursor-pointer hover:bg-accent/15"
                   onClick={() => setWeapon(w)}>
                {w.charAt(0).toUpperCase() + w.slice(1)}
              </div>
            ))}
          </div>
        )}
      </div>

      <FilterBar className={RS_FILTERS}>
        <FilterLabel>Positives:</FilterLabel>
        {ALL_STATS.map(s => (
          <FilterChip key={s} active={positives.includes(s)}
                  onClick={() => setPositives(p => toggle(p, s))}>{s}</FilterChip>
        ))}
      </FilterBar>

      <FilterBar className={RS_FILTERS}>
        <FilterLabel>Negative:</FilterLabel>
        {ALL_STATS.map(s => (
          <FilterChip key={s} active={negative === s}
                  onClick={() => setNegative(n => n === s ? null : s)}>{s}</FilterChip>
        ))}
      </FilterBar>

      <FilterBar>
        <FilterLabel>Polarity:</FilterLabel>
        {POLARITIES.map(p => (
          <FilterChip key={p} active={polarity === p}
                  onClick={() => setPolarity(cur => cur === p ? null : p)}>{p}</FilterChip>
        ))}
        <FilterSeparator />
        <FilterLabel>MR</FilterLabel>
        <input aria-label="Minimum mastery rank" className={RS_NUM} type="number" min={0} max={16} placeholder="min"
               value={masteryMin} onChange={e => setMasteryMin(e.target.value)} />
        <input aria-label="Maximum mastery rank" className={RS_NUM} type="number" min={0} max={16} placeholder="max"
               value={masteryMax} onChange={e => setMasteryMax(e.target.value)} />
        <FilterSeparator />
        <FilterLabel>Rerolls</FilterLabel>
        <input aria-label="Minimum rerolls" className={RS_NUM} type="number" min={0} placeholder="min"
               value={rerollsMin} onChange={e => setRerollsMin(e.target.value)} />
        <input aria-label="Maximum rerolls" className={RS_NUM} type="number" min={0} placeholder="max"
               value={rerollsMax} onChange={e => setRerollsMax(e.target.value)} />
        <FilterSeparator />
        <FilterChip active={buyoutOnly}
                onClick={() => setBuyoutOnly(v => !v)}>Buyout only</FilterChip>
        <FilterSeparator />
        <FilterLabel>Sort:</FilterLabel>
        <FilterChip active={sort === "price"} onClick={() => setSort("price")}>Price</FilterChip>
        <FilterChip active={sort === "score"} onClick={() => setSort("score")}>Score</FilterChip>
        <FilterSeparator />
        <FilterChip reset onClick={runSearch} disabled={searching}>
          {searching ? "Searching…" : "Search"}
        </FilterChip>
      </FilterBar>

      <div className="flex-1 overflow-y-auto p-2.5 min-h-0">
        {error && (
          <div className={`${RS_MESSAGE} [&_strong]:text-danger!`}>
            <strong>The search failed.</strong>
            <span>{error}</span>
            <FilterChip reset onClick={runSearch}>Try again</FilterChip>
          </div>
        )}

        {!error && results === null && (
          <div className={RS_MESSAGE}>Pick a weapon and the stats you want, then hit Search.</div>
        )}

        {!error && results !== null && results.length === 0 && (
          <div className={RS_MESSAGE}>
            <strong>No auctions match these filters.</strong>
            <span>Nothing is wrong — try dropping a stat or widening the MR and reroll ranges.</span>
          </div>
        )}

        {!error && sorted.length > 0 && (
          <div className={RIV_LIST}>
            {sorted.map(a => {
              const analysis = a.riven.analysis;
              return (
                <div key={a.auction_id} className={`${RIV_CARD} border-border`}>
                  <div className={RIV_CARD_HDR}>
                    <span className={RIV_WEAPON}>
                      {a.riven.weapon_name ? <>{a.riven.weapon_name}<span className={RIV_MOD_NAME}> {a.riven.mod_name}</span></> : a.riven.mod_name}
                    </span>
                    {analysis
                      ? <span className={RS_VERDICT} style={{ color: verdictColor(analysis.verdict) }}>
                          {analysis.verdict} · {Math.round(analysis.score * 100)}%
                        </span>
                      : <span className={`${RS_VERDICT} text-muted font-normal italic`}>no grading data</span>}
                    <button className={RIV_SELL} onClick={() => openUrl(a.url)}>Open ↗</button>
                  </div>

                  <div className={RIV_CARD_META}>
                    {a.buyout_price !== null && <span className="inline-flex items-center gap-0.75 text-foreground"><PlatIcon size={12} />{a.buyout_price} buyout</span>}
                    {a.starting_price !== null && <span>start {a.starting_price}</span>}
                    {a.top_bid !== null && <span>top bid {a.top_bid}</span>}
                    <span>{a.seller_name} <span className={`inline-block size-1.5 rounded-full mr-0.75 ${SELLER_DOT[a.seller_status] ?? "bg-muted"}`} />{a.seller_status}</span>
                    {a.riven.polarity && <span>{a.riven.polarity}</span>}
                    {a.riven.mastery_level !== null && <span>MR {a.riven.mastery_level}</span>}
                    <span>rank {a.riven.mod_rank}</span>
                    <span>{a.riven.rerolls} rerolls</span>
                  </div>

                  <div className="flex flex-col gap-0.5 mt-0.5">
                    {[...a.riven.buffs, ...a.riven.curses].map((s, i) => <StatRow key={i} stat={s} />)}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}
