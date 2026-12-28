//! `phitex watch`: the session kept alive. A change of a project file on
//! disk, or an editor's unsaved buffer (the viewer's `set_file` and
//! `edit`), is given to the same `Build` as a new version of that file,
//! and the build runs again as an edit (to the fixpoint); the outputs are
//! written and the viewer told which pages changed. The files are watched
//! by the system (`notify`: inotify, FSEvents, kqueue). On a terminal,
//! keys (`keys.rs`: `r` rebuilds, `o` opens the viewer, `p` shows the
//! errors again, `w` the warnings, `s` how the build went, `h` lists
//! them, `q` quits; a live tree of the build's phases while it runs) and a status line below
//! what is printed; on a pipe, the same as lines (its end is no quit). Every
//! message the terminal shows is the viewer's too (its console). With
//! `--lsp`, standard input and output are an editor's language client's
//! instead (`lsp.rs`): its buffers are asked as the viewer's are, its
//! problems published after each build, its cursor shown on the pages.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead as _, Read as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use notify::{EventKind, RecursiveMode, Watcher as _};
use serde_json::{Value, json};

use crate::keys::{self, Key};
use crate::lsp::Lsp;
use crate::modern::{self, Options, Target, Ui, ms};
use crate::session::{self, Session, Status};
use crate::tex;
use crate::ui::pad;
use crate::view::{self, Ask, Built, View};
use phitex_live::watch::{Applied, Edits, diagnostics, splice_utf16, tex_text};

/// What wakes the watch.
enum Event {
    /// Files of the project changed on disk.
    Files(Vec<PathBuf>),
    /// The system lost file events (its queue overflowed, an error of
    /// its watcher): which files changed is not known, every input is
    /// read again (the keys of those that did not change say so, as `r`'s).
    Lost(String),
    /// A key (on a pipe: a line) on standard input.
    Key(Key),
    /// The viewer asked for something.
    Asked,
    /// The viewer's reads (a page's origins, a source place's pages, a
    /// citation, the transcript) put off for a change's build, asked
    /// again after it: no change of its own (not when a change came).
    Reads,
    /// This many browsers show the viewer now.
    Clients(usize),
    /// File `0`'s buffer changed (applied already, while a build ran).
    Edited(String),
    /// The build running on its own thread ended: the watch joins it at
    /// once (no poll).
    Built,
    /// The exact PDF file written over the updated one (when idle),
    /// that of build `.0`: whether it was, or why not.
    Compacted(usize, Result<bool, String>),
    /// The editor's settings changed (`--lsp`): a new session where they
    /// change the threads or the main file.
    Configure(phitex_live::lsp::Settings),
    /// The main file changed between its first read (the target resolved,
    /// [`modern::Target::main_read`]) and the watcher's start, a write no
    /// event told: the target resolved again (its engine is chosen by the
    /// text), the files read again.
    ReadEarly,
    /// A folder watch's session (`dirwatch.rs`): its viewer's last tab
    /// closed (true: no build on a change, the changes kept) or one open
    /// again (false: what changed meanwhile built). Lines `pause` and
    /// `resume` on standard input.
    Pause(bool),
}

/// What the watch keeps from one session to the next (the editor's
/// settings changed: [`Event::Configure`]): the editor, the viewer and
/// its address, the events, standard input's reader.
struct Kept {
    lsp: Option<Arc<Lsp>>,
    tx: mpsc::Sender<(Instant, Event)>,
    rx: Option<mpsc::Receiver<(Instant, Event)>>,
    /// The viewer (none: `--no-view`), once the first session made it.
    view: Option<View>,
    view_made: bool,
    building: Arc<AtomicBool>,
    /// The watch's loop waits for an event ([`Here::waiting`]).
    waiting: Arc<AtomicBool>,
    told: Arc<AtomicBool>,
    /// The way out asks whether to write the PDF ([`Here::asking`]).
    asking: Arc<AtomicBool>,
    /// Whether standard input is read (by the first session).
    reading: bool,
    /// The session's output files, for a quit that does not wait
    /// ([`Here::out`]).
    out: Arc<Mutex<Option<session::WayOut>>>,
    /// The next session asked for as a clean rebuild ([`CLEAN`]): its
    /// first build loads no persisted graph.
    clean: bool,
}

/// What the last build read ([`phitex_live::session::Session::watched`]):
/// a change of one of these files rebuilds, whatever its extension (an
/// image, a `.bib`, `\input{notes.md}`, a figure another program made)
/// and whatever folder it is in (a package found through TEXINPUTS, a
/// chapter of `../`), and so does a file appearing under a name the build
/// looked for and did not find. Before the first build every file of the
/// watch's folder does (nothing is known). A change of a settings' file
/// (`config`) resolves the target again.
#[derive(Default)]
struct Wanted {
    built: bool,
    /// Where the files read were found, canonical.
    paths: HashSet<PathBuf>,
    /// The names asked for, from the watch's folder.
    names: HashSet<String>,
    /// The settings' files ([`modern::Target::config_files`]), canonical
    /// where they are.
    config: HashSet<PathBuf>,
    /// The links among the files read or asked for, by where each leads
    /// (canonical, whether or not a file is there now): their names from
    /// the watch's folder. A change where a link leads is its file's
    /// change, the link leading nowhere for a while among them (the file
    /// behind it removed, then written again: no event names the link).
    links: HashMap<PathBuf, Vec<String>>,
    /// [`Wanted::paths`] and [`Wanted::names`] in one case ([`fold`]),
    /// where the system's names are case-insensitive ([`CASE_FOLDS`]): a
    /// file renamed in case only (`part.tex` to `Part.tex`) is the file
    /// the build read, and its events name it in its new case.
    folded: HashSet<String>,
}

/// Whether the system's file names are, by default, case-insensitive
/// (Windows, macOS): its events may name a file the build read in another
/// case. Where a volume is case-sensitive after all, a name of another
/// case only builds once more for nothing.
const CASE_FOLDS: bool = cfg!(any(windows, target_os = "macos"));

/// `p` in one case, as [`Wanted::folded`] holds names.
fn fold(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

type WantedRef = Arc<Mutex<Wanted>>;

impl Wanted {
    fn of(w: phitex_live::session::Watched, root: &Path, config: HashSet<PathBuf>) -> Wanted {
        let mut paths: HashSet<PathBuf> =
            w.paths.iter().map(|p| canonical(&root.join(p))).collect();
        let mut links: HashMap<PathBuf, Vec<String>> = HashMap::new();
        let read = w.paths.iter().map(|p| p.to_string_lossy().into_owned());
        let asked = w.names.iter().flat_map(|n| [n.clone(), format!("{n}.tex")]);
        for name in read.chain(asked) {
            let at = root.join(&name);
            let Ok(to) = std::fs::read_link(&at) else {
                continue;
            };
            let to = canonical(&at.parent().unwrap_or(root).join(to));
            let name = name.trim_start_matches("./").to_owned();
            paths.insert(to.clone());
            let names = links.entry(to).or_default();
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let names: HashSet<String> = w.names.into_iter().collect();
        let folded = if CASE_FOLDS {
            paths
                .iter()
                .map(|p| fold(p))
                .chain(names.iter().map(|n| fold(Path::new(n))))
                .collect()
        } else {
            HashSet::new()
        };
        Wanted {
            built: w.built,
            paths,
            names,
            config,
            links,
            folded,
        }
    }

    /// The names of the links that lead to `p` (from the watch's folder).
    fn links_to(&self, p: &Path) -> Vec<String> {
        self.links
            .get(&canonical(p))
            .or_else(|| self.links.get(p))
            .cloned()
            .unwrap_or_default()
    }

    /// The settings' files `files`, as [`Wanted::config`] holds them.
    fn config_of(files: &[PathBuf]) -> HashSet<PathBuf> {
        files.iter().map(|p| canonical(p)).collect()
    }

    /// Whether `p` is a settings' file.
    fn is_config(&self, p: &Path) -> bool {
        self.config.contains(p) || self.config.contains(&canonical(p))
    }

    /// Whether a change of `p` is one the build reads: a file it read,
    /// wherever it is, or a settings' file; else under `root`, in no
    /// hidden folder, looked for by its name (`fig`, as
    /// `\includegraphics{fig}` asks for `fig.png`, is asked for whole).
    fn wants(&self, root: &Path, p: &Path) -> bool {
        if self.is_config(p) {
            return true;
        }
        let c = canonical(p);
        if self.paths.contains(&c) || self.paths.contains(p) {
            return true;
        }
        if CASE_FOLDS && (self.folded.contains(&fold(&c)) || self.folded.contains(&fold(p))) {
            return true;
        }
        let Ok(rel) = p.strip_prefix(root) else {
            return false;
        };
        if rel
            .components()
            .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
        {
            return false;
        }
        if !self.built {
            return true;
        }
        let r = rel.to_string_lossy();
        if CASE_FOLDS {
            let f = fold(rel);
            if self.folded.contains(&f)
                || f.strip_suffix(".tex")
                    .is_some_and(|n| self.folded.contains(n))
            {
                return true;
            }
        }
        self.names.contains(r.as_ref())
            || r.strip_suffix(".tex")
                .is_some_and(|n| self.names.contains(n))
    }

    /// The folders outside `root` (canonical) the files of `self` are in:
    /// watched besides it.
    fn folders_outside(&self, root: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self
            .paths
            .iter()
            .chain(&self.config)
            .filter(|p| !p.starts_with(root))
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .filter(|d| d.is_dir() && !d.starts_with(root))
            .collect();
        out.sort();
        out.dedup();
        out
    }
}

/// `p` canonical (absolute, its links resolved, no `.` or `..`), whether
/// or not a file is there now: the longest part of it that exists made
/// canonical, the rest joined. A file read is known by this one name
/// however it was named (`./linked/far.png`, a folder's link, macOS's
/// `/var` for `/private/var`) and so is each event of it, which the
/// system reports at the real path: also while a save has it removed for
/// a moment (an editor's or a program's save that removes the file and
/// writes it anew, a build made in that moment), else its name kept as
/// the build gave it and every later event of the file missed.
fn canonical(p: &Path) -> PathBuf {
    if let Ok(c) = p.canonicalize() {
        return c;
    }
    let parts: Vec<std::path::Component> = p.components().collect();
    for k in (1..parts.len()).rev() {
        let head: PathBuf = parts[..k].iter().collect();
        let Ok(mut c) = head.canonicalize() else {
            continue;
        };
        for part in &parts[k..] {
            match part {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    c.pop();
                }
                other => c.push(other),
            }
        }
        return c;
    }
    p.to_path_buf()
}

/// The system's watcher and the folders it watches outside the watch's
/// own (each alone, not what is below it).
struct Watching {
    w: Shared,
    /// The watch's folder, canonical.
    root: PathBuf,
    outside: HashSet<PathBuf>,
}

impl Watching {
    /// The folders of `wanted`'s files outside the watch's folder
    /// watched too, those not yet; the files of those folders written
    /// since `since` (the build that read them began): a change made
    /// after the build read a file and before its folder was watched told
    /// by no event (a watch of `notes/paper-a/main.tex`'s `../shared/x.tex`
    /// saved right after the first build), so read again.
    fn add(&mut self, wanted: &Wanted, since: std::time::SystemTime) -> Vec<PathBuf> {
        let mut late = Vec::new();
        for d in wanted.folders_outside(&self.root) {
            if !self.outside.contains(&d)
                && self
                    .w
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .watch(&d, RecursiveMode::NonRecursive)
                    .is_ok()
            {
                self.outside.insert(d.clone());
                late.extend(
                    wanted
                        .paths
                        .iter()
                        .filter(|p| {
                            p.parent() == Some(d.as_path())
                                && std::fs::metadata(p)
                                    .and_then(|m| m.modified())
                                    .is_ok_and(|t| t >= since)
                        })
                        .cloned(),
                );
            }
        }
        late
    }
}

/// The files the watch wrote itself, with their bytes' hashes: a change
/// to one of them that leaves those bytes is the watch's own.
type Ours = Arc<Mutex<HashMap<PathBuf, u64>>>;

/// Whether the system says when a file's writer closes it (inotify's
/// close-write): a change is then read once its save ends.
const CLOSES: bool = cfg!(any(target_os = "linux", target_os = "android"));

/// How long a file written and not closed waits before it is read
/// anyway (a writer that keeps it open).
const WRITE_WAIT: Duration = Duration::from_millis(500);

/// How long nothing comes after a build before the watch saves its
/// persisted graph again (the first build's is saved at once): a long
/// pause in the work. A save takes a core for 0.2-0.5 s (Grail) and is
/// given up for any event, so it never delays an edit by more than a
/// check; kept rare all the same.
const GRAPH_IDLE: Duration = Duration::from_secs(30);

/// The system's watcher, shared with the thread that watches the folders
/// made under the watch's after it began ([`watcher`]).
type Shared = Arc<Mutex<notify::RecommendedWatcher>>;

/// Whether the watch walks its folder's tree itself, a watch a folder
/// ([`tree_folders`]): inotify watches one folder at a time, and notify's
/// recursive mode gave up the whole watch at the first folder it could
/// not watch (one not readable, one removed while it walked: `phitex
/// watch` ended with "can't watch"). The other systems watch a tree
/// whole.
const OWN_TREE: bool = cfg!(any(target_os = "linux", target_os = "android"));

/// The folders of the tree at `root` a watch covers, `root` first, each
/// once (a link to a folder followed, a loop's next visit not), and the
/// entries that can't be read, each with why: a link that leads nowhere
/// or round a loop, a folder gone while it was walked or not readable.
/// Those are skipped (said once, by the caller) and the rest walked: an
/// unreadable entry anywhere stops nothing.
pub(crate) fn tree_folders(root: &Path) -> (Vec<PathBuf>, Vec<(PathBuf, String)>) {
    let mut folders = Vec::new();
    let mut skipped = Vec::new();
    let mut seen = HashSet::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(c) = d.canonicalize() else {
            skipped.push((d, "gone".to_owned()));
            continue;
        };
        if !seen.insert(c) {
            continue;
        }
        let entries = match std::fs::read_dir(&d) {
            Ok(e) => e,
            Err(e) => {
                skipped.push((d, e.to_string()));
                continue;
            }
        };
        folders.push(d);
        let mut below = Vec::new();
        for e in entries {
            let Ok(e) = e else { continue };
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                below.push(e.path());
            } else if t.is_symlink() {
                // (a link: followed where it leads; one that leads nowhere said)
                match std::fs::metadata(e.path()) {
                    Ok(m) if m.is_dir() => below.push(e.path()),
                    Ok(_) => {}
                    Err(err) => skipped.push((e.path(), err.to_string())),
                }
            }
        }
        below.sort();
        todo.extend(below.into_iter().rev());
    }
    (folders, skipped)
}

/// `skipped` ([`tree_folders`]'s) as one line: the first ten, and how
/// many more.
fn skipped_line(root: &Path, skipped: &[(PathBuf, String)]) -> String {
    let named: Vec<String> = skipped
        .iter()
        .take(10)
        .map(|(p, why)| {
            let p = p.strip_prefix(root).unwrap_or(p);
            format!("{} ({why})", p.display())
        })
        .collect();
    let more = skipped.len().saturating_sub(10);
    format!(
        "not watched, can't be read: {}{}",
        named.join(", "),
        if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        }
    )
}

/// `changed` without the watch's own writes (`ours`: a change that
/// leaves the bytes it wrote).
fn not_ours(ours: &Ours, changed: &mut Vec<PathBuf>) {
    let ours = ours.lock().unwrap_or_else(PoisonError::into_inner);
    changed.retain(|p| {
        let mine = ours
            .get(p)
            .or_else(|| p.canonicalize().ok().and_then(|c| ours.get(&c)));
        match mine {
            Some(&tex::ANY_BYTES) => false,
            Some(&h) => tex::fingerprint_file(p) != Some(h),
            None => true,
        }
    });
}

/// The system's file events under `root`, as the project's changed
/// sources (the watch's own writes left out). Where the system says when
/// a writer closes a file ([`CLOSES`]), a file created or written is a
/// change once closed, not at each write of its save: an editor that
/// saves in place truncates the file first, and a build of it read
/// between would be one of a cut text. A file removed or renamed away is
/// a change only when nothing writes it again within [`WRITE_WAIT`]: an
/// editor that saves by renaming the old file to a backup and writing a
/// new one (vim's `backupcopy=no`, many others) leaves no file at that
/// name for a moment, and a build read then is one of an empty text.
/// Where the system says no close, a file is read at each event of it,
/// and one not there waits as one removed.
fn watcher(
    root: &Path,
    wanted: WantedRef,
    ours: Ours,
    tx: mpsc::Sender<(Instant, Event)>,
) -> notify::Result<(Shared, Vec<(PathBuf, String)>)> {
    use notify::event::{AccessKind, AccessMode, CreateKind, ModifyKind, RenameMode};
    let r = root.to_path_buf();
    // (a folder made or moved in under the watch's, where the watch walks
    // its tree itself: watched too, from a thread of its own (the
    // watcher's own thread, which runs this, can't add a watch: it would
    // wait for itself))
    let (made_tx, made_rx) = mpsc::channel::<PathBuf>();
    // (the files written and not closed yet)
    let writing: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
    // (the system's events as they come, on standard error, with
    // PHITEX_WATCH_EVENTS set: what a platform really sends)
    let log = std::env::var_os("PHITEX_WATCH_EVENTS").is_some();
    let mut w = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
        if log {
            eprintln!("phitex watch: file event {ev:?}");
        }
        let ev = match ev {
            Ok(ev) if !ev.need_rescan() => ev,
            // (events lost: told, every input read again)
            Ok(_) => {
                let _ = tx.send((
                    Instant::now(),
                    Event::Lost("the system's file events overflowed".into()),
                ));
                return;
            }
            Err(e) => {
                let _ = tx.send((
                    Instant::now(),
                    Event::Lost(format!("the file watcher failed: {e}")),
                ));
                return;
            }
        };
        if OWN_TREE
            && matches!(
                ev.kind,
                EventKind::Create(CreateKind::Folder | CreateKind::Any)
                    | EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Any))
            )
        {
            for p in ev.paths.iter().filter(|p| p.is_dir()) {
                let _ = made_tx.send(p.clone());
            }
        }
        // (a rename's pair: its two halves come as `From` and `To` too)
        if matches!(
            ev.kind,
            EventKind::Modify(ModifyKind::Name(RenameMode::Both))
        ) {
            return;
        }
        let closed = CLOSES
            && matches!(
                ev.kind,
                EventKind::Access(AccessKind::Close(AccessMode::Write))
            );
        if !closed
            && !matches!(
                ev.kind,
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
            )
        {
            return;
        }
        let mut changed: Vec<PathBuf> = {
            let w = wanted.lock().unwrap_or_else(PoisonError::into_inner);
            ev.paths.into_iter().filter(|p| w.wants(&r, p)).collect()
        };
        let mut open = writing.lock().unwrap_or_else(PoisonError::into_inner);
        // (`p` read after WRITE_WAIT unless an event of it comes first
        // that reads it: its writer keeps it open, or it stays gone)
        let wait = |open: &mut HashSet<PathBuf>, p: PathBuf| {
            if open.insert(p.clone()) {
                let (writing, ours, tx) = (writing.clone(), ours.clone(), tx.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(WRITE_WAIT);
                    let late = writing
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&p);
                    let mut changed = vec![p];
                    if late {
                        not_ours(&ours, &mut changed);
                        if !changed.is_empty() {
                            let _ = tx.send((Instant::now(), Event::Files(changed)));
                        }
                    }
                });
            }
        };
        if CLOSES {
            let written = matches!(
                ev.kind,
                EventKind::Create(CreateKind::File | CreateKind::Any)
                    | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any)
            );
            // (gone from its name: a change once nothing writes it again
            // within WRITE_WAIT, as a file written and not closed)
            let gone = matches!(
                ev.kind,
                EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(RenameMode::From))
            );
            if written || gone {
                // (read after WRITE_WAIT if its writer keeps it open)
                for p in changed.drain(..) {
                    wait(&mut open, p);
                }
            } else if closed {
                // (a close of a file not written changes nothing)
                changed.retain(|p| open.remove(p));
            } else if matches!(ev.kind, EventKind::Modify(ModifyKind::Name(_))) {
                // (a whole file renamed to the name: read now)
                for p in &changed {
                    open.remove(p);
                }
            } else {
                // (its attributes changed, a touch: read now, but a file
                // still written is read once closed)
                changed.retain(|p| !open.contains(p));
            }
        } else {
            // (no close said: a file there is read now, a wait for it
            // ended; one gone from its name, not there now, waits as on
            // Linux. Asked of the file, not of the event's kind: macOS's
            // are the sums of what befell the name (a file written in
            // place comes as created, its metadata and its data
            // modified; one removed as removed and renamed))
            let (gone, there): (Vec<PathBuf>, Vec<PathBuf>) = changed
                .into_iter()
                .partition(|p| std::fs::symlink_metadata(p).is_err());
            for p in &there {
                open.remove(p);
            }
            for p in gone {
                wait(&mut open, p);
            }
            changed = there;
        }
        drop(open);
        not_ours(&ours, &mut changed);
        if log {
            eprintln!("phitex watch: changed now {changed:?}");
        }
        if !changed.is_empty() {
            let _ = tx.send((Instant::now(), Event::Files(changed)));
        }
    })?;
    if !OWN_TREE {
        w.watch(root, RecursiveMode::Recursive)?;
        return Ok((Arc::new(Mutex::new(w)), Vec::new()));
    }
    // (the folder itself must be watched; below it, what can't be is skipped)
    w.watch(root, RecursiveMode::NonRecursive)?;
    let (folders, skipped) = tree_folders(root);
    for d in folders.iter().skip(1) {
        let _ = w.watch(d, RecursiveMode::NonRecursive);
    }
    let shared: Shared = Arc::new(Mutex::new(w));
    let weak = Arc::downgrade(&shared);
    std::thread::spawn(move || {
        for made in made_rx {
            let Some(w) = weak.upgrade() else { break };
            for d in tree_folders(&made).0 {
                let _ = w
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .watch(&d, RecursiveMode::NonRecursive);
            }
        }
    });
    Ok((shared, skipped))
}

