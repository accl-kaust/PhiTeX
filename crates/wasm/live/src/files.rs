//! The files the build reads, in the module's shared memory, so every
//! engine thread sees each one without a copy or a call. Two sources:
//!
//! - **By name**, from the host: the project's own files (given before the
//!   build asks, or declared, [`Files::declare`]: named before, their
//!   bytes asked when a build first needs them), the extension's bundled
//!   texmf/ (the LaTeX kernel), and, without Shelf's index, anything (the
//!   host resolves the name itself).
//! - **Shelf's packs**, through phitex-shelf ([`shelf::Files`], one an
//!   engine): a name resolved by Shelf's index and the engine's search
//!   order, its pack and the packs its loading reads fetched (each once,
//!   checked against the release's pack table), a name the index lacks
//!   absent at once. The packs' source is the host ([`HostPacks`]): every
//!   pack a file needs asked of it at once, the thread waiting for them.
//!
//! Whatever is asked of the host (`phitex.want` a name, `phitex.fetch` a
//! pack) is asked once, from the thread that needs it, which waits on a
//! condition variable until the host's thread 0 answers (`ph_provide`,
//! `ph_pack`). Absent is an answer too, kept like a present file: TeX
//! probes many names that are nowhere.
//!
//! - **The fonts installed on the computer**, from a host that can read
//!   them (VS Code's extension host; a web page answers absent), asked by
//!   names no file has ([`INSTALLED`]): `installed:` alone, every face's
//!   small tables (`phitex_otf::scan::from_heads`), asked when a build
//!   names a font Shelf has not ([`Files::installed`]); `installed:PATH`,
//!   the font file at that path of the computer's.
//!
//! The session (phitex-live) asks in two steps, as kpathsea and a read:
//! where a name is ([`Files::locate`], which waits as above) and the bytes
//! at that path ([`Files::read`], from memory: what was located was
//! given), each file shared, copied only into the engine's hands.
//!
//! What may wait for the host: every lookup that answers with a path or a
//! key ([`Files::locate`], [`Files::relocate`], [`Files::stamp`],
//! [`Files::given`], [`Files::job_file`], [`Files::project_font`]), a
//! declared file's bytes asked there, so a path handed out is one whose
//! bytes are here. They are the engine host's ([`crate::live::Shelf`]),
//! called by the session's document and its build: on the session thread
//! and the engine's threads (threads), inside `ph_step` (none, the host
//! answering inside `want`); never on the host's thread 0, which answers
//! the asks: none is reached from a host's call (`ph_request`, `ph_lsp`,
//! `ph_frame`, ...). [`Files::read`] never asks: the viewer's and the
//! language server's reads come from those calls.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

use phitex_shelf::{self as shelf, Fetch, Index, PackSource};

/// What the names of the computer's fonts begin with: no project's file
/// or Shelf path does, so neither is taken for the other.
pub const INSTALLED: &str = "installed:";

/// A file as the engine takes it: the path it reports, and the bytes.
pub type Found = (String, Vec<u8>);

/// A file kept: its path, and its bytes, shared.
type Kept = (String, Arc<Vec<u8>>);

enum Entry {
    /// Asked for; the host has not answered yet.
    Asked,
    /// The host's answer (none: the file is nowhere).
    Given(Option<Kept>),
}

/// The host, as the files ask it.
pub trait Host: Send + Sync {
    /// A file by name (`phitex.want`): answered by `ph_provide`.
    fn want(&self, name: &str);
    /// Shelf's pack `id` (`phitex.fetch`): answered by `ph_pack`.
    fn fetch(&self, pack: &str);
}

/// What a pack's fetch is told (the session's progress: `Meter::fetch`).
pub type FetchHook = Arc<dyn Fn(&Fetch<'_>) + Send + Sync>;

/// A given file's content key, made at its first ask ([`Files::stamp`]).
type ContentKey = Arc<OnceLock<Vec<u8>>>;

#[derive(Default)]
struct State {
    by_name: HashMap<String, Entry>,
    /// The project's files the host declared ([`Files::declare`]), by
    /// path from its root: the project's, their bytes asked of the host
    /// (`want`) at their first lookup.
    declared: HashSet<String>,
    /// The host's files by the path it gave (the project's, as `./name`),
    /// each with its content's key, made at its first ask ([`Files::stamp`]).
    by_given_path: HashMap<String, (ContentKey, Arc<Vec<u8>>)>,
    index: Option<Arc<Index>>,
    /// The extension's bundled texmf/: these names the host's, not Shelf's.
    bundled: HashSet<String>,
    /// Shelf's files, one an engine (made at its first use).
    shelves: HashMap<&'static str, Arc<shelf::Files>>,
    /// A `.latexmkrc`'s TEXINPUTS (`crate::session`'s open): where names
    /// are looked for, the project's folders before the default search.
    search: Option<Arc<Search>>,
    /// Where TeX runs ([`Files::set_job`]): what a name is from.
    job: JobDir,
    /// The host's files are on a case-insensitive file system
    /// ([`Files::set_case_insensitive`]): a name found in another case.
    fold: bool,
    /// The project's files' names in one case, each to its name as given.
    folded: HashMap<String, String>,
    /// Packs asked of the host and not taken yet.
    asked: HashSet<String>,
    /// The host's answers, waiting to be taken: the bytes as served, or why not.
    arrived: HashMap<String, Result<Vec<u8>, String>>,
    /// The core ended ([`Files::end`]): the host answers nothing more.
    ended: bool,
}

/// Where the job's TeX runs, as `latexmk -cd` runs it: in the main file's
/// folder ([`job_paths`]).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct JobDir {
    /// The main file's folder, from the project's root (`""`: the root).
    dir: String,
    /// An output directory at the project's root is looked in first
    /// (Overleaf's `latexmk -cd -outdir=$COMPILE_DIR`).
    root_first: bool,
}

/// The project paths (from its root, `/`-separated, no `./`) where TeX
/// run in folder `dir` (the main file's, from the root; `""` the root)
/// opens file `name`, in TeX Live's order. The current directory is
/// kpathsea's `.`, TEXINPUTS's first element, and the only place a name
/// from `./` or `../` is looked for. With `root_first`, the name as it is
/// from the root comes first: TeX Live's `open_input` looks in
/// `-output-directory` before its search, and Overleaf runs `latexmk -cd
/// -outdir=$COMPILE_DIR` (services/clsi/app/js/LatexRunner.js), its
/// output directory the project's root. A name that leaves the project
/// (`../` above its root) has no path in it; an absolute name is its own.
#[must_use]
pub fn job_paths(dir: &str, root_first: bool, name: &str) -> Vec<String> {
    if name.starts_with('/') {
        return vec![name.to_owned()];
    }
    let joined = |dir: &str| {
        let mut parts: Vec<&str> = Vec::new();
        for c in dir.split('/').chain(name.split('/')) {
            match c {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                c => parts.push(c),
            }
        }
        (!parts.is_empty()).then(|| parts.join("/"))
    };
    let mut out: Vec<String> = Vec::new();
    for d in [root_first.then_some(""), Some(dir)].into_iter().flatten() {
        if let Some(p) = joined(d)
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out
}

/// Whether kpathsea searches `name` along a path (not from `/`, `./` or
/// `../`: those are where they say, from the current directory).
fn searched(name: &str) -> bool {
    !(name.starts_with('/') || name.starts_with("./") || name.starts_with("../"))
}

/// TEXINPUTS as the browser searches it: its elements, folders relative
/// to the project's root, and the project's files (`projectFiles`: a
/// `//` element's subfolders come from them; none given, a folder is
/// asked for by name, its subfolders not searched).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Search {
    pub elements: Vec<phitex_live::latexmkrc::Element>,
    pub project: Option<Vec<String>>,
}

