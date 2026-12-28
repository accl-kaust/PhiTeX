//! The session on this machine: `phitex_live`'s (the document's one
//! Build, its records and outputs) given TeX Live through kpathsea, the
//! cache directory as its store and the output directory as its sink.
//! `phitex build`, `watch` and the TeX-compatible command line run it as
//! [`Session`], which is `phitex_live::session::Session` with the PDF file
//! a watch keeps as update sections ([`UpdateFile`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use phitex_live::host::{Host, Key, Sink, Store};
pub use phitex_live::session::{Job, Report, RunInfo, Status, shared, threads, waiting_notes};
use phitex_tex::{Finder, ToolFinder};

use crate::cache::Cache;
use crate::tex;

/// A document's session on this machine (`phitex_live`'s, which it
/// derefs to).
pub struct Session {
    live: phitex_live::session::Session,
    out: Arc<Out>,
    files: tex::Files,
}

impl std::ops::Deref for Session {
    type Target = phitex_live::session::Session;
    fn deref(&self) -> &Self::Target {
        &self.live
    }
}

impl std::ops::DerefMut for Session {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.live
    }
}

impl Session {
    /// A session for `job`, its TeX files from `files`: the main file
    /// read.
    pub fn new(
        job: Job,
        files: tex::Files,
        status: Arc<Status>,
        note: &mut dyn FnMut(&str),
    ) -> Result<Session, String> {
        if files == tex::Files::Shelf {
            return Session::on_shelf(job, status, note);
        }
        // (the `ls-R` databases kept in the cache: read, not parsed, by
        // the next process while they are unchanged)
        phitex_kpse::set_db_cache(Some(tex::cache_dir().join("kpse")));
        // (kpathsea opened for the job and for the format on threads of
        // their own while the main file is read)
        let (text, tree, format_tree) = std::thread::scope(|s| {
            let tree = s.spawn(|| Arc::new(tex::Tree::open(&job.engine, &job.inputs)));
            let format_tree = s.spawn(|| Arc::new(tex::Tree::open_format(&job.engine)));
            let text = std::fs::read(&job.path).map_err(|e| format!("{}: {e}", job.path.display()));
            phitex_tex::timeline::lap("session: the main file read");
            let text = text.map(|t| Arc::<str>::from(tex::chars_owned(t)));
            phitex_tex::timeline::lap("session: its characters");
            let tree = tree.join().expect("kpathsea opened");
            let format_tree = format_tree.join().expect("kpathsea opened for the format");
            phitex_tex::timeline::lap("session: kpathsea opened (texmf.cnf, ls-R; the format's)");
            (text, tree, format_tree)
        });
        let text = text?;
        let (store, out) = Self::store_and_out(&job, None, note);
        let host = Arc::new(Machine {
            tree,
            format_tree,
            distribution: std::sync::OnceLock::new(),
        });
        Ok(Session {
            live: phitex_live::session::Session::new(job, text, host, store, out.clone(), status),
            out,
            files,
        })
    }

    /// A session whose TeX files are Shelf's (and the project's own):
    /// no kpathsea.
    fn on_shelf(
        job: Job,
        status: Arc<Status>,
        note: &mut dyn FnMut(&str),
    ) -> Result<Session, String> {
        let text = std::fs::read(&job.path)
            .map(|t| Arc::<str>::from(tex::chars_owned(t)))
            .map_err(|e| format!("{}: {e}", job.path.display()))?;
        let files = crate::shelf::files(job.engine.name, status.meter())?;
        // (what a Compare's markup may load beyond the document, kept in the
        // package cache ahead, off the build's way and its progress: a first
        // diff then downloads nothing; kept already, each a read of the cache)
        if let Ok(ahead) = crate::shelf::files(
            job.engine.name,
            &Arc::new(phitex_live::progress::Meter::default()),
        ) {
            let _ = std::thread::Builder::new()
                .name("diff packs".into())
                .spawn(move || {
                    for name in phitex_diff::LOADS {
                        let _ = ahead.find(name);
                    }
                });
        }
        // (XeTeX's fonts by name: the release's font index, or why not)
        if job.engine.xetex() {
            crate::shelf::font_index(&files)?;
        }
        let (store, out) = Self::store_and_out(&job, None, note);
        let host = Arc::new(crate::shelf::ShelfHost::new(files, &job.inputs));
        Ok(Session {
            live: phitex_live::session::Session::new(job, text, host, store, out.clone(), status),
            out,
            files: tex::Files::Shelf,
        })
    }

