//! Downloads of service views and their in-app windows: saved into the user's Downloads folder,
//! never over an existing file, or, with `AppSettings::ask_download_location`, where the user
//! picks in a save dialog. Hidden (dot) file names are refused either way, before any dialog.
//!
//! Asking: the engine calls the hook on the main thread and takes the destination as soon as the
//! hook returns (macOS: the `WKDownloadDelegate` method `decideDestinationUsingResponse…`;
//! Linux: `WebKitDownload::decide-destination`; Windows: `DownloadStarting` of `WebView2`). A
//! save dialog there would run a nested modal loop inside the engine's callback, in which the
//! engine keeps delivering events; a second download meanwhile would re-enter wry's handler while
//! it runs (macOS and Linux: a `RefCell` borrowed twice, a panic; Windows: a `FnMut` called
//! through an `UnsafeCell` twice). So, as browsers do, the download starts at once into a
//! private staging folder (`<app cache>/downloads/<run>/<id>/<name>`) and the dialog opens in a
//! later turn of the event loop (`tauri_plugin_dialog`, asynchronous on every platform). Once
//! the user has chosen and the download has finished, the file moves to the chosen path;
//! cancelled or failed, it is deleted. The dialog confirms replacing an existing file itself.
//! Only one save dialog is open at a time, app-wide (a platform shows no second sheet on a
//! window that has one, and stacked dialogs help nobody): the others wait in a FIFO queue
//! ([`SaveDialogQueue`], Tauri managed state) and the next opens, again in a later turn of the
//! event loop, when the current one is answered. The engine-uniquified names (`report (1).pdf`)
//! are mapped back to the name the page suggested.
//!
//! The dialog is a sheet on the main window if it is shown (visible, not minimized), else on the
//! window that started the download if that is shown, else free-standing ([`choose_parent`]): a
//! sheet on a hidden window ("keep running in background", "start hidden") is never seen and
//! would hold up the queue. A dialog whose window goes away counts as cancelled.
//!
//! Matching `Finished` to its download: on macOS it carries no path, so the pending downloads
//! are kept per URL, in start order ([`PendingDownloads`]). No engine reports in start order
//! (wry reports each download when it ends), so `Finished` takes the download whose path it
//! carries (Linux, Windows: on success) and otherwise the oldest unfinished one of its URL, a
//! guess: such a download is settled only once no download of its URL is unfinished any more,
//! so a file that may still grow is never moved. The dialog's answer finds its download by its
//! staged path.
//!
//! In-app windows that close: the hook of a webview dies with it (on macOS also the weak
//! `WKDownload.delegate`), and Tauri drops the events of a webview it no longer has, so a
//! download of a closed window never reports `Finished`. While staged downloads are pending, a
//! thread watches them ([`Downloads::watch_orphans`], it keeps their state alive): the staged
//! file of a download whose window is gone counts as finished once it stops growing
//! ([`orphan_verdict`]). What is left over when Atrium quits is deleted at the next start
//! ([`sweep_staging`]); each run stages into a folder of its own, locked while it runs, so the
//! sweep never touches a live download, not even one of a development instance running beside.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use domain::{Input, redact_url};
use fs_util::lock_ignoring_poison;
use tauri::webview::DownloadEvent;
use tauri::{AppHandle, Manager, Runtime, Url, Webview, Window, WindowEvent};
use tauri_plugin_dialog::{Dialog, FileDialogBuilder, FilePath};
use uuid::Uuid;

use crate::labels::view_label;
use crate::logger::spawn_logged;
use crate::{Feed, Logger};

/// Whether downloads ask where to save them (`AppSettings::ask_download_location`): set by
/// `apply_system_settings`, read by the hooks when a download starts.
pub(crate) type AskDownloadLocation = Arc<AtomicBool>;

/// Folder of the staged downloads in the app's cache folder.
const STAGING_DIR: &str = "downloads";
/// The staging folders hold what the user downloads: only the user may enter them.
const STAGING_DIR_MODE: u32 = 0o700;
/// Lock file in a run's staging folder, locked while the run lives.
const RUN_LOCK_FILE: &str = ".lock";
/// How often the staged downloads of closed windows are looked at.
const ORPHAN_POLL: Duration = Duration::from_secs(2);
/// The staged file of a closed window's download counts as complete after this long unchanged.
const ORPHAN_QUIET: Duration = Duration::from_secs(30);
/// An empty or missing staged file of a closed window's download counts as failed after this long.
const ORPHAN_GIVE_UP: Duration = Duration::from_hours(1);

/// Name of this run's staging folder.
static RUN: LazyLock<String> = LazyLock::new(|| Uuid::new_v4().simple().to_string());
/// The lock on this run's staging folder, held until Atrium quits.
static RUN_LOCK: OnceLock<File> = OnceLock::new();

/// `dir/name`, or `dir/stem (n).ext` for the first `n` that does not exist yet, so a download
/// never replaces an existing file.
fn unused_path(dir: &Path, name: &OsStr) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let original = Path::new(name);
    let stem = original.file_stem().unwrap_or(name).to_string_lossy();
    let extension = original
        .extension()
        .map_or_default(|extension| format!(".{}", extension.to_string_lossy()));
    (1..u32::MAX)
        .map(|n| dir.join(format!("{stem} ({n}){extension}")))
        .find(|path| !path.exists())
        .unwrap_or(candidate)
}

/// Name a download is saved under: the file name the page suggested, or None for hidden
/// (dot) files, which would land unseen in Downloads (e.g. `.zshrc`, `.htaccess`).
fn download_file_name(suggested: &Path) -> Option<String> {
    let name = suggested.file_name().map_or_else(
        || "download".into(),
        |name| name.to_string_lossy().into_owned(),
    );
    (!name.starts_with('.')).then_some(name)
}