/// What the watch's loop did, newest last, each with when it began and
/// ended (a build, the viewer's asks, the problems made when idle, the
/// SyncTeX file): a change's wait before its build said by what the loop
/// was doing meanwhile ([`Busy::waited`]), so the viewer's timing adds up
/// (a save 5.2 s before its build, said nowhere).
#[derive(Default)]
struct Busy(VecDeque<(&'static str, Instant, Instant)>);

impl Busy {
    /// The loop did `what` from `from` until now.
    fn did(&mut self, what: &'static str, from: Instant) {
        self.0.push_back((what, from, Instant::now()));
        if self.0.len() > 256 {
            self.0.pop_front();
        }
    }

    /// The time from `since` to now by what the loop did in it, in the
    /// order it first did each, and the rest: the loop waiting for the
    /// change to reach it (the system's file event, the gathering of a
    /// save's events).
    fn waited(&self, since: Instant) -> Vec<(&'static str, Duration)> {
        let now = Instant::now();
        let mut out: Vec<(&'static str, Duration)> = Vec::new();
        let mut busy = Duration::ZERO;
        for &(what, a, b) in &self.0 {
            let (a, b) = (a.max(since), b.min(now));
            if b <= a {
                continue;
            }
            busy += b - a;
            match out.iter_mut().find(|(w, _)| *w == what) {
                Some(x) => x.1 += b - a,
                None => out.push((what, b - a)),
            }
        }
        out.push(("reaching the watch", (now - since).saturating_sub(busy)));
        out
    }
}

/// The last build `r`'s exact PDF written now (`phitex session pdf` of a
/// watch that writes no file): `JOB.pdf` in the output folder, or `to`;
/// its .synctex.gz beside it with `synctex`. Nothing else is written. The
/// files known in `ours` as the watch's own (no build for their change).
fn write_pdf_now(
    s: &Session,
    r: Option<&mut session::Report>,
    to: Option<&str>,
    synctex: bool,
    root: &Path,
    ours: &mut HashMap<PathBuf, u64>,
) -> Result<Value, String> {
    let r = r.ok_or("no build to write yet")?;
    if r.out.pdf.is_empty()
        && let Some(l) = r.out.layout.take()
    {
        r.out.pdf = l.exact().map_err(|e| e.to_string())?;
    }
    if r.out.pdf.is_empty() {
        return Err("the last build made no PDF (no page shipped, or a DVI)".to_owned());
    }
    let pdf = match to {
        Some(p) => root.join(p),
        None => root
            .join(s.job.out_dir.strip_prefix(".").unwrap_or(&s.job.out_dir))
            .join(format!("{}.pdf", s.job.jobname)),
    };
    if let Some(d) = pdf.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let put = |p: &Path, b: &[u8]| -> Result<(PathBuf, u64), String> {
        // (beside, then renamed: a PDF viewer never reads half a file)
        let tmp = PathBuf::from(format!("{}.phitex-tmp", p.display()));
        std::fs::write(&tmp, b).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, p).map_err(|e| format!("{}: {e}", p.display()))?;
        Ok((p.to_path_buf(), tex::fingerprint(b)))
    };
    let mut files = vec![put(&pdf, &r.out.pdf)?];
    if synctex {
        let gz = s.synctex_now().ok_or(
            "no .synctex.gz: this watch keeps no glyph origins (a viewer or --synctex makes them)",
        )?;
        let g = PathBuf::from(format!("{}.synctex.gz", pdf.with_extension("").display()));
        files.push(put(&g, &gz)?);
    }
    for (p, h) in &files {
        ours.insert(p.canonicalize().unwrap_or_else(|_| p.clone()), *h);
    }
    Ok(json!({
        "pdf": pdf.display().to_string(),
        "synctex": synctex,
    }))
}

/// A build's PDF as kept for `phitex session png` ([`Shots`]): the
/// layout the build left (its exact file made when asked), or its bytes.
#[derive(Clone)]
enum ShotPdf {
    Layout(phitex_pdf::Layout),
    Bytes(Arc<Vec<u8>>),
}

impl ShotPdf {
    /// The build's exact PDF.
    fn exact(&self) -> Result<Arc<Vec<u8>>, String> {
        match self {
            ShotPdf::Layout(l) => l.exact().map_err(|e| e.to_string()),
            ShotPdf::Bytes(b) => Ok(b.clone()),
        }
    }
}

/// The last two builds' PDFs (`phitex session png --diff` draws the
/// same part of both), each with its build's number.
#[derive(Default)]
struct Shots {
    now: Option<(usize, ShotPdf)>,
    before: Option<(usize, ShotPdf)>,
}

impl Shots {
    /// Build `n`'s report `r` kept as the last build's PDF, the one kept
    /// before it now the one before. A build of no PDF (an engine
    /// failure, no page) changes nothing.
    fn keep(&mut self, n: usize, r: &session::Report) {
        if r.internal.is_some() {
            return;
        }
        let pdf = match &r.out.layout {
            Some(l) => ShotPdf::Layout(l.clone()),
            None if r.out.pdf.is_empty() => return,
            None => ShotPdf::Bytes(r.out.pdf.clone()),
        };
        self.before = self.now.replace((n, pdf));
    }
}

/// `phitex session png`'s files of the last build ([`Ask::Shot`]), made
/// off the watch's loop: the exact PDFs of the last build and the one
/// before it as `build-N.pdf` in `dir` (each written once; the folder's
/// other builds' removed); the pages (from 0) the engine placed the
/// lines of the source ranges `at` on (`candidates`), and the glyph
/// origins (as `phitex_tex::PageOrigins`) of those and of `want`; the
/// label's `\newlabel` line of the `.aux`.
fn shot_files(
    shots: (Option<(usize, ShotPdf)>, Option<(usize, ShotPdf)>),
    reads: Option<phitex_live::session::Reads>,
    dir: &Path,
    (at, want): (&[(String, usize, usize)], &[usize]),
    label: Option<&str>,
) -> Result<serde_json::Value, String> {
    let (Some((n, now)), before) = shots else {
        return Err("the last build made no PDF".to_owned());
    };
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let put = |k: usize, pdf: &ShotPdf| -> Result<(PathBuf, Arc<Vec<u8>>), String> {
        let p = dir.join(format!("build-{k}.pdf"));
        let bytes = pdf.exact()?;
        if std::fs::metadata(&p).map(|m| m.len()).ok() != Some(bytes.len() as u64) {
            let tmp = dir.join(format!("build-{k}.pdf.phitex-tmp"));
            std::fs::write(&tmp, &**bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, &p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        Ok((p, bytes))
    };
    let (pdf, bytes) = put(n, &now)?;
    let before = match &before {
        Some((k, b)) => Some((*k, put(*k, b)?.0)),
        None => None,
    };
    // (the other builds' files gone: two builds' PDFs at most)
    let keep: Vec<String> = std::iter::once(n)
        .chain(before.as_ref().map(|b| b.0))
        .map(|k| format!("build-{k}.pdf"))
        .collect();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("build-") && name.ends_with(".pdf") && !keep.contains(&name) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let reads = reads.unwrap_or_default();
    let newlabel = label.and_then(|l| {
        let key = format!("\\newlabel{{{l}}}");
        reads
            .aux()
            .lines()
            .find(|x| x.starts_with(&key))
            .map(str::to_owned)
    });
    let count = phitex_render::Renderer::new()
        .pages(&Arc::<[u8]>::from(&bytes[..]))
        .unwrap_or(0);
    // (the pages the engine placed the ranges' first and last lines on)
    let mut candidates = std::collections::BTreeSet::new();
    for (file, a, b) in at {
        for x in [*a, b.saturating_sub(1).max(*a)] {
            candidates.extend(reads.pages_of_source(file, x));
        }
    }
    let mut files: Vec<String> = Vec::new();
    let mut pages: Vec<serde_json::Value> = Vec::new();
    let asked: std::collections::BTreeSet<usize> = candidates
        .iter()
        .chain(want)
        .copied()
        .filter(|&k| k < count)
        .collect();
    for k in asked {
        let (fs, o) = reads.page_origins(k);
        let Some(o) = o else { continue };
        files = fs;
        let synth: Vec<bool> = (0..o.len()).map(|i| o.is_synth(i)).collect();
        pages.push(json!({
            "page": k,
            "file": o.file, "start": o.start, "end": o.end, "synth": synth,
            "x": o.x, "y": o.y, "w": o.w, "size": o.size,
        }));
    }
    Ok(json!({
        "build": n,
        "pdf": pdf.display().to_string(),
        "before": before.map(|(k, p)| json!({"build": k, "pdf": p.display().to_string()})),
        "origins": reads.has_origins(),
        "count": count,
        "candidates": candidates,
        "files": files,
        "pages": pages,
        "newlabel": newlabel,
    }))
}

/// `phitex session blame`'s pages (from 0; none: every page) of the last
/// build, their glyph origins blamed ([`crate::blame::pages`]).
fn blame_pages(
    reads: Option<phitex_live::session::Reads>,
    want: &[usize],
    root: &Path,
) -> Result<serde_json::Value, String> {
    let reads = reads.ok_or("the last build left no pages")?;
    // (every page: until the first with no origins, past the last)
    let ks: Box<dyn Iterator<Item = usize>> = if want.is_empty() {
        Box::new(0..)
    } else {
        Box::new(want.iter().copied())
    };
    let mut files: Vec<String> = Vec::new();
    let mut pages = Vec::new();
    for k in ks {
        let (fs, o) = reads.page_origins(k);
        let Some(o) = o else {
            if want.is_empty() {
                break;
            }
            continue;
        };
        if fs.len() > files.len() {
            files = fs;
        }
        pages.push(json!({"page": k, "file": o.file, "start": o.start, "x": o.x, "y": o.y}));
    }
    crate::blame::pages(root, &files, &pages)
}

/// Whether `a` only reads the last build (the viewer's page origins, a
/// source place's pages, a citation, the transcript): put off while a
/// change waits to be built.
fn is_read(a: &Ask) -> bool {
    matches!(
        a,
        Ask::Origins(_)
            | Ask::PageOf { .. }
            | Ask::Cites { .. }
            | Ask::Outline
            | Ask::Transcript
            | Ask::WritePdf { .. }
            | Ask::Shot { .. }
            | Ask::Blame { .. }
            | Ask::Compare { .. }
    )
}

/// The viewer's reads (a page's origins, the pages of a source place, a
/// citation) answered on a thread of their own, from what the last build
/// left ([`phitex_live::session::Reads`], taken as it ends): the watch's
/// loop only builds, and a save never waits behind a read, whatever the
/// machine's load (a page's origins made on the loop held a save 222 ms
/// on a loaded node, though each read gave way to a save between the
/// steps it could stop at). While a build runs there is nothing to read:
/// the reads wait for its end, and one made of the build before it is
/// not given ([`ReadsWorker::building`]).
struct ReadsWorker {
    tx: mpsc::Sender<Ask>,
    /// The builds begun, and what the last one ended with (none while one
    /// runs, or until a read of it is asked).
    now: Arc<(
        Mutex<(u64, Option<Arc<phitex_live::session::Reads>>)>,
        std::sync::Condvar,
    )>,
    /// Whether the last build ended, and whether a read was asked since
    /// it began: what it ended with is taken only then, on the asking
    /// path, never on every build's ([`ReadsWorker::wants`]).
    ended: AtomicBool,
    asked: AtomicBool,
}

impl ReadsWorker {
    fn start(v: Arc<phitex_live::view::Viewer>) -> ReadsWorker {
        let (tx, rx) = mpsc::channel::<Ask>();
        let now: Arc<(
            Mutex<(u64, Option<Arc<phitex_live::session::Reads>>)>,
            std::sync::Condvar,
        )> = Arc::default();
        let at = now.clone();
        let _ = std::thread::Builder::new()
            .name("phitex-watch-reads".into())
            .spawn(move || {
                let mut asked: VecDeque<Ask> = VecDeque::new();
                loop {
                    if asked.is_empty() {
                        match rx.recv() {
                            Ok(a) => asked.push_back(a),
                            Err(_) => return,
                        }
                    }
                    while let Ok(a) = rx.try_recv() {
                        if !asked.contains(&a) {
                            asked.push_back(a);
                        }
                    }
                    let (n, reads) = {
                        let (m, cv) = &*at;
                        let mut g = m.lock().unwrap_or_else(PoisonError::into_inner);
                        if g.1.is_none() {
                            // (a build runs: its end awaited, new reads
                            // taken meanwhile)
                            g = cv
                                .wait_timeout(g, Duration::from_millis(50))
                                .unwrap_or_else(PoisonError::into_inner)
                                .0;
                        }
                        (g.0, g.1.clone())
                    };
                    let Some(reads) = reads else { continue };
                    let Some(a) = asked.pop_front() else { continue };
                    // (made, then given only if no build began meanwhile:
                    // the viewer asks the new build's again)
                    let give: Box<dyn FnOnce()> = match a {
                        Ask::Origins(k) => {
                            let (files, page) = reads.page_origins(k);
                            let v = v.clone();
                            Box::new(move || v.put_origins(k, files, page))
                        }
                        Ask::PageOf { file, at } => {
                            let pages = reads.pages_of_source(&file, at);
                            let v = v.clone();
                            Box::new(move || v.put_page_of(file, at, pages))
                        }
                        Ask::Outline => {
                            let items = reads.outline(v.page_count());
                            let v = v.clone();
                            Box::new(move || v.put_outline(items))
                        }
                        Ask::Cites { page, x, y } => {
                            let links = v.cite_links(
                                page,
                                f64::from(f32::from_bits(x)),
                                f64::from(f32::from_bits(y)),
                            );
                            let cites = if links.is_empty() {
                                serde_json::Value::Null
                            } else {
                                let (labels, numbers) = reads.cite_labels();
                                serde_json::Value::Array(
                                    links
                                        .into_iter()
                                        .map(|(key, p, top, left)| {
                                            json!({
                                                "key": key,
                                                "label": labels.get(&key),
                                                "number": numbers.get(&key),
                                                "at": [p, top, left],
                                            })
                                        })
                                        .collect(),
                                )
                            };
                            let v = v.clone();
                            Box::new(move || v.put_cites(page, x, y, json!({ "cites": cites })))
                        }
                        _ => continue,
                    };
                    let g = at.0.lock().unwrap_or_else(PoisonError::into_inner);
                    if g.0 == n && g.1.is_some() {
                        give();
                    }
                }
            });
        ReadsWorker {
            tx,
            now,
            ended: AtomicBool::new(false),
            asked: AtomicBool::new(false),
        }
    }

    /// A read the thread answers (one it does not: false).
    fn ask(&self, a: &Ask) -> bool {
        if !matches!(
            a,
            Ask::Origins(_) | Ask::PageOf { .. } | Ask::Cites { .. } | Ask::Outline
        ) {
            return false;
        }
        let _ = self.tx.send(a.clone());
        self.asked.store(true, Ordering::Relaxed);
        true
    }

    /// Whether what the last build ended with is to be taken now: it
    /// ended, a read of it was asked, and nothing was taken yet.
    fn wants(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
            && self.asked.load(Ordering::Relaxed)
            && self
                .now
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .1
                .is_none()
    }

    /// A build begins: what the last one left is read no more.
    fn building(&self) {
        let mut g = self.now.0.lock().unwrap_or_else(PoisonError::into_inner);
        g.0 += 1;
        g.1 = None;
        self.ended.store(false, Ordering::Relaxed);
        self.asked.store(false, Ordering::Relaxed);
    }

    /// The build ended (what it ended with taken when a read is asked).
    fn ended(&self) {
        self.ended.store(true, Ordering::Relaxed);
    }

    /// What the build ended with (none: no build to read, the reads
    /// answered with nothing).
    fn built(&self, r: Option<phitex_live::session::Reads>) {
        let mut g = self.now.0.lock().unwrap_or_else(PoisonError::into_inner);
        g.1 = Some(Arc::new(r.unwrap_or_default()));
        self.now.1.notify_all();
    }
}

/// Whether a change of the files (a save, an editor's) has come and waits:
/// the events come since taken into `held`, in order.
fn change_waits(
    rx: &mpsc::Receiver<(Instant, Event)>,
    held: &mut VecDeque<(Instant, Event)>,
) -> bool {
    while let Ok(e) = rx.try_recv() {
        held.push_back(e);
    }
    held.iter()
        .any(|e| matches!(e.1, Event::Files(_) | Event::Edited(_) | Event::Lost(_)))
}

/// The next event, the receiver borrowed uniquely: a closure that calls
/// this holds `&mut Receiver` (which may cross to another thread), where
/// one calling `rx.recv()` holds `&Receiver` (which may not).
fn recv_unique<T>(rx: &mut mpsc::Receiver<T>) -> Result<T, mpsc::RecvError> {
    rx.recv()
}

/// The diff's state told the viewer, its files known as the watch's own,
/// a line on the terminal (none: no diff).
fn diff_told(ui: &Ui, v: &View, ours: &Ours, c: Option<&crate::compare::Compare>) {
    let Some(c) = c else { return };
    {
        let mut mine = ours.lock().unwrap_or_else(PoisonError::into_inner);
        for (p, h) in &c.wrote {
            mine.insert(p.canonicalize().unwrap_or_else(|_| p.clone()), *h);
        }
    }
    let state = c.state(false);
    let n = state["changes"].as_array().map_or(0, Vec::len);
    let errors = state["errors"].as_u64().unwrap_or(0);
    v.diff(
        state,
        c.pdf.clone(),
        c.hashes.clone(),
        c.tex.clone(),
        c.origins.clone(),
    );
    let st = ui.st;
    // (its build's time, and whether it was a clean build or an edit of
    // the last marked-up text)
    let run = c.report.as_ref().map(|r| {
        let cold = r.runs.first().is_some_and(|x| x.why == "cold");
        (r.wall, cold)
    });
    let mut line = format!(
        "diff {}: {n} change{}",
        c.label,
        if n == 1 { "" } else { "s" }
    );
    if let Some((wall, cold)) = run {
        line.push_str(&st.dim(&format!(
            " · {} {}",
            if cold { "built in" } else { "edited in" },
            ms(wall)
        )));
    }
    if errors > 0 {
        line.push_str(&st.red(&format!(
            " · {errors} error{} in the marked-up document",
            if errors == 1 { "" } else { "s" }
        )));
    }
    ui.line(&line);
    // (its first errors, as a build's; p shows them all while the diff is shown)
    for e in c.errors(st.color).iter().take(3) {
        ui.line(e);
    }
    ui.event(&json!({
        "event": "diff",
        "label": c.label,
        "changes": n,
        "errors": errors,
        "ms": run.map(|(w, _)| w.as_secs_f64() * 1e3),
        "cold": run.map(|(_, cold)| cold),
    }));
}

/// The diff's marked-up document built if a build is due, as a build of
/// the document's is: the viewer told it builds, the terminal's spinner
/// and tree on the diff's own status (its phases, its pages), `what` the
/// spinner's text. Whether it built.
fn diff_build(ui: &Ui, v: &View, c: &mut crate::compare::Compare, what: String) -> bool {
    if !c.due() {
        return false;
    }
    c.status().take();
    v.building(true);
    let spin = ui.spin(what, c.status().clone());
    let built = c.build().map(|r| (r.pages(), r.out.pages_changed.clone()));
    if let Some((pages, changed)) = &built {
        spin.built(*pages, changed);
    }
    spin.done();
    v.building(false);
    built.is_some()
}

/// The variable naming the file whose lock a folder watch's sessions
/// hold while each builds (`dirwatch.rs`).
pub const TURNS: &str = "PHITEX_WATCH_TURNS";

/// A folder watch's sessions build one at a time, each with every thread
/// the user gave the watch: the lock on the file [`TURNS`] names, held
/// while the build runs (dropped: let go), waited for meanwhile and said
/// so (`queued` to the folder watch, the viewer's status). Two sessions
/// building at once would each run the user's threads, twice the cores
/// asked for. None: not a folder watch's session.
fn turn(ui: &Ui, view: Option<&View>) -> Option<Turn> {
    let p = std::env::var_os(TURNS)?;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(p)
        .ok()?;
    match f.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            ui.event(&json!({"event": "queued", "on": true}));
            if let Some(v) = view {
                v.event(&json!({"event": "progress", "phase": "queued", "pass": 0, "pages": 0}));
            }
            let held = f.lock();
            ui.event(&json!({"event": "queued", "on": false}));
            if let Some(v) = view {
                v.event(
                    &json!({"event": "progress", "phase": "typesetting", "pass": 0, "pages": 0}),
                );
            }
            held.ok()?;
        }
        Err(std::fs::TryLockError::Error(_)) => return None,
    }
    ui.event(&json!({"event": "turn", "on": true}));
    Some(Turn {
        _f: f,
        ui: ui.clone(),
    })
}

/// A folder watch's session's turn to build ([`turn`]): the lock held
/// until it is dropped, its end told (`turn`, off).
struct Turn {
    _f: std::fs::File,
    ui: Ui,
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.ui.event(&json!({"event": "turn", "on": false}));
    }
}

/// What a line on standard input (a pipe) asks.
fn line_key(l: &str) -> Key {
    let l = l.trim();
    let mut cs = l.chars();
    match (cs.next(), cs.next()) {
        (None, _) => Key::Rebuild,
        (Some(c), None) => Key::of(c).unwrap_or(Key::Other(c)),
        _ if l == "quit" => Key::Quit,
        _ if l == "clean" => Key::CleanRebuild,
        (Some(c), _) => Key::Other(c),
    }
}

/// The keys answered where they are read, a build running or not: they
/// need nothing of the build.
#[derive(Clone)]
struct Here {
    ui: Ui,
    /// The viewer's address (none: no viewer, or `--open` starts a program
    /// on the output: the watch's own loop opens that).
    url: Option<String>,
    building: Arc<AtomicBool>,
    /// The watch's loop waits for an event: a key it would answer now.
    /// Not waiting, it is at work (a build, a diff's, the history read,
    /// a file written), and the keys that need nothing of that work are
    /// answered here: q and Ctrl-C quit whatever the loop is doing.
    waiting: Arc<AtomicBool>,
    /// The wait for the build said already (this build).
    told: Arc<AtomicBool>,
    /// For the cache's line on the way out.
    target: Target,
    /// The watch asks a question on the way out: every key is its answer.
    asking: Arc<AtomicBool>,
    /// The session's output files: a quit while the loop works leaves
    /// them as any way out does (its PDF file the exact one).
    out: Arc<Mutex<Option<session::WayOut>>>,
}

/// What a watch says it writes: nothing beside the document (the line
/// it starts with; a folder watch's, once for all its documents).
pub fn unwritten_banner(pdf: &str) -> String {
    format!(
        "files: nothing written here while watching, the pages are in the viewer (a PDF viewer on {pdf} won't update); --write or `phitex config watch-write on` writes the PDF and its .synctex.gz after each build; q asks whether to write it once"
    )
}

fn help(ui: &Ui) {
    for (k, what) in keys::HELP {
        ui.line(&format!("  {}  {what}", ui.st.bold(&format!("{k:>9}"))));
    }
}

/// A build runs, or the watch's loop is at other work: not waiting for
/// keys.
fn busy(building: &AtomicBool, waiting: &AtomicBool) -> bool {
    building.load(Ordering::Relaxed) || !waiting.load(Ordering::Relaxed)
}

/// The next event, `wait` at most, the loop marked waiting meanwhile
/// ([`Here::waiting`]): the only time keys go to it.
fn wait_for(
    rx: &mpsc::Receiver<(Instant, Event)>,
    wait: Duration,
    waiting: &AtomicBool,
) -> Result<(Instant, Event), mpsc::RecvTimeoutError> {
    waiting.store(true, Ordering::Relaxed);
    let e = rx.recv_timeout(wait);
    waiting.store(false, Ordering::Relaxed);
    e
}

impl Here {
    fn busy(&self) -> bool {
        busy(&self.building, &self.waiting)
    }

    /// Key `k` answered here (true), or for the watch's loop.
    fn answer(&self, k: Key) -> bool {
        if self.asking.load(Ordering::Relaxed) {
            return false;
        }
        let ui = &self.ui;
        let busy = self.busy();
        match k {
            Key::Help => help(ui),
            Key::Clear => ui.clear(),
            Key::Other(c) => ui.line(&format!(
                "phitex watch: `{c}` is no key here (h lists them)"
            )),
            Key::Open if self.url.is_some() => {
                let url = self.url.as_deref().unwrap_or_default();
                if !view::open_browser(url) {
                    ui.warning(&format!("could not open a browser. Open {url} yourself"));
                }
            }
            // (q or Ctrl-C while the loop works: out now, the work dropped,
            // but the files written left as every way out leaves them: a
            // write in flight finished, none begun after, the PDF file
            // the exact one of what it holds, not its update sections)
            Key::Quit | Key::Interrupt if busy => {
                ui.finish();
                keys::restore();
                ui.line(&ui.st.dim("stopped while working"));
                modern::cache_summary(&self.target, ui);
                crate::attach::forget();
                let status = crate::lsp::exit_status();
                let out = self
                    .out
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                match out {
                    Some(o) => o.end(status, |e| ui.error(e)),
                    None => std::process::exit(status),
                }
            }
            Key::Rebuild | Key::CleanRebuild | Key::Problems | Key::Warnings | Key::Summary
                if busy =>
            {
                // (said once a build: a held key says nothing more)
                if !self.told.swap(true, Ordering::Relaxed) {
                    ui.line(
                        &ui.st
                            .dim("phitex watch: still working; this comes after it"),
                    );
                }
                return false;
            }
            _ => return false,
        }
        true
    }
}

/// Standard input's keys (a terminal's, one at a time; escape sequences,
/// the arrows', dropped) or lines, to `tx` (those not answered `here`);
/// a terminal's end quits, a pipe's or a file's does not.
fn read_keys(tx: &mpsc::Sender<(Instant, Event)>, raw: bool, here: &Here) {
    if raw {
        let mut bytes = std::io::stdin().lock().bytes();
        let mut text = Vec::new();
        while let Some(Ok(b)) = bytes.next() {
            if b == 0x1b {
                // (`ESC [ … letter-or-~`, or ESC alone)
                if let Some(Ok(b'[' | b'O')) = bytes.next() {
                    for b in bytes.by_ref() {
                        if b.as_ref()
                            .map_or(true, |b| b.is_ascii_alphabetic() || *b == b'~')
                        {
                            break;
                        }
                    }
                }
                continue;
            }
            // (a character's bytes, whole)
            text.push(b);
            let Ok(t) = std::str::from_utf8(&text) else {
                if text.len() >= 4 {
                    text.clear();
                }
                continue;
            };
            let k = t.chars().next().and_then(Key::of);
            text.clear();
            if k == Some(Key::Suspend) {
                keys::suspend();
                continue;
            }
            if let Some(k) = k
                && !here.answer(k)
                && tx.send((Instant::now(), Event::Key(k))).is_err()
            {
                return;
            }
        }
    } else {
        for l in std::io::stdin().lock().lines() {
            let Ok(l) = l else { break };
            // (a folder watch's session: told when its viewer's tabs leave
            // and come back)
            let pause = match l.trim() {
                "pause" if here.ui.relay => Some(true),
                "resume" if here.ui.relay => Some(false),
                _ => None,
            };
            if let Some(p) = pause {
                if tx.send((Instant::now(), Event::Pause(p))).is_err() {
                    return;
                }
                continue;
            }
            let k = line_key(&l);
            if !here.answer(k) && tx.send((Instant::now(), Event::Key(k))).is_err() {
                return;
            }
        }
        // (standard input not a terminal, at its end: no more keys, not
        // a quit. `phitex watch &`, nohup, a service or a Makefile has
        // it at its end from the start; such a watch runs until a
        // signal, as latexmk -pvc does. A folder watch's session's end
        // is its folder watch's: it ends with it)
        if !here.ui.relay {
            return;
        }
    }
    // (a terminal's end: it hung up)
    let _ = tx.send((Instant::now(), Event::Key(Key::Quit)));
}

/// What the watch knows of its last build, for its keys and status line.
#[derive(Default)]
struct Last {
    /// The status line's facts of the last build, and whether it was good.
    build: Option<(String, bool)>,
    /// Its errors and its log's text, for `p`.
    problems: Option<(Vec<String>, String)>,
    /// Its diagnostics, rendered at their places for `p` and `w` when
    /// asked (not at every build: a long document's are many), and how
    /// many errors and warnings among them are shown so.
    diags: Vec<phitex_tex::Diagnostic>,
    placed: (usize, usize),
    /// The last output written (errors or not, as pdfTeX writes it).
    good: Option<PathBuf>,
    viewers: usize,
    /// The first good build's time (cold): what an edit is measured by.
    cold: Option<Duration>,
    /// The last change's time from its save to the viewer's screen.
    screen: Option<Duration>,
    /// Whether that was the clean build's first page on the screen (the
    /// viewer's "first page"), no change's: a build that changed nothing
    /// keeps it, said as such, not as the time of a change.
    screen_first: bool,
    /// How the first page's time was measured ([`first_page`]): its words.
    screen_word: &'static str,
    /// When the clean build began, on the watch's clock: the first page's
    /// time is from it, as the build's own is.
    began: Option<Instant>,
    /// A viewer showed the pages as the clean build ended (one opened
    /// later is timed by itself: from its tab's opening).
    viewer_by_end: bool,
    /// Every change's time from its save to the screen, for the quit
    /// line.
    screens: Vec<Duration>,
    /// The builds, and the edits' times (those that changed something).
    builds: usize,
    edits: Vec<Duration>,
    /// The last build's summary, for `s`.
    summary: Vec<String>,
    /// `s` and `w` toggle: while on, the summary (the warnings) are shown
    /// after every build, not only when asked.
    pin_summary: bool,
    pin_warnings: bool,
}

/// The clean build's first page on the screen: its time on the watch's
/// clock, from the build's start as the build's own time is (none: the
/// viewer's own, from its tab's opening), and its words. `since`: the time
/// since the clean build began; `wall`: that build's time, if it ended;
/// `viewer_by_end`: a tab showed the pages as it ended. A page shown before
/// the build ended is its first page; after it, the time it reached the
/// screen (never a "first page" longer than the whole build); a tab opened
/// after the build is timed from its opening.
fn first_page(
    since: Option<Duration>,
    wall: Option<Duration>,
    viewer_by_end: bool,
) -> (Option<Duration>, &'static str) {
    match (since, wall) {
        (Some(d), None) => (Some(d), "first page"),
        (Some(d), Some(w)) if viewer_by_end => {
            (Some(d), if d <= w { "first page" } else { "on screen at" })
        }
        _ => (None, "tab opened to page in"),
    }
}

/// The status line's word for warnings left for when the editing pauses.
const WARNINGS_UPDATING: &str = "warnings updating";

/// The last build's warnings, as `w` shows them: at their places where
/// the diagnostics have them, else summarised from the log by kind.
fn show_warnings(ui: &crate::ui::Ui, st: crate::ui::Style, s: &Session, l: &Last) {
    if l.placed.1 > 0 {
        let max = if ui.verbose > 0 { usize::MAX } else { 20 };
        let placed = crate::problems::rendered_of(s, &l.diags, true, st.color, ui.verbose > 0);
        for p in placed.iter().take(max) {
            ui.line(p);
        }
        if placed.len() > max {
            ui.line(&st.dim(&format!(
                "… {} warnings in all (-v shows every one)",
                placed.len()
            )));
        }
        return;
    }
    match &l.problems {
        Some((_, log)) => {
            let ws = crate::warnings::summarize(log);
            if ws.is_empty() {
                ui.line(&st.green("no warnings"));
            }
            for (k, n, first) in ws {
                ui.warning(&k.name(n));
                for l in first {
                    ui.line(&st.dim(&format!("  {l}")));
                }
            }
        }
        None => ui.line("phitex watch: no build yet"),
    }
}

/// The quit line: `✓ 9 builds · fastest edit 9.2 ms · median 412 ms ·
/// clean build 15.38 s`.
/// How long a watch with no terminal goes unused before it ends itself
/// ([`idle_end`]): 4 hours (`PHITEX_WATCH_IDLE_SECS`: seconds, for tests).
fn idle_bound() -> Duration {
    std::env::var("PHITEX_WATCH_IDLE_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&s| s > 0)
        .map_or(Duration::from_hours(4), Duration::from_secs)
}

/// A `detached` watch (no terminal at its keys, no editor on its standard
/// input: one `phitex session start` or a script started) that no one has
/// used for [`idle_bound`] (no request on its socket, no build, no browser
/// or editor connected) ends as `session stop` ends it, the exact PDF
/// written: an agent's watch left running is not kept for days. A watch in
/// a terminal is the user's to end.
fn idle_end(
    detached: bool,
    browsers: Option<Box<dyn Fn() -> usize + Send>>,
    lsp: Option<Arc<Lsp>>,
    tx: &mpsc::Sender<(Instant, Event)>,
    ui: &Ui,
) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !detached {
        return;
    }
    let (quit, ui) = (tx.clone(), ui.clone());
    ONCE.call_once(move || {
        let bound = idle_bound();
        let look = (bound / 8).clamp(Duration::from_millis(100), Duration::from_secs(60));
        let _ = std::thread::Builder::new()
            .name("phitex-idle".into())
            .spawn(move || {
                let hub = crate::review::hub();
                loop {
                    std::thread::sleep(look);
                    let clients = browsers.as_ref().map_or(0, |b| b())
                        + lsp.as_ref().map_or(0, |l| l.attached());
                    if clients > 0 {
                        hub.used();
                        continue;
                    }
                    if hub.idle() >= bound {
                        ui.line(&format!(
                            "phitex watch: unused for {}: ending (phitex session start starts one again)",
                            crate::ui::ms(bound)
                        ));
                        let _ = quit.send((Instant::now(), Event::Key(Key::Quit)));
                        return;
                    }
                }
            });
    });
}

fn farewell(st: crate::ui::Style, l: &Last) -> Option<String> {
    if l.builds == 0 {
        return None;
    }
    let sep = st.dim(" · ");
    let mut parts = vec![format!(
        "{} build{}",
        l.builds,
        if l.builds == 1 { "" } else { "s" }
    )];
    let mut e = l.edits.clone();
    e.sort();
    if let Some(f) = e.first() {
        parts.push(format!("fastest edit {}", st.bold(&ms(*f))));
        parts.push(format!("median {}", ms(e[e.len() / 2])));
    }
    if let Some(c) = l.cold {
        parts.push(format!("clean build {}", ms(c)));
    }
    let mut sc = l.screens.clone();
    sc.sort();
    if let Some(f) = sc.first() {
        parts.push(format!(
            "to the screen {} (median {})",
            st.bold(&ms(*f)),
            ms(sc[sc.len() / 2])
        ));
    }
    Some(format!(
        "{} {}",
        st.green(st.sym("✓", "done:")),
        parts.join(&sep)
    ))
}

/// `rows` as a tree under `head`: `├─ name  value`, the last `└─`; a
/// value wider than the terminal goes on under itself, broken at its
/// ` · `s, and a line still wider (a part too long for any line, a
/// terminal too narrow) cut at the terminal's edge.
fn tree(st: crate::ui::Style, head: String, rows: &[(String, String)]) -> Vec<String> {
    tree_at(
        st,
        head,
        rows,
        crate::keys::width().unwrap_or(100).saturating_sub(1),
    )
}

/// [`tree`] at `cols` columns.
fn tree_at(
    st: crate::ui::Style,
    head: String,
    rows: &[(String, String)],
    cols: usize,
) -> Vec<String> {
    let cols = cols.max(1);
    let mut out = vec![head];
    for (k, (name, value)) in rows.iter().enumerate() {
        let last = k + 1 == rows.len();
        let branch = if last { "└─" } else { "├─" };
        let stem = if last { "  " } else { "│ " };
        // (the indent, the branch and the name's column before the value)
        let room = cols.saturating_sub(2 + 3 + 15).max(10);
        let mut lines: Vec<String> = vec![String::new()];
        for part in value.split(" · ") {
            let cur = lines.last_mut().expect("a line");
            let w = crate::ui::width(cur);
            if w == 0 {
                cur.push_str(part);
            } else if w + 3 + crate::ui::width(part) <= room {
                cur.push_str(" · ");
                cur.push_str(part);
            } else {
                lines.push(part.to_owned());
            }
        }
        for (j, l) in lines.iter().enumerate() {
            if j == 0 {
                out.push(format!(
                    "  {} {} {l}",
                    st.dim(branch),
                    crate::ui::pad(name, 14, false)
                ));
            } else {
                out.push(format!("  {} {} {l}", st.dim(stem), " ".repeat(14)));
            }
        }
    }
    out.into_iter()
        .map(|l| {
            if crate::ui::width(&l) > cols {
                crate::ui::clip(&crate::ui::plain(&l), cols)
            } else {
                l
            }
        })
        .collect()
}

/// `cold / wall` as `14×` or `2.5×`, when an edit beat the cold build.
fn faster(cold: Duration, wall: Duration) -> Option<String> {
    let x = cold.as_secs_f64() / wall.as_secs_f64().max(1e-6);
    (x >= 1.5).then(|| {
        if x < 10.0 {
            format!("{x:.1}×")
        } else {
            format!("{x:.0}×")
        }
    })
}

/// Watch target `t` (`lsp`: for the editor that initialized it, on
/// standard input and output); never returns. The editor's settings may
/// start a new session ([`Event::Configure`]): the viewer, its address
/// and the editor's connection are kept.
pub fn main(t: &Target, o: &Options, ui: &Ui, lsp: Option<Lsp>) -> ! {
    let (tx, rx) = mpsc::channel::<(Instant, Event)>();
    // (no editor on standard input: a terminal's watch, which editors
    // may attach to all the same, `attach.rs`)
    let lsp = Some(Arc::new(lsp.unwrap_or_else(Lsp::terminal)));
    if let Some(l) = &lsp {
        let tx = Mutex::new(tx.clone());
        l.on_configure(Box::new(move |s| {
            let _ = tx
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send((Instant::now(), Event::Configure(s)));
        }));
    }
    let mut kept = Kept {
        lsp,
        tx,
        rx: Some(rx),
        view: None,
        view_made: false,
        building: Arc::default(),
        waiting: Arc::default(),
        told: Arc::default(),
        asking: Arc::default(),
        reading: false,
        out: Arc::default(),
        clean: false,
    };
    let (mut t, mut o) = (t.clone(), o.clone());
    loop {
        (t, o) = session(&t, &o, ui, &mut kept);
    }
}

/// The target and options of settings `s` over `t` and `o`, where they
/// change the session (its threads, its main file), and its job can be
/// made (else the editor is told why, and none).
fn reconfigured(
    t: &Target,
    o: &Options,
    s: &phitex_live::lsp::Settings,
    lsp: Option<&Lsp>,
) -> Option<(Target, Options, PathBuf)> {
    let mut o2 = o.clone();
    if let Some(n) = s.threads {
        o2.threads = Some(n);
    }
    if let Some(m) = &s.main {
        o2.file = Some(m.clone());
    }
    if let Some(f) = &s.files {
        match crate::tex::Files::of(f) {
            Ok(f) => o2.files = Some(f),
            Err(e) => {
                if let Some(l) = lsp {
                    l.show_message(1, &format!("PhiTeX: the settings: {e}"));
                }
                return None;
            }
        }
    }
    let same_main = |a: &str, b: &str| {
        let c = |f: &str| {
            Path::new(f)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(f))
        };
        c(a) == c(b)
    };
    let said = |e: &str| {
        if let Some(l) = lsp {
            l.show_message(1, &format!("PhiTeX: the settings: {e}"));
        }
    };
    let (t2, dir) = match modern::resolve_again(&o2) {
        Ok(t2) => t2,
        Err(e) => {
            said(&e);
            return None;
        }
    };
    if o2.threads == o.threads
        && same_main(&dir.join(&t2.file).to_string_lossy(), &t.file)
        && t2.files == t.files
    {
        return None;
    }
    Some((t2, o2, dir))
}

