use crate::arbitration::{EndReason, Event, MissionType, Parser as ArbitrationParser, Run};
use rusqlite::{params, Connection, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct QuantityChange {
    pub id: i64,
    pub unique_name: String,
    pub item_name: String,
    pub old_qty: i64,
    pub new_qty: i64,
    pub delta: i64,
    pub timestamp: i64,
    /// Rank of the mod/arcane that changed (None for regular items).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank: Option<u8>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Trade {
    pub id: i64,
    /// Survives export and import; `id` is the local rowid.
    pub uid: String,
    pub timestamp: String,      // ISO-8601
    pub with_player: String,
    pub direction: String,      // "sold" | "bought" | "traded-out" | "traded-in"
    pub item_name: String,
    pub item_url: String,       // WFM slug (for price lookup), may be empty
    pub quantity: i64,
    pub platinum: i64,
    pub source: String,         // "wfm" | "ingame" | "manual"
    pub notes: String,
    pub session_id: String,     // groups items from the same trade session
    pub trade_type: String,     // "sale" | "purchase" | "trade" | "" (legacy)
}

#[tracing::instrument(level = "info", skip_all)]
pub fn init_db(db_path: &PathBuf) -> Result<Connection> {
    let conn = Connection::open(db_path)?;
    conn.execute_batch("PRAGMA journal_mode=WAL;")?;
    migrate(&conn)?;
    Ok(conn)
}

/// Derived from content, not random, so installs that shared a database before
/// the column existed still dedupe each other's imports. Identical rows differ
/// by insertion rank. The separator is char(31) because a field containing the
/// joiner would alias another row and fail the unique index mid-migration.
const BACKFILL_UIDS: &str = "
    UPDATE trades SET uid = (
        SELECT key FROM (
            SELECT id,
                   'v3' || char(31) || timestamp || char(31) || with_player
                        || char(31) || direction || char(31) || item_name
                        || char(31) || item_url || char(31) || quantity
                        || char(31) || platinum || char(31) || source
                        || char(31) || notes || char(31) || session_id
                        || char(31) || trade_type || char(31)
                        || row_number() OVER (
                               PARTITION BY timestamp, with_player, direction,
                                            item_name, item_url, quantity,
                                            platinum, source, notes,
                                            session_id, trade_type
                               ORDER BY id) AS key
            FROM trades) keyed
        WHERE keyed.id = trades.id)
    WHERE uid = '';";

/// Schema migrations keyed by version number.
/// To add a schema change in a future release: add an `if version < N` block
/// with the ALTER/CREATE SQL and bump `pragma_update` to N.
fn migrate(conn: &Connection) -> Result<()> {
    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;

    if version < 2 {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS quantity_changes (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                unique_name TEXT    NOT NULL,
                item_name   TEXT    NOT NULL,
                old_qty     INTEGER NOT NULL,
                new_qty     INTEGER NOT NULL,
                delta       INTEGER NOT NULL,
                timestamp   INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS trades (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp   TEXT    NOT NULL,
                with_player TEXT    NOT NULL DEFAULT '',
                direction   TEXT    NOT NULL DEFAULT 'sold',
                item_name   TEXT    NOT NULL,
                item_url    TEXT    NOT NULL DEFAULT '',
                quantity    INTEGER NOT NULL DEFAULT 1,
                platinum    INTEGER NOT NULL DEFAULT 0,
                source      TEXT    NOT NULL DEFAULT 'manual',
                notes       TEXT    NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS saved_rivens (
                id          TEXT    PRIMARY KEY,
                weapon      TEXT    NOT NULL,
                label       TEXT    NOT NULL,
                stats_json  TEXT    NOT NULL,
                verdict     TEXT    NOT NULL DEFAULT '',
                score       REAL    NOT NULL DEFAULT 0,
                saved_at    TEXT    NOT NULL
            );
            CREATE TABLE IF NOT EXISTS tracked_items (
                unique_name  TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                added_at     TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS item_snapshots (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                unique_name TEXT    NOT NULL,
                date        TEXT    NOT NULL,
                quantity    INTEGER NOT NULL,
                UNIQUE(unique_name, date)
            );",
        )?;
        conn.pragma_update(None, "user_version", 2)?;
    }

    if version < 3 {
        conn.execute_batch(
            "ALTER TABLE trades ADD COLUMN session_id TEXT NOT NULL DEFAULT '';
             ALTER TABLE trades ADD COLUMN trade_type TEXT NOT NULL DEFAULT '';"
        )?;
        conn.pragma_update(None, "user_version", 3)?;
    }

    // Upstream spends versions 4 and 5 on other steps, so a database it
    // created arrives past 4 without `uid` and this step checks for the
    // column. The column and its index commit together.
    let has_uid: bool = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('trades') WHERE name = 'uid'",
        [],
        |r| r.get::<_, i64>(0).map(|n| n > 0),
    )?;
    if !has_uid {
        conn.execute_batch(&format!(
            "BEGIN;
             ALTER TABLE trades ADD COLUMN uid TEXT NOT NULL DEFAULT '';
             {BACKFILL_UIDS}
             CREATE UNIQUE INDEX trades_uid ON trades(uid);
             PRAGMA user_version = {};
             COMMIT;",
            version.max(4)
        ))?;
    }

    // One transaction, so a failed index leaves no table behind at version 4.
    if version < 5 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS arbitration_runs (
                uid                TEXT    PRIMARY KEY,
                started_at         TEXT,
                run_start_sec      REAL    NOT NULL,
                run_end_sec        REAL,
                mission_name       TEXT    NOT NULL,
                node               TEXT    NOT NULL,
                sol_node           TEXT,
                mission_type       TEXT    NOT NULL,
                mission_type_raw   TEXT,
                end_reason         TEXT    NOT NULL,
                duration_sec       REAL    NOT NULL,
                rotations          INTEGER NOT NULL,
                waves              INTEGER NOT NULL,
                waves_per_rotation INTEGER NOT NULL,
                kills              INTEGER NOT NULL,
                drone_kills        INTEGER NOT NULL,
                host_telemetry     INTEGER NOT NULL,
                vitus_mean         REAL    NOT NULL,
                vitus_std          REAL    NOT NULL,
                vitus_per_minute   REAL    NOT NULL
            );
            CREATE INDEX IF NOT EXISTS arbitration_runs_started
                ON arbitration_runs(started_at);",
        )?;
        tx.pragma_update(None, "user_version", 5)?;
        tx.commit()?;
    }

    // A deleted run keeps its row: startup backfill re-reads the same log and
    // would otherwise insert it again. The column check keeps this step
    // re-runnable after a downgrade, as the CREATE IF NOT EXISTS above is.
    if version < 6 {
        let has_deleted: bool = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('arbitration_runs') WHERE name = 'deleted'",
            [],
            |r| r.get::<_, i64>(0).map(|n| n > 0),
        )?;
        if !has_deleted {
            conn.execute_batch(
                "ALTER TABLE arbitration_runs ADD COLUMN deleted INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        conn.pragma_update(None, "user_version", 6)?;
    }

    // Guarded like `deleted`: a database that came from upstream already has
    // the column at user_version 4.
    if version < 7 {
        let has_rank: bool = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('quantity_changes') WHERE name = 'rank'",
            [],
            |r| r.get::<_, i64>(0).map(|n| n > 0),
        )?;
        if !has_rank {
            conn.execute_batch("ALTER TABLE quantity_changes ADD COLUMN rank INTEGER;")?;
        }
        conn.pragma_update(None, "user_version", 7)?;
    }

    // An older build inserts '' for uid; repair after a downgrade and upgrade.
    conn.execute_batch(BACKFILL_UIDS)?;

    // Prune entries older than 7 days so the log doesn't grow unbounded.
    conn.execute_batch(
        "DELETE FROM quantity_changes WHERE timestamp < unixepoch('now', '-7 days');"
    )?;

    Ok(())
}

// ── Tracked items / daily snapshots ──────────────────────────────────────────