/// The name the page suggested, recovered from `name` if the engine made it unique by adding
/// ` (n)` (wry: before the first dot or at the end, `WebView2`: before the extension) and the
/// original exists according to `exists`. Else `name`: a file really called `report (2).pdf`
/// stays so unless there is a `report.pdf`.
fn original_name(name: &str, exists: impl Fn(&str) -> bool) -> String {
    let dots = [name.find('.'), name.rfind('.'), Some(name.len())];
    for end in dots.into_iter().flatten() {
        let (stem, rest) = name.split_at(end);
        let Some(base) = stem
            .strip_suffix(')')
            .and_then(|stem| stem.rsplit_once(" ("))
            .filter(|(base, digits)| {
                !base.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
            })
            .map(|(base, _)| base)
        else {
            continue;
        };
        let candidate = format!("{base}{rest}");
        if exists(&candidate) {
            return candidate;
        }
    }
    name.to_owned()
}

/// Items waiting for their turn, one at a time: the first goes ahead at once, the others when
/// the one before has been answered.
#[derive(Debug)]
struct SaveDialogQueue<T> {
    open: bool,
    waiting: VecDeque<T>,
}

impl<T> Default for SaveDialogQueue<T> {
    fn default() -> Self {
        Self {
            open: false,
            waiting: VecDeque::new(),
        }
    }
}

impl<T> SaveDialogQueue<T> {
    /// Returns `item` if it may be shown now, else queues it.
    fn enqueue(&mut self, item: T) -> Option<T> {
        if self.open {
            self.waiting.push_back(item);
            None
        } else {
            self.open = true;
            Some(item)
        }
    }

    /// The shown item was answered: the next one to show, if any.
    fn answered(&mut self) -> Option<T> {
        let next = self.waiting.pop_front();
        self.open = next.is_some();
        next
    }
}

/// The window a save dialog is a sheet on.
#[derive(Debug, PartialEq)]
enum Parent {
    /// The main window, which holds the account's view.
    Main,
    /// The window of the webview that started the download.
    Origin,
    /// None: a free-standing dialog.
    None,
}

/// The parent of a save dialog, given which windows are shown (visible and not minimized): the
/// main window, else the one that started the download, else none. A sheet on a hidden window
/// would never be seen and would hold up the queue of dialogs.
fn choose_parent(main_shown: bool, origin_shown: bool) -> Parent {
    if main_shown {
        Parent::Main
    } else if origin_shown {
        Parent::Origin
    } else {
        Parent::None
    }
}

/// Whether `window` can be seen: visible and not minimized.
fn is_shown<R: Runtime>(window: &Window<R>) -> bool {
    window.is_visible().unwrap_or(false) && window.is_minimized().is_ok_and(|minimized| !minimized)
}

/// The queue of the save dialogs of the whole app, managed by Tauri.
struct SaveDialogs<R: Runtime>(Mutex<SaveDialogQueue<Arc<SaveRequest<R>>>>);

/// A save dialog to show: for the download of `url` staged at `staged`, suggesting `name`.
struct SaveRequest<R: Runtime> {
    downloads: Arc<Downloads<R>>,
    url: Url,
    staged: PathBuf,
    name: String,
    /// Label of the webview that started the download.
    origin: String,
    /// Whether the dialog has been answered (by the user, or by its window going away).
    answered: AtomicBool,
}

impl<R: Runtime> SaveRequest<R> {
    /// Shows the dialog now, or once those before it are answered.
    fn submit(self: Arc<Self>) {
        let app = self.downloads.app.clone();
        let now = lock_ignoring_poison(&app.state::<SaveDialogs<R>>().0).enqueue(self);
        if let Some(request) = now {
            request.open();
        }
    }

    /// Opens the dialog in a later turn of the event loop: called on the main thread,
    /// `run_on_main_thread` would run it right away, inside the engine's callback (or, for the
    /// next in the queue, inside the callback of the dialog before).
    fn open(self: Arc<Self>) {
        tauri::async_runtime::spawn(async move {
            let shown = self.clone();
            let posted = self.downloads.app.run_on_main_thread(move || shown.show());
            if let Err(error) = posted {
                self.downloads
                    .logger
                    .log(&format!("cannot show the save dialog: {error}"));
                self.answered(None);
            }
        });
    }

    /// Shows the dialog; on the main thread.
    fn show(self: Arc<Self>) {
        let app = &self.downloads.app;
        let Some(dialog) = app.try_state::<Dialog<R>>() else {
            self.downloads
                .logger
                .log("dialog plugin not registered: download not saved");
            self.answered(None);
            return;
        };
        let mut builder =
            FileDialogBuilder::new(dialog.inner().clone()).set_file_name(self.name.clone());
        let window_of = |label: &str| app.get_webview(label).map(|webview| webview.window());
        let main = window_of(&view_label(self.downloads.account));
        let origin = window_of(&self.origin);
        let parent = match choose_parent(
            main.as_ref().is_some_and(is_shown),
            origin.as_ref().is_some_and(is_shown),
        ) {
            Parent::Main => main,
            Parent::Origin => origin,
            Parent::None => None,
        };
        if let Some(parent) = parent {
            builder = builder.set_parent(&parent);
            // A sheet on a window that closes (an in-app window, its page's `window.close()`)
            // might never answer, which would hold up the queue.
            let request = self.clone();
            parent.on_window_event(move |event| {
                if matches!(event, WindowEvent::Destroyed) {
                    request.answered(None);
                }
            });
        }
        if let Ok(dir) = app.path().download_dir() {
            builder = builder.set_directory(dir);
        }
        let request = self.clone();
        builder.save_file(move |chosen| request.answered(chosen));
    }