impl Search {
    /// The project paths `name` may be in folder `dir` (relative to the
    /// root, `""` the root), in kpathsea's order: the folder, then (`sub`)
    /// its subfolders depth first, each by name.
    pub fn candidates(&self, dir: &str, sub: bool, name: &str) -> Vec<String> {
        let at = |d: &str| {
            if d.is_empty() {
                name.to_owned()
            } else {
                format!("{d}/{name}")
            }
        };
        let Some(list) = &self.project else {
            return vec![at(dir)];
        };
        let mut found: Vec<(Vec<&str>, &String)> = list
            .iter()
            .filter_map(|p| {
                let rest = p.strip_suffix(name)?;
                let p_dir = if rest.is_empty() {
                    ""
                } else {
                    rest.strip_suffix('/')?
                };
                let below = if dir.is_empty() {
                    Some(p_dir)
                } else {
                    p_dir.strip_prefix(dir).and_then(|r| r.strip_prefix('/'))
                };
                let inside = p_dir == dir
                    || (sub
                        && below.is_some_and(|b| {
                            !b.is_empty() && !b.split('/').any(|c| c.starts_with('.'))
                        }));
                inside.then(|| (p_dir.split('/').collect(), p))
            })
            .collect();
        found.sort();
        found.into_iter().map(|(_, p)| p.clone()).collect()
    }
}

#[derive(Default)]
pub struct Files {
    state: Mutex<State>,
    answered: Condvar,
    /// Where packs are asked for (`set_host`).
    host: OnceLock<&'static dyn Host>,
    /// Who hears of each pack (the open document's progress).
    hook: Mutex<Option<FetchHook>>,
    /// Held while the computer's fonts are asked for ([`Files::installed`]).
    installing: Mutex<()>,
}

impl Files {
    /// The computer's fonts as the host lists them now ([`INSTALLED`]),
    /// asked at every call and not kept: one may be installed at any
    /// time. None: the host has none to give.
    pub fn installed(&self) -> Option<Arc<Vec<u8>>> {
        // (one ask at a time: the answer is dropped, which another thread
        // waiting for it would wait for ever)
        let _one = self
            .installing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let got = self.by_name(self.lock(), INSTALLED);
        let mut s = self.lock();
        s.by_name.remove(INSTALLED);
        s.by_given_path.remove(INSTALLED);
        got.map(|(_, b)| b)
    }