#[derive(Debug, serde::Serialize, serde::Deserialize, Clone, PartialEq)]
pub struct TrackedItem {
    pub unique_name:  String,
    pub display_name: String,
    pub added_at:     String,
}

#[derive(Debug, serde::Serialize, serde::Deserialize, Clone)]
pub struct SnapshotPoint {
    pub date:     String,
    pub quantity: i64,
    pub change:   i64,
}

pub fn add_tracked_item(conn: &Connection, unique_name: &str, display_name: &str) -> Result<()> {
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    conn.execute(
        "INSERT OR IGNORE INTO tracked_items (unique_name, display_name, added_at)
         VALUES (?1, ?2, ?3)",
        params![unique_name, display_name, now],
    )?;
    Ok(())
}

pub fn remove_tracked_item(conn: &Connection, unique_name: &str) -> Result<()> {
    conn.execute("DELETE FROM tracked_items  WHERE unique_name = ?1", params![unique_name])?;
    conn.execute("DELETE FROM item_snapshots WHERE unique_name = ?1", params![unique_name])?;
    Ok(())
}

pub fn get_tracked_items(conn: &Connection) -> Result<Vec<TrackedItem>> {
    let mut stmt = conn.prepare(
        "SELECT unique_name, display_name, added_at FROM tracked_items ORDER BY display_name",
    )?;
    let rows = stmt.query_map([], |row| Ok(TrackedItem {
        unique_name:  row.get(0)?,
        display_name: row.get(1)?,
        added_at:     row.get(2)?,
    }))?.filter_map(|r| r.ok()).collect();
    Ok(rows)
}

/// Record quantity for a tracked item on a given date.
/// INSERT OR IGNORE — the first scan of each day wins (stable historical record).
pub fn record_snapshot(conn: &Connection, unique_name: &str, date: &str, quantity: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO item_snapshots (unique_name, date, quantity) VALUES (?1, ?2, ?3)",
        params![unique_name, date, quantity],
    )?;
    Ok(())
}

pub fn get_snapshots(conn: &Connection, unique_name: &str, days: Option<u32>) -> Result<Vec<SnapshotPoint>> {
    let raw: Vec<(String, i64)> = match days {
        Some(d) => {
            let cutoff = format!("-{} days", d);
            let mut stmt = conn.prepare(
                "SELECT date, quantity FROM item_snapshots
                 WHERE unique_name = ?1 AND date >= date('now', ?2)
                 ORDER BY date ASC",
            )?;
            let rows: Vec<(String, i64)> = stmt
                .query_map(params![unique_name, cutoff], |r| Ok((r.get(0)?, r.get(1)?)))?
                .filter_map(|r| r.ok())
                .collect();
            rows
        }
        None => {
            let mut stmt = conn.prepare(
                "SELECT date, quantity FROM item_snapshots
                 WHERE unique_name = ?1 ORDER BY date ASC",
            )?;
            let rows: Vec<(String, i64)> = stmt
                .query_map(params![unique_name], |r| Ok((r.get(0)?, r.get(1)?)))?
                .filter_map(|r| r.ok())
                .collect();
            rows
        }
    };

    Ok(raw.iter().enumerate().map(|(i, (date, qty))| {
        let change = if i == 0 { 0 } else { qty - raw[i - 1].1 };
        SnapshotPoint { date: date.clone(), quantity: *qty, change }
    }).collect())
}

// ── Saved rivens ──────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SavedRiven {
    pub id: String,
    pub weapon: String,
    pub label: String,
    pub stats_json: String,   // JSON array of {name, value, positive}
    pub verdict: String,
    pub score: f64,
    pub saved_at: String,
}

pub fn save_riven(conn: &Connection, riven: &SavedRiven) -> Result<()> {
    conn.execute(
        "INSERT INTO saved_rivens (id, weapon, label, stats_json, verdict, score, saved_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![riven.id, riven.weapon, riven.label, riven.stats_json,
                riven.verdict, riven.score, riven.saved_at],
    )?;
    Ok(())
}

pub fn get_saved_rivens(conn: &Connection) -> Result<Vec<SavedRiven>> {
    let mut stmt = conn.prepare(
        "SELECT id, weapon, label, stats_json, verdict, score, saved_at
         FROM saved_rivens ORDER BY saved_at DESC LIMIT 50",
    )?;
    let rows = stmt.query_map([], |row| Ok(SavedRiven {
        id: row.get(0)?, weapon: row.get(1)?, label: row.get(2)?,
        stats_json: row.get(3)?, verdict: row.get(4)?,
        score: row.get(5)?, saved_at: row.get(6)?,
    }))?.filter_map(|r| r.ok()).collect();
    Ok(rows)
}

pub fn delete_saved_riven(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("DELETE FROM saved_rivens WHERE id = ?1", params![id])?;
    Ok(())
}

pub fn rename_saved_riven(conn: &Connection, id: &str, label: &str) -> Result<()> {
    conn.execute("UPDATE saved_rivens SET label = ?1 WHERE id = ?2", params![label, id])?;
    Ok(())
}

pub fn count_saved_rivens(conn: &Connection) -> Result<i64> {
    conn.query_row("SELECT COUNT(*) FROM saved_rivens", [], |r| r.get(0))
}