    /// The dialog is over (`None`: cancelled or never shown): settles the download and opens the
    /// next dialog of the queue. Only the first call counts.
    fn answered(&self, chosen: Option<FilePath>) {
        if self.answered.swap(true, Ordering::AcqRel) {
            return;
        }
        self.downloads.chosen(&self.url, &self.staged, chosen);
        let app = &self.downloads.app;
        let next = lock_ignoring_poison(&app.state::<SaveDialogs<R>>().0).answered();
        if let Some(next) = next {
            next.open();
        }
    }
}

/// The user's answer in the save dialog of a download.
#[derive(Debug, Clone, PartialEq)]
enum Choice {
    Waiting,
    SaveAs(PathBuf),
    Cancelled,
}

/// What becomes of a staged download.
#[derive(Debug, PartialEq)]
enum Settlement {
    MoveTo(PathBuf),
    Discard,
}

/// What becomes of a staged download with the answer `choice` that finished with `success`,
/// once the answer is in.
fn settlement(choice: &Choice, success: bool) -> Option<Settlement> {
    match (choice, success) {
        (Choice::Waiting, _) => None,
        (Choice::SaveAs(target), true) => Some(Settlement::MoveTo(target.clone())),
        (Choice::SaveAs(_), false) | (Choice::Cancelled, _) => Some(Settlement::Discard),
    }
}

/// Whether the staged download of a closed window, whose file has had `size` (None: missing) for
/// `quiet`, counts as finished: `Some(true)` complete, `Some(false)` failed, `None` not yet. The
/// engine no longer tells (see the module); a file that stopped growing is taken as complete.
fn orphan_verdict(size: Option<u64>, quiet: Duration) -> Option<bool> {
    match size {
        Some(size) if size > 0 && quiet >= ORPHAN_QUIET => Some(true),
        _ if quiet >= ORPHAN_GIVE_UP => Some(false),
        _ => None,
    }
}

/// What a pending download waits for.
#[derive(Debug, Clone, PartialEq)]
enum Kind {
    /// Saved into the Downloads folder under this name: reported once finished.
    Saved(String),
    /// Staged until the answer of its save dialog is in.
    Asked(Choice),
}

/// A download that has started and not been settled yet.
#[derive(Debug)]
struct Pending {
    /// Where the engine writes it: into the Downloads folder or the staging folder.
    path: PathBuf,
    /// Label of the webview that started it.
    origin: String,
    kind: Kind,
    /// Whether it succeeded, once it has finished.
    finished: Option<bool>,
    /// `finished` is a guess (a `Finished` without its path, see the module).
    guessed: bool,
    /// The staged file's size when last looked at for [`orphan_verdict`], and since when.
    seen: Option<(Option<u64>, Instant)>,
}

impl Pending {
    fn is_staged(&self) -> bool {
        matches!(self.kind, Kind::Asked(_))
    }
}

/// Work that follows from a change of the pending downloads, done outside their lock.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// A download saved into Downloads finished: report it.
    Report(String),
    /// A staged download of a closed window was taken as finished: log it.
    Orphaned { url: Url, success: bool },
    /// Settle a staged download.
    Settle {
        url: Url,
        staged: PathBuf,
        settlement: Settlement,
    },
}

/// The pending downloads of a [`Downloads`], per URL in start order (see the module).
#[derive(Debug, Default)]
struct PendingDownloads {
    by_url: HashMap<Url, VecDeque<Pending>>,
    /// Whether a thread watches for staged downloads of closed windows.
    watching: bool,
}

impl PendingDownloads {
    fn start(&mut self, url: Url, path: PathBuf, origin: String, kind: Kind) {
        self.by_url.entry(url).or_default().push_back(Pending {
            path,
            origin,
            kind,
            finished: None,
            guessed: false,
            seen: None,
        });
    }

    /// A download of `url` finished: the unfinished one written to `path`, else the oldest
    /// unfinished one (a guess).
    fn finish(&mut self, url: &Url, path: Option<&Path>, success: bool) -> Vec<Outcome> {
        let Some(queue) = self.by_url.get_mut(url) else {
            return Vec::new();
        };
        let unfinished = |pending: &Pending| pending.finished.is_none();
        let exact = path.and_then(|path| {
            queue
                .iter()
                .position(|pending| unfinished(pending) && pending.path == path)
        });
        if let Some(index) = exact.or_else(|| queue.iter().position(unfinished)) {
            queue[index].finished = Some(success);
            queue[index].guessed = exact.is_none();
        }
        self.take_settled(url)
    }

    /// The answer of the save dialog of the download of `url` staged at `staged`; None if it is
    /// no longer pending.
    fn choose(&mut self, url: &Url, staged: &Path, choice: Choice) -> Option<Vec<Outcome>> {
        let pending = self
            .by_url
            .get_mut(url)?
            .iter_mut()
            .find(|pending| pending.is_staged() && pending.path == staged)?;
        pending.kind = Kind::Asked(choice);
        Some(self.take_settled(url))
    }

    /// Takes out the downloads of `url` that can be settled: finished (a guessed one only once
    /// none of the URL is unfinished) and, if staged, answered.
    fn take_settled(&mut self, url: &Url) -> Vec<Outcome> {
        let Some(queue) = self.by_url.get_mut(url) else {
            return Vec::new();
        };
        let all_finished = queue.iter().all(|pending| pending.finished.is_some());
        let mut outcomes = Vec::new();
        queue.retain(|pending| {
            let Some(success) = pending.finished else {
                return true;
            };
            if pending.guessed && !all_finished {
                return true;
            }
            match &pending.kind {
                Kind::Saved(name) => {
                    if success {
                        outcomes.push(Outcome::Report(name.clone()));
                    }
                    false
                }
                Kind::Asked(choice) => match settlement(choice, success) {
                    Some(settlement) => {
                        outcomes.push(Outcome::Settle {
                            url: url.clone(),
                            staged: pending.path.clone(),
                            settlement,
                        });
                        false
                    }
                    None => true,
                },
            }
        });
        if queue.is_empty() {
            self.by_url.remove(url);
        }
        outcomes
    }

