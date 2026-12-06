//! `phitex watch DIR`: a folder browsed from one viewer address. Its
//! index page is a file manager of the folder: its folders and files,
//! one folder at a time, never above the folder watched; a `.tex` file
//! picked there opens in a tab of its own and builds on every save.
//!
//! - **The listing.** Every file and folder, read when the page asks for
//!   a folder and again when the folder changes (one recursive watcher on
//!   the whole folder). Hidden ones (`.git`, `.cache`, …) and PhiTeX's
//!   cache are left out; so are links that lead out of the folder. No
//!   file is read to decide what is listed.
//! - **The bounds.** Every path the browser names is checked by
//!   [`inside`]: relative, no `..`, `.` or hidden name, inside the folder
//!   once its links are followed. A folder above, an absolute path or a
//!   link out are refused alike.
//! - **A session a document.** A document opened (`d/ID/`) is a `phitex
//!   watch FILE` of its own, started then and not before: a child
//!   process run where that command would be run ([`session_dir`]: the
//!   nearest folder from the file's up to the watched one holding its
//!   settings, `phitex.toml` or a `.latexmkrc`, else the watched one), so
//!   its settings apply as they do there. A process, not a thread: TeX
//!   names its files from the directory it runs in, and a document's
//!   memory is given back whole when its session ends. Its messages come
//!   here as JSON lines ([`crate::ui::RELAY`]), its keys go to it as
//!   lines.
//! - **One address.** One server, one port, one token: the index, and
//!   each document's viewer under `d/ID/`, its page served here and the
//!   rest passed through to its session's own server on 127.0.0.1 (its
//!   port and token known only here). The viewer asks for everything by
//!   relative address, so it is the single-file watch's page unchanged;
//!   it finds the folder's file manager at `../../ws` for its Files panel.
//! - **Lifetime.** A document builds on a change while a tab shows it.
//!   Its last tab closed, it stops building (`pause`: changes kept) and
//!   stays warm for `--auto-stop` (5 min by default; `-1`: for ever),
//!   then stops: its session ends and its memory is given back. A tab
//!   back first, it builds what changed meanwhile, an edit's build. The
//!   sessions kept together may use [`Shared::budget`] of memory; past
//!   it, the least recently viewed of those no tab shows stop first. The
//!   file manager's Running strip and the terminal's `x` stop one by
//!   hand. Opened again, a stopped one starts from its saved graph, or a
//!   clean build.
//! - **Threads.** The sessions build one at a time, each with every
//!   thread the watch was given ([`crate::watch::TURNS`]): the cores the
//!   user gave are never oversubscribed. A save in one document while
//!   another builds waits, and says so.
//! - **The terminal.** The index's address, then a tree: a line a
//!   document opened this run, with its state; ↑ ↓ highlight one and the
//!   keys act on it (the folder's line highlighted: on every open
//!   document); Enter opens it in the browser, `x` stops it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use notify::{RecursiveMode, Watcher as _};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

use crate::keys::{self, Key};
use crate::modern::{Options, Ui};
use crate::ws;

/// The index's page and script (`scripts/viewer-bundle.sh`).
const INDEX: &[u8] = include_bytes!("../viewer/dir.html");
const SCRIPT: &[u8] = include_bytes!("../viewer/dir.js");

/// The keys, for `h`.
pub const HELP: &[(&str, &str)] = &[
    (
        "↑ ↓",
        "highlight a document (the top line selects all open documents)",
    ),
    (
        "Enter",
        "open the highlighted document in the browser, starting it if needed",
    ),
    ("r", "build it again now"),
    ("Ctrl-R", "clean rebuild from scratch"),
    ("x", "stop it and free its memory"),
    ("p", "show the last build's errors again"),
    (
        "w",
        "show warnings now and after every build (press again to hide them)",
    ),
    (
        "s",
        "show build stats now and after every build (press again to hide them)",
    ),
    ("o", "open the folder in the browser"),
    ("c", "clear the screen"),
    ("h, ?", "show these keys"),
    ("q, Ctrl-C", "quit and stop all documents"),
];

/// A wait as people say it: 5 min, 30 s.
fn span(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 60 && s.is_multiple_of(60) {
        format!("{} min", s / 60)
    } else if s >= 1 {
        format!("{s} s")
    } else {
        format!("{} ms", d.as_millis())
    }
}

/// How long a document no tab shows keeps running by default
/// (`--auto-stop`).
pub const AUTO_STOP: Duration = Duration::from_mins(5);

/// At most this many files are listed for quick open (a home folder
/// watched by mistake is not walked for ever).
const FIND_MAX: usize = 20_000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------
// The folder: its bounds, its listing.

/// The folder watched, and what is never listed in it.
pub struct Root {
    /// Canonical.
    pub path: PathBuf,
    /// PhiTeX's cache, canonical, when it is inside the folder.
    cache: Option<PathBuf>,
}

impl Root {
    pub fn new(path: PathBuf) -> Root {
        let cache = crate::cache::Cache::open(None)
            .ok()
            .and_then(|c| c.dir.canonicalize().ok())
            .filter(|c| c.starts_with(&path));
        Root { path, cache }
    }

    /// Whether canonical path `c` is the watch's to show: inside the
    /// folder, not in the cache.
    fn shows(&self, c: &Path) -> bool {
        c.starts_with(&self.path) && self.cache.as_ref().is_none_or(|k| !c.starts_with(k))
    }
}

/// Whether `name` is hidden (`.git`, `.latexmkrc`): never listed, never
/// served.
fn hidden(name: &str) -> bool {
    name.starts_with('.')
}

/// The canonical path of `rel` (from the root, `/` between names, `""`
/// the root itself), when the watch may show it: relative, no empty,
/// `.`, `..` or hidden name, no `\` or NUL, inside the root once every
/// link is followed and not in the cache. The one gate every path the
/// browser names goes through.
pub fn inside(root: &Root, rel: &str) -> Result<PathBuf, String> {
    let refused = || format!("{rel} is not in this folder");
    if rel.is_empty() {
        return Ok(root.path.clone());
    }
    if rel.starts_with('/')
        || rel.contains('\\')
        || rel.contains('\0')
        || (cfg!(windows) && rel.contains(':'))
        || rel
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == ".." || hidden(c))
    {
        return Err(refused());
    }
    let c = root.path.join(rel).canonicalize().map_err(|_| refused())?;
    if !root.shows(&c) {
        return Err(refused());
    }
    Ok(c)
}

/// What a file is, for the file manager: a document (`.tex`, opened in
/// the viewer), a PDF or a picture (opened as it is in a tab), or
/// another file (shown, not opened).
fn kind_of(name: &str) -> &'static str {
    let ext = Path::new(name)
        .extension()
        .map(|x| x.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "tex" => "tex",
        "pdf" => "pdf",
        "png" | "jpg" | "jpeg" | "gif" | "webp" => "image",
        _ => "other",
    }
}

