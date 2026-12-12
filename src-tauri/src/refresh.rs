//! Background refresh loop.
//!
//! One thread ticks every five seconds over a fixed table of tasks, each with
//! its own interval. A task that fails climbs a backoff ladder instead of
//! retrying on its normal schedule. An outage then costs a handful of requests
//! rather than one per interval. A success drops the task back to the ladder's foot.
//!
//! A task whose work outlives its run (the warframe.market scan) hands the
//! verdict back through an outcome slot instead, which the loop reads on every
//! tick, so a scan started anywhere feeds the ladder.
//!
//! Every task is a cache-ladder call, so a run whose data is still fresh is a
//! disk read and nothing more.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter};
use tracing::warn;

use crate::cache;
use crate::events;

/// Seconds to wait after the 1st, 2nd, 3rd and any later consecutive failure.
const BACKOFF: [u64; 4] = [5, 30, 120, 300];

const TICK: Duration = Duration::from_secs(5);

/// How long to wait after `failures` consecutive failures, the last rung
/// repeating for as long as the outage lasts.
fn backoff_delay(failures: usize) -> Duration {
    Duration::from_secs(BACKOFF[failures.min(BACKOFF.len() - 1)])
}

struct Task {
    name: &'static str,
    interval: Duration,
    run: fn(&AppHandle, bool) -> Result<(), String>,
    /// Set when `run` only starts the work: its `Ok` then means "started or
    /// already under way" and the work's own outcome arrives here.
    outcome: Option<&'static Outcome>,
}

/// Holds the outcome of work a task left running until the loop reads it. A
/// newer outcome replaces an unread one.
pub(crate) type Outcome = Mutex<Option<Result<(), String>>>;

pub(crate) static WFM_TOP_OUTCOME: Outcome = Mutex::new(None);

pub(crate) fn report(outcome: &Outcome, result: Result<(), String>) {
    *outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
}

struct Schedule {
    due: Instant,
    failures: usize,
}

impl Schedule {
    fn record(&mut self, task: &Task, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.failures = 0;
                self.due = Instant::now() + task.interval;
            }
            Err(e) => {
                warn!(task = task.name, error = %e, "refresh failed");
                self.due = Instant::now() + backoff_delay(self.failures);
                self.failures = self.failures.saturating_add(1);
            }
        }
    }
}

/// One task's share of a tick: book any outcome it has been sent, then run it
/// if it is due. Returns whether it ran.
fn turn(
    task: &Task,
    schedule: &mut Schedule,
    force: bool,
    run: impl FnOnce() -> Result<(), String>,
) -> bool {
    if let Some(result) = task
        .outcome
        .and_then(|o| o.lock().unwrap_or_else(|e| e.into_inner()).take())
    {
        schedule.record(task, result);
    }
    if !force && Instant::now() < schedule.due {
        return false;
    }
    match (run(), task.outcome) {
        // Resetting the failure count here would put every failed scan back on
        // the ladder's first rung.
        (Ok(()), Some(_)) => schedule.due = Instant::now() + task.interval,
        (result, _) => schedule.record(task, result),
    }
    true
}

const TASKS: &[Task] = &[
    // Just under the 60s frontend poll, so a window's own tick is served from
    // the cache this fills rather than from the network.
    Task {
        name: "worldstate",
        interval: Duration::from_secs(55),
        run: crate::worldstate::refresh_worldstate,
        outcome: None,
    },
    Task {
        name: "bulk-prices",
        interval: Duration::from_secs(3600),
        run: crate::pricing::refresh_bulk_prices_task,
        outcome: None,
    },
    Task {
        name: "catalogue",
        interval: Duration::from_secs(24 * 3600),
        run: crate::catalogue::refresh_catalogue,
        outcome: None,
    },
    Task {
        name: "drop-data",
        interval: Duration::from_secs(24 * 3600),
        run: crate::wfcd::refresh_drop_data,
        outcome: None,
    },
    Task {
        name: "riven-db",
        interval: Duration::from_secs(24 * 3600),
        run: crate::rivens::refresh_riven_db_task,
        outcome: None,
    },
    Task {
        name: "arbitrations",
        interval: Duration::from_secs(3600),
        run: crate::arbitrations::refresh_feed,
        outcome: None,
    },
    Task {
        name: "wfm-top",
        interval: Duration::from_secs(3 * 3600),
        run: crate::wfm_top::refresh_wfm_top,
        outcome: Some(&WFM_TOP_OUTCOME),
    },
];