    /// The cache as the session's store, and its outputs' directory.
    fn store_and_out(
        job: &Job,
        outputs: Option<&str>,
        note: &mut dyn FnMut(&str),
    ) -> (Option<Arc<dyn Store>>, Arc<Out>) {
        let cache = Cache::open(job.cache_limit).ok();
        phitex_tex::timeline::lap("session: the cache opened");
        if let Some(c) = &cache
            && let Some(w) = c.unkept()
        {
            note(&w);
        }
        // (a job named otherwise than its main file, Compare's `JOB-diff`
        // beside the document's own session: records of its own, which
        // name its own files)
        let stem = job.path.file_stem().map(|s| s.to_string_lossy());
        let named = outputs.unwrap_or(&job.jobname);
        let other = (stem.as_deref() != Some(named)).then(|| named.to_owned());
        let store = cache.map(|cache| {
            Arc::new(Kept {
                dir: cache.doc_dir(&job.path),
                cache,
                job: other,
            }) as Arc<dyn Store>
        });
        let out = Arc::new(Out {
            dir: job.out_dir.clone(),
            written: Mutex::new(BTreeMap::new()),
            last_main: Mutex::new(None),
            updates: Mutex::new(None),
            writing: Mutex::new(()),
            synctex: Mutex::new(None),
            keep_same: std::sync::atomic::AtomicBool::new(false),
            rename: outputs.map(|o| (job.jobname.clone(), o.to_owned())),
        });
        (store, out)
    }

    /// A session of the same job beside this one, its outputs written as
    /// `outputs` (`JOB-diff`: each output name that begins with the job's
    /// name with `outputs` instead), its records its own: started from this
    /// session's build where there is one ([`phitex_live::session::Session::fork`],
    /// its first build an edit), else a session whose first build is a
    /// clean build. A line for `-v`: how it began.
    pub fn beside(&self, outputs: &str, status: Arc<Status>) -> (Session, String) {
        let job = self.live.job.clone();
        let (store, out) = Self::store_and_out(&job, Some(outputs), &mut |_| {});
        // (`PHITEX_COMPARE_FORK=0`: a clean build, as before the fork, to
        // measure against)
        let fork = if std::env::var_os("PHITEX_COMPARE_FORK").is_some_and(|v| v == "0") {
            Err("PHITEX_COMPARE_FORK=0".to_owned())
        } else {
            self.live
                .fork(job.clone(), store.clone(), out.clone(), status.clone())
        };
        match fork {
            Ok((live, note)) => (
                Session {
                    live,
                    out,
                    files: self.files,
                },
                note,
            ),
            Err(e) => {
                let mut live = phitex_live::session::Session::new(
                    job,
                    Arc::from(""),
                    self.live.host().clone(),
                    store,
                    out.clone(),
                    status,
                );
                live.keep_graphs(false);
                (
                    Session {
                        live,
                        out,
                        files: self.files,
                    },
                    format!("fork: not started from the document's build: {e}"),
                )
            }
        }
    }

    /// The PDF file written as update sections (a watch's, but with
    /// `--exact`): what it holds ([`UpdateFile`]).
    pub fn updates(&self) -> Option<Arc<Mutex<UpdateFile>>> {
        self.out
            .updates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The session's output files for a way out that does not wait for
    /// the build ([`WayOut`]).
    pub fn way_out(&self) -> WayOut {
        WayOut(self.out.clone())
    }

    /// The PDF file written as update sections from now on (`u`), or
    /// exact.
    pub fn set_updates(&mut self, u: Option<Arc<Mutex<UpdateFile>>>) {
        *self
            .out
            .updates
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = u;
    }
}

/// TeX Live: kpathsea as the job's program, and as the format's build
/// sees it (without the current directory: fmtutil builds formats in a
/// scratch directory).
struct Machine {
    tree: Arc<tex::Tree>,
    format_tree: Arc<tex::Tree>,
    /// The distribution's folders ([`tex::Tree::distribution`]), once
    /// asked.
    distribution: std::sync::OnceLock<Vec<PathBuf>>,
}

impl Host for Machine {
    fn locate(&self, name: &str) -> Option<PathBuf> {
        self.tree.input(name)
    }

    fn locate_font(&self, name: &str) -> Option<PathBuf> {
        self.tree.font(name)
    }

    fn read(&self, path: &Path) -> Option<Vec<u8>> {
        std::fs::read(path).ok()
    }

    /// A watch's exact `wait`: the project's files the engine was given.
    fn fed(&self, path: &Path, bytes: &[u8]) {
        crate::review::fed(path, bytes);
    }

    /// Its size, modification and change times and inode
    /// ([`disk_stamp`]).
    fn stamp(&self, path: &Path) -> Option<Vec<u8>> {
        disk_stamp(path)
    }