/// The media type a raw file is served with (`kind_of`'s pdf and image).
fn media_type(name: &str) -> Option<&'static str> {
    let ext = Path::new(name)
        .extension()
        .map(|x| x.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    Some(match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// One entry of a folder's listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    /// Its modification time, in milliseconds since 1970.
    pub mtime: Option<u64>,
    pub size: u64,
}

/// Folder `rel`'s entries (checked by [`inside`]), by name: hidden ones,
/// the cache and links that lead out of the root left out.
pub fn list(root: &Root, rel: &str) -> Result<Vec<Entry>, String> {
    let dir = inside(root, rel)?;
    let rd = std::fs::read_dir(&dir).map_err(|_| format!("{rel} is not a folder of this watch"))?;
    let mut out = Vec::new();
    for e in rd.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().into_owned();
        if hidden(&name) {
            continue;
        }
        let path = e.path();
        let link = e.file_type().is_ok_and(|t| t.is_symlink());
        // (a link: listed where it leads inside the root, else not at all)
        if link && !path.canonicalize().is_ok_and(|c| root.shows(&c)) {
            continue;
        }
        if !link && root.cache.as_ref().is_some_and(|k| path == *k) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_dir() && !meta.is_file() {
            continue;
        }
        out.push(Entry {
            name,
            dir: meta.is_dir(),
            mtime: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .and_then(|d| u64::try_from(d.as_millis()).ok()),
            size: if meta.is_dir() { 0 } else { meta.len() },
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Every `.tex` file below the root (from it), for quick open: the
/// listing's rules, each folder once (links followed inside the root),
/// at most [`FIND_MAX`].
pub fn find_tex(root: &Root) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::from([root.path.clone()]);
    // (breadth first, in the listing's order: a folder reached by a link
    // too is listed under its own name)
    let mut todo = std::collections::VecDeque::from([String::new()]);
    while let Some(rel) = todo.pop_front() {
        let Ok(entries) = list(root, &rel) else {
            continue;
        };
        for e in entries {
            let child = if rel.is_empty() {
                e.name.clone()
            } else {
                format!("{rel}/{}", e.name)
            };
            if e.dir {
                if let Ok(c) = root.path.join(&child).canonicalize()
                    && seen.insert(c)
                {
                    todo.push_back(child);
                }
            } else if kind_of(&e.name) == "tex" {
                out.push(child);
                if out.len() >= FIND_MAX {
                    return out;
                }
            }
        }
    }
    out.sort();
    out
}

/// The folder a document's session runs in: the nearest from its file's
/// up to the root that holds its settings (`phitex.toml`, `.latexmkrc`,
/// `latexmkrc`), else the root: where `phitex watch` would be run on it.
pub fn session_dir(root: &Path, rel: &str) -> PathBuf {
    let file = root.join(rel);
    let mut d = file.parent();
    while let Some(x) = d {
        if [crate::config::FILE, ".latexmkrc", "latexmkrc"]
            .iter()
            .any(|f| x.join(f).is_file())
        {
            return x.to_path_buf();
        }
        if x == root {
            break;
        }
        d = x.parent();
    }
    root.to_path_buf()
}

/// A document's address under the index (`d/ID/`): from its path, so a
/// tab left open finds it again in the next watch.
pub fn doc_id(rel: &str) -> String {
    let h = crate::tex::Fnv::new().add(rel.as_bytes()).0;
    format!("{:012x}", h & 0xffff_ffff_ffff)
}

/// The folder `rel` is in (`""`: the root).
fn parent(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |x| x.0)
}

/// The document opened for `rel`: the file its `% !TEX root` names
/// (from its folder, a `.tex` file inside the root), else itself; and
/// why another one, or why not the one named.
pub fn root_of(root: &Root, rel: &str) -> (String, Option<String>) {
    let Ok(file) = inside(root, rel) else {
        return (rel.to_owned(), None);
    };
    let mut head = Vec::new();
    if std::fs::File::open(&file)
        .and_then(|f| f.take(8192).read_to_end(&mut head))
        .is_err()
    {
        return (rel.to_owned(), None);
    }
    let (_, named) = crate::config::magic_comments(&String::from_utf8_lossy(&head));
    let Some(named) = named.filter(|n| !n.is_empty()) else {
        return (rel.to_owned(), None);
    };
    let here = parent(rel);
    // (the name from the file's folder, `..` taken in turn, never above the root)
    let mut parts: Vec<&str> = here.split('/').filter(|c| !c.is_empty()).collect();
    let mut ok = !named.starts_with('/') && !named.contains('\\');
    for c in named.split('/') {
        match c {
            "" | "." => {}
            ".." => ok &= parts.pop().is_some(),
            c => parts.push(c),
        }
    }
    let target = parts.join("/");
    let target = if Path::new(&target).extension().is_none() {
        format!("{target}.tex")
    } else {
        target
    };
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if ok && kind_of(&target) == "tex" && inside(root, &target).is_ok_and(|p| p.is_file()) {
        if target == rel {
            return (target, None);
        }
        return (
            target.clone(),
            Some(format!(
                "Opened {target}: {name} names it as its root (% !TEX root)"
            )),
        );
    }
    (
        rel.to_owned(),
        Some(format!(
            "{name} names {named} as its root (% !TEX root), not a .tex file in this folder: opened {name} itself"
        )),
    )
}

// ---------------------------------------------------------------------
// The sessions.

/// A document's session, a `phitex watch` of its own.
struct Running {
    stdin: Option<ChildStdin>,
    pid: u32,
    epoch: u64,
    /// Its viewer's address (once it said it).
    url: Option<String>,
    /// Ended by the watch (quit, the memory budget), not on its own.
    stopping: bool,
}

/// A document opened in this run.
struct Doc {
    /// The last build: "none" (not built), "building", "ok", "errors".
    build: &'static str,
    /// Its build waits for another document's.
    queued: bool,
    errors: usize,
    pages: usize,
    /// Why its session ended or failed.
    message: Option<String>,
    run: Option<Running>,
    /// Building on a change (a tab shows it, or it was just opened);
    /// else paused, kept warm.
    on: bool,
    /// Its session ended on its own: its tabs are not let in again until
    /// it is opened again (a session that fails at its start would be
    /// started again by its tab's every try).
    held: bool,
    /// The tabs showing it (their WebSockets, numbered).
    tabs: Vec<(u64, TcpStream)>,
    /// When a tab last showed it (the watch's own clock: [`State::clock`]).
    viewed: u64,
    /// Its session's status line and mark, and what its build is doing.
    status: String,
    ok: Option<bool>,
    busy: String,
    last_error: Option<String>,
    /// No tab shows it: when it stops by itself (`--auto-stop`), and the
    /// wait's number (a tab back, or a stop, makes it another: the wait
    /// that ends finds it changed and does nothing).
    stops_at: Option<SystemTime>,
    idle: u64,
    /// While it builds: its build's lines (the spinner and its tree, as
    /// its session draws them, [`crate::ui::RELAY`]); empty between builds.
    tree: Vec<String>,
    /// Its last printed lines (the build's result, its problems): the
    /// tree's lines under it between builds.
    recent: std::collections::VecDeque<String>,
}

impl Doc {
    fn new() -> Doc {
        Doc {
            build: "none",
            queued: false,
            errors: 0,
            pages: 0,
            message: None,
            run: None,
            on: false,
            held: false,
            tabs: Vec::new(),
            viewed: 0,
            status: String::new(),
            ok: None,
            busy: String::new(),
            last_error: None,
            stops_at: None,
            idle: 0,
            tree: Vec::new(),
            recent: std::collections::VecDeque::new(),
        }
    }

    /// A line to its session (a key, `pause`, `resume`, `quit`).
    fn send(&mut self, line: &str) {
        if let Some(i) = self.run.as_mut().and_then(|r| r.stdin.as_mut()) {
            let _ = writeln!(i, "{line}");
            let _ = i.flush();
        }
    }

    /// Its session asked to end, as `q` (its records stored, the exact
    /// PDF written), its standard input closed after.
    fn stop(&mut self) {
        self.send("quit");
        if let Some(r) = self.run.as_mut() {
            r.stopping = true;
            r.stdin = None;
        }
    }

    /// Its tabs' connections cut.
    fn cut(&mut self) {
        for (_, s) in self.tabs.drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    /// Its session runs, and is not ending.
    fn live(&self) -> bool {
        self.run.as_ref().is_some_and(|r| !r.stopping)
    }

    fn json(&self) -> Value {
        json!({
            "build": if self.queued { "waiting" } else { self.build },
            "errors": self.errors,
            "pages": self.pages,
            "tabs": self.tabs.len(),
            "live": self.live(),
            "message": self.message,
            "stops_at": self.stops_at.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| u64::try_from(d.as_millis()).unwrap_or(0)),
        })
    }

    /// Its state in words, as the file manager's strip says it.
    fn words(&self, now: SystemTime) -> String {
        if !self.live() {
            return "stopped".to_owned();
        }
        if let Some(t) = self.stops_at.filter(|_| self.tabs.is_empty()) {
            let left = t.duration_since(now).unwrap_or_default().as_secs();
            return if left >= 60 {
                format!("No viewer · stops in {} min", left.div_ceil(60))
            } else {
                format!("No viewer · stops in {left} s")
            };
        }
        match (self.queued, self.build) {
            (true, _) => "Waiting…".to_owned(),
            (_, "building") => "Building…".to_owned(),
            (_, "ok") if self.pages == 1 => "Built · 1 page".to_owned(),
            (_, "ok") => format!("Built · {} pages", self.pages),
            (_, "errors") if self.errors == 1 => "1 error".to_owned(),
            (_, "errors") => format!("{} errors", self.errors),
            _ => "Starting…".to_owned(),
        }
    }
}

#[derive(Default)]
struct State {
    /// The documents opened this run, by path from the root.
    docs: BTreeMap<String, Doc>,
    /// Every document address handed out or asked for: its path.
    ids: HashMap<String, String>,
    /// Changed at every change of a document's state.
    version: u64,
    epoch: u64,
    /// The watch's clock for [`Doc::viewed`]: one tick an event.
    clock: u64,
    /// The watch is quitting: no session starts any more (a tab cut
    /// joins again at once, and would start its document's anew).
    quitting: bool,
    /// The folder's documents (`.tex` files with a `\documentclass`),
    /// found once at the start: the terminal's tree lists them, so Enter
    /// starts one with no browser first.
    found: Vec<String>,
    /// The document whose session holds the build's turn, as the sessions
    /// said it, and the turns said taken by others meanwhile, told once it
    /// lets go ([`told`]).
    turn: Option<String>,
    turns_waiting: Vec<(String, Value)>,
}

/// What wakes the watch's loop.
enum Ev {
    Changed,
    /// ↑ (-1) or ↓ (1) on the terminal: the highlight moved.
    Move(i32),
    /// Enter on the terminal.
    Enter,
    /// A key, or a line on a pipe (its key, and the document it names).
    Key(Key, Option<String>),
}

pub struct Shared {
    root: Root,
    url: String,
    token: String,
    st: Mutex<State>,
    cv: Condvar,
    /// The folders shown changed this many times (their listings sent
    /// again).
    files: AtomicU64,
    /// The folders a page shows (the index's, a Files column's), each
    /// watched alone, not its subfolders, while one does: how many pages
    /// show it. Nothing else is watched: a folder of a hundred thousand
    /// folders starts at once, and changes nobody looks at cost nothing.
    shown: Mutex<HashMap<String, usize>>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    /// A session's command line, before its file.
    args: Vec<String>,
    turns: PathBuf,
    tx: Mutex<mpsc::Sender<Ev>>,
    ui: Ui,
    /// The memory the sessions may keep together, in bytes.
    budget: u64,
    /// How long a document no tab shows keeps running (none: for ever).
    auto_stop: Option<Duration>,
    /// The documents' "nothing written here" said (once a watch).
    unwritten_said: AtomicBool,
}

impl Shared {
    fn changed(&self, st: &mut State) {
        st.version += 1;
        self.cv.notify_all();
        let _ = lock(&self.tx).send(Ev::Changed);
    }

    /// The path document address `id` stands for: one handed out, else
    /// `hint` (the address's `?path=`, a tab left open from the last
    /// watch) when it is that id's. Nothing is walked for it.
    fn rel_of(&self, id: &str, hint: Option<&str>) -> Option<String> {
        if let Some(r) = lock(&self.st).ids.get(id) {
            return Some(r.clone());
        }
        let rel = hint
            .filter(|h| doc_id(h) == id && kind_of(h) == "tex" && inside(&self.root, h).is_ok())?
            .to_owned();
        lock(&self.st).ids.insert(id.to_owned(), rel.clone());
        Some(rel)
    }

    /// Quick open's list: every `.tex` file, walked when asked (no
    /// folder is watched for it).
    fn found(&self) -> Vec<String> {
        find_tex(&self.root)
    }

    /// Folder `rel` shown by one more page: watched (alone) from the
    /// first.
    fn show(&self, rel: &str) {
        let mut shown = lock(&self.shown);
        let n = shown.entry(rel.to_owned()).or_insert(0);
        *n += 1;
        if *n == 1 {
            if let (Some(w), Ok(p)) = (lock(&self.watcher).as_mut(), inside(&self.root, rel)) {
                let _ = w.watch(&p, RecursiveMode::NonRecursive);
            }
            self.ui
                .event(&json!({"event": "watching", "folders": shown.len()}));
        }
    }

    /// Folder `rel` shown by one page less: no longer watched once none
    /// shows it.
    fn hide(&self, rel: &str) {
        let mut shown = lock(&self.shown);
        let Some(n) = shown.get_mut(rel) else { return };
        *n -= 1;
        if *n == 0 {
            shown.remove(rel);
            if let (Some(w), Ok(p)) = (lock(&self.watcher).as_mut(), inside(&self.root, rel)) {
                let _ = w.unwatch(&p);
            }
            self.ui
                .event(&json!({"event": "watching", "folders": shown.len()}));
        }
    }
}

/// The folder a page shows, watched while it does ([`Shared::show`]).
struct Showing<'a> {
    sh: &'a Shared,
    dir: Option<String>,
}

impl Showing<'_> {
    fn set(&mut self, dir: &str) {
        if self.dir.as_deref() == Some(dir) {
            return;
        }
        self.sh.show(dir);
        if let Some(old) = self.dir.replace(dir.to_owned()) {
            self.sh.hide(&old);
        }
    }
}