/// `trade.uid` is ignored; a foreign uid only enters via `import_document`.
pub fn add_trade(conn: &Connection, trade: &Trade) -> Result<i64> {
    conn.execute(
        // `randomblob(16)` has a v4 UUID's randomness without a crate for it.
        "INSERT INTO trades (uid, timestamp, with_player, direction, item_name, item_url, quantity, platinum, source, notes, session_id, trade_type)
         VALUES (lower(hex(randomblob(16))), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            trade.timestamp, trade.with_player, trade.direction,
            trade.item_name, trade.item_url, trade.quantity,
            trade.platinum, trade.source, trade.notes,
            trade.session_id, trade.trade_type,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn get_trades(conn: &Connection) -> Result<Vec<Trade>> {
    let mut stmt = conn.prepare(
        "SELECT id, uid, timestamp, with_player, direction, item_name, item_url,
                quantity, platinum, source, notes, session_id, trade_type
         FROM trades ORDER BY timestamp DESC, id DESC",
    )?;
    let rows = stmt.query_map([], |row| Ok(Trade {
        id: row.get(0)?,
        uid: row.get(1)?,
        timestamp: row.get(2)?,
        with_player: row.get(3)?,
        direction: row.get(4)?,
        item_name: row.get(5)?,
        item_url: row.get(6)?,
        quantity: row.get(7)?,
        platinum: row.get(8)?,
        source: row.get(9)?,
        notes: row.get(10)?,
        session_id: row.get(11)?,
        trade_type: row.get(12)?,
    }))?.filter_map(|r| r.ok()).collect();
    Ok(rows)
}

pub fn update_trade_platinum(conn: &Connection, id: i64, platinum: i64) -> Result<()> {
    conn.execute("UPDATE trades SET platinum = ?1 WHERE id = ?2", params![platinum, id])?;
    Ok(())
}

pub fn add_quantity_change(
    conn: &Connection,
    unique_name: &str,
    item_name: &str,
    old_qty: i64,
    new_qty: i64,
    rank: Option<u8>,
) -> Result<()> {
    let ts = chrono::Utc::now().timestamp();
    conn.execute(
        "INSERT INTO quantity_changes (unique_name, item_name, old_qty, new_qty, delta, timestamp, rank)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![unique_name, item_name, old_qty, new_qty, new_qty - old_qty, ts, rank],
    )?;
    Ok(())
}

pub fn get_quantity_changes(conn: &Connection, limit: i64) -> Result<Vec<QuantityChange>> {
    let mut stmt = conn.prepare(
        "SELECT id, unique_name, item_name, old_qty, new_qty, delta, timestamp, rank
         FROM quantity_changes
         ORDER BY id DESC
         LIMIT ?1",
    )?;
    let rows = stmt
        .query_map([limit], |row| {
            Ok(QuantityChange {
                id: row.get(0)?,
                unique_name: row.get(1)?,
                item_name: row.get(2)?,
                old_qty: row.get(3)?,
                new_qty: row.get(4)?,
                delta: row.get(5)?,
                timestamp: row.get(6)?,
                rank: row.get(7)?,
            })
        })?
        .filter_map(|r| r.ok())
        .collect();
    Ok(rows)
}

// ── Arbitration runs ──────────────────────────────────────────────────────────
//
// Runs arrive from two directions — the tail of a live log and a backfill pass
// over the whole file at startup — and both go through `ArbitrationRecorder`,
// so there is one parser and one insert. Re-reading a log the database has
// already seen must add nothing, which is what `uid` buys.

/// Identity of a run, from the two things a log fixes about it: when it began
/// and where. Wall clock comes from the log's boot-time header; without one,
/// game time since launch stands in.
///
/// ponytail: two runs on the same node at the same game-time offset in a log
/// with no boot header collide and the second is dropped. Store a per-launch
/// discriminator if a header-less log ever shows up in practice.
fn run_uid(run: &Run) -> String {
    let when = match run.started_at {
        Some(t) => stored_timestamp(t),
        None => format!("t{:.3}", run.run_start_sec),
    };
    format!("{when}\u{1f}{}", run.node)
}

/// Date ranges are compared as text in SQL, so every timestamp that reaches
/// the column has to be written the same way: UTC, milliseconds, `Z`. Chrono's
/// plain `to_rfc3339` writes `+00:00`, which sorts *below* the `Z` form that
/// every other tool produces, and a bound in one form silently excludes rows
/// stored in the other.
fn stored_timestamp(t: chrono::DateTime<chrono::Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Returns false when the database already had this run.
pub fn store_arbitration_run(conn: &Connection, run: &Run) -> Result<bool> {
    let changed = conn.execute(
        "INSERT OR IGNORE INTO arbitration_runs (
             uid, started_at, run_start_sec, run_end_sec, mission_name, node,
             sol_node, mission_type, mission_type_raw, end_reason, duration_sec,
             rotations, waves, waves_per_rotation, kills, drone_kills,
             host_telemetry, vitus_mean, vitus_std, vitus_per_minute)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                 ?15, ?16, ?17, ?18, ?19, ?20)",
        params![
            run_uid(run),
            run.started_at.map(stored_timestamp),
            run.run_start_sec,
            run.run_end_sec,
            run.mission_name,
            run.node,
            run.sol_node,
            run.mission_type.as_str(),
            run.mission_type_raw,
            run.end_reason.as_str(),
            run.duration_sec,
            run.rotations,
            run.waves,
            run.waves_per_rotation,
            run.kills,
            run.drone_kills,
            run.host_telemetry,
            run.vitus.mean,
            run.vitus.std,
            run.vitus.per_minute,
        ],
    )?;
    Ok(changed > 0)
}

#[derive(Debug, Clone, Serialize)]
pub struct RunRecord {
    pub uid: String,
    pub started_at: Option<String>,
    pub node: String,
    /// Looked up from the run's star chart node rather than stored: the
    /// rating is a view of the node, and a run recorded before the rating
    /// existed still shows today's.
    pub tier: Option<&'static str>,
    pub mission_type: &'static str,
    pub end_reason: &'static str,
    pub duration_sec: f64,
    pub rotations: u32,
    pub waves: u32,
    pub kills: u32,
    pub drone_kills: u32,
    pub host_telemetry: bool,
    pub vitus_mean: f64,
    pub vitus_per_minute: f64,
}

/// Newest first. Filtering happens in the view: the whole history is small,
/// and the filters change far more often than the data.
///
/// The key is read back from the row rather than re-derived, so a delete
/// names exactly what was stored even if the derivation changes.
pub fn list_arbitration_runs(conn: &Connection) -> Result<Vec<RunRecord>> {
    let mut stmt = conn.prepare(
        "SELECT uid, started_at, node, mission_type, end_reason, duration_sec,
                rotations, waves, kills, drone_kills, vitus_mean, vitus_per_minute,
                sol_node, host_telemetry
         FROM arbitration_runs
         WHERE deleted = 0
         ORDER BY started_at DESC, run_start_sec DESC",
    )?;
    let rows = stmt
        .query_map([], |row| {
            let mission_type: String = row.get(3)?;
            let end_reason: String = row.get(4)?;
            Ok(RunRecord {
                uid: row.get(0)?,
                started_at: row.get(1)?,
                node: row.get(2)?,
                tier: row.get::<_, Option<String>>(12)?.as_deref().and_then(crate::arbitrations::tier),
                mission_type: MissionType::from_stored(&mission_type).as_str(),
                end_reason: EndReason::from_stored(&end_reason).as_str(),
                duration_sec: row.get(5)?,
                rotations: row.get(6)?,
                waves: row.get(7)?,
                kills: row.get(8)?,
                drone_kills: row.get(9)?,
                host_telemetry: row.get(13)?,
                vitus_mean: row.get(10)?,
                vitus_per_minute: row.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn delete_arbitration_run(conn: &Connection, uid: &str) -> Result<bool> {
    let changed = conn.execute("UPDATE arbitration_runs SET deleted = 1 WHERE uid = ?1", params![uid])?;
    Ok(changed > 0)
}

/// Log text in, stored runs out, in two steps so that the database is only
/// locked for the writes: parsing a whole log at startup takes far longer than
/// the handful of inserts it produces, and every other query waits behind that
/// same lock.
///
/// Holds the parser across calls so a run split over several reads still ends
/// as one run.
#[derive(Default)]
pub struct ArbitrationRecorder {
    parser: ArbitrationParser,
    /// A read of the growing log ends wherever the game happened to flush, so
    /// the last line of a chunk is often half a line. It waits here for its
    /// other half rather than reaching the parser mangled.
    partial: String,
    /// Runs parsed but not yet written. The lines behind a run are consumed by
    /// the parser as they are read and cannot be replayed, so a run whose
    /// insert failed waits here for the next attempt instead of being lost.
    pending: std::collections::VecDeque<Run>,
}

/// Enough runs for a long session of failed writes. Past it the oldest go,
/// because a queue that grows for as long as the database is broken is a leak.
///
/// ponytail: the queue lives in memory, so a crash loses it either way, and
/// the oldest go first on the assumption that a newer run is the one worth
/// saving. Persist it if runs lost to a full disk turn out to matter.
const MAX_PENDING_RUNS: usize = 256;

impl ArbitrationRecorder {
    /// A replaced log belongs to a new launch, but queued writes still belong
    /// to history and must survive the parser reset.
    pub fn restart(&mut self) {
        self.parser = ArbitrationParser::new();
        self.partial.clear();
    }

    /// Reads runs out of the text. A run still in progress is not parsed out:
    /// it has no end and no final counts yet.
    ///
    /// TODO: a log that stops mid-run because the game crashed looks identical
    /// to one whose run is still going, so that last run is never recorded.
    /// Recovering it needs a signal that the log is finished with.
    pub fn parse(&mut self, chunk: String) -> Vec<Run> {
        // Taking the text whole rather than copying it in matters at startup,
        // where the chunk is the entire log.
        if self.partial.is_empty() {
            self.partial = chunk;
        } else {
            self.partial.push_str(&chunk);
        }
        let Some(last_newline) = self.partial.rfind('\n') else {
            return Vec::new();
        };
        let half_line = self.partial.split_off(last_newline + 1);
        let complete = std::mem::replace(&mut self.partial, half_line);

        let mut ended = Vec::new();
        for line in complete.lines() {
            for event in self.parser.feed_line(line) {
                if let Event::RunEnded(run) = event {
                    if self.pending.len() == MAX_PENDING_RUNS {
                        self.pending.pop_front();
                        tracing::warn!(
                            queued = MAX_PENDING_RUNS,
                            "arbitration run queue is full; dropping the oldest run"
                        );
                    }
                    self.pending.push_back((*run).clone());
                    ended.push(*run);
                }
            }
        }
        ended
    }

    /// Lets the caller skip the shared database lock on the many reads that
    /// end no run.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Writes what `parse` found, and returns how many rows that added. A run
    /// stays queued until its insert succeeds, so a database that is busy or
    /// full delays runs rather than dropping them.
    ///
    /// One transaction for the batch, because a startup backfill's runs would
    /// otherwise cost a disk sync each. The queue is cleared only once the
    /// commit lands: a failure rolls the whole batch back, and the runs behind
    /// it have to still be there for the next attempt.
    pub fn store(&mut self, conn: &Connection) -> Result<usize> {
        if self.pending.is_empty() {
            return Ok(0);
        }
        let tx = conn.unchecked_transaction()?;
        let mut stored = 0;
        for run in &self.pending {
            if store_arbitration_run(&tx, run)? {
                stored += 1;
            }
        }
        tx.commit()?;
        self.pending.clear();
        Ok(stored)
    }
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct RunSummary {
    pub node: String,
    pub mission_type: &'static str,
    pub duration_sec: f64,
    pub rotations: u32,
    pub waves: u32,
    pub kills: u32,
    pub drone_kills: u32,
    pub host_telemetry: bool,
    pub vitus_mean: f64,
    pub vitus_per_minute: f64,
}

/// Which run, if any, the post-run overlay shows for the runs a read just
/// ended. Only the newest is the one the player just left, and if that one
/// was aborted an older completed run must not stand in for it.
///
/// `live` is false for text that may be old, such as the startup backfill: a
/// run that ended hours ago must not put a summary over the game now.
pub fn live_run_summary(ended: &[Run], live: bool, enabled: bool) -> Option<RunSummary> {
    if !(live && enabled) {
        return None;
    }
    ended.last().and_then(post_run_summary)
}

/// `None` unless the run ended normally: an abort, or a new mission cutting
/// the old one off, has nothing worth putting over the game.
pub fn post_run_summary(run: &Run) -> Option<RunSummary> {
    if run.end_reason != EndReason::MissionEnd {
        return None;
    }
    Some(RunSummary {
        node: run.node.clone(),
        mission_type: run.mission_type.as_str(),
        duration_sec: run.duration_sec,
        rotations: run.rotations,
        waves: run.waves,
        kills: run.kills,
        drone_kills: run.drone_kills,
        host_telemetry: run.host_telemetry,
        vitus_mean: run.vitus.mean,
        vitus_per_minute: run.vitus.per_minute,
    })
}

// ── Stats export / import ─────────────────────────────────────────────────────

/// Written into every export so a file from some other tool is rejected before
/// it can be interpreted as trade history.
pub const EXPORT_FORMAT: &str = "frameforge-stats";

/// Bump only for a change older builds cannot read; import refuses anything
/// other than the version it was built for.
pub const EXPORT_VERSION: u32 = 2;

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct SnapshotRow {
    pub unique_name: String,
    pub date:        String,
    pub quantity:    i64,
}

/// One `arbitration_runs` row as stored, `uid` included, so an import lands
/// the row under the identity the recorder would have given it and a later
/// backfill of the same log adds nothing.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct ArbitrationRunRow {
    pub uid:                String,
    pub started_at:         Option<String>,
    pub run_start_sec:      f64,
    pub run_end_sec:        Option<f64>,
    pub mission_name:       String,
    pub node:               String,
    pub sol_node:           Option<String>,
    pub mission_type:       String,
    pub mission_type_raw:   Option<String>,
    pub end_reason:         String,
    pub duration_sec:       f64,
    pub rotations:          u32,
    pub waves:              u32,
    pub waves_per_rotation: u32,
    pub kills:              u32,
    pub drone_kills:        u32,
    pub host_telemetry:     bool,
    pub vitus_mean:         f64,
    pub vitus_std:          f64,
    pub vitus_per_minute:   f64,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct ExportDocument {
    pub format:         String,
    pub version:        u32,
    pub trades:         Vec<Trade>,
    pub item_snapshots: Vec<SnapshotRow>,
    pub tracked_items:  Vec<TrackedItem>,
    /// Absent from files written before runs were exported, and skipped by
    /// builds that predate it, so the version stays at 2.
    #[serde(default)]
    pub arbitration_runs: Vec<ArbitrationRunRow>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
pub struct ImportCounts {
    pub trades_added:      usize,
    pub trades_skipped:    usize,
    pub snapshots_added:   usize,
    pub snapshots_skipped: usize,
    pub tracked_added:     usize,
    pub tracked_skipped:   usize,
    pub runs_added:        usize,
    pub runs_skipped:      usize,
}

pub fn export_document(conn: &Connection) -> Result<ExportDocument> {
    // Sorted and with rowids cleared so a re-export matches its source.
    let mut trades = get_trades(conn)?;
    trades.sort_by(|a, b| a.uid.cmp(&b.uid));
    for t in &mut trades { t.id = 0 }

    let mut stmt = conn.prepare(
        "SELECT unique_name, date, quantity FROM item_snapshots ORDER BY unique_name, date",
    )?;
    let item_snapshots = stmt.query_map([], |row| Ok(SnapshotRow {
        unique_name: row.get(0)?,
        date:        row.get(1)?,
        quantity:    row.get(2)?,
    }))?.collect::<Result<Vec<_>>>()?;

    let mut tracked_items = get_tracked_items(conn)?;
    tracked_items.sort_by(|a, b| a.unique_name.cmp(&b.unique_name));

    // The export format has no deleted flag, so a deleted run in the file
    // would come back live on import.
    let mut stmt = conn.prepare(
        "SELECT uid, started_at, run_start_sec, run_end_sec, mission_name, node,
                sol_node, mission_type, mission_type_raw, end_reason, duration_sec,
                rotations, waves, waves_per_rotation, kills, drone_kills,
                host_telemetry, vitus_mean, vitus_std, vitus_per_minute
         FROM arbitration_runs WHERE deleted = 0 ORDER BY uid",
    )?;
    let arbitration_runs = stmt.query_map([], |row| Ok(ArbitrationRunRow {
        uid:                row.get(0)?,
        started_at:         row.get(1)?,
        run_start_sec:      row.get(2)?,
        run_end_sec:        row.get(3)?,
        mission_name:       row.get(4)?,
        node:               row.get(5)?,
        sol_node:           row.get(6)?,
        mission_type:       row.get(7)?,
        mission_type_raw:   row.get(8)?,
        end_reason:         row.get(9)?,
        duration_sec:       row.get(10)?,
        rotations:          row.get(11)?,
        waves:              row.get(12)?,
        waves_per_rotation: row.get(13)?,
        kills:              row.get(14)?,
        drone_kills:        row.get(15)?,
        host_telemetry:     row.get(16)?,
        vitus_mean:         row.get(17)?,
        vitus_std:          row.get(18)?,
        vitus_per_minute:   row.get(19)?,
    }))?.collect::<Result<Vec<_>>>()?;

    Ok(ExportDocument {
        format: EXPORT_FORMAT.to_string(),
        version: EXPORT_VERSION,
        trades,
        item_snapshots,
        tracked_items,
        arbitration_runs,
    })
}

/// The header is checked ahead of the body so a version mismatch says so
/// rather than surfacing as a missing-field error.
pub fn parse_export(json: &str) -> std::result::Result<ExportDocument, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("Not valid JSON: {e}"))?;

    match value.get("format").and_then(|v| v.as_str()) {
        Some(EXPORT_FORMAT) => {}
        Some(other) => return Err(format!("Not a FrameForge export (format: {other})")),
        None => return Err("Not a FrameForge export (no format marker)".into()),
    }
    match value.get("version").and_then(|v| v.as_u64()) {
        Some(v) if v as u32 == EXPORT_VERSION => {}
        Some(v) => return Err(format!(
            "Export version {v} cannot be read by this build (expected {EXPORT_VERSION})"
        )),
        None => return Err("Export is missing its version".into()),
    }

    let doc: ExportDocument =
        serde_json::from_value(value).map_err(|e| format!("Export is malformed: {e}"))?;
    // One blank uid would land and make every later one read as present.
    if doc.trades.iter().any(|t| t.uid.is_empty()) {
        return Err("Export is malformed: a trade has no uid".into());
    }
    if doc.arbitration_runs.iter().any(|r| r.uid.is_empty()) {
        return Err("Export is malformed: an arbitration run has no uid".into());
    }
    Ok(doc)
}

/// Existing rows win on every conflict and nothing is removed, so importing an
/// older backup cannot lose newer history. One transaction covers all four
/// sections: a failure part-way leaves the database as it was.
pub fn import_document(conn: &mut Connection, doc: &ExportDocument) -> Result<ImportCounts> {
    let tx = conn.transaction()?;
    let mut counts = ImportCounts::default();

    for trade in &doc.trades {
        let added = tx.execute(
            "INSERT OR IGNORE INTO trades
             (uid, timestamp, with_player, direction, item_name, item_url,
              quantity, platinum, source, notes, session_id, trade_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                trade.uid, trade.timestamp, trade.with_player, trade.direction,
                trade.item_name, trade.item_url, trade.quantity, trade.platinum,
                trade.source, trade.notes, trade.session_id, trade.trade_type,
            ],
        )?;
        if added == 1 { counts.trades_added += 1 } else { counts.trades_skipped += 1 }
    }

    for snap in &doc.item_snapshots {
        let added = tx.execute(
            "INSERT OR IGNORE INTO item_snapshots (unique_name, date, quantity)
             VALUES (?1, ?2, ?3)",
            params![snap.unique_name, snap.date, snap.quantity],
        )?;
        if added == 1 { counts.snapshots_added += 1 } else { counts.snapshots_skipped += 1 }
    }

    for item in &doc.tracked_items {
        let added = tx.execute(
            "INSERT OR IGNORE INTO tracked_items (unique_name, display_name, added_at)
             VALUES (?1, ?2, ?3)",
            params![item.unique_name, item.display_name, item.added_at],
        )?;
        if added == 1 { counts.tracked_added += 1 } else { counts.tracked_skipped += 1 }
    }

    for run in &doc.arbitration_runs {
        let added = tx.execute(
            "INSERT OR IGNORE INTO arbitration_runs (
                 uid, started_at, run_start_sec, run_end_sec, mission_name, node,
                 sol_node, mission_type, mission_type_raw, end_reason, duration_sec,
                 rotations, waves, waves_per_rotation, kills, drone_kills,
                 host_telemetry, vitus_mean, vitus_std, vitus_per_minute)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                     ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            params![
                run.uid, run.started_at, run.run_start_sec, run.run_end_sec,
                run.mission_name, run.node, run.sol_node, run.mission_type,
                run.mission_type_raw, run.end_reason, run.duration_sec,
                run.rotations, run.waves, run.waves_per_rotation, run.kills,
                run.drone_kills, run.host_telemetry, run.vitus_mean,
                run.vitus_std, run.vitus_per_minute,
            ],
        )?;
        if added == 1 { counts.runs_added += 1 } else { counts.runs_skipped += 1 }
    }

    tx.commit()?;
    Ok(counts)
}

/// A database of a test's own, wiped before it is opened. WAL leaves sidecars,
/// and a stale one carries a previous run's rows into this one.
#[cfg(test)]
fn db(name: &str) -> Connection {
    let dir = std::env::temp_dir().join(format!("frameforge-tests-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir is always writable");
    let path = dir.join(format!("{name}.sqlite"));
    for suffix in ["sqlite", "sqlite-wal", "sqlite-shm"] {
        let _ = std::fs::remove_file(path.with_extension(suffix));
    }
    init_db(&path).expect("a fresh database always initialises")
}

#[cfg(test)]
mod arbitration_storage_tests {
    use super::*;

    const DEFENSE: &str = include_str!("../tests/fixtures/arbitration/stoefler-defense.txt");
    const SURVIVAL: &str = include_str!("../tests/fixtures/arbitration/mot-survival.txt");
    const ABORT: &str = include_str!("../tests/fixtures/arbitration/oestrus-abort.txt");

    /// Splits the log into chunks that mostly end mid-line, the way a read of
    /// a file the game is still writing does.
    fn watch(conn: &Connection, log: &str, chunk_len: usize) -> usize {
        let mut recorder = ArbitrationRecorder::default();
        let bytes = log.as_bytes();
        let mut stored = 0;
        let mut at = 0;
        while at < bytes.len() {
            let mut end = (at + chunk_len).min(bytes.len());
            while !log.is_char_boundary(end) {
                end += 1;
            }
            recorder.parse(log[at..end].to_string());
            stored += recorder.store(conn).expect("recording succeeds");
            at = end;
        }
        stored
    }

    fn stored(conn: &Connection) -> Vec<Run> {
        let mut stmt = conn
            .prepare(
                "SELECT started_at, run_start_sec, run_end_sec, mission_name, node,
                        sol_node, mission_type, mission_type_raw, end_reason,
                        duration_sec, rotations, waves, waves_per_rotation, kills,
                        drone_kills, host_telemetry, vitus_mean, vitus_std,
                        vitus_per_minute
                 FROM arbitration_runs
                 WHERE deleted = 0
                 ORDER BY started_at, run_start_sec",
            )
            .expect("statement compiles");
        stmt.query_map([], |row| {
            let started_at: Option<String> = row.get(0)?;
            let mission_type: String = row.get(6)?;
            let end_reason: String = row.get(8)?;
            Ok(Run {
                started_at: started_at
                    .and_then(|t| chrono::DateTime::parse_from_rfc3339(&t).ok())
                    .map(|t| t.with_timezone(&chrono::Utc)),
                run_start_sec: row.get(1)?,
                run_end_sec: row.get(2)?,
                mission_name: row.get(3)?,
                node: row.get(4)?,
                sol_node: row.get(5)?,
                mission_type: MissionType::from_stored(&mission_type),
                mission_type_raw: row.get(7)?,
                end_reason: EndReason::from_stored(&end_reason),
                duration_sec: row.get(9)?,
                rotations: row.get(10)?,
                waves: row.get(11)?,
                waves_per_rotation: row.get(12)?,
                kills: row.get(13)?,
                host_telemetry: row.get(15)?,
                drone_kills: row.get(14)?,
                vitus: crate::arbitration::Vitus { mean: row.get(16)?, std: row.get(17)?, per_minute: row.get(18)? },
            })
        })
        .expect("query runs")
        .collect::<Result<Vec<_>>>()
        .expect("rows decode")
    }

    #[test]
    fn a_run_watched_in_chunks_is_stored_as_one_run() {
        let conn = db("live");
        assert_eq!(watch(&conn, DEFENSE, 97), 1);

        let runs = stored(&conn);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].node, "Stöfler (Lua)");
        assert_eq!(runs[0].end_reason, crate::arbitration::EndReason::MissionEnd);
        assert_eq!(
            runs[0].mission_type,
            crate::arbitration::MissionType::Defense
        );
    }

    #[test]
    fn parse_hands_back_the_runs_that_ended_in_the_chunk() {
        let mut recorder = ArbitrationRecorder::default();
        let ended = recorder.parse(DEFENSE.to_string());
        assert_eq!(ended.len(), 1);
        let summary = post_run_summary(&ended[0]).expect("a completed run has a summary");
        assert_eq!(summary.node, "Stöfler (Lua)");
        assert_eq!(summary.mission_type, "defense");
        assert!(summary.waves > 0);
        assert!(summary.duration_sec > 0.0);

        assert!(recorder.parse(String::new()).is_empty());
    }

    #[test]
    fn only_a_normally_ended_run_has_a_summary() {
        let mut recorder = ArbitrationRecorder::default();
        let ended = recorder.parse(ABORT.to_string());
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].end_reason, EndReason::Aborted);
        assert!(post_run_summary(&ended[0]).is_none());

        let mut cut_off = completed_run();
        cut_off.end_reason = EndReason::NewMission;
        assert!(post_run_summary(&cut_off).is_none());
    }

    fn completed_run() -> Run {
        let mut recorder = ArbitrationRecorder::default();
        recorder.parse(DEFENSE.to_string()).remove(0)
    }

    fn aborted_run() -> Run {
        let mut recorder = ArbitrationRecorder::default();
        recorder.parse(ABORT.to_string()).remove(0)
    }

    #[test]
    fn the_overlay_fires_for_a_live_completed_run_only_when_enabled() {
        let ended = [completed_run()];
        assert!(live_run_summary(&ended, true, true).is_some());
        assert!(live_run_summary(&ended, false, true).is_none(), "backfill");
        assert!(live_run_summary(&ended, true, false).is_none(), "toggle off");
        assert!(live_run_summary(&[], true, true).is_none());
    }

    #[test]
    fn the_newest_run_decides_whether_the_overlay_fires() {
        assert!(live_run_summary(&[completed_run(), aborted_run()], true, true).is_none());
        assert!(live_run_summary(&[aborted_run(), completed_run()], true, true).is_some());
    }

    #[test]
    fn an_aborted_run_is_stored_too() {
        let conn = db("abort");
        assert_eq!(watch(&conn, ABORT, 4096), 1);
        assert_eq!(stored(&conn)[0].end_reason, crate::arbitration::EndReason::Aborted);
    }

    /// Restarts and the startup backfill both re-read log text the database
    /// has already seen.
    #[test]
    fn processing_the_same_log_twice_stores_nothing_the_second_time() {
        let conn = db("idempotent");
        assert_eq!(watch(&conn, DEFENSE, 4096), 1);
        assert_eq!(watch(&conn, DEFENSE, 4096), 0);
        assert_eq!(stored(&conn).len(), 1);
    }

    #[test]
    fn a_run_still_in_progress_is_not_stored_until_it_ends() {
        let conn = db("in-progress");
        let cut = DEFENSE.len() / 2;
        let head = &DEFENSE[..DEFENSE[..cut].rfind('\n').expect("the fixture has lines") + 1];

        let mut recorder = ArbitrationRecorder::default();
        recorder.parse(head.to_string());
        assert_eq!(recorder.store(&conn).expect("recording succeeds"), 0);
        assert!(stored(&conn).is_empty());

        recorder.parse(DEFENSE[head.len()..].to_string());
        assert_eq!(recorder.store(&conn).expect("recording succeeds"), 1);
        assert_eq!(stored(&conn).len(), 1);
    }

    #[test]
    fn a_listed_run_carries_the_tier_of_the_node_it_ran_on() {
        let conn = db("run-tier");
        watch(&conn, DEFENSE, 4096);
        let listed = list_arbitration_runs(&conn).expect("read succeeds");
        let run = listed.first().expect("the defense run is listed");
        assert_eq!(run.node, "Stöfler (Lua)");
        assert_eq!(run.tier, Some("D"));
    }

    #[test]
    fn a_listed_run_says_whether_its_drone_count_came_from_the_host() {
        let conn = db("run-telemetry");
        watch(&conn, DEFENSE, 4096);
        assert!(list_arbitration_runs(&conn).expect("read succeeds")[0].host_telemetry);
        conn.execute("UPDATE arbitration_runs SET host_telemetry = 0", []).expect("update succeeds");
        assert!(!list_arbitration_runs(&conn).expect("read succeeds")[0].host_telemetry);
    }

    #[test]
    fn a_deleted_run_is_gone_and_stays_gone_across_a_backfill() {
        let conn = db("delete");
        watch(&conn, DEFENSE, 4096);
        watch(&conn, SURVIVAL, 4096);
        let listed = list_arbitration_runs(&conn).expect("read succeeds");
        assert_eq!(listed.len(), 2);
        assert!(listed[0].started_at > listed[1].started_at, "newest first");

        let survival = listed.iter().find(|r| r.node == "Mot (Void)").expect("the survival run is listed");
        assert!(delete_arbitration_run(&conn, &survival.uid).expect("delete succeeds"));
        assert!(!delete_arbitration_run(&conn, "no such run").expect("a miss is not an error"));
        assert_eq!(stored(&conn).len(), 1);
        assert_eq!(list_arbitration_runs(&conn).expect("read succeeds").len(), 1);
        assert_eq!(stored(&conn)[0].node, "Stöfler (Lua)");

        assert_eq!(watch(&conn, SURVIVAL, 4096), 0);
        assert_eq!(stored(&conn).len(), 1);
    }

    /// The parser has already consumed the lines behind a queued run, so a
    /// write that fails has to leave the run recoverable rather than drop it.
    #[test]
    fn a_run_survives_a_failed_write_and_lands_on_the_next_attempt() {
        let conn = db("write-failure");
        conn.execute_batch("ALTER TABLE arbitration_runs RENAME TO arbitration_runs_hidden;")
            .expect("the table can be moved out of the way");

        let mut recorder = ArbitrationRecorder::default();
        recorder.parse(DEFENSE.to_string());
        assert!(recorder.store(&conn).is_err(), "the write must fail with no table");

        conn.execute_batch("ALTER TABLE arbitration_runs_hidden RENAME TO arbitration_runs;")
            .expect("the table can be put back");
        assert_eq!(
            recorder.store(&conn).expect("the retry succeeds"),
            1,
            "the run held on across the failure"
        );
        assert_eq!(stored(&conn).len(), 1);
    }

    /// Compares every field, so a column left out of the table fails here
    /// rather than reading back as a silent zero.
    #[test]
    fn a_stored_run_equals_the_run_the_parser_produced() {
        let whole = crate::arbitration::parse_log(DEFENSE.lines());
        for chunk_len in [1, 13, 512, 100_000] {
            let conn = db(&format!("boundary-{chunk_len}"));
            watch(&conn, DEFENSE, chunk_len);
            assert_eq!(stored(&conn), whole, "chunk length {chunk_len}");
        }
    }

    #[test]
    fn only_an_ended_unstored_run_is_pending() {
        let mut recorder = ArbitrationRecorder::default();
        assert!(!recorder.has_pending());
        recorder.parse(DEFENSE.to_string());
        assert!(recorder.has_pending());
        recorder.store(&db("has-pending")).expect("runs store");
        assert!(!recorder.has_pending());
    }

    #[test]
    fn pending_writes_survive_log_replacement() {
        let conn = db("replacement-retry");
        let mut recorder = ArbitrationRecorder::default();
        recorder.parse(DEFENSE.to_string());
        conn.execute_batch("ALTER TABLE arbitration_runs RENAME TO arbitration_runs_hidden;")
            .expect("table hides");
        assert!(recorder.store(&conn).is_err());
        recorder.parse("100.000 Script [Info]: ThemedSquadOverlay.lua: Mission name: Arbitration: Casta (Ceres)\npartial".into());
        recorder.restart();
        assert!(recorder.parse(String::new()).is_empty());
        assert_eq!(recorder.parse(SURVIVAL.to_string()).len(), 1);
        conn.execute_batch("ALTER TABLE arbitration_runs_hidden RENAME TO arbitration_runs;")
            .expect("table restores");
        assert_eq!(recorder.store(&conn).expect("queued runs retry"), 2);
        assert_eq!(stored(&conn).len(), 2);
    }

    #[test]
    fn fresh_schema_has_soft_deletion_and_started_index() {
        let conn = db("schema");
        let deleted: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('arbitration_runs') WHERE name = 'deleted' AND dflt_value = '0'",
            [], |r| r.get(0),
        ).expect("columns read");
        assert_eq!(deleted, 1);
        let indexes: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_index_list('arbitration_runs') WHERE name = 'arbitration_runs_started'",
            [], |r| r.get(0),
        ).expect("indexes read");
        assert_eq!(indexes, 1);
    }

    #[test]
    fn failed_v5_migration_rolls_back_schema_and_version() {
        let conn = db("migration-failure");
        conn.execute_batch(
            "DROP TABLE arbitration_runs;
             CREATE TABLE arbitration_runs_started (id INTEGER);
             PRAGMA user_version = 4;",
        )
        .expect("index-name conflict prepares");
        assert!(migrate(&conn).is_err());
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .expect("version reads"),
            4
        );
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'arbitration_runs'",
                [],
                |r| r.get(0),
            )
            .expect("schema reads");
        assert_eq!(tables, 0);
        conn.execute_batch("DROP TABLE arbitration_runs_started;")
            .expect("conflict removes");
        migrate(&conn).expect("migration retries");
        assert_eq!(watch(&conn, DEFENSE, 97), 1);
    }

    #[test]
    fn two_headerless_runs_on_one_node_at_one_offset_store_once() {
        let conn = db("uid-collision");
        let mut first = completed_run();
        first.started_at = None;
        first.run_start_sec = 100.0;
        let mut second = first.clone();
        second.run_end_sec = Some(200.0);

        assert!(store_arbitration_run(&conn, &first).expect("the first run stores"));
        assert!(
            !store_arbitration_run(&conn, &second).expect("a collision is not an error"),
            "the colliding run is dropped rather than stored twice"
        );
        assert_eq!(stored(&conn).len(), 1);
    }
}