    /// Whether two names are one file on disk: the same canonical path,
    /// or (Unix) the same device and inode, which a case-insensitive
    /// system's names in another case (`Part.tex` for `part.tex`, macOS's
    /// realpath keeps the case it is given) and hard links are too.
    fn same_file(&self, a: &str, b: &str) -> bool {
        match (Path::new(a).canonicalize(), Path::new(b).canonicalize()) {
            (Ok(x), Ok(y)) if x == y => true,
            #[cfg(unix)]
            (Ok(x), Ok(y)) => {
                use std::os::unix::fs::MetadataExt as _;
                matches!(
                    (std::fs::metadata(x), std::fs::metadata(y)),
                    (Ok(m), Ok(n)) if m.dev() == n.dev() && m.ino() == n.ino()
                )
            }
            _ => false,
        }
    }

    fn canonical(&self, path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    /// TeX Live's trees, by their folders: its files are keyed by their
    /// stat keys each.
    fn release(&self) -> String {
        let dirs = self.distribution.get_or_init(|| self.tree.distribution());
        format!("TeX Live {dirs:?}")
    }

    /// Under one of TeX Live's trees, or the cache's fonts: as found (no
    /// call to the system), else canonical.
    fn distribution(&self, path: &Path) -> bool {
        let dirs = self.distribution.get_or_init(|| self.tree.distribution());
        let under = |p: &Path| dirs.iter().any(|d| p.starts_with(d));
        under(path) || (path.is_absolute() && std::fs::canonicalize(path).is_ok_and(|p| under(&p)))
    }

    fn has_format_file(&self, name: &str) -> bool {
        self.format_tree.input(name).is_some()
    }

    /// The format's files, by kpathsea outside the document's directory.
    fn format_finder(&self) -> Option<Finder> {
        let tree = self.format_tree.clone();
        Some(Arc::new(move |name: &str| {
            let p = tree.find(name)?;
            let bytes = std::fs::read(&p).ok()?;
            Some((p.to_string_lossy().into_owned(), bytes))
        }))
    }

    /// The format's files located as [`Host::format_finder`] finds them,
    /// keyed by their stat, none read: a warm start checks the format
    /// against them without reading them.
    fn content_key(&self) -> Option<phitex_tex::ContentKey> {
        let tree = self.format_tree.clone();
        Some(Arc::new(move |name: &str| {
            let p = tree.find(name)?.to_string_lossy().into_owned();
            let k = phitex_tex::file_stat_key(&p);
            (!k.is_empty()).then_some((p, k))
        }))
    }

    /// The tools' support files (bibliography styles and databases,
    /// index styles), by kpathsea in each one's format.
    fn tool_finder(&self) -> Option<ToolFinder> {
        let tree = self.tree.clone();
        Some(Arc::new(
            move |search: phitex_tex::ToolSearch, name: &str| {
                let p = tree.tool_input(search, name)?;
                let bytes = std::fs::read(&p).ok()?;
                Some((p.to_string_lossy().into_owned(), bytes))
            },
        ))
    }

    fn bibtex(&self) -> phitex_bibtex::Options {
        crate::tools::bib_options(&mut crate::tex::kpse("bibtex", ""), false, 2)
    }

    /// METAFONT's runs kept in the cache directory.
    fn mktex(&self) -> Option<phitex_tex::Mktex> {
        Some(crate::mkfont::maker())
    }

    /// The files' analyses kept in the cache directory.
    fn analyses(&self) -> Option<Arc<dyn phitex_tex::AnalysisStore>> {
        Some(Arc::new(crate::cache::Analyses))
    }

    /// XeTeX's native fonts: TeX Live's, by file and by name.
    fn xetex(&self) -> Option<phitex_tex::XeTeX> {
        Some(crate::xefonts::xetex())
    }

    /// The commands neither in process nor refused: run as processes,
    /// each in a scratch directory of its own.
    fn shell_hook(&self, job: &Job) -> Option<Arc<dyn phitex_tex::ShellHook>> {
        Some(Arc::new(
            crate::shell::ProcessHook::new(
                job.path
                    .parent()
                    .filter(|d| !d.as_os_str().is_empty())
                    .unwrap_or(Path::new(".")),
                crate::tex::kpse("pdftex", "pdftex").exported(),
            )
            .with_vars(&job.inputs),
        ))
    }

    fn xdv_files(&self, dir: &Path) -> Option<phitex_live::dvipdf::FilesFor> {
        Some(crate::dvipdf::xdv_files(dir))
    }

    fn dvi_to_pdf(&self, dvi: &[u8], pdf_name: &str, date: i64) -> Result<Vec<u8>, String> {
        crate::dvipdf::dvi_to_pdf(dvi, pdf_name, date)
    }

    fn failure_report(
        &self,
        file: &str,
        why: &str,
        threads: usize,
        internal: &str,
        errors: &[String],
    ) -> Option<String> {
        crate::failure::report_file(file, why, threads, internal, errors)
            .map(|p| crate::cache::home_relative(&p))
    }

    /// The process's resident set, Linux only: VmRSS in kB.
    fn resident_kb(&self) -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("VmRSS:"))
                    .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
            })
            .unwrap_or(0)
    }

    fn progress(&self, progress: &Arc<phitex_tex::Progress>) {
        snapshots(progress);
    }
}