/// Set by the manual refresh; consumed by the next tick, which then runs every
/// task at once and tells each one to ignore its ETag.
static FORCE_ALL: AtomicBool = AtomicBool::new(false);

pub fn force_all() {
    FORCE_ALL.store(true, Ordering::SeqCst);
}

pub fn spawn(app: AppHandle) {
    std::thread::spawn(move || {
        let mut schedules: Vec<Schedule> = TASKS
            .iter()
            .map(|_| Schedule {
                due: Instant::now(),
                failures: 0,
            })
            .collect();

        loop {
            std::thread::sleep(TICK);
            let force = FORCE_ALL.swap(false, Ordering::SeqCst);

            for (task, schedule) in TASKS.iter().zip(&mut schedules) {
                // A panic in one fetcher must not take the whole loop, and
                // with it every other refresh, down with it.
                let ran = turn(task, schedule, force, || {
                    catch_unwind(AssertUnwindSafe(|| (task.run)(&app, force)))
                        .unwrap_or_else(|_| Err(format!("{} refresh panicked", task.name)))
                });
                if ran {
                    let _ = app.emit(events::CACHE_STATUS, cache::statuses());
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ladder_climbs_once_and_then_holds() {
        assert_eq!(backoff_delay(0), Duration::from_secs(5));
        assert_eq!(backoff_delay(3), Duration::from_secs(300));
        assert_eq!(backoff_delay(99), Duration::from_secs(300));
    }

    const THREE_HOURS: Duration = Duration::from_secs(3 * 3600);

    fn deferred_task(outcome: &'static Outcome) -> Task {
        Task {
            name: "deferred",
            interval: THREE_HOURS,
            run: |_, _| Ok(()),
            outcome: Some(outcome),
        }
    }

    /// Asserts `due` lies `delay` after a moment between `before` and now.
    fn assert_due_in(schedule: &Schedule, before: Instant, delay: Duration) {
        assert!(schedule.due >= before + delay && schedule.due <= Instant::now() + delay);
    }

    #[test]
    fn a_reported_scan_outcome_drives_the_ladder() {
        static OUTCOME: Outcome = Mutex::new(None);
        let task = deferred_task(&OUTCOME);
        let far = Instant::now() + THREE_HOURS;
        let mut schedule = Schedule {
            due: far,
            failures: 0,
        };

        for (failures, delay) in [(1, 5), (2, 30)] {
            report(&OUTCOME, Err("scan returned nothing".into()));
            let before = Instant::now();
            assert!(!turn(&task, &mut schedule, false, || panic!("not due")));
            assert_eq!(schedule.failures, failures);
            assert_due_in(&schedule, before, Duration::from_secs(delay));
        }

        report(&OUTCOME, Ok(()));
        let before = Instant::now();
        turn(&task, &mut schedule, false, || panic!("not due"));
        assert_eq!(schedule.failures, 0);
        assert_due_in(&schedule, before, THREE_HOURS);
    }

    #[test]
    fn a_tick_during_a_scan_starts_nothing_and_counts_no_failure() {
        static OUTCOME: Outcome = Mutex::new(None);
        static SCAN_RUNNING: AtomicBool = AtomicBool::new(false);
        let task = deferred_task(&OUTCOME);
        let mut schedule = Schedule {
            due: Instant::now(),
            failures: 2,
        };
        let mut started = 0;
        // Stands in for the scan task, which starts a scan only when it claims
        // the one scan slot and returns Ok either way.
        let mut start_scan = || {
            if SCAN_RUNNING
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                started += 1;
            }
            Ok(())
        };

        assert!(turn(&task, &mut schedule, false, &mut start_scan));
        assert!(turn(&task, &mut schedule, true, &mut start_scan));
        drop(start_scan);

        assert_eq!(started, 1);
        assert_eq!(schedule.failures, 2);
    }
}
