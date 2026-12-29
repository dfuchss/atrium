//! Memory and CPU of the loaded accounts: [`UsageMonitor`] asks each service view for its web
//! process (`native::web_process_id`), sums that process and its descendants, and remembers per
//! account how the memory developed. The history lives in memory only and ends with the web
//! process: when the account sleeps, not when its page is reloaded.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use domain::ports::{PortError, PortResult};
use fs_util::lock_ignoring_poison;
use protocol::AccountUsage;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use tauri::{AppHandle, Manager, Runtime};
use uuid::Uuid;

use crate::labels::view_account;
use crate::{native, port_err};

/// How long the main thread may take to name the web processes.
const MAIN_THREAD_TIMEOUT: Duration = Duration::from_secs(1);
/// A page is still loading before; its memory then says nothing about later growth.
const BASELINE_AGE: Duration = Duration::from_mins(1);

/// Measures the accounts whose service view is loaded.
pub struct UsageMonitor<R: Runtime> {
    app: AppHandle<R>,
    state: Mutex<MonitorState>,
}

#[derive(Default)]
struct MonitorState {
    /// Kept between samples: the CPU usage is the difference to the previous one.
    system: Option<System>,
    histories: HashMap<Uuid, History>,
}

impl<R: Runtime> UsageMonitor<R> {
    pub fn new(app: AppHandle<R>) -> UsageMonitor<R> {
        UsageMonitor {
            app,
            state: Mutex::default(),
        }
    }

    /// The current usage of each loaded account, which also updates its history. Waits for the
    /// main thread, so never call it there.
    pub fn sample(&self) -> PortResult<Vec<AccountUsage>> {
        let mut state = lock_ignoring_poison(&self.state);
        let views = self.web_processes()?;
        let processes = running_processes(&mut state.system)?;
        let samples = account_samples(&views, &processes);
        Ok(record(&mut state.histories, &samples, Instant::now()))
    }

    /// Takes a sample and returns the accounts to warn about: those that rose above `limit` bytes
    /// since the previous call. Only these calls count, not [`UsageMonitor::sample`].
    pub fn sample_newly_above(&self, limit: u64) -> PortResult<Vec<AccountUsage>> {
        let usages = self.sample()?;
        let mut state = lock_ignoring_poison(&self.state);
        Ok(newly_above(&mut state.histories, usages, limit))
    }

    /// The loaded accounts with their web process, as far as the engine names it.
    fn web_processes(&self) -> PortResult<Vec<(Uuid, u32)>> {
        let (sender, receiver) = mpsc::channel();
        for (label, webview) in self.app.webviews() {
            let Some(account) = view_account(&label) else {
                continue;
            };
            let sender = sender.clone();
            // An error means that the view is closing: it is left out.
            let _ = webview.with_webview(move |platform| {
                if let Some(process) = native::web_process_id(&platform) {
                    // Fails only after the timeout.
                    let _ = sender.send((account, process));
                }
            });
        }
        drop(sender);
        receive_all(&receiver, MAIN_THREAD_TIMEOUT)
    }
}

/// Everything sent until the last sender is gone; an error if that takes longer than `timeout`.
fn receive_all<T>(receiver: &mpsc::Receiver<T>, timeout: Duration) -> PortResult<Vec<T>> {
    let deadline = Instant::now() + timeout;
    let mut values = Vec::new();
    loop {
        match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(value) => values.push(value),
            Err(RecvTimeoutError::Disconnected) => return Ok(values),
            Err(RecvTimeoutError::Timeout) => {
                return Err(PortError("the main thread did not answer in time".into()));
            }
        }
    }
}

struct ProcessEntry {
    id: u32,
    parent: Option<u32>,
    memory: u64,
    /// Share of the whole computer, 0 to 100.
    cpu_percent: f32,
}