/// The cache directory as the session's store: the formats and their
/// package loads' records, the document's files under its own directory.
struct Kept {
    cache: Cache,
    /// The document's directory in the cache, by its main file's
    /// canonical path when the session began (a save after this process
    /// has said it is done, `phitex build`'s worker, is not moved by what
    /// the document's folder is meanwhile).
    dir: PathBuf,
    /// The job's name where it is not the main file's (none: the main
    /// file's): the document's records are its job's (the files its job
    /// writes and reads back are named by it), each kept apart.
    job: Option<String>,
}

impl Kept {
    fn path(&self, key: Key<'_>) -> PathBuf {
        match key {
            Key::Doc(f) => {
                let dir = &self.dir;
                match &self.job {
                    Some(j) => {
                        dir.join(format!("{f}-{:016x}", tex::Fnv::new().add(j.as_bytes()).0))
                    }
                    None => dir.join(f),
                }
            }
            Key::Format(n, f) => self.cache.format_file(n, f),
        }
    }
}

impl Store for Kept {
    fn get(&self, key: Key<'_>) -> Option<Vec<u8>> {
        self.cache.get(&self.path(key))
    }

    fn put(&self, key: Key<'_>, bytes: &[u8]) {
        let _ = self.cache.put(&self.path(key), bytes, &[]);
    }

    fn put_durable(&self, key: Key<'_>, bytes: &[u8]) {
        let _ = self.cache.put_synced(&self.path(key), bytes);
    }

    fn remove(&self, key: Key<'_>) {
        let _ = std::fs::remove_file(self.path(key));
    }

    /// A lock file beside the record (`NAME.lock`), locked alone or
    /// shared until the guard is dropped.
    fn lock(&self, key: Key<'_>, write: bool) -> Option<Box<dyn std::any::Any + Send>> {
        let p = self.path(key);
        std::fs::create_dir_all(p.parent()?).ok()?;
        let mut name = p.file_name()?.to_os_string();
        name.push(".lock");
        let f = std::fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(p.with_file_name(name))
            .ok()?;
        if write { f.lock() } else { f.lock_shared() }.ok()?;
        Some(Box::new(f))
    }

    fn format(&self, name: &str) -> Option<([u8; 32], Vec<u8>)> {
        self.cache.format(name)
    }

    fn put_format(&self, name: &str, key: &[u8; 32], bytes: &[u8]) {
        let _ = self.cache.put_format(name, key, bytes);
    }
}

/// The output directory as the session's sink.
struct Out {
    dir: PathBuf,
    /// The hashes of the files the last write wrote (an unchanged file is
    /// not written again).
    written: Mutex<BTreeMap<PathBuf, u64>>,
    /// The main output last written, and where ([`Out::put_main`]).
    last_main: Mutex<Option<(PathBuf, Arc<Vec<u8>>)>>,
    /// The PDF file written as update sections, if it is.
    updates: Mutex<Option<Arc<Mutex<UpdateFile>>>>,
    /// Held while a build's outputs are written ([`Sink::hold`]).
    writing: Mutex<()>,
    /// The SyncTeX file of the outputs written last, left for idle and
    /// not written yet: its name and how it is made.
    synctex: Mutex<Option<(String, phitex_live::host::SynctexMaker)>>,
    /// A file the outputs hold already, with the same bytes, is left as
    /// it is ([`Sink::keep_same`]): a build loaded from its graph.
    keep_same: std::sync::atomic::AtomicBool,
    /// The outputs written under another name than the job's (Compare's
    /// marked-up document, `JOB-diff.pdf`, a job named as the document's
    /// own, `JOB`, so that its build starts from the document's): each
    /// name that begins with the first written with the second instead.
    rename: Option<(String, String)>,
}

impl Out {
    /// Where output `name` is written.
    fn at(&self, name: &str) -> PathBuf {
        match &self.rename {
            Some((from, to)) if name.starts_with(from.as_str()) => {
                self.dir.join(format!("{to}{}", &name[from.len()..]))
            }
            _ => self.dir.join(name),
        }
    }

    /// Whether the file at `p`, not written by this process, holds
    /// `bytes` already, where such files are kept ([`Sink::keep_same`]).
    fn same_on_disk(&self, p: &Path, bytes: &[u8]) -> bool {
        self.keep_same.load(std::sync::atomic::Ordering::Relaxed)
            && std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
            && std::fs::read(p).is_ok_and(|b| b == bytes)
    }
}