#[cfg(test)]
mod export_import_tests {
    use super::*;

    fn trade(id: i64, item: &str) -> Trade {
        Trade {
            id,
            uid: String::new(),
            timestamp: format!("2026-01-{id:02}T00:00:00Z"),
            with_player: "Tenno".into(),
            direction: "sold".into(),
            item_name: item.into(),
            item_url: "".into(),
            quantity: 1,
            platinum: 20,
            source: "manual".into(),
            notes: "".into(),
            session_id: "".into(),
            trade_type: "sale".into(),
        }
    }

    const DEFENSE: &str = include_str!("../tests/fixtures/arbitration/stoefler-defense.txt");

    fn populate(conn: &Connection) {
        for run in crate::arbitration::parse_log(DEFENSE.lines()) {
            store_arbitration_run(conn, &run).expect("insert succeeds");
        }
        add_trade(conn, &trade(1, "Rhino Prime Systems")).expect("insert succeeds");
        add_trade(conn, &trade(2, "Soma Prime Barrel")).expect("insert succeeds");
        add_tracked_item(conn, "/Lotus/Types/Items/Ducats", "Ducats").expect("insert succeeds");
        record_snapshot(conn, "/Lotus/Types/Items/Ducats", "2026-01-01", 500).expect("insert succeeds");
        record_snapshot(conn, "/Lotus/Types/Items/Ducats", "2026-01-02", 620).expect("insert succeeds");
    }