    /// Labels of the webviews that started pending downloads.
    fn origins(&self) -> HashSet<String> {
        self.by_url
            .values()
            .flatten()
            .map(|pending| pending.origin.clone())
            .collect()
    }

    fn has_staged(&self) -> bool {
        self.by_url.values().flatten().any(Pending::is_staged)
    }

    /// The downloads started by a webview that is `gone` get no `Finished` any more: those
    /// saved into Downloads are forgotten, the staged ones of a URL count as finished once the
    /// files of all of them (the guessed ones too) have an [`orphan_verdict`]. `size` reads the
    /// size of a staged file.
    fn check_orphans(
        &mut self,
        gone: impl Fn(&str) -> bool,
        size: impl Fn(&Path) -> Option<u64>,
        now: Instant,
    ) -> Vec<Outcome> {
        let urls: Vec<Url> = self.by_url.keys().cloned().collect();
        let mut outcomes = Vec::new();
        for url in urls {
            let Some(queue) = self.by_url.get_mut(&url) else {
                continue;
            };
            queue.retain(|pending| {
                pending.is_staged() || pending.finished.is_some() || !gone(&pending.origin)
            });
            // (index, unfinished, verdict) of the staged downloads of gone webviews.
            let mut verdicts = Vec::new();
            for (index, pending) in queue.iter_mut().enumerate() {
                if !pending.is_staged()
                    || (pending.finished.is_some() && !pending.guessed)
                    || !gone(&pending.origin)
                {
                    continue;
                }
                let current = size(&pending.path);
                let since = match pending.seen {
                    Some((seen, since)) if seen == current => since,
                    _ => {
                        pending.seen = Some((current, now));
                        now
                    }
                };
                let verdict = orphan_verdict(current, now.saturating_duration_since(since));
                verdicts.push((index, pending.finished.is_none(), verdict));
            }
            if verdicts.iter().all(|(_, _, verdict)| verdict.is_some()) {
                for (index, unfinished, verdict) in verdicts {
                    if let (true, Some(success)) = (unfinished, verdict) {
                        queue[index].finished = Some(success);
                        outcomes.push(Outcome::Orphaned {
                            url: url.clone(),
                            success,
                        });
                    }
                }
            }
            outcomes.extend(self.take_settled(&url));
        }
        outcomes
    }
}

/// `<cache>/downloads/<run>/<new id>/<name>`, its folders created private.
fn staging_path(cache_dir: &Path, run: &str, name: &str) -> io::Result<PathBuf> {
    let root = cache_dir.join(STAGING_DIR);
    let run_dir = root.join(run);
    let dir = run_dir.join(Uuid::new_v4().simple().to_string());
    std::fs::create_dir_all(&dir)?;
    for folder in [&root, &run_dir, &dir] {
        fs_util::set_mode(folder, STAGING_DIR_MODE)?;
    }
    Ok(dir.join(name))
}

/// Locks the staging folder `run_dir` of a run, for as long as the returned file stays open.
fn lock_run(run_dir: &Path) -> io::Result<File> {
    let file = File::create(run_dir.join(RUN_LOCK_FILE))?;
    file.try_lock().map_err(io::Error::from)?;
    Ok(file)
}

/// Whether another process holds the lock of the run staging folder `run_dir`.
fn run_is_live(run_dir: &Path) -> bool {
    File::open(run_dir.join(RUN_LOCK_FILE))
        .is_ok_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
}

/// Removes what earlier runs left in the staging folder of `cache_dir` (Atrium quit before their
/// downloads were saved), all but the folders of `run` and of runs still going (locked); the
/// number removed.
fn remove_left_over_staging(cache_dir: &Path, run: &str) -> usize {
    let Ok(entries) = std::fs::read_dir(cache_dir.join(STAGING_DIR)) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| entry.file_name() != run && !run_is_live(&entry.path()))
        .filter(|entry| fs_util::remove_if_present(&entry.path()).is_ok())
        .count()
}

/// Deletes what earlier runs left in the staging folder, on a thread of its own. Call it once
/// at startup.
pub(crate) fn sweep_staging<R: Runtime>(app: &AppHandle<R>, logger: &Logger) {
    let Ok(cache_dir) = app.path().app_cache_dir() else {
        return;
    };
    let log = logger.clone();
    spawn_logged("download-sweep", logger, move || {
        let removed = remove_left_over_staging(&cache_dir, &RUN);
        if removed > 0 {
            log.log(&format!(
                "removed {removed} left-over staged download folders"
            ));
        }
    });
}

/// The size of the file at `path`, None if there is none.
fn file_size(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|meta| meta.len())
}

/// Moves `from` to `to` (replacing it), copying where a rename cannot (another volume).
fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)?;
    std::fs::remove_file(from)
}

/// Removes the staging folder of the staged download `staged`.
fn remove_staging(staged: &Path) {
    if let Some(dir) = staged.parent() {
        let _ = fs_util::remove_if_present(dir);
    }
}

/// The downloads of one webview (on Linux of the account's whole `WebContext`, whose first hook
/// decides for all its webviews): the state the hook and the save dialogs share.
struct Downloads<R: Runtime> {
    app: AppHandle<R>,
    account: Uuid,
    ask: AskDownloadLocation,
    logger: Logger,
    feed: Feed,
    pending: Mutex<PendingDownloads>,
}