impl Drop for Showing<'_> {
    fn drop(&mut self) {
        if let Some(d) = self.dir.take() {
            self.sh.hide(&d);
        }
    }
}

/// The command line of a session: the watch's (`args`, after the
/// program) without its folder (`dir`), `--open`, `--json`, `--port` and
/// `--memory`: the session's viewer is the index's, its events come here.
pub fn session_args(args: &[String], dir: &str) -> Vec<String> {
    // (the folder: the word whose removal leaves no file, `-o out out`'s second)
    let at = (0..args.len()).rev().find(|&i| {
        args[i] == dir && {
            let mut t = args.to_vec();
            t.remove(i);
            crate::modern::parse_options(&t).is_ok_and(|o| o.file.is_none())
        }
    });
    let mut v = Vec::new();
    let mut k = 0;
    while k < args.len() {
        let a = &args[k];
        if Some(k) != at {
            match a.as_str() {
                "--open" | "--json" => {}
                "--port" | "--memory" | "--auto-stop" => k += 1,
                _ if a.starts_with("--port=")
                    || a.starts_with("--memory=")
                    || a.starts_with("--auto-stop=") => {}
                _ => v.push(a.clone()),
            }
        }
        k += 1;
    }
    v
}

/// The resident memory of process `pid`, in bytes (Linux; elsewhere none,
/// and the budget never ends a session).
fn rss_of(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let s = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
        let pages: u64 = s.split_whitespace().nth(1)?.parse().ok()?;
        return Some(pages * rustix::param::page_size() as u64);
    }
    #[allow(unreachable_code)]
    {
        let _ = pid;
        None
    }
}