/// Why a new session starts when a clean rebuild is asked (the viewer's
/// Clean rebuild, the editor's `phitex.rebuild`): built from the start, no
/// persisted graph loaded.
const CLEAN: &str = "a clean rebuild was asked";

/// One session of the watch, on target `t`: its builds until the watch
/// ends, or the editor's settings call for another (its target and
/// options).
#[allow(clippy::too_many_lines)]
/// What a target resolved to, every field of it but what reading the
/// settings warned of: two equal ones build the same.
fn build_of(t: &Target) -> String {
    let mut t = t.clone();
    t.warnings.clear();
    // (the settings no build reads, which a running session takes as they
    // change (`Live`): the review's switch, its mode, edits from the disk
    // accepted, the quit's question. Changed, they made a new session, a
    // clean build of the document for a switch in the viewer's Settings)
    let Live {
        experimental_review,
        review_mode,
        review_accept_disk,
        watch_ask_write,
    } = Live::default();
    t.experimental_review = experimental_review;
    t.review_mode = review_mode;
    t.review_accept_disk = review_accept_disk;
    t.watch_ask_write = watch_ask_write;
    // (when the main file was read: no part of what is built)
    t.main_read = None;
    format!("{t:?}")
}

/// The settings a running session takes as they change, without a new
/// session: none of them is read by a build ([`build_of`] leaves them out).
#[derive(Default, Clone, PartialEq, Eq)]
struct Live {
    experimental_review: bool,
    review_mode: Option<String>,
    review_accept_disk: bool,
    watch_ask_write: bool,
}