    /// The computer's font file at `path` (`installed:PATH`, as the index
    /// names it), asked of the host once.
    pub fn installed_file(&self, path: &str) -> Option<Arc<Vec<u8>>> {
        if !path.starts_with(INSTALLED) {
            return None;
        }
        self.by_name(self.lock(), path).map(|(_, b)| b)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, g: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.answered
            .wait(g)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Where files and packs are asked for: once, before any build.
    pub fn set_host(&self, host: &'static dyn Host) {
        let _ = self.host.set(host);
    }

    /// Shelf's index (none: names go to the host), and the names the
    /// extension bundles. The engines' Shelf files made anew on it.
    pub fn set_index(&self, index: Option<Index>, bundled: HashSet<String>) {
        let mut s = self.lock();
        s.index = index.map(Arc::new);
        s.bundled = bundled;
        s.shelves.clear();
    }

    /// The core ended (`ph_end`): the host hears no more asks, so none is
    /// made and none waited for. A file not had is nowhere, a pack not had
    /// could not be had, now and from now on: every thread waiting for one
    /// goes on (and its build to its end), so the core's threads return.
    pub fn end(&self) {
        self.lock().ended = true;
        self.answered.notify_all();
    }

    /// Each pack's fetch told to `hook` from now on (the document opened).
    pub fn on_fetch(&self, hook: Option<FetchHook>) {
        *self.hook.lock().unwrap_or_else(PoisonError::into_inner) = hook;
    }

    /// Shelf's files for `engine`, made at its first use; none without an index.
    fn shelf(self: &Arc<Self>, engine: &'static str) -> Option<Arc<shelf::Files>> {
        let mut s = self.lock();
        let ix = s.index.clone()?;
        if let Some(f) = s.shelves.get(engine) {
            return Some(f.clone());
        }
        // (another engine's shelf over the same packs when there is one: the host gives each pack once,
        // so a second engine's own store would ask again for a pack the first took and wait for ever)
        let made = s.shelves.values().next().map(|f| f.for_engine(engine));
        Some(
            s.shelves
                .entry(engine)
                .or_insert_with(|| {
                    if let Some(f) = made {
                        return Arc::new(f);
                    }
                    let f = shelf::Files::new(ix, Arc::new(HostPacks(self.clone())), engine);
                    let me = Arc::downgrade(self);
                    f.on_fetch(Box::new(move |e| {
                        let hook = me.upgrade().and_then(|m| {
                            m.hook
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .clone()
                        });
                        if let Some(h) = hook {
                            h(e);
                        }
                    }));
                    Arc::new(f)
                })
                .clone(),
        )
    }

    /// Where `name` is for `engine` (the path the engine reports), waiting
    /// for the host if it must be asked; none: nowhere.
    pub fn locate(self: &Arc<Self>, name: &str, engine: &'static str) -> Option<String> {
        self.find(name, engine).map(|(p, _)| p)
    }

    /// The bytes at `path`, as [`Files::locate`] gave it (none: not given).
    pub fn read(&self, path: &str) -> Option<Arc<Vec<u8>>> {
        if path.starts_with(shelf::TL) {
            let shelves: Vec<_> = self.lock().shelves.values().cloned().collect();
            return shelves.iter().find_map(|f| f.read(path));
        }
        let s = self.lock();
        let plain = path.strip_prefix("./").unwrap_or(path);
        if let Some((_, b)) = s.by_given_path.get(plain) {
            return Some(b.clone());
        }
        match s.by_name.get(plain) {
            Some(Entry::Given(Some((_, b)))) => Some(b.clone()),
            _ => None,
        }
    }

    /// A key of the file at `path` that changes when its bytes do
    /// ([`phitex_live::host::Host::stamp`]: a Rebuild, `r` in the watch,
    /// reads again only the files whose key moved; a persisted graph's
    /// load stages only those, `phitex_live::graph`): Shelf's, from the
    /// release's index, nothing fetched (the file's own content sum, else
    /// its pack's id, which names the pack's content), as the CLI's
    /// `--shelf` keys it; the host's, its content's (SHA-256 and length,
    /// made once a giving, at its first ask: off the host's thread), so a
    /// later session's host giving the same bytes gives the same key, a
    /// figure replaced in Overleaf another; none: not here.
    pub fn stamp(&self, path: &str) -> Option<Vec<u8>> {
        if let Some(rel) = path.strip_prefix(shelf::TL) {
            let ix = self.lock().index.clone()?;
            return ix
                .sum_of(rel)
                .or_else(|| ix.pack_of(rel))
                .map(|k| [b"shelf:".as_slice(), k.as_bytes()].concat());
        }
        let mut s = self.lock();
        let plain = path.strip_prefix("./").unwrap_or(path);
        // (a declared file not asked yet, or a font of the computer's:
        // asked now, a loaded graph's input checked before any build read it)
        if !s.by_given_path.contains_key(plain)
            && (s.declared.contains(plain) || plain.starts_with(INSTALLED))
        {
            self.by_name(s, plain);
            s = self.lock();
        }
        let (key, b) = s.by_given_path.get(plain)?.clone();
        drop(s);
        Some(
            key.get_or_init(|| {
                let mut k = phitex_codecs::sha256::sha256(&b).to_vec();
                k.extend_from_slice(&(b.len() as u64).to_le_bytes());
                k
            })
            .clone(),
        )
    }

    /// Where `name` (as a finder's key names it: [`phitex_tex::font_name`]'s
    /// font side stripped) is found now, nothing fetched: the host's file
    /// given under it (asked of the host when it has said nothing of it),
    /// else Shelf's path from the release's index, along TEXINPUTS as
    /// [`Files::locate`] looks
    /// ([`phitex_live::host::Host::relocate`]: a loaded graph's inputs
    /// checked; the CLI's `--shelf` answers the same from its index).
    pub fn relocate(self: &Arc<Self>, name: &str, engine: &'static str) -> Option<String> {
        let search = self.lock().search.clone();
        let Some(search) = search.filter(|_| searched(name)) else {
            return self.relocate_default(name, engine);
        };
        for e in &search.elements {
            match e {
                phitex_live::latexmkrc::Element::Default => {
                    if let Some(p) = self.relocate_default(name, engine) {
                        return Some(p);
                    }
                }
                phitex_live::latexmkrc::Element::Dir { path, sub } => {
                    for c in search.candidates(path, *sub, name) {
                        let s = self.lock();
                        if let Some((p, _)) = self.by_name(s, &c) {
                            return Some(p);
                        }
                    }
                }
            }
        }
        None
    }

    fn relocate_default(self: &Arc<Self>, name: &str, engine: &'static str) -> Option<String> {
        let paths = Self::paths_of(&self.lock(), name);
        if let Some((p, _)) = self.in_project(&paths) {
            return Some(p);
        }
        let s = self.lock();
        let hidden = Self::hidden(&s, name, &paths);
        if !searched(name) && !name.starts_with('/') {
            if s.index.is_some() {
                return None;
            }
            drop(s);
            return paths
                .iter()
                .find_map(|p| self.by_name(self.lock(), p).map(|(p, _)| p));
        }
        if !hidden && let Some(Entry::Given(f)) = s.by_name.get(name) {
            return f.as_ref().map(|(p, _)| p.clone());
        }
        let Some(ix) = s.index.clone() else {
            drop(s);
            for p in paths.iter().filter(|p| *p != name) {
                if let Some((p, _)) = self.by_name(self.lock(), p) {
                    return Some(p);
                }
            }
            return if hidden {
                None
            } else {
                self.by_name(self.lock(), name).map(|(p, _)| p)
            };
        };
        if !hidden && Self::hosts(&s, &ix, name, engine) {
            return self.by_name(s, name).map(|(p, _)| p);
        }
        drop(s);
        let rel = ix.resolve(name, shelf::format_of(name), engine)?;
        Some(format!("{}{rel}", shelf::TL))
    }

    /// Shelf's release, as the index names it (none: no index yet).
    pub fn release(&self) -> Option<String> {
        self.lock().index.as_ref().map(|ix| ix.release().to_owned())
    }

    /// Whether `name` is the host's (given, or bundled outside an engine's
    /// own tree), not Shelf's.
    fn hosts(s: &State, ix: &Index, name: &str, engine: &str) -> bool {
        if matches!(s.by_name.get(name), Some(Entry::Given(_))) {
            return true;
        }
        let path = ix.resolve(name, shelf::format_of(name), engine);
        // (an engine's own tree, xelatex's or lualatex's: Shelf's, over the bundled kernel's
        // file of that name, which is pdfLaTeX's)
        let engine_tree = path.is_some_and(|p| {
            ["tex/xelatex/", "tex/xetex/", "tex/lualatex/", "tex/luatex/"]
                .iter()
                .any(|t| p.starts_with(t))
        });
        !name.contains('/') && s.bundled.contains(name) && !engine_tree
    }

    /// TEXINPUTS's search from now on (none: the default alone).
    pub fn set_search(&self, search: Option<Search>) {
        self.lock().search = search.map(Arc::new);
    }

    /// The job's TeX runs in folder `dir` (the main file's, from the
    /// project's root; `""` the root) from now on, as `latexmk -cd` and
    /// `phitex watch DIR/main.tex` run it: a name is the project's file
    /// from there ([`job_paths`]). `root_first`: an output directory at
    /// the root is looked in first (Overleaf's).
    pub fn set_job(&self, dir: &str, root_first: bool) {
        self.lock().job = JobDir {
            dir: dir.trim_matches('/').to_owned(),
            root_first,
        };
    }

    /// The host's project is on a case-insensitive file system (macOS's,
    /// Windows's): a name TeX asks for in another case than the file's
    /// (`part` for `Part.tex`, a file renamed in case only) is that file,
    /// as pdflatex there finds it. Its exact name first.
    pub fn set_case_insensitive(&self, on: bool) {
        self.lock().fold = on;
    }

    /// [`job_paths`] of `name` for the job set now.
    fn paths_of(s: &State, name: &str) -> Vec<String> {
        job_paths(&s.job.dir, s.job.root_first, name)
    }

    /// Whether `name` itself is the project's file at the root that TeX
    /// run in the job's folder does not see there (not one of `paths`):
    /// a file given with a `./` path, or declared, is the project's, a
    /// bundled one's path is its name.
    fn hidden(s: &State, name: &str, paths: &[String]) -> bool {
        !paths.iter().any(|p| p == name) && Self::projects(s, name)
    }

    /// Whether `name` is the project's file: given with a `./` path, or
    /// declared ([`Files::declare`]).
    fn projects(s: &State, name: &str) -> bool {
        s.declared.contains(name)
            || matches!(s.by_name.get(name), Some(Entry::Given(Some((p, _)))) if p.starts_with("./"))
    }

    /// The project's own file TeX opens as `name` from the job's folder:
    /// the first of [`job_paths`] the host gave or declared as the
    /// project's (its path `./`, not a bundled file's name). A declared
    /// file's bytes are asked of the host here, waited for: never on the
    /// host's thread (the module's doc).
    fn in_project(&self, paths: &[String]) -> Option<Kept> {
        paths.iter().find_map(|p| {
            let s = self.lock();
            let name = if Self::projects(&s, p) {
                p.clone()
            } else {
                s.fold
                    .then(|| s.folded.get(&p.to_lowercase()))
                    .flatten()
                    .filter(|n| Self::projects(&s, n))?
                    .clone()
            };
            if let Some(Entry::Given(f)) = s.by_name.get(&name) {
                return f.clone().filter(|(p, _)| p.starts_with("./"));
            }
            // (declared, not asked yet, or asked and on its way)
            self.by_name(s, &name).filter(|(p, _)| p.starts_with("./"))
        })
    }

    /// The host has the project's file `name` (its path from the root, no
    /// `./`; `ph_declare`), its bytes not given: asked of it (`want`,
    /// answered by [`Files::provide`] at `./name`) when a lookup first
    /// needs them, as a given file is the project's from now on (found
    /// from the job's folder, over Shelf's of that name). Declared again
    /// (changed on disk), the answer had is dropped, so the next lookup
    /// and a Rebuild's stamp ask again: as a giving, a new key. A name
    /// asked and not answered yet stays asked (a thread waits for it; the
    /// host answers with its bytes as they are then).
    pub fn declare(&self, name: &str) {
        let name = name.strip_prefix("./").unwrap_or(name);
        let mut s = self.lock();
        s.declared.insert(name.to_owned());
        s.folded.insert(name.to_lowercase(), name.to_owned());
        match s.by_name.get(name) {
            Some(Entry::Asked) | None => {}
            Some(Entry::Given(_)) => {
                if let Some(Entry::Given(Some((p, _)))) = s.by_name.remove(name) {
                    let p = p.strip_prefix("./").unwrap_or(&p).to_owned();
                    s.by_given_path.remove(&p);
                }
            }
        }
    }

    fn find(self: &Arc<Self>, name: &str, engine: &'static str) -> Option<Kept> {
        let search = self.lock().search.clone();
        // (an absolute name, or one from ./ or ../, is not searched:
        // kpathsea's rule)
        let Some(search) = search.filter(|_| searched(name)) else {
            return self.find_default(name, engine);
        };
        for e in &search.elements {
            match e {
                phitex_live::latexmkrc::Element::Default => {
                    if let Some(f) = self.find_default(name, engine) {
                        return Some(f);
                    }
                }
                phitex_live::latexmkrc::Element::Dir { path, sub } => {
                    for c in search.candidates(path, *sub, name) {
                        let s = self.lock();
                        if let Some(f) = self.by_name(s, &c) {
                            return Some(f);
                        }
                    }
                }
            }
        }
        None
    }

    /// `name` as TeX run in the job's folder finds it with TEXINPUTS's
    /// default: the project's file from that folder ([`job_paths`]), then
    /// (a searched name) the host's bundled files and Shelf's tree. The
    /// project's file of that name elsewhere (at the root, for a main
    /// file in a folder) is not found: pdflatex run there does not see it.
    fn find_default(self: &Arc<Self>, name: &str, engine: &'static str) -> Option<Kept> {
        let paths = Self::paths_of(&self.lock(), name);
        if let Some(f) = self.in_project(&paths) {
            return Some(f);
        }
        let s = self.lock();
        let hidden = Self::hidden(&s, name, &paths);
        if !searched(name) && !name.starts_with('/') {
            // (from ./ or ../: the current directory's only; a host
            // without Shelf's index asked for it there)
            if s.index.is_some() {
                return None;
            }
            drop(s);
            return paths.iter().find_map(|p| self.by_name(self.lock(), p));
        }
        if !hidden && let Some(Entry::Given(f)) = s.by_name.get(name) {
            return f.clone();
        }
        let Some(ix) = s.index.clone() else {
            drop(s);
            // (no index: the host resolves names; the job's paths first)
            for p in paths.iter().filter(|p| *p != name) {
                if let Some(f) = self.by_name(self.lock(), p) {
                    return Some(f);
                }
            }
            return if hidden {
                None
            } else {
                self.by_name(self.lock(), name)
            };
        };
        if !hidden && Self::hosts(&s, &ix, name, engine) {
            return self.by_name(s, name);
        }
        drop(s);
        let (path, bytes) = self.shelf(engine)?.find(name)?;
        Some((path, bytes))
    }

    /// The project's own file `name` as the host gave it: its path (none:
    /// not given, or given as absent). Declared: its bytes asked of the
    /// host first, waited for (never on the host's thread).
    pub fn given(&self, name: &str) -> Option<String> {
        let s = self.lock();
        if s.declared.contains(name) && !matches!(s.by_name.get(name), Some(Entry::Given(_))) {
            return self.by_name(s, name).map(|(p, _)| p);
        }
        match s.by_name.get(name) {
            Some(Entry::Given(Some((p, _)))) => Some(p.clone()),
            _ => None,
        }
    }

    /// A font file of the project's as kpathsea's `.` finds `name` (a
    /// `[file]` font name, `fonts/MyFont.otf` from fontspec's `Path=`):
    /// given by the host, under the name or without its `./`. `ask`: a
    /// name not given is asked of the host (a host that gives its
    /// binary files when asked, not before the build).
    pub fn project_font(self: &Arc<Self>, name: &str, ask: bool) -> Option<String> {
        if name.starts_with('/') {
            return None;
        }
        let paths = Self::paths_of(&self.lock(), name);
        if let Some((p, _)) = self.in_project(&paths) {
            return Some(p);
        }
        if !ask {
            return None;
        }
        paths
            .iter()
            .find_map(|p| self.by_name(self.lock(), p).map(|(p, _)| p))
    }

    /// The project's own file TeX opens as `name` from the job's folder
    /// ([`job_paths`]), as the host gave it: its path (none: not given).
    /// A declared one's bytes asked first, waited for (never on the
    /// host's thread).
    pub fn job_file(&self, name: &str) -> Option<String> {
        let paths = Self::paths_of(&self.lock(), name);
        self.in_project(&paths).map(|(p, _)| p)
    }

    /// Shelf's file `name` (a name, or a path in TeX Live's tree) for
    /// `engine`, in kpathsea format `format` (none: its suffix's), its pack
    /// fetched as any file's: XeTeX's faces and font index
    /// ([`crate::live::Shelf`]'s `xetex`).
    pub fn shelf_find(
        self: &Arc<Self>,
        name: &str,
        format: Option<&str>,
        engine: &'static str,
    ) -> Option<Kept> {
        let f = self.shelf(engine)?;
        match format {
            Some(k) => f.find_in(name, k),
            None => f.find(name),
        }
    }

    /// The release's own format `name` (Shelf's pack of it fetched), none: there is none.
    pub fn published_format(self: &Arc<Self>, name: &str, engine: &'static str) -> Option<Vec<u8>> {
        self.shelf(engine)?.published_format(name)
    }

    /// Whether the release publishes a format named `name`, nothing fetched.
    pub fn publishes_format(self: &Arc<Self>, name: &str, engine: &'static str) -> bool {
        self.shelf(engine).is_some_and(|f| f.publishes_format(name))
    }

    /// `name`'s content key in kpathsea format `format`, without fetching it (Shelf's: its content sum and
    /// path), for a warm start's check; none: the host's.
    pub fn key_in(
        self: &Arc<Self>,
        name: &str,
        format: &str,
        engine: &'static str,
    ) -> Option<(String, Vec<u8>)> {
        let s = self.lock();
        let ix = s.index.clone()?;
        if Self::hosts(&s, &ix, name, engine) {
            return None;
        }
        drop(s);
        self.shelf(engine)?.key_in(name, format)
    }

    fn by_name<'a>(&'a self, mut s: MutexGuard<'a, State>, name: &str) -> Option<Kept> {
        if s.ended && !matches!(s.by_name.get(name), Some(Entry::Given(_))) {
            return None;
        }
        if !s.by_name.contains_key(name) {
            s.by_name.insert(name.to_owned(), Entry::Asked);
            if let Some(h) = self.host.get() {
                // (the lock let go: a host without threads answers inside the call)
                drop(s);
                h.want(name);
                s = self.lock();
            }
        }
        loop {
            if let Some(Entry::Given(f)) = s.by_name.get(name) {
                return f.clone();
            }
            if !crate::THREADED {
                // (no thread to answer later: not answered in the call, nowhere)
                s.by_name.insert(name.to_owned(), Entry::Given(None));
                return None;
            }
            // (the core ended while this waited: no answer comes)
            if s.ended {
                return None;
            }
            s = self.wait(s);
        }
    }