/// The default memory budget: a quarter of the machine's, 4 GB where it
/// can't be read.
pub fn default_budget() -> u64 {
    #[cfg(target_os = "linux")]
    if let Ok(m) = std::fs::read_to_string("/proc/meminfo")
        && let Some(kb) = m
            .lines()
            .find_map(|l| l.strip_prefix("MemTotal:"))
            .and_then(|r| r.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
    {
        return kb * 1024 / 4;
    }
    4_000_000_000
}

/// The sessions over the budget ended: those no tab shows, the least
/// recently viewed first, until the rest fit.
fn enforce_budget(sh: &Shared, st: &mut State) {
    let mut total = 0u64;
    let mut idle: Vec<(u64, String, u64)> = Vec::new();
    for (r, d) in &st.docs {
        let Some(run) = d.run.as_ref().filter(|r| !r.stopping) else {
            continue;
        };
        let m = rss_of(run.pid).unwrap_or(0);
        total += m;
        if !d.on && d.tabs.is_empty() {
            idle.push((d.viewed, r.clone(), m));
        }
    }
    if total <= sh.budget {
        return;
    }
    idle.sort();
    let mut ended = false;
    for (_, r, m) in idle {
        if total <= sh.budget {
            break;
        }
        stop_doc(
            sh,
            st,
            &r,
            "memory",
            &format!(
                "stopped: the open documents' memory past {}",
                bytesize::ByteSize::b(sh.budget).display().si()
            ),
        );
        total = total.saturating_sub(m);
        ended = true;
    }
    if ended {
        sh.changed(st);
    }
}

/// Document `rel` stopped (`why`: "stopped" by hand, "idle", "memory";
/// `said` on the terminal): its session ends and its memory is given
/// back, its tabs cut and not let in again until it is opened again,
/// when it starts as any document does (from its saved graph).
fn stop_doc(sh: &Shared, st: &mut State, rel: &str, why: &str, said: &str) -> bool {
    let Some(d) = st.docs.get_mut(rel).filter(|d| d.live()) else {
        return false;
    };
    d.stop();
    d.cut();
    d.held = true;
    d.on = false;
    d.stops_at = None;
    d.idle += 1;
    d.message = Some(format!("{said}: opened again, it builds again"));
    sh.ui.line(
        &sh.ui
            .st
            .dim(&format!("{rel}: {said} (opened again, it builds again)")),
    );
    sh.ui
        .event(&json!({"event": "session", "doc": rel, "ended": why}));
    sh.changed(st);
    true
}

/// Document `rel`'s session started (generation `epoch`): its messages read
/// on threads of their own, into the state.
fn spawn(sh: &Arc<Shared>, rel: &str, epoch: u64) -> std::io::Result<Running> {
    let file = sh.root.path.join(rel);
    let dir = session_dir(&sh.root.path, rel);
    let mut arg = file
        .strip_prefix(&dir)
        .unwrap_or(&file)
        .to_string_lossy()
        .into_owned();
    if arg.starts_with('-') {
        arg = format!("./{arg}");
    }
    let mut child = Command::new(std::env::current_exe()?)
        .args(&sh.args)
        .arg(&arg)
        .args(["--port", "0"])
        .env(crate::ui::RELAY, "1")
        .env(
            crate::ui::RELAY_COLOR,
            if sh.ui.st.color { "1" } else { "0" },
        )
        .env(
            crate::ui::RELAY_WIDTH,
            crate::keys::width()
                .unwrap_or(100)
                .saturating_sub(6)
                .max(40)
                .to_string(),
        )
        .env(crate::watch::TURNS, &sh.turns)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let out = child.stdout.take();
    let err = child.stderr.take();
    if let Some(err) = err {
        let (sh, rel) = (sh.clone(), rel.to_owned());
        std::thread::spawn(move || {
            for l in BufReader::new(err).lines().map_while(Result::ok) {
                sh.ui
                    .line(&format!("{} {l}", sh.ui.st.dim(&format!("{rel}:"))));
            }
        });
    }
    {
        let (sh, rel) = (sh.clone(), rel.to_owned());
        std::thread::spawn(move || {
            if let Some(out) = out {
                for l in BufReader::new(out).lines().map_while(Result::ok) {
                    if let Ok(v) = serde_json::from_str::<Value>(&l) {
                        told(&sh, &rel, epoch, &v);
                    }
                }
            }
            // (its output closed: it ends)
            let code = child.wait().ok().and_then(|s| s.code());
            ended(&sh, &rel, epoch, code);
        });
    }
    Ok(Running {
        stdin,
        pid,
        epoch,
        url: None,
        stopping: false,
    })
}

/// What session `epoch` of `rel` said (a relayed message).
fn told(sh: &Shared, rel: &str, epoch: u64, v: &Value) {
    let ui = &sh.ui;
    let text = v["text"].as_str().unwrap_or("");
    let mut st = lock(&sh.st);
    let Some(d) = st.docs.get_mut(rel) else {
        return;
    };
    if d.run.as_ref().is_none_or(|r| r.epoch != epoch) {
        return;
    }
    let mut measure = false;
    let keep = |d: &mut Doc, l: String| {
        if l.trim().is_empty() {
            return;
        }
        d.recent.push_back(l);
        while d.recent.len() > 12 {
            d.recent.pop_front();
        }
    };
    match v["kind"].as_str().unwrap_or("") {
        // (its build's lines: the terminal's tree drawn again, the pages
        // told nothing)
        "tree" => {
            d.tree = v["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str().map(str::to_owned))
                .collect();
            drop(st);
            let _ = lock(&sh.tx).send(Ev::Changed);
            return;
        }
        "event" => {
            let e = &v["event"];
            match e["event"].as_str().unwrap_or("") {
                "viewer" => {
                    if let Some(r) = d.run.as_mut() {
                        r.url = e["url"].as_str().map(str::to_owned);
                    }
                }
                "started" => d.build = "building",
                // (a document's "nothing written here": the folder's,
                // said once for all of them)
                "unwritten" => {
                    if !sh.unwritten_said.swap(true, Ordering::AcqRel) {
                        let cols = crate::keys::width().unwrap_or(100);
                        for l in crate::ui::wrap(
                            &crate::watch::unwritten_banner("each document's PDF"),
                            cols,
                        ) {
                            ui.line(&ui.st.dim(&l));
                        }
                    }
                }
                "queued" => d.queued = e["on"] == true,
                // (a turn taken while another session's is still said held:
                // that one let go first (the lock is one), its "off" on
                // another pipe not read yet. Told after it, so that the
                // turns the watch says are in the order they were held)
                "turn" => {
                    let mut e = e.clone();
                    if let Some(o) = e.as_object_mut() {
                        o.insert("doc".into(), json!(rel));
                    }
                    if e["on"] == true {
                        if st.turn.as_deref().is_some_and(|h| h != rel) {
                            st.turns_waiting.push((rel.to_owned(), e));
                            return;
                        }
                        st.turn = Some(rel.to_owned());
                        ui.event(&e);
                    } else {
                        if st.turn.as_deref() == Some(rel) {
                            st.turn = None;
                        }
                        ui.event(&e);
                        next_turn(&sh.ui, &mut st);
                    }
                    return;
                }
                "build" => {
                    d.build = if e["ok"] == true { "ok" } else { "errors" };
                    d.errors = e["errors"].as_array().map_or(0, Vec::len);
                    d.pages = usize::try_from(e["pages"].as_u64().unwrap_or(0)).unwrap_or(0);
                    d.message = None;
                    d.queued = false;
                    measure = true;
                }
                "failed" => {
                    d.build = "errors";
                    d.errors = d.errors.max(1);
                    d.message = e["message"].as_str().map(str::to_owned);
                    d.queued = false;
                    measure = true;
                }
                _ => {}
            }
            // (`--json`: every session's events, each with its document)
            let mut e = e.clone();
            if let Some(o) = e.as_object_mut() {
                o.insert("doc".into(), json!(rel));
            }
            ui.event(&e);
        }
        "status" => {
            text.clone_into(&mut d.status);
            d.ok = v["ok"].as_bool();
        }
        "busy" => text.clone_into(&mut d.busy),
        "error" => {
            d.last_error = Some(text.to_owned());
            keep(d, format!("{}: {text}", ui.st.red("error")));
            ui.error(&format!("{rel}: {text}"));
        }
        "warning" => {
            keep(d, format!("{}: {text}", ui.st.yellow("warning")));
            ui.warning(&format!("{rel}: {text}"));
        }
        "note" => ui.note(&format!("{rel}: {text}")),
        "line" => {
            for l in text.lines() {
                keep(d, l.to_owned());
            }
            ui.line(&format!("{} {text}", ui.st.cyan(&format!("{rel}:"))));
        }
        _ => return,
    }
    sh.changed(&mut st);
    // (a build in: its memory with it, the budget checked)
    if measure {
        enforce_budget(sh, &mut st);
    }
}

/// The turn let go: the first one taken meanwhile told, now held.
fn next_turn(ui: &Ui, st: &mut State) {
    if st.turn.is_none() && !st.turns_waiting.is_empty() {
        let (rel, e) = st.turns_waiting.remove(0);
        st.turn = Some(rel);
        ui.event(&e);
    }
}

/// Session `epoch` of `rel` ended (`code`: its exit status).
fn ended(sh: &Shared, rel: &str, epoch: u64, code: Option<i32>) {
    let mut st = lock(&sh.st);
    // (its turn let go with it (its lock is the process's), told or not)
    st.turns_waiting.retain(|(r, _)| r != rel);
    if st.turn.as_deref() == Some(rel) {
        st.turn = None;
        sh.ui
            .event(&json!({"event": "turn", "on": false, "doc": rel}));
        next_turn(&sh.ui, &mut st);
    }
    let Some(d) = st.docs.get_mut(rel) else {
        return;
    };
    let Some(r) = d.run.take_if(|r| r.epoch == epoch) else {
        return;
    };
    d.on = false;
    d.queued = false;
    d.busy.clear();
    d.cut();
    if !r.stopping {
        // (on its own: said, and not started again by a tab still asking
        // until it is opened again)
        let why = d.last_error.clone().unwrap_or_else(|| match code {
            Some(c) => format!("its session ended (exit status {c})"),
            None => "its session ended".to_owned(),
        });
        sh.ui.warning(&format!("{rel}: {why}"));
        d.message = Some(why);
        d.held = true;
        if d.build == "building" || d.build == "none" {
            d.build = "errors";
            d.errors = d.errors.max(1);
        }
    }
    sh.ui
        .event(&json!({"event": "session", "doc": rel, "running": false}));
    sh.changed(&mut st);
}

/// Document `rel` shown: its session started, or resumed if kept.
/// `asked`: opened (its page loaded); else a tab joining, refused while
/// its session is held (ended on its own).
fn connect(sh: &Arc<Shared>, rel: &str, asked: bool) -> Result<(), String> {
    let mut st = lock(&sh.st);
    st.epoch += 1;
    st.clock += 1;
    let (epoch, clock) = (st.epoch, st.clock);
    if st.quitting {
        return Err("phitex watch is quitting".to_owned());
    }
    let d = st.docs.entry(rel.to_owned()).or_insert_with(Doc::new);
    d.viewed = clock;
    // (shown again: its auto-stop off)
    if d.stops_at.take().is_some() {
        d.idle += 1;
        sh.ui
            .event(&json!({"event": "session", "doc": rel, "auto_stop": null}));
    }
    if asked {
        d.held = false;
    }
    if d.held {
        return Err(format!("{rel}: its session ended"));
    }
    if d.on && d.run.is_some() {
        return Ok(());
    }
    match d.run.as_ref() {
        Some(r) if !r.stopping => {
            d.send("resume");
            d.on = true;
        }
        _ => {
            let r = spawn(sh, rel, epoch).map_err(|e| format!("{rel}: its session: {e}"))?;
            d.run = Some(r);
            d.on = true;
            d.message = None;
            d.last_error = None;
        }
    }
    sh.ui
        .event(&json!({"event": "session", "doc": rel, "connected": true}));
    sh.changed(&mut st);
    Ok(())
}

/// Document `rel`'s last tab gone: no builds, its session kept warm while
/// the budget allows.
fn disconnect(sh: &Arc<Shared>, st: &mut State, rel: &str) {
    st.clock += 1;
    let clock = st.clock;
    let Some(d) = st.docs.get_mut(rel) else {
        return;
    };
    d.viewed = clock;
    if d.on && d.live() {
        d.send("pause");
        d.on = false;
        sh.ui
            .event(&json!({"event": "session", "doc": rel, "connected": false}));
        // (no viewer left: it stops by itself after --auto-stop, unless a
        // tab comes back first)
        if let Some(wait) = sh.auto_stop {
            d.idle += 1;
            d.stops_at = Some(SystemTime::now() + wait);
            let (idle, rel, s) = (d.idle, rel.to_owned(), sh.clone());
            sh.ui
                .event(&json!({"event": "session", "doc": rel, "auto_stop": wait.as_secs_f64()}));
            std::thread::spawn(move || {
                std::thread::sleep(wait);
                let mut st = lock(&s.st);
                if st
                    .docs
                    .get(&rel)
                    .is_some_and(|d| d.idle == idle && d.tabs.is_empty())
                {
                    let after = span(wait);
                    stop_doc(
                        &s,
                        &mut st,
                        &rel,
                        "idle",
                        &format!("stopped: no viewer for {after}"),
                    );
                }
            });
        }
    }
    sh.changed(st);
    enforce_budget(sh, st);
}

// ---------------------------------------------------------------------
// The server: the index, raw files, and each document's viewer.

/// `%XX` escapes decoded (a path the browser sent); none if not UTF-8.
fn unescape(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut k = 0;
    while k < b.len() {
        if b[k] == b'%' {
            let h = std::str::from_utf8(b.get(k + 1..k + 3)?).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            k += 3;
        } else {
            out.push(b[k]);
            k += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A path for an address: each name's bytes but the safe ones escaped.
fn escape(rel: &str) -> String {
    let mut s = String::new();
    for b in rel.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            s.push(char::from(b));
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// Parameter `key` of a path's or an address's query, decoded.
fn query(path: &str, key: &str) -> Option<String> {
    let q = path.split_once('?')?.1;
    let q = q.split('#').next().unwrap_or(q);
    q.split('&')
        .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
        .and_then(|v| unescape(&v.replace('+', " ")))
}

fn redirect(w: &mut TcpStream, to: &str) {
    let _ = write!(
        w,
        "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
    );
    let _ = w.flush();
}

fn serve(sh: &Arc<Shared>, conn: TcpStream) {
    let Ok(mut w) = conn.try_clone() else { return };
    let mut r = BufReader::new(conn);
    let Some(req) = ws::read_request(&mut r) else {
        return;
    };
    if req.method != "GET" {
        let _ = ws::respond(
            &mut w,
            "405 Method Not Allowed",
            "text/plain",
            b"GET only\n",
        );
        return;
    }
    let prefix = format!("/{}/", sh.token);
    let Some(rest) = req.route().strip_prefix(&prefix).map(str::to_owned) else {
        let _ = ws::respond(&mut w, "404 Not Found", "text/plain", b"not found\n");
        return;
    };
    match rest.as_str() {
        "" | "index.html" => {
            // (the user's language for its words, as the documents' pages have it)
            let language = crate::config::prefs(None)
                .ok()
                .map(|p| serde_json::json!({ "language": p["language"] }));
            let page = crate::view::page_with(INDEX, String::new(), language.as_ref());
            let _ = ws::respond(&mut w, "200 OK", "text/html; charset=utf-8", &page);
        }
        "dir.js" => {
            let _ = ws::respond(&mut w, "200 OK", "text/javascript; charset=utf-8", SCRIPT);
        }
        "ping" => {
            let _ = ws::respond(&mut w, "200 OK", "text/plain", b"phitex watch DIR\n");
        }
        "ws" if req.is_upgrade() => {
            // (`?doc=ID&path=…`: a document's viewer asking, its Files panel)
            let doc = query(&req.path, "doc")
                .and_then(|id| sh.rel_of(&id, query(&req.path, "path").as_deref()));
            if let Ok(sock) = ws::upgrade(r.into_inner(), &req) {
                index_socket(sh, sock, doc);
            }
        }
        d if d.starts_with("raw/") => raw(sh, &d[4..], &mut w),
        d if d.starts_with("d/") => {
            let (id, sub) = d[2..].split_once('/').unwrap_or((&d[2..], ""));
            let (id, sub) = (id.to_owned(), sub.to_owned());
            document(sh, &id, &sub, &req, r, w);
        }
        _ => {
            let _ = ws::respond(&mut w, "404 Not Found", "text/plain", b"not found\n");
        }
    }
}

/// A PDF or a picture of the folder, as it is (`raw/PATH`).
fn raw(sh: &Shared, path: &str, w: &mut TcpStream) {
    let not = |w: &mut TcpStream| {
        let _ = ws::respond(
            w,
            "404 Not Found",
            "text/plain",
            b"not a file of this folder\n",
        );
    };
    let Some(rel) = unescape(path) else {
        return not(w);
    };
    let Some(ctype) = media_type(&rel) else {
        return not(w);
    };
    let Ok(p) = inside(&sh.root, &rel) else {
        return not(w);
    };
    match std::fs::read(&p) {
        Ok(b) => {
            let _ = ws::respond(w, "200 OK", ctype, &b);
        }
        Err(_) => not(w),
    }
}

/// A page saying why a document could not be opened, with the way back.
fn failed_page(rel: &str, why: &str) -> Vec<u8> {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{} · phitex watch</title><style>body{{margin:0;min-height:100vh;display:grid;place-items:center;font:15px/1.5 system-ui,sans-serif;background:#f6f7f9;color:#1b1f27}}@media (prefers-color-scheme: dark){{body{{background:#14171c;color:#e4e7ee}}a{{color:#8ab4ff}}}}main{{max-width:34em;padding:24px}}h1{{font-size:18px;margin:0 0 8px}}p{{margin:0 0 16px;opacity:.8}}</style></head><body><main><h1>{} could not be opened</h1><p>{}</p><a href=\"../../\">Back to the folder</a></main></body></html>",
        esc(rel),
        esc(rel),
        esc(why)
    )
    .into_bytes()
}

/// A request under `d/ID/`: the viewer's page (the document opened: its
/// session started), else its session's answer.
fn document(
    sh: &Arc<Shared>,
    id: &str,
    sub: &str,
    req: &ws::Request,
    r: BufReader<TcpStream>,
    mut w: TcpStream,
) {
    // (its path from the address, else from the page's, that asks: a tab
    // left open from the last watch names its document so)
    let hint =
        query(&req.path, "path").or_else(|| req.header("referer").and_then(|r| query(r, "path")));
    let Some(rel) = sh
        .rel_of(id, hint.as_deref())
        .filter(|rel| kind_of(rel) == "tex" && inside(&sh.root, rel).is_ok_and(|p| p.is_file()))
    else {
        let _ = ws::respond(
            &mut w,
            "404 Not Found",
            "text/html; charset=utf-8",
            &failed_page(
                "This document",
                "It is not a .tex file of this folder (any more).",
            ),
        );
        return;
    };
    match sub {
        "" | "index.html" => {
            // (a part naming its root: the root opened, its page saying why)
            let (open, why) = root_of(&sh.root, &rel);
            if open != rel {
                let to = doc_id(&open);
                lock(&sh.st).ids.insert(to.clone(), open.clone());
                let note = why
                    .map(|w| format!("&note={}", escape(&w)))
                    .unwrap_or_default();
                return redirect(&mut w, &format!("../{to}/?path={}{note}", escape(&open)));
            }
            if let Err(e) = connect(sh, &rel, true) {
                sh.ui.error(&e);
                let _ = ws::respond(
                    &mut w,
                    "500 Internal Server Error",
                    "text/html; charset=utf-8",
                    &failed_page(&rel, &e),
                );
                return;
            }
            let prefs = crate::config::prefs(None).ok();
            let page = crate::view::index_with(prefs.as_ref());
            let _ = ws::respond(&mut w, "200 OK", "text/html; charset=utf-8", &page);
        }
        "viewer.js" => {
            let _ = ws::respond(
                &mut w,
                "200 OK",
                "text/javascript; charset=utf-8",
                crate::view::SCRIPT,
            );
        }
        // (a tab of a session that ended on its own waits until the
        // document is opened again)
        "ping" => {
            let held = lock(&sh.st).docs.get(&rel).is_none_or(|d| d.held);
            let _ = if held {
                ws::respond(
                    &mut w,
                    "503 Service Unavailable",
                    "text/plain",
                    b"not running\n",
                )
            } else {
                let body = format!("phitex watch\nviewer {}\n", crate::view::viewer_hash());
                ws::respond(&mut w, "200 OK", "text/plain", body.as_bytes())
            };
        }
        "ws" if req.is_upgrade() => {
            if connect(sh, &rel, false).is_err() {
                let _ = ws::respond(
                    &mut w,
                    "503 Service Unavailable",
                    "text/plain",
                    b"not running\n",
                );
                return;
            }
            let Some(url) = session_url(sh, &rel) else {
                let _ = ws::respond(
                    &mut w,
                    "503 Service Unavailable",
                    "text/plain",
                    b"no session\n",
                );
                return;
            };
            // (a tab: counted while its WebSocket lasts; the last gone, the
            // session paused)
            let k = TABS.fetch_add(1, Ordering::Relaxed);
            if let Ok(c) = w.try_clone() {
                let mut st = lock(&sh.st);
                if let Some(d) = st.docs.get_mut(&rel) {
                    d.tabs.push((k, c));
                }
                sh.changed(&mut st);
            }
            let _ = proxy(r, req, &url, sub);
            let mut st = lock(&sh.st);
            if let Some(d) = st.docs.get_mut(&rel) {
                d.tabs.retain(|(j, _)| *j != k);
                if d.tabs.is_empty() {
                    disconnect(sh, &mut st, &rel);
                } else {
                    sh.changed(&mut st);
                }
            }
        }
        _ => match session_url(sh, &rel) {
            Some(url) => {
                let _ = proxy(r, req, &url, sub);
            }
            None => {
                let _ = ws::respond(
                    &mut w,
                    "503 Service Unavailable",
                    "text/plain",
                    b"not running\n",
                );
            }
        },
    }
}

/// The tabs' WebSockets, numbered.
static TABS: AtomicU64 = AtomicU64::new(0);

/// Document `rel`'s session's viewer address, waited for while its
/// session starts; none once it has no session.
fn session_url(sh: &Shared, rel: &str) -> Option<String> {
    let mut st = lock(&sh.st);
    loop {
        let run = st.docs.get(rel)?.run.as_ref()?;
        if let Some(u) = &run.url {
            return Some(u.clone());
        }
        st = sh.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
    }
}

/// The request passed to the session's server at `base`
/// (`http://127.0.0.1:PORT/TOKEN/`) as `sub`, and its bytes both ways
/// until either side closes (a response, or a WebSocket's life).
fn proxy(r: BufReader<TcpStream>, req: &ws::Request, base: &str, sub: &str) -> std::io::Result<()> {
    let bad = || std::io::Error::other("a session's address");
    let (host, path) = base
        .strip_prefix("http://")
        .and_then(|b| b.split_once('/'))
        .ok_or_else(bad)?;
    let mut up = TcpStream::connect(host)?;
    let _ = up.set_nodelay(true);
    let query = req
        .path
        .split_once('?')
        .map(|q| format!("?{}", q.1))
        .unwrap_or_default();
    let mut head = format!("{} /{path}{sub}{query} HTTP/1.1\r\n", req.method);
    for (k, v) in &req.headers {
        if k != "host" {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    head.push_str(&format!("host: {host}\r\n\r\n"));
    up.write_all(head.as_bytes())?;
    // (what the browser sent past the request's head, then the rest)
    up.write_all(r.buffer())?;
    let mut client = r.into_inner();
    let _ = client.set_read_timeout(None);
    let (mut up_r, mut client_w) = (up.try_clone()?, client.try_clone()?);
    let back = std::thread::spawn(move || {
        let _ = std::io::copy(&mut up_r, &mut client_w);
        let _ = client_w.shutdown(Shutdown::Both);
    });
    let _ = std::io::copy(&mut client, &mut up);
    let _ = up.shutdown(Shutdown::Both);
    let _ = back.join();
    Ok(())
}

/// Folder `dir`'s listing for the file manager: its entries, each
/// document's state where it was opened this run.
fn folder(sh: &Shared, dir: &str) -> Result<Value, String> {
    let entries = list(&sh.root, dir)?;
    let mut st = lock(&sh.st);
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        let path = if dir.is_empty() {
            e.name.clone()
        } else {
            format!("{dir}/{}", e.name)
        };
        let kind = if e.dir { "dir" } else { kind_of(&e.name) };
        let mut v = json!({
            "name": e.name,
            "path": path,
            "kind": kind,
            "mtime": e.mtime,
            "size": e.size,
        });
        if kind == "tex" {
            let id = doc_id(&path);
            st.ids.insert(id.clone(), path.clone());
            v["id"] = json!(id);
            if let Some(d) = st.docs.get(&path) {
                v["doc"] = d.json();
            }
        }
        out.push(v);
    }
    Ok(json!({
        "event": "folder",
        "root": root_name(&sh.root.path),
        "dir": dir,
        "entries": out,
        "running": running_json(&st),
    }))
}

/// The documents whose session runs, for the file manager's Running strip.
fn running_json(st: &State) -> Vec<Value> {
    st.docs
        .iter()
        .filter(|(_, d)| d.live())
        .map(|(r, d)| {
            let mut v = d.json();
            v["path"] = json!(r);
            v["id"] = json!(doc_id(r));
            v
        })
        .collect()
}

fn root_name(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The file manager's WebSocket (the index's, a viewer's Files panel):
/// the folder it shows sent again whenever it changes; its requests:
/// `list` a folder, `find` every document (quick open). `doc`: the
/// document of the viewer asking, which it starts in.
fn index_socket(sh: &Arc<Shared>, mut sock: WebSocket<TcpStream>, doc: Option<String>) {
    let mut dir: Option<String> = None;
    let mut watching = Showing { sh, dir: None };
    let hello = json!({
        "event": "hello",
        "root": root_name(&sh.root.path),
        "where": crate::cache::home_relative(&sh.root.path),
        "doc": doc.as_ref().map(|r| json!({"path": r, "id": doc_id(r), "dir": parent(r)})),
    });
    if sock.send(Message::text(hello.to_string())).is_err() {
        return;
    }
    // (what was sent last, and the versions it was made at)
    let mut sent = String::new();
    let mut at = (u64::MAX, u64::MAX);
    loop {
        match sock.read() {
            Ok(Message::Text(t)) => {
                let req: Value = serde_json::from_str(t.as_str()).unwrap_or_default();
                let reply = match req["op"].as_str().unwrap_or("") {
                    "list" => {
                        let want = req["dir"].as_str().unwrap_or("");
                        match folder(sh, want) {
                            Ok(v) => {
                                dir = Some(want.to_owned());
                                watching.set(want);
                                sent = v.to_string();
                                at = (sh.files.load(Ordering::Acquire), lock(&sh.st).version);
                                Some(sent.clone())
                            }
                            Err(e) => Some(
                                json!({"event": "error", "dir": want, "message": e}).to_string(),
                            ),
                        }
                    }
                    // (the Running strip's Stop, and Stop all)
                    "stop" => {
                        let rel = req["path"].as_str().unwrap_or("");
                        let mut st = lock(&sh.st);
                        (!stop_doc(sh, &mut st, rel, "stopped", "stopped")).then(|| {
                            json!({"event": "error", "message": format!("{rel} is not running")})
                                .to_string()
                        })
                    }
                    "stop-all" => {
                        let mut st = lock(&sh.st);
                        for r in running(&st) {
                            stop_doc(sh, &mut st, &r, "stopped", "stopped");
                        }
                        None
                    }
                    "find" => {
                        let files: Vec<Value> = sh
                            .found()
                            .into_iter()
                            .map(|p| {
                                let id = doc_id(&p);
                                lock(&sh.st).ids.insert(id.clone(), p.clone());
                                json!({"path": p, "id": id})
                            })
                            .collect();
                        Some(json!({"event": "found", "files": files}).to_string())
                    }
                    _ => None,
                };
                if let Some(m) = reply
                    && sock.send(Message::text(m)).is_err()
                {
                    break;
                }
            }
            Ok(Message::Close(_)) => break,
            Err(e) if ws::timed_out(&e) => {}
            Err(_) => break,
            Ok(_) => {}
        }
        // (the folder shown changed, or a document's state: sent again
        // when what it shows differs)
        let Some(d) = dir.clone() else { continue };
        let now = (sh.files.load(Ordering::Acquire), lock(&sh.st).version);
        if now == at {
            continue;
        }
        at = now;
        let m = if let Ok(v) = folder(sh, &d) {
            v.to_string()
        } else {
            // (the folder gone: the nearest one still there)
            let mut up = parent(&d).to_owned();
            while list(&sh.root, &up).is_err() && !up.is_empty() {
                up = parent(&up).to_owned();
            }
            dir = Some(up.clone());
            watching.set(&up);
            at = (u64::MAX, u64::MAX);
            let Ok(v) = folder(sh, &up) else { continue };
            v.to_string()
        };
        if m != sent {
            if sock.send(Message::text(m.clone())).is_err() {
                break;
            }
            sent = m;
        }
    }
}

// ---------------------------------------------------------------------
// The watch's loop: the folder's changes, the keys, the status lines.

/// Whether a change of `p` may change a listing: not inside a hidden
/// folder, not the cache.
fn lists(root: &Root, p: &Path) -> bool {
    let Ok(rel) = p.strip_prefix(&root.path) else {
        return false;
    };
    // (a hidden file is not listed either: its folder's listing does not
    // change with it)
    if rel
        .components()
        .any(|c| hidden(&c.as_os_str().to_string_lossy()))
    {
        return false;
    }
    root.cache.as_ref().is_none_or(|k| !p.starts_with(k))
}

/// A line on standard input (a pipe): its key and the document it names
/// (`r`, `r paper/main.tex`, `quit`).
fn line_of(l: &str) -> (Key, Option<String>) {
    let l = l.trim();
    let (k, rest) = l.split_once(char::is_whitespace).unwrap_or((l, ""));
    let rest = rest.trim();
    let doc = (!rest.is_empty()).then(|| rest.to_owned());
    let key = match k {
        "" => Key::Rebuild,
        "quit" => Key::Quit,
        "clean" => Key::CleanRebuild,
        k if k.chars().count() == 1 => {
            let c = k.chars().next().unwrap_or(' ');
            Key::of(c).unwrap_or(Key::Other(c))
        }
        k => Key::Other(k.chars().next().unwrap_or(' ')),
    };
    (key, doc)
}

/// A key read on a terminal, its escape sequence decoded.
#[derive(Debug, PartialEq, Eq)]
enum Input {
    Up,
    Down,
    Enter,
    Char(char),
}

/// A terminal's bytes to keys: ↑ and ↓ (`ESC [ A`, `ESC O A`, …), Enter,
/// and the other characters (UTF-8 put together); other escape
/// sequences, ← → and the function keys among them, dropped whole.
#[derive(Default)]
struct Decoder {
    /// An escape sequence's bytes so far, or a character's.
    seq: Vec<u8>,
}

impl Decoder {
    fn push(&mut self, b: u8) -> Option<Input> {
        if self.seq.first() == Some(&0x1b) {
            self.seq.push(b);
            match (self.seq.len(), b) {
                (2, b'[' | b'O') => return None,
                // (ESC alone, then another key: that key)
                (2, _) => {
                    self.seq.clear();
                    return self.push(b);
                }
                (_, b'A') => {
                    self.seq.clear();
                    return Some(Input::Up);
                }
                (_, b'B') => {
                    self.seq.clear();
                    return Some(Input::Down);
                }
                (_, b) if b.is_ascii_alphabetic() || b == b'~' => {
                    self.seq.clear();
                    return None;
                }
                _ => return None,
            }
        }
        if b == 0x1b {
            self.seq = vec![b];
            return None;
        }
        if b == b'\r' || b == b'\n' {
            self.seq.clear();
            return Some(Input::Enter);
        }
        self.seq.push(b);
        match std::str::from_utf8(&self.seq) {
            Ok(t) => {
                let c = t.chars().next();
                self.seq.clear();
                c.map(Input::Char)
            }
            Err(e) if e.error_len().is_some() || self.seq.len() >= 4 => {
                self.seq.clear();
                None
            }
            Err(_) => None,
        }
    }
}

/// Standard input's keys (a terminal's) or lines (a pipe's), to `tx`. A
/// terminal's end quits; a pipe's does not (as `phitex watch FILE`).
fn read_keys(tx: &mpsc::Sender<Ev>, raw: bool) {
    if raw {
        let mut dec = Decoder::default();
        for b in std::io::stdin().lock().bytes() {
            let Ok(b) = b else { break };
            let ev = match dec.push(b) {
                None => continue,
                Some(Input::Up) => Ev::Move(-1),
                Some(Input::Down) => Ev::Move(1),
                Some(Input::Enter) => Ev::Enter,
                Some(Input::Char(c)) => match Key::of(c) {
                    Some(Key::Suspend) => {
                        keys::suspend();
                        continue;
                    }
                    Some(k) => Ev::Key(k, None),
                    None => continue,
                },
            };
            if tx.send(ev).is_err() {
                return;
            }
        }
        let _ = tx.send(Ev::Key(Key::Quit, None));
    } else {
        for l in std::io::stdin().lock().lines() {
            let Ok(l) = l else { break };
            let (k, doc) = line_of(&l);
            if tx.send(Ev::Key(k, doc)).is_err() {
                return;
            }
        }
    }
}

/// The documents whose session runs.
/// The terminal tree's documents, in its order: those opened this run,
/// then the folder's others ([`State::found`]).
fn listed(st: &State) -> Vec<String> {
    let mut v: Vec<String> = st.docs.keys().cloned().collect();
    v.extend(
        st.found
            .iter()
            .filter(|r| !st.docs.contains_key(*r))
            .cloned(),
    );
    v
}

/// The folder's documents for the terminal's tree: the `.tex` files with
/// a `\documentclass` (each one's head read) in the folder and in its
/// folders one level down, at most [`FOUND_MAX`]: never a walk of a large
/// tree (a folder watch starts at once, and costs nothing for folders no
/// one looks at).
fn documents(root: &Root) -> Vec<String> {
    let mut tex = Vec::new();
    let top = list(root, "").unwrap_or_default();
    for e in &top {
        if !e.dir && kind_of(&e.name) == "tex" {
            tex.push(e.name.clone());
        }
    }
    for d in top.iter().filter(|e| e.dir).take(200) {
        for e in list(root, &d.name).unwrap_or_default() {
            if !e.dir && kind_of(&e.name) == "tex" {
                tex.push(format!("{}/{}", d.name, e.name));
            }
        }
    }
    tex.sort();
    tex.into_iter()
        .filter(|r| {
            let Ok(f) = std::fs::File::open(root.path.join(r)) else {
                return false;
            };
            let mut b = Vec::new();
            let _ = std::io::Read::read_to_end(&mut std::io::Read::take(f, 1 << 16), &mut b);
            crate::config::is_document(&String::from_utf8_lossy(&b))
        })
        .take(FOUND_MAX)
        .collect()
}

/// The folder's documents the terminal's tree lists, at most.
const FOUND_MAX: usize = 30;

fn running(st: &State) -> Vec<String> {
    st.docs
        .iter()
        .filter(|(_, d)| d.live())
        .map(|(r, _)| r.clone())
        .collect()
}

/// The documents of the terminal's tree: every one opened this run, in
/// order, each with its state in words and whether it is well.
fn rows(st: &State, now: SystemTime) -> Vec<(String, String, usize, Option<bool>)> {
    listed(st)
        .into_iter()
        .map(|r| match st.docs.get(&r) {
            Some(d) => {
                let ok = if d.live() { d.ok } else { None };
                (r, d.words(now), d.tabs.len(), ok)
            }
            None => (r, "not started · Enter starts it".to_owned(), 0, None),
        })
        .collect()
}

/// The terminal's tree (the status lines under what is printed): the
/// folder's line, then a line a document opened this run with its state,
/// the highlighted one marked (`cursor`: 0 the folder's line, every open
/// document, `k` the k-th document).
fn tree_lines(
    shown_dir: &str,
    docs: &[(String, String, usize, Option<bool>)],
    cursor: usize,
    nested: &[Vec<String>],
    max: usize,
) -> Vec<(String, Option<bool>)> {
    let open = docs.iter().filter(|d| d.1 != "stopped").count();
    let mark = |k: usize| if k == cursor { "▸" } else { " " };
    let head = if docs.is_empty() {
        format!("{shown_dir} · no document open yet: pick one in the browser")
    } else {
        format!(
            "{}{shown_dir} · {open} open{} · ↑↓ highlight, Enter open, x stop",
            mark(0),
            if cursor == 0 {
                " · keys act on all"
            } else {
                ""
            }
        )
    };
    let mut out = vec![(head, None)];
    let width = docs.iter().map(|d| d.0.chars().count()).max().unwrap_or(0);
    // (the lines under the documents, as many as the terminal has room
    // for: the highlighted one's first, then each other's in order)
    let max = max.max(2);
    let shown_docs = docs.len().min(max - 1);
    let mut room = max - 1 - shown_docs;
    let mut take = vec![0usize; docs.len()];
    let hl = cursor.checked_sub(1).filter(|&h| h < shown_docs);
    if let Some(h) = hl {
        take[h] = nested.get(h).map_or(0, Vec::len).min(room);
        room -= take[h];
    }
    for (k, t) in take.iter_mut().enumerate().take(shown_docs) {
        if Some(k) != hl {
            *t = nested.get(k).map_or(0, Vec::len).min(room);
            room -= *t;
        }
    }
    for (k, (r, words, tabs, ok)) in docs.iter().enumerate().take(shown_docs) {
        let tabs = match tabs {
            0 => String::new(),
            1 => " · 1 tab".to_owned(),
            n => format!(" · {n} tabs"),
        };
        let pad = " ".repeat(width - r.chars().count());
        out.push((format!("{} {r}{pad}  {words}{tabs}", mark(k + 1)), *ok));
        for l in nested.get(k).into_iter().flatten().take(take[k]) {
            out.push((format!("{}{l}", crate::ui::NESTED), None));
        }
    }
    if shown_docs < docs.len() {
        // (the last line says how many more, not one of them)
        out.pop();
        out.push((format!("  … {} more", docs.len() - shown_docs + 1), None));
    }
    out
}

/// The lines under document `d` in the terminal's tree: while it builds,
/// its build's own lines (the spinner and the tree a single file's watch
/// draws); else its last lines (the result, its errors); `highlighted`:
/// up to six, else the build's first two or the last one.
fn nested_of(d: &Doc, highlighted: bool) -> Vec<String> {
    if !d.live() {
        return Vec::new();
    }
    if !d.tree.is_empty() {
        let n = if highlighted { 6 } else { 2 };
        return d.tree.iter().take(n).cloned().collect();
    }
    // (another's: its result, its session's own status line as a single
    // file's watch draws it, "main.tex · build 3 · 12 pages · 80 ms")
    if !highlighted && !d.status.is_empty() {
        return vec![d.status.clone()];
    }
    let n = if highlighted { 6 } else { 1 };
    let skip = d.recent.len().saturating_sub(n);
    d.recent.iter().skip(skip).cloned().collect()
}

/// The status lines drawn (in place, below what is printed).
fn statuses(sh: &Shared, cursor: usize, shown_dir: &str) {
    let st = lock(&sh.st);
    let order = listed(&st);
    let nested: Vec<Vec<String>> = order
        .iter()
        .enumerate()
        .map(|(k, r)| {
            st.docs
                .get(r)
                .map(|d| nested_of(d, cursor == k + 1))
                .unwrap_or_default()
        })
        .collect();
    // (the terminal's height less a line for the cursor: never more lines
    // than it has, the older lines scrolled away above)
    let max = crate::keys::height().unwrap_or(40).saturating_sub(1);
    let lines = tree_lines(
        shown_dir,
        &rows(&st, SystemTime::now()),
        cursor,
        &nested,
        max,
    );
    drop(st);
    sh.ui.statuses(&lines);
}

/// Watch folder `dir` (`o`: the command line's options, `args` its words
/// after the program); never returns.
#[allow(clippy::too_many_lines)]
pub fn main(dir: &Path, o: &Options, args: &[String], ui: &Ui) -> ! {
    let st = ui.st;
    let fail = |e: &str| -> ! {
        ui.error(e);
        std::process::exit(crate::EXIT_USAGE);
    };
    if !o.view {
        fail(
            "a folder's watch shows it in the viewer: --no-view needs a file (phitex watch --no-view paper.tex)",
        );
    }
    let root = dir
        .canonicalize()
        .unwrap_or_else(|e| fail(&format!("can't watch {}: {e}", dir.display())));
    let shown_dir = o.file.clone().unwrap_or_else(|| ".".to_owned());
    let (tx, rx) = mpsc::channel::<Ev>();
    let listener =
        crate::view::listen(o.port, &root).unwrap_or_else(|e| fail(&format!("the viewer: {e}")));
    let port = listener
        .local_addr()
        .map_or_else(|e| fail(&format!("the viewer: {e}")), |a| a.port());
    let token = crate::view::doc_token(&root);
    let url = format!("http://127.0.0.1:{port}/{token}/");
    // (the lock the sessions build under, one at a time)
    let turns = std::env::temp_dir().join(format!("phitex-turns-{}", std::process::id()));
    let sh = Arc::new(Shared {
        root: Root::new(root.clone()),
        url: url.clone(),
        token,
        st: Mutex::new(State::default()),
        cv: Condvar::new(),
        files: AtomicU64::new(0),
        shown: Mutex::new(HashMap::new()),
        watcher: Mutex::new(None),
        args: session_args(args, &shown_dir),
        turns: turns.clone(),
        tx: Mutex::new(tx.clone()),
        ui: ui.clone(),
        budget: o.memory.unwrap_or_else(default_budget),
        auto_stop: o.auto_stop.unwrap_or(Some(AUTO_STOP)),
        unwritten_said: AtomicBool::new(false),
    });
    // (the folder's documents, for the terminal's tree: found on a thread
    // of their own, a large folder's walk never in the way)
    {
        let s = sh.clone();
        let _ = std::thread::Builder::new()
            .name("phitex-dir-find".into())
            .spawn(move || {
                let found = documents(&s.root);
                lock(&s.st).found = found;
                // (the terminal's tree drawn again; the pages, which list
                // the folder themselves, told nothing)
                let _ = lock(&s.tx).send(Ev::Changed);
            });
    }
    {
        let s = sh.clone();
        std::thread::Builder::new()
            .name("phitex-dir-view".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    let Ok(conn) = conn else { continue };
                    let _ = conn.set_nodelay(true);
                    let s = s.clone();
                    let _ = std::thread::Builder::new()
                        .name("phitex-dir-conn".into())
                        .spawn(move || serve(&s, conn));
                }
            })
            .unwrap_or_else(|e| fail(&format!("the viewer: {e}")));
    }
    // (the folders shown watched, each alone: the root from the start,
    // the others while a page shows them)
    {
        let s = sh.clone();
        let w = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
            let Ok(ev) = ev else { return };
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            if ev.paths.iter().any(|p| lists(&s.root, p)) {
                s.files.fetch_add(1, Ordering::AcqRel);
            }
        })
        .unwrap_or_else(|e| fail(&format!("can't watch {}: {e}", root.display())));
        *lock(&sh.watcher) = Some(w);
        sh.show("");
    }
    if !ui.quiet {
        let threads = crate::session::threads(o.threads);
        ui.line(&format!(
            "{} {}  {}  {}",
            st.bold("PhiTeX"),
            st.dim(crate::version()),
            st.bold(&format!("{shown_dir}/")),
            st.dim(&format!(
                "pick a .tex file in the browser: it builds on every save · one build at a time, {threads} thread{}",
                if threads == 1 { "" } else { "s" }
            ))
        ));
    }
    ui.line(&format!(
        "{}  {}  {}",
        st.dim("folder"),
        st.cyan(&url),
        st.dim("(o opens it)")
    ));
    ui.event(&json!({"event": "viewer", "url": url}));
    if o.open && !crate::view::open_browser(&url) {
        ui.warning(&format!("could not open a browser. Open {url} yourself"));
    }
    let raw = !ui.json && keys::raw();
    {
        let tx = tx.clone();
        std::thread::Builder::new()
            .name("phitex-dir-stdin".into())
            .spawn(move || read_keys(&tx, raw))
            .unwrap_or_else(|e| fail(&format!("a thread: {e}")));
    }
    drop(tx);
    if raw {
        ui.keys("h: keys");
    }
    // (the highlighted line: 0 the folder's, every open document; k the
    // k-th document of the tree)
    let mut cursor = 0usize;
    let quit = |sh: &Shared| -> ! {
        ui.finish();
        keys::restore();
        // (every session asked to end, as `q`; waited for)
        let mut st = lock(&sh.st);
        st.quitting = true;
        for d in st.docs.values_mut() {
            d.cut();
            d.stop();
        }
        while st.docs.values().any(|d| d.run.is_some()) {
            st = sh.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
        drop(st);
        let _ = std::fs::remove_file(&sh.turns);
        std::process::exit(0);
    };
    loop {
        statuses(&sh, cursor, &shown_dir);
        let Ok(ev) = rx.recv() else { quit(&sh) };
        let docs: Vec<String> = listed(&lock(&sh.st));
        cursor = cursor.min(docs.len());
        let highlighted = cursor.checked_sub(1).and_then(|k| docs.get(k)).cloned();
        let (k, doc) = match ev {
            Ev::Changed => continue,
            Ev::Move(by) => {
                cursor = cursor.saturating_add_signed(by as isize).min(docs.len());
                continue;
            }
            // (Enter: the highlighted document opened in the browser)
            Ev::Enter => (Key::Open, highlighted.clone()),
            // (o: the folder; the other keys: the highlighted document)
            Ev::Key(Key::Open, doc) => (Key::Open, doc),
            Ev::Key(k, doc) => (k, doc.or_else(|| highlighted.clone())),
        };
        // (the documents a key acts on: the one named or highlighted, else
        // every open one)
        let targets = |st: &State| -> Vec<String> {
            match &doc {
                Some(r) => st
                    .docs
                    .get(r)
                    .filter(|d| d.live())
                    .map(|_| r.clone())
                    .into_iter()
                    .collect(),
                None => running(st),
            }
        };
        match k {
            Key::Quit | Key::Interrupt => quit(&sh),
            Key::Other('x' | 'X') => {
                let mut s = lock(&sh.st);
                let ts = targets(&s);
                if ts.is_empty() {
                    ui.line("phitex watch: no running document to stop");
                }
                for r in ts {
                    stop_doc(&sh, &mut s, &r, "stopped", "stopped");
                }
            }
            Key::Rebuild | Key::CleanRebuild | Key::Problems | Key::Warnings | Key::Summary => {
                let line = match k {
                    Key::Rebuild => "r",
                    Key::CleanRebuild => "clean",
                    Key::Problems => "p",
                    Key::Warnings => "w",
                    _ => "s",
                };
                let mut s = lock(&sh.st);
                let ts = targets(&s);
                if ts.is_empty() {
                    ui.line(
                        match &doc {
                            Some(r) => {
                                format!("phitex watch: {r} is not running (Enter starts it)")
                            }
                            None => "phitex watch: no document open (pick one in the browser)"
                                .to_owned(),
                        }
                        .as_str(),
                    );
                }
                for r in &ts {
                    if let Some(d) = s.docs.get_mut(r) {
                        d.send(line);
                    }
                }
            }
            Key::Open => {
                // (a document not running: started here, then shown; the
                // browser need not be there for it to build)
                let idle = doc.as_ref().filter(|r| {
                    let st = lock(&sh.st);
                    !st.docs.get(*r).is_some_and(Doc::live)
                });
                if let Some(r) = idle {
                    lock(&sh.st).ids.insert(doc_id(r), r.clone());
                    if let Err(e) = connect(&sh, r, true) {
                        ui.error(&e);
                    }
                }
                let target = doc
                    .as_ref()
                    .map(|r| format!("{}d/{}/?path={}", sh.url, doc_id(r), escape(r)));
                let u = target.unwrap_or_else(|| sh.url.clone());
                if !crate::view::open_browser(&u) {
                    ui.warning(&format!("could not open a browser. Open {u} yourself"));
                }
            }
            Key::Clear => ui.clear(),
            Key::Help => {
                for (k, what) in HELP {
                    ui.line(&format!("  {}  {what}", st.bold(&format!("{k:>9}"))));
                }
            }
            Key::Suspend => {}
            Key::Other(c) => ui.line(&format!(
                "phitex watch: `{c}` is no key here (h lists them)"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("phitex-dirwatch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (f, t) in files {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        }
        d.canonicalize().unwrap()
    }

    #[test]
    fn a_session_runs_where_its_settings_are() {
        let d = tree(
            "where",
            &[
                ("a/main.tex", ""),
                ("b/.latexmkrc", ""),
                ("b/c/main.tex", ""),
            ],
        );
        assert_eq!(session_dir(&d, "a/main.tex"), d);
        assert_eq!(session_dir(&d, "b/c/main.tex"), d.join("b"));
    }

    #[test]
    fn a_sessions_command_line() {
        let v = |a: &[&str]| a.iter().map(|&s| s.to_owned()).collect::<Vec<_>>();
        assert_eq!(
            session_args(
                &v(&[
                    "watch",
                    "-j",
                    "4",
                    "--open",
                    "--port",
                    "2000",
                    "--memory",
                    "1GB",
                    "--auto-stop",
                    "-1",
                    "."
                ]),
                "."
            ),
            v(&["watch", "-j", "4"])
        );
        assert_eq!(
            session_args(&v(&["watch", "-o", "out", "out", "--json"]), "out"),
            v(&["watch", "-o", "out"])
        );
    }

    /// ↑ and ↓ in both of a terminal's forms, Enter as CR or LF, letters
    /// and a UTF-8 character whole; ← →, F1 and Delete dropped whole.
    #[test]
    fn terminal_keys_decoded() {
        let keys = |bytes: &[u8]| {
            let mut d = Decoder::default();
            bytes.iter().filter_map(|&b| d.push(b)).collect::<Vec<_>>()
        };
        assert_eq!(keys(b"\x1b[A\x1b[B"), [Input::Up, Input::Down]);
        assert_eq!(keys(b"\x1bOA\x1bOB"), [Input::Up, Input::Down]);
        assert_eq!(keys(b"\r\n"), [Input::Enter, Input::Enter]);
        assert_eq!(
            keys(b"x\x12q"),
            [Input::Char('x'), Input::Char('\x12'), Input::Char('q')]
        );
        assert_eq!(keys(b"\x1b[C\x1b[D\x1bOP\x1b[3~r"), [Input::Char('r')]);
        assert_eq!(keys(b"\x1b[1;5A"), [Input::Up]);
        assert_eq!(keys("é".as_bytes()), [Input::Char('é')]);
        // (Esc alone, then a key: the key)
        assert_eq!(keys(b"\x1bx"), [Input::Char('x')]);
    }

    /// The terminal's tree: the folder's line, a line a document with its
    /// state (the strip's words), names aligned, the highlight's mark.
    #[test]
    fn the_terminal_tree() {
        let rows = vec![
            (
                "a/main.tex".to_owned(),
                "Built · 3 pages".to_owned(),
                1,
                Some(true),
            ),
            (
                "b/paper.tex".to_owned(),
                "2 errors".to_owned(),
                2,
                Some(false),
            ),
            (
                "c.tex".to_owned(),
                "No viewer · stops in 4 min".to_owned(),
                0,
                Some(true),
            ),
            ("d.tex".to_owned(), "stopped".to_owned(), 0, None),
        ];
        let t = tree_lines(".", &rows, 2, &[], usize::MAX);
        let lines: Vec<&str> = t.iter().map(|l| l.0.as_str()).collect();
        assert_eq!(
            lines,
            [
                " . · 3 open · ↑↓ highlight, Enter open, x stop",
                "  a/main.tex   Built · 3 pages · 1 tab",
                "▸ b/paper.tex  2 errors · 2 tabs",
                "  c.tex        No viewer · stops in 4 min",
                "  d.tex        stopped",
            ]
        );
        assert_eq!(t[2].1, Some(false));
        assert_eq!(t[4].1, None);
        assert!(
            tree_lines(".", &rows, 0, &[], usize::MAX)[0]
                .0
                .starts_with("▸. · 3 open · keys act on all")
        );
        assert_eq!(
            tree_lines(".", &[], 0, &[], usize::MAX)[0].0,
            ". · no document open yet: pick one in the browser"
        );
    }

    /// The terminal's tree lists the folder's documents before any is
    /// opened, after those that were, each once: Enter starts one.
    #[test]
    fn the_tree_lists_the_folders_documents() {
        let mut st = State {
            found: vec!["a/main.tex".into(), "b/talk.tex".into()],
            ..State::default()
        };
        st.docs.insert("b/talk.tex".into(), Doc::new());
        let r = rows(&st, SystemTime::now());
        let names: Vec<&str> = r.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(names, ["b/talk.tex", "a/main.tex"]);
        assert_eq!(r[1].1, "not started · Enter starts it");
        assert_eq!(listed(&st), ["b/talk.tex", "a/main.tex"]);
        let t = tree_lines(".", &r, 0, &[], usize::MAX);
        assert!(t[0].0.contains("↑↓ highlight, Enter open"), "{t:?}");
    }

    /// Under each running document, its build's lines as a single file's
    /// watch draws them: the one building shows its spinner and tree, the
    /// one that failed its result and error; the highlighted one up to six
    /// lines, the others fewer; never more lines than the terminal has.
    #[test]
    fn each_documents_build_under_it() {
        let running = || Running {
            stdin: None,
            pid: 0,
            epoch: 0,
            url: None,
            stopping: false,
        };
        let mut a = Doc::new();
        a.run = Some(running());
        a.build = "building";
        a.tree = vec![
            "⠋ a/main.tex: build 2 (a/main.tex:3)        3.2 s".to_owned(),
            "  └─ ⠋ typesetting page 21 of ~86".to_owned(),
            "       making the format (once per PhiTeX update)".to_owned(),
        ];
        let mut b = Doc::new();
        b.run = Some(running());
        b.build = "errors";
        b.errors = 1;
        for l in [
            "PhiTeX 1.0.4  b/talk.tex → b/talk.pdf",
            "✗  1  clean build  1 error",
            "error: Undefined control sequence \\arwTHE",
            " = note: at talk.tex:165",
        ] {
            b.recent.push_back(l.to_owned());
        }
        let docs = [
            ("a/main.tex".to_owned(), a.words(SystemTime::now()), 1, None),
            (
                "b/talk.tex".to_owned(),
                b.words(SystemTime::now()),
                0,
                Some(false),
            ),
        ];
        // (a highlighted: its three lines; b: its last line)
        let nested = vec![nested_of(&a, true), nested_of(&b, false)];
        let t = tree_lines(".", &docs, 1, &nested, 40);
        let lines: Vec<String> = t
            .iter()
            .map(|l| l.0.replace(crate::ui::NESTED, "|"))
            .collect();
        assert_eq!(lines.len(), 1 + 2 + 3 + 1, "{lines:#?}");
        assert!(
            lines[1].contains("a/main.tex") && lines[1].contains("Building…"),
            "{lines:#?}"
        );
        assert!(lines[2].starts_with("|⠋ a/main.tex: build 2"), "{lines:#?}");
        assert!(
            lines[3].contains("typesetting page 21 of ~86"),
            "{lines:#?}"
        );
        assert!(
            lines[5].contains("b/talk.tex") && lines[5].contains("1 error"),
            "{lines:#?}"
        );
        assert_eq!(lines[6], "| = note: at talk.tex:165", "{lines:#?}");
        // (its session's status line, once it said one)
        let mut b2 = Doc::new();
        b2.run = Some(running());
        b2.status = "talk.tex · build 1 · 1 error".to_owned();
        assert_eq!(nested_of(&b2, false), ["talk.tex · build 1 · 1 error"]);
        // (b highlighted: its last lines, the error's among them)
        let nested = vec![nested_of(&a, false), nested_of(&b, true)];
        let t = tree_lines(".", &docs, 2, &nested, 40);
        let all: Vec<String> = t.iter().map(|l| l.0.clone()).collect();
        assert!(
            all.iter().any(|l| l.contains("Undefined control sequence")),
            "{all:#?}"
        );
        assert_eq!(all.len(), 1 + 2 + 2 + 4, "{all:#?}");
        // (a terminal of six rows: the highlighted document's lines first)
        let t = tree_lines(".", &docs, 2, &nested, 6);
        assert_eq!(t.len(), 6, "{t:#?}");
        assert!(
            t.iter().any(|l| l.0.contains("Undefined control sequence")),
            "{t:#?}"
        );
        // (a stopped document: its line alone)
        let mut c = Doc::new();
        c.recent.push_back("✓  1  clean build".to_owned());
        assert_eq!(nested_of(&c, true), Vec::<String>::new());
        // (the line drawn as it is under its document, no mark)
        let l = crate::ui::idle_line_for_test(&format!("{}x", crate::ui::NESTED), 80);
        assert_eq!(l, "    x");
    }

    /// A document's state in words, as the strip and the tree say it.
    #[test]
    fn a_documents_words() {
        let now = SystemTime::now();
        let mut d = Doc::new();
        assert_eq!(d.words(now), "stopped");
        let mut w = d;
        w.run = Some(Running {
            stdin: None,
            pid: 0,
            epoch: 0,
            url: None,
            stopping: false,
        });
        assert_eq!(w.words(now), "Starting…");
        w.build = "building";
        assert_eq!(w.words(now), "Building…");
        w.queued = true;
        assert_eq!(w.words(now), "Waiting…");
        w.queued = false;
        w.build = "ok";
        w.pages = 3;
        assert_eq!(w.words(now), "Built · 3 pages");
        w.build = "errors";
        w.errors = 1;
        assert_eq!(w.words(now), "1 error");
        w.stops_at = Some(now + Duration::from_secs(250));
        assert_eq!(w.words(now), "No viewer · stops in 5 min");
        w.stops_at = Some(now + Duration::from_secs(20));
        assert_eq!(w.words(now), "No viewer · stops in 20 s");
        d = w;
        if let Some(r) = d.run.as_mut() {
            r.stopping = true;
        }
        assert_eq!(d.words(now), "stopped");
        assert_eq!(span(Duration::from_secs(300)), "5 min");
        assert_eq!(span(Duration::from_secs(30)), "30 s");
    }

    #[test]
    fn pipe_lines() {
        assert_eq!(line_of("r"), (Key::Rebuild, None));
        assert_eq!(line_of(""), (Key::Rebuild, None));
        assert_eq!(line_of("clean"), (Key::CleanRebuild, None));
        assert_eq!(
            line_of("r a/main.tex"),
            (Key::Rebuild, Some("a/main.tex".into()))
        );
        assert_eq!(line_of("quit"), (Key::Quit, None));
    }

    #[test]
    fn addresses_escaped_and_back() {
        for p in ["a/b c/ü.pdf", "x%y/z#1.png", "plain/main.tex"] {
            assert_eq!(unescape(&escape(p)).as_deref(), Some(p));
        }
        assert_eq!(unescape("%2e%2e/x").as_deref(), Some("../x"));
        assert_eq!(unescape("%zz"), None);
    }

    #[test]
    fn roots_named_by_parts() {
        let d = tree(
            "roots",
            &[
                ("p/main.tex", "\\documentclass{article}"),
                ("p/ch/one.tex", "% !TEX root = ../main.tex\n\\section{One}"),
                ("p/ch/two.tex", "%!TEX root=../main\n"),
                ("p/ch/out.tex", "% !TEX root = ../../../x.tex\n"),
                ("p/ch/self.tex", "% !TEX root = self.tex\n"),
            ],
        );
        let root = Root::new(d);
        assert_eq!(root_of(&root, "p/ch/one.tex").0, "p/main.tex");
        assert!(
            root_of(&root, "p/ch/one.tex")
                .1
                .unwrap()
                .contains("one.tex names it")
        );
        assert_eq!(root_of(&root, "p/ch/two.tex").0, "p/main.tex");
        let (o, why) = root_of(&root, "p/ch/out.tex");
        assert_eq!(o, "p/ch/out.tex");
        assert!(why.unwrap().contains("not a .tex file in this folder"));
        assert_eq!(
            root_of(&root, "p/ch/self.tex"),
            ("p/ch/self.tex".into(), None)
        );
        assert_eq!(root_of(&root, "p/main.tex"), ("p/main.tex".into(), None));
    }
}
