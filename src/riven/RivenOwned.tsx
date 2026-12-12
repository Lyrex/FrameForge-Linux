import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { TAURI_EVENTS } from "../constants/tauri";
import { verdictColor } from "./rivenTypes";
import type { GradedRiven, GradedStat } from "./rivenTypes";
import { formatChallengeName } from "../market/MarketHelper";
import polMadurai  from "../assets/polarity/madurai.svg";
import polVazarin  from "../assets/polarity/vazarin.svg";
import polNaramon  from "../assets/polarity/naramon.svg";
import polZenurik  from "../assets/polarity/zenurik.svg";
import polUnairu   from "../assets/polarity/unairu.svg";
import polPenjaga  from "../assets/polarity/penjaga.svg";
import polUmbra    from "../assets/polarity/umbra.svg";
import { FilterBar, FilterChip, FilterLabel, FilterSeparator, FoundrySearch } from "../shared/ui/FilterControls";
import {
  RIV_BUFF, RIV_CARD, RIV_CARD_HDR, RIV_CARD_META, RIV_CURSE, RIV_LIST, RIV_META, RIV_MOD_NAME,
  RIV_PLACEHOLDER, RIV_POLARITY, RIV_POLARITY_ICON, RIV_SEC_HDR, RIV_SELL, RIV_STAT, RIV_TAB, RIV_WEAPON,
} from "./rivenStyles";

const ROWN_VERDICT = "text-10 font-bold tracking-0.04 border rounded-3 px-1.5 py-px whitespace-nowrap";
const ROWN_BOUND = "text-muted tabular-nums min-w-11 text-right";

const POLARITY_DISPLAY: Record<string, { icon: string; name: string }> = {
  AP_ATTACK:  { icon: polMadurai,  name: "Madurai"  },
  AP_DEFENSE: { icon: polVazarin,  name: "Vazarin"  },
  AP_TACTIC:  { icon: polNaramon,  name: "Naramon"  },
  AP_WARD:    { icon: polUnairu,   name: "Unairu"   },
  AP_POWER:   { icon: polZenurik,  name: "Zenurik"  },
  AP_UMBRA:   { icon: polUmbra,    name: "Umbra"    },
  AP_PRECEPT: { icon: polPenjaga,  name: "Penjaga"  },
};

// The analyzer's verdicts read "GREAT ROLL — Consider keeping"; the leading word
// is what filters and badges work with.
const VERDICT_KEYS = ["GREAT", "GOOD", "MEDIOCRE", "BAD"];
const verdictKey = (verdict: string) => verdict.split(" ")[0];
const verdictRank = (r: GradedRiven) =>
  r.analysis ? VERDICT_KEYS.indexOf(verdictKey(r.analysis.verdict)) : VERDICT_KEYS.length;

const REROLL_BUCKETS: { label: string; test: (n: number) => boolean }[] = [
  { label: "Unrolled", test: n => n === 0 },
  { label: "1–5",      test: n => n >= 1 && n <= 5 },
  { label: "6–15",     test: n => n >= 6 && n <= 15 },
  { label: "16+",      test: n => n >= 16 },
];

function StatRow({ stat }: { stat: GradedStat }) {
  const pct = Math.min(100, Math.round(stat.position * 100));
  return (
    <div className="flex items-center gap-1.5 text-11">
      <span className={`${RIV_STAT} ${stat.positive ? RIV_BUFF : RIV_CURSE} flex-none min-w-50`}>
        {stat.display} {stat.label}
      </span>
      {stat.analyzer_name === null && <span className="text-muted italic">unscored</span>}
      <span className={ROWN_BOUND}>{stat.min_display}</span>
      {/* Where the roll landed between the weakest and strongest possible value. */}
      <div className="relative flex-1 min-w-15 h-1 bg-white/8 rounded-2">
        <div className="absolute -top-0.5 w-0.5 h-2 bg-accent rounded-1 -translate-x-px" style={{ left: `${pct}%` }} />
      </div>
      <span className={ROWN_BOUND}>{stat.max_display}</span>
      <span className="text-muted tabular-nums min-w-8 text-right">{pct}%</span>
    </div>
  );
}