    /// The host's answer for `name` (none: nowhere).
    pub fn provide(&self, name: &str, file: Option<Found>) {
        let file = file.map(|(p, b)| (p, Arc::new(b)));
        let mut s = self.lock();
        // (a file the host had given, now given as absent: its path no
        // longer the host's, so a Rebuild's stamp sees it gone)
        if file.is_none()
            && let Some(Entry::Given(Some((p, _)))) = s.by_name.get(name)
        {
            let p = p.strip_prefix("./").unwrap_or(p).to_owned();
            s.by_given_path.remove(&p);
        }
        if let Some((p, b)) = &file {
            s.by_given_path.insert(
                p.strip_prefix("./").unwrap_or(p).to_owned(),
                (ContentKey::default(), b.clone()),
            );
        }
        if file.as_ref().is_some_and(|(p, _)| p.starts_with("./")) {
            s.folded.insert(name.to_lowercase(), name.to_owned());
        } else if s
            .folded
            .get(&name.to_lowercase())
            .is_some_and(|n| n == name)
        {
            s.folded.remove(&name.to_lowercase());
        }
        s.by_name.insert(name.to_owned(), Entry::Given(file));
        drop(s);
        self.answered.notify_all();
    }

    /// The host takes back `name` (as it gave it, `ph_withdraw`: a file
    /// deleted from the project): its answer dropped, given or absent,
    /// and its path no longer the host's, so a Rebuild's stamp sees it
    /// gone and the name is looked up as one never given: by Shelf's index
    /// where there is one (a distribution's file the project's copy
    /// shadowed is Shelf's again, `llncs.cls`), else asked of the host
    /// again. Absent ([`Files::provide`] with none) is "nowhere", Shelf's
    /// copy too.
    pub fn withdraw(&self, name: &str) {
        let name = name.strip_prefix("./").unwrap_or(name);
        let mut s = self.lock();
        // (declared: the project's no more, whatever its answer)
        if s.declared.remove(name)
            && s.folded
                .get(&name.to_lowercase())
                .is_some_and(|n| n == name)
        {
            s.folded.remove(&name.to_lowercase());
        }
        // (asked and not answered yet: a thread waits for the answer)
        if !matches!(s.by_name.get(name), Some(Entry::Given(_))) {
            return;
        }
        if s.folded
            .get(&name.to_lowercase())
            .is_some_and(|n| n == name)
        {
            s.folded.remove(&name.to_lowercase());
        }
        if let Some(Entry::Given(Some((p, _)))) = s.by_name.remove(name) {
            let p = p.strip_prefix("./").unwrap_or(&p).to_owned();
            s.by_given_path.remove(&p);
        }
    }