    #[test]
    fn a_round_trip_through_a_fresh_database_reproduces_the_document() {
        let source = db("roundtrip-source");
        populate(&source);
        let original = export_document(&source).expect("export succeeds");

        let mut target = db("roundtrip-target");
        let json = serde_json::to_string(&original).expect("the document is serialisable");
        let parsed = parse_export(&json).expect("our own export parses");
        import_document(&mut target, &parsed).expect("import succeeds");

        assert_eq!(export_document(&target).expect("export succeeds"), original);
    }

    #[test]
    fn importing_the_same_file_twice_adds_nothing_the_second_time() {
        let source = db("idempotent-source");
        populate(&source);
        let doc = export_document(&source).expect("export succeeds");

        let mut target = db("idempotent-target");
        import_document(&mut target, &doc).expect("import succeeds");
        let second = import_document(&mut target, &doc).expect("import succeeds");

        assert_eq!(second, ImportCounts {
            trades_skipped: 2, snapshots_skipped: 2, tracked_skipped: 1, runs_skipped: 1,
            ..Default::default()
        });
    }

    #[test]
    fn two_identical_trades_both_survive_a_round_trip() {
        let source = db("identical-source");
        let twice = trade(1, "Ash Prime Blueprint");
        add_trade(&source, &twice).expect("insert succeeds");
        add_trade(&source, &twice).expect("insert succeeds");
        let original = export_document(&source).expect("export succeeds");
        assert_eq!(original.trades.len(), 2);

        let mut target = db("identical-target");
        import_document(&mut target, &original).expect("import succeeds");

        let round_tripped = export_document(&target).expect("export succeeds");
        assert_eq!(round_tripped.trades.len(), 2);
        assert_eq!(
            serde_json::to_string(&round_tripped).expect("the document is serialisable"),
            serde_json::to_string(&original).expect("the document is serialisable"),
        );
    }