impl<R: Runtime> Downloads<R> {
    fn requested(self: &Arc<Self>, origin: &str, url: Url, destination: &mut PathBuf) -> bool {
        let account = self.account;
        let shown_url = redact_url(url.as_str());
        let Some(name) = download_file_name(destination) else {
            self.logger.log(&format!(
                "[{account}] download {shown_url} refused: hidden file name"
            ));
            return false;
        };
        if self.ask.load(Ordering::Relaxed) {
            return self.stage(origin, url, &name, destination);
        }
        if let Ok(dir) = self.app.path().download_dir() {
            *destination = unused_path(&dir, OsStr::new(&name));
        }
        self.logger.log(&format!(
            "[{account}] download {shown_url} -> {}",
            destination.display()
        ));
        lock_ignoring_poison(&self.pending).start(
            url,
            destination.clone(),
            origin.to_owned(),
            Kind::Saved(name),
        );
        true
    }

    /// A new staging path for `name` in this run's staging folder, which it locks the first time.
    fn staging_path(&self, name: &str) -> io::Result<PathBuf> {
        let cache_dir = self.app.path().app_cache_dir().map_err(io::Error::other)?;
        let staged = staging_path(&cache_dir, &RUN, name)?;
        if RUN_LOCK.get().is_none()
            && let Some(run_dir) = staged.parent().and_then(Path::parent)
        {
            // Without the lock, only another instance starting meanwhile could sweep it.
            match lock_run(run_dir) {
                Ok(lock) => {
                    let _ = RUN_LOCK.set(lock);
                }
                Err(error) => self.logger.log(&format!(
                    "cannot lock the staging folder {}: {error}",
                    run_dir.display()
                )),
            }
        }
        Ok(staged)
    }

    /// Starts the download into a staging folder and asks where to save it.
    fn stage(
        self: &Arc<Self>,
        origin: &str,
        url: Url,
        name: &str,
        destination: &mut PathBuf,
    ) -> bool {
        let account = self.account;
        let shown_url = redact_url(url.as_str());
        // The engine made the name unique in Downloads; the dialog confirms replacing itself.
        let name = self
            .app
            .path()
            .download_dir()
            .map_or(name.to_owned(), |dir| {
                original_name(name, |candidate| dir.join(candidate).exists())
            });
        let staged = match self.staging_path(&name) {
            Ok(staged) => staged,
            Err(error) => {
                self.logger.log(&format!(
                    "[{account}] download {shown_url} refused: no staging folder: {error}"
                ));
                return false;
            }
        };
        self.logger.log(&format!(
            "[{account}] download {shown_url} -> {} (asking where to save it)",
            staged.display()
        ));
        destination.clone_from(&staged);
        let watch = {
            let mut pending = lock_ignoring_poison(&self.pending);
            pending.start(
                url.clone(),
                staged.clone(),
                origin.to_owned(),
                Kind::Asked(Choice::Waiting),
            );
            !std::mem::replace(&mut pending.watching, true)
        };
        if watch {
            self.watch_orphans();
        }
        Arc::new(SaveRequest {
            downloads: self.clone(),
            url,
            staged,
            name,
            origin: origin.to_owned(),
            answered: AtomicBool::new(false),
        })
        .submit();
        true
    }

    /// Watches the staged downloads on a thread of its own for those of closed windows (see
    /// [`PendingDownloads::check_orphans`]), until none is pending.
    fn watch_orphans(self: &Arc<Self>) {
        let downloads = self.clone();
        let spawned = spawn_logged("download-watch", &self.logger, move || {
            loop {
                std::thread::sleep(ORPHAN_POLL);
                let origins = lock_ignoring_poison(&downloads.pending).origins();
                let gone: HashSet<String> = origins
                    .into_iter()
                    .filter(|origin| downloads.app.get_webview(origin).is_none())
                    .collect();
                let mut pending = lock_ignoring_poison(&downloads.pending);
                let outcomes = if gone.is_empty() {
                    Vec::new()
                } else {
                    pending.check_orphans(|origin| gone.contains(origin), file_size, Instant::now())
                };
                let idle = !pending.has_staged();
                if idle {
                    pending.watching = false;
                }
                drop(pending);
                downloads.carry_out(outcomes);
                if idle {
                    break;
                }
            }
        });
        if !spawned {
            lock_ignoring_poison(&self.pending).watching = false;
        }
    }

    /// The answer of the save dialog of the download of `url` staged at `staged`.
    fn chosen(self: &Arc<Self>, url: &Url, staged: &Path, chosen: Option<FilePath>) {
        let account = self.account;
        let shown_url = redact_url(url.as_str());
        let choice = match chosen.map(FilePath::into_path) {
            Some(Ok(target)) => {
                self.logger.log(&format!(
                    "[{account}] download {shown_url} to be saved as {}",
                    target.display()
                ));
                Choice::SaveAs(target)
            }
            Some(Err(error)) => {
                self.logger.log(&format!(
                    "[{account}] download {shown_url} not saved: {error}"
                ));
                Choice::Cancelled
            }
            None => {
                self.logger.log(&format!(
                    "[{account}] download {shown_url} not saved: cancelled"
                ));
                Choice::Cancelled
            }
        };
        let outcomes = lock_ignoring_poison(&self.pending).choose(url, staged, choice);
        if let Some(outcomes) = outcomes {
            self.carry_out(outcomes);
            return;
        }
        // No download is staged there any more: nothing uses the folder.
        self.logger.log(&format!(
            "[{account}] download {shown_url} no longer pending"
        ));
        let staged = staged.to_owned();
        spawn_logged("download-discard", &self.logger, move || {
            remove_staging(&staged);
        });
    }

    fn finished(self: &Arc<Self>, url: &Url, path: Option<&Path>, success: bool) {
        self.logger.log(&format!(
            "[{}] download finished {} ok={success}",
            self.account,
            redact_url(url.as_str())
        ));
        let outcomes = lock_ignoring_poison(&self.pending).finish(url, path, success);
        self.carry_out(outcomes);
    }