    /// `name` (as TeX names it), which the host said was nowhere, may be
    /// there now (a Rebuild): that answer dropped, the host asked again
    /// at the next lookup, under the name and under each TEXINPUTS
    /// folder's (`dir/name`). A file given stays as given.
    pub fn look_again(&self, name: &str) {
        let mut s = self.lock();
        let paths = Self::paths_of(&s, name);
        let name = name.strip_prefix("./").unwrap_or(name);
        let under = format!("/{name}");
        s.by_name.retain(|n, e| {
            !(matches!(e, Entry::Given(None))
                && (n == name || n.ends_with(&under) || paths.contains(n)))
        });
    }

    /// The host's answer for pack `id`: its bytes as Shelf serves them, or
    /// none (it could not be had).
    pub fn pack(&self, id: &str, raw: Option<&[u8]>) {
        let mut s = self.lock();
        s.arrived.insert(
            id.to_owned(),
            raw.map(<[u8]>::to_vec)
                .ok_or_else(|| format!("the pack {id} could not be had")),
        );
        drop(s);
        self.answered.notify_all();
    }
}

/// Shelf's packs from the host: every pack asked at once (`phitex.fetch`),
/// then waited for (`ph_pack`), so a package and what it loads cost one
/// round trip.
struct HostPacks(Arc<Files>);

impl PackSource for HostPacks {
    fn pack(&self, id: &str) -> Result<Vec<u8>, String> {
        self.packs(&[id])
            .pop()
            .unwrap_or_else(|| Err(format!("the pack {id} could not be had")))
    }

    fn packs(&self, ids: &[&str]) -> Vec<Result<Vec<u8>, String>> {
        let f = &self.0;
        let mut s = f.lock();
        // (none asked once the core has ended: nobody hears it)
        let new: Vec<&str> = ids
            .iter()
            .copied()
            .filter(|id| !s.ended && !s.asked.contains(*id) && !s.arrived.contains_key(*id))
            .collect();
        for id in &new {
            s.asked.insert((*id).to_owned());
        }
        // (the lock let go: a host without threads answers inside the call)
        drop(s);
        if let Some(h) = f.host.get() {
            for id in &new {
                h.fetch(id);
            }
        }
        s = f.lock();
        while crate::THREADED && !s.ended && !ids.iter().all(|id| s.arrived.contains_key(*id)) {
            s = f.wait(s);
        }
        ids.iter()
            .map(|id| {
                s.asked.remove(*id);
                s.arrived
                    .remove(*id)
                    .unwrap_or_else(|| Err(format!("the pack {id} could not be had")))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file the host gives keeps its stamp until it is given again with
    /// other bytes (a new one: a Rebuild reads it again) or given as
    /// absent (none: looked up again, gone); one never given has none.
    /// The stamp is the content's: given again with the same bytes, or
    /// by another core (a later session, a persisted graph's load), the
    /// same.
    #[test]
    fn a_given_files_stamp_moves_only_when_its_bytes_do() {
        let f = Files::default();
        assert_eq!(f.stamp("./a.png"), None);
        f.provide("a.png", Some(("./a.png".to_owned(), b"one".to_vec())));
        f.provide("b.tex", Some(("./b.tex".to_owned(), b"b".to_vec())));
        let a = f.stamp("./a.png").expect("given");
        assert_eq!(f.stamp("a.png").as_ref(), Some(&a));
        let b = f.stamp("./b.tex");
        f.provide("a.png", Some(("./a.png".to_owned(), b"one".to_vec())));
        assert_eq!(
            f.stamp("./a.png").as_ref(),
            Some(&a),
            "the same bytes again"
        );
        let other = Files::default();
        other.provide("a.png", Some(("./a.png".to_owned(), b"one".to_vec())));
        assert_eq!(other.stamp("./a.png").as_ref(), Some(&a), "another core's");
        f.provide("a.png", Some(("./a.png".to_owned(), b"two".to_vec())));
        assert_ne!(f.stamp("./a.png").as_ref(), Some(&a));
        assert_eq!(f.stamp("./b.tex"), b);
        f.provide("a.png", None);
        assert_eq!(f.stamp("./a.png"), None);
        assert_eq!(f.read("./a.png"), None);
    }

    /// A file the host gives shadows the distribution's of its name; given
    /// as absent it is nowhere (Shelf's copy too); withdrawn
    /// ([`Files::withdraw`]: deleted from the project) it is looked up as
    /// one never given, the host asked again (no index here), its stamp
    /// gone.
    #[test]
    fn a_withdrawn_file_is_looked_up_as_never_given() {
        let host: &'static Now = Box::leak(Box::new(Now {
            files: OnceLock::new(),
            has: Mutex::new(vec!["llncs.cls".to_owned()]),
        }));
        let f = Arc::new(Files::default());
        let _ = host.files.set(f.clone());
        f.set_host(host);
        f.provide(
            "llncs.cls",
            Some(("./llncs.cls".to_owned(), b"mine".to_vec())),
        );
        assert!(f.stamp("./llncs.cls").is_some());
        assert_eq!(
            f.read("./llncs.cls").as_deref().map(Vec::as_slice),
            Some(&b"mine"[..])
        );
        f.provide("llncs.cls", None);
        assert_eq!(f.locate("llncs.cls", "pdftex"), None, "absent: nowhere");
        f.withdraw("./llncs.cls");
        assert_eq!(f.stamp("./llncs.cls"), None);
        // (asked of the host again: its own answer, `Now`'s copy)
        assert_eq!(
            f.locate("llncs.cls", "pdftex").as_deref(),
            Some("./llncs.cls")
        );
        assert_eq!(
            f.read("./llncs.cls").as_deref().map(Vec::as_slice),
            Some(&b"x"[..])
        );
        // (a name never given, withdrawn: nothing to drop)
        f.withdraw("other.sty");
    }