impl Sink for Out {
    fn hold(&self) -> Box<dyn phitex_live::host::Held + '_> {
        Box::new(self.writing.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn synctex_due(&self, name: &str, make: Option<phitex_live::host::SynctexMaker>) {
        *self.synctex.lock().unwrap_or_else(PoisonError::into_inner) =
            make.map(|m| (name.to_owned(), m));
    }

    fn begin(&self) -> Result<(), String> {
        let dir = &self.dir;
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))
    }

    fn put(&self, name: &str, bytes: &[u8], h: u64) -> Result<PathBuf, String> {
        let p = self.at(name);
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        // (bytes the last write wrote, still there: not written again;
        // nor bytes an earlier process wrote, where they are kept)
        if (written.get(&p) != Some(&h) || !p.is_file())
            && !(written.get(&p).is_none() && self.same_on_disk(&p, bytes))
        {
            let tmp = p.with_file_name(format!(
                ".{}.phitex-tmp",
                p.file_name()
                    .map_or_else(Default::default, |f| f.to_string_lossy())
            ));
            std::fs::write(&tmp, bytes)
                .and_then(|()| std::fs::rename(&tmp, &p))
                .map_err(|e| format!("can't write {}: {e}", p.display()))?;
            written.insert(p.clone(), h);
        }
        Ok(p)
    }

    /// The main output written at `name`: where the file is the last one
    /// written here (same length on disk), only from the first byte
    /// that differs, in place; else whole (through a temporary file).
    fn put_main(&self, name: &str, b: &Arc<Vec<u8>>, h: u64) -> Result<PathBuf, String> {
        use std::io::{Seek, SeekFrom, Write};
        const B: usize = 1 << 16;
        let p = self.at(name);
        let p = p.as_path();
        let err = |e: std::io::Error| format!("can't write {}: {e}", p.display());
        let mut last = self
            .last_main
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let done = |last: &mut Option<(PathBuf, Arc<Vec<u8>>)>| {
            *last = Some((p.to_path_buf(), b.clone()));
            self.written
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(p.to_path_buf(), h);
            Ok(p.to_path_buf())
        };
        // (the file an earlier process wrote, the same bytes: left as it
        // is, where such files are kept)
        if last.is_none() && self.same_on_disk(p, b) {
            return done(&mut last);
        }
        if let Some((lp, old)) = last.as_ref()
            && lp == p
            && std::fs::metadata(p).is_ok_and(|m| m.len() == old.len() as u64)
        {
            if Arc::ptr_eq(old, b) {
                self.written
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(p.to_path_buf(), h);
                return Ok(p.to_path_buf());
            }
            // (the first differing byte, a block at a time)
            let n = old.len().min(b.len());
            let mut at = 0;
            while at < n && old[at..(at + B).min(n)] == b[at..(at + B).min(n)] {
                at += B;
            }
            while at < n && old[at] == b[at] {
                at += 1;
            }
            if at < b.len() || old.len() != b.len() {
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .open(p)
                    .map_err(err)?;
                f.seek(SeekFrom::Start(at as u64)).map_err(err)?;
                f.write_all(&b[at..]).map_err(err)?;
                f.set_len(b.len() as u64).map_err(err)?;
            }
            return done(&mut last);
        }
        let name = p
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let tmp = p.with_file_name(format!(".{name}.phitex-tmp"));
        std::fs::write(&tmp, b.as_slice())
            .and_then(|()| std::fs::rename(&tmp, p))
            .map_err(err)?;
        done(&mut last)
    }

    fn keep_same(&self) {
        self.keep_same
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn updates(&self) -> bool {
        self.updates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// The PDF file at `name` brought to layout `l`: an update section
    /// appended where the file holds an earlier layout (as its
    /// [`UpdateFile`] says, and as long as its length on disk), else the
    /// exact file written whole.
    fn put_update(&self, name: &str, l: &phitex_pdf::Layout) -> Result<PathBuf, String> {
        use std::io::Write;
        let p = self.at(name);
        let Some(u) = self
            .updates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return Err(format!("{}: no update sections here", p.display()));
        };
        let err = |e: std::io::Error| format!("can't write {}: {e}", p.display());
        let mut g = u.lock().unwrap_or_else(PoisonError::into_inner);
        let on_disk = std::fs::metadata(&p).map(|m| m.len()).ok();
        if let Some((q, up)) = g.at.as_mut()
            && *q == p
            && on_disk == Some(up.len())
        {
            if let phitex_pdf::Section::Append(b) = up.section(l) {
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&p)
                    .and_then(|mut f| f.write_all(&b))
                    .map_err(err)?;
                g.exact = false;
                g.writes += 1;
            }
            return Ok(p);
        }
        let exact = l.exact().map_err(|e| format!("{e}"))?;
        let name = p
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let tmp = p.with_file_name(format!(".{name}.phitex-tmp"));
        std::fs::write(&tmp, exact.as_slice())
            .and_then(|()| std::fs::rename(&tmp, &p))
            .map_err(err)?;
        g.at = Some((
            p.clone(),
            phitex_pdf::Updater::after_exact(l.clone(), &exact),
        ));
        g.exact = true;
        g.writes += 1;
        Ok(p)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let p = self.at(name);
        std::fs::write(&p, bytes).map_err(|e| format!("can't write {}: {e}", p.display()))
    }

    fn dir_of(&self, name: &str) -> Result<(), String> {
        match self.at(name).parent() {
            Some(d) => {
                std::fs::create_dir_all(d).map_err(|e| format!("can't make {}: {e}", d.display()))
            }
            None => Ok(()),
        }
    }

    fn remove(&self, name: &str) {
        let _ = std::fs::remove_file(self.at(name));
    }

    fn get(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.at(name)).ok()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.at(name)
    }

    fn here(&self) -> PathBuf {
        std::env::current_dir().unwrap_or_default()
    }
}