    #[test]
    fn an_import_never_overwrites_a_trade_the_target_already_has() {
        let source = db("merge-source");
        populate(&source);
        let mut doc = export_document(&source).expect("export succeeds");

        let mut target = db("merge-target");
        import_document(&mut target, &doc).expect("import succeeds");
        doc.trades[0].item_name = "Overwritten Prime".into();
        doc.trades.push(Trade { uid: "uid-mag".into(), ..trade(3, "Mag Prime Chassis") });
        let counts = import_document(&mut target, &doc).expect("import succeeds");

        assert_eq!(counts, ImportCounts {
            trades_added: 1, trades_skipped: 2,
            snapshots_skipped: 2, tracked_skipped: 1, runs_skipped: 1,
            ..Default::default()
        });
        let names: Vec<String> = export_document(&target).expect("export succeeds")
            .trades.into_iter().map(|t| t.item_name).collect();
        assert_eq!(names.len(), 3);
        assert!(names.contains(&"Rhino Prime Systems".to_string()));
        assert!(!names.contains(&"Overwritten Prime".to_string()));
    }

    #[test]
    fn trades_at_the_same_time_list_newest_insert_first_on_every_read() {
        let conn = db("same-timestamp");
        add_trade(&conn, &trade(1, "Nikana Prime Blade")).expect("insert succeeds");
        add_trade(&conn, &trade(1, "Nikana Prime Hilt")).expect("insert succeeds");

        let first = get_trades(&conn).expect("read succeeds");
        let names: Vec<&str> = first.iter().map(|t| t.item_name.as_str()).collect();
        assert_eq!(names, ["Nikana Prime Hilt", "Nikana Prime Blade"]);
        assert_eq!(get_trades(&conn).expect("read succeeds"), first);
    }