    /// A project's font file as kpathsea's `.` finds it: given, by its
    /// name or with `./` (fontspec's `Path=./fonts/`); one not given,
    /// asked of the host only when asked for (after Shelf's tree).
    #[test]
    fn a_project_font_is_found_given_or_asked() {
        let host: &'static Now = Box::leak(Box::new(Now {
            files: OnceLock::new(),
            has: Mutex::new(vec!["late.otf".to_owned()]),
        }));
        let f = Arc::new(Files::default());
        let _ = host.files.set(f.clone());
        f.set_host(host);
        f.provide(
            "fonts/My.otf",
            Some(("./fonts/My.otf".to_owned(), b"otf".to_vec())),
        );
        assert_eq!(
            f.project_font("fonts/My.otf", false).as_deref(),
            Some("./fonts/My.otf")
        );
        assert_eq!(
            f.project_font("./fonts/My.otf", false).as_deref(),
            Some("./fonts/My.otf")
        );
        assert_eq!(f.project_font("late.otf", false), None);
        assert_eq!(
            f.project_font("late.otf", true).as_deref(),
            Some("./late.otf")
        );
        assert_eq!(f.project_font("/abs/late.otf", true), None);
        assert_eq!(
            f.read("./fonts/My.otf").as_deref().map(Vec::as_slice),
            Some(&b"otf"[..])
        );
    }

    /// A host whose project files are on its disk, declared, each `want`
    /// counted and answered within the call at `./name` (absent: not on
    /// its disk).
    struct Disk {
        files: OnceLock<Arc<Files>>,
        bytes: Mutex<HashMap<String, Vec<u8>>>,
        asked: Mutex<Vec<String>>,
    }

    impl Disk {
        fn new(disk: &[(&str, &[u8])]) -> (&'static Disk, Arc<Files>) {
            let host: &'static Disk = Box::leak(Box::new(Disk {
                files: OnceLock::new(),
                bytes: Mutex::new(
                    disk.iter()
                        .map(|(n, b)| ((*n).to_owned(), b.to_vec()))
                        .collect(),
                ),
                asked: Mutex::new(Vec::new()),
            }));
            let f = Arc::new(Files::default());
            let _ = host.files.set(f.clone());
            f.set_host(host);
            // (Shelf's index, empty: a name not the project's is Shelf's, never the host's)
            f.set_index(
                Some(Index::new("", &serde_json::Value::Null)),
                HashSet::new(),
            );
            for (n, _) in disk {
                f.declare(n);
            }
            (host, f)
        }

        fn asked(&self) -> Vec<String> {
            self.asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        fn write(&self, name: &str, bytes: &[u8]) {
            self.bytes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(name.to_owned(), bytes.to_vec());
        }
    }

    /// `name` as the build finds and reads it.
    fn found(f: &Arc<Files>, name: &str) -> Option<Vec<u8>> {
        let p = f.locate(name, "pdftex")?;
        f.read(&p).map(|b| b.to_vec())
    }

    impl Host for Disk {
        fn want(&self, name: &str) {
            self.asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(name.to_owned());
            let got = self
                .bytes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(name)
                .map(|b| (format!("./{name}"), b.clone()));
            if let Some(f) = self.files.get() {
                f.provide(name, got);
            }
        }
        fn fetch(&self, _pack: &str) {}
    }

    /// The computer's fonts are asked of the host at every call, a font's
    /// file once; its stamp asks for it (a loaded graph's font checked).
    /// A host with none says so.
    #[test]
    fn the_computers_fonts_are_asked_of_the_host() {
        let (host, f) = Disk::new(&[]);
        assert!(f.installed().is_none(), "a web page's");
        host.write(INSTALLED, b"one");
        assert_eq!(
            f.installed().as_deref().map(Vec::as_slice),
            Some(&b"one"[..])
        );
        host.write(INSTALLED, b"two");
        assert_eq!(
            f.installed().as_deref().map(Vec::as_slice),
            Some(&b"two"[..])
        );
        assert_eq!(host.asked(), [INSTALLED; 3]);
        let p = format!("{INSTALLED}C:/Windows/Fonts/a.ttc");
        host.write(&p, b"ttcf");
        assert!(f.stamp(&p).is_some(), "asked for its stamp");
        for _ in 0..2 {
            assert!(f.installed_file(&p).is_some());
        }
        assert_eq!(host.asked().len(), 4);
        assert!(f.installed_file("C:/Windows/Fonts/a.ttc").is_none());
    }

    /// A declared file's bytes are asked of the host at its first lookup,
    /// once, from the main file's folder as a given file is found (`../`
    /// to the root's, the root's not seen by its bare name there); one the
    /// build never looks up is never asked; nothing is asked at the
    /// declaring. The read-only path answers (`read`) never ask.
    #[test]
    fn a_declared_file_is_asked_at_its_first_lookup_only() {
        let (host, f) = Disk::new(&[
            ("fig/used.png", b"png"),
            ("unused.pdf", b"big"),
            ("paper/local.pdf", b"local"),
        ]);
        f.set_job("paper", false);
        assert!(host.asked().is_empty(), "nothing asked at the declaring");
        // (read never asks: the viewer's and the language server's, on the host's thread)
        assert_eq!(f.read("./fig/used.png"), None);
        assert_eq!(host.asked(), Vec::<String>::new());
        assert_eq!(found(&f, "../fig/used.png").as_deref(), Some(&b"png"[..]));
        assert_eq!(found(&f, "../fig/used.png").as_deref(), Some(&b"png"[..]));
        assert_eq!(found(&f, "local.pdf").as_deref(), Some(&b"local"[..]));
        // (the root's, by its bare name from the folder: not seen, and not asked)
        assert_eq!(f.locate("unused.pdf", "pdftex"), None);
        assert_eq!(host.asked(), ["fig/used.png", "paper/local.pdf"]);
        assert_eq!(
            f.read("./fig/used.png").as_deref().map(Vec::as_slice),
            Some(&b"png"[..])
        );
        // (dvipdfmx's and METAFONT's lookups, the path given only with its bytes here)
        assert_eq!(
            f.job_file("local.pdf").as_deref(),
            Some("./paper/local.pdf")
        );
        assert_eq!(f.given("fig/used.png").as_deref(), Some("./fig/used.png"));
        assert_eq!(host.asked(), ["fig/used.png", "paper/local.pdf"]);
    }

    /// A persisted graph's check of a declared input before any build
    /// read it: its stamp asks for its bytes (the key is their content's:
    /// the same as a giving of them), and its read is then from memory;
    /// its relocation finds it the project's. A declared file the host
    /// no longer has is nowhere, Shelf's copy not taken.
    #[test]
    fn a_declared_files_stamp_asks_for_it_first() {
        let (host, f) = Disk::new(&[("fig/a.png", b"one"), ("gone.png", b"x")]);
        let other = Files::default();
        other.provide(
            "fig/a.png",
            Some(("./fig/a.png".to_owned(), b"one".to_vec())),
        );
        assert_eq!(f.stamp("./fig/a.png"), other.stamp("./fig/a.png"));
        assert_eq!(host.asked(), ["fig/a.png"]);
        assert_eq!(
            f.read("./fig/a.png").as_deref().map(Vec::as_slice),
            Some(&b"one"[..])
        );
        assert_eq!(
            f.relocate("fig/a.png", "pdftex").as_deref(),
            Some("./fig/a.png")
        );
        assert_eq!(host.asked(), ["fig/a.png"], "asked once");
        host.bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove("gone.png");
        assert_eq!(f.stamp("./gone.png"), None);
        assert_eq!(f.locate("gone.png", "pdftex"), None);
    }

    /// Declared again (changed on disk), a file's bytes had are dropped:
    /// its next lookup and stamp ask again and see the new bytes, a new
    /// key (a Rebuild reads it again); declared again with the same bytes,
    /// the same key (nothing read again). A name never asked declared
    /// again asks nothing.
    #[test]
    fn a_file_declared_again_is_asked_again() {
        let (host, f) = Disk::new(&[("a.png", b"one"), ("b.pdf", b"b")]);
        let one = f.stamp("./a.png");
        assert!(one.is_some());
        f.declare("a.png");
        assert_eq!(f.read("./a.png"), None, "the old bytes dropped");
        assert_eq!(f.stamp("./a.png"), one, "the same bytes: the same key");
        host.write("a.png", b"two");
        f.declare("a.png");
        let two = f.stamp("./a.png");
        assert!(two.is_some() && two != one);
        assert_eq!(found(&f, "a.png").as_deref(), Some(&b"two"[..]));
        f.declare("b.pdf");
        assert_eq!(host.asked(), ["a.png", "a.png", "a.png"]);
        // (a name found nowhere (not Shelf's), then declared: the project's, asked)
        assert_eq!(f.locate("new.png", "pdftex"), None);
        host.write("new.png", b"new");
        f.declare("new.png");
        assert_eq!(found(&f, "new.png").as_deref(), Some(&b"new"[..]));
    }

    /// A declared file withdrawn (deleted from the project), asked or
    /// not: looked up as never given (Shelf's, here nowhere), its stamp
    /// gone, nothing asked of the host for it.
    #[test]
    fn a_declared_file_withdrawn_is_the_projects_no_more() {
        let (host, f) = Disk::new(&[("a.png", b"one"), ("b.png", b"two")]);
        f.set_case_insensitive(true);
        assert!(f.stamp("./a.png").is_some());
        f.withdraw("a.png");
        f.withdraw("./b.png");
        assert_eq!(f.stamp("./a.png"), None);
        assert_eq!(f.read("./a.png"), None);
        assert_eq!(f.locate("a.png", "pdftex"), None);
        assert_eq!(f.locate("B.png", "pdftex"), None);
        assert_eq!(f.stamp("./b.png"), None);
        assert_eq!(host.asked(), ["a.png"]);
    }

    /// A host that answers within the call, from the names it has now.
    struct Now {
        files: OnceLock<Arc<Files>>,
        has: Mutex<Vec<String>>,
    }

    impl Host for Now {
        fn want(&self, name: &str) {
            let has = self
                .has
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .any(|n| n == name);
            if let Some(f) = self.files.get() {
                f.provide(name, has.then(|| (format!("./{name}"), b"x".to_vec())));
            }
        }
        fn fetch(&self, _pack: &str) {}
    }

    /// A name the host said was nowhere is kept so (TeX probes many),
    /// until it may be there: [`Files::look_again`] (a Rebuild) asks the
    /// host again, and the file it has since is found.
    #[test]
    fn a_name_found_nowhere_is_asked_again_when_it_may_be_there() {
        let host: &'static Now = Box::leak(Box::new(Now {
            files: OnceLock::new(),
            has: Mutex::new(Vec::new()),
        }));
        let f = Arc::new(Files::default());
        let _ = host.files.set(f.clone());
        f.set_host(host);
        assert_eq!(f.locate("late.tex", "pdftex"), None);
        host.has
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push("late.tex".to_owned());
        assert_eq!(f.locate("late.tex", "pdftex"), None, "the answer kept");
        f.look_again("./late.tex");
        assert_eq!(
            f.locate("late.tex", "pdftex").as_deref(),
            Some("./late.tex")
        );
        // (a file given stays given)
        f.look_again("late.tex");
        assert_eq!(
            f.read("./late.tex").as_deref().map(Vec::as_slice),
            Some(&b"x"[..])
        );
    }
}