/// The PDF file a watch writes: the exact file, then an update section
/// after each edit ([`phitex_pdf::Updater`]), the exact file again once
/// the editor is idle ([`compact`]).
#[derive(Default)]
pub struct UpdateFile {
    /// Where, and what it holds (none: nothing written yet).
    pub at: Option<(PathBuf, phitex_pdf::Updater)>,
    /// Whether it is the exact file of what it holds.
    pub exact: bool,
    /// Its writes so far (a compaction of an older state is dropped).
    pub writes: u64,
    /// The temporary files of the compactions running ([`compact`]).
    tmps: Vec<PathBuf>,
}

impl UpdateFile {
    /// Whether the file on disk is the exact one: written so, or with no
    /// update sections at all (a DVI file, written whole each build).
    pub fn is_exact(&self) -> bool {
        self.exact || self.at.is_none()
    }
}

/// A file's key on disk for `r` in a watch ([`phitex_live::host::Host::stamp`]):
/// its size, modification time and inode ([`phitex_tex::file_stat_key`]),
/// and its change time. The change time moves at every write and no
/// program sets it back: a file rewritten to the same size with its
/// modification time restored (`touch -d`, an archive extracted, a
/// checkout) keeps its other fields, not this one. None where there is
/// no metadata.
#[cfg(unix)]
pub fn disk_stamp(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;
    // (one stat; a file's: a folder or nothing at the name has none, and
    // is told by reading it)
    let m = std::fs::metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    // ([`phitex_tex::file_stat_key`]'s fields, then the change time)
    let ns = u64::try_from(m.mtime())
        .unwrap_or(0)
        .wrapping_mul(1_000_000_000)
        .wrapping_add(u64::try_from(m.mtime_nsec()).unwrap_or(0));
    let mut k: Vec<u8> = [m.len(), ns, m.ino()]
        .iter()
        .flat_map(|x| x.to_le_bytes())
        .collect();
    k.extend(m.ctime().to_le_bytes());
    k.extend(m.ctime_nsec().to_le_bytes());
    Some(k)
}

/// Windows: [`phitex_tex::file_stat_key`]'s fields, then the change time
/// as Unix's (NTFS's `ChangeTime`, `GetFileInformationByHandleEx`'s
/// `FileBasicInfo`, in 100 ns: every write and every time set moves it).
#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "the file's change time: Windows's API, which std does not give"
)]
pub fn disk_stamp(path: &Path) -> Option<Vec<u8>> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
    };
    let f = std::fs::File::open(path).ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut info = FILE_BASIC_INFO {
        CreationTime: 0,
        LastAccessTime: 0,
        LastWriteTime: 0,
        ChangeTime: 0,
        FileAttributes: 0,
    };
    // SAFETY: `f`'s handle is open for the call; `info` is a
    // FILE_BASIC_INFO of the size given.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            f.as_raw_handle(),
            FileBasicInfo,
            (&raw mut info).cast(),
            u32::try_from(std::mem::size_of::<FILE_BASIC_INFO>()).ok()?,
        )
    };
    if ok == 0 {
        return None;
    }
    drop(f);
    let mut k = phitex_tex::file_stat_key(&path.to_string_lossy());
    if k.is_empty() {
        return None;
    }
    k.extend(info.ChangeTime.to_le_bytes());
    Some(k)
}

#[cfg(not(any(unix, windows)))]
pub fn disk_stamp(path: &Path) -> Option<Vec<u8>> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let k = phitex_tex::file_stat_key(&path.to_string_lossy());
    (!k.is_empty()).then_some(k)
}