export default function RivenOwned({ onOpenInAnalyzer, onSell, canSell }: {
  onOpenInAnalyzer: (riven: GradedRiven) => void;
  onSell: (riven: GradedRiven) => void;
  /** Posting needs a warframe.market session; without one the button only explains itself. */
  canSell: boolean;
}) {
  const [rivens,  setRivens]  = useState<GradedRiven[]>([]);
  const [error,   setError]   = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const [search,   setSearch]   = useState("");
  const [cats,     setCats]     = useState<string[]>([]);
  const [verdicts, setVerdicts] = useState<string[]>([]);
  const [rerolls,  setRerolls]  = useState<string[]>([]);
  const [sortMode, setSortMode] = useState<"score" | "worst" | "verdict">("score");

  useEffect(() => {
    const load = () =>
      invoke<GradedRiven[]>("grade_owned_rivens")
        .then(rs => { setRivens(rs); setError(null); })
        .catch(e => setError(String(e)))
        .finally(() => setLoading(false));
    load();
    // The scanner has no riven-specific event; a fresh roll arrives with the inventory.
    const unlisten = listen(TAURI_EVENTS.INVENTORY_UPDATE, load);
    return () => { unlisten.then(fn => fn()); };
  }, []);

  const categories = useMemo(
    () => [...new Set(rivens.map(r => r.category))].sort(),
    [rivens],
  );

  const toggle = (list: string[], v: string) =>
    list.includes(v) ? list.filter(x => x !== v) : [...list, v];

  const matches = (r: GradedRiven) => {
    const q = search.trim().toLowerCase();
    if (q && !(r.weapon_name ?? "").toLowerCase().includes(q)
          && !r.mod_name.toLowerCase().includes(q)) return false;
    if (cats.length && !cats.includes(r.category)) return false;
    if (verdicts.length && (!r.analysis || !verdicts.includes(verdictKey(r.analysis.verdict)))) return false;
    if (rerolls.length && !REROLL_BUCKETS.some(b => rerolls.includes(b.label) && b.test(r.rerolls))) return false;
    return true;
  };

  const visible = rivens.filter(matches);
  const unlocked = visible.filter(r => r.state === "unlocked");
  const revealed = visible.filter(r => r.state === "revealed");
  const unrevealed = visible.filter(r => r.state === "unrevealed");

  // Ungraded rolls sort last in every mode: no data is not a low score.
  const sorted = [...unlocked].sort((a, b) => {
    if (!a.analysis || !b.analysis) return (a.analysis ? 0 : 1) - (b.analysis ? 0 : 1);
    if (sortMode === "verdict") return verdictRank(a) - verdictRank(b) || b.analysis.score - a.analysis.score;
    if (sortMode === "worst")   return a.analysis.score - b.analysis.score;
    return b.analysis.score - a.analysis.score;
  });

  const resetFilters = () => { setSearch(""); setCats([]); setVerdicts([]); setRerolls([]); };

  if (loading) return <div className={RIV_PLACEHOLDER}>Grading rivens…</div>;
  if (error) return (
    <div className={RIV_PLACEHOLDER}>
      <p>Could not grade owned rivens: {error}</p>
    </div>
  );
  if (rivens.length === 0) return (
    <div className={RIV_PLACEHOLDER}>
      <p>No rivens found. Warframe must have run at least once with the scanner active.</p>
    </div>
  );

  return (
    <div className={RIV_TAB}>
      <FilterBar className="border-b-0! p-0!">
        <FoundrySearch aria-label="Search weapon" className="w-45!" placeholder="Search weapon…"
          value={search} onChange={e => setSearch(e.target.value)} />
        {categories.map(c => (
          <FilterChip key={c} active={cats.includes(c)}
            onClick={() => setCats(toggle(cats, c))}>{c}</FilterChip>
        ))}
        <FilterSeparator />
        {VERDICT_KEYS.map(v => (
          <FilterChip key={v} active={verdicts.includes(v)}
            onClick={() => setVerdicts(toggle(verdicts, v))}>{v}</FilterChip>
        ))}
        <FilterSeparator />
        {REROLL_BUCKETS.map(b => (
          <FilterChip key={b.label} active={rerolls.includes(b.label)}
            onClick={() => setRerolls(toggle(rerolls, b.label))}>{b.label}</FilterChip>
        ))}
        <FilterSeparator />
        <FilterLabel>Sort:</FilterLabel>
        <FilterChip active={sortMode === "score"} onClick={() => setSortMode("score")}>Best first</FilterChip>
        <FilterChip active={sortMode === "worst"} onClick={() => setSortMode("worst")}>Worst first</FilterChip>
        <FilterChip active={sortMode === "verdict"} onClick={() => setSortMode("verdict")}>Verdict</FilterChip>
        <FilterSeparator />
        <FilterChip reset onClick={resetFilters}>Show All</FilterChip>
      </FilterBar>

      {sorted.length > 0 && (
        <section>
          <div className={RIV_SEC_HDR}>Graded ({sorted.length})</div>
          <div className={RIV_LIST}>
            {sorted.map(r => (
              <div key={r.item_id} className={`${RIV_CARD} border-border`}>
                <div className={RIV_CARD_HDR}>
                  {r.analysis
                    ? <span className={ROWN_VERDICT} style={{ color: verdictColor(r.analysis.verdict), borderColor: verdictColor(r.analysis.verdict) }}>
                        {verdictKey(r.analysis.verdict)} {Math.round(r.analysis.score * 100)}%
                      </span>
                    : <span className={`${ROWN_VERDICT} text-muted border-border`}>NO GRADING DATA</span>}
                  <span className={RIV_WEAPON}>
                    {r.weapon_name ?? "Unknown"}
                    {r.mod_name && <span className={RIV_MOD_NAME}> {r.mod_name.replace(/^./, c => c.toUpperCase())}</span>}
                  </span>
                  <button className={RIV_SELL} onClick={() => onOpenInAnalyzer(r)}>Analyzer</button>
                  <button className={RIV_SELL}
                    disabled={!canSell || !r.weapon_name}
                    title={!r.weapon_name ? "The weapon is unknown, so the auction cannot name it"
                         : canSell ? "Post auction on warframe.market"
                         : "Log in to warframe.market first (Market → Trading tab)"}
                    onClick={() => onSell(r)}>Sell ↗</button>
                </div>
                <div className={RIV_CARD_META}>
                  <span>{r.category}</span>
                  <span>MR {r.mastery_level ?? "?"}</span>
                  <span>Rank {r.mod_rank}</span>
                  <span>{r.disposition.toFixed(2)}x</span>
                  <span>{r.rerolls} roll{r.rerolls !== 1 ? "s" : ""}</span>
                  {r.polarity && POLARITY_DISPLAY[r.polarity] && (
                    <span className={RIV_POLARITY}>
                      <img src={POLARITY_DISPLAY[r.polarity].icon} className={RIV_POLARITY_ICON} alt={POLARITY_DISPLAY[r.polarity].name} />
                      {" "}{POLARITY_DISPLAY[r.polarity].name}
                    </span>
                  )}
                </div>
                <div className="flex flex-col gap-0.75 mt-0.5">
                  {[...r.buffs, ...r.curses].map(s => <StatRow key={s.tag + s.display} stat={s} />)}
                </div>
                {!r.analysis && (
                  <div className="text-11 text-muted italic">This weapon is not in the wanted-stats database, so the roll cannot be scored.</div>
                )}
              </div>
            ))}
          </div>
        </section>
      )}

      {revealed.length > 0 && (
        <section>
          <div className={RIV_SEC_HDR}>Revealed, still locked ({revealed.length})</div>
          <div className={RIV_LIST}>
            {revealed.map(r => (
              <div key={r.item_id} className={`${RIV_CARD} border-riven-card/40`}>
                <div className={RIV_CARD_HDR}>
                  <span className={RIV_WEAPON}>{r.category} Riven Mod</span>
                  <span className={`${RIV_META} italic`}>{formatChallengeName(r.challenge, r.complication)}</span>
                </div>
              </div>
            ))}
          </div>
        </section>
      )}

      {unrevealed.length > 0 && (
        <section>
          <div className={RIV_SEC_HDR}>
            Unrevealed ({unrevealed.reduce((n, r) => n + r.count, 0)})
          </div>
          <div className={RIV_LIST}>
            {unrevealed.map(r => (
              <div key={r.item_id} className={`${RIV_CARD} border-border opacity-70`}>
                <div className={RIV_CARD_HDR}>
                  <span className={RIV_WEAPON}>{r.category} Riven Mod</span>
                  {r.count > 1 && <span className={RIV_META}>×{r.count}</span>}
                </div>
              </div>
            ))}
          </div>
        </section>
      )}

      {visible.length === 0 && (
        <div className={RIV_PLACEHOLDER}>No riven matches these filters.</div>
      )}
    </div>
  );
}