#[cfg(test)]
mod job_tests {
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};

    use super::{Files, Host, job_paths};

    /// A name as TeX run in the main file's folder opens it (latexmk -cd,
    /// `phitex watch DIR/main.tex`): from that folder, `./` and `../`
    /// from it, never above the project's root; with an output directory
    /// at the root (Overleaf's), the root's first.
    #[test]
    fn a_name_is_from_the_main_files_folder() {
        let p = |dir: &str, root_first: bool, name: &str| job_paths(dir, root_first, name);
        assert_eq!(p("", false, "format.sty"), ["format.sty"]);
        assert_eq!(
            p("notes/paper-a", false, "format.sty"),
            ["notes/paper-a/format.sty"]
        );
        assert_eq!(
            p("notes/paper-a", false, "./format.sty"),
            ["notes/paper-a/format.sty"]
        );
        assert_eq!(
            p("notes/paper-a", false, "fig/a.png"),
            ["notes/paper-a/fig/a.png"]
        );
        assert_eq!(
            p("notes/paper-a", false, "../shared/macros.sty"),
            ["notes/shared/macros.sty"]
        );
        assert_eq!(
            p("notes/paper-a", false, "../paper-b/chap.tex"),
            ["notes/paper-b/chap.tex"]
        );
        assert_eq!(p("a/b/c", false, "../../../x.tex"), ["x.tex"]);
        assert_eq!(
            p("notes/paper-a", false, "./sub/../x.tex"),
            ["notes/paper-a/x.tex"]
        );
        // (above the root: not in the project)
        assert_eq!(p("", false, "../x.tex"), Vec::<String>::new());
        assert_eq!(p("a", false, "../../x.tex"), Vec::<String>::new());
        // (an absolute name is its own)
        assert_eq!(p("a", false, "/abs/x.tex"), ["/abs/x.tex"]);
        // (names with spaces, #, Unicode: as they are)
        assert_eq!(
            p("my docs", false, "my file#1.tex"),
            ["my docs/my file#1.tex"]
        );
        assert_eq!(
            p("thèse/ch", false, "../données.bib"),
            ["thèse/données.bib"]
        );
        // (Overleaf: the root's (its output directory) first, then the folder's)
        assert_eq!(
            p("notes/paper-a", true, "format.sty"),
            ["format.sty", "notes/paper-a/format.sty"]
        );
        assert_eq!(
            p("notes/paper-a", true, "../shared/x.sty"),
            ["notes/shared/x.sty"]
        );
        assert_eq!(p("", true, "x.sty"), ["x.sty"]);
        // (a trailing or doubled slash in the folder)
        assert_eq!(
            p("notes//paper-a/", false, "x.sty"),
            ["notes/paper-a/x.sty"]
        );
    }

    /// A host that has some names (none given before the build: asked).
    struct Has {
        files: OnceLock<Arc<Files>>,
        has: Mutex<Vec<(String, &'static [u8])>>,
    }

    impl Host for Has {
        fn want(&self, name: &str) {
            let got = self
                .has
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, b)| (name.to_owned(), b.to_vec()));
            if let Some(f) = self.files.get() {
                // (bundled: its path its name)
                f.provide(name, got);
            }
        }
        fn fetch(&self, _pack: &str) {}
    }

    fn given(f: &Files, name: &str, bytes: &[u8]) {
        f.provide(name, Some((format!("./{name}"), bytes.to_vec())));
    }

    fn bytes(f: &Arc<Files>, name: &str) -> Option<Vec<u8>> {
        let p = f.locate(name, "pdftex")?;
        f.read(&p).map(|b| b.to_vec())
    }

    /// The project's files as the main file's folder sees them: its own
    /// over the root's and over the distribution's, `../` to a sibling
    /// folder, the root's file of the same name not seen from a folder;
    /// another document's folder its own files; Overleaf's root first.
    #[test]
    fn the_job_finds_its_folders_files() {
        let host: &'static Has = Box::leak(Box::new(Has {
            files: OnceLock::new(),
            has: Mutex::new(vec![
                ("article.cls".to_owned(), b"tree"),
                ("format.sty".to_owned(), b"tree"),
            ]),
        }));
        let f = Arc::new(Files::default());
        let _ = host.files.set(f.clone());
        f.set_host(host);
        given(&f, "notes/paper-a/format.sty", b"a");
        given(&f, "notes/paper-b/format.sty", b"b");
        given(&f, "notes/shared/macros.sty", b"shared");
        given(&f, "notes/paper-a/article.cls", b"local class");
        given(&f, "notes/paper-a/fig/plot.png", b"png");
        given(&f, "root.sty", b"root");
        given(&f, "deep/a/b/c/x.tex", b"deep");
        f.set_job("notes/paper-a", false);
        assert_eq!(bytes(&f, "format.sty").as_deref(), Some(&b"a"[..]));
        assert_eq!(
            f.locate("format.sty", "pdftex").as_deref(),
            Some("./notes/paper-a/format.sty")
        );
        assert_eq!(bytes(&f, "./format.sty").as_deref(), Some(&b"a"[..]));
        assert_eq!(
            bytes(&f, "../shared/macros.sty").as_deref(),
            Some(&b"shared"[..])
        );
        assert_eq!(
            bytes(&f, "../paper-b/format.sty").as_deref(),
            Some(&b"b"[..])
        );
        assert_eq!(bytes(&f, "fig/plot.png").as_deref(), Some(&b"png"[..]));
        // (the project's class over the distribution's of its name, as in TeX)
        assert_eq!(
            bytes(&f, "article.cls").as_deref(),
            Some(&b"local class"[..])
        );
        // (the root's file is not in this folder: pdflatex run here does not see it)
        assert_eq!(f.locate("root.sty", "pdftex"), None);
        assert_eq!(f.locate("../../../x.tex", "pdftex"), None);
        // (another document: its own folder's, nothing kept from the first)
        f.set_job("notes/paper-b", false);
        assert_eq!(bytes(&f, "format.sty").as_deref(), Some(&b"b"[..]));
        assert_eq!(bytes(&f, "article.cls").as_deref(), Some(&b"tree"[..]));
        f.set_job("deep/a/b/c", false);
        assert_eq!(bytes(&f, "x.tex").as_deref(), Some(&b"deep"[..]));
        assert_eq!(
            bytes(&f, "../../../../root.sty").as_deref(),
            Some(&b"root"[..])
        );
        // (the root's document: as before)
        f.set_job("", false);
        assert_eq!(bytes(&f, "root.sty").as_deref(), Some(&b"root"[..]));
        assert_eq!(bytes(&f, "format.sty").as_deref(), Some(&b"tree"[..]));
        assert_eq!(
            bytes(&f, "notes/paper-a/format.sty").as_deref(),
            Some(&b"a"[..])
        );
        // (Overleaf: the root (its output directory) first, then the folder)
        f.set_job("notes/paper-a", true);
        assert_eq!(bytes(&f, "root.sty").as_deref(), Some(&b"root"[..]));
        assert_eq!(bytes(&f, "format.sty").as_deref(), Some(&b"a"[..]));
        given(&f, "format.sty", b"root's");
        assert_eq!(bytes(&f, "format.sty").as_deref(), Some(&b"root's"[..]));
        f.set_job("notes/paper-a", false);
        assert_eq!(bytes(&f, "format.sty").as_deref(), Some(&b"a"[..]));
        // (a project font, fontspec's Path=, from the folder)
        given(&f, "notes/paper-a/fonts/My.otf", b"otf");
        assert_eq!(
            f.project_font("fonts/My.otf", false).as_deref(),
            Some("./notes/paper-a/fonts/My.otf")
        );
        assert_eq!(
            f.project_font("./fonts/My.otf", false).as_deref(),
            Some("./notes/paper-a/fonts/My.otf")
        );
        assert_eq!(
            f.job_file("../shared/macros.sty").as_deref(),
            Some("./notes/shared/macros.sty")
        );
    }

    /// On a case-insensitive file system (the host says so) a name in
    /// another case is the file (`part` for `Part.tex`, renamed in case
    /// only), its exact name first; elsewhere, not; withdrawn, nowhere.
    #[test]
    fn a_name_in_another_case_where_the_files_fold_case() {
        let f = Arc::new(Files::default());
        given(&f, "notes/a/Part.tex", b"P");
        given(&f, "notes/a/fig.PNG", b"png");
        f.set_job("notes/a", false);
        assert_eq!(f.job_file("part.tex"), None, "case-sensitive: not found");
        f.set_case_insensitive(true);
        assert_eq!(
            f.job_file("part.tex").as_deref(),
            Some("./notes/a/Part.tex")
        );
        assert_eq!(f.job_file("Fig.png").as_deref(), Some("./notes/a/fig.PNG"));
        given(&f, "notes/a/part.tex", b"p");
        assert_eq!(
            f.job_file("part.tex").as_deref(),
            Some("./notes/a/part.tex"),
            "the exact name first"
        );
        f.withdraw("notes/a/fig.PNG");
        assert_eq!(f.job_file("fig.png"), None);
    }

    /// A name that was nowhere from the folder, `../` too, is asked again
    /// at a Rebuild (`look_again`), and found once the host has it.
    #[test]
    fn a_folders_name_found_nowhere_is_asked_again() {
        let host: &'static Has = Box::leak(Box::new(Has {
            files: OnceLock::new(),
            has: Mutex::new(Vec::new()),
        }));
        let f = Arc::new(Files::default());
        let _ = host.files.set(f.clone());
        f.set_host(host);
        f.set_job("doc/a", false);
        assert_eq!(f.locate("../late.sty", "pdftex"), None);
        assert_eq!(f.locate("late2.sty", "pdftex"), None);
        {
            let mut h = host.has.lock().unwrap_or_else(PoisonError::into_inner);
            h.push(("doc/late.sty".to_owned(), b"x"));
            h.push(("doc/a/late2.sty".to_owned(), b"y"));
        }
        f.look_again("../late.sty");
        f.look_again("late2.sty");
        assert_eq!(
            f.locate("../late.sty", "pdftex").as_deref(),
            Some("doc/late.sty")
        );
        assert_eq!(
            f.locate("late2.sty", "pdftex").as_deref(),
            Some("doc/a/late2.sty")
        );
    }
}