/// The exact file of what `f` holds written over it, through a
/// temporary file renamed (atomic), unless it is written already or
/// another write came meanwhile: whether it was written. The exact
/// bytes are made and written without the lock: a section an edit
/// appends meanwhile wins, and the next idle writes the exact file.
///
/// # Errors
/// The file system's.
pub fn compact(f: &Mutex<UpdateFile>) -> Result<bool, String> {
    let (p, layout, writes, tmp) = {
        let mut g = f.lock().unwrap_or_else(PoisonError::into_inner);
        let (p, layout) = match &g.at {
            Some((p, u)) if !g.exact => (p.clone(), u.held().clone()),
            _ => return Ok(false),
        };
        let tmp = exact_tmp(&p);
        g.tmps.push(tmp.clone());
        (p, layout, g.writes, tmp)
    };
    let gone = |g: &mut UpdateFile| {
        let _ = std::fs::remove_file(&tmp);
        g.tmps.retain(|t| *t != tmp);
    };
    let exact = match layout.exact() {
        Ok(b) => b,
        Err(e) => {
            gone(&mut f.lock().unwrap_or_else(PoisonError::into_inner));
            return Err(format!("{e}"));
        }
    };
    let err = |e: std::io::Error| format!("can't write {}: {e}", p.display());
    let w = std::fs::write(&tmp, exact.as_slice()).map_err(err);
    let mut g = f.lock().unwrap_or_else(PoisonError::into_inner);
    if w.is_err() || g.writes != writes {
        gone(&mut g);
        return w.map(|()| false);
    }
    let r = std::fs::rename(&tmp, &p).map_err(err);
    g.tmps.retain(|t| *t != tmp);
    r?;
    g.at = Some((p, phitex_pdf::Updater::after_exact(layout, &exact)));
    g.exact = true;
    g.writes += 1;
    Ok(true)
}

/// A temporary file of its own beside `p` for one compaction: two at
/// once (the idle's on its thread, the way out's) never write or rename
/// the other's.
fn exact_tmp(p: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = p
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    p.with_file_name(format!(".{name}.phitex-exact-{n}"))
}

/// The session's output files as a way out that does not wait for the
/// build sees them ([`Session::way_out`]): a quit while a build or the
/// watch's loop works.
#[derive(Clone)]
pub struct WayOut(Arc<Out>);

impl WayOut {
    /// The process ended with exit status `status` (an error writing a
    /// file said by `error` first), the files the session wrote whole and
    /// as every other way out leaves them: a write of a build's outputs
    /// in flight ends first and none begins after (the locks its writes
    /// take are held until the process ends); the PDF file the exact one
    /// of what it holds (its update sections compacted, the temporary
    /// files of compactions still running removed); its SyncTeX file, if
    /// left for idle, that of the outputs written (made from what they
    /// were made from, whatever the build has become since).
    pub fn end(&self, status: i32, mut error: impl FnMut(&str)) -> ! {
        let _writing = self
            .0
            .writing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let _main = self
            .0
            .last_main
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let u = self
            .0
            .updates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut g = u
            .as_ref()
            .map(|u| u.lock().unwrap_or_else(PoisonError::into_inner));
        if let Some(g) = g.as_deref_mut() {
            for t in std::mem::take(&mut g.tmps) {
                let _ = std::fs::remove_file(t);
            }
            if let Err(e) = compact_held(g) {
                error(&e);
            }
        }
        let _written = self
            .0
            .written
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let due = self
            .0
            .synctex
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((name, make)) = due
            && let Some(gz) = make()
        {
            let p = self.0.dir.join(&name);
            let tmp = p.with_file_name(format!(".{name}.phitex-out"));
            if let Err(e) = std::fs::write(&tmp, &gz).and_then(|()| std::fs::rename(&tmp, &p)) {
                let _ = std::fs::remove_file(&tmp);
                error(&format!("can't write {}: {e}", p.display()));
            }
        }
        std::process::exit(status)
    }
}

/// [`compact`] with the lock held throughout.
fn compact_held(g: &mut UpdateFile) -> Result<bool, String> {
    let (p, layout) = match &g.at {
        Some((p, u)) if !g.exact => (p.clone(), u.held().clone()),
        _ => return Ok(false),
    };
    let exact = layout.exact().map_err(|e| format!("{e}"))?;
    let tmp = exact_tmp(&p);
    let err = |e: std::io::Error| format!("can't write {}: {e}", p.display());
    std::fs::write(&tmp, exact.as_slice())
        .and_then(|()| std::fs::rename(&tmp, &p))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            err(e)
        })?;
    g.at = Some((p, phitex_pdf::Updater::after_exact(layout, &exact)));
    g.exact = true;
    g.writes += 1;
    Ok(true)
}