    /// Reports and settles (the files on threads of their own, off the main thread).
    fn carry_out(self: &Arc<Self>, outcomes: Vec<Outcome>) {
        let account = self.account;
        for outcome in outcomes {
            match outcome {
                Outcome::Report(file_name) => {
                    (self.feed)(Input::DownloadFinished { account, file_name });
                }
                Outcome::Orphaned { url, success } => self.logger.log(&format!(
                    "[{account}] download {} of a closed window taken as finished ok={success}",
                    redact_url(url.as_str())
                )),
                Outcome::Settle {
                    url,
                    staged,
                    settlement,
                } => {
                    let downloads = self.clone();
                    spawn_logged("download-save", &self.logger, move || {
                        downloads.settle(&url, &staged, settlement);
                    });
                }
            }
        }
    }

    fn settle(&self, url: &Url, staged: &Path, settlement: Settlement) {
        let account = self.account;
        let shown_url = redact_url(url.as_str());
        if let Settlement::MoveTo(target) = settlement {
            let saved = match move_file(staged, &target) {
                Ok(()) => Some(target),
                Err(error) => {
                    // Keep the download: into the Downloads folder, as without asking.
                    self.logger.log(&format!(
                        "[{account}] download {shown_url} not saved as {}: {error}",
                        target.display()
                    ));
                    self.save_to_downloads(staged)
                }
            };
            if let Some(saved) = saved {
                self.logger.log(&format!(
                    "[{account}] download {shown_url} saved as {}",
                    saved.display()
                ));
                if let Some(file_name) = saved.file_name() {
                    (self.feed)(Input::DownloadFinished {
                        account,
                        file_name: file_name.to_string_lossy().into_owned(),
                    });
                }
            }
        }
        remove_staging(staged);
    }

    /// Moves the staged download into the Downloads folder under an unused name.
    fn save_to_downloads(&self, staged: &Path) -> Option<PathBuf> {
        let dir = self.app.path().download_dir().ok()?;
        let target = unused_path(&dir, staged.file_name()?);
        match move_file(staged, &target) {
            Ok(()) => Some(target),
            Err(error) => {
                self.logger.log(&format!(
                    "[{}] download not saved to {}: {error}",
                    self.account,
                    target.display()
                ));
                None
            }
        }
    }
}