#[cfg(test)]
mod search_tests {
    use std::sync::Arc;

    use super::{Files, Search};
    use phitex_live::latexmkrc::Element;

    #[test]
    fn texinputs_candidates_in_kpathseas_order() {
        let s = Search {
            elements: Vec::new(),
            project: Some(
                [
                    "main.tex",
                    "x.sty",
                    "common/tex/zz/x.sty",
                    "common/tex/x.sty",
                    "common/tex/a/x.sty",
                    "common/tex/.git/x.sty",
                    "common/texx/x.sty",
                    "other/x.sty",
                    "common/tex/a/b/sub/x.sty",
                ]
                .map(str::to_owned)
                .to_vec(),
            ),
        };
        assert_eq!(
            s.candidates("common/tex", true, "x.sty"),
            vec![
                "common/tex/x.sty",
                "common/tex/a/x.sty",
                "common/tex/a/b/sub/x.sty",
                "common/tex/zz/x.sty"
            ]
        );
        assert_eq!(
            s.candidates("common/tex", false, "x.sty"),
            vec!["common/tex/x.sty"]
        );
        assert_eq!(s.candidates("", false, "x.sty"), vec!["x.sty"]);
        // (a name with a folder: searched under each folder)
        assert_eq!(
            s.candidates("common/tex", true, "sub/x.sty"),
            vec!["common/tex/a/b/sub/x.sty"]
        );
        let none = Search {
            elements: Vec::new(),
            project: None,
        };
        assert_eq!(
            none.candidates("common/tex", true, "x.sty"),
            vec!["common/tex/x.sty"]
        );
    }

    /// A name found in a TEXINPUTS folder the host gave, before the
    /// project's root (the folder first in the path).
    #[test]
    fn a_name_found_along_texinputs() {
        let f = Arc::new(Files::default());
        f.provide("x.sty", Some(("./x.sty".to_owned(), b"root".to_vec())));
        f.provide(
            "common/tex/x.sty",
            Some(("./common/tex/x.sty".to_owned(), b"shared".to_vec())),
        );
        assert_eq!(f.locate("x.sty", "pdflatex").as_deref(), Some("./x.sty"));
        f.set_search(Some(Search {
            elements: vec![
                Element::Dir {
                    path: "common/tex".into(),
                    sub: true,
                },
                Element::Default,
            ],
            project: Some(vec!["x.sty".into(), "common/tex/x.sty".into()]),
        }));
        assert_eq!(
            f.locate("x.sty", "pdflatex").as_deref(),
            Some("./common/tex/x.sty")
        );
        // (./ names are not searched along TEXINPUTS: the current
        // directory's, the root's here, as kpathsea opens them)
        assert_eq!(f.locate("./x.sty", "pdflatex").as_deref(), Some("./x.sty"));
        f.set_search(None);
        assert_eq!(f.locate("x.sty", "pdflatex").as_deref(), Some("./x.sty"));
    }
}