/// The job's clock as engine `e` reads it, in seconds whose UTC fields are
/// the job's date and time, and its zone in minutes east of UTC:
/// `SOURCE_DATE_EPOCH` in UTC (TeX Live's engines but Knuth's `tex`, which
/// ignores it), else the local time now.
pub fn pdf_date(e: &tex::Engine) -> (i64, i32) {
    std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .filter(|_| e.name != "tex")
        .and_then(|s| s.trim().parse().ok())
        .map_or_else(
            || {
                let now = jiff::Timestamp::now().as_second();
                let off = zone_at(now);
                (now + 60 * i64::from(off), off)
            },
            |t| (t, 0),
        )
}

/// The local zone's offset at `t`, in minutes east of UTC.
fn zone_at(t: i64) -> i32 {
    jiff::Timestamp::from_second(t).map_or(0, |t| {
        jiff::tz::TimeZone::system().to_offset(t).seconds() / 60
    })
}

/// The zone files' dates are printed in (`getfilemoddate`, texmfmp.c): the
/// local one, or UTC (none) with `SOURCE_DATE_EPOCH` and
/// `FORCE_SOURCE_DATE=1`.
pub fn file_zone() -> Option<fn(i64) -> i32> {
    let utc = std::env::var_os("SOURCE_DATE_EPOCH").is_some()
        && std::env::var("FORCE_SOURCE_DATE").is_ok_and(|v| v == "1");
    (!utc).then_some(zone_at as fn(i64) -> i32)
}

/// (measure) `PHITEX_SNAPSHOT_SECS=N`: every N seconds while the
/// session lives, a line on standard error: the seconds since the build
/// began, the jobs finished and known in the evaluation, the resident
/// set, and what each worker runs (`op@offset`, the byte offset in the
/// document; `op`: 1 a text node, 2 a box put, 3 an output page, 0
/// another) with how long the same job has been seen running (whether
/// a build is spinning or stuck, from outside it).
fn snapshots(progress: &Arc<phitex_tex::Progress>) {
    let Some(secs) = phitex_tex::OBSERVE
        .then(|| std::env::var("PHITEX_SNAPSHOT_SECS").ok())
        .flatten()
        .and_then(|x| x.parse::<u64>().ok())
        .filter(|&n| n > 0)
    else {
        return;
    };
    let weak = Arc::downgrade(progress);
    let t0 = Instant::now();
    let _ = std::thread::Builder::new()
        .name("phitex-snapshots".into())
        .spawn(move || {
            // (each slot's last job and when it was first seen)
            let mut seen: Vec<(Option<(u16, u64)>, Instant)> = Vec::new();
            loop {
                std::thread::sleep(Duration::from_secs(secs));
                let Some(p) = weak.upgrade() else { return };
                let now = Instant::now();
                let running = p.running();
                seen.resize(running.len(), (None, now));
                let mut jobs = Vec::new();
                for (k, r) in running.iter().enumerate() {
                    if seen[k].0 != *r {
                        seen[k] = (*r, now);
                    }
                    if let Some((op, off)) = r {
                        let age = now.duration_since(seen[k].1).as_secs();
                        let at = if *off == phitex_tex::Progress::INSIDE {
                            "inside".to_owned()
                        } else {
                            off.to_string()
                        };
                        jobs.push(format!("w{k} {op}@{at} {age}s"));
                    }
                }
                let rss = std::fs::read_to_string("/proc/self/status")
                    .ok()
                    .and_then(|t| {
                        t.lines()
                            .find_map(|l| l.strip_prefix("VmRSS:"))
                            .map(|v| v.trim().to_owned())
                    })
                    .unwrap_or_default();
                eprintln!(
                    "snapshot: {}s, jobs done {} of {} known, rss {rss}, running [{}]",
                    t0.elapsed().as_secs(),
                    p.done(),
                    p.total(),
                    jobs.join(", ")
                );
            }
        });
}

#[cfg(test)]
mod tests {
    /// A file rewritten to the same size with its modification time set
    /// back has another key: its change time moved (`r` reads it again).
    #[test]
    fn a_rewrite_with_its_time_set_back_has_another_stamp() {
        let dir = std::env::temp_dir().join(format!("phitex-stamp-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("chap.tex");
        std::fs::write(&p, "a first sentence\n").expect("write");
        let before = super::disk_stamp(&p).expect("a stamp");
        let mtime = std::fs::metadata(&p)
            .and_then(|m| m.modified())
            .expect("its time");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&p, "a other sentence\n").expect("same size");
        std::fs::File::options()
            .write(true)
            .open(&p)
            .and_then(|f| f.set_modified(mtime))
            .expect("the time set back");
        let after = super::disk_stamp(&p).expect("a stamp");
        let _ = std::fs::remove_dir_all(&dir);
        assert_ne!(before, after, "the stamp did not move");
    }
}