/// Download handler of a service view or in-app window: saves into the user's Downloads folder
/// (quarantined by macOS, see `LSFileQuarantineEnabled` in Info.plist) or asks where (see the
/// module), refuses hidden files and reports downloads saved as [`Input::DownloadFinished`].
pub(crate) fn download_hook<R: Runtime>(
    app: AppHandle<R>,
    account: Uuid,
    ask: AskDownloadLocation,
    logger: Logger,
    feed: Feed,
) -> impl Fn(Webview<R>, DownloadEvent<'_>) -> bool + Send + Sync + 'static {
    app.manage(SaveDialogs::<R>(Mutex::default()));
    let downloads = Arc::new(Downloads {
        app,
        account,
        ask,
        logger,
        feed,
        pending: Mutex::default(),
    });
    move |webview, event| match event {
        DownloadEvent::Requested { url, destination } => {
            downloads.requested(webview.label(), url, destination)
        }
        DownloadEvent::Finished { url, path, success } => {
            downloads.finished(&url, path.as_deref(), success);
            true
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_downloads_are_refused() {
        assert_eq!(
            download_file_name(Path::new("/tmp/report.pdf")).as_deref(),
            Some("report.pdf")
        );
        assert_eq!(
            download_file_name(Path::new("/")).as_deref(),
            Some("download")
        );
        assert_eq!(download_file_name(Path::new("/tmp/.zshrc")), None);
        assert_eq!(download_file_name(Path::new(".hidden")), None);
    }

    #[test]
    fn downloads_never_replace_existing_files() {
        let dir = std::env::temp_dir().join(format!("atrium-dl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let name = OsStr::new("report.pdf");
        assert_eq!(unused_path(&dir, name), dir.join("report.pdf"));
        std::fs::write(dir.join("report.pdf"), "x").unwrap();
        assert_eq!(unused_path(&dir, name), dir.join("report (1).pdf"));
        std::fs::write(dir.join("report (1).pdf"), "x").unwrap();
        assert_eq!(unused_path(&dir, name), dir.join("report (2).pdf"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn engine_counters_are_removed_when_the_original_exists() {
        let has = |existing: &'static [&'static str]| move |name: &str| existing.contains(&name);
        let none = |_: &str| false;
        assert_eq!(
            original_name("a (1).tar.gz", has(&["a.tar.gz"])),
            "a.tar.gz"
        );
        assert_eq!(
            original_name("a.tar (1).gz", has(&["a.tar.gz"])),
            "a.tar.gz"
        );
        assert_eq!(
            original_name("report (2).pdf", has(&["report.pdf"])),
            "report.pdf"
        );
        assert_eq!(original_name("report (2).pdf", none), "report (2).pdf");
        assert_eq!(original_name("notes (12)", has(&["notes"])), "notes");
        assert_eq!(original_name("notes (12)", none), "notes (12)");
        assert_eq!(original_name("x (a).pdf", has(&["x.pdf"])), "x (a).pdf");
        assert_eq!(original_name("x ().pdf", has(&["x.pdf"])), "x ().pdf");
        assert_eq!(
            original_name("(1).pdf", has(&[".pdf", "(1).pdf"])),
            "(1).pdf"
        );
        assert_eq!(original_name(" (1).pdf", has(&[".pdf"])), " (1).pdf");
        assert_eq!(
            original_name("report.pdf", has(&["report.pdf"])),
            "report.pdf"
        );
    }

    #[test]
    fn save_dialogs_open_one_at_a_time_in_order() {
        let mut queue = SaveDialogQueue::default();
        assert_eq!(queue.enqueue(1), Some(1));
        assert_eq!(queue.enqueue(2), None);
        assert_eq!(queue.enqueue(3), None);
        assert_eq!(queue.answered(), Some(2));
        assert_eq!(queue.enqueue(4), None);
        assert_eq!(queue.answered(), Some(3));
        assert_eq!(queue.answered(), Some(4));
        assert_eq!(queue.answered(), None);
        // Idle again: the next one is shown at once.
        assert_eq!(queue.enqueue(5), Some(5));
    }

    #[test]
    fn an_answer_without_a_waiting_dialog_leaves_the_queue_usable() {
        let mut queue = SaveDialogQueue::<u8>::default();
        assert_eq!(queue.answered(), None);
        assert_eq!(queue.enqueue(1), Some(1));
        assert_eq!(queue.answered(), None);
        assert_eq!(queue.answered(), None);
        assert_eq!(queue.enqueue(2), Some(2));
    }

    #[test]
    fn save_dialogs_go_on_a_window_that_is_shown() {
        assert_eq!(choose_parent(true, true), Parent::Main);
        assert_eq!(choose_parent(true, false), Parent::Main);
        assert_eq!(choose_parent(false, true), Parent::Origin);
        assert_eq!(choose_parent(false, false), Parent::None);
    }

    #[test]
    fn asked_downloads_settle_once_answered_and_finished() {
        let target = PathBuf::from("/home/me/report.pdf");
        let save = Choice::SaveAs(target.clone());
        assert_eq!(settlement(&Choice::Waiting, true), None);
        assert_eq!(settlement(&Choice::Waiting, false), None);
        assert_eq!(
            settlement(&save, true),
            Some(Settlement::MoveTo(target.clone()))
        );
        assert_eq!(settlement(&save, false), Some(Settlement::Discard));
        assert_eq!(
            settlement(&Choice::Cancelled, true),
            Some(Settlement::Discard)
        );
        assert_eq!(
            settlement(&Choice::Cancelled, false),
            Some(Settlement::Discard)
        );

        let mut pending = PendingDownloads::default();
        let (url, staged) = (url(), PathBuf::from("/s/1/report.pdf"));
        pending.start(url.clone(), staged.clone(), "view".into(), asked());
        assert_eq!(pending.finish(&url, None, true), []);
        assert_eq!(
            pending.choose(&url, &staged, save),
            Some(vec![settle(&staged, Settlement::MoveTo(target))])
        );
        assert!(pending.by_url.is_empty());
    }

    fn url() -> Url {
        Url::parse("https://example.com/report.pdf").unwrap()
    }

    fn asked() -> Kind {
        Kind::Asked(Choice::Waiting)
    }

    fn settle(staged: &Path, settlement: Settlement) -> Outcome {
        Outcome::Settle {
            url: url(),
            staged: staged.to_owned(),
            settlement,
        }
    }

    fn save_as(path: &str) -> Choice {
        Choice::SaveAs(PathBuf::from(path))
    }

    #[test]
    fn answers_find_their_download_by_staged_path() {
        let mut pending = PendingDownloads::default();
        let (first, second) = (PathBuf::from("/s/1/r.pdf"), PathBuf::from("/s/2/r.pdf"));
        pending.start(url(), first.clone(), "view".into(), asked());
        pending.start(url(), second.clone(), "view".into(), asked());
        // The second dialog is answered first: the first download keeps waiting.
        assert_eq!(
            pending.choose(&url(), &second, Choice::Cancelled),
            Some(vec![])
        );
        assert_eq!(
            pending.choose(&url(), &first, save_as("/a.pdf")),
            Some(vec![])
        );
        assert_eq!(
            pending.finish(&url(), Some(&first), true),
            [settle(&first, Settlement::MoveTo("/a.pdf".into()))]
        );
        assert_eq!(
            pending.finish(&url(), Some(&second), true),
            [settle(&second, Settlement::Discard)]
        );
        // Settled: an answer for it no longer finds it.
        assert_eq!(pending.choose(&url(), &first, Choice::Cancelled), None);
        assert!(pending.by_url.is_empty());
    }

    #[test]
    fn same_url_downloads_finish_in_order_without_paths() {
        let mut pending = PendingDownloads::default();
        let (first, second) = (PathBuf::from("/s/1/r.pdf"), PathBuf::from("/s/2/r.pdf"));
        pending.start(url(), first.clone(), "view".into(), asked());
        pending.start(url(), second.clone(), "view".into(), asked());
        pending.choose(&url(), &first, save_as("/a.pdf"));
        pending.choose(&url(), &second, save_as("/b.pdf"));
        // macOS: no path, so a guess, and the second may still be growing: nothing moves yet.
        assert_eq!(pending.finish(&url(), None, true), []);
        assert_eq!(
            pending.finish(&url(), None, true),
            [
                settle(&first, Settlement::MoveTo("/a.pdf".into())),
                settle(&second, Settlement::MoveTo("/b.pdf".into())),
            ]
        );
        assert!(pending.by_url.is_empty());
        // A `Finished` nobody waits for changes nothing.
        assert_eq!(pending.finish(&url(), None, true), []);
    }

    #[test]
    fn finished_with_a_path_settles_its_own_download_at_once() {
        let mut pending = PendingDownloads::default();
        let (first, second) = (PathBuf::from("/s/1/r.pdf"), PathBuf::from("/s/2/r.pdf"));
        pending.start(url(), first.clone(), "view".into(), asked());
        pending.start(url(), second.clone(), "view".into(), asked());
        pending.choose(&url(), &first, save_as("/a.pdf"));
        pending.choose(&url(), &second, save_as("/b.pdf"));
        // The second finishes first and says so (Linux, Windows): the first is not touched.
        assert_eq!(
            pending.finish(&url(), Some(&second), true),
            [settle(&second, Settlement::MoveTo("/b.pdf".into()))]
        );
        assert_eq!(
            pending.finish(&url(), Some(&first), true),
            [settle(&first, Settlement::MoveTo("/a.pdf".into()))]
        );
    }

    #[test]
    fn same_url_saves_both_report() {
        let mut pending = PendingDownloads::default();
        let downloads = |name: &str| PathBuf::from(format!("/home/me/Downloads/{name}"));
        pending.start(
            url(),
            downloads("r.pdf"),
            "view".into(),
            Kind::Saved("r.pdf".into()),
        );
        pending.start(
            url(),
            downloads("r (1).pdf"),
            "view".into(),
            Kind::Saved("r (1).pdf".into()),
        );
        assert_eq!(
            pending.finish(&url(), Some(&downloads("r (1).pdf")), true),
            [Outcome::Report("r (1).pdf".into())]
        );
        assert_eq!(
            pending.finish(&url(), Some(&downloads("r.pdf")), true),
            [Outcome::Report("r.pdf".into())]
        );
        // Without paths (macOS): both still report, once both are done.
        pending.start(
            url(),
            downloads("a"),
            "view".into(),
            Kind::Saved("a".into()),
        );
        pending.start(
            url(),
            downloads("b"),
            "view".into(),
            Kind::Saved("b".into()),
        );
        assert_eq!(pending.finish(&url(), None, true), []);
        assert_eq!(
            pending.finish(&url(), None, true),
            [Outcome::Report("a".into()), Outcome::Report("b".into())]
        );
        assert!(pending.by_url.is_empty());
    }

    #[test]
    fn orphans_count_as_finished_once_their_files_stop_growing() {
        assert_eq!(orphan_verdict(Some(10), ORPHAN_QUIET), Some(true));
        assert_eq!(orphan_verdict(Some(10), Duration::from_secs(1)), None);
        assert_eq!(orphan_verdict(Some(0), ORPHAN_QUIET), None);
        assert_eq!(orphan_verdict(None, ORPHAN_QUIET), None);
        assert_eq!(orphan_verdict(None, ORPHAN_GIVE_UP), Some(false));
        assert_eq!(orphan_verdict(Some(0), ORPHAN_GIVE_UP), Some(false));

        let mut pending = PendingDownloads::default();
        let staged = PathBuf::from("/s/1/r.pdf");
        pending.start(url(), staged.clone(), "popup".into(), asked());
        pending.start(
            url(),
            "/d/r.pdf".into(),
            "popup".into(),
            Kind::Saved("r.pdf".into()),
        );
        pending.choose(&url(), &staged, save_as("/a.pdf"));
        let start = Instant::now();
        let size = |_: &Path| Some(5);
        // Its window is open: `Finished` will come.
        let open = |_: &str| false;
        let gone = |origin: &str| origin == "popup";
        assert_eq!(
            pending.check_orphans(open, size, start + ORPHAN_GIVE_UP),
            []
        );
        assert_eq!(pending.check_orphans(gone, size, start), []);
        // The saved one is forgotten: it never reports.
        assert_eq!(pending.by_url[&url()].len(), 1);
        assert_eq!(
            pending.check_orphans(gone, |_| Some(9), start + ORPHAN_QUIET),
            []
        );
        assert_eq!(
            pending.check_orphans(gone, |_| Some(9), start + ORPHAN_QUIET * 2),
            [
                Outcome::Orphaned {
                    url: url(),
                    success: true
                },
                settle(&staged, Settlement::MoveTo("/a.pdf".into())),
            ]
        );
        assert!(!pending.has_staged());
    }

    #[test]
    fn staged_downloads_move_to_the_chosen_path_and_leave_nothing_behind() {
        let cache = tempfile::tempdir().unwrap();
        let chosen = tempfile::tempdir().unwrap();
        let staged = staging_path(cache.path(), "run", "report.pdf").unwrap();
        assert_eq!(staged.file_name(), Some(OsStr::new("report.pdf")));
        assert!(staged.starts_with(cache.path().join(STAGING_DIR).join("run")));
        std::fs::write(&staged, "new").unwrap();
        let target = chosen.path().join("renamed.pdf");
        std::fs::write(&target, "old").unwrap();
        move_file(&staged, &target).unwrap();
        remove_staging(&staged);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        let left = std::fs::read_dir(cache.path().join(STAGING_DIR).join("run")).unwrap();
        assert_eq!(left.count(), 0);
    }

    #[test]
    fn the_startup_sweep_removes_everything_left_over() {
        let cache = tempfile::tempdir().unwrap();
        let root = cache.path().join(STAGING_DIR);
        let old = staging_path(cache.path(), "old", "a.pdf").unwrap();
        std::fs::write(&old, "partial").unwrap();
        let unlocked = staging_path(cache.path(), "unlocked", "b.pdf").unwrap();
        drop(lock_run(unlocked.parent().unwrap().parent().unwrap()).unwrap());
        std::fs::write(root.join("stray"), "x").unwrap();
        let live = staging_path(cache.path(), "live", "c.pdf").unwrap();
        let _lock = lock_run(live.parent().unwrap().parent().unwrap()).unwrap();
        let current = staging_path(cache.path(), "current", "d.pdf").unwrap();
        assert_eq!(remove_left_over_staging(cache.path(), "current"), 3);
        let mut left: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["current", "live"]);
        assert!(current.parent().unwrap().exists());
        assert!(live.parent().unwrap().exists());
    }

    #[cfg(unix)]
    #[test]
    fn staging_folders_are_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let cache = tempfile::tempdir().unwrap();
        let staged = staging_path(cache.path(), "run", "a.pdf").unwrap();
        for folder in [
            cache.path().join(STAGING_DIR),
            cache.path().join(STAGING_DIR).join("run"),
            staged.parent().unwrap().into(),
        ] {
            let mode = std::fs::metadata(folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, STAGING_DIR_MODE);
        }
    }
}