    #[test]
    fn trades_from_another_install_survive_colliding_ids() {
        let source = db("collide-source");
        add_trade(&source, &trade(1, "Mag Prime Chassis")).expect("insert succeeds");
        add_trade(&source, &trade(2, "Volt Prime Neuroptics")).expect("insert succeeds");
        let doc = export_document(&source).expect("export succeeds");

        let mut target = db("collide-target");
        populate(&target);
        let counts = import_document(&mut target, &doc).expect("import succeeds");

        assert_eq!(counts.trades_added, 2);
        assert_eq!(get_trades(&target).expect("read succeeds").len(), 4);
    }

    #[test]
    fn a_round_trip_carries_the_runs_and_the_recorder_still_sees_them_as_known() {
        let source = db("runs-source");
        populate(&source);
        let original = export_document(&source).expect("export succeeds");
        assert_eq!(original.arbitration_runs.len(), 1);

        let mut target = db("runs-target");
        import_document(&mut target, &original).expect("import succeeds");
        assert_eq!(export_document(&target).expect("export succeeds"), original);

        for run in crate::arbitration::parse_log(DEFENSE.lines()) {
            assert!(!store_arbitration_run(&target, &run).expect("insert succeeds"));
        }
    }

    #[test]
    fn an_import_never_overwrites_a_run_the_target_already_has() {
        let source = db("runs-merge-source");
        populate(&source);
        let mut doc = export_document(&source).expect("export succeeds");

        let mut target = db("runs-merge-target");
        import_document(&mut target, &doc).expect("import succeeds");
        doc.arbitration_runs[0].kills = 9999;
        let mut extra = doc.arbitration_runs[0].clone();
        extra.uid = "some-other-run".into();
        doc.arbitration_runs.push(extra);
        let counts = import_document(&mut target, &doc).expect("import succeeds");

        assert_eq!((counts.runs_added, counts.runs_skipped), (1, 1));
        let runs = export_document(&target).expect("export succeeds").arbitration_runs;
        assert_eq!(runs.len(), 2);
        assert!(runs.iter().all(|r| r.kills != 9999 || r.uid == "some-other-run"));
    }

