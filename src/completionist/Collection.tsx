import { useState, useEffect, useMemo } from "react";
import ItemImg from "../ItemImg";
import { formatCount } from "../lib/formatters.ts";
import SearchBar from "../shared/SearchBar";
import { FilterChip } from "../shared/ui/FilterControls";
import { MASTERY_EXCLUDE_OPTIONS } from "../constants/settings";
import { EXCLUDED_NOTE, matchesSearch, mrRequired, rowNotes, sectionCategories } from "./masteryGroups";
import { Row, RowList } from "../shared/RowList";
import { progressText } from "./topBar";
import type { MasteryCounts, MasteryOverview, MasterySource, MasteryState } from "../types/mastery";
import { MST_TOOLBAR, MST_BUCKETS, MST_TABS, MST_BODY, MST_EMPTY, MST_GROUP, MST_GROUP_HEADER, MST_GROUP_GRID, MST_COUNT, MST_MR, MST_NAME, MST_SEARCH, mstTabClass, filterBtnClass, MST_PROGRESS_WRAP, MST_PROGRESS_BAR, MST_PROGRESS_FILL, MST_PROGRESS_LABEL, rankClass, itemClass } from "./masteryStyles";

export function Progress({ counts, label }: { counts: MasteryCounts; label: string }) {
  const { text, title } = progressText(counts, label);
  return (
    <div className={MST_PROGRESS_WRAP} title={title}>
      <div className={MST_PROGRESS_BAR}>
        <div className={MST_PROGRESS_FILL} style={{ width: counts.total > 0 ? `${(counts.mastered / counts.total) * 100}%` : "0%" }} />
      </div>
      <span className={MST_PROGRESS_LABEL}>{text}</span>
    </div>
  );
}

type Bucket = MasteryState | "unobtainable";

const BUCKETS: { bucket: Bucket; label: string }[] = [
  { bucket: "mastered",     label: "Mastered" },
  { bucket: "partial",      label: "Partial" },
  { bucket: "missing",      label: "Missing" },
  { bucket: "unknown",      label: "Unknown" },
  { bucket: "unobtainable", label: "Unobtainable" },
];

function inBucket(source: MasterySource, bucket: Bucket | null): boolean {
  if (bucket === "unobtainable") return source.excluded;
  return !source.excluded && (bucket == null || source.state === bucket);
}

function SourceRow({ source }: { source: MasterySource }) {
  const steelPath = source.node?.mode === "steel_path";
  const rank = source.earned_rank == null ? "?" : source.node ? "—" : `R${source.earned_rank}/${source.cap}`;
  const classNoun = MASTERY_EXCLUDE_OPTIONS.find(o => o.key === source.unobtainable)?.noun;
  return (
    <Row className={itemClass(source.state)} notes={rowNotes(source)}>
      <ItemImg imageName={source.image_name ?? undefined} fallbackText={source.name[0]?.toUpperCase() ?? "?"} />
      <span className={MST_NAME}>{source.name}</span>
      {source.needed_for.length > 0 && <span className={MST_MR}>Needed for {source.needed_for.join(", ")}</span>}
      {steelPath && <span className={MST_MR}>Steel Path</span>}
      {classNoun && <span className={MST_MR} title={source.excluded ? EXCLUDED_NOTE : undefined}>{classNoun}</span>}
      {source.mastery_req != null && source.mastery_req > 0 && (
        <span className={MST_MR} title={mrRequired(source.mastery_req) ?? undefined}>MR{source.mastery_req}</span>
      )}
      {source.remaining_mastery != null && source.remaining_mastery > 0 && (
        <span className={MST_MR} title="Remaining mastery">+{formatCount(source.remaining_mastery)}</span>
      )}
      <span className={rankClass(source.state)} title={source.state === "unknown" ? "No scan yet" : undefined}>
        {source.state === "mastered" ? "✓" : rank}
      </span>
    </Row>
  );
}

const ALL = "All";

export default function Collection({ overview }: { overview: MasteryOverview }) {
  const [activeCategory, setActiveCategory] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [bucket, setBucket] = useState<Bucket | null>(null);

  const categories = overview.categories;
  const all = activeCategory === ALL;
  const category = all ? undefined : categories.find(c => c.category === activeCategory) ?? categories[0];
  const active = all ? ALL : category?.category;
  const counts = all ? overview.counts : category?.counts;
  const tabs = categories.length > 0 ? [ALL, ...categories.map(c => c.category)] : [];

  useEffect(() => { setSearch(""); }, [active]);

  // A bucket whose button is hidden cannot be seen or cleared, so it does not filter.
  const hidden = (b: Bucket) => (b === "unknown" || b === "unobtainable") && (counts?.[b] ?? 0) === 0;
  const applied = bucket != null && !hidden(bucket) ? bucket : null;

  const sections = useMemo(() => {
    const shown = all ? categories : category ? [category] : [];
    return sectionCategories(shown, s => inBucket(s, applied) && matchesSearch(s, search));
  }, [all, categories, category, search, applied]);

  const isFiltered = search !== "" || applied != null;

  return (
    <>
      <div className={MST_TABS} role="group" aria-label="Category">
        {tabs.map(tab => (
          <button
            key={tab}
            aria-pressed={tab === active}
            className={mstTabClass(tab === active)}
            onClick={() => setActiveCategory(tab)}
          >
            {tab}
          </button>
        ))}
      </div>

      <div className={MST_TOOLBAR}>
        <SearchBar className={MST_SEARCH} placeholder="Search…" value={search} onChange={setSearch} />
        {category && <Progress counts={category.counts} label={category.category} />}
      </div>
      <div className={MST_BUCKETS} role="group" aria-label="Progress filter">
        {BUCKETS.map(b => {
          if (hidden(b.bucket)) return null;
          const n = counts?.[b.bucket] ?? 0;
          return (
            <button
              key={b.bucket}
              className={filterBtnClass(bucket === b.bucket)}
              aria-pressed={bucket === b.bucket}
              onClick={() => setBucket(v => v === b.bucket ? null : b.bucket)}
            >
              {b.label} <span className={MST_COUNT}>{n}</span>
            </button>
          );
        })}
        {isFiltered && (
          <FilterChip reset onClick={() => { setSearch(""); setBucket(null); }}>
            Show All
          </FilterChip>
        )}
      </div>

      <div className={MST_BODY}>
        {!categories.some(c => c.category !== "Star Chart") && <div className={MST_EMPTY}>Loading item catalogue…</div>}
        {categories.length > 0 && sections.length === 0 && (
          <div className={MST_EMPTY}>{isFiltered ? "Nothing matches." : "Nothing in this category."}</div>
        )}
        {sections.map(({ key, header, sources }) => (
          <div key={key} className={MST_GROUP}>
            {header && <div className={MST_GROUP_HEADER}>{header}</div>}
            <RowList className={MST_GROUP_GRID}>
              {sources.map(s => <SourceRow key={s.unique_name} source={s} />)}
            </RowList>
          </div>
        ))}
      </div>
    </>
  );
}