impl Live {
    fn of(t: &Target) -> Live {
        Live {
            experimental_review: t.experimental_review,
            review_mode: t.review_mode.clone(),
            review_accept_disk: t.review_accept_disk,
            watch_ask_write: t.watch_ask_write,
        }
    }
}

fn session(t: &Target, o: &Options, ui: &Ui, kept: &mut Kept) -> (Target, Options) {
    let st = ui.st;
    let lsp = kept.lsp.clone();
    // (an editor on standard input and output, `--lsp`: no keys, no
    // terminal of its own)
    let on_stdio = lsp.as_ref().is_some_and(|l| l.editor());
    // (a watch writes nothing into the folder unless asked, `--write` or
    // `watch-write`: the pages are in the viewer. Without a viewer the file
    // is the only way to see them; `copy-pdf` copies the file written.
    // Writing, the PDF comes with its .synctex.gz unless that was turned off)
    let writing = o.write || t.watch_write || !o.view || t.copy_pdf.is_some();
    // (the target as resolved, and where: a settings' file that changed and
    // resolves to both again changed nothing a build reads)
    let resolved = (build_of(t), std::env::current_dir().ok());
    let mut t2 = t.clone();
    if writing && !t.synctex_said {
        t2.synctex = true;
    }
    let t = &t2;
    let mut job = modern::job(t, o).unwrap_or_else(|e| {
        if let Some(l) = &lsp {
            l.refuse(&e);
        }
        ui.error(&e);
        crate::attach::forget();
        std::process::exit(crate::EXIT_USAGE);
    });
    if let Some(l) = &lsp {
        l.accept(
            &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            job.path.to_string_lossy().trim_start_matches("./"),
        );
    }
    // (the review's hub: notes, changes, `phitex session`; before the
    // first build, which it records)
    let hub = crate::review::hub().clone();
    // (each build's record made on a thread of its own, in order: the
    // files followed read and diffed against the accepted text, 5 ms of
    // each Grail keystroke on this loop, ahead of the next one. What the
    // hub is told of a build after it, its diagnostics made later, goes
    // the same way, after its record: told at once, it could come first,
    // given to the build before, and the record, landing after, left
    // pending for ever, `session status`'s diagnostics_pending true)
    let (hub_tx, hub_rx) =
        std::sync::mpsc::channel::<Box<dyn FnOnce(&crate::review::Hub) + Send>>();
    {
        let hub = hub.clone();
        let _ = std::thread::Builder::new()
            .name("review".into())
            .spawn(move || {
                for f in hub_rx {
                    f(&hub);
                }
            });
    }
    hub.start(
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        job.path.to_string_lossy().trim_start_matches("./"),
        writing,
        t.review_accept_disk,
    );
    hub.set_changes(t.experimental_review);
    hub.set_mode(t.review_mode.as_deref().unwrap_or("direct"));
    // (the settings taken as they change, `Live`: the quit's question)
    let ask_write = std::cell::Cell::new(t.watch_ask_write);
    let mut live = Live::of(t);
    hub.about(serde_json::json!({
        "engine": job.engine.name,
        "engine_why": t.engine_why,
        "out_dir": job.out_dir.display().to_string(),
        "out_dir_why": t.out_dir_why,
    }));
    // (the banner: what is built into what, by which engine)
    if !ui.quiet {
        let threads = session::threads(job.threads);
        ui.line(&format!(
            "{} {}  {} → {}  {}",
            st.bold("PhiTeX"),
            st.dim(crate::version()),
            st.bold(&t.file),
            st.bold(&format!("{}.{}", job.jobname, job.engine.output.ext())),
            st.dim(&format!(
                "{} · {threads} thread{}",
                job.engine.name,
                if threads == 1 { "" } else { "s" }
            ))
        ));
    }
    for n in session::waiting_notes(&job) {
        ui.line(&format!("{}: {n}", st.yellow("note")));
    }
    if !writing && !ui.quiet && !on_stdio {
        if ui.relay {
            // (a folder watch's document: its folder watch says it once,
            // for all of them)
            ui.event(&json!({"event": "unwritten"}));
        } else {
            for l in crate::ui::wrap(
                &unwritten_banner(&format!("{}.pdf", job.jobname)),
                keys::width().unwrap_or(100),
            ) {
                ui.line(&st.dim(&l));
            }
        }
    }
    // (a watch's readers guess past a long piece rather than wait on its
    // learned fields: an edit reruns it with the same values, and readers
    // that waited would wait for nothing; `--wait-long` is the one-shot
    // build's, learned there)
    job.wait_long = false;
    let status = Arc::new(Status::default());
    let what = modern::what(t, &job);
    let spin = ui.spin(what.clone(), status.clone());
    let mut s = Session::new(job, t.files, status.clone(), &mut |n: &str| ui.note(n))
        .unwrap_or_else(|e| {
            ui.error(&e);
            if let Some(l) = &lsp {
                l.refuse(&e);
            }
            crate::attach::forget();
            std::process::exit(crate::EXIT_INTERNAL);
        });
    spin.done();
    s.keep_graphs(t.graph);
    if std::mem::take(&mut kept.clean) {
        s.build_clean();
    }
    // (no log laid out after a build; the PDF file appended an update
    // section after each edit, the exact file written when idle, but
    // with `--exact`)
    s.watching = true;
    if writing && !o.exact_file {
        s.set_updates(Some(Arc::default()));
    }
    *kept.out.lock().unwrap_or_else(PoisonError::into_inner) = Some(s.way_out());
    // (writing no file, the viewer's PDF kept as update sections in
    // memory, `ViewFile`: an edit's pages linked live, not folded again
    // from the first one changed to the end; the exact file made when idle)
    if !writing && (o.view || on_stdio) {
        s.view_layout = true;
    }
    // (since when the PDF file is not the exact one: written when the
    // editor has been idle for `o.idle`)
    let idle_since: std::cell::Cell<Option<Instant>> = std::cell::Cell::new(None);
    // (the persisted graph's save due, since the build that left it: the
    // first build's at once, later ones once nothing has come for
    // GRAPH_IDLE; given up for any event, as the SyncTeX file is. Saved
    // as the watch ends too: a watch killed loses at most what came since)
    let graph_due: std::cell::Cell<Option<Instant>> = std::cell::Cell::new(None);
    let graph_saved = std::cell::Cell::new(false);
    // (the last build's diagnostics at their places still to be made, and
    // its evaluation's key: low priority, after the build is announced,
    // once no event waits; an edit before then drops them)
    let diags_due: std::cell::Cell<Option<Option<(u64, u64)>>> = std::cell::Cell::new(None);
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let main_file = root.join(&s.job.path);
    let main_rel = s
        .job
        .path
        .to_string_lossy()
        .trim_start_matches("./")
        .to_owned();
    let tx = kept.tx.clone();
    let mut rx = kept.rx.take().expect("the events, between sessions");
    // (a terminal editor, or an unknown one: the viewer shows the place
    // instead of opening it, said with -v only: the user chose the editor
    // and knows where it runs)
    let editor = crate::editor::Editor::configured(t.editor.as_deref()).unwrap_or_else(|e| {
        if ui.verbose > 0 {
            ui.line(&st.dim(&format!(
                "editor `{e}`: the viewer shows a clicked place instead of opening it (--editor code, nvim, emacsclient, …)"
            )));
        }
        None
    });
    // (the viewer: made by the first session, kept by the others)
    let view: Option<View> = if std::mem::replace(&mut kept.view_made, true) {
        kept.view.take()
    } else if o.view {
        match View::start(editor, o.port, &main_file) {
            Ok(v) => {
                // (the viewer's Clear cache: its size, emptied as
                // `phitex clean --all` empties it)
                let limit = t.cache_limit;
                v.on_cache(Box::new(move |clear| {
                    let c = crate::cache::Cache::open(limit)?;
                    let freed = if clear {
                        c.clear_all().map_err(|e| format!("the cache: {e}"))?
                    } else {
                        0
                    };
                    Ok(serde_json::json!({
                        "bytes": c.usage(),
                        "limit": c.limit,
                        "dir": crate::cache::home_relative(&c.dir),
                        "freed": freed,
                    }))
                }));
                // (the viewer's preferences, the tips seen: the user's
                // phitex.toml, so they hold on every port and browser)
                v.on_prefs(Box::new(crate::config::prefs));
                // (what the viewer shows that the binary holds: the news)
                let here = root.clone();
                // (what the Settings dialog shows of this project, set in its
                // phitex.toml or on the command line: never written by a page)
                let project = json!({
                    "main": t.file,
                    "engine": t.engine.name,
                    "files": if t.files == crate::tex::Files::Shelf { "shelf" } else { "texlive" },
                    "jobs": o.threads,
                });
                v.on_info(Box::new(move |what, req| match what {
                    "settings" => Some(project.clone()),
                    "news" => {
                        crate::news::latest().map(|(v, text)| json!({"version": v, "text": text}))
                    }
                    // (a project file's text, for Copy for an AI assistant: a
                    // project file only, by its name from here, at most 2 MB)
                    "source" => {
                        let file = req["file"].as_str()?;
                        if file.starts_with('/') || file.split('/').any(|c| c == "..") {
                            return None;
                        }
                        let p = here.join(file);
                        if std::fs::metadata(&p).ok()?.len() > 2 << 20 {
                            return None;
                        }
                        let text = std::fs::read(p).ok()?;
                        Some(json!({"text": String::from_utf8_lossy(&text)}))
                    }
                    // (the history's head, git's HEAD: Blame asks again once it moved)
                    "head" => crate::blame::head(&here).map(|h| json!({"head": h})),
                    _ => None,
                }));
                // (Blame: the files named, as the build reads them, from the
                // project's git history; an overlay, no build)
                // (asked with no files: the project's sources, the main file and what it inputs; no page needed)
                let here = root.clone();
                let main = main_rel.clone();
                v.on_blame(Box::new(move |files, req| {
                    let all;
                    let files = if files.is_empty() {
                        all = crate::blame::sources(&here, &main);
                        &all[..]
                    } else {
                        files
                    };
                    crate::blame::files(&here, files, &crate::blame::opts_of(req))
                }));
                // (the diff's picker: the project's git history)
                let here = root.clone();
                v.on_log(Box::new(move |skip, limit| {
                    crate::compare::Versions::log(&crate::compare::Git::open(&here)?, skip, limit)
                }));
                let wake = Mutex::new(tx.clone());
                v.on_ask(Box::new(move || {
                    let _ = wake
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .send((Instant::now(), Event::Asked));
                }));
                let wake = Mutex::new(tx.clone());
                v.on_clients(Box::new(move |n| {
                    let _ = wake
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .send((Instant::now(), Event::Clients(n)));
                }));
                // (a folder watch's session: the folder watch's address is
                // the one to open, not this one)
                if !ui.relay {
                    ui.line(&format!(
                        "{}  {}  {}",
                        st.dim("viewer"),
                        st.cyan(v.url()),
                        st.dim(if on_stdio {
                            "(open it in a browser; the editor's phitex.openViewer opens it too)"
                        } else {
                            "(o opens it)"
                        })
                    ));
                }
                if let Some(l) = &lsp {
                    l.viewer(v.url());
                    // (a double-click's place shown by the editor itself)
                    let l2 = l.clone();
                    v.on_source(Box::new(move |f, line, col| l2.show(f, line, col)));
                    // (a selection on the pages selected in the editor, its focus kept)
                    let l = l.clone();
                    v.on_select_source(Box::new(move |f, a, b| l.select(f, a, b)));
                }
                ui.event(&json!({"event": "viewer", "url": v.url()}));
                if o.open && t.viewer.is_none() {
                    // (the same document's tab left open from the last watch
                    // joins again by itself, at the same address: a second
                    // tab only when none came)
                    let (url, ui2) = (v.url().to_owned(), ui.clone());
                    let shared = v.clients_handle();
                    std::thread::spawn(move || {
                        let end = Instant::now() + Duration::from_millis(3500);
                        while Instant::now() < end {
                            if shared() > 0 {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        if !view::open_browser(&url) {
                            ui2.warning("could not open a browser");
                        }
                    });
                }
                Some(v)
            }
            Err(e) => {
                ui.warning(&format!("the viewer: {e}"));
                None
            }
        }
    } else {
        None
    };
    // (the terminal's messages: the viewer's console, the editor's log)
    {
        let console = view.as_ref().map(View::console);
        let log = lsp.as_ref().map(|l| l.console());
        if console.is_some() || log.is_some() {
            ui.tap(Box::new(move |item: Value| {
                if let Some(l) = &log {
                    l(&item);
                }
                if let Some(c) = &console {
                    c(item);
                }
            }));
        }
    }
    // (the downloads' name where the PDF has no title: the job's, as
    // pdflatex names its PDF; set again by each session, `--jobname` and
    // the main file being the session's)
    if let Some(v) = &view {
        v.set_job(&s.job.jobname);
    }
    // (the build's progress records: the viewer's `progress` event, the
    // editor's `$/progress` and `phitex/status`)
    {
        let shown = view.as_ref().map(View::viewer);
        let server = lsp.clone();
        if shown.is_some() || server.is_some() {
            status.meter().listen(Box::new(move |p| {
                if let Some(v) = &shown {
                    v.progress(p);
                }
                if let Some(l) = &server {
                    l.progress(p);
                }
            }));
        }
    }
    // (the pages every build streams, where a viewer shows them: the
    // clean build's all, an edit's those it changed, each drawn from its
    // own file until the build is in; in the live tree a clean build's
    // page streamed again with another hash shown redone, an edit's each
    // as it comes. Only where the viewer listens: a listener makes the
    // builds stream their pages, work the tree alone does not pay for)
    if let Some(v) = view.as_ref().map(View::viewer) {
        let ui = ui.clone();
        status.meter().on_streamed(Box::new(move |p, pages| {
            v.streamed(p, pages);
            if !p.gone {
                ui.streamed(p.page, p.hash);
            }
        }));
    }
    // (the diff's session's own status (Compare, made when first asked):
    // its build's progress and the pages it streams as the document's
    // are, to the viewer and the terminal's tree; its pages are the
    // diff's, shown while the diff is)
    let diff_status = Arc::new(Status::default());
    if let Some(v) = view.as_ref().map(View::viewer) {
        let shown = v.clone();
        diff_status
            .meter()
            .listen(Box::new(move |p| shown.progress(p)));
        let ui = ui.clone();
        diff_status.meter().on_streamed(Box::new(move |p, pages| {
            if let Ok(k) = usize::try_from(p.page.saturating_sub(1)) {
                if p.gone {
                    v.diff_withdraw_page(k);
                    return;
                }
                v.diff_stream_page(k, p.hash, p.pdf.clone(), pages, p.exact);
            }
            ui.streamed(p.page, p.hash);
        }));
    }
    {
        let ui = Mutex::new(ui.clone());
        diff_status.meter().on_unreachable(Box::new(move |why| {
            ui.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .warning(&format!("diff: {why}"));
        }));
    }
    // (a package that could not be had, `--shelf`: said here and to the
    // editor)
    {
        let ui = Mutex::new(ui.clone());
        let server = lsp.clone();
        status.meter().on_unreachable(Box::new(move |why| {
            ui.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .warning(why);
            if let Some(l) = &server {
                l.trouble(phitex_live::lsp::Trouble::Unreachable, why);
            }
        }));
    }
    if let Some(l) = &lsp {
        let wake = Mutex::new(tx.clone());
        l.on_ask(Box::new(move || {
            let _ = wake
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send((Instant::now(), Event::Asked));
        }));
    }
    // (the review's asks of the watch, as the editor's; its `stop` as q;
    // its state to every viewer, its ops the viewer's)
    {
        let server = lsp.clone();
        let quit = Mutex::new(tx.clone());
        hub.on_ask(
            Box::new(move |a| {
                if let Some(l) = &server {
                    l.push(a);
                }
            }),
            Box::new(move || {
                let _ = quit
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .send((Instant::now(), Event::Key(Key::Quit)));
            }),
        );
        if let Some(v) = view.as_ref().map(View::viewer) {
            hub.set_viewer(view.as_ref().map(View::url).unwrap_or_default());
            let shown = v.clone();
            hub.on_emit(Box::new(move |e| shown.event(e)));
            let h = hub.clone();
            v.on_review(Box::new(move |op, req| h.viewer(op, req)));
        }
    }
    // (a watch with no terminal and no one using it ends itself)
    idle_end(
        !std::io::IsTerminal::is_terminal(&std::io::stdin())
            && lsp.as_ref().is_none_or(|l| !l.editor()),
        view.as_ref()
            .map(|v| Box::new(v.clients_handle()) as Box<dyn Fn() -> usize + Send>),
        lsp.clone(),
        &tx,
        ui,
    );
    // (the viewer's reads, answered off this loop)
    let reads = view.as_ref().map(|v| ReadsWorker::start(v.viewer()));
    // (what the viewer and the editor asked, taken together)
    let take_asks = || {
        let mut a = view.as_ref().map(|v| v.take_asks()).unwrap_or_default();
        a.extend(lsp.as_ref().map(|l| l.take_asks()).unwrap_or_default());
        a
    };
    let owned = |f: &str| lsp.as_ref().is_some_and(|l| l.owns(f));
    let ours: Ours = Arc::default();
    // (kept for the session's life: dropping it stops the events)
    let config = Wanted::config_of(&t.config_files);
    let wanted: WantedRef = Arc::new(Mutex::new(Wanted {
        config: config.clone(),
        ..Wanted::default()
    }));
    let (w, skipped) =
        watcher(&root, wanted.clone(), ours.clone(), tx.clone()).unwrap_or_else(|e| {
            ui.error(&format!("can't watch {}: {e}", root.display()));
            crate::attach::forget();
            std::process::exit(crate::EXIT_INTERNAL);
        });
    // (what of the folder can't be read: said once, the rest watched)
    if !skipped.is_empty() {
        ui.note(&skipped_line(&root, &skipped));
    }
    let watching = RefCell::new(Watching {
        w,
        root: canonical(&root),
        outside: HashSet::new(),
    });
    // (the settings' files outside the folder, watched from the start)
    watching.borrow_mut().add(
        &wanted.lock().unwrap_or_else(PoisonError::into_inner),
        std::time::SystemTime::now(),
    );
    // (the main file written since it was read, before the watcher ran: no
    // event will say so. A save that ended as the watch started (the file
    // truncated, then filled) had the target resolved on its empty text,
    // plain TeX, and the watch built that for good)
    if let Some((was, p)) = &t.main_read
        && modern::stamp(p).as_ref() != Some(was)
    {
        let _ = tx.send((Instant::now(), Event::ReadEarly));
    }
    let raw = !on_stdio && !ui.json && keys::raw();
    let building = kept.building.clone();
    let at_wait = kept.waiting.clone();
    let told = kept.told.clone();
    // (standard input read by the first session's thread, for them all)
    if !std::mem::replace(&mut kept.reading, true) {
        let tx = tx.clone();
        let here = Here {
            ui: ui.clone(),
            url: view
                .as_ref()
                .filter(|_| t.viewer.is_none())
                .map(|v| v.url().to_owned()),
            building: building.clone(),
            waiting: at_wait.clone(),
            told: told.clone(),
            target: t.clone(),
            asking: kept.asking.clone(),
            out: kept.out.clone(),
        };
        // (SIGINT, SIGTERM, SIGHUP: as `q`, [`keys::take_signals`])
        {
            let (tx, here) = (Mutex::new(tx.clone()), Mutex::new(here.clone()));
            keys::on_quit_signal(Box::new(move || {
                let here = here.lock().unwrap_or_else(PoisonError::into_inner).clone();
                if !here.answer(Key::Quit) {
                    let _ = tx
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .send((Instant::now(), Event::Key(Key::Quit)));
                }
            }));
        }
        match lsp.as_ref().filter(|_| on_stdio) {
            // (the editor's `exit`, or its end: as `q`)
            Some(l) => l.serve(Box::new(move || {
                if !here.answer(Key::Quit) {
                    let _ = tx.send((Instant::now(), Event::Key(Key::Quit)));
                }
            })),
            None => {
                std::thread::Builder::new()
                    .name("phitex-watch-stdin".into())
                    .spawn(move || read_keys(&tx, raw, &here))
                    .expect("a thread");
            }
        }
    }
    // (the build's thread's end, sent to the loop that waits on it)
    let built = Mutex::new(tx.clone());
    // (the exact file's write when idle, on a thread of its own, says
    // when it is done)
    let compacted = tx.clone();
    // (files changed before their folder outside the watch's was watched, told after a build)
    let late_tx = tx.clone();
    drop(tx);
    if raw {
        ui.keys(keys::BAR);
    }
    let last = RefCell::new(Last::default());
    // (the last build when nothing is written: what the way out writes on a yes)
    let unwritten: RefCell<Option<session::Report>> = RefCell::new(None);
    // (the last two builds' PDFs, for `phitex session png`)
    let shots: RefCell<Shots> = RefCell::default();
    let asking = kept.asking.clone();
    // (the way out: it ends the process, unless the question it asks is
    // answered c, cancel: then it returns and the watch goes on)
    let quit = |ui: &Ui, s: &mut Session, rx: Option<&mut mpsc::Receiver<(Instant, Event)>>| {
        // (nothing written while watching: asked whether to write the PDF
        // now, where a person is at the terminal; an editor's or a pipe's
        // way out writes nothing)
        // (a signal's way out asks nothing: no one may be there to answer)
        // (`watch-ask-write` off: nothing asked, nothing written; `-y` still writes)
        let ask = o.no_confirm || ask_write.get();
        let pending = if ask {
            unwritten.borrow_mut().take()
        } else {
            None
        };
        if let (Some(rx), Some(r)) = (rx.filter(|_| raw && keys::signalled().is_none()), pending) {
            ui.finish();
            // (`--no-confirm`: yes, unasked)
            let yes = o.no_confirm
                || {
                    asking.store(true, Ordering::Relaxed);
                    // (the keys, then how not to be asked again: said above
                    // the question, cut at words to the terminal's width)
                    let cols = keys::width().unwrap_or(100);
                    let hints = [
                        format!(
                            "w (or y): write {}.pdf here and quit · n, Enter: quit, nothing written · c: keep watching · Ctrl-C: quit",
                            s.job.jobname
                        ),
                        "not asked again: phitex config watch-write on (write after every build) · phitex config watch-ask-write off (never write) · -y (write, unasked)".to_owned(),
                    ];
                    for h in &hints {
                        for l in crate::ui::wrap(h, cols) {
                            ui.line(&st.dim(&l));
                        }
                    }
                    // (the cursor after the question, where the key is typed; the
                    // key said after it and the line ended, so what follows, the
                    // files written or the shell's prompt, starts a line)
                    let synctex = if t.synctex {
                        " and its .synctex.gz"
                    } else {
                        ""
                    };
                    ui.ask(&format!(
                        "write {}.pdf{synctex} here? [w/N, c: keep watching]",
                        s.job.jobname
                    ));
                    let answer = loop {
                        match rx.recv() {
                            Ok((_, Event::Key(Key::Other('y' | 'Y') | Key::Warnings))) => {
                                break Some('y');
                            }
                            // (c: the quit taken back, the watch goes on)
                            Ok((_, Event::Key(Key::Clear))) => break Some('c'),
                            Ok((_, Event::Key(_))) => break Some('n'),
                            Err(_) => break None,
                            Ok(_) => {}
                        }
                    };
                    ui.answered(answer.map(|a| match a {
                        'y' => "y",
                        'c' => "c: watching on",
                        _ => "n",
                    }));
                    asking.store(false, Ordering::Relaxed);
                    if answer == Some('c') {
                        // (what the way out took back, kept for the next one)
                        *unwritten.borrow_mut() = Some(r);
                        if raw {
                            ui.keys(keys::BAR);
                        }
                        return;
                    }
                    answer == Some('y')
                };
            if yes {
                // (a layout no file holds, the viewer's: its exact file)
                let mut r = r;
                if r.out.pdf.is_empty()
                    && let Some(l) = r.out.layout.take()
                {
                    match l.exact() {
                        Ok(b) => r.out.pdf = b,
                        Err(e) => ui.error(&format!("{e}")),
                    }
                }
                match s.write(&r, r.pages() > 0) {
                    Ok(w) => {
                        for (p, _) in &w.files {
                            ui.line(&st.dim(&format!("wrote {}", p.display())));
                        }
                    }
                    Err(e) => ui.error(&e),
                }
                match s.write_synctex() {
                    Ok(Some((p, _))) => ui.line(&st.dim(&format!("wrote {}", p.display()))),
                    Ok(None) => {}
                    Err(e) => ui.error(&e),
                }
            }
        }
        // (the records the builds changed, stored before the watch ends;
        // the exact PDF file and, with `--log`, the log)
        crate::review::hub().end();
        s.flush_records();
        // (the persisted graph, `graph`, docs/spec-persisted-graph.md
        // step 3: saved as the watch ends, its build quiet)
        let _ = s.save_graph();
        s.flush_runs(&|| false);
        modern::graph_notes(s, o, ui);
        if let Some(u) = &s.updates()
            && let Err(e) = session::compact(u)
        {
            ui.error(&e);
        }
        if o.log
            && let Err(e) = s.write_log()
        {
            ui.error(&e);
        }
        // (a SyncTeX file the watch left for idle, written before it ends)
        if let Err(e) = s.write_synctex() {
            ui.error(&e);
        }
        ui.finish();
        keys::restore();
        if let Some(l) = farewell(st, &last.borrow()) {
            ui.line(&l);
        }
        modern::cache_summary(t, ui);
        crate::attach::forget();
        std::process::exit(crate::lsp::exit_status());
    };
    // (the status line: the last build and the browsers watching)
    let show = |ui: &Ui, l: &Last| {
        let sep = " · ";
        let mut parts = vec![main_rel.clone()];
        if let Some((b, _)) = &l.build {
            parts.push(b.clone());
            if let Some(d) = l.screen {
                parts.push(if l.screen_first {
                    format!("⚡ {} {}", l.screen_word, ms(d))
                } else {
                    format!("⚡ {} to the screen", ms(d))
                });
            }
        }
        if view.is_some() {
            parts.push(match l.viewers {
                0 => "no viewer open".to_owned(),
                1 => "1 viewer".to_owned(),
                n => format!("{n} viewers"),
            });
        }
        ui.status(Some(&parts.join(sep)), l.build.as_ref().map(|b| b.1));
    };
    // (the editor's buffers, as Unicode text, by file name)
    let mut edits = Edits::new(&main_rel, &main_file);
    // (the editor's buffers as the last session had them: a new session (a
    // clean rebuild, the settings changed) builds what the editor shows,
    // not the disk's older text, and the editor's next change, a range of
    // its buffer, lands where it was made)
    if let Some(l) = &lsp {
        for (file, text) in l.buffers() {
            let _ = edits.apply(&mut s, None, Ask::SetFile { file, text });
        }
    }
    let mut builds = 0usize;
    // (`--report`: the session's account, written again after each build)
    let mut account = o.report.map(|full| crate::report::Report::new(t, o, full));
    // (the last output written without errors, and its PDF for the viewer)
    let mut last_pdf = None;
    // (the viewer's PDF as update sections, its exact file made when idle)
    let view_file = RefCell::new(phitex_live::watch::ViewFile::default());
    // (the viewer's diagnostics and the evaluation they were made of,
    // `Report::settled`)
    let last_diags: RefCell<Option<((u64, u64), Vec<serde_json::Value>)>> = RefCell::new(None);
    let mut last_hashes: Vec<u64> = Vec::new();
    // (`viewer = "zathura"`: --open starts it on the output, once)
    let open_cmd = t.viewer.clone().filter(|_| o.open);
    let mut started = false;
    // (`since`: when the change came; none for the cold build)
    // (`meanwhile`: called again and again while the build runs, on this
    // thread: the build runs on one of its own and sends `Event::Built`
    // as it ends, which `meanwhile` answers with true)
    // (`r`: the files the builds read, how many were checked, how many
    // had changed and were read again, and the time the check took; told
    // with the build it asked for)
    let reread: Cell<Option<(phitex_live::session::Reread, Duration)>> = Cell::new(None);
    // (the evaluation the last build's result was of: a build that ran
    // none says so)
    let last_settled: Cell<Option<(u64, u64)>> = Cell::new(None);
    let busy: RefCell<Busy> = RefCell::default();
    let mut rebuild = |s: &mut Session,
                       why: &str,
                       since: Option<Instant>,
                       meanwhile: &mut (dyn FnMut() -> bool + Send)| {
        builds += 1;
        let asked_reread = reread.take();
        let began = Instant::now();
        // (the change's wait before this build, by what the loop did)
        let before = since.map(|t| busy.borrow().waited(t));
        if let Some(t) = since
            && !phitex_tex::timeline::active()
        {
            phitex_tex::timeline::begin_at(t);
        }
        phitex_tex::timeline::lap("watch: the build begins");
        if let (Some(t), true) = (since, phitex_tex::tex_time()) {
            eprintln!(
                "watch phases: build {builds} starts {:?} after its change",
                t.elapsed()
            );
        }
        {
            let mut l = last.borrow_mut();
            l.builds = builds;
            if builds == 1 {
                l.began = Some(Instant::now());
            }
        }
        status.take();
        building.store(true, Ordering::Relaxed);
        told.store(false, Ordering::Relaxed);
        if let Some(l) = &lsp {
            l.building();
        }
        if let Some(v) = &view {
            v.building(true);
        }
        if let Some(rw) = &reads {
            rw.building();
        }
        let spin = ui.spin(
            format!("{what}: build {builds} ({})", crate::ui::said_why(why)),
            status.clone(),
        );
        // (`--json`: the build has its text and evaluates from here; an
        // edit of the main file from now on is offered to it. Its count is
        // `builds`: a reader waiting for a build's result by `build` is not
        // answered by its start)
        ui.event(&json!({"event": "started", "builds": builds, "why": why}));
        // (a build that fails inside the engine — a panic: the pieces did
        // not settle — is reported, and the watch goes on waiting)
        // (the build on this thread, the same one every build: what the
        // engine keeps per thread, its tables and caches, stays warm from
        // one build to the next; the events taken meanwhile on a helper)
        let ran = std::thread::scope(|sc| {
            let pump = sc.spawn(|| while !meanwhile() {});
            // (a folder watch's sessions build one at a time)
            let turn = turn(ui, view.as_ref());
            let r = crate::ui::catch(|| s.build());
            drop(turn);
            let _ = built
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send((Instant::now(), Event::Built));
            let _ = pump.join();
            r
        });
        // (the records the build changed, stored as it settles: a no-op
        // unless a load changed them)
        phitex_tex::timeline::lap("watch: the build's thread ended");
        s.flush_records();
        phitex_tex::timeline::lap("watch: the records stored");
        // (the persisted graph's load at the first build, or why not)
        modern::graph_notes(s, o, ui);
        // (an edit the build took while it ran: timed from it)
        let since = match (since, s.absorbed_at()) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let mut r = match ran {
            Ok(r) => {
                spin.built(r.pages(), &r.out.pages_changed);
                r
            }
            Err(m) => {
                spin.done();
                building.store(false, Ordering::Relaxed);
                ui.failed(
                    &format!("build {builds} ({})", crate::ui::said_why(why)),
                    &m,
                );
                let first = m.lines().next().unwrap_or("the engine panicked");
                ui.event(
                    &json!({"event": "failed", "build": builds, "why": why, "message": first}),
                );
                let b = Built {
                    pdf: last_pdf.clone(),
                    hashes: last_hashes.clone(),
                    history: 2,
                    ms: 0.0,
                    since_ms: None,
                    origins: None,
                    changed: None,
                    diagnostics: Some(vec![
                        json!({"severity": "error", "code": "engine", "message": first}),
                    ]),
                    parts: serde_json::Map::new(),
                    unfinished: true,
                };
                if let Some(v) = &view {
                    v.built(&b);
                    v.building(false);
                }
                if let Some(rw) = &reads {
                    rw.ended();
                    if rw.wants() {
                        rw.built(s.reads());
                    }
                }
                if let Some(l) = &lsp {
                    l.built(&b);
                }
                let mut l = last.borrow_mut();
                l.build = Some((format!("build {builds} failed in the engine"), false));
                show(ui, &l);
                busy.borrow_mut().did("the last build", began);
                return;
            }
        };
        phitex_tex::timeline::lap("watch: the build's thread joined");
        let failed = !r.out.errors.is_empty();
        // (an edit's diagnostics at their places left for when the editing
        // pauses, unless they are the last build's, of the same evaluation)
        let same_eval =
            matches!((&*last_diags.borrow(), r.settled), (Some((k, _)), Some(now)) if *k == now);
        let pending = r.diagnostics_pending && !same_eval;
        diags_due.set(pending.then_some(r.settled));
        // (`PHITEX_TEX_TIME`: the watch's own time after the build)
        let tw = std::time::Instant::now();
        status.set("writing files");
        // (the watcher waits on the lock while the files are written, then
        // knows them as the watch's own)
        let mut mine = ours.lock().unwrap_or_else(PoisonError::into_inner);
        // (every build writes the output pdfTeX would for its input, errors
        // or not: the pages shipped; none when nothing was shipped, the
        // last file kept, never pdfTeX's file of no bytes)
        // (an engine failure, `Report::internal`: nothing written, the
        // last good build's files kept)
        let written = match if r.internal.is_some() || !writing {
            Err(String::new())
        } else {
            s.write(&r, r.pages() > 0)
        } {
            Ok(w) => {
                let ours = &mut *mine;
                let top = root.canonicalize().unwrap_or_else(|_| root.clone());
                for (p, h) in &w.files {
                    let p = p.canonicalize().unwrap_or_else(|_| root.join(p));
                    // (the folders it went into below the root, made by
                    // this write or not: a folder's own event, minted's
                    // `_minted/` made, is the watch's, no source changed;
                    // what changes in it comes as its files' events)
                    for d in p.ancestors().skip(1) {
                        if d == top || !d.starts_with(&top) {
                            break;
                        }
                        ours.insert(d.to_path_buf(), tex::ANY_BYTES);
                    }
                    ours.insert(p, *h);
                }
                w.main
            }
            Err(e) => {
                if !e.is_empty() {
                    ui.error(&e);
                }
                None
            }
        };
        drop(mine);
        // (an idle point after every build: the exact file written there
        // when it is not, and said to be on disk either way)
        idle_since.set(Some(Instant::now()));
        graph_due.set(Some(Instant::now()));
        phitex_tex::timeline::lap("watch: files written (the PDF, the log, the aux files)");
        if phitex_tex::tex_time() {
            eprintln!(
                "watch phases: build {:?}, files written {:?}",
                r.wall,
                tw.elapsed()
            );
        }
        status.set("");
        if let Some(out) = &written {
            last.borrow_mut().good = Some(out.clone());
        }
        // (the build's problems and PDF kept for the editors whether or not
        // one is connected: one that attaches later is given them at once)
        if view.is_some() || lsp.is_some() {
            // (a layout: the viewer's file brought to it, its last bytes
            // and the objects that changed, nothing read from disk; the
            // same: that PDF kept)
            phitex_tex::timeline::lap("watch: before the viewer's PDF");
            // (an engine failure's pages are a pass's on the way: the last
            // build's shown still, `Built::unfinished`)
            let unfinished = r.internal.is_some();
            if view.is_some() && !unfinished {
                let mut vf = view_file.borrow_mut();
                match phitex_live::watch::viewer_pdf(s, &r, Some(&mut vf), || {
                    written.as_ref().and_then(|p| std::fs::read(p).ok())
                }) {
                    Ok(p) => last_pdf = p,
                    Err(e) => {
                        ui.warning(&format!("the viewer's PDF: {e}"));
                        last_pdf = None;
                    }
                }
            }
            let log = s
                .job
                .out_dir
                .join(format!("{}.log", s.job.jobname))
                .display()
                .to_string();
            phitex_tex::timeline::lap("watch: the viewer's PDF");
            status.set("viewer");
            if !unfinished {
                last_hashes.clone_from(&r.out.page_hashes);
            }
            let mut b = Built {
                pdf: last_pdf.clone(),
                hashes: last_hashes.clone(),
                history: r.history(),
                ms: r.wall.as_secs_f64() * 1e3,
                since_ms: since.map(|t| t.elapsed().as_secs_f64() * 1e3),
                origins: None,
                changed: None,
                diagnostics: if same_eval {
                    // (the evaluation the last build's were made of: the
                    // viewer has them, none made, copied or compared
                    // again; an editor is given them below)
                    None
                } else if pending {
                    // (made when the editing pauses: the last ones shown
                    // meanwhile, its errors with them at once)
                    (!r.out.errors.is_empty()).then(|| {
                        phitex_live::watch::with_last_warnings(
                            diagnostics(s, &r, &log),
                            last_diags.borrow().as_ref().map_or(&[][..], |x| &x.1),
                        )
                    })
                } else {
                    let d = diagnostics(s, &r, &log);
                    *last_diags.borrow_mut() = r.settled.map(|k| (k, d.clone()));
                    Some(d)
                },
                parts: {
                    let mut p = Built::parts_of(s, &r);
                    if let Some(w) = &before {
                        p.insert(
                            "waited".into(),
                            w.iter()
                                .map(|(k, d)| json!([k, d.as_secs_f64() * 1e3]))
                                .collect(),
                        );
                    }
                    p
                },
                unfinished,
            };
            phitex_tex::timeline::lap("watch: the viewer's build (its diagnostics, parts)");
            if let Some(v) = &view {
                v.built(&b);
                v.building(false);
            }
            if let Some(rw) = &reads {
                rw.ended();
                if rw.wants() {
                    rw.built(s.reads());
                }
            }
            phitex_tex::timeline::lap("watch: the viewers told");
            if let Some(l) = &lsp {
                // (the language server's none says "made later": it is
                // given the last ones, and sends only what changed,
                // `Server::publish`)
                if same_eval {
                    b.diagnostics = last_diags.borrow().as_ref().map(|x| x.1.clone());
                }
                // (what phitex.savePdf copies: the PDF file, else a DVI's
                // PDF made for the viewer; set before the build is told
                // ready, which an editor may answer with phitex.savePdf at
                // once, on the LSP's own thread: told first, it was asked
                // before the PDF was set, "no PDF yet", cli's
                // watch_lsp_commands on gate 41348842123)
                let pdf = match &written {
                    Some(p) if p.extension().is_some_and(|e| e == "pdf") => {
                        Some(crate::lsp::Pdf::File(p.clone()))
                    }
                    // (no file written: the exact file of the layout, made
                    // when asked, not the viewer's update sections)
                    _ => match &r.out.layout {
                        Some(l) => Some(crate::lsp::Pdf::Layout(l.clone())),
                        None => last_pdf.clone().map(crate::lsp::Pdf::Bytes),
                    },
                };
                if pdf.is_some() {
                    l.set_pdf(pdf);
                }
                l.built(&b);
            }
            // (the review's record of it: what it read, its problems; a
            // `wait` answered by it, the notes moved)
            let w = s.watched();
            phitex_tex::timeline::lap("watch: the files the build read");
            // (the record's lists made on the review's thread)
            let (n, ok, pages, ms) = (builds, !failed, r.pages(), r.wall.as_secs_f64() * 1e3);
            let (errors, diags) = (r.out.errors.clone(), b.diagnostics.clone());
            let main = (main_rel.clone(), s.source(&main_rel));
            let pdf = written.as_ref().map(|p| p.display().to_string());
            let why_built = why.to_owned();
            let changed = r.out.pages_changed.clone();
            let _ = hub_tx.send(Box::new(move |hub| {
                let found: HashSet<String> = w
                    .paths
                    .iter()
                    .map(|p| p.to_string_lossy().trim_start_matches("./").to_owned())
                    .collect();
                let missing = w
                    .names
                    .iter()
                    .filter(|n| {
                        let n = n.trim_start_matches("./");
                        !found.contains(n) && !found.contains(&format!("{n}.tex"))
                    })
                    .flat_map(|n| {
                        let n = n.trim_start_matches("./").to_owned();
                        let tex = (Path::new(&n).extension().is_none()).then(|| format!("{n}.tex"));
                        std::iter::once(n).chain(tex)
                    })
                    .collect();
                hub.built(crate::review::BuildFacts {
                    n,
                    ok,
                    pages,
                    ms,
                    errors,
                    main,
                    paths: w
                        .paths
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect(),
                    missing,
                    diags_pending: pending,
                    // (pending: its errors at once, the last warnings with them)
                    diags,
                    pdf,
                    why: why_built,
                    changed,
                });
            }));
            status.set("");
            phitex_tex::timeline::lap("watch: the review given the build");
        }
        spin.done();
        building.store(false, Ordering::Relaxed);
        // (the place edited: the main file's first changed line)
        let place = match r.edit_line {
            Some(l) => why
                .split(", ")
                .map(|w| {
                    if w == main_rel || w == format!("{main_rel} (editor)") {
                        format!("{main_rel}:{l}")
                    } else {
                        w.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join(", "),
            None => crate::ui::said_why(why),
        };
        let nodes = r.runs.last().map_or(0, |x| x.commands_run);
        let evaluated = r.settled.is_none() || last_settled.replace(r.settled) != r.settled;
        let changed = &r.out.pages_changed;
        // (a save that changed nothing the build reads (vim writes twice)
        // keeps the last change's time to the screen)
        let noop = !failed && builds > 1 && nodes == 0 && changed.is_empty();
        let tpl = std::time::Instant::now();
        // (pending: no errors, and the last warnings counted until they
        // are made again, said to be updating)
        let placed = if pending {
            (
                crate::problems::shown_count(&r.diagnostics, false),
                last.borrow().placed.1,
            )
        } else if same_eval && r.diagnostics_pending {
            last.borrow().placed
        } else {
            (
                crate::problems::shown_count(&r.diagnostics, false),
                crate::problems::shown_count(&r.diagnostics, true),
            )
        };
        phitex_tex::timeline::lap("watch: problems placed");
        if phitex_tex::tex_time() {
            eprintln!("watch phases: problems placed {:?}", tpl.elapsed());
        }
        let warnings: usize = if pending || (same_eval && r.diagnostics_pending) {
            placed.1
        } else if r.diagnostics.is_empty() {
            crate::warnings::summarize(&r.log_text())
                .iter()
                .map(|w| w.1)
                .sum()
        } else {
            placed.1
        };
        last.borrow_mut().placed = placed;
        let live = r.runs.last().map_or(0, |x| x.live);
        // (aligned columns: what changed, the work, the time; then the
        // speed against the cold build, parallelism when there was some,
        // the warnings)
        let mut facts = Vec::new();
        if failed {
            let n = r.out.errors.len();
            facts.push(st.red(&format!("{n} error{}", if n == 1 { "" } else { "s" })));
            let n = r.pages();
            facts.push(if n == 0 {
                "no PDF".to_owned()
            } else {
                format!("{n} page{}", if n == 1 { "" } else { "s" })
            });
        } else if noop {
            facts.push("unchanged".to_owned());
        } else {
            let n = r.pages();
            facts.push(if builds == 1 {
                format!("{n} page{}", if n == 1 { "" } else { "s" })
            } else if changed.is_empty() {
                "no page changed".to_owned()
            } else {
                format!(
                    "page{} {}",
                    if changed.len() == 1 { "" } else { "s" },
                    view::ranges(changed)
                )
            });
            // (the engine's pieces run: its counters, -vv)
            if ui.verbose > 1 {
                facts.push(if builds > 1 && live > 0 {
                    format!("{nodes}/{live} nodes")
                } else {
                    format!("{nodes} nodes")
                });
            }
        }
        let mut tail = Vec::new();
        let cold = last.borrow().cold;
        match cold {
            None if !failed => {
                let mut l = last.borrow_mut();
                l.cold = Some(r.wall);
                l.viewer_by_end = l.viewers > 0;
                drop(l);
                crate::star::built(&main_file, ui, on_stdio);
            }
            Some(c) if !failed && !noop => {
                last.borrow_mut().edits.push(r.wall);
                if let Some(x) = faster(c, r.wall) {
                    tail.push(st.green(&format!("{x} faster")));
                }
            }
            _ => {}
        }
        if let Some(p) = r
            .runs
            .last()
            .and_then(session::RunInfo::speedup)
            .filter(|&p| p >= 1.2)
        {
            tail.push(st.cyan(&format!("{p:.1}× parallel")));
        }
        if warnings > 0 && !pending {
            tail.push(st.yellow(&format!(
                "{warnings} warning{} (w)",
                if warnings == 1 { "" } else { "s" }
            )));
        }
        // (no page: no output, never a ✓)
        let mark = if failed {
            st.red(st.sym("✗", "failed:"))
        } else if r.pages() == 0 {
            st.yellow(st.sym("⚠", "no output:"))
        } else {
            st.green(st.sym("✓", "ok:"))
        };
        let sep = st.dim(st.sym(" · ", ", "));
        let mut out = format!(
            "{mark} {}  {}  {}  {}",
            pad(&builds.to_string(), 2, true),
            pad(&st.cyan(&place), 10, false),
            pad(&facts.join(&sep), 26, false),
            pad(&st.bold(&ms(r.wall)), 9, true)
        );
        if !tail.is_empty() {
            out.push_str("  ");
            out.push_str(&tail.join("  "));
        }
        ui.line(out.trim_end());
        // (for `s`: the build's phases, its reuse, its parallelism; the
        // phases kept for the viewer's stats too)
        let phases = status.take();
        {
            let mut rows = Vec::new();
            if builds > 1 && live > 0 {
                let kept = live.saturating_sub(usize::try_from(nodes).unwrap_or(live));
                rows.push((
                    "reuse".to_owned(),
                    format!("{kept}/{live} nodes kept ({}%)", kept * 100 / live.max(1)),
                ));
            } else {
                rows.push(("nodes".to_owned(), format!("{nodes} run")));
            }
            if let Some((
                phitex_live::session::Reread {
                    checked, changed, ..
                },
                d,
            )) = &asked_reread
            {
                let (checked, changed, d) = (*checked, *changed, *d);
                rows.push((
                    "files".to_owned(),
                    format!(
                        "{checked} checked in {}, {}",
                        ms(d),
                        match changed {
                            0 => "none changed".to_owned(),
                            1 => "1 changed".to_owned(),
                            n => format!("{n} changed"),
                        }
                    ),
                ));
            }
            for (name, d) in &phases {
                rows.push((name.clone(), ms(*d)));
            }
            if let Some(x) = r.runs.last() {
                // (how parallel the build was, in three facts: the cores
                // its runs kept busy on average, the runs made for the
                // nodes that ran (more runs than nodes: steps run ahead of
                // their inputs and run again), and the time of the runs
                // thrown away; a build too short to measure says its
                // threads and runs)
                let mut p = match x.speedup().filter(|_| x.engine_wall.as_millis() >= 50) {
                    Some(c) => format!("{c:.1} of {} cores busy", x.threads),
                    None => format!(
                        "{} thread{}",
                        x.threads,
                        if x.threads == 1 { "" } else { "s" }
                    ),
                };
                if x.runs > 0 {
                    #[allow(clippy::cast_precision_loss, reason = "a ratio for display")]
                    let k = x.runs as f64 / x.commands_run.max(1) as f64;
                    p.push_str(&format!(" · {} runs, {} nodes", x.runs, x.commands_run));
                    if k >= 1.05 {
                        p.push_str(&format!(" ({k:.1}×)"));
                    }
                }
                if !x.wasted.is_zero() && !x.busy.is_zero() {
                    p.push_str(&format!(" · {} of {} redone", ms(x.wasted), ms(x.busy)));
                }
                rows.push(("parallel".to_owned(), p));
                if x.rss_kb > 0 {
                    #[allow(clippy::cast_precision_loss, reason = "a display of bytes")]
                    let gb = |b: u64| -> String {
                        let g = b as f64 / f64::from(1u32 << 30);
                        if g >= 1.0 {
                            format!("{g:.1} GB")
                        } else {
                            format!("{:.0} MB", b as f64 / f64::from(1u32 << 20))
                        }
                    };
                    rows.push((
                        "memory".to_owned(),
                        format!(
                            "{} resident · {} values · {} collection{}",
                            gb(x.rss_kb << 10),
                            gb(x.values_bytes),
                            x.collections,
                            if x.collections == 1 { "" } else { "s" }
                        ),
                    ));
                }
                if x.batches > 0 {
                    rows.push((
                        "batches".to_owned(),
                        format!(
                            "{} · {} of one job · largest {}",
                            x.batches, x.batches_inline, x.max_batch
                        ),
                    ));
                }
                if x.max_ready > 0 {
                    rows.push((
                        "ready".to_owned(),
                        format!("at most {} a step", x.max_ready),
                    ));
                }
                let [bounded, any, viol, undecl, stops, waits] = x.hints;
                if bounded + any > 0 {
                    let red = |n: u64, what: &str| {
                        let t = format!("{n} {what}");
                        if n > 0 { st.red(&t) } else { t }
                    };
                    rows.push((
                        "hints".to_owned(),
                        format!(
                            "{bounded} bounded · {any} any · {} · {} · {stops} stops · {waits} waits",
                            red(viol, "violations"),
                            red(undecl, "undeclared")
                        ),
                    ));
                }
                if x.speculations > 0 {
                    rows.push((
                        "ahead".to_owned(),
                        format!(
                            "{} run ahead · {} confirmed · {} run again · {} out of fuel",
                            x.speculations, x.confirmations, x.mispredictions, x.fuel_outs
                        ),
                    ));
                }
            }
            let head = format!(
                "{}  {}  {}",
                st.bold(&format!("build {builds}")),
                st.cyan(&place),
                st.bold(&ms(r.wall))
            );
            last.borrow_mut().summary = tree(st, head, &rows);
        }
        // (what `s` shows, as one object, for every build, a build that
        // changed no page too: the viewer's "Copy debug info")
        let build_info = build_stats(t, s, &r, builds, why, &phases);
        if let Some(v) = &view {
            v.stats(&build_info);
        }
        // (the panels `s` and `w` pinned: shown after every build, so the
        // keys need not be pressed again)
        {
            let l = last.borrow();
            if l.pin_summary {
                for line in &l.summary {
                    ui.line(line);
                }
            }
            if l.pin_warnings && !pending {
                show_warnings(ui, st, s, &l);
            }
        }
        phitex_tex::timeline::lap("watch: the build's line and summary");
        ui.event(&json!({
            "event": "build",
            "build": builds,
            "why": why,
            "notes": r.notes,
            "edit": r.edit_line.map(|l| format!("{main_rel}:{l}")),
            "ok": !failed,
            "output": written.as_ref().map(|p| p.display().to_string()),
            "pages": r.pages(),
            "pages_changed": changed,
            "nodes_run": nodes,
            // (whether the build evaluated anything: none when nothing it
            // reads changed, `r` or a file saved with its bytes)
            "evaluated": evaluated,
            // (the change's wait before the build began, by what the
            // watch did meanwhile, `Busy::waited`)
            "waited": before.as_ref().map(|w| w.iter().map(|(k, d)| json!([k, d.as_secs_f64() * 1e3])).collect::<Vec<_>>()),
            // (`r`: the files checked, those changed and read again)
            // (and the check's time by kind: the keys of the files found,
            // a stat each, and the lookups of the names not found)
            "reread": asked_reread.map(|(r, d)| json!({
                "checked": r.checked,
                "changed": r.changed,
                "ms": d.as_secs_f64() * 1e3,
                "looked_up": r.looked_up,
                "keys_ms": r.keys.as_secs_f64() * 1e3,
                "lookups_ms": r.lookups.as_secs_f64() * 1e3,
                // (what the two took: the paths keyed and the names looked
                // up, in order)
                "found": r.found.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                "absent": r.absent,
            })),
            // (runs in all, a node run again counted again: past
            // nodes_run, the work an edit did again)
            "runs": r.runs.last().map(|x| x.runs),
            "rounds": r.runs.last().map(|x| x.rounds),
            "absorbed": r.runs.last().map(|x| x.absorbed),
            "parallel": r.runs.last().map(|x| json!({
                "threads": x.threads,
                "busy_ms": x.busy.as_secs_f64() * 1e3,
                "engine_ms": x.engine_wall.as_secs_f64() * 1e3,
                "critical_path": x.critical_path,
                "peak_running": x.peak_running,
                "batches": x.batches,
                "batches_inline": x.batches_inline,
                "max_batch": x.max_batch,
                "hints": {
                    "bounded": x.hints[0],
                    "any": x.hints[1],
                    "violations": x.hints[2],
                    "undeclared": x.hints[3],
                    "stops": x.hints[4],
                    "pending_waits": x.hints[5],
                },
                "max_ready": x.max_ready,
                "speculation": {
                    "run": x.speculations,
                    "confirmed": x.confirmations,
                    "mispredicted": x.mispredictions,
                    "fuel_outs": x.fuel_outs,
                },
            })),
            "wall_ms": r.wall.as_secs_f64() * 1e3,
            "stats": build_info,
            "errors": r.out.errors,
            // (none yet: the `diagnostics` event says them when made)
            "diagnostics": (!pending).then(|| r.engine_diagnostics()),
        }));
        phitex_tex::timeline::lap("watch: the build event written");
        let trep = std::time::Instant::now();
        let tevent = trep;
        modern::report(
            t,
            s,
            &r,
            written.as_deref(),
            &Options {
                quiet: true,
                ..Options::default()
            },
            ui,
            false,
        );
        if phitex_tex::tex_time() {
            eprintln!("watch phases: report {:?}", trep.elapsed());
        }
        if let Some(a) = account.as_mut() {
            // (a watch's builds lay no log out: made here, for the report)
            a.build(s, &r, why, &s.transcript());
            match a.write(s, t) {
                Ok(p) if builds == 1 => ui.line(&format!(
                    "report: {} (written again after each build) · file an issue: {}",
                    p.display(),
                    crate::report::ISSUES
                )),
                Ok(_) => {}
                Err(e) => ui.warning(&format!("the report: {e}")),
            }
        }
        // (the status line: the build's facts, without the colours)
        let mut brief = vec![format!("build {builds}")];
        if failed {
            let n = r.out.errors.len();
            brief.push(format!("{n} error{}", if n == 1 { "" } else { "s" }));
        } else {
            let n = r.pages();
            brief.push(format!("{n} page{}", if n == 1 { "" } else { "s" }));
        }
        brief.push(ms(r.wall));
        if pending {
            brief.push(WARNINGS_UPDATING.to_owned());
        } else if warnings > 0 {
            brief.push(format!(
                "{warnings} warning{}",
                if warnings == 1 { "" } else { "s" }
            ));
        }
        {
            let mut l = last.borrow_mut();
            if !noop {
                l.screen = None;
            }
            l.build = Some((brief.join(" · "), !failed));
            l.problems = Some((r.out.errors.clone(), r.log_text()));
            show(ui, &l);
        }
        // (--open with a viewer program: started on the first output)
        let good = last.borrow().good.clone();
        if let (Some(cmd), Some(out), false) = (&open_cmd, &good, started) {
            started = true;
            if let Err(e) = view::open_with(cmd, out) {
                ui.warning(&format!("can't start {cmd}: {e}"));
            }
        }
        phitex_tex::timeline::lap("watch: after the event (report, status)");
        if phitex_tex::tex_time() {
            eprintln!("watch phases: after the event {:?}", tevent.elapsed());
        }
        // (pending, or the same evaluation's: the last ones kept until
        // made; a pending build's errors for `p`)
        let kept = same_eval && r.diagnostics_pending;
        if if pending { failed } else { !kept } {
            last.borrow_mut().diags = std::mem::take(&mut r.diagnostics);
        }
        shots.borrow_mut().keep(builds, &r);
        // (nothing written: the last build kept, for the way out's question)
        if writing {
            drop(r);
        } else {
            *unwritten.borrow_mut() = Some(r);
        }
        phitex_tex::timeline::lap("watch: the report dropped");
        // (the files a change of rebuilds: what this build read, their
        // folders outside the watch's watched too)
        let w = Wanted::of(s.watched(), &root, config.clone());
        let since = std::time::SystemTime::now()
            .checked_sub(began.elapsed())
            .unwrap_or(std::time::UNIX_EPOCH);
        let late = watching.borrow_mut().add(&w, since);
        if !late.is_empty() {
            let _ = late_tx.send((Instant::now(), Event::Files(late)));
        }
        *wanted.lock().unwrap_or_else(PoisonError::into_inner) = w;
        busy.borrow_mut().did("the last build", began);
        phitex_tex::timeline::end(&format!("build {builds}"));
    };
    // (what came while a build ran and it could not take: done after it)
    let mut held: VecDeque<(Instant, Event)> = VecDeque::new();
    let mut held_asks: Vec<Ask> = Vec::new();
    // (while the cold build runs: the main file changed on disk is sent
    // to it, everything held for after it)
    let cold_absorb = s.absorb();
    let mut cold_meanwhile = || {
        let Ok((at, e)) = recv_unique(&mut rx) else {
            return true;
        };
        if let Event::Built = e {
            return true;
        }
        if let Event::Files(ps) = &e
            && !owned(&main_rel)
            && ps
                .iter()
                .all(|p| p.strip_prefix(&root).unwrap_or(p) == Path::new(&main_rel))
            && let Ok(b) = std::fs::read(&main_file)
        {
            cold_absorb.send(&tex::chars(&b), at);
        }
        // (the editor's cursor shown at once, the pages streamed so far
        // following it; the rest of the asks held, in their order)
        if let Event::Asked = e {
            for a in take_asks() {
                match a {
                    Ask::Cursor {
                        file,
                        at,
                        word,
                        line,
                        select,
                    } => {
                        if let Some(v) = view.as_deref() {
                            v.cursor(&file, at, word, line, select);
                        }
                    }
                    other => held_asks.push(other),
                }
            }
        }
        held.push_back((at, e));
        false
    };
    rebuild(&mut s, "cold", None, &mut cold_meanwhile);
    // (a folder watch's session: paused while no tab shows it, what
    // changed meanwhile kept for when one does, `Event::Pause`)
    let mut paused = false;
    let mut deferred: Vec<String> = Vec::new();
    // (the diff against a past version, and what the viewer asked of it)
    let mut comparing: Option<crate::compare::Compare> = None;
    // (`phitex session compare`'s diff: the agent's own, beside the
    // viewer's, which it never switches)
    let mut agent_cmp: Option<crate::compare::Compare> = None;
    let mut diff_asks: Vec<Ask> = Vec::new();
    // (the diagnostics the last build left for later, made now: given to
    // the viewers and the editor, counted, said as an event)
    let late_diagnostics = |s: &Session| {
        let Some(key) = diags_due.take() else {
            return;
        };
        let ds = s.diagnostics_now();
        let placed = (
            crate::problems::shown_count(&ds, false),
            crate::problems::shown_count(&ds, true),
        );
        let engine = ds
            .iter()
            .filter(|d| d.severity == phitex_tex::Severity::Diagnostic)
            .count();
        if view.is_some() || lsp.is_some() {
            let d = phitex_live::watch::late_diagnostics(s, &ds);
            if let Some(v) = &view {
                v.set_diagnostics(&d);
            }
            if let Some(l) = &lsp {
                l.diagnostics(&d);
            }
            // (after the build's record, on the review's thread)
            let (n, given) = (last.borrow().builds, d.clone());
            let _ = hub_tx.send(Box::new(move |hub| hub.diagnostics(n, &given)));
            *last_diags.borrow_mut() = key.map(|k| (k, d));
        }
        let builds = {
            let mut l = last.borrow_mut();
            l.placed = placed;
            l.diags = ds;
            if let Some((b, _)) = l.build.as_mut() {
                let n = placed.1;
                let now = if n == 0 {
                    String::new()
                } else {
                    format!("{n} warning{}", if n == 1 { "" } else { "s" })
                };
                *b = b.replace(
                    &format!(" · {WARNINGS_UPDATING}"),
                    &if now.is_empty() {
                        now
                    } else {
                        format!(" · {now}")
                    },
                );
            }
            show(ui, &l);
            if l.pin_warnings {
                show_warnings(ui, st, s, &l);
            }
            l.builds
        };
        ui.event(&json!({
            "event": "diagnostics",
            "build": builds,
            "diagnostics": engine,
            "warnings": placed.1,
            "errors": placed.0,
        }));
    };
    // (no event for a while: the session is idle, the exact PDF file and,
    // with `--log`, the log written then; the records are stored as each
    // build settles)
    loop {
        // (nothing waits: the SyncTeX file, the pages' origins made for
        // it (each page's kept answer reused): never on the typing
        // path, dropped for the next build's when an edit comes first)
        if s.synctex_due() && held.is_empty() {
            match rx.try_recv() {
                Ok(e) => held.push_back(e),
                Err(mpsc::TryRecvError::Empty) => {
                    // (made page by page, given up between two pages once
                    // an event comes, a key too: a keystroke or a quit never
                    // waits for it; still due then, the pages made kept for
                    // the next try. The files' lock taken only to write it:
                    // the watcher's events reach the loop meanwhile)
                    let came: RefCell<Option<(Instant, Event)>> = RefCell::new(None);
                    let stop = |_between: bool| {
                        if came.borrow().is_some() {
                            return true;
                        }
                        match rx.try_recv() {
                            Ok(e) => {
                                *came.borrow_mut() = Some(e);
                                true
                            }
                            Err(mpsc::TryRecvError::Empty) => false,
                            Err(mpsc::TryRecvError::Disconnected) => true,
                        }
                    };
                    at_wait.store(true, Ordering::Relaxed);
                    let t0 = Instant::now();
                    let made = s.synctex_made_until(&stop);
                    at_wait.store(false, Ordering::Relaxed);
                    busy.borrow_mut().did("the SyncTeX file", t0);
                    if let Some(e) = came.into_inner() {
                        // (`PHITEX_TEX_TIME`: how long the event waited on it)
                        if std::env::var_os("PHITEX_TEX_TIME").is_some() {
                            eprintln!(
                                "synctex: given up for an event after {:?}, the event waited {:?}",
                                t0.elapsed(),
                                e.0.elapsed()
                            );
                        }
                        held.push_back(e);
                    } else if std::env::var_os("PHITEX_TEX_TIME").is_some() {
                        eprintln!("synctex: made in {:?}", t0.elapsed());
                    }
                    if let Some(Some(gz)) = made {
                        let mut mine = ours.lock().unwrap_or_else(PoisonError::into_inner);
                        match s.put_synctex(&gz) {
                            Ok((p, h)) => {
                                let p = p.canonicalize().unwrap_or_else(|_| root.join(&p));
                                mine.insert(p, h);
                            }
                            Err(e) => ui.error(&e),
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        // (then, nothing waiting still, the diagnostics left for later)
        if diags_due.get().is_some() && !s.synctex_due() && held.is_empty() {
            match rx.try_recv() {
                Ok(e) => held.push_back(e),
                Err(mpsc::TryRecvError::Empty) => {
                    let t = Instant::now();
                    late_diagnostics(&s);
                    busy.borrow_mut().did("the problems made", t);
                }
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        // (then the persisted graph: the first build's, later ones after
        // a long pause; any event gives it up, kept due for the next pause)
        let graph_left = graph_due.get().map(|t| {
            if graph_saved.get() {
                GRAPH_IDLE.saturating_sub(t.elapsed())
            } else {
                Duration::ZERO
            }
        });
        if graph_left == Some(Duration::ZERO)
            && held.is_empty()
            && !s.synctex_due()
            && diags_due.get().is_none()
        {
            match rx.try_recv() {
                Ok(e) => held.push_back(e),
                Err(mpsc::TryRecvError::Empty) => {
                    let came: RefCell<Option<(Instant, Event)>> = RefCell::new(None);
                    let stop = || {
                        if came.borrow().is_some() {
                            return true;
                        }
                        match rx.try_recv() {
                            Ok(e) => {
                                *came.borrow_mut() = Some(e);
                                true
                            }
                            Err(mpsc::TryRecvError::Empty) => false,
                            Err(mpsc::TryRecvError::Disconnected) => true,
                        }
                    };
                    at_wait.store(true, Ordering::Relaxed);
                    let t0 = Instant::now();
                    let _ = s.save_graph_until(&stop);
                    if came.borrow().is_none() {
                        s.flush_runs(&stop);
                    }
                    at_wait.store(false, Ordering::Relaxed);
                    busy.borrow_mut().did("the graph saved", t0);
                    // (given up: due again, from now)
                    if let Some(e) = came.into_inner() {
                        graph_due.set(Some(Instant::now()));
                        held.push_back(e);
                    } else {
                        graph_due.set(None);
                        graph_saved.set(true);
                        modern::graph_notes(&s, o, ui);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        let wait = idle_since.get().map_or(Duration::from_secs(2), |t| {
            o.idle.saturating_sub(t.elapsed())
        });
        let wait = graph_left.map_or(wait, |g| wait.min(g.max(Duration::from_millis(1))));
        let first = match held.pop_front() {
            Some(e) => e,
            None => match wait_for(&rx, wait, &at_wait) {
                Ok(e) => e,
                Err(mpsc::RecvTimeoutError::Timeout) if idle_since.take().is_some() => {
                    // (idle: the exact PDF file written on a thread of
                    // its own, over the updated one; with `--log`, the
                    // log beside it)
                    if o.log
                        && let Err(e) = s.write_log()
                    {
                        ui.error(&e);
                    }
                    let b = last.borrow().builds;
                    match s.updates() {
                        Some(u) if !u.lock().unwrap_or_else(PoisonError::into_inner).is_exact() => {
                            let tx = compacted.clone();
                            std::thread::Builder::new()
                                .name("phitex-watch-exact".into())
                                .spawn(move || {
                                    let r = session::compact(&u);
                                    let _ = tx.send((Instant::now(), Event::Compacted(b, r)));
                                })
                                .expect("a thread");
                        }
                        // (no file, or exact already: the viewer's file made
                        // exact on a thread of its own where it is not,
                        // then said all the same)
                        _ => match view_file.borrow().to_compact() {
                            Some(l) => {
                                let tx = compacted.clone();
                                std::thread::Builder::new()
                                    .name("phitex-watch-exact".into())
                                    .spawn(move || {
                                        let r =
                                            l.exact().map(|_| false).map_err(|e| format!("{e}"));
                                        let _ = tx.send((Instant::now(), Event::Compacted(b, r)));
                                    })
                                    .expect("a thread");
                            }
                            None => {
                                held.push_back((Instant::now(), Event::Compacted(b, Ok(false))));
                            }
                        },
                    }
                    // (and what the edits left to clear away, until the next
                    // event)
                    let (t, mut looked, mut longest, mut looks) =
                        (Instant::now(), Instant::now(), Duration::ZERO, 0u64);
                    let due = s.sweep_due();
                    s.sweep_while(&mut |_| {
                        longest = longest.max(looked.elapsed());
                        (looked, looks) = (Instant::now(), looks + 1);
                        match rx.try_recv() {
                            Ok(e) => {
                                held.push_back(e);
                                false
                            }
                            Err(_) => true,
                        }
                    });
                    // (`PHITEX_TEX_TIME`: what an event could have waited)
                    if due && phitex_tex::tex_time() {
                        eprintln!(
                            "sweep at idle: {:?}, {looks} looks for an event, at most {:?} apart",
                            t.elapsed(),
                            longest.max(looked.elapsed())
                        );
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
        };
        // (what came meanwhile, a build's time of keystrokes among it, is
        // one edit, timed from the last of them: the wait a writer feels)
        // (the events of one save come together, from one read of the
        // system's queue: 100 µs gathers them; a later edit is taken by
        // the build while it runs, `absorb`, or builds again after it)
        let mut events = vec![first];
        events.extend(held.drain(..));
        while let Ok(e) = rx.recv_timeout(Duration::from_micros(100)) {
            events.push(e);
        }
        let came = events
            .iter()
            .filter(|e| {
                matches!(
                    e.1,
                    Event::Files(_) | Event::Asked | Event::Edited(_) | Event::Lost(_)
                )
            })
            .map(|e| e.0)
            .max()
            .unwrap_or_else(Instant::now);
        phitex_tex::timeline::begin_at(came);
        phitex_tex::timeline::lap("watch: the events gathered");
        let events = events.into_iter().map(|e| e.1);
        let mut why = Vec::new();
        // (the files other than the main one changed, for the diff's
        // session too; and whether every file is to be read again)
        let mut diff_files: Vec<String> = Vec::new();
        let mut diff_reread = false;
        let mut again = false;
        let mut main_changed = false;
        // (the editor's settings: another session, where they change it)
        let mut next = None;
        for e in events {
            match e {
                Event::Configure(c) => {
                    if let Some(n) = reconfigured(t, o, &c, lsp.as_deref()) {
                        next = Some((n, "the editor's settings changed"));
                    }
                }
                Event::Key(k) => match k {
                    Key::Quit => quit(ui, &mut s, Some(&mut rx)),
                    // (Ctrl-C: out at once, nothing asked, nothing written)
                    Key::Interrupt => quit(ui, &mut s, None),
                    // (taken by the key reader itself: `keys::suspend`)
                    Key::Suspend => {}
                    Key::Rebuild => {
                        // (every input read again from disk: a change made
                        // outside that no event told; those whose key did
                        // not move are not read)
                        let t = Instant::now();
                        let r = s.reread_all_timed();
                        // (incremental: what changed is built, as an edit)
                        why.push(format!(
                            "asked: {} inputs checked, {} read again",
                            r.checked, r.changed
                        ));
                        reread.set(Some((r, t.elapsed())));
                        diff_reread = true;
                        again = true;
                    }
                    Key::CleanRebuild => {
                        // (as the viewer's Clean rebuild: a new session on
                        // the target resolved again; if it can't be had
                        // again, this session builds cold)
                        match modern::resolve_again(o) {
                            Ok((t2, dir)) => {
                                next = Some(((t2, o.clone(), dir), CLEAN));
                            }
                            Err(e) => {
                                ui.error(&e);
                                why.push("asked: a clean build".to_owned());
                                again = true;
                            }
                        }
                    }
                    Key::Open => {
                        let good = last.borrow().good.clone();
                        match (&view, &t.viewer, good) {
                            (_, Some(cmd), Some(out)) => {
                                if let Err(e) = view::open_with(cmd, &out) {
                                    ui.warning(&format!("can't start {cmd}: {e}"));
                                }
                            }
                            (Some(v), _, _) => {
                                if !view::open_browser(v.url()) {
                                    ui.warning(&format!(
                                        "could not open a browser. Open {} yourself",
                                        v.url()
                                    ));
                                }
                            }
                            _ => ui.line("phitex watch: no viewer (--no-view) and no output yet"),
                        }
                    }
                    Key::Problems
                        if view.as_ref().is_some_and(|v| v.diff_is_shown())
                            && comparing.as_ref().is_some_and(|c| c.active) =>
                    {
                        let errs = comparing
                            .as_ref()
                            .map(|c| c.errors(st.color))
                            .unwrap_or_default();
                        if errs.is_empty() {
                            ui.line(&st.green("the diff: no errors"));
                        }
                        for e in errs {
                            ui.line(&e);
                        }
                    }
                    // (asked while they wait: made now)
                    Key::Problems | Key::Warnings
                        if diags_due.get().is_some() && {
                            late_diagnostics(&s);
                            false
                        } => {}
                    Key::Problems if last.borrow().placed.0 > 0 => {
                        let l = last.borrow();
                        for p in crate::problems::rendered_of(
                            &s,
                            &l.diags,
                            false,
                            st.color,
                            ui.verbose > 0,
                        ) {
                            ui.line(&p);
                        }
                    }
                    Key::Warnings => {
                        let on = {
                            let mut l = last.borrow_mut();
                            l.pin_warnings = !l.pin_warnings;
                            l.pin_warnings
                        };
                        if on {
                            show_warnings(ui, st, &s, &last.borrow());
                            ui.line(&st.dim("warnings shown after every build now (w hides them)"));
                        } else {
                            ui.line(&st.dim("warnings hidden (w shows them)"));
                        }
                    }
                    Key::Problems => match &last.borrow().problems {
                        Some((errors, _)) if errors.is_empty() => {
                            ui.line(&st.green("no errors"));
                        }
                        Some((errors, log)) => crate::problems::show(ui, errors, log, &t.file),
                        None => ui.line("phitex watch: no build yet"),
                    },
                    Key::Summary => {
                        let on = {
                            let mut l = last.borrow_mut();
                            l.pin_summary = !l.pin_summary;
                            l.pin_summary
                        };
                        if on {
                            let l = last.borrow();
                            if l.summary.is_empty() {
                                ui.line("phitex watch: no build yet");
                            }
                            for line in &l.summary {
                                ui.line(line);
                            }
                            ui.line(&st.dim("stats shown after every build now (s hides them)"));
                        } else {
                            ui.line(&st.dim("stats hidden (s shows them)"));
                        }
                    }
                    Key::Clear => ui.clear(),
                    Key::Help => help(ui),
                    Key::Other(c) => ui.line(&format!(
                        "phitex watch: `{c}` is no key here (h lists them)"
                    )),
                },
                Event::Clients(n) => {
                    let mut l = last.borrow_mut();
                    if n > l.viewers {
                        ui.line(&st.dim(&format!("viewer: a browser joined ({n} open)")));
                    } else {
                        ui.line(&st.dim(&format!("viewer: a browser left ({n} open)")));
                    }
                    l.viewers = n;
                    show(ui, &l);
                }
                Event::Files(ps) => {
                    // (asked again of what the last build read: an event
                    // that came while the cold build ran passed when every
                    // file did, so a save's temporary file (written, then
                    // renamed to the main file) or a folder the build made
                    // would build again a document no file of changed)
                    let (settings, ps): (Vec<PathBuf>, Vec<PathBuf>) = {
                        let w = wanted.lock().unwrap_or_else(PoisonError::into_inner);
                        let (settings, ps): (Vec<PathBuf>, Vec<PathBuf>) = ps
                            .into_iter()
                            .filter(|p| w.wants(&root, p))
                            .partition(|p| w.is_config(p));
                        // (a change where a link leads: the link's file changed)
                        let mut all = ps.clone();
                        for p in &ps {
                            for l in w.links_to(p) {
                                let l = root.join(l);
                                if !all.contains(&l) {
                                    all.push(l);
                                }
                            }
                        }
                        (settings, all)
                    };
                    if std::env::var_os("PHITEX_WATCH_EVENTS").is_some() {
                        eprintln!("phitex watch: the loop takes {ps:?} (settings {settings:?})");
                    }
                    // (a settings' file changed (a .latexmkrc, a file it
                    // `do`es, phitex.toml): the target resolved again, a
                    // new session on its search paths)
                    if !settings.is_empty() && next.is_none() {
                        match modern::resolve_again(o) {
                            Ok((t2, dir)) => {
                                for w in &t2.warnings {
                                    ui.warning(w);
                                }
                                // (only when what was resolved differs: the
                                // viewer's own preferences (its filters, the
                                // tips seen) are kept in the user's
                                // phitex.toml, and a click on one is no new
                                // session)
                                if (build_of(&t2), Some(dir.clone())) != resolved {
                                    next = Some(((t2, o.clone(), dir), "the settings changed"));
                                } else if Live::of(&t2) != live {
                                    // (only settings no build reads: taken
                                    // by this session, no build)
                                    live = Live::of(&t2);
                                    hub.set_changes(live.experimental_review);
                                    hub.set_mode(live.review_mode.as_deref().unwrap_or("direct"));
                                    hub.set_accept_disk(live.review_accept_disk);
                                    ask_write.set(live.watch_ask_write);
                                }
                            }
                            Err(e) => ui.error(&format!(
                                "the settings ({}): {e}",
                                settings
                                    .iter()
                                    .map(|p| p.display().to_string())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )),
                        }
                    }
                    for p in ps {
                        let rel = p
                            .strip_prefix(&root)
                            .unwrap_or(&p)
                            .to_string_lossy()
                            .into_owned();
                        // (a file open in an LSP editor is its buffer's
                        // until closed: the disk's changes not read)
                        if owned(&rel) {
                            continue;
                        }
                        // (a buffer the editor saved is the file again)
                        if let Some(b) = edits.buffers.get(&rel)
                            && std::fs::read(&p).is_ok_and(|d| d == b.as_bytes())
                        {
                            edits.buffers.remove(&rel);
                            edits.set(&mut s, &rel);
                            if rel != main_rel {
                                diff_files.push(rel.clone());
                            }
                        }
                        // (the main file read once for all its events;
                        // another file the build reads again from disk)
                        if !edits.buffers.contains_key(&rel) {
                            if rel == main_rel {
                                main_changed = true;
                            } else {
                                edits.set(&mut s, &rel);
                                diff_files.push(rel.clone());
                            }
                        }
                        why.push(rel);
                        again = true;
                    }
                }
                // (a build's end is taken by the loop that waits on it)
                Event::Built => {}
                Event::Lost(what) => {
                    // (as `r`: every input read again, those changed built)
                    let t = Instant::now();
                    let r = s.reread_all_timed();
                    reread.set(Some((r, t.elapsed())));
                    diff_reread = true;
                    again = true;
                    why.push(format!("{what}: every input read again"));
                }
                Event::Pause(p) => {
                    paused = p;
                    ui.event(&json!({"event": if p { "paused" } else { "resumed" }}));
                }
                Event::ReadEarly => {
                    let why_now = "the main file changed as the watch started";
                    match modern::resolve_again(o) {
                        Ok((t2, dir)) if (build_of(&t2), Some(dir.clone())) != resolved => {
                            if next.is_none() {
                                next = Some(((t2, o.clone(), dir), why_now));
                            }
                        }
                        // (the same target: its text read again, as a change's)
                        _ => {
                            main_changed = true;
                            again = true;
                            why.push(why_now.to_owned());
                        }
                    }
                }
                // (the file on disk is exact: written now (true), or
                // already (false: nothing to compact, or a build since,
                // which leaves it not exact and says nothing))
                Event::Compacted(b, Ok(_)) => {
                    let exact = s.updates().is_none_or(|u| {
                        u.lock().unwrap_or_else(PoisonError::into_inner).is_exact()
                    });
                    let out = last.borrow().good.clone();
                    if exact && b == last.borrow().builds && out.is_some() {
                        hub.written(b);
                        ui.event(&json!({
                            "event": "written",
                            "exact": true,
                            "build": b,
                            "output": out.as_ref().map(|p| p.display().to_string()),
                        }));
                    }
                    // (the viewer's file made exact too, from the layout's
                    // exact file the compaction made: nothing read from
                    // disk; a build since has its own)
                    if exact
                        && b == last.borrow().builds
                        && let Some(v) = &view
                    {
                        match view_file.borrow_mut().compact() {
                            Ok(Some(pdf)) => v.pdf_replaced(Some(pdf)),
                            Ok(None) => v.written_exact(),
                            Err(e) => ui.error(&e),
                        }
                    }
                }
                Event::Compacted(_, Err(e)) => ui.error(&e),
                Event::Edited(file) => {
                    edits.set(&mut s, &file);
                    if file != main_rel {
                        diff_files.push(file.clone());
                    }
                    why.push(format!("{file} (editor)"));
                    again = true;
                }
                Event::Asked | Event::Reads => {
                    let mut asks = std::mem::take(&mut held_asks);
                    asks.extend(take_asks());
                    for a in asks {
                        // (a page's origins, a source place's pages, a
                        // citation: answered off this loop, [`ReadsWorker`])
                        if let Some(rw) = reads.as_ref().filter(|rw| rw.ask(&a)) {
                            // (what the build ended with, taken at its
                            // first read)
                            if rw.wants() {
                                let t = Instant::now();
                                rw.built(s.reads());
                                busy.borrow_mut().did("the reads' build taken", t);
                            }
                            continue;
                        }
                        // (the transcript never holds a change's build
                        // back: put off while one is to be built, from this
                        // gathering or come since, and asked again after it)
                        if is_read(&a) && (again || change_waits(&rx, &mut held)) {
                            held_asks.push(a);
                            continue;
                        }
                        // (`phitex session pdf` of a watch that writes no
                        // file: the last build's exact PDF and .synctex.gz
                        // written now, the files known as the watch's own)
                        if let Ask::WritePdf { to, synctex } = &a {
                            let n = last.borrow().builds;
                            let mut mine = ours.lock().unwrap_or_else(PoisonError::into_inner);
                            let done = write_pdf_now(
                                &s,
                                unwritten.borrow_mut().as_mut(),
                                to.as_deref(),
                                *synctex,
                                &root,
                                &mut mine,
                            );
                            drop(mine);
                            hub.pdf_written(n, done);
                            continue;
                        }
                        // (`phitex session png`: the PDFs and the pages'
                        // origins written and read on a thread of their
                        // own, from what the last build left)
                        if let Ask::Shot {
                            id,
                            dir,
                            at,
                            pages,
                            label,
                        } = &a
                        {
                            let kept = {
                                let k = shots.borrow();
                                (k.now.clone(), k.before.clone())
                            };
                            let reads = s.reads();
                            let (id, dir, at, pages, label) = (
                                *id,
                                root.join(dir),
                                at.clone(),
                                pages.clone(),
                                label.clone(),
                            );
                            let hub = hub.clone();
                            let _ = std::thread::Builder::new()
                                .name("phitex-watch-shot".into())
                                .spawn(move || {
                                    let r = shot_files(
                                        kept,
                                        reads,
                                        &dir,
                                        (&at, &pages),
                                        label.as_deref(),
                                    );
                                    hub.shot_made(id, r);
                                });
                            continue;
                        }
                        // (`phitex session blame`: the pages' origins read
                        // and blamed on a thread of their own, from what the
                        // last build left)
                        if let Ask::Blame { id, pages } = &a {
                            let reads = s.reads();
                            let (id, pages, root) = (*id, pages.clone(), root.clone());
                            let hub = hub.clone();
                            let _ = std::thread::Builder::new()
                                .name("phitex-watch-blame".into())
                                .spawn(move || {
                                    let r = blame_pages(reads, &pages, &root);
                                    hub.shot_made(id, r);
                                });
                            continue;
                        }
                        // (`phitex session compare`: the agent's diff, built
                        // here, on the loop: it starts from the document's
                        // build)
                        if let Ask::Compare {
                            id,
                            rev,
                            stop,
                            look,
                            at,
                        } = &a
                        {
                            let t = Instant::now();
                            let r = crate::compare::agent(
                                &mut agent_cmp,
                                &s,
                                &root,
                                &main_rel,
                                &edits.buffers,
                                rev.as_deref(),
                                *stop,
                                look,
                                at.as_ref(),
                            );
                            busy.borrow_mut().did("session compare", t);
                            hub.shot_made(*id, r);
                            continue;
                        }
                        if a == Ask::Transcript {
                            hub.transcript(last.borrow().builds, s.transcript());
                        }
                        let t = Instant::now();
                        let applied = edits.apply(&mut s, view.as_deref(), a);
                        busy.borrow_mut().did("the viewer's asks", t);
                        match applied {
                            Applied::Painted(us) => {
                                let mut l = last.borrow_mut();
                                let mut d = Duration::from_micros(us);
                                l.screen_first = l.builds <= 1;
                                if l.screen_first {
                                    let (on_clock, word) = first_page(
                                        l.began.map(|b| b.elapsed()),
                                        l.cold,
                                        l.viewer_by_end,
                                    );
                                    d = on_clock.unwrap_or(d);
                                    l.screen_word = word;
                                }
                                l.screen = Some(d);
                                l.screens.push(d);
                                ui.event(&json!({
                                    "event": "screen",
                                    "build": l.builds,
                                    "ms": d.as_secs_f64() * 1e3,
                                }));
                                show(ui, &l);
                            }
                            Applied::Rebuild => {
                                // (as `r`: every input read again from
                                // disk, a change no event told)
                                let t = Instant::now();
                                let r = s.reread_all_timed();
                                // (incremental: what changed is built)
                                why.push(format!(
                                    "asked: {} inputs checked, {} read again",
                                    r.checked, r.changed
                                ));
                                reread.set(Some((r, t.elapsed())));
                                diff_reread = true;
                                again = true;
                            }
                            Applied::Cold => {
                                // (Clean rebuild, "start over": a new
                                // session on the target resolved again,
                                // so the host's lookups go too: kpathsea's
                                // `//` subfolders and a `.latexmkrc`'s
                                // folders, listed when the session began,
                                // are listed again and a folder made since
                                // is searched. If the target can't be had
                                // again, this session builds cold)
                                match modern::resolve_again(o) {
                                    Ok((t2, dir)) => {
                                        next = Some(((t2, o.clone(), dir), CLEAN));
                                    }
                                    Err(e) => {
                                        ui.error(&e);
                                        why.push("asked: a clean build".to_owned());
                                        again = true;
                                    }
                                }
                            }
                            Applied::Diff(a) => diff_asks.push(a),
                            Applied::Edited(file) => {
                                if file != main_rel {
                                    diff_files.push(file.clone());
                                }
                                why.push(format!("{file} (editor)"));
                                again = true;
                            }
                            Applied::Nothing => {}
                        }
                    }
                }
            }
        }
        if let Some(n) = next {
            // (the records this session learned stored; the next one
            // builds cold, on what the viewer and the editor still show)
            s.flush_records();
            if let Some(u) = &s.updates()
                && let Err(e) = session::compact(u)
            {
                ui.error(&e);
            }
            let ((t2, o2, dir), why) = n;
            kept.clean = why == CLEAN;
            ui.line(&st.dim(&format!("phitex watch: {why}: a new session")));
            if let Err(e) = std::env::set_current_dir(&dir) {
                ui.error(&format!("can't enter {}: {e}", dir.display()));
                crate::attach::forget();
                std::process::exit(crate::EXIT_INTERNAL);
            }
            kept.rx = Some(rx);
            kept.view = view;
            return (t2, o2);
        }
        // (a change the last build took while it ran: built already)
        // (r, or Rebuild in the viewer: built again whatever)
        phitex_tex::timeline::lap("watch: the events taken");
        if main_changed && !edits.buffers.contains_key(&main_rel) {
            edits.set(&mut s, &main_rel);
            phitex_tex::timeline::lap("watch: the main file read and set");
        }
        if paused && again {
            deferred.append(&mut why);
            again = false;
        } else if !paused && !deferred.is_empty() {
            // (shown again: what changed meanwhile built now, an edit's build)
            let mut d = std::mem::take(&mut deferred);
            d.append(&mut why);
            why = d;
            again = true;
        }
        let asked = why.iter().any(|w| w.starts_with("asked"));
        if again && !asked && s.up_to_date() {
            again = false;
        }
        // (an edit put off while no viewer is shown is told its end by its
        // build, once one is)
        if !again
            && deferred.is_empty()
            && let Some(v) = view.as_deref()
        {
            v.nothing_to_build();
        }
        phitex_tex::timeline::lap("watch: whether the last build is up to date");
        if again {
            why.dedup();
            let absorb = s.absorb();
            // (while the build runs: the main file's edits sent to it, the
            // rest held for after it)
            let mut meanwhile = || {
                let Ok((at, e)) = recv_unique(&mut rx) else {
                    return true;
                };
                let send_main = |buffers: &HashMap<String, String>, file: &str| -> bool {
                    if file != main_rel {
                        return false;
                    }
                    // (a main file not there to read is not sent as an
                    // empty text)
                    let t = match buffers.get(file) {
                        Some(b) => tex_text(b),
                        None => match std::fs::read(&main_file) {
                            Ok(b) => tex::chars(&b),
                            Err(_) => return false,
                        },
                    };
                    absorb.send(&t, at);
                    true
                };
                match e {
                    Event::Built => return true,
                    Event::Asked => {
                        for a in take_asks() {
                            match a {
                                Ask::SetFile { ref file, ref text } if *file == main_rel => {
                                    edits.buffers.insert(file.clone(), text.clone());
                                }
                                Ask::Edit {
                                    ref file,
                                    start,
                                    end,
                                    ref text,
                                } if *file == main_rel => {
                                    let cur =
                                        edits.buffers.get(file).cloned().unwrap_or_else(|| {
                                            std::fs::read(&main_file)
                                                .map(|b| String::from_utf8_lossy(&b).into_owned())
                                                .unwrap_or_default()
                                        });
                                    edits
                                        .buffers
                                        .insert(file.clone(), splice_utf16(&cur, start, end, text));
                                }
                                // (the editor's cursor: shown at once, the
                                // pages streamed so far following it)
                                Ask::Cursor {
                                    file,
                                    at,
                                    word,
                                    line,
                                    select,
                                } => {
                                    if let Some(v) = view.as_deref() {
                                        v.cursor(&file, at, word, line, select);
                                    }
                                    continue;
                                }
                                other => {
                                    // (a read: to its thread, which answers
                                    // it once this build ends)
                                    if !reads.as_ref().is_some_and(|rw| rw.ask(&other)) {
                                        held_asks.push(other);
                                    }
                                    continue;
                                }
                            }
                            if send_main(&edits.buffers, &main_rel) {
                                held.push_back((at, Event::Edited(main_rel.clone())));
                            }
                        }
                        if !held_asks.is_empty() {
                            held.push_back((at, Event::Asked));
                        }
                    }
                    Event::Files(ps)
                        if ps.iter().all(|p| {
                            p.strip_prefix(&root).unwrap_or(p) == Path::new(&main_rel)
                        }) && !edits.buffers.contains_key(&main_rel) =>
                    {
                        send_main(&edits.buffers, &main_rel);
                        held.push_back((at, Event::Files(ps)));
                    }
                    e => held.push_back((at, e)),
                }
                false
            };
            rebuild(&mut s, &why.join(", "), Some(came), &mut meanwhile);
        }
        // (the viewer's reads put off for the change: asked now)
        if !held_asks.is_empty()
            && !held
                .iter()
                .any(|e| matches!(e.1, Event::Asked | Event::Reads))
        {
            held.push_back((Instant::now(), Event::Reads));
        }
        // (the agent's diff told the files changed, as the document's
        // session was: its next `session compare` builds them)
        if let Some(c) = agent_cmp.as_mut() {
            c.files_changed(&edits.buffers, &diff_files);
            if diff_reread {
                c.reread();
            }
        }
        // (the diff: asked for, or diffed again after the edit)
        if let Some(v) = &view {
            let now = crate::compare::Now {
                root: &root,
                buffers: &edits.buffers,
            };
            // (the files changed told the diff's session as the
            // document's was, whether or not a diff is on: it is kept)
            if let Some(c) = comparing.as_mut() {
                c.files_changed(&edits.buffers, &diff_files);
                if diff_reread {
                    c.reread();
                }
            }
            let edited = again && comparing.as_ref().is_some_and(|c| c.active);
            for a in std::mem::take(&mut diff_asks) {
                match a {
                    Ask::DiffStart { rev, to, look } => {
                        // (a session kept from the last diff: this one an
                        // edit of it; else a new one, its first build a
                        // clean build that streams its pages)
                        // (`baseline`: the review's, `.phitex/baseline/`
                        // where there is no git, §9.4)
                        let src: Result<Box<dyn crate::compare::Versions>, String> =
                            if rev == "baseline" {
                                Ok(Box::new(crate::review::BaselineFiles(root.clone())))
                            } else if rev == "now"
                                || to.as_deref().is_some_and(|t| t.starts_with("proposal:"))
                            {
                                // (a proposal against the files as they
                                // are, §9.6)
                                Ok(Box::new(hub.versions()))
                            } else {
                                crate::compare::Git::open(&root)
                                    .map(|g| Box::new(g) as Box<dyn crate::compare::Versions>)
                            };
                        let started = src.and_then(|g| {
                            let g = &*g;
                            // (the viewer's look first: the diff made once, in it)
                            if let Some(c) = comparing.as_mut()
                                && look.iter().any(Option::is_some)
                            {
                                c.look = c.look_from(&look);
                            }
                            match comparing.as_mut() {
                                Some(c) => c.against(g, &rev, to.as_deref(), &now, &main_rel),
                                None => crate::compare::Compare::start(
                                    g,
                                    &rev,
                                    to.as_deref(),
                                    &now,
                                    &main_rel,
                                    &s,
                                    diff_status.clone(),
                                    writing,
                                )
                                .map(|mut c| {
                                    if ui.verbose > 0 {
                                        ui.line(&st.dim(&format!("diff: {}", c.began)));
                                    }
                                    if look.iter().any(Option::is_some) {
                                        let l = c.look_from(&look);
                                        c.restyle(l, &now, g, &main_rel);
                                    }
                                    comparing = Some(c);
                                }),
                            }
                        });
                        match (started, comparing.as_mut()) {
                            (Ok(()), Some(c)) => {
                                // (its changes told and its pages shown at
                                // once, each page as it is typeset; then
                                // the build's own)
                                v.diff_begins(c.state(false), c.text().to_owned());
                                // (its build said to run before its pages
                                // are shown: the viewers, shown no page of
                                // it yet, wait for it, not "the last
                                // complete render" of a build not begun)
                                if c.due() {
                                    v.building(true);
                                }
                                v.diff_shown(true);
                                diff_build(ui, v, c, format!("{what}: diff against {rev}"));
                                diff_told(ui, v, &ours, Some(c));
                            }
                            (Err(e), c) => {
                                if let Some(c) = c {
                                    c.active = false;
                                }
                                ui.warning(&format!("diff: {e}"));
                                v.diff_stopped();
                                ui.event(&json!({"event": "diff", "error": e}));
                            }
                            (Ok(()), None) => {}
                        }
                    }
                    Ask::DiffShow(on) => v.diff_shown(on),
                    Ask::DiffRestyle { look } => {
                        if let Some(c) = comparing.as_mut().filter(|c| c.active) {
                            let look = c.look_from(&look);
                            match crate::compare::Git::open(&root) {
                                Ok(g) => {
                                    c.restyle(look, &now, &g, &main_rel);
                                    diff_build(ui, v, c, format!("{what}: diff restyled"));
                                    diff_told(ui, v, &ours, Some(c));
                                }
                                Err(e) => ui.warning(&format!("diff: {e}")),
                            }
                        }
                    }
                    Ask::DiffStop => {
                        // (its session kept: the next Compare an edit)
                        if let Some(c) = comparing.as_mut() {
                            c.active = false;
                        }
                        v.diff_stopped();
                        ui.line(&st.dim("diff: stopped"));
                    }
                    _ => {}
                }
            }
            if edited && let Some(c) = comparing.as_mut() {
                let t0 = Instant::now();
                c.edited(&now, &main_rel);
                if diff_build(ui, v, c, format!("{what}: diff again")) {
                    diff_told(ui, v, &ours, Some(c));
                    ui.line(&st.dim(&format!("diff: again in {}", ms(t0.elapsed()))));
                }
            }
        }
    }
    quit(ui, &mut s, None);
    // (the way out with no question to answer ends the process)
    unreachable!("the watch's way out ends the process")
}

/// Build `builds`'s stats, as `s` shows them, for the viewer's "Copy debug
/// info" and the `build` event: one object, the same fields every build
/// (none of them left out when nothing ran or no page changed).
fn build_stats(
    t: &Target,
    s: &session::Session,
    r: &session::Report,
    builds: usize,
    why: &str,
    phases: &[(String, Duration)],
) -> serde_json::Value {
    let x = r.runs.last();
    let nodes = x.map_or(0, |x| x.commands_run);
    let live = x.map_or(0, |x| x.live as u64);
    let phase_ms: serde_json::Map<String, serde_json::Value> = phases
        .iter()
        .map(|(n, d)| (n.clone(), json!(d.as_secs_f64() * 1e3)))
        .collect();
    json!({
        "build": builds,
        "why": why,
        "version": env!("CARGO_PKG_VERSION"),
        "engine": s.job.engine.name,
        "files": if t.files == crate::tex::Files::Shelf { "shelf" } else { "texlive" },
        // (the Shelf release the files are from; none: TeX Live's)
        "files_release": (t.files == crate::tex::Files::Shelf).then(crate::shelf::release),
        "wall_ms": r.wall.as_secs_f64() * 1e3,
        "phases_ms": phase_ms,
        "hints": x.map(|x| json!({
            "bounded": x.hints[0],
            "any": x.hints[1],
            "violations": x.hints[2],
            "undeclared": x.hints[3],
            "stops": x.hints[4],
            "pending_waits": x.hints[5],
        })),
        "nodes": {"ran": nodes, "kept": live.saturating_sub(nodes), "live": live},
        "runs": x.map_or(0, |x| x.runs),
        "rounds": x.map_or(0, |x| x.rounds),
        "pages": r.pages(),
        "pages_changed": r.out.pages_changed,
        "threads": x.map_or(0, |x| x.threads),
        "cores_busy": x.and_then(session::RunInfo::speedup),
        "busy_ms": x.map_or(0.0, |x| x.busy.as_secs_f64() * 1e3),
        "engine_ms": x.map_or(0.0, |x| x.engine_wall.as_secs_f64() * 1e3),
        "wasted_ms": x.map_or(0.0, |x| x.wasted.as_secs_f64() * 1e3),
        "resident_kb": x.map_or(0, |x| x.rss_kb),
        "values_bytes": x.map_or(0, |x| x.values_bytes),
        "ok": r.out.errors.is_empty(),
        // (the nodes it ran again, with their texts and why,
        // `PHITEX_DIFF_RERAN=1`: Compare's check of what an edit runs)
        "reran": std::env::var_os("PHITEX_DIFF_RERAN").map(|_| {
            s.reran_texts()
                .into_iter()
                .map(|(op, t, why)| json!({"op": op, "text": t, "why": why}))
                .collect::<Vec<_>>()
        }),
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    /// The tree a watch covers: every folder once, a link to a folder
    /// followed (one up to the root not again), what can't be read (a
    /// link to nowhere, a loop, a link to itself, a folder not readable)
    /// skipped and named, the folders after it walked all the same.
    #[cfg(unix)]
    #[test]
    fn a_trees_folders_past_what_cant_be_read() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let d = std::env::temp_dir().join(format!("phitex-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for f in ["a/b", "c", "locked/in", "z"] {
            std::fs::create_dir_all(d.join(f)).unwrap();
        }
        symlink("nowhere", d.join("gone")).unwrap();
        symlink("missing.tex", d.join("a/stale.tex")).unwrap();
        symlink("l2", d.join("l1")).unwrap();
        symlink("l1", d.join("l2")).unwrap();
        symlink("me", d.join("me")).unwrap();
        symlink("..", d.join("a/up")).unwrap();
        symlink("c", d.join("to-c")).unwrap();
        std::fs::set_permissions(d.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let locked_reads = std::fs::read_dir(d.join("locked")).is_ok();
        let (folders, skipped) = tree_folders(&d);
        let rel = |p: &Path| p.strip_prefix(&d).unwrap().to_string_lossy().into_owned();
        let folders: Vec<String> = folders.iter().map(|p| rel(p)).collect();
        let mut skipped: Vec<String> = skipped.iter().map(|(p, _)| rel(p)).collect();
        skipped.sort();
        let mut want_skipped = vec!["a/stale.tex", "gone", "l1", "l2", "me"];
        let mut want_folders = vec!["", "a", "a/b", "c"];
        if locked_reads {
            want_folders.extend(["locked", "locked/in"]);
        } else {
            want_skipped.push("locked");
        }
        want_folders.push("z");
        want_skipped.sort_unstable();
        assert_eq!(folders, want_folders);
        assert_eq!(skipped, want_skipped);
        // (a folder gone before it is walked: skipped, not an error)
        assert_eq!(tree_folders(&d.join("no-such")).0, Vec::<PathBuf>::new());
        assert_eq!(
            skipped_line(&d, &[(d.join("gone"), "No such file".into())]),
            "not watched, can't be read: gone (No such file)"
        );
        std::fs::set_permissions(d.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The first page's time and the build's are on one clock: a page shown
    /// after a 2.80 s build is "on screen at 2.84 s", never a "first page"
    /// longer than the build; a tab opened later is timed by itself.
    #[test]
    fn first_page_on_the_builds_clock() {
        let ms = Duration::from_millis;
        assert_eq!(
            first_page(Some(ms(900)), None, false),
            (Some(ms(900)), "first page")
        );
        assert_eq!(
            first_page(Some(ms(1200)), Some(ms(2800)), true),
            (Some(ms(1200)), "first page")
        );
        assert_eq!(
            first_page(Some(ms(2840)), Some(ms(2800)), true),
            (Some(ms(2840)), "on screen at")
        );
        assert_eq!(
            first_page(Some(ms(60_000)), Some(ms(2800)), false),
            (None, "tab opened to page in")
        );
    }

    /// The quit question's hints are cut at words, never inside one
    /// ("-y\n: write"), each line within the terminal's width.
    #[test]
    fn hints_wrap_at_words() {
        let h = "not asked again: phitex config watch-write on (write after every build) · phitex config watch-ask-write off (never write) · -y (write, unasked)";
        for cols in [40, 80, 120] {
            let lines = crate::ui::wrap(h, cols);
            assert!(
                lines.iter().all(|l| crate::ui::width(l) <= cols),
                "{cols}: {lines:?}"
            );
            assert_eq!(
                lines.iter().map(|l| l.trim()).collect::<Vec<_>>().join(" "),
                h,
                "{cols}"
            );
        }
    }

    /// A file's canonical name is the same while it is removed (a save's
    /// moment between the old file and the new): through a folder's
    /// link, with `.` in it, as the system's events name it.
    #[cfg(unix)]
    #[test]
    fn canonical_holds_while_a_file_is_gone() {
        let d = std::env::temp_dir().join(format!("phitex-canonical-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("real")).unwrap();
        std::fs::create_dir_all(d.join("project")).unwrap();
        std::os::unix::fs::symlink(d.join("real"), d.join("project/linked")).unwrap();
        let named = d.join("project/./linked/far.png");
        std::fs::write(&named, b"x").unwrap();
        let there = canonical(&named);
        assert_eq!(there, d.join("real/far.png").canonicalize().unwrap());
        std::fs::remove_file(&named).unwrap();
        assert_eq!(canonical(&named), there, "removed");
        assert_eq!(
            canonical(&d.join("real/far.png")),
            there,
            "as the events name it"
        );
        assert_eq!(
            canonical(&d.join("project/linked/sub/../far.png")),
            there,
            "through a missing folder and back"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Nothing runs past a narrow terminal: a part too long for any line
    /// and the name's column cut at its edge.
    #[test]
    fn rows_never_run_past_a_narrow_terminal() {
        let st = crate::ui::Style {
            color: false,
            tty: false,
        };
        let rows = vec![
            (
                "memory".to_owned(),
                "1.2 GB resident · 300 MB values · 2 collections".to_owned(),
            ),
            (
                "hints".to_owned(),
                "a-single-part-far-wider-than-any-terminal-line-is-cut-at-the-edge".to_owned(),
            ),
        ];
        for cols in [20, 39, 60] {
            let out = tree_at(st, "build 2  main.tex:4  12.0 ms".to_owned(), &rows, cols);
            assert!(
                out.iter().all(|l| crate::ui::width(l) <= cols),
                "{cols}: {out:#?}"
            );
        }
    }

    /// A stats row too wide for the terminal (no terminal in a test: 100
    /// columns) goes on under its value, broken at its ` · `s, every
    /// line within the width; a short one stays one line.
    #[test]
    fn long_rows_wrap_under_their_value() {
        let st = crate::ui::Style {
            color: false,
            tty: false,
        };
        let long = "1 thread · 1061 runs, 458 nodes (2.3×) · 1.07 s of 3.53 s redone · and some more words here · and more";
        let rows = vec![
            ("parallel".to_owned(), long.to_owned()),
            ("output".to_owned(), "0.2 ms".to_owned()),
        ];
        let out = tree(st, "build 10".to_owned(), &rows);
        assert!(out.iter().all(|l| crate::ui::width(l) <= 100), "{out:#?}");
        assert!(out.len() > 3, "{out:#?}");
        assert!(
            out[2].starts_with("  │ ") && out[2].contains("·"),
            "{out:#?}"
        );
        assert_eq!(
            out.last().map(String::as_str),
            Some("  └─ output         0.2 ms")
        );
    }

    #[test]
    fn lines_as_keys() {
        assert_eq!(line_key(""), Key::Rebuild);
        assert_eq!(line_key("clean"), Key::CleanRebuild);
        assert_eq!(line_key(" q "), Key::Quit);
        assert_eq!(line_key("quit"), Key::Quit);
        assert_eq!(line_key("xyz"), Key::Other('x'));
    }

    #[test]
    fn keys_are_answered_where_read_while_the_loop_works() {
        let (building, waiting) = (AtomicBool::new(false), AtomicBool::new(false));
        // (no build, but the loop at other work: a diff's build, say)
        assert!(busy(&building, &waiting));
        waiting.store(true, Ordering::Relaxed);
        assert!(!busy(&building, &waiting));
        building.store(true, Ordering::Relaxed);
        assert!(busy(&building, &waiting));
    }

    #[test]
    fn quit_line_has_the_screen_times() {
        let st = crate::ui::Style {
            color: false,
            tty: false,
        };
        let mut l = Last {
            builds: 3,
            cold: Some(Duration::from_secs(2)),
            ..Last::default()
        };
        assert!(!farewell(st, &l).unwrap().contains("screen"));
        l.screens = [40, 12, 25].map(Duration::from_millis).to_vec();
        let q = farewell(st, &l).unwrap();
        assert!(q.contains("to the screen 12"), "{q}");
        assert!(q.contains("(median 25"), "{q}");
    }
}