    #[test]
    fn a_deleted_run_is_not_exported_and_an_import_does_not_bring_it_back() {
        let source = db("deleted-run-source");
        populate(&source);
        let uid = export_document(&source).expect("export succeeds").arbitration_runs[0].uid.clone();
        assert!(delete_arbitration_run(&source, &uid).expect("delete succeeds"));

        let doc = export_document(&source).expect("export succeeds");
        assert!(doc.arbitration_runs.iter().all(|r| r.uid != uid));

        let mut target = db("deleted-run-target");
        let counts = import_document(&mut target, &doc).expect("import succeeds");
        assert_eq!(counts.runs_added, 0);
        assert!(list_arbitration_runs(&target).expect("read succeeds").is_empty());
    }

    #[test]
    fn a_database_with_no_runs_exports_an_empty_runs_section() {
        let conn = db("no-runs");
        assert!(export_document(&conn).expect("export succeeds").arbitration_runs.is_empty());
    }

    #[test]
    fn a_file_written_before_runs_were_exported_still_imports() {
        let mut conn = db("pre-runs");
        let doc = parse_export(
            r#"{"format":"frameforge-stats","version":2,"trades":[],"item_snapshots":[],
                "tracked_items":[{"unique_name":"/Lotus/Types/Items/Ducats","display_name":"Ducats","added_at":"2026-01-01T00:00:00Z"}]}"#,
        ).expect("an export without the runs section parses");
        assert!(doc.arbitration_runs.is_empty());
        let counts = import_document(&mut conn, &doc).expect("import succeeds");
        assert_eq!(counts.tracked_added, 1);
    }

    fn pre_uid_db(name: &str, version: i32) -> Connection {
        let conn = db(name);
        conn.execute_batch(&format!(
            "DROP INDEX trades_uid;
             ALTER TABLE trades DROP COLUMN uid;
             INSERT INTO trades (timestamp, item_name) VALUES ('2026-01-01T00:00:00Z', 'Boar Prime Stock');
             INSERT INTO trades (timestamp, item_name) VALUES ('2026-01-01T00:00:00Z', 'Boar Prime Stock');
             PRAGMA user_version = {version};",
        )).expect("the current schema can be wound back to a schema without uids");
        conn
    }

    fn uids(conn: &Connection) -> Vec<String> {
        get_trades(conn).expect("read succeeds").into_iter().map(|t| t.uid).collect()
    }

    #[test]
    fn the_migration_gives_pre_existing_trades_an_id_and_can_run_again() {
        let conn = pre_uid_db("migrate", 3);
        migrate(&conn).expect("migration succeeds on a populated database");
        migrate(&conn).expect("a second launch migrates nothing");

        let uids = uids(&conn);
        assert_eq!(uids.len(), 2);
        assert!(uids.iter().all(|u| !u.is_empty()));
        assert_ne!(uids[0], uids[1]);
    }

    /// Upstream's version 4 adds `quantity_changes.rank` and its version 5
    /// adds `arbitration_runs`. Neither adds `trades.uid`.
    #[test]
    fn a_database_created_by_upstream_opens_and_gets_trade_ids() {
        let current: i64 = db("upstream-reference")
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("version reads");
        for version in [4, 5] {
            let conn = pre_uid_db(&format!("upstream-v{version}"), version);
            if version == 4 {
                conn.execute_batch("DROP TABLE arbitration_runs;").expect("table drops");
            }
            migrate(&conn).expect("an upstream database migrates");
            migrate(&conn).expect("a second launch migrates nothing");

            let uids = uids(&conn);
            assert_eq!(uids.len(), 2);
            assert!(uids.iter().all(|u| !u.is_empty()));
            assert_ne!(uids[0], uids[1]);
            let index: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_index_list('trades') WHERE name = 'trades_uid' AND \"unique\" = 1",
                [], |r| r.get(0),
            ).expect("indexes read");
            assert_eq!(index, 1, "upstream v{version}");
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).expect("version reads"),
                current,
            );
            list_arbitration_runs(&conn).expect("the runs table is usable");
        }
    }

    #[test]
    fn two_installs_with_the_same_old_history_migrate_to_the_same_ids() {
        let desktop = pre_uid_db("migrate-desktop", 3);
        let laptop = pre_uid_db("migrate-laptop", 3);
        migrate(&desktop).expect("migration succeeds");
        migrate(&laptop).expect("migration succeeds");

        let mut desktop_uids = uids(&desktop);
        let mut laptop_uids = uids(&laptop);
        desktop_uids.sort();
        laptop_uids.sort();
        assert_eq!(desktop_uids, laptop_uids);
    }

    #[test]
    fn a_trade_logged_by_an_older_build_gets_its_id_on_the_next_start() {
        let conn = db("repair");
        conn.execute(
            "INSERT INTO trades (timestamp, item_name) VALUES ('2026-01-01T00:00:00Z', 'Boar Prime Stock')",
            [],
        ).expect("the column default admits one blank uid");
        migrate(&conn).expect("a later start repairs it");
        assert!(uids(&conn).iter().all(|u| !u.is_empty()));
    }

    #[test]
    fn a_file_that_is_not_an_export_is_refused() {
        let conn = db("reject");
        populate(&conn);
        let before = export_document(&conn).expect("export succeeds");

        for bad in [
            "{not json",
            r#"{"trades":[],"item_snapshots":[],"tracked_items":[]}"#,
            r#"{"format":"some-other-tool","version":1,"trades":[],"item_snapshots":[],"tracked_items":[]}"#,
            r#"{"format":"frameforge-stats","trades":[],"item_snapshots":[],"tracked_items":[]}"#,
            r#"{"format":"frameforge-stats","version":99,"trades":[],"item_snapshots":[],"tracked_items":[]}"#,
            r#"{"format":"frameforge-stats","version":2,"trades":"nope"}"#,
            r#"{"format":"frameforge-stats","version":2,"trades":[{"id":0,"uid":"","timestamp":"","with_player":"","direction":"","item_name":"","item_url":"","quantity":1,"platinum":0,"source":"","notes":"","session_id":"","trade_type":""}],"item_snapshots":[],"tracked_items":[]}"#,
            r#"{"format":"frameforge-stats","version":2,"trades":[],"item_snapshots":[],"tracked_items":[],"arbitration_runs":[{"uid":"","started_at":null,"run_start_sec":0.0,"run_end_sec":null,"mission_name":"","node":"","sol_node":null,"mission_type":"other","mission_type_raw":null,"end_reason":"aborted","duration_sec":0.0,"rotations":0,"waves":0,"waves_per_rotation":0,"kills":0,"drone_kills":0,"host_telemetry":false,"vitus_mean":0.0,"vitus_std":0.0,"vitus_per_minute":0.0}]}"#,
            // A negative count would land in SQLite and then fail the u32 read of every run.
            r#"{"format":"frameforge-stats","version":2,"trades":[],"item_snapshots":[],"tracked_items":[],"arbitration_runs":[{"uid":"x","started_at":null,"run_start_sec":0.0,"run_end_sec":null,"mission_name":"m","node":"n","sol_node":null,"mission_type":"other","mission_type_raw":null,"end_reason":"aborted","duration_sec":0.0,"rotations":0,"waves":0,"waves_per_rotation":0,"kills":-1,"drone_kills":0,"host_telemetry":false,"vitus_mean":0.0,"vitus_std":0.0,"vitus_per_minute":0.0}]}"#,
        ] {
            let err = parse_export(bad).expect_err("a bad document must not parse");
            assert!(!err.is_empty(), "rejection must explain itself");
        }

        // Nothing above reached import_document, so the database is untouched.
        assert_eq!(export_document(&conn).expect("export succeeds"), before);
    }
}