/// Refreshes `system`, created on first use, and lists its processes.
fn running_processes(system: &mut Option<System>) -> PortResult<Vec<ProcessEntry>> {
    let system = match system {
        Some(system) => system,
        None => system.insert(System::new().map_err(port_err)?),
    };
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_memory().with_cpu(),
    );
    let cores = std::thread::available_parallelism()
        .ok()
        .and_then(|cores| u16::try_from(cores.get()).ok())
        .map_or(1.0, f32::from);
    Ok(system
        .processes()
        .values()
        .map(|process| ProcessEntry {
            id: process.pid().as_u32(),
            parent: process.parent().map(sysinfo::Pid::as_u32),
            memory: native::process_memory(process),
            cpu_percent: process.cpu_usage() / cores,
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct AccountSample {
    account: Uuid,
    web_process: u32,
    memory: u64,
    cpu_percent: f32,
}

/// One sample per view whose web process is among `processes`.
fn account_samples(views: &[(Uuid, u32)], processes: &[ProcessEntry]) -> Vec<AccountSample> {
    views
        .iter()
        .filter(|(_, web_process)| processes.iter().any(|process| process.id == *web_process))
        .map(|&(account, web_process)| {
            let (memory, cpu_percent) = tree_usage(web_process, processes);
            AccountSample {
                account,
                web_process,
                memory,
                cpu_percent,
            }
        })
        .collect()
}

/// Memory and CPU of the process `root` and its descendants. Each process counts once, even if
/// reused process ids make the parents a cycle.
fn tree_usage(root: u32, processes: &[ProcessEntry]) -> (u64, f32) {
    let mut members = vec![root];
    let mut next = 0;
    while let Some(&parent) = members.get(next) {
        next += 1;
        for process in processes {
            if process.parent == Some(parent) && !members.contains(&process.id) {
                members.push(process.id);
            }
        }
    }
    processes
        .iter()
        .filter(|process| members.contains(&process.id))
        .fold((0, 0.0), |(memory, cpu_percent), process| {
            (memory + process.memory, cpu_percent + process.cpu_percent)
        })
}

/// How the memory of one account developed since it was loaded.
struct History {
    /// Another one means that the account slept and was loaded again since the last sample.
    web_process: u32,
    first_seen: Instant,
    /// Memory at the first sample at least [`BASELINE_AGE`] after `first_seen`.
    baseline: Option<u64>,
    peak: u64,
    /// Was above the limit at the last check (see [`newly_above`]).
    above_limit: bool,
}

impl History {
    fn new(web_process: u32, now: Instant) -> History {
        History {
            web_process,
            first_seen: now,
            baseline: None,
            peak: 0,
            above_limit: false,
        }
    }

    fn update(&mut self, memory: u64, now: Instant) {
        self.peak = self.peak.max(memory);
        if self.baseline.is_none() && now.duration_since(self.first_seen) >= BASELINE_AGE {
            self.baseline = Some(memory);
        }
    }

    fn growth(&self, memory: u64) -> Option<i64> {
        memory.checked_signed_diff(self.baseline?)
    }

    /// Whether `memory` exceeds `limit` for the first time since it last did not. Never before
    /// the baseline exists: a loading page may need more for a moment.
    fn rises_above(&mut self, memory: u64, limit: u64) -> bool {
        let is_above = self.baseline.is_some() && memory > limit;
        let was_above = std::mem::replace(&mut self.above_limit, is_above);
        is_above && !was_above
    }
}

/// Adds `samples`, taken at `now`, to the histories and forgets the accounts without a sample.
fn record(
    histories: &mut HashMap<Uuid, History>,
    samples: &[AccountSample],
    now: Instant,
) -> Vec<AccountUsage> {
    histories.retain(|account, history| {
        samples
            .iter()
            .any(|sample| sample.account == *account && sample.web_process == history.web_process)
    });
    samples
        .iter()
        .map(|sample| {
            let history = histories
                .entry(sample.account)
                .or_insert_with(|| History::new(sample.web_process, now));
            history.update(sample.memory, now);
            AccountUsage {
                account: sample.account,
                memory: sample.memory,
                cpu_percent: sample.cpu_percent,
                growth: history.growth(sample.memory),
                peak: history.peak,
            }
        })
        .collect()
}

/// The `usages` that rose above `limit` since the last check, which is noted in `histories`.
fn newly_above(
    histories: &mut HashMap<Uuid, History>,
    usages: Vec<AccountUsage>,
    limit: u64,
) -> Vec<AccountUsage> {
    usages
        .into_iter()
        .filter(|usage| {
            histories
                .get_mut(&usage.account)
                .is_some_and(|history| history.rises_above(usage.memory, limit))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCOUNT: Uuid = Uuid::from_u128(1);

    fn process(id: u32, parent: u32, memory: u64) -> ProcessEntry {
        ProcessEntry {
            id,
            parent: Some(parent),
            memory,
            cpu_percent: 0.5,
        }
    }

    fn sample(web_process: u32, memory: u64) -> AccountSample {
        AccountSample {
            account: ACCOUNT,
            web_process,
            memory,
            cpu_percent: 0.0,
        }
    }

    /// Growth and peak after recording one sample.
    fn record_one(
        histories: &mut HashMap<Uuid, History>,
        sample: AccountSample,
        now: Instant,
    ) -> (Option<i64>, u64) {
        let usages = record(histories, &[sample], now);
        assert_eq!(usages.len(), 1);
        (usages[0].growth, usages[0].peak)
    }

    #[test]
    fn a_tree_includes_all_descendants_and_nothing_else() {
        let processes = [
            process(12, 11, 4),
            process(10, 1, 1),
            process(11, 10, 2),
            process(20, 1, 100),
        ];
        assert_eq!(tree_usage(10, &processes), (7, 1.5));
    }

    #[test]
    fn a_cycle_of_parents_counts_each_process_once() {
        let processes = [process(10, 11, 1), process(11, 10, 2)];
        assert_eq!(tree_usage(10, &processes), (3, 1.0));
    }

    #[test]
    fn a_view_without_a_running_process_has_no_sample() {
        let processes = [process(10, 1, 1)];
        let samples = account_samples(&[(ACCOUNT, 10), (Uuid::from_u128(2), 99)], &processes);
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].account, ACCOUNT);
    }

    #[test]
    fn growth_counts_from_the_first_sample_after_a_minute() {
        let (mut histories, start) = (HashMap::new(), Instant::now());
        let at = |seconds| start + Duration::from_secs(seconds);
        assert_eq!(
            record_one(&mut histories, sample(10, 500), at(0)),
            (None, 500)
        );
        assert_eq!(
            record_one(&mut histories, sample(10, 200), at(59)),
            (None, 500)
        );
        assert_eq!(
            record_one(&mut histories, sample(10, 300), at(60)),
            (Some(0), 500)
        );
        assert_eq!(
            record_one(&mut histories, sample(10, 700), at(120)),
            (Some(400), 700)
        );
        assert_eq!(
            record_one(&mut histories, sample(10, 250), at(180)),
            (Some(-50), 700)
        );
    }

    #[test]
    fn an_account_missing_from_a_sample_starts_over() {
        let (mut histories, start) = (HashMap::new(), Instant::now());
        record_one(&mut histories, sample(10, 500), start);
        assert!(record(&mut histories, &[], start).is_empty());
        let later = start + BASELINE_AGE;
        assert_eq!(
            record_one(&mut histories, sample(10, 100), later),
            (None, 100)
        );
    }

    #[test]
    fn an_account_loaded_again_between_samples_starts_over() {
        let (mut histories, start) = (HashMap::new(), Instant::now());
        record_one(&mut histories, sample(10, 500), start);
        let later = start + BASELINE_AGE;
        assert_eq!(
            record_one(&mut histories, sample(11, 100), later),
            (None, 100)
        );
    }

    /// Whether a check with a limit of 100 warns after recording one sample.
    fn warns(histories: &mut HashMap<Uuid, History>, sample: AccountSample, now: Instant) -> bool {
        let usages = record(histories, &[sample], now);
        !newly_above(histories, usages, 100).is_empty()
    }

    #[test]
    fn a_warning_comes_once_until_the_memory_was_within_the_limit() {
        let (mut histories, start) = (HashMap::new(), Instant::now());
        let at = |minutes| start + BASELINE_AGE * minutes;
        assert!(!warns(&mut histories, sample(10, 150), at(0)), "loading");
        assert!(warns(&mut histories, sample(10, 150), at(1)));
        assert!(!warns(&mut histories, sample(10, 180), at(2)), "warned");
        assert!(
            !warns(&mut histories, sample(10, 100), at(3)),
            "at the limit"
        );
        assert!(warns(&mut histories, sample(10, 101), at(4)));
    }

    #[test]
    fn a_new_web_process_can_be_warned_about_again() {
        let (mut histories, start) = (HashMap::new(), Instant::now());
        let at = |minutes| start + BASELINE_AGE * minutes;
        warns(&mut histories, sample(10, 150), at(0));
        assert!(warns(&mut histories, sample(10, 150), at(1)));
        assert!(!warns(&mut histories, sample(11, 150), at(2)));
        assert!(warns(&mut histories, sample(11, 150), at(3)));
    }

    #[test]
    fn samples_without_a_check_leave_the_warning_alone() {
        let (mut histories, start) = (HashMap::new(), Instant::now());
        let at = |minutes| start + BASELINE_AGE * minutes;
        for minutes in 0..3 {
            record_one(&mut histories, sample(10, 150), at(minutes));
        }
        assert!(warns(&mut histories, sample(10, 150), at(3)));
        record_one(&mut histories, sample(10, 50), at(4));
        assert!(!warns(&mut histories, sample(10, 150), at(5)));
    }

    #[test]
    fn waiting_ends_with_the_last_sender_or_the_timeout() {
        let (sender, receiver) = mpsc::channel();
        sender.send(1).unwrap();
        assert!(receive_all(&receiver, Duration::ZERO).is_err());
        sender.send(2).unwrap();
        drop(sender);
        assert_eq!(receive_all(&receiver, Duration::from_secs(1)), Ok(vec![2]));
    }
}
