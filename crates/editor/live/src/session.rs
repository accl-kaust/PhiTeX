//! A document's session, kept for the process's life: one
//! [`phitex_tex::Build`], the document's only state. The first build is
//! an edit from nothing, every later one an edit of the main text as it
//! is now; the session writes what the build made.
//!
//! Every format runs from its ini file as the prelude (`tex.ini`,
//! `etex.ini`, `pdfetex.ini`, `latex.ini`, `pdflatex.ini`), its evaluated
//! state kept in the host's store; `-ini` jobs have none. DVI or PDF out.
//!
//! The files, the store and the outputs are the host's ([`crate::host`]):
//! the session decides what is read, kept and written, the host does it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use phitex_tex::{Build, Finder, Options};

use crate::host::{Host, Key, Records, Sink, Store};
use crate::tex::{self, Engine};

/// What a session does now, for a terminal's spinner (`ui.rs`), and
/// the phases it went through, each with its time (the watch's summary).
#[derive(Default)]
pub struct Status {
    now: Mutex<Phases>,
    live: Mutex<Option<Live>>,
    /// The build's progress records (the viewer's `progress` event, the
    /// language server's): [`crate::progress`].
    meter: Arc<crate::progress::Meter>,
}

/// The engine at work: its progress (what each worker runs, the jobs done
/// of those known) and the main file's line starts, for the places.
#[derive(Clone)]
pub struct Live {
    pub progress: Arc<phitex_tex::Progress>,
    pub file: String,
    /// The main text, and its line starts made when a place is first
    /// shown (an edit too quick to show one never counts them).
    pub text: Arc<str>,
    pub lines: Arc<std::sync::OnceLock<Vec<usize>>>,
    /// The pages the last build made (0: none, a cold build).
    pub pages_before: usize,
    /// The engine's threads (the idle ones are these less the running).
    pub threads: usize,
}

impl Live {
    /// The line (from 1) of byte `at` of the main text.
    pub fn line_of(&self, at: u64) -> usize {
        self.lines
            .get_or_init(|| {
                std::iter::once(0)
                    .chain(
                        self.text
                            .bytes()
                            .enumerate()
                            .filter(|c| c.1 == b'\n')
                            .map(|c| c.0 + 1),
                    )
                    .collect()
            })
            .partition_point(|&b| b as u64 <= at)
    }
}

#[derive(Default)]
struct Phases {
    /// The phase running, and since when (none: between phases).
    current: Option<(String, Instant)>,
    done: Vec<(String, Duration)>,
}

impl Status {
    /// The build's progress records: listened to by the viewer and the
    /// language server, told the fetches by the host's files.
    pub fn meter(&self) -> &Arc<crate::progress::Meter> {
        &self.meter
    }

    /// Phase `phase` from now on (empty: none); the last one ends.
    pub fn set(&self, phase: impl Into<String>) {
        let phase = phase.into();
        let mut p = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((name, t)) = p.current.take() {
            p.done.push((name, t.elapsed()));
        }
        if !phase.is_empty() {
            p.current = Some((phase, Instant::now()));
        }
    }

    /// The phase running named `phase` from now on, its time kept.
    pub fn relabel(&self, phase: impl Into<String>) {
        let mut p = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((name, _)) = &mut p.current {
            *name = phase.into();
        }
    }

    pub fn phase(&self) -> String {
        self.now
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current
            .as_ref()
            .map(|c| c.0.clone())
            .unwrap_or_default()
    }

    /// The phases ended, each with its time, and the one running with its
    /// time so far (last).
    pub fn phases(&self) -> (Vec<(String, Duration)>, Option<(String, Duration)>) {
        let p = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        (
            p.done.clone(),
            p.current.as_ref().map(|(n, t)| (n.clone(), t.elapsed())),
        )
    }

    /// The engine's progress from now on (none: the engine is not running).
    pub fn set_live(&self, l: Option<Live>) {
        *self.live.lock().unwrap_or_else(PoisonError::into_inner) = l;
    }

    pub fn live(&self) -> Option<Live> {
        self.live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The phases ended so far, forgotten.
    pub fn take(&self) -> Vec<(String, Duration)> {
        std::mem::take(&mut self.now.lock().unwrap_or_else(PoisonError::into_inner).done)
    }
}

/// What to build, and how.
#[derive(Clone, Debug)]
#[allow(dead_code, reason = "etex: the engine has no such option yet")]
pub struct Job {
    /// The format's engine (with `ini`, only its paths: kpathsea's
    /// program name).
    pub engine: Engine,
    /// `-ini`: the file is the whole job, no format.
    pub ini: bool,
    /// With `ini`: e-TeX's extended mode (`-etex`, or `*` before the name).
    pub etex: bool,
    /// The main file as the command line names it (the terminal's line).
    pub file: String,
    /// Where it is.
    pub path: PathBuf,
    pub jobname: String,
    /// Where the outputs go (`.`: here).
    pub out_dir: PathBuf,
    /// The engine's threads (none: `PHITEX_THREADS`, else one).
    pub threads: Option<usize>,
    /// `--spec`: when the engine runs steps ahead of their inputs (none:
    /// its default).
    pub spec: Option<String>,
    /// Long pieces' readers wait for them on learned fields
    /// ([`phitex_tex::Options::wait_fields`]; on unless `--no-wait-long`).
    pub wait_long: bool,
    /// The document nodes' records ([`phitex_tex::Options::noderec`])
    /// read and stored (`--node-records`; off by default: amsldoc's cold
    /// build was 20% slower at `-j 8` and `-j 24` with them, and they
    /// gave the engine no prediction it reads).
    pub node_records: bool,
    /// `-synctex`.
    pub synctex: bool,
    /// Whether the build keeps the pages' glyph origins (the viewer's
    /// `origins`; on with `synctex` too).
    pub origins: bool,
    /// `-recorder`: `JOB.fls`.
    pub recorder: bool,
    /// `-shell-escape`: `\write18` runs its commands.
    pub shell_escape: bool,
    /// The job's clock (`SOURCE_DATE_EPOCH`, else now), in seconds whose UTC
    /// fields are its date and time: `\time`, `\year` and the PDF's date.
    pub pdf_date: i64,
    /// Its zone ([`phitex_tex::Options::epoch_zone`]).
    pub pdf_zone: i32,
    /// The zone of files' dates ([`phitex_tex::Options::file_zone`]).
    pub file_zone: Option<fn(i64) -> i32>,
    /// The files the job reads back (`.aux`, `.toc`) to their fixpoint, as
    /// `latexmk` runs LaTeX until they settle; else one run.
    pub fixpoint: bool,
    /// The cache's size limit (`cache-limit`).
    pub cache_limit: Option<u64>,
    /// An edit's diagnostics at their places (a viewer's, `--diagnostics`);
    /// else an edit reports the engine's own, at no place, only.
    pub edit_diagnostics: bool,
    /// The search paths set over the host's (a `.latexmkrc`'s
    /// `$ENV{TEXINPUTS}`, `BIBINPUTS`, `BSTINPUTS`, [`crate::latexmkrc`]):
    /// each variable's value in kpathsea's syntax, its relative elements
    /// absolute. Empty: the host's own.
    pub inputs: Vec<(String, String)>,
}

/// One run of a build.
#[derive(Clone, Debug, Default)]
pub struct RunInfo {
    pub wall: Duration,
    /// The texts of the main file the build took while it ran.
    pub absorbed: usize,
    /// Why it ran: `cold` or `edit`.
    pub why: String,
    /// Nodes reduced (not kept from the last build).
    pub commands_run: u64,
    /// The loop-back rounds (latexmk's runs of LaTeX).
    pub rounds: u64,
    /// Nodes the build has after it (those not run were kept).
    pub live: usize,
    /// The engine's threads, and its work summed over them (none: no
    /// clock, wasm): busy / wall is how parallel the run was.
    pub threads: usize,
    pub busy: Duration,
    pub engine_wall: Duration,
    /// Runs in all (a node run again counts again), and of the busy time
    /// the runs thrown away (not their node's last).
    pub runs: u64,
    pub wasted: Duration,
    /// The longest chain of nodes each waiting on the last (none: not
    /// known): nodes run / it is the most parallel the run could be.
    pub critical_path: Option<usize>,
    /// The most nodes running at once.
    pub peak_running: usize,
    /// The batches of jobs the engine ran, those run on the calling thread
    /// (one job, or one thread), and the largest.
    pub batches: u64,
    pub batches_inline: u64,
    pub max_batch: usize,
    /// The steps run ahead of their inputs, those confirmed, those run
    /// again, the runs out of fuel; the most steps ready at once.
    pub speculations: u64,
    pub confirmations: u64,
    pub mispredictions: u64,
    pub fuel_outs: u64,
    pub max_ready: usize,
    /// The parser's hints: nodes bounded, nodes that may define anything,
    /// hints whose assumptions failed, definitions outside a bound, the
    /// stops and pending waits.
    pub hints: [u64; 6],
    /// Memory after the build: resident set (kB; 0: not known), the value
    /// store's payload (bytes), the collections made.
    pub rss_kb: u64,
    pub values_bytes: u64,
    pub collections: u64,
}

impl RunInfo {
    /// How parallel the run was: `4 threads · 1.6× parallel (at most
    /// 2.1×)`, the engine's work over its wall time, and its nodes over
    /// its longest chain (none: one thread, or no clock).
    /// The engine's work over its wall time (none: one thread, no clock).
    pub fn speedup(&self) -> Option<f64> {
        (self.threads >= 2 && !self.engine_wall.is_zero())
            .then(|| self.busy.as_secs_f64() / self.engine_wall.as_secs_f64())
    }

    #[allow(clippy::cast_precision_loss)]
    pub fn parallel(&self) -> Option<String> {
        if self.threads < 2 || self.engine_wall.is_zero() {
            return None;
        }
        let p = self.busy.as_secs_f64() / self.engine_wall.as_secs_f64();
        let mut s = format!("{} threads · {p:.1}× parallel", self.threads);
        // (the chain is the whole document's: on an edit that ran fewer
        // nodes than it, the bound says nothing)
        if let Some(c) = self
            .critical_path
            .filter(|&c| c > 0 && self.commands_run >= c as u64)
        {
            let _ = std::fmt::Write::write_fmt(
                &mut s,
                format_args!(" (at most {:.1}×)", self.commands_run as f64 / c as f64),
            );
        }
        Some(s)
    }
}

/// What one build made.
#[derive(Clone, Debug, Default)]
pub struct Output {
    /// The PDF (pdfTeX), else empty (the engine's bytes, shared).
    pub pdf: Arc<Vec<u8>>,
    /// The DVI (TeX, e-TeX), else empty.
    pub dvi: Arc<Vec<u8>>,
    pub pages: usize,
    /// The pages (from 1) that differ from the last build's.
    pub pages_changed: Vec<usize>,
    /// Each page's hash, first first.
    pub page_hashes: Vec<u64>,
    pub errors: Vec<String>,
    /// TeX's history is `error_message_issued`: an error, or a `\\show`
    /// of any kind, which is one without a line of its own (§1293).
    pub history_error: bool,
    /// The terminal's and the log's text.
    pub log: String,
    /// The files TeX wrote.
    pub writes: Vec<(String, String)>,
    /// The files `\write18`'s commands made (`None`: removed), as
    /// pdflatex leaves them in its directory.
    pub shell_files: Vec<(String, Option<Vec<u8>>)>,
    /// The PDF file's layout, where the session writes update sections
    /// ([`Session::updates`]; `pdf` is then empty).
    pub layout: Option<phitex_pdf::Layout>,
    /// No page, and a PDF file of no bytes all the same: pdfTeX opened
    /// it at read time (hyperref's open action, an `\immediate\pdfobj`,
    /// `\pdfximage`) and never flushed its header
    /// ([`phitex_tex::Build::empty_pdf`]).
    pub empty_pdf: bool,
}

/// What a build made.
pub struct Report {
    pub out: Output,
    /// The first line (from 1) of the main text that differs from the
    /// last build's (none: cold, or the main text unchanged).
    pub edit_line: Option<usize>,
    pub runs: Vec<RunInfo>,
    /// The engine's warnings at no place, said for a reader
    /// ([`crate::failure::warning`]): the page layout not settled.
    pub warnings: Vec<String>,
    pub notes: Vec<String>,
    pub wall: Duration,
    /// The files the document reads back still changed at latexmk's
    /// maximum runs ([`phitex_tex::Build::no_fixpoint`]): the output is
    /// the last run's, and no state for an edit to go on from.
    pub unsettled: bool,
    /// The engine's own account of why it stopped (its state dumped: for
    /// `-v` and a bug report, not the error shown).
    pub internal: Option<String>,
    /// The errors and warnings at their places, by file then byte.
    pub diagnostics: Vec<phitex_tex::Diagnostic>,
    /// The format could not be had (its ini file not found): the one
    /// error says why.
    pub format_failed: bool,
    /// The engine's build and how many evaluations it settled
    /// ([`phitex_tex::Build::settled_key`]): two reports with the same
    /// key are of the same evaluation (`r` with nothing changed), their
    /// diagnostics the same. None: a failed build.
    pub settled: Option<(u64, u64)>,
    /// An edit's diagnostics at their places are made after the build,
    /// when the editing pauses ([`Session::diagnostics_now`]): the build
    /// reports the engine's own at no place and its errors (TeX's at
    /// their places, `diagnostics`) at once, its warnings then.
    pub diagnostics_pending: bool,
}

/// Whether `e`, one of a build's errors ([`Output::errors`]), is a line of
/// TeX's transcript (`! ...`, pdfTeX's fatal `pdftex_fail`, `!pdfTeX
/// error: ...`, or XeTeX's driver's, `xdvipdfmx:fatal: ...`), not the
/// engine's own failure.
#[must_use]
pub fn transcript_error(e: &str) -> bool {
    e.starts_with("! ") || e.starts_with("!pdfTeX error: ") || e.starts_with("xdvipdfmx:fatal: ")
}

/// An engine's stop said in a sentence: what gave out, without its dump
/// (`RunawayCreation { node: …, depth: 4097, … }` as "it nested deeper than
/// its limit (4097 levels)").
pub fn engine_stop(e: &str) -> String {
    let num = |key: &str| {
        e.split(key).nth(1).and_then(|r| {
            let d: String = r
                .trim_start()
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            (!d.is_empty()).then_some(d)
        })
    };
    let what = if e.contains("RunawayCreation") {
        format!(
            "it nested deeper than its limit ({} levels)",
            num("depth:").unwrap_or_else(|| "4096".to_owned())
        )
    } else if e.contains("Deadline") {
        "it ran past its time limit".to_owned()
    } else {
        // (the first clause, before any dump)
        let first = e.lines().next().unwrap_or(e);
        let cut = first
            .find([':', '[', '{', '('])
            .map_or(first, |k| &first[..k]);
        cut.trim().to_owned()
    };
    format!(
        "PhiTeX's engine stopped: {what}. This is a bug in PhiTeX, not in the document (-v shows the engine's details)"
    )
}

impl Report {
    /// The output file's extension and bytes (none: no pages).
    pub fn main_output(&self) -> Option<(&'static str, &[u8])> {
        if !self.out.pdf.is_empty() {
            Some(("pdf", self.out.pdf.as_slice()))
        } else if !self.out.dvi.is_empty() {
            Some(("dvi", self.out.dvi.as_slice()))
        } else if self.out.empty_pdf {
            Some(("pdf", &[]))
        } else {
            None
        }
    }

    /// The pages shipped.
    pub fn pages(&self) -> usize {
        self.out.pages
    }

    /// The engine's own diagnostics (an undeclared definition, a hint's
    /// regime violated): counted apart from TeX's errors, never part of
    /// the history or the exit status.
    pub fn engine_diagnostics(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == phitex_tex::Severity::Diagnostic)
            .count()
    }

    /// TeX's history: 0 spotless, 1 warnings, 2 errors.
    pub fn history(&self) -> i32 {
        if !self.out.errors.is_empty() || self.out.history_error {
            2
        } else if self.warned() {
            1
        } else {
            0
        }
    }

    fn warned(&self) -> bool {
        !crate::warnings::summarize(&self.log_text()).is_empty()
    }

    /// The document job's transcript.
    pub fn log_text(&self) -> String {
        self.out.log.clone()
    }
}

/// A build's answers to the viewer's reads, taken apart from the session
/// ([`Session::reads`]): made on a thread of their own, never on the
/// one that builds. The default: no build, nothing to answer with.
#[derive(Default)]
pub struct Reads {
    origins: Option<Arc<phitex_tex::OriginsCapture>>,
    aux: String,
    /// The build's table of contents' entries, as its `.aux` files hold
    /// them ([`crate::toc::from_aux`]; empty: none).
    toc: String,
}

impl Reads {
    /// [`Session::page_origins_until`]'s answer, made from the build
    /// this was taken of.
    #[must_use]
    pub fn page_origins(&self, k: usize) -> (Vec<String>, Option<Arc<phitex_tex::PageOrigins>>) {
        match &self.origins {
            Some(c) => {
                let page = c.page(k);
                (c.files(), page)
            }
            None => (Vec::new(), None),
        }
    }

    /// The build's `.aux` text (empty: none).
    #[must_use]
    pub fn aux(&self) -> &str {
        &self.aux
    }

    /// Whether the build this was taken of kept its pages' glyph origins.
    #[must_use]
    pub fn has_origins(&self) -> bool {
        self.origins.is_some()
    }

    /// [`Session::pages_of_source`] of the build this was taken of.
    #[must_use]
    pub fn pages_of_source(&self, file: &str, at: usize) -> Vec<usize> {
        self.origins
            .as_ref()
            .map(|c| c.pages_of_source(file, u32::try_from(at).unwrap_or(u32::MAX)))
            .unwrap_or_default()
    }

    /// [`Session::cite_labels`] of the build this was taken of.
    #[must_use]
    pub fn cite_labels(&self) -> (HashMap<String, String>, HashMap<String, String>) {
        (
            crate::cites::bibcites(&self.aux),
            crate::cites::bibnumbers(&self.aux),
        )
    }

    /// [`Session::outline`] of the build this was taken of.
    #[must_use]
    pub fn outline(&self, pages: usize) -> serde_json::Value {
        outline_of(
            &self.toc,
            self.origins.as_ref().map(|c| c.snapshot()),
            pages,
        )
    }
}

/// The outline of the table of contents' entries `toc`
/// ([`crate::toc::outline`]): placed on
/// the pages of `snap` where the build kept their origins.
fn outline_of(
    toc: &str,
    snap: Option<phitex_tex::OriginsSnapshot>,
    pages: usize,
) -> serde_json::Value {
    if toc.is_empty() {
        return serde_json::Value::Array(Vec::new());
    }
    crate::toc::outline(toc, &snap.unwrap_or_default(), pages)
}

/// What the builds read ([`Session::watched`]).
#[derive(Clone, Debug, Default)]
pub struct Watched {
    /// The names asked for, as TeX gave them (`./` dropped).
    pub names: Vec<String>,
    /// Where those found were found.
    pub paths: Vec<PathBuf>,
    /// Whether a build is there (before one: nothing is known yet).
    pub built: bool,
}

/// What was written.
#[derive(Default)]
pub struct Written {
    /// The PDF or DVI file.
    pub main: Option<PathBuf>,
    /// Every file written, with its bytes' hash.
    pub files: Vec<(PathBuf, u64)>,
}

pub struct Session {
    pub job: Job,
    /// The main file's text, as TeX's characters (shared, not copied,
    /// on its way to the engine).
    text: Arc<str>,
    /// The document's state: none before the first build.
    build: Option<Build>,
    /// The main text the last build built.
    built_text: Option<Arc<str>>,
    /// The last build's pages' hashes.
    page_hashes: Vec<u64>,
    /// The machine: the files the build reads (the CLI's kpathsea), the
    /// services it calls.
    host: Arc<dyn Host>,
    /// The format the running build is making (its name), none: it took
    /// one ([`Session::format_unpublished`]).
    making_format: Arc<Mutex<Option<String>>>,
    /// The bytes kept between sessions (none: nothing kept).
    store: Option<Records>,
    /// Where the outputs go.
    sink: Arc<dyn Sink>,
    builds: usize,
    /// The written keys, the package records (each load's bytes' hash,
    /// by its key), the written files' names and the document nodes'
    /// records last stored in the cache ([`Session::store_wkeys`],
    /// [`Session::store_pkgrec`], [`Session::store_wnames`],
    /// [`Session::store_noderec`]).
    #[allow(clippy::type_complexity)]
    stored: Mutex<(
        Option<Vec<u8>>,
        std::collections::HashMap<String, u64>,
        Option<Vec<u8>>,
        Option<Vec<u8>>,
    )>,
    /// What the tools made, as last stored in the cache
    /// ([`Session::store_made`]).
    made_stored: Mutex<Option<(u64, Vec<u8>)>>,
    /// What the written keys and names last stored were made from
    /// ([`Build::wkeys_source`]): the same, nothing to make or store.
    wkeys_from: Mutex<Option<u64>>,
    /// What the session does now, for a spinner.
    status: Arc<Status>,
    /// Unsaved editor buffers, by file name (`None`: as on disk again),
    /// which the finder reads first.
    buffers: Arc<Mutex<Vec<(String, Option<String>)>>>,
    /// The files other than the main one changed since the last build.
    changed: Vec<String>,
    /// Every name the builds since the last cold one asked the finder
    /// for, in any evaluation, whether it was found the last time
    /// ([`Build::reads`] is the last evaluation's only), and the file
    /// the host found for it, looked up once, when the name came (or
    /// when it was first found): an edit compares names, not lookups.
    /// With each file found, whether it is the project's, not the
    /// distribution's ([`Session::watched`]), told once, when found.
    inputs: Vec<(String, bool, Option<PathBuf>, bool)>,
    /// The host's key of each file the finder read from disk
    /// ([`Host::stamp`]), taken before the read: the bytes the build holds
    /// are at most that new. Empty: read twice under two keys (changed
    /// while a build read it), unknown.
    stamps: Arc<Mutex<HashMap<PathBuf, Vec<u8>>>>,
    /// Where the finder found each name a clean build asked for: its inputs
    /// are listed from it, not each searched for again when the build ends.
    located: Arc<Mutex<HashMap<String, PathBuf>>>,
    /// The paths whose key in [`Session::stamps`] is the one the job
    /// wrote the file with ([`Session::write_outputs`]): a name not found
    /// then and found now at one of them is the build's own file, read
    /// back, not a file that came. Any other key kept for the path (a
    /// read of it, under another name or before it went) says nothing of
    /// what the build holds for a name it did not find.
    wrote: Mutex<HashSet<PathBuf>>,
    /// Every search the tools made since the last clean build (BibTeX's
    /// `.bib` and `.bst`, makeindex's `.ist`, ...: [`Session::tool_finder`]):
    /// the search, the name asked for, and the file it found (none: none),
    /// whose key is among [`Session::stamps`]. A Rebuild or `r` checks them
    /// as TeX's own reads ([`Session::reread_all`]): unchecked, a `.bib`
    /// changed outside the editor was never read again.
    tool_reads: ToolReads,
    /// [`Session::inputs`] by name, and by the names a change of each
    /// comes as.
    inputs_by: InputIndex,
    /// The evaluation the last report was made of
    /// ([`Build::settled_key`]): the records made of it stored then.
    reported: Option<(u64, u64)>,
    /// Whether the package loads' and the document nodes' records
    /// changed since last stored ([`Session::flush_records`], called when
    /// a build settles: a no-op unless a load changed them).
    records_dirty: bool,
    /// The texts sent to the build while it runs, by version.
    absorb: Absorb,
    /// When the change came that the last build took last while it ran.
    absorbed_at: Option<Instant>,
    /// A watch's session: no log laid out after a build (`--log`: with
    /// the exact file when idle, [`Session::write_log`]).
    pub watching: bool,
    /// The host builds once and ends ([`phitex_tex::Options::one_build`]).
    pub one_build: bool,
    /// The build gives its PDF as the link's layout, written live
    /// (XeTeX's pages that changed written again after the base's, not
    /// folded again), for a viewer that keeps it as update sections in
    /// memory ([`crate::watch::ViewFile`]) where the sink writes none (a
    /// watch writing no files); the exact file is made when idle.
    pub view_layout: bool,
    /// `JOB.synctex.gz`'s members made last (`-synctex`).
    synctex: Mutex<crate::synctex::Writer>,
    /// A watch's `JOB.synctex.gz` left for idle ([`Session::write_synctex`]):
    /// never on the typing path, an edit before it drops it (the next
    /// build's is written instead).
    synctex_due: std::sync::atomic::AtomicBool,
    /// The main text's lines counted by block ([`LineMarks`]).
    lines: LineMarks,
    /// `PHITEX_GRAPH_CHECK=1` (docs/spec-persisted-graph.md, step 2): the
    /// build saved after each evaluation and loaded into a twin in this
    /// process ([`Build::save`], [`Build::load`]), which must run nothing
    /// with nothing changed and the next change as the build runs it.
    graph_check: Option<GraphCheck>,
    /// Whether the session keeps its graph between sessions
    /// ([`crate::graph`]: `PHITEX_GRAPH=1`, [`Session::keep_graphs`]).
    graph_on: bool,
    /// The session's first build may take the graph the document's last
    /// session saved: until it ran.
    graph_first: bool,
    /// What became of that graph (loaded, or why not), and of the last
    /// save: a line each, for `-v`.
    graph_notes: Mutex<Vec<String>>,
    /// The last run ended at a quiet point (no evaluation failure): its
    /// graph may be saved.
    graph_quiet: bool,
    /// The last build did not settle ([`Report::unsettled`]).
    unsettled: bool,
    /// The next build is made from nothing ([`Session::build_from_nothing`]).
    from_nothing: bool,
    /// What the builds read outside the environment (XeTeX's fonts, its
    /// PDF's files), where graphs are kept ([`crate::graph::Outside`]).
    outside: Option<crate::graph::Outside>,
    /// The computer's fonts as the build's XeTeX has them (none: the host
    /// gives none apart), and their key when a build looked a name up in
    /// them ([`crate::graph::KeyedSystem`]).
    system_fonts: Option<Arc<dyn phitex_tex::SystemFonts>>,
    system_key: crate::graph::SystemKey,
    /// The cold build's wall (ms): a loaded build's stuck bound.
    cold_ms: u64,
    /// The build is the graph loaded and nothing moved since: no save
    /// (the file stays, spec §6).
    graph_same: bool,
    /// The graph's keys, as the session's first build had them
    /// ([`Session::graph_key`]): a save after this process said it is
    /// done keys the build as it was made, whatever the files' places are
    /// by then.
    graph_key: std::sync::OnceLock<crate::graph::Key>,
    /// The build runs with no page streamed ([`Session::build_unstreamed`]).
    unstreamed: bool,
}

/// A save of the persisted graph under way ([`Session::graph_save_start`]),
/// made a slice at a time ([`Session::graph_save_more`]): the build's
/// bytes, then the file's. Dropped before its end, nothing is stored.
pub struct GraphSave {
    build: phitex_tex::Save,
    /// The file begun, and the build's bytes it is made of.
    file: Option<(crate::graph::Encoding, Vec<u8>)>,
    /// The slices' time, summed; the build's encoding's (ms).
    work: std::time::Duration,
    enc_ms: f64,
    client_ms: f64,
    engine_ms: f64,
    slices: usize,
}

/// A clean build's options and format ([`Session::prepare_cold`]).
struct ColdPrep {
    opts: Options,
    prelude: Option<String>,
    /// The format's key as the store holds it (none: not stored).
    cached_key: Option<[u8; 32]>,
    progress: Arc<phitex_tex::Progress>,
}

/// `n` bytes in MB, for a note.
#[allow(clippy::cast_precision_loss, reason = "a size shown")]
fn mb(n: usize) -> f64 {
    n as f64 / 1e6
}

/// [`Session::graph_check`]: the options and format the cold build had,
/// the twin loaded from the build's last save, and its sender of texts.
struct GraphCheck {
    opts: Options,
    prelude: Option<String>,
    twin: Option<(Build, phitex_tex::EditSender)>,
    /// Checks made, and those that found a difference.
    checks: usize,
    differ: usize,
}

/// The lines before each block of [`LineMarks::BLOCK`] bytes of the
/// last text counted, those of the blocks an edit left as they were
/// kept: an edit's first changed line counted from its block's start,
/// not from the text's.
#[derive(Default)]
struct LineMarks {
    /// The lines before block `k`'s start, for the first blocks.
    marks: Vec<usize>,
}

impl LineMarks {
    const BLOCK: usize = 1 << 20;

    /// The lines before byte `n` of `t`, whose bytes before `n` are the
    /// last text's (an edit's first change at `n`); the blocks from `n`
    /// on forgotten.
    fn before(&mut self, t: &str, n: usize) -> usize {
        let k = n / Self::BLOCK;
        while self.marks.len() <= k {
            let j = self.marks.len();
            let m = match j.checked_sub(1) {
                Some(i) => {
                    self.marks[i] + newlines(&t.as_bytes()[i * Self::BLOCK..j * Self::BLOCK])
                }
                None => 0,
            };
            self.marks.push(m);
        }
        self.marks.truncate(k + 1);
        self.marks[k] + newlines(&t.as_bytes()[k * Self::BLOCK..n])
    }
}

/// The main text sent to a running build from another thread: the build
/// takes the latest between its steps ([`phitex_tex::EditSender`]). Each
/// text sent is kept with when it came, until a result is for it or a
/// later one.
#[derive(Clone, Default)]
pub struct Absorb {
    tx: phitex_tex::EditSender,
    sent: Arc<Mutex<BTreeMap<u64, (Arc<str>, Instant)>>>,
}

impl Absorb {
    /// Sends the main text (TeX's characters): its version.
    pub fn send(&self, text: &str, came: Instant) -> u64 {
        self.send_shared(Arc::from(text), came)
    }

    /// [`Absorb::send`], the text shared.
    pub fn send_shared(&self, text: Arc<str>, came: Instant) -> u64 {
        self.send_edit(text, None, came)
    }

    /// [`Absorb::send_shared`] with what is known of the change
    /// ([`phitex_tex::Hint`]).
    pub fn send_edit(&self, text: Arc<str>, hint: Option<phitex_tex::Hint>, came: Instant) -> u64 {
        let mut m = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        let v = self.tx.send_edit(text.clone(), hint);
        m.insert(v, (text, came));
        v
    }

    /// Version `v`'s text and when it came, the earlier ones forgotten.
    fn take(&self, v: u64) -> Option<(Arc<str>, Instant)> {
        let mut m = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        let got = m.get(&v).cloned();
        m.retain(|&k, _| k > v);
        got
    }
}

/// The engine's threads: `-j N`, else `PHITEX_THREADS`, else 1 (1.0 runs
/// on one thread unless asked: the user's decision of 2026-11-07, the
/// multi-thread speed reds known). The session passes it to the engine
/// resolved, so the engine's own default (every CPU) is not used.
pub fn threads(given: Option<usize>) -> usize {
    given
        .filter(|&n| n > 0)
        .or_else(|| {
            std::env::var("PHITEX_THREADS")
                .ok()?
                .parse()
                .ok()
                .filter(|&n| n > 0)
        })
        .unwrap_or(1)
}

impl Session {
    /// A session for `job`, its main file's text `text` (TeX's
    /// characters), on `host`, keeping what it keeps in `store`, writing
    /// to `sink`.
    pub fn new(
        job: Job,
        text: Arc<str>,
        host: Arc<dyn Host>,
        store: Option<Arc<dyn Store>>,
        sink: Arc<dyn Sink>,
        status: Arc<Status>,
    ) -> Session {
        Session {
            job,
            text,
            build: None,
            built_text: None,
            page_hashes: Vec::new(),
            host,
            making_format: Arc::default(),
            store: store.map(Records::new),
            sink,
            builds: 0,
            stored: Mutex::new((None, std::collections::HashMap::new(), None, None)),
            made_stored: Mutex::new(None),
            wkeys_from: Mutex::new(None),
            status,
            buffers: Arc::default(),
            changed: Vec::new(),
            inputs: Vec::new(),
            reported: None,
            inputs_by: InputIndex::default(),
            stamps: Arc::default(),
            located: Arc::default(),
            wrote: Mutex::default(),
            tool_reads: Arc::default(),
            records_dirty: false,
            absorb: Absorb::default(),
            absorbed_at: None,
            watching: false,
            one_build: false,
            view_layout: false,
            synctex: Mutex::default(),
            synctex_due: std::sync::atomic::AtomicBool::new(false),
            lines: LineMarks::default(),
            graph_check: None,
            graph_on: crate::graph::on(),
            graph_first: true,
            graph_notes: Mutex::default(),
            graph_quiet: false,
            unsettled: false,
            from_nothing: false,
            outside: crate::graph::on().then(Arc::default),
            system_fonts: None,
            system_key: Arc::default(),
            cold_ms: 0,
            graph_same: false,
            graph_key: std::sync::OnceLock::new(),
            unstreamed: false,
        }
    }

    /// Its records read and written under stamp `stamp`
    /// ([`Records::stamped`]: another engine's, in tests).
    #[cfg(test)]
    pub(crate) fn stamp_records(&mut self, stamp: u64) {
        if let Some(r) = &mut self.store {
            *r = r.restamped(stamp);
        }
    }

    /// Waits until the pages' files the last build asked are made (they
    /// are made beside its evaluations, which do not wait for them:
    /// `phitex_tex::Progress::wait_streamed`).
    pub fn wait_streamed(&self) {
        if let Some(b) = &self.build {
            b.progress().wait_streamed();
        }
    }

    /// The last build's runs by operation (its engine's
    /// `Stats::runs_by_op`): what an edit ran again.
    pub fn runs_by_op(&self) -> Vec<(&'static str, u64)> {
        self.build
            .as_ref()
            .map(|b| b.stats.runs_by_op.clone())
            .unwrap_or_default()
    }

    /// The document's nodes the last build or edit made to run again
    /// (`phitex_tex::Stats::reruns`, but those whose run stood on its last
    /// reads), once each: each one's operation and its text (the slice of
    /// the main text or of a file it is). A check of which paragraphs an
    /// edit ran again; the nodes it made new are not among them.
    pub fn reran_texts(&self) -> Vec<(&'static str, String, String)> {
        let Some(b) = &self.build else {
            return Vec::new();
        };
        let spans: HashMap<u64, (Option<Arc<str>>, usize, usize)> = b
            .node_spans()
            .into_iter()
            .map(|(n, f, s, e)| (n, (f, s, e)))
            .collect();
        let stood: std::collections::HashSet<u64> = b.stats.stood.iter().copied().collect();
        let text = self.built_text.clone().unwrap_or_else(|| Arc::from(""));
        let mut seen = std::collections::HashSet::new();
        b.stats
            .reruns
            .iter()
            .filter(|r| !stood.contains(&r.0) && seen.insert(r.0))
            .map(|r| {
                let t = spans.get(&r.0).and_then(|(f, s, e)| {
                    f.as_deref().unwrap_or(&text).get(*s..*e).map(str::to_owned)
                });
                (r.1, t.unwrap_or_default(), r.2.clone())
            })
            .collect()
    }

    /// `PHITEX_GRAPH_CHECK` (docs/spec-persisted-graph.md, step 2): the
    /// twin loaded from the last save given the change the build was given
    /// (`staged`, `text` with its `hint`), its runs and outputs compared
    /// with the build's; then the build saved, a new twin loaded of it, and
    /// evaluated with nothing changed: no node run, the same outputs. One
    /// line each on stderr, `graph-check:`.
    fn graph_check(
        &mut self,
        staged: &[(String, Option<Vec<u8>>)],
        text: &Arc<str>,
        hint: Option<phitex_tex::Hint>,
        cold: bool,
    ) {
        let Some(b) = &self.build else {
            self.graph_check = None;
            return;
        };
        let Some(gc) = &mut self.graph_check else {
            return;
        };
        let same_out = |a: &Build, t: &Build| -> (bool, bool, bool) {
            let (pa, la) = a.output_shared();
            let (pt, lt) = t.output_shared();
            (pa == pt, la == lt, *a.files_shared() == *t.files_shared())
        };
        if let (false, Some((t, tx))) = (cold, gc.twin.as_mut()) {
            let t0 = Instant::now();
            for (name, now) in staged {
                t.stage_file(name, now.as_deref());
            }
            tx.send_edit(text.clone(), hint);
            t.absorb_pending();
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            let (pdf, log, files) = same_out(b, t);
            let (na, nt) = (b.stats.nodes_run, t.stats.nodes_run);
            let (ra, rt) = (b.stats.runs, t.stats.runs);
            let ops = b.stats.runs_by_op == t.stats.runs_by_op;
            // (the runs are compared at one thread: at more, two
            // evaluations of one change run ahead of their inputs as their
            // schedules have it, and their counts differ by those runs)
            let one = gc.opts.threads.is_none_or(|n| n <= 1);
            let ok = pdf && log && files && (!one || na == nt && ra == rt && ops);
            gc.checks += 1;
            gc.differ += usize::from(!ok);
            eprintln!(
                "graph-check: edit {}: {}; nodes run {na} / loaded {nt}, runs {ra} / {rt}, runs by op {}, pdf {}, log {}, files {} ({ms:.1} ms)",
                gc.checks,
                if ok { "same" } else { "DIFFER" },
                match (ops, one) {
                    (true, _) => "same",
                    (false, true) => "differ",
                    (false, false) => "differ (more threads: not compared)",
                },
                if pdf { "same" } else { "DIFFER" },
                if log { "same" } else { "DIFFER" },
                if files { "same" } else { "DIFFER" },
            );
            if !ops {
                eprintln!(
                    "graph-check:   runs by op {:?} / loaded {:?}",
                    b.stats.runs_by_op, t.stats.runs_by_op
                );
            }
        }
        gc.twin = None;
        let t0 = Instant::now();
        let bytes = b.save();
        let save_ms = t0.elapsed().as_secs_f64() * 1e3;
        let opts = Options {
            edits: Some(phitex_tex::EditSender::default()),
            progress: None,
            on_page_settled: None,
            ..gc.opts.clone()
        };
        let t1 = Instant::now();
        match Build::load(opts, gc.prelude.as_deref(), &bytes) {
            Err(e) => {
                gc.checks += 1;
                gc.differ += 1;
                eprintln!("graph-check: load refused: {e}");
                if let Some(p) = std::env::var_os("PHITEX_GRAPH_DUMP") {
                    let _ = std::fs::write(p, &bytes);
                }
            }
            Ok((mut t, st)) => {
                let load_ms = t1.elapsed().as_secs_f64() * 1e3;
                let t2 = Instant::now();
                let runs = t.evaluate_unchanged();
                let eval_ms = t2.elapsed().as_secs_f64() * 1e3;
                let (pdf, log, files) = same_out(b, &t);
                let ok = runs == 0 && pdf && log && files;
                gc.checks += 1;
                gc.differ += usize::from(!ok);
                eprintln!(
                    "graph-check: load: {}; save {save_ms:.1} ms {} bytes (engine {}, client {}); load {load_ms:.1} ms [import {:.1}, client {:.1} (analyses {:.1})] values {} nodes {} records {} reads {}{}; unchanged: {runs} nodes run ({eval_ms:.1} ms), pdf {}, log {}, files {}",
                    if ok { "same" } else { "DIFFER" },
                    st.bytes,
                    st.engine_bytes,
                    st.client_bytes,
                    st.import_ms,
                    st.client_ms,
                    st.analysis_ms,
                    st.values,
                    st.nodes,
                    st.records,
                    st.reads,
                    st.verified
                        .map(|(r, f)| format!(", verified {r} reads, {f} failed"))
                        .unwrap_or_default(),
                    if pdf { "same" } else { "DIFFER" },
                    if log { "same" } else { "DIFFER" },
                    if files { "same" } else { "DIFFER" },
                );
                // (the twin the next change goes to: another load of the
                // same bytes, untouched by the evaluation above)
                drop(t);
                let tx = phitex_tex::EditSender::default();
                let opts = Options {
                    edits: Some(tx.clone()),
                    progress: None,
                    on_page_settled: None,
                    ..gc.opts.clone()
                };
                match Build::load(opts, gc.prelude.as_deref(), &bytes) {
                    Ok((t, _)) => gc.twin = Some((t, tx)),
                    Err(e) => {
                        gc.differ += 1;
                        eprintln!("graph-check: load refused: {e}");
                    }
                }
            }
        }
    }

    /// Whether the session keeps its graph between sessions (its default:
    /// `PHITEX_GRAPH=1`, docs/spec-persisted-graph.md step 3): its first
    /// build loads the graph a session of the document saved, and
    /// [`Session::save_graph`] saves its own. Set before the first build.
    /// With no store (no cache), none is kept.
    pub fn keep_graphs(&mut self, on: bool) {
        let on = on && self.store.is_some();
        self.graph_on = on;
        if !on {
            self.outside = None;
        } else if self.outside.is_none() {
            self.outside = Some(Arc::default());
        }
    }

    /// The first build made from the start: no persisted graph loaded
    /// (a clean rebuild asked, docs/spec-persisted-graph.md), every file
    /// read and every page typeset as a fresh session's with no graph
    /// saved. Its graph is saved as any build's.
    pub fn build_clean(&mut self) {
        self.graph_first = false;
    }

    /// A line about the persisted graph for `-v` ([`Session::graph_notes`]).
    fn note_graph(&self, l: String) {
        self.graph_notes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(l);
    }

    /// What became of the persisted graph since last asked: loaded, or why
    /// not; saved, or why not (`PHITEX_GRAPH=1`, docs/spec-persisted-graph.md).
    pub fn graph_notes(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .graph_notes
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// The persisted graph's keys (docs/spec-persisted-graph.md §3.1):
    /// the engine, the files' release, the document and its outputs' place,
    /// every option that changes what a build makes (not its threads), the
    /// process's variables of [`crate::graph::KEY_VARS`], and XeTeX's font
    /// index. Any one that differs, no load.
    fn graph_key(&self) -> &crate::graph::Key {
        self.graph_key.get_or_init(|| self.graph_key_now())
    }

    /// [`Session::graph_key`] as made now.
    fn graph_key_now(&self) -> crate::graph::Key {
        let j = &self.job;
        let canon = |p: &Path| self.host.canonical(p).to_string_lossy().into_owned();
        let mut k: crate::graph::Key = [
            ("engine", format!("{:016x}", phitex_tex::engine_id())),
            ("graph file", crate::graph::VERSION.to_string()),
            ("files", self.host.release()),
            ("program", j.engine.name.to_owned()),
            ("output", format!("{:?}", j.engine.output)),
            ("ini", format!("{} {}", j.ini, j.etex)),
            ("main", canon(&j.path)),
            ("jobname", j.jobname.clone()),
            ("output directory", canon(&j.out_dir)),
            ("speculation", format!("{:?}", j.spec)),
            ("wait long", j.wait_long.to_string()),
            ("node records", j.node_records.to_string()),
            ("synctex", j.synctex.to_string()),
            ("origins", j.origins.to_string()),
            ("shell escape", j.shell_escape.to_string()),
            ("fixpoint", j.fixpoint.to_string()),
            ("search paths", format!("{:?}", j.inputs)),
            (
                "layout",
                (self.sink.updates() || self.view_layout).to_string(),
            ),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_owned(), b))
        .collect();
        for v in crate::graph::KEY_VARS {
            k.push((
                format!("${v}"),
                std::env::var(v).unwrap_or_else(|_| "(unset)".to_owned()),
            ));
        }
        if j.engine.xetex() {
            let index = self
                .host
                .xetex()
                .and_then(|x| x.font_index)
                .map(|i| format!("{:016x}", crate::tex::words_hash(&i.to_bytes())));
            k.push(("font index".to_owned(), index.unwrap_or_default()));
        }
        k
    }

    /// XeTeX's fonts and its PDF's files, each lookup and read noted for
    /// the persisted graph ([`crate::graph::KeyedFonts`]), where graphs are
    /// kept; its native fonts loaded afresh for the session, so that each
    /// one it uses is read through them. The computer's fonts noted
    /// always ([`Session::system_fonts_moved`]).
    fn xetex_keyed(&mut self, mut x: phitex_tex::XeTeX) -> phitex_tex::XeTeX {
        self.system_fonts.clone_from(&x.system);
        self.system_key = Arc::default();
        x.system = x.system.map(|inner| {
            Arc::new(crate::graph::KeyedSystem {
                inner,
                key: self.system_key.clone(),
            }) as Arc<dyn phitex_tex::SystemFonts>
        });
        let Some(log) = &self.outside else {
            return x;
        };
        phitex_tex::XeTeX {
            fonts: x.fonts.map(|f| {
                Arc::new(crate::graph::KeyedFonts {
                    inner: f,
                    host: self.host.clone(),
                    log: log.clone(),
                }) as phitex_tex::FontFiles
            }),
            pdf: x.pdf.map(|p| phitex_tex::XdvPdf {
                files: crate::graph::keyed_dpx(p.files, self.host.clone(), log.clone()),
                ..p
            }),
            native: Arc::default(),
            ..x
        }
    }

    /// Whether a build looked a font up in the computer's and one was
    /// installed or removed since: the names it found there, or did not,
    /// may be others now.
    fn system_fonts_moved(&self) -> bool {
        let was = self
            .system_key
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        was.is_some_and(|k| self.system_fonts.as_ref().map(|s| s.key()) != Some(k))
    }

    /// The names the builds read whose file moved since its key was kept
    /// (docs/spec-persisted-graph.md §3.2): found now elsewhere or not at
    /// all, its stat key another, or not found then and found now (but
    /// where the job wrote it). [`Session::reread_all`]'s check, and each
    /// name found resolved again: a file the project now has shadows the
    /// distribution's. The session's table takes each one's place now:
    /// kept, the graph saved after the build that staged it had the old
    /// place, and every later load found the name moved again.
    fn graph_moved_inputs(&mut self) -> Vec<String> {
        let mut stamps = self.stamps.lock().unwrap_or_else(PoisonError::into_inner);
        let wrote = self.wrote.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out = Vec::new();
        let mut placed = Vec::new();
        for (i, (n, found, p, _)) in self.inputs.iter().enumerate() {
            if !found {
                self.host.look_again(n);
            }
            let now = self.host.relocate(n);
            let moved = match (found, p, &now) {
                (true, Some(p), Some(q)) if p == q => {
                    !matches!((stamps.get(p), self.host.stamp(p)), (Some(a), Some(b)) if !a.is_empty() && *a == b)
                }
                (false, _, None) => false,
                // (found now where the job wrote it, its key the one it
                // was written with: the build's own. Not a key a read of
                // that path left, under another name or before the file
                // went: a figure the saved build found, then did not, is
                // there again with the bytes it had, a file that came)
                (false, _, Some(q)) => {
                    !(wrote.contains(q)
                        && matches!((stamps.get(q), self.host.stamp(q)), (Some(a), Some(b)) if !a.is_empty() && *a == b))
                }
                _ => true,
            };
            if moved {
                out.push(plain_name(n));
                if now != *p {
                    placed.push((i, now));
                }
            }
        }
        drop(wrote);
        // (the key kept for the place a name moved from is no read the
        // build stands on now: it is read again where it is now, or not
        // at all. Kept, a later read of the file there under another key
        // was "read under two keys", read again at every load)
        for (i, _) in &placed {
            if let Some(p) = &self.inputs[*i].2 {
                stamps.remove(p);
            }
        }
        drop(stamps);
        for (i, now) in placed {
            let ours = now.as_ref().is_some_and(|q| !self.host.distribution(q));
            let e = &mut self.inputs[i];
            e.1 = now.is_some();
            if let Some(q) = &now {
                self.inputs_by.key(plain_name(&q.to_string_lossy()), i);
            }
            e.2 = now;
            e.3 = ours;
        }
        out
    }

    /// The graph the document's last session saved, made the session's
    /// build (docs/spec-persisted-graph.md §4.2, step 3), with the options
    /// and format of `p`: its keys checked, its build decoded whole, the
    /// session's tables of it; the files that moved since staged for the
    /// build, an edit's, and the environment's other answers asked again
    /// ([`Build::reask_environment`]). A line for `-v`.
    ///
    /// # Errors
    ///
    /// None saved, a key that differs, a font file read outside the
    /// environment that moved, the file refused (cut, a hash wrong, the
    /// build's bytes not decoding: the file is removed): the build is then
    /// a clean build.
    fn load_graph(&mut self, p: &ColdPrep) -> Result<String, String> {
        let t0 = Instant::now();
        let store = self.store.clone().ok_or("no cache")?;
        // (a save in flight, a process before this one's: waited for)
        let held = store.lock_graph(false);
        let bytes = store.graph();
        drop(held);
        let bytes = bytes.ok_or("none saved")?;
        let read_ms = t0.elapsed().as_secs_f64() * 1e3;
        let parts = crate::graph::decode(&bytes).inspect_err(|_| store.remove_graph())?;
        if let Some(k) = crate::graph::key_differs(&parts.key, self.graph_key()) {
            return Err(format!("its key `{k}` differs"));
        }
        if p.prelude.is_some() && p.cached_key != Some(parts.prelude) {
            return Err("the format differs".into());
        }
        let m = parts.manifest;
        let xe = p.opts.xetex.as_ref();
        let relink = crate::graph::outside_moved(
            &m.outside,
            &*self.host,
            xe.and_then(|x| x.fonts.as_ref()),
            xe.and_then(|x| x.pdf.as_ref()).map(|x| &x.files),
        )?;
        if let Some(was) = &m.system_fonts
            && xe.and_then(|x| x.system.as_ref()).map(|s| s.key()).as_ref() != Some(was)
        {
            return Err("the fonts installed on the computer changed".into());
        }
        let t1 = Instant::now();
        let opts = p.opts.clone();
        let (mut b, st) =
            match crate::panics::catch(|| Build::load(opts, p.prelude.as_deref(), parts.build)) {
                Ok(Ok(x)) => x,
                Ok(Err(e)) => {
                    store.remove_graph();
                    return Err(format!("refused: {e}"));
                }
                Err(e) => {
                    store.remove_graph();
                    return Err(format!("the load stopped: {e}"));
                }
            };
        if b.prelude_key() != parts.prelude {
            return Err("the format differs".into());
        }
        let load_ms = t1.elapsed().as_secs_f64() * 1e3;
        // (the session's tables: what the saved session read, with the
        // keys it read them under, and the text the build is for)
        self.inputs = m
            .inputs
            .into_iter()
            .map(|(n, f, p, o)| (n, f, p.map(PathBuf::from), o))
            .collect();
        self.inputs_by = InputIndex::default();
        for (i, (n, _, p, _)) in self.inputs.iter().enumerate() {
            self.inputs_by.add(n, p.as_deref(), i);
        }
        *self.stamps.lock().unwrap_or_else(PoisonError::into_inner) = m
            .stamps
            .into_iter()
            .map(|(p, k)| (PathBuf::from(p), k))
            .collect();
        *self.wrote.lock().unwrap_or_else(PoisonError::into_inner) =
            m.wrote.into_iter().map(PathBuf::from).collect();
        *self
            .system_key
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = m.system_fonts;
        if let Some(log) = &self.outside {
            // (what the saved session read outside, the build stands on it;
            // but the PDF writer's where its file is made again: it reads
            // them all again, noted afresh)
            let mut l = log.lock().unwrap_or_else(PoisonError::into_inner);
            let mut saved = m.outside;
            if relink {
                saved.writer_dropped();
            }
            l.finds.extend(saved.finds);
            l.reads.extend(saved.reads);
        }
        self.built_text = Some(Arc::from(m.text));
        self.lines = LineMarks::default();
        self.page_hashes = b.pages();
        self.cold_ms = m.cold_ms;
        if std::env::var_os("PHITEX_STUCK_SECS").is_none() {
            b.set_stuck_after(Some(
                (Duration::from_millis(m.cold_ms) * 5).max(Duration::from_secs(60)),
            ));
        }
        // (what moved since: the files, staged by the edit; the
        // environment's other answers)
        let t2 = Instant::now();
        let moved = self.graph_moved_inputs();
        let re = b.reask_environment();
        // (a file XeTeX's PDF writer read moved, a picture it embeds: its
        // file made again)
        if relink {
            b.relink();
        }
        let check_ms = t2.elapsed().as_secs_f64() * 1e3;
        self.changed.extend(moved.iter().cloned());
        self.graph_same = moved.is_empty() && re.moved.is_empty() && !relink;
        self.build = Some(b);
        // (the outputs the saved build wrote, the same: left as they are,
        // docs/spec-persisted-graph.md §4.2 item 6)
        self.sink.keep_same();
        Ok(format!(
            "graph: loaded {:.1} MB in {:.0} ms (read {read_ms:.0}, decoded {load_ms:.0}: import {:.0}, the client's {:.0} (the link's {:.0}, the analyses' {:.0}); checked {check_ms:.1}): {} files moved{}, {} answers asked again, {} moved{}{}",
            mb(bytes.len()),
            t0.elapsed().as_secs_f64() * 1e3,
            st.import_ms,
            st.client_ms,
            st.link_ms,
            st.analysis_ms,
            moved.len(),
            if moved.is_empty() {
                String::new()
            } else {
                format!(
                    " ({})",
                    moved.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
                )
            },
            re.asked,
            re.moved.len(),
            if re.moved.is_empty() {
                String::new()
            } else {
                format!(
                    " ({})",
                    re.moved
                        .iter()
                        .take(5)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
            if relink {
                "; a file the PDF writer read moved: the file made again"
            } else {
                ""
            },
        ))
    }

    /// A session for `job` (another job of the same document: its options
    /// the same but where its outputs go, Compare's marked-up document)
    /// that stands where this one stands: this session's build copied in
    /// this process ([`Build::save`], then [`Build::load`] with the new
    /// session's options, docs/spec-persisted-graph.md §12), with the
    /// tables of what it read (the files, their keys, the editor's
    /// buffers) and the text it built. Its first build is then an edit of
    /// that text and of those files: what it runs is what the watch would
    /// run for the same change, not a clean build. It keeps no graph of
    /// its own (the document's is this session's), and writes its outputs
    /// through `sink`, its records in `store`. A line for `-v`.
    ///
    /// # Errors
    ///
    /// No build yet, the last one ended in an evaluation failure (its
    /// graph not quiet), its format not found, or the copy refused: the
    /// new session's first build is then a clean build.
    pub fn fork(
        &self,
        job: Job,
        store: Option<Arc<dyn Store>>,
        sink: Arc<dyn Sink>,
        status: Arc<Status>,
    ) -> Result<(Session, String), String> {
        let t0 = Instant::now();
        let b = self.build.as_ref().ok_or("no build yet")?;
        if !self.graph_quiet {
            return Err("the document's last build did not end".into());
        }
        let text = self
            .built_text
            .clone()
            .ok_or("the document's build has no text")?;
        let mut s = Session::new(job, text.clone(), self.host.clone(), store, sink, status);
        s.graph_on = false;
        s.graph_first = false;
        s.outside = None;
        let bytes = b.save();
        let save_ms = t0.elapsed().as_secs_f64() * 1e3;
        let t1 = Instant::now();
        let p = s.prepare_cold(&text)?;
        let (nb, st) =
            match crate::panics::catch(|| Build::load(p.opts, p.prelude.as_deref(), &bytes)) {
                Ok(Ok(x)) => x,
                Ok(Err(e)) => return Err(format!("the copy refused: {e}")),
                Err(e) => return Err(format!("the copy stopped: {e}")),
            };
        if nb.prelude_key() != b.prelude_key() {
            return Err("the format differs".into());
        }
        let load_ms = t1.elapsed().as_secs_f64() * 1e3;
        s.inputs.clone_from(&self.inputs);
        for (i, (n, _, p, _)) in s.inputs.iter().enumerate() {
            s.inputs_by.add(n, p.as_deref(), i);
        }
        s.stamps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone_from(&self.stamps.lock().unwrap_or_else(PoisonError::into_inner));
        s.wrote
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone_from(&self.wrote.lock().unwrap_or_else(PoisonError::into_inner));
        s.tool_reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone_from(
                &self
                    .tool_reads
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            );
        s.buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone_from(&self.buffers.lock().unwrap_or_else(PoisonError::into_inner));
        s.built_text = Some(text);
        s.page_hashes = nb.pages();
        s.cold_ms = self.cold_ms;
        s.graph_quiet = true;
        if std::env::var_os("PHITEX_STUCK_SECS").is_none() {
            nb.set_stuck_after(Some(
                (Duration::from_millis(self.cold_ms) * 5).max(Duration::from_secs(60)),
            ));
        }
        s.build = Some(nb);
        let note = format!(
            "fork: {:.1} MB in {:.0} ms (saved {save_ms:.0}, loaded {load_ms:.0}: import {:.0}, the client's {:.0})",
            mb(bytes.len()),
            t0.elapsed().as_secs_f64() * 1e3,
            st.import_ms,
            st.client_ms,
        );
        Ok((s, note))
    }

    /// The build saved as the document's persisted graph
    /// (docs/spec-persisted-graph.md §7, step 3, `PHITEX_GRAPH=1`): after
    /// its outputs are written, at a quiet point (the last build ended
    /// with no evaluation failure). A line for `-v`; none: graphs are not
    /// kept, or there is no build.
    pub fn save_graph(&self) -> Option<String> {
        let _held = self.lock_graph();
        self.save_graph_locked()
    }

    /// About how many bytes the build's persisted graph takes encoded
    /// (none: no build): 64 bytes a value its store holds, over the 44-54
    /// measured (amsldoc, acm, Grail, para4000: docs/spec-persisted-graph.md
    /// §9). A host whose memory is fixed (the wasm core) asks for room for
    /// the save first.
    #[must_use]
    pub fn graph_bytes_guess(&self) -> Option<usize> {
        self.build
            .as_ref()
            .map(|b| b.values_held().saturating_mul(64))
    }

    /// The persisted graph's file held for a save, against other
    /// processes' loads ([`crate::host::Records::lock_graph`]): a save
    /// begun after this process said it is done is waited for by the
    /// next load.
    #[must_use]
    pub fn lock_graph(&self) -> Option<Box<dyn std::any::Any + Send>> {
        if !self.graph_on {
            return None;
        }
        self.store.as_ref()?.lock_graph(true)
    }

    /// [`Session::save_graph`], the file held already
    /// ([`Session::lock_graph`]).
    pub fn save_graph_locked(&self) -> Option<String> {
        self.save_graph_until(&|| false)
    }

    /// [`Session::save_graph_locked`], given up once `stop` says so (an
    /// edit came: [`Build::save_until`]): nothing stored then, and the line
    /// says so. A host that saves at idle, while the session takes edits
    /// (the wasm core), stops it for the next one.
    pub fn save_graph_until(&self, stop: &dyn Fn() -> bool) -> Option<String> {
        let mut s = match self.graph_save_start() {
            Ok(s) => s,
            Err(l) => return l,
        };
        if stop() {
            return Some(self.graph_save_given_up(s));
        }
        match self.graph_save_more(&mut s, stop) {
            Some(l) => Some(l),
            None => Some(self.graph_save_given_up(s)),
        }
    }

    /// A save of the persisted graph ([`Session::save_graph_until`]) to be
    /// made in slices ([`Session::graph_save_more`]), between which the
    /// host answers its requests (the wasm core without threads: a slice a
    /// step, the edit that comes meanwhile taken at the next). Nothing may
    /// build meanwhile: a host that builds drops the save
    /// ([`Session::graph_save_given_up`]). None to make: graphs not kept,
    /// no build (no line), or why not (a line, noted).
    pub fn graph_save_start(&self) -> Result<GraphSave, Option<String>> {
        if !self.graph_on {
            return Err(None);
        }
        let (Some(b), Some(_)) = (self.build.as_ref(), self.store.as_ref()) else {
            return Err(None);
        };
        if !self.graph_quiet {
            let l = "graph: not saved: the last build did not end".to_owned();
            self.note_graph(l.clone());
            return Err(Some(l));
        }
        if self.graph_same {
            let l = "graph: unchanged since loaded, its file kept".to_owned();
            self.note_graph(l.clone());
            return Err(Some(l));
        }
        Ok(GraphSave {
            build: b.save_start(),
            file: None,
            work: std::time::Duration::ZERO,
            enc_ms: 0.0,
            client_ms: 0.0,
            engine_ms: 0.0,
            slices: 0,
        })
    }

    /// More of save `s` ([`Session::graph_save_start`]): once it is whole,
    /// the file stored and its line (noted); else none (`pause` said so:
    /// call again to go on, or give it up). `pause` is asked every few
    /// of the build's nodes and entries and between pieces of its bytes
    /// ([`Build::save_more`], [`crate::graph::encode_more`]); each call
    /// does something, whatever it says.
    pub fn graph_save_more(&self, s: &mut GraphSave, pause: &dyn Fn() -> bool) -> Option<String> {
        let t = Instant::now();
        let r = self.graph_save_slice(s, pause);
        s.work += t.elapsed();
        s.slices += 1;
        let (size, t_write) = r?;
        let l = format!(
            "graph: saved {:.1} MB in {:.0} ms (encoded {:.0}: the client's {:.0}, the engine's {:.0}; written {:.0}){}",
            mb(size),
            s.work.as_secs_f64() * 1e3,
            s.enc_ms,
            s.client_ms,
            s.engine_ms,
            t_write.as_secs_f64() * 1e3,
            if s.slices > 1 {
                format!(", in {} slices", s.slices)
            } else {
                String::new()
            },
        );
        self.note_graph(l.clone());
        Some(l)
    }

    /// [`Session::graph_save_more`]'s slice: the file's size and the
    /// time its write took, once stored.
    fn graph_save_slice(
        &self,
        s: &mut GraphSave,
        pause: &dyn Fn() -> bool,
    ) -> Option<(usize, std::time::Duration)> {
        let (b, store) = (self.build.as_ref()?, self.store.as_ref()?);
        if s.file.is_none() {
            let t = Instant::now();
            let r = b.save_more(&mut s.build, pause);
            s.enc_ms += t.elapsed().as_secs_f64() * 1e3;
            let (body, client_ms, engine_ms) = r?;
            (s.client_ms, s.engine_ms) = (client_ms, engine_ms);
            let m = crate::graph::Manifest {
                text: self.built_text.as_deref().unwrap_or_default().to_owned(),
                inputs: self
                    .inputs
                    .iter()
                    .map(|(n, f, p, o)| {
                        (
                            n.clone(),
                            *f,
                            p.as_ref().map(|p| p.to_string_lossy().into_owned()),
                            *o,
                        )
                    })
                    .collect(),
                stamps: self
                    .stamps
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .map(|(p, k)| (p.to_string_lossy().into_owned(), k.clone()))
                    .collect(),
                wrote: {
                    let mut w: Vec<String> = self
                        .wrote
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    // (the same build, the same bytes)
                    w.sort_unstable();
                    w
                },
                outside: self
                    .outside
                    .as_ref()
                    .map(|l| l.lock().unwrap_or_else(PoisonError::into_inner).clone())
                    .unwrap_or_default(),
                system_fonts: self
                    .system_key
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
                cold_ms: self.cold_ms,
            };
            let e = crate::graph::encode_start(self.graph_key(), &b.prelude_key(), &m, body.len());
            s.file = Some((e, body));
            if pause() {
                return None;
            }
        }
        let (e, body) = s.file.as_mut().expect("the file begun");
        let bytes = crate::graph::encode_more(e, body, pause)?;
        s.file = None;
        let t = Instant::now();
        let size = bytes.len();
        store.put_graph(bytes);
        Some((size, t.elapsed()))
    }

    /// Save `s` given up ([`Session::graph_save_start`]): nothing stored;
    /// its line (noted).
    pub fn graph_save_given_up(&self, s: GraphSave) -> String {
        let l = format!(
            "graph: not saved: given up after {:.0} ms for what came",
            s.work.as_secs_f64() * 1e3
        );
        drop(s);
        self.note_graph(l.clone());
        l
    }

    /// (observe) docs/spec-persisted-graph.md §9: the build's persisted
    /// graph probe ([`Build::persist_probe`]), and the time to take the
    /// content key of every input the build read
    /// ([`phitex_tex::file_stat_key`]), as a loaded graph's check of its
    /// inputs would.
    pub fn persist_probe(&self) -> Option<(String, Vec<u8>)> {
        let b = self.build.as_ref()?;
        let t0 = Instant::now();
        let mut n = 0usize;
        let mut ours = 0usize;
        for (_, _, p, o) in &self.inputs {
            if let Some(p) = p {
                let _ = phitex_tex::file_stat_key(&p.to_string_lossy());
                n += 1;
                ours += usize::from(*o);
            }
        }
        let stat = t0.elapsed();
        let (line, bytes) = b.persist_probe();
        Some((
            format!(
                "{line}; inputs {} ({n} found, {ours} the document's), their keys in {:.2} ms",
                self.inputs.len(),
                stat.as_secs_f64() * 1e3
            ),
            bytes,
        ))
    }

    /// The host: the files the build reads, the services it calls.
    pub fn host(&self) -> &Arc<dyn Host> {
        &self.host
    }

    /// What the session does now: its phases and its progress records
    /// ([`Status::meter`]).
    pub fn status(&self) -> &Arc<Status> {
        &self.status
    }

    /// The host's sink, where the session writes.
    pub fn sink(&self) -> &Arc<dyn Sink> {
        &self.sink
    }

    /// The main file's text from now on (TeX's characters).
    pub fn set_text(&mut self, text: String) {
        self.text = Arc::from(text);
    }

    /// The main text the last build built (TeX's characters).
    #[must_use]
    pub fn built_text(&self) -> Option<Arc<str>> {
        self.built_text.clone()
    }

    /// File `name` changed: its text from now on is `text` (an editor's
    /// unsaved buffer, TeX's characters), or none: as on disk.
    pub fn set_buffer(&mut self, name: &str, text: Option<&str>) {
        let name = plain_name(name);
        let mut bufs = self.buffers.lock().unwrap_or_else(PoisonError::into_inner);
        bufs.retain(|(n, _)| *n != name);
        bufs.push((name.clone(), text.map(str::to_owned)));
        drop(bufs);
        self.changed.push(name);
    }

    /// The next build cold: the engine's build dropped (its format kept
    /// in the store), every file read again (`phitex.rebuild`).
    pub fn forget_build(&mut self) {
        // (from the start: a graph saved by the document's last session is
        // not the build to start from either)
        self.reread_all();
        self.drop_build();
    }

    /// Every file the builds read is to be read again from disk at the
    /// next build (`r` in watch: a change made outside, unseen): those
    /// whose key moved, or not found then and found now. How many were
    /// checked, and how many are to be read again.
    pub fn reread_all(&mut self) -> (usize, usize) {
        let r = self.reread_all_timed();
        (r.checked, r.changed)
    }

    /// [`Session::reread_all`], with what its check cost by kind: the
    /// keys of the files found, the lookups of the names not found.
    pub fn reread_all_timed(&mut self) -> Reread {
        // (a file found whose key is the one it had when the build read
        // it: unchanged, not read again; one not found is looked up again,
        // and read only if the host finds it now; one read from an
        // editor's buffer or with no key is read again. Every file read
        // and turned into a value of its whole text, the XeTeX job's fonts
        // and pictures too, made `r` cost what all of them cost, not what
        // changed; every name not found staged to be looked up again cost
        // Grail's `r` 98 stagings of nothing, 3 ms)
        for (n, ..) in self.inputs.iter().filter(|(_, found, ..)| !found) {
            self.host.look_again(n);
        }
        let trace = phitex_tex::OBSERVE && std::env::var_os("PHITEX_REREAD_TRACE").is_some();
        let stamps = self.stamps.lock().unwrap_or_else(PoisonError::into_inner);
        let wrote = self.wrote.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut keys, mut lookups, mut looked_up) = (Duration::ZERO, Duration::ZERO, 0);
        // (what was checked, in order: the paths keyed, the names looked
        // up; a test times the same calls on them, cli::watch_no_change_rebuild)
        let (mut found_paths, mut absent) = (Vec::new(), Vec::new());
        let stale: Vec<String> = self
            .inputs
            .iter()
            .filter(|(n, found, p, _)| {
                let t = Instant::now();
                let (stale, why) = match (found, p) {
                    (true, Some(p)) => match (stamps.get(p), self.host.stamp(p)) {
                        (Some(a), Some(_)) if a.is_empty() => (true, "read under two keys"),
                        (Some(a), Some(b)) => (*a != b, "its key"),
                        (None, _) => (true, "no key kept"),
                        (_, None) => (true, "no key now"),
                    },
                    (true, None) => (true, "found nowhere now"),
                    // (found now where the job wrote it, its key the
                    // one it was written with: the build's own; a key a
                    // read of the path left is not, [`Session::wrote`])
                    (false, _) => match self.host.locate_key(n) {
                        None => (false, "not found then, nor now"),
                        Some(p) => match (stamps.get(&p), self.host.stamp(&p)) {
                            (Some(a), Some(b))
                                if !a.is_empty() && *a == b && wrote.contains(&p) =>
                            {
                                (false, "written by the job")
                            }
                            _ => (true, "not found then, found now"),
                        },
                    },
                };
                let d = t.elapsed();
                if *found {
                    keys += d;
                    if let Some(p) = p {
                        found_paths.push(p.clone());
                    }
                } else {
                    lookups += d;
                    looked_up += 1;
                    absent.push(n.clone());
                }
                if trace {
                    eprintln!(
                        "reread: {n}: {why}: {}",
                        if stale { "read again" } else { "kept" }
                    );
                }
                stale
            })
            .map(|(n, ..)| plain_name(n))
            .collect();
        // (the tools' files as TeX's: one found whose key moved, or found
        // nowhere then and found by its search now; staged by the path
        // its search found, or by the name asked for, and asked of the
        // search again, [`phitex_tex::Build::stage_file`])
        let tools = self
            .tool_reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let search = self.host.tool_finder();
        let mut stale = stale;
        for (s, n, p) in &tools {
            let moved = if let Some(p) = p {
                !matches!(
                    (stamps.get(p), self.host.stamp(p)),
                    (Some(a), Some(b)) if !a.is_empty() && *a == b
                )
            } else {
                self.host.look_again(n);
                search.as_ref().is_some_and(|f| f(*s, n).is_some())
            };
            if trace {
                eprintln!(
                    "reread: tool's {n}: {}",
                    if moved { "read again" } else { "kept" }
                );
            }
            if moved {
                let c = p
                    .as_ref()
                    .map_or_else(|| plain_name(n), |p| plain_name(&p.to_string_lossy()));
                if !stale.contains(&c) {
                    stale.push(c);
                }
            }
        }
        drop((stamps, wrote));
        // (a font installed or removed since a build looked one up among
        // the computer's: what it found is in the runs, which no file
        // names, so the next build is a clean one, its fonts looked up
        // afresh)
        let fonts_moved = self.system_fonts_moved();
        let r = Reread {
            checked: self.inputs.len() + tools.len(),
            changed: stale.len() + usize::from(fonts_moved),
            looked_up,
            keys,
            lookups,
            found: found_paths,
            absent,
        };
        self.changed.extend(stale);
        if fonts_moved {
            self.drop_build();
        }
        r
    }

    /// The engine's build dropped with what it read and wrote: the next
    /// one is a clean build, no saved graph loaded for it.
    fn drop_build(&mut self) {
        self.graph_first = false;
        self.stamps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.wrote
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.build = None;
        self.built_text = None;
    }

    /// A handle to send the main text to a build while it runs, from
    /// another thread (the cold build's included: it takes them too).
    pub fn absorb(&self) -> Absorb {
        self.absorb.clone()
    }

    /// Whether the last build is for the files as they are now (an edit
    /// sent while it ran was taken by it).
    pub fn up_to_date(&self) -> bool {
        self.build.is_some()
            && self.changed.is_empty()
            && self
                .built_text
                .as_ref()
                .is_some_and(|b| same_text(b, &self.text_now()))
    }

    /// When the latest change the last build took came, if it took one
    /// sent while it ran.
    pub fn absorbed_at(&self) -> Option<Instant> {
        self.absorbed_at
    }

    /// Builds: the first time from nothing, then as an edit of the main
    /// text as it is now. A job the engine cannot run yet reports why, as
    /// its one error.
    /// [`Session::build`] with no page streamed to a viewer: a step
    /// whose pages no one is to see (Compare's definitions given alone,
    /// the document's pages again).
    pub fn build_unstreamed(&mut self) -> Report {
        self.unstreamed = true;
        let r = self.build();
        self.unstreamed = false;
        r
    }

    pub fn build(&mut self) -> Report {
        let t0 = Instant::now();
        // (a document whose files never settle has no state of its own: its
        // output is the one its passes from nothing end with, the last as
        // many as latexmk's. An edit goes on from the state it finds: from
        // one that did not settle, or to one that does not, it ended with
        // another of the states the document goes through, and a text that
        // settles with a clean build's could stop short of it. Both are
        // built from nothing)
        if std::mem::take(&mut self.unsettled) {
            self.build_from_nothing();
        }
        let why = if self.build.is_some() { "edit" } else { "cold" };
        self.builds += 1;
        let mut r = self.run(why, t0);
        let went_on = r.runs.first().is_some_and(|x| x.why != "cold");
        if r.unsettled && went_on && r.internal.is_none() {
            self.build_from_nothing();
            r = self.run("cold", t0);
        }
        self.unsettled = r.unsettled;
        self.status.set("");
        r
    }

    /// The next build is made from nothing: no build to go on from, no saved
    /// graph, and none of the files the job wrote ([`Session::written_init`]).
    fn build_from_nothing(&mut self) {
        self.drop_build();
        self.from_nothing = true;
    }

    /// A clean build's options, its format found (read from the store, or
    /// none yet: the engine makes it), its progress made and watched
    /// ([`Session::run`]'s, and a loaded graph's, [`Session::load_graph`]).
    fn prepare_cold(&mut self, text: &Arc<str>) -> Result<ColdPrep, String> {
        // (the format phase lasts until the engine has it, read
        // from the cache or made: the engine says when,
        // `Progress::on_format`, and the document's phase begins)
        self.status.set("format");
        let (prelude, cached) = self.prelude()?;
        phitex_tex::timeline::lap("session: the format found, read from the cache");
        let workers = threads(self.job.threads);
        let xe = self.job.engine.xetex();
        let progress = Arc::new(phitex_tex::Progress::new(workers));
        // (its pages the session's progress records)
        self.status.meter().build_begins(0);
        self.status.meter().watch(&progress);
        // (its pages streamed as they ship, where a viewer shows
        // them, `Meter::on_streamed`: every one of them, and then
        // each edit's, the pages it changed)
        progress.set_streaming(self.status.meter().streams());
        progress.set_document(&self.printed_name(), text.clone());
        {
            let (status, name) = (self.status.clone(), self.job.engine.name);
            let making = std::sync::atomic::AtomicBool::new(false);
            let made = self.making_format.clone();
            *made.lock().unwrap_or_else(PoisonError::into_inner) = None;
            let format = prelude.as_deref().map(|t| self.format_name(t));
            progress.on_format(Box::new(move |ready| {
                use std::sync::atomic::Ordering::Relaxed;
                if ready {
                    if making.load(Relaxed) {
                        status.relabel(format!("made {name} format"));
                    }
                    status.set("typesetting");
                } else {
                    making.store(true, Relaxed);
                    made.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone_from(&format);
                    status.relabel(format!("making {name} format"));
                }
                status.meter().format(ready);
            }));
        }
        self.host.progress(&progress);
        let xetex = if xe {
            self.host.xetex().map(|x| {
                self.xetex_keyed(phitex_tex::XeTeX {
                    pdf: self.xdv_pdf(),
                    ..x
                })
            })
        } else {
            None
        };
        // (an XeTeX job on a host with no XeTeX fonts would run as
        // pdfTeX: its format made by pdfTeX's rules, fontspec
        // refusing it; said instead)
        if xe && xetex.is_none() {
            return Err(format!(
                "{} needs XeTeX's fonts, and this host gives none (Host::xetex)",
                self.job.engine.name
            ));
        }
        phitex_tex::timeline::lap("session: XeTeX's fonts and PDF files");
        let finder = self.finder();
        let prelude_finder = Some(self.format_finder());
        phitex_tex::timeline::lap("session: the finders");
        let (content_key, tool_finder, bibtex) = (
            self.host.content_key(),
            self.tool_finder(),
            self.host.bibtex(),
        );
        phitex_tex::timeline::lap("session: the content key, tools, bibtex");
        // (pdfTeX's TCX: the one a `%&` first line names, web2c's
        // `parse_first_line`, which TeX Live's texmf.cnf turns off
        // for `tex` only; found as kpathsea's `web2c files`)
        let tcx = if xe || self.job.engine.name == "tex" {
            None
        } else {
            text.lines()
                .next()
                .and_then(phitex_tex::translate_file)
                .and_then(|n| tool_finder.as_ref()?(phitex_tex::ToolSearch::Web2c, &n))
                .map(|(_, b)| b)
        };
        let shell_hook = self.host.shell_hook(&self.job);
        phitex_tex::timeline::lap("session: the shell hook");
        let opts = Options {
            name: self.printed_name(),
            jobname: self.job.jobname.clone(),
            comment: if xe {
                dvi_comment(self.job.pdf_date).replacen(" TeX", " XeTeX", 1)
            } else {
                dvi_comment(self.job.pdf_date)
            },
            // (XeTeX's native fonts: TeX Live's, by file and by
            // name; its PDF written from the pages, as xelatex has
            // xdvipdfmx make it, unless the XDV is the output)
            xetex,
            tcx,
            finder,
            prelude_finder,
            content_key,
            tool_finder,
            bibtex,
            mktex: self.host.mktex(),
            analyses: self.host.analyses(),
            epoch: Some(self.job.pdf_date),
            epoch_zone: self.job.pdf_zone,
            file_zone: self
                .job
                .file_zone
                .map(|z| Arc::new(z) as phitex_tex::FileZone),
            fixpoint: self.job.fixpoint,
            prelude_jobname: self.job.engine.name.to_owned(),
            program: self.job.engine.name.to_owned(),
            prelude_bytes: cached.as_ref().map(|(_, b)| b.clone()),
            // (the release's own format, when the store's is none
            // or stale: a download, not the format made here)
            prelude_fallback: prelude.as_deref().map(|t| {
                let (host, name) = (self.host.clone(), self.format_name(t));
                Arc::new(move || host.published_format(&name)) as phitex_tex::PreludeSource
            }),
            // (resolved here, not by the engine: 1.0's default
            // of one thread lives in the hosts, so the engine's
            // identity, and with it Shelf's formats, stays)
            threads: Some(threads(self.job.threads)),
            progress: Some(progress.clone()),
            // (pdfTeX's `\pdfshellescape`: 1 with -shell-escape,
            // else TeX Live's restricted default)
            shell_escape: if self.job.shell_escape {
                1
            } else {
                shell_escape_default()
            },
            // (the commands neither in process nor refused: run as
            // processes, each in a scratch directory of its own)
            shell_hook,
            speculation: match self.job.spec.as_deref() {
                Some("off") => phitex_tex::Speculation::Off,
                Some("all") => phitex_tex::Speculation::All,
                Some("predicted") => phitex_tex::Speculation::Predicted,
                _ => Options::default().speculation,
            },
            wkeys: self.load_wkeys(),
            written_init: self.written_init(),
            made_init: self.made_init(),
            // (the package loads' records: machine-wide, beside the
            // format, from every document built with it; each
            // load's asked as the build meets it, never all)
            pkgrec_source: self.pkgrec_key().and_then(|n| {
                let store = self.store.clone()?;
                Some(
                    Arc::new(move |key: &str| store.get(Key::Format(&n, &pkgrec_name(key))))
                        as phitex_tex::PkgrecSource,
                )
            }),
            // (and their runs kept whole, applied where they stand)
            pkgmemo_source: self.pkgrec_key().and_then(|n| {
                let store = self.store.clone()?;
                Some(
                    Arc::new(move |key: &str| store.get(Key::Format(&n, &pkgmemo_name(key))))
                        as phitex_tex::PkgrecSource,
                )
            }),
            // (the document nodes' records: the document's own)
            noderec: self
                .noderec_kept()
                .then(|| self.store.as_ref()?.get(Key::Doc("noderec")))
                .flatten()
                .unwrap_or_default(),
            node_records: self.job.node_records,
            one_build: self.one_build,
            // (a recorded node's outputs predicted from its record,
            // so its readers run ahead on them)
            pkg_predict: true,
            origins: self.job.origins || self.job.synctex,
            ..Options::default()
        };
        let opts = Options {
            edits: Some(self.absorb.tx.clone()),
            // (`PHITEX_TIME_LIMIT_SECS`: a longer limit for a
            // measurement of a document the kernel is still slow on,
            // 0 for none, as `phitex_tex::Options::default` reads it)
            time_limit: time_limit_of(
                std::env::var("PHITEX_TIME_LIMIT_SECS").ok().as_deref(),
                opts.time_limit,
            ),
            ..opts
        };
        phitex_tex::timeline::lap("session: the options (records read)");
        Ok(ColdPrep {
            opts,
            cached_key: cached.map(|(k, _)| k),
            prelude,
            progress,
        })
    }

    fn run(&mut self, why: &str, t0: Instant) -> Report {
        let fail = |e: String, internal: Option<String>| Report {
            out: Output {
                errors: vec![e],
                ..Output::default()
            },
            runs: vec![RunInfo {
                wall: t0.elapsed(),
                why: why.to_owned(),
                ..RunInfo::default()
            }],
            edit_line: None,
            warnings: Vec::new(),
            notes: Vec::new(),
            wall: t0.elapsed(),
            unsettled: false,
            internal,
            diagnostics: Vec::new(),
            format_failed: false,
            settled: None,
            diagnostics_pending: false,
        };
        let mut text = self.text_now();
        phitex_tex::timeline::lap("session: the text now (copied)");
        self.absorbed_at = None;
        // (docs/spec-persisted-graph.md, step 3: the session's first build
        // takes the graph the document's last session saved, where its
        // keys hold, and is an edit of it, the files that moved since
        // staged; refused, or none, a clean build)
        let mut prep: Option<ColdPrep> = None;
        let mut why = why;
        if self.build.is_none()
            && std::mem::take(&mut self.graph_first)
            && self.graph_on
            && self.store.is_some()
        {
            // (the keys as the build is made, kept for its save)
            let _ = self.graph_key();
            match self.prepare_cold(&text) {
                Ok(p) => match self.load_graph(&p) {
                    Ok(note) => {
                        self.note_graph(note);
                        why = "loaded graph";
                        self.graph_same &= self
                            .built_text
                            .as_ref()
                            .is_some_and(|b| same_text(b, &text));
                    }
                    Err(e) => {
                        self.note_graph(format!("graph: not loaded: {e}"));
                        prep = Some(p);
                    }
                },
                Err(e) => {
                    return Report {
                        format_failed: true,
                        ..fail(e, None)
                    };
                }
            }
        }
        // (what changed, against the text the last build took: the first
        // changed line, and the engine told the ends the texts share)
        let ends = self.built_text.as_ref().map(|old| {
            (
                old.clone(),
                phitex_tex::byte_ends(old.as_bytes(), text.as_bytes()),
            )
        });
        let mut edit_line = ends.as_ref().and_then(|(old, (p, _))| {
            (old.len() != text.len() || *p < old.len()).then(|| self.lines.before(&text, *p) + 1)
        });
        phitex_tex::timeline::lap("session: the first changed line (texts compared)");
        let changed = std::mem::take(&mut self.changed);
        let (reread, tool_reread) = if self.build.is_some() {
            self.reads_of(&changed)
        } else {
            (Vec::new(), Vec::new())
        };
        let cold = self.build.is_none();
        // (an evaluation error panics, naming the nodes: the build is
        // reported failed and dropped, the next one cold)
        // (the main file's line starts: a worker's place as file:line)
        let lines: Arc<std::sync::OnceLock<Vec<usize>>> = Arc::default();
        phitex_tex::timeline::lap("session: files to read again, the line starts");
        let file = plain_name(&self.job.path.to_string_lossy());
        let pages_before = self.page_hashes.len();
        let n_threads = threads(self.job.threads);
        let live = |progress| Live {
            progress,
            file: file.clone(),
            text: text.clone(),
            lines: lines.clone(),
            pages_before,
            threads: n_threads,
        };
        // (the files staged and the text sent, for the graph check's twin)
        let mut staged: Vec<(String, Option<Vec<u8>>)> = Vec::new();
        let hint = ends.as_ref().map(|(old, (p, s))| (old.clone(), *p, *s));
        let doc_name = self.printed_name();
        let ran = crate::panics::catch(|| -> Result<(), String> {
            if let Some(b) = &mut self.build {
                let progress = b.progress();
                self.status.meter().build_begins(progress.evaluation());
                // (an edit's pages streamed as they are made, where a
                // viewer shows them, as the clean build's: those it
                // changed, `phitex_tex::Progress::stream_page`)
                progress.set_streaming(self.status.meter().streams() && !self.unstreamed);
                // (the text its pages streamed are matched against when
                // their origins are asked, `phitex_tex::StreamedOrigins`)
                progress.set_document(&doc_name, text.clone());
                self.status.set_live(Some(live(progress)));
                self.status.set("typesetting");
                // (evaluated with the text, one evaluation: its stats
                // count the nodes the files' change ran)
                // (their keys taken again as they are read now)
                {
                    let mut m = self.stamps.lock().unwrap_or_else(PoisonError::into_inner);
                    for (n, _, p, _) in &self.inputs {
                        if let Some(p) = p
                            && reread.contains(n)
                        {
                            m.remove(p);
                        }
                    }
                    for name in &tool_reread {
                        m.remove(Path::new(name));
                    }
                }
                for name in &reread {
                    b.stage_file(name, None);
                    staged.push((name.clone(), None));
                }
                // (a tool's file by the path its search found it at, or by
                // the name it asked for, staged as its search finds it now:
                // asked of the tools' finder again, the editor's buffer
                // first ([`Session::tool_finder`]). Looked up by the job's
                // finder, a path is no name a browser host was given,
                // `./refs.bib`: no file, and the tool's run kept the text it
                // read first, the old entry until the session was opened
                // again; read at the path it had, a file removed was kept,
                // a distribution's file the project's copy had shadowed not
                // found again)
                for name in &tool_reread {
                    b.stage_file(name, None);
                    staged.push((name.clone(), None));
                }
                // (sent as a version of its own: what another thread sends
                // while it runs is taken between the engine's steps)
                self.absorb.send_edit(
                    text.clone(),
                    ends.as_ref().map(|(old, (p, s))| (old.clone(), *p, *s)),
                    Instant::now(),
                );
                phitex_tex::timeline::lap("session: the text sent to the engine (copied)");
                b.absorb_pending();
                phitex_tex::timeline::lap("engine: the rest of the edit");
            } else {
                let p = match prep.take() {
                    Some(p) => p,
                    None => self.prepare_cold(&text)?,
                };
                self.status.set_live(Some(live(p.progress.clone())));
                let ColdPrep {
                    opts,
                    prelude,
                    cached_key,
                    ..
                } = p;
                if std::env::var_os("PHITEX_GRAPH_CHECK").is_some_and(|x| x != "0") {
                    self.graph_check = Some(GraphCheck {
                        opts: opts.clone(),
                        prelude: prelude.clone(),
                        twin: None,
                        checks: 0,
                        differ: 0,
                    });
                }
                // (the tools' searches are this build's from now on)
                self.tool_reads
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clear();
                let b = Build::with(opts, prelude.as_deref(), &text);
                phitex_tex::timeline::lap("engine: the build returned");
                self.store_prelude(&b, prelude.as_deref(), cached_key);
                phitex_tex::timeline::lap("session: the format stored (when new)");
                self.build = Some(b);
                self.from_nothing = false;
            }
            Ok(())
        });
        self.status.set_live(None);
        match ran {
            Ok(Ok(())) => {}
            // (the format's ini file not found: the one way here)
            Ok(Err(e)) => {
                return Report {
                    format_failed: true,
                    ..fail(e, None)
                };
            }
            Err(e) => {
                self.build = None;
                self.built_text = None;
                return fail(engine_stop(&e), Some(e));
            }
        }
        if self.graph_check.is_some() {
            self.graph_check(&staged, &text, hint, cold);
        }
        // (the names the build asked for, in every evaluation since the
        // cold one: the files a later change of one is matched against)
        if let Some(b) = &self.build {
            if cold {
                self.cold_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
                // (an edit may take what the cold build took, five times
                // over, at least a minute, before it is stuck: held to
                // what this document has shown it needs, not to a clock
                // a slow machine or a large document would trip;
                // `PHITEX_STUCK_SECS` over it)
                if std::env::var_os("PHITEX_STUCK_SECS").is_none() {
                    b.set_stuck_after(Some((t0.elapsed() * 5).max(Duration::from_secs(60))));
                }
                self.inputs.clear();
                self.inputs_by = InputIndex::default();
            }
            // (each name looked up by the index, not compared with every
            // input: every build's reads against every input was
            // quadratic, Grail's 335 inputs)
            // (a name found now that was not, or staged again: where the
            // host has it now, the path its key is kept by. A file first
            // found by a Rebuild's staging, its place unknown, was "not
            // found" still, and removing it no change; one of the project's
            // withdrawn, found in the distribution now, kept the project's
            // path, with no key there for ever)
            let mut located =
                std::mem::take(&mut *self.located.lock().unwrap_or_else(PoisonError::into_inner));
            for (n, found) in b.reads() {
                if let Some(&i) = self.inputs_by.name.get(&n) {
                    let e = &mut self.inputs[i];
                    if found && (e.2.is_none() || !e.1 || reread.contains(&n)) {
                        let now = self.host.locate_key(&n);
                        if now != e.2 {
                            e.2 = now;
                            e.3 = e.2.as_ref().is_some_and(|p| !self.host.distribution(p));
                            if let Some(p) = &e.2 {
                                self.inputs_by.key(plain_name(&p.to_string_lossy()), i);
                            }
                        }
                    }
                    e.1 = found;
                } else {
                    let p = found
                        .then(|| located.remove(&n).or_else(|| self.host.locate_key(&n)))
                        .flatten();
                    let i = self.inputs.len();
                    self.inputs_by.add(&n, p.as_deref(), i);
                    let ours = p.as_ref().is_some_and(|p| !self.host.distribution(p));
                    self.inputs.push((n, found, p, ours));
                }
            }
        }
        // (the result is for the latest text the build took)
        if let Some(b) = &self.build
            && let Some((t, came)) = self.absorb.take(b.version())
            && !same_text(&t, &text)
        {
            edit_line = self
                .built_text
                .as_deref()
                .and_then(|old| first_difference_line(old, &t));
            text = t;
            self.lines = LineMarks::default();
            self.absorbed_at = Some(came);
            self.text.clone_from(&text);
        }
        phitex_tex::timeline::lap("session: the text the result is for");
        // (`PHITEX_TEX_TIME`: the session's phases after the engine's)
        let mut phases: Vec<(&str, Duration)> = vec![("engine", t0.elapsed())];
        let mut tp = Instant::now();
        let mut lap = |phases: &mut Vec<(&'static str, Duration)>, name: &'static str| {
            phases.push((name, tp.elapsed()));
            phitex_tex::timeline::lap(&format!("session: {name}"));
            tp = Instant::now();
        };
        // (an evaluation that had nothing to do, `r` or a save with
        // nothing changed: what follows is made from the build's state,
        // as it was at the last report, stored then)
        let evaluated = self.build.as_ref().map(Build::settled_key);
        let fresh = std::mem::replace(&mut self.reported, evaluated) != evaluated;
        if let Some(b) = self.build.as_ref().filter(|_| fresh) {
            // (both made from the written files' accumulator: the same
            // as last stored, nothing to make or store)
            let from = b.wkeys_source();
            let same = {
                let mut last = self
                    .wkeys_from
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let same = from.is_some() && *last == from;
                *last = from;
                same
            };
            phitex_tex::timeline::lap("session: the written files' source");
            if !same {
                self.store_wkeys(b);
                self.store_wnames(b);
            }
            phitex_tex::timeline::lap("session: written keys and names stored");
            // (what the tools made follows their other inputs too, a
            // `.bib`: stored whether or not the written files changed)
            self.store_made(b);
            lap(&mut phases, "written keys");
            // (no load ran: its records are as last stored; else stored
            // when the build settles, [`Session::flush_records`])
            if b.pkgrec_changed() {
                self.records_dirty = true;
            }
            // (`PHITEX_CHAIN_DUMP=1`: the critical chain in full, and its
            // waits, for measurements)
            if phitex_tex::OBSERVE && std::env::var_os("PHITEX_CHAIN_DUMP").is_some() {
                for l in b.critical_chain_lines() {
                    eprintln!("CHAIN {}", l.replace('\n', " | "));
                }
                for l in b.chain_waits() {
                    eprintln!("WAIT {}", l.replace('\n', " | "));
                }
                for (t, md, cause, reads) in b.node_declarations() {
                    eprintln!("DECL\t{md}\t{cause}\t{reads}\t{t}");
                }
            }
            // (the package loads' counters, for measurements)
            if phitex_tex::PROFILE && std::env::var_os("PHITEX_PKG_STATS").is_some() {
                let s = &b.stats;
                eprintln!(
                    "PKG loads {} claimed {} recorded {} optimistic {} runs {} at-once {} span {:.3} on-critical {} undeclared {} critical-path {:?} threads {} engine-wall {:.3} speculations {} confirmations {} mispredictions {} predicted-confirmed {} predicted-refuted {}",
                    s.pkg_loads,
                    s.pkg_claimed,
                    s.pkg_recorded,
                    s.pkg_optimistic,
                    s.pkg_runs,
                    s.pkg_max_concurrent,
                    s.pkg_wall.as_secs_f64(),
                    s.pkg_on_critical,
                    s.undeclared_definitions,
                    s.critical_path,
                    s.threads,
                    s.wall.as_secs_f64(),
                    s.speculations,
                    s.confirmations,
                    s.mispredictions,
                    s.predictions_confirmed,
                    s.predictions_refuted
                );
            }
        }
        lap(&mut phases, "records");
        let gc = (Duration::ZERO, 0);
        self.status.set("output");
        let b = self.build.as_ref().expect("built above");
        // (a watch lays no log out; a file written as update sections
        // takes the link's layout, not the exact bytes)
        let layout = (self.sink.updates() || self.view_layout)
            .then(|| b.pdf_layout())
            .flatten();
        let (bytes, log) = if layout.is_some() {
            (Arc::default(), String::new())
        } else if self.watching {
            (b.output_bytes(), String::new())
        } else {
            b.output_shared()
        };
        lap(&mut phases, "output");
        let pdf = layout.is_some() || b.is_pdf();
        let s = &b.stats;
        // (an edit's at no place only: those at their places are low
        // priority, made off the typing path when it pauses,
        // `Session::diagnostics_now`, unless the build has errors)
        let mut diagnostics = if why == "edit" {
            b.unplaced_diagnostics()
        } else {
            b.diagnostics()
        };
        crate::failure::engine_needed(&mut diagnostics, self.job.engine.name);
        if let Some(d) = self.format_unpublished() {
            diagnostics.push(d);
        }
        // (the engine's warnings at no place: the page layout not
        // settled; the front ends print them)
        let warnings: Vec<String> = diagnostics
            .iter()
            .filter(|d| {
                d.severity == phitex_tex::Severity::Warning
                    && d.range == (0, 0)
                    && d.context.is_empty()
            })
            .map(|d| crate::failure::warning(&d.message))
            .collect();
        lap(&mut phases, "diagnostics");
        // (and the evaluation's own errors — a stop — which the log does
        // not have: errors at no place, without context, each said as a
        // sentence, `crate::failure`; their whole text is the report's
        // `internal`, for -v. The files read back still changing at
        // latexmk's maximum runs are the document's failure, not the
        // engine's: an error, the output written, no report)
        let no_fixpoint = b.no_fixpoint();
        let failures: Vec<&str> = diagnostics
            .iter()
            .filter(|d| {
                d.severity == phitex_tex::Severity::Error
                    && d.range == (0, 0)
                    && d.context.is_empty()
                    && !no_fixpoint.contains(&d.message)
            })
            .map(|d| d.message.as_str())
            .collect();
        let internal = (!failures.is_empty()).then(|| failures.join("\n"));
        // (an evaluation that ended: its graph is quiet, and may be saved)
        // (one that did not settle is no graph to go on from,
        // [`Session::build`])
        self.graph_quiet = internal.is_none() && no_fixpoint.is_empty();
        // (the graph as loaded, nothing run: the file stays)
        self.graph_same &= why == "loaded graph" && b.stats.nodes_run == 0 && b.stats.runs == 0;
        // (the format's own errors first, with their places: a format
        // that stopped on them is not the oracle's, whatever follows)
        // (the engine's failures first — a deadline, no fixpoint, an
        // evaluation error: the result is not the document's — then the
        // format's errors, then TeX's; a failure's first line, cut, as
        // its own error: it never hides behind TeX's)
        let history_error = b.errors_logged();
        let errors: Vec<String> = diagnostics
            .iter()
            .filter(|d| {
                d.severity == phitex_tex::Severity::Error
                    && d.range == (0, 0)
                    && d.context.is_empty()
            })
            .map(|d| {
                if phitex_tex::OBSERVE && std::env::var_os("PHITEX_EVAL_DUMP").is_some() {
                    eprintln!("eval-dump: {}", d.message);
                }
                if no_fixpoint.contains(&d.message) {
                    crate::failure::warning(&d.message)
                } else {
                    crate::failure::explain(&d.message)
                }
            })
            .chain(
                b.prelude_diagnostics()
                    .iter()
                    .map(|d| format!("! {} ({}:{})", d.message, d.file, d.line)),
            )
            .chain(if self.watching {
                b.error_lines()
            } else {
                // (TeX's errors, and pdfTeX's fatal `pdftex_fail` with the
                // line under it)
                log.lines()
                    .filter(|l| transcript_error(l))
                    .map(str::to_owned)
                    .collect()
            })
            .collect();
        // (an edit's errors at their places at once, the errors'
        // underlines with them; its warnings placed when asked)
        let diagnostics_pending = why == "edit" && self.job.edit_diagnostics && internal.is_none();
        if diagnostics_pending && !errors.is_empty() {
            diagnostics = b.error_diagnostics();
        }
        // (a PDF file's pages: not known until the engine reports them;
        // the viewer counts the PDF's itself and draws each page again)
        lap(&mut phases, "errors");
        let hashes = b.pages();
        let pages = hashes.len();
        let writes = b
            .files()
            .into_iter()
            .map(|(n, t)| (plain_name(&n), t))
            .collect();
        let shell_files = b.shell_files();
        let pages_changed: Vec<usize> = (0..hashes.len())
            .filter(|&k| self.page_hashes.get(k) != Some(&hashes[k]))
            .map(|k| k + 1)
            .collect();
        self.page_hashes.clone_from(&hashes);
        self.built_text = Some(text);
        lap(&mut phases, "pages and files");
        // (the output's bytes moved to their place, not copied)
        let (pdf_bytes, dvi_bytes) = if pdf {
            (bytes, Arc::default())
        } else {
            (Arc::default(), bytes)
        };
        // (XeTeX's pages are a PDF the engine wrote, as xelatex has
        // xdvipdfmx make it: an XDV here is one no host's files could make
        // a PDF of)
        let mut errors = errors;
        // (pages shipped and no output file, and nothing said why: the
        // pages' writers ran on a pass whose pages had not all finished,
        // the engine's failure; never a build that finished)
        if errors.is_empty()
            && pages > 0
            && layout.is_none()
            && pdf_bytes.is_empty()
            && dvi_bytes.is_empty()
        {
            errors.push(format!(
                "PhiTeX made no output file for the {pages} pages shipped: the pages' writers ran before every page had finished (a bug in PhiTeX)"
            ));
        }
        if self.job.engine.output == tex::Output::Xdv && !dvi_bytes.is_empty() {
            errors.push("no xdvipdfmx here: XeTeX's XDV is not made a PDF".to_owned());
        }
        let wall = t0.elapsed();
        if phitex_tex::tex_time() {
            let shown: Vec<String> = phases.iter().map(|(n, d)| format!("{n} {d:?}")).collect();
            eprintln!("session phases ({why}): {}", shown.join(", "));
        }
        let empty_pdf = pages == 0 && b.empty_pdf();
        let mut report = Report {
            out: Output {
                pdf: pdf_bytes,
                dvi: dvi_bytes,
                writes,
                shell_files,
                pages,
                pages_changed,
                page_hashes: hashes,
                errors,
                history_error,
                log,
                layout,
                empty_pdf,
            },
            edit_line,
            runs: vec![RunInfo {
                wall,
                // (a text taken before the engine's first step, while the
                // format loaded, is not among the engine's)
                absorbed: s
                    .absorbed
                    .len()
                    .max(usize::from(self.absorbed_at.is_some())),
                why: why.to_owned(),
                commands_run: s.nodes_run,
                rounds: s.loop_rounds,
                live: s.live,
                threads: s.threads,
                // (the engine's own measure: the client's is a profile
                // build's only, zero in a release)
                busy: if s.busy.is_zero() { s.engine_busy } else { s.busy },
                engine_wall: s.wall,
                runs: s.runs,
                wasted: s.engine_wasted,
                critical_path: s.critical_path,
                peak_running: s.peak_running,
                batches: s.batches,
                batches_inline: s.batches_inline,
                max_batch: s.jobs_max_batch,
                speculations: s.speculations,
                confirmations: s.confirmations,
                mispredictions: s.mispredictions,
                fuel_outs: s.fuel_outs,
                max_ready: s.max_ready,
                hints: [
                    s.nodes_bounded,
                    s.nodes_any,
                    s.regime_violations,
                    s.undeclared_definitions,
                    s.stops,
                    s.pending_waits,
                ],
                rss_kb: s.rss_kb,
                values_bytes: s.values_bytes,
                collections: s.collections,
            }],
            unsettled: !no_fixpoint.is_empty(),
            internal,
            diagnostics,
            warnings,
            format_failed: false,
            settled: Some(b.settled_key()),
            diagnostics_pending,
            notes: std::iter::once(format!(
                "{} nodes run of {} live, {} runs, {} cutoffs, {} loop rounds (runs by pass {:?}), realised cp {} nodes; guesses refuted: {} claims, {} effects, {} claim siblings, {} definitions; {} nodes placed, {} freed",
                s.nodes_run,
                s.live,
                s.runs,
                s.cutoffs,
                s.loop_rounds,
                s.pass_runs,
                s.realised_critical_path,
                s.claims_refuted,
                s.effects_refuted,
                s.claim_siblings,
                s.defs_refuted,
                s.created,
                s.freed
            ))
            .chain(std::iter::once({
                let (nodes, units, values) = b.sizes();
                // (the process's resident set, as the host knows it)
                let rss = self.host.resident_kb();
                format!(
                    "engine tables: {nodes} nodes, {units} units, {values} values, {rss} kB resident, {} us collecting ({} nodes freed)",
                    gc.0.as_micros(),
                    gc.1
                )
            }))
            .collect(),
            wall,
        };
        // (the engine failed: its account written for a bug report and
        // named after the errors; the engine dropped, so the next build
        // starts cold instead of running the failed node again)
        if let Some(internal) = report.internal.clone() {
            // (`the main file byte N`, the engine's place in the main
            // text, said as its line)
            if let Some(text) = &self.built_text {
                let file = self.job.file.clone();
                let at_line = |s: &str| main_byte_as_line(s, text, &file);
                report.out.errors = report.out.errors.iter().map(|e| at_line(e)).collect();
                report.internal = Some(at_line(&internal));
            }
            let internal = report.internal.clone().unwrap_or(internal);
            let threads = report.runs.last().map_or(0, |x| x.threads);
            if let Some(p) = self.host.failure_report(
                &self.job.file,
                why,
                threads,
                &internal,
                &report.out.errors,
            ) {
                report.out.errors.push(format!("the report for it: {p}"));
            }
            self.build = None;
            self.built_text = None;
        }
        report
    }

    /// File `name`'s bytes as a diagnostic names it: the main text as the
    /// build read it, another file from the host (none: not readable).
    pub fn source(&self, name: &str) -> Option<Vec<u8>> {
        let n = plain_name(name);
        if n == plain_name(&self.job.path.to_string_lossy()) {
            return self.built_text.as_deref().map(tex::bytes);
        }
        // (an editor's unsaved buffer of it: the text the build read, not
        // the disk's older one, where a problem typed since lies past its
        // end and would lose its column)
        if let Some(t) = buffered(&*self.host, &self.buffers, &n) {
            return Some(tex::bytes(&t));
        }
        self.host.read(Path::new(&n))
    }

    /// The pages' glyph origins and the files they name, where the build
    /// keeps them (the viewer's `origins`).
    pub fn origins(&self) -> Option<crate::view::Origins> {
        let b = self
            .build
            .as_ref()
            .filter(|_| self.job.origins || self.job.synctex)?;
        Some(crate::view::Origins {
            pages: b.all_page_origins(),
            files: b.origin_files(),
        })
    }

    /// The pages' origins ([`Session::origins`]) with the pages whose
    /// origins changed since the last ask and the edits since then,
    /// `(file, at, delta)` in [`crate::view::Origins`]' file indices
    /// ([`phitex_tex::Build::origins_update`]: a viewer that keeps the
    /// pages' origins shifts its offsets by the deltas and asks again for
    /// those pages only), made at once; none where the build keeps no
    /// origins.
    pub fn origins_update(&self) -> Option<(crate::view::Origins, crate::view::OriginsChanged)> {
        let b = self
            .build
            .as_ref()
            .filter(|_| self.job.origins || self.job.synctex)?;
        let (pages, changed, edits) = b.origins_update();
        Some((
            crate::view::Origins {
                pages,
                files: b.origin_files(),
            },
            crate::view::OriginsChanged {
                pages: changed,
                edits,
            },
        ))
    }

    /// The pages (0 the first) byte `at` of `file`'s lines were placed on
    /// (`phitex_tex::Build::pages_of_source`): none known, empty.
    #[must_use]
    pub fn pages_of_source(&self, file: &str, at: usize) -> Vec<usize> {
        self.build
            .as_ref()
            .filter(|_| self.job.origins || self.job.synctex)
            .map(|b| b.pages_of_source(file, u32::try_from(at).unwrap_or(u32::MAX)))
            .unwrap_or_default()
    }

    /// The bibliography databases the build names, as files: the `.aux`'s
    /// `\\bibdata{a,b}` (BibTeX's: `a.bib`, `b.bib`), else the `.bcf`'s
    /// datasources (biblatex's).
    #[must_use]
    pub fn bib_databases(&self) -> Vec<String> {
        let written = |ext: &str| {
            let name = format!("{}.{ext}", self.job.jobname);
            self.build
                .as_ref()
                .and_then(|b| {
                    b.files_shared()
                        .iter()
                        .find(|(n, _)| *n == name)
                        .map(|(_, t)| t.clone())
                })
                .or_else(|| {
                    self.sink
                        .get(&name)
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                })
                .unwrap_or_default()
        };
        let mut out: Vec<String> = Vec::new();
        for l in written("aux").lines() {
            if let Some(list) = l.strip_prefix("\\bibdata{").and_then(|r| r.split_once('}')) {
                for d in list.0.split(',').map(str::trim).filter(|d| !d.is_empty()) {
                    let d = tex::name(d);
                    let f = if d.ends_with(".bib") {
                        d
                    } else {
                        format!("{d}.bib")
                    };
                    if !out.contains(&f) {
                        out.push(f);
                    }
                }
            }
        }
        if out.is_empty() {
            for part in written("bcf").split("<bcf:datasource").skip(1) {
                if let Some(f) = part
                    .split_once('>')
                    .and_then(|(_, r)| r.split_once('<'))
                    .map(|(f, _)| tex::name(f.trim()))
                    && !f.is_empty()
                    && !out.contains(&f)
                {
                    out.push(f);
                }
            }
        }
        out
    }

    /// Each citation key's label and number as the build's `.aux` gives
    /// them (`\\bibcite`; the `cites` op's): the .aux the build wrote, at
    /// its fixed point, whether or not the outputs are written; else as
    /// the output directory has it.
    #[must_use]
    pub fn cite_labels(&self) -> (HashMap<String, String>, HashMap<String, String>) {
        let name = format!("{}.aux", self.job.jobname);
        let aux = self
            .build
            .as_ref()
            .and_then(|b| b.files().into_iter().find(|(n, _)| *n == name))
            .map(|(_, t)| t)
            .or_else(|| {
                self.sink
                    .get(&name)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
            })
            .unwrap_or_default();
        (crate::cites::bibcites(&aux), crate::cites::bibnumbers(&aux))
    }

    /// What the viewer's reads of this build are answered from, taken
    /// now and answered on any thread whatever the session becomes
    /// ([`Reads`]): the pages' origins and the places on them, the
    /// citations' labels. None without a build.
    #[must_use]
    pub fn reads(&self) -> Option<Reads> {
        let b = self.build.as_ref()?;
        let origins = (self.job.origins || self.job.synctex).then(|| Arc::new(b.origins_capture()));
        Some(Reads {
            origins,
            aux: self.written("aux"),
            toc: self.toc(),
        })
    }

    /// The table of contents' entries the build wrote to its `.aux` files
    /// ([`crate::toc::from_aux`]).
    fn toc(&self) -> String {
        let files = self.build.as_ref().map(Build::files_shared);
        let file = |name: &str| -> Option<String> {
            let name = tex::name(name);
            let bare = name.trim_start_matches("./");
            files
                .as_ref()?
                .iter()
                .find(|(n, _)| n.trim_start_matches("./") == bare)
                .map(|(_, t)| t.clone())
                .or_else(|| {
                    self.sink
                        .get(bare)
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                })
        };
        crate::toc::from_aux(&self.written("aux"), &file)
    }

    /// The text of `JOB.ext` as the build wrote it, at its fixed point,
    /// else as the output directory has it (empty: none).
    fn written(&self, ext: &str) -> String {
        let name = format!("{}.{ext}", self.job.jobname);
        self.build
            .as_ref()
            .and_then(|b| {
                b.files_shared()
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, t)| t.clone())
            })
            .or_else(|| {
                self.sink
                    .get(&name)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
            })
            .unwrap_or_default()
    }

    /// The document's outline from its table of contents' entries
    /// ([`crate::toc`]): the viewer's entries, each placed where the pages
    /// show its heading (`pages`: the PDF's); none without an entry.
    #[must_use]
    pub fn outline(&self, pages: usize) -> serde_json::Value {
        let toc = self.toc();
        let snap = self
            .build
            .as_ref()
            .filter(|_| !toc.is_empty() && (self.job.origins || self.job.synctex))
            .map(phitex_tex::Build::origins_snapshot);
        outline_of(&toc, snap, pages)
    }

    /// Page `k`'s glyph origins (0 the first), made for that page alone
    /// (its answer kept while its nodes are, shifted where they only
    /// moved), and the files origins name: none without origins or a
    /// build.
    #[must_use]
    pub fn page_origins(
        &self,
        k: usize,
    ) -> Option<(Vec<String>, Option<Arc<phitex_tex::PageOrigins>>)> {
        let b = self
            .build
            .as_ref()
            .filter(|_| self.job.origins || self.job.synctex)?;
        let page = b.page_origins(k);
        Some((b.origin_files(), page))
    }

    /// [`Session::page_origins`] (none: no origins kept, as an empty
    /// answer), given up (`None`) once `stop` says so
    /// ([`phitex_tex::Build::page_origins_until`]).
    pub fn page_origins_until(
        &self,
        k: usize,
        stop: &dyn Fn(bool) -> bool,
    ) -> Option<(Vec<String>, Option<Arc<phitex_tex::PageOrigins>>)> {
        let Some(b) = self
            .build
            .as_ref()
            .filter(|_| self.job.origins || self.job.synctex)
        else {
            return Some((Vec::new(), None));
        };
        let page = b.page_origins_until(k, stop)?;
        Some((b.origin_files(), page))
    }

    /// The main text with the editor's buffer for it, if there is one.
    /// The last build's diagnostics at their places (TeX's errors and
    /// warnings, the engine's), made now: an edit's report leaves them
    /// for when the editing pauses ([`Report::diagnostics_pending`]).
    pub fn diagnostics_now(&self) -> Vec<phitex_tex::Diagnostic> {
        let mut ds = self
            .build
            .as_ref()
            .map(phitex_tex::Build::diagnostics)
            .unwrap_or_default();
        crate::failure::engine_needed(&mut ds, self.job.engine.name);
        ds
    }

    fn text_now(&self) -> Arc<str> {
        let name = plain_name(&self.job.path.to_string_lossy());
        self.buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .find(|(n, _)| *n == plain_name(&self.job.file) || *n == name)
            .and_then(|(_, t)| t.as_deref().map(Arc::from))
            .unwrap_or_else(|| self.text.clone())
    }

    /// XeTeX's PDF as xelatex makes it (`xdvipdfmx -q -E -o JOB.pdf`,
    /// dated as the job), its files the host's for the document's
    /// directory; none for `-no-pdf`, or a host without dvipdfmx's files.
    fn xdv_pdf(&self) -> Option<phitex_tex::XdvPdf> {
        if self.job.engine.output != tex::Output::Xdv {
            return None;
        }
        let dir = self
            .job
            .path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        Some(phitex_tex::XdvPdf {
            name: format!("{}.pdf", self.job.jobname),
            date: (self.job.pdf_date, self.job.pdf_zone),
            files: crate::dvipdf::with_job_files(
                self.host.xdv_files(&dir)?,
                self.host.clone(),
                dir.clone(),
            ),
            live: self.sink.updates() || self.view_layout,
        })
    }

    /// The warning, at no place, of a build that made its format though
    /// the release publishes one of that name ([`Host::publishes_format`]):
    /// the release's could not be had or did not hold (a pack table
    /// without it, a format made for another engine), and every first
    /// build of this engine is slow until that is fixed. Said once, on
    /// the build that made it; none otherwise.
    fn format_unpublished(&self) -> Option<phitex_tex::Diagnostic> {
        let name = self
            .making_format
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()?;
        if !self.host.publishes_format(&name) {
            return None;
        }
        Some(phitex_tex::Diagnostic {
            file: self.job.file.clone(),
            range: (0, 0),
            line: 0,
            severity: phitex_tex::Severity::Warning,
            message: format!(
                "PhiTeX could not use the prebuilt {} format and made its own: the PDF is right, \
                 but this first build was slow. Update PhiTeX; if it happens again, open an issue \
                 at https://github.com/accl-kaust/PhiTeX/issues/new/choose (format {name})",
                self.job.engine.name
            ),
            context: String::new(),
            help: None,
        })
    }

    /// The format's text (its ini file read, as `-ini` reads it: none
    /// for `-ini` jobs), and its evaluated state from the cache with the
    /// key it was stored with.
    #[allow(clippy::type_complexity, reason = "one caller")]
    fn prelude(&self) -> Result<(Option<String>, Option<([u8; 32], Vec<u8>)>), String> {
        if self.job.ini {
            return Ok((None, None));
        }
        let ini = self.job.engine.ini;
        if !self.host.has_format_file(ini) {
            return Err(format!("can't find {ini} (kpathsea)"));
        }
        let text = format!("\\input {ini}\n");
        let cached = self
            .store
            .as_ref()
            .and_then(|c| c.format(&self.format_name(&text)));
        Ok((Some(text), cached))
    }

    /// The format's name in the cache: its engine, the engine's identity
    /// (another engine's format is never read; a binary that changed only
    /// elsewhere reads it), its text's hash.
    fn format_name(&self, text: &str) -> String {
        format!(
            "{}-{:016x}-{:016x}",
            self.job.engine.name,
            phitex_tex::engine_id(),
            tex::Fnv::new().add(text.as_bytes()).0
        )
    }

    /// The key sets the last session stored (the store's `wkeys`, the
    /// document's read-back key sets, [`Build::wkeys`]: the next
    /// session's round-one guesses): one file per line, its name then
    /// its keys, separated by NUL.
    fn load_wkeys(&self) -> Vec<(String, Vec<String>)> {
        let Some(c) = &self.store else {
            return Vec::new();
        };
        c.get(Key::Doc("wkeys"))
            .map(|b| wkeys_of(&b))
            .unwrap_or_default()
    }

    fn store_wkeys(&self, b: &Build) {
        let Some(c) = &self.store else {
            return;
        };
        let out = wkeys_bytes(&b.wkeys());
        // (the bytes last stored here: the cache's file not read again
        // to see that nothing changed)
        let mut last = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        if last.0.as_deref() == Some(out.as_bytes()) {
            return;
        }
        if c.get(Key::Doc("wkeys")).as_deref() != Some(out.as_bytes()) {
            c.put(Key::Doc("wkeys"), out.as_bytes());
        }
        last.0 = Some(out.into_bytes());
    }

    /// The files the job writes as an earlier run left them in the
    /// output directory ([`Options::written_init`], a fixpoint's): those
    /// the last session's job wrote, or the last run's log names, that
    /// are there. Their bytes as TeX
    /// reads them, one character each, as [`Session::write`] wrote them.
    ///
    /// latexmk's first run: the job's `.aux` file, written as latexmk
    /// writes it where there is none ([`LATEXMK_AUX`]), else as it is.
    fn written_init(&self) -> Vec<(String, String)> {
        if !self.job.fixpoint {
            return Vec::new();
        }
        if self.from_nothing {
            return vec![(format!("{}.aux", self.job.jobname), LATEXMK_AUX.to_owned())];
        }
        let read = |n: &str| -> Option<String> {
            let bytes = self.sink.get(n)?;
            Some(bytes.iter().map(|&c| char::from(c)).collect())
        };
        // (the store's `wnames`: the names of the files the document's job
        // wrote in the last session, [`Build::files`])
        let mut out: Vec<(String, String)> = match &self.store {
            Some(c) => c
                .get(Key::Doc("wnames"))
                .map(|b| {
                    wnames_of(&b)
                        .into_iter()
                        .filter(|n| out_name_ok(n))
                        .filter_map(|n| {
                            let t = read(&n)?;
                            Some((n, t))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            None => Vec::new(),
        };
        // (and those the last run's log says it opened for writing, §1374's
        // `\openoutN = `name'.`: a run by another TeX, or by a session
        // whose cache is gone)
        let log = read(&format!("{}.log", self.job.jobname)).unwrap_or_default();
        for l in log.lines() {
            let Some(n) = l
                .strip_prefix("\\openout")
                .and_then(|r| r.split_once(" = `"))
                .and_then(|(_, r)| r.strip_suffix("'."))
                .map(tex::name)
            else {
                continue;
            };
            if out_name_ok(&n)
                && !out.iter().any(|(m, _)| *m == n)
                && let Some(t) = read(&n)
            {
                out.push((n, t));
            }
        }
        let aux = format!("{}.aux", self.job.jobname);
        if !out.iter().any(|(n, _)| *n == aux) {
            let text = read(&aux).unwrap_or_else(|| LATEXMK_AUX.to_owned());
            out.push((aux, text));
        }
        out
    }

    /// What the tools made in the document's last build
    /// ([`Options::made_init`], a fixpoint's): the store's `toolmade`,
    /// as TeX's next run finds the `.bbl` the tool left.
    fn made_init(&self) -> Vec<u8> {
        if !self.job.fixpoint || self.from_nothing {
            return Vec::new();
        }
        self.store
            .as_ref()
            .and_then(|c| c.get(Key::Doc("toolmade")))
            .unwrap_or_default()
    }

    fn store_made(&self, b: &Build) {
        let Some(c) = &self.store else {
            return;
        };
        // (made from the same values as last stored: the same bytes, none
        // made or compared: Grail's .bbl, 0.4 ms an edit)
        let from = b.made_source();
        phitex_tex::timeline::lap("session: the made files' source");
        let mut last = self
            .made_stored
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if last.as_ref().is_some_and(|(f, _)| *f == from) {
            return;
        }
        let out = b.export_made();
        if last.as_ref().is_some_and(|(_, o)| *o == out) {
            last.as_mut().expect("compared").0 = from;
            return;
        }
        if c.get(Key::Doc("toolmade")).as_deref() != Some(out.as_slice()) {
            c.put(Key::Doc("toolmade"), &out);
        }
        *last = Some((from, out));
    }

    fn store_wnames(&self, b: &Build) {
        let Some(c) = &self.store else {
            return;
        };
        let names: Vec<String> = b.files_shared().iter().map(|(n, _)| n.clone()).collect();
        let out = wnames_bytes(&names);
        let mut last = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        if last.2.as_deref() == Some(out.as_bytes()) {
            return;
        }
        if c.get(Key::Doc("wnames")).as_deref() != Some(out.as_bytes()) {
            c.put(Key::Doc("wnames"), out.as_bytes());
        }
        last.2 = Some(out.into_bytes());
    }

    /// The format the package loads' records are kept beside
    /// ([`Build::export_pkgrec`]: the store's `pkgrec` of it, shared by
    /// every document built with it); none for `-ini` jobs.
    fn pkgrec_key(&self) -> Option<String> {
        if self.job.ini {
            return None;
        }
        let text = format!("\\input {}\n", self.job.engine.ini);
        Some(self.format_name(&text))
    }

    /// Whether the document nodes' records are kept
    /// ([`Build::export_noderec`]: the store's `noderec`, the document's
    /// own).
    fn noderec_kept(&self) -> bool {
        !self.job.ini && self.job.node_records
    }

    /// The session idle: what the edits left the build to clear away
    /// ([`phitex_tex::Build::sweep_while`]), while `go` says to.
    pub fn sweep_while(&self, go: &mut dyn FnMut(bool) -> bool) {
        if let Some(b) = &self.build {
            b.sweep_while(go);
        }
    }

    /// Whether [`Session::sweep_while`] has anything to do.
    #[must_use]
    pub fn sweep_due(&self) -> bool {
        self.build
            .as_ref()
            .is_some_and(phitex_tex::Build::sweep_due)
    }

    /// The package loads' and the document nodes' records stored, when
    /// a build changed them since last stored: once the session is idle
    /// (`phitex build` after its build, `watch` when no event came for a
    /// while and when it quits), not after every build.
    pub fn flush_records(&mut self) {
        if let Some(b) = &self.build {
            b.tidy();
        }
        if !self.records_dirty {
            return;
        }
        self.records_dirty = false;
        if let Some(b) = &self.build {
            self.store_pkgrec(b);
            phitex_tex::timeline::lap("session: the loads' records stored");
            self.store_noderec(b);
        }
    }

    /// The package loads' records the build changed, each stored by its
    /// key ([`pkgrec_name`]) unless stored so already.
    fn store_pkgrec(&self, b: &Build) {
        let (Some(c), Some(n)) = (&self.store, self.pkgrec_key()) else {
            return;
        };
        let mut last = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        let recs = b.changed_pkgrecs();
        phitex_tex::timeline::lap("session: the loads' records made");
        for (k, recs) in recs {
            let h = tex::Fnv::new().add(&recs).0;
            if last.1.get(&k) != Some(&h) {
                c.put(Key::Format(&n, &pkgrec_name(&k)), &recs);
                last.1.insert(k, h);
            }
        }
    }

    /// The runs of the package loads the build ran, stored whole
    /// ([`Build::fresh_pkgmemos`]): a later build of the document applies
    /// them. Made of what the loads left, 0.2 s for a large class: only
    /// once the build has been told of, off every wait (with the
    /// persisted graph's save, or as a session ends). `stop` is asked
    /// between two loads: the rest at the next call.
    pub fn flush_runs(&self, stop: &dyn Fn() -> bool) {
        let (Some(b), Some(c), Some(n)) = (&self.build, &self.store, self.pkgrec_key()) else {
            return;
        };
        b.fresh_pkgmemos_until(stop, &mut |k, runs| {
            c.put(Key::Format(&n, &pkgmemo_name(k)), runs);
        });
    }

    fn store_noderec(&self, b: &Build) {
        let Some(c) = self.store.as_ref().filter(|_| self.noderec_kept()) else {
            return;
        };
        let recs = b.export_noderec();
        let mut last = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        if last.3.as_deref() == Some(recs.as_slice()) {
            return;
        }
        if !recs.is_empty() && c.get(Key::Doc("noderec")).as_deref() != Some(recs.as_slice()) {
            c.put(Key::Doc("noderec"), &recs);
        }
        last.3 = Some(recs);
    }

    fn store_prelude(&self, b: &Build, prelude: Option<&str>, had: Option<[u8; 32]>) {
        let (Some(c), Some(text)) = (&self.store, prelude) else {
            return;
        };
        let key = b.prelude_key();
        // (none: the format's evaluation did not finish cleanly, and is not
        // kept: its errors would come back at every run)
        if had != Some(key) {
            let t = Instant::now();
            let Some(bytes) = b.export_prelude() else {
                return;
            };
            let exported = t.elapsed();
            c.put_format(&self.format_name(text), &key, &bytes);
            if phitex_tex::tex_time() {
                eprintln!(
                    "time: format stored: export {exported:?}, write {:?} ({} bytes)",
                    t.elapsed().saturating_sub(exported),
                    bytes.len()
                );
            }
        }
    }

    /// What the builds read, for a watch's file events ([`Watched`]):
    /// every name TeX asked the finder for (found or not: a file that
    /// appears is a change too) with the paths of those found, and the
    /// names the tools' searches asked for. Empty before a build.
    pub fn watched(&self) -> Watched {
        let mut w = Watched::default();
        // (the main file: never asked of the finder, it is what the build begins with)
        w.names.push(plain_name(&self.job.path.to_string_lossy()));
        w.paths.push(self.job.path.clone());
        // (wherever found, in any folder, but the distribution's files:
        // TeX Live's or Shelf's, which no one edits)
        let ours = |p: &Path| !self.host.distribution(p);
        for (n, _, p, mine) in &self.inputs {
            w.names.push(plain_name(n));
            if let Some(p) = p.as_ref().filter(|_| *mine) {
                w.paths.push(p.clone());
            }
        }
        if let Some(b) = &self.build {
            w.names
                .extend(b.tool_reads().into_iter().map(|(n, _)| plain_name(&n)));
            w.paths.extend(
                b.tool_paths()
                    .into_iter()
                    .map(|(_, p)| PathBuf::from(p))
                    .filter(|p| ours(p)),
            );
        }
        w.built = self.build.is_some();
        w
    }

    /// The names the builds asked the finder for (`inputs`)
    /// that stand for one of `changed` (as found, or as named): by the
    /// names and the files kept, no lookup; a changed name equal to
    /// none is one of the files of its file name on disk. Then the
    /// changed files TeX did not read, for the tools that read them, each
    /// by the path their search found it at where one did.
    fn reads_of(&self, changed: &[String]) -> (Vec<String>, Vec<String>) {
        if changed.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut hit = vec![false; self.inputs.len()];
        // (a changed file TeX did not read: staged too, for a tool that
        // read it, BibTeX's `.bib`, a `.bst`, makeindex's `.ist`; the
        // engine stages only what one of its runs read, else nothing)
        let mut tools: Vec<String> = Vec::new();
        let tool_paths: Vec<String> = self
            .build
            .as_ref()
            .map(|b| b.tool_paths().into_iter().map(|(_, p)| p).collect())
            .unwrap_or_default();
        // (the file name alike in any case: on a case-insensitive file
        // system a file renamed in case only, `Part.tex` for the `part.tex`
        // read, is the same file, which the host's same_file says)
        let alike = |a: Option<&std::ffi::OsStr>, b: Option<&std::ffi::OsStr>| match (a, b) {
            (Some(a), Some(b)) => {
                a == b || a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
            }
            _ => a == b,
        };
        let base_is =
            |p: &str, base: Option<&std::ffi::OsStr>| alike(Path::new(p).file_name(), base);
        for c in changed {
            let mut any = false;
            for &i in self.inputs_by.change.get(c).into_iter().flatten() {
                hit[i] = true;
                any = true;
            }
            if any {
                continue;
            }
            let base = Path::new(c).file_name();
            for (i, (_, _, f, _)) in self.inputs.iter().enumerate() {
                if let Some(f) = f
                    && alike(f.file_name(), base)
                    && self.host.same_file(&plain_name(&f.to_string_lossy()), c)
                {
                    hit[i] = true;
                    any = true;
                }
            }
            // (a tool's file by where its search found it: staged under
            // that path, `../common/refs.bib` for a `.bib` of BIBINPUTS)
            let found_as = tool_paths
                .iter()
                .find(|p| plain_name(p) == *c || (base_is(p, base) && self.host.same_file(p, c)));
            let c = found_as.unwrap_or(c);
            if !any && !tools.contains(c) {
                tools.push(c.clone());
            }
        }
        let out: Vec<String> = self
            .inputs
            .iter()
            .zip(hit)
            .filter(|(_, h)| *h)
            .map(|((n, ..), _)| n.clone())
            .collect();
        tools.retain(|t| !out.contains(t));
        (out, tools)
    }

    /// The main file's name as TeX prints it (`./story.tex`).
    fn printed_name(&self) -> String {
        let p = self.job.path.to_string_lossy();
        if p.starts_with('/') || p.starts_with("./") || p.starts_with("../") {
            p.into_owned()
        } else {
            format!("./{p}")
        }
    }

    /// The format's files: the host's format finder, else the job's.
    fn format_finder(&self) -> Finder {
        if let Some(f) = self.host.format_finder() {
            return f;
        }
        let host = self.host.clone();
        Arc::new(move |name: &str| {
            let p = host.locate_key(name)?;
            let bytes = host.read(&p)?;
            Some((p.to_string_lossy().into_owned(), bytes))
        })
    }

    /// Files by the host, as TeX names them: an editor's buffer for one
    /// first.
    fn finder(&self) -> Finder {
        let host = self.host.clone();
        let buffers = self.buffers.clone();
        let stamps = self.stamps.clone();
        let located = self.located.clone();
        Arc::new(move |name: &str| {
            let Some(p) = host.locate_key(name) else {
                // (a file the host does not have, but the editor has a
                // buffer of: a project's file all the same, one made in
                // the editor and not given to the host or saved yet
                // (Overleaf's new `late.tex`, its `set_file` the first
                // word of it). Found by the name as kpathsea finds TeX's
                // in the project's folder: with `.tex` first where the
                // name has not that suffix. The font side's names are
                // never an editor's.)
                if phitex_tex::font_name(name).is_some() {
                    return None;
                }
                let plain = plain_name(name);
                let mut names = Vec::with_capacity(2);
                if !plain.ends_with(".tex") {
                    names.push(format!("{plain}.tex"));
                }
                names.push(plain);
                let bufs = buffers.lock().unwrap_or_else(PoisonError::into_inner);
                return names.into_iter().find_map(|n| {
                    let t = bufs.iter().rev().find(|(b, _)| *b == n)?.1.as_ref()?;
                    Some((format!("./{n}"), tex::bytes(t)))
                });
            };
            let shown = p.to_string_lossy().into_owned();
            let bytes = if let Some(t) = buffered(&*host, &buffers, &shown) {
                // (an editor's text: no key of the disk's holds for it)
                stamps
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&p);
                tex::bytes(&t)
            } else {
                let k = host.stamp(&p);
                let b = host.read(&p)?;
                if let Some(k) = k {
                    let mut m = stamps.lock().unwrap_or_else(PoisonError::into_inner);
                    match m.get_mut(&p) {
                        Some(old) if *old != k => old.clear(),
                        Some(_) => {}
                        None => {
                            m.insert(p.clone(), k);
                        }
                    }
                }
                b
            };
            host.fed(&p, &bytes);
            located
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(name.to_owned(), p);
            Some((shown, bytes))
        })
    }

    /// The tools' files by the host's searches, an editor's buffer for
    /// one first, as [`Session::finder`] gives TeX's: a tool reads the
    /// text TeX would (BibTeX's `.bib` as the editor has it, at a cold
    /// build too, a Clean rebuild's).
    ///
    /// Each search is kept ([`Session::tool_reads`]) with the key of the
    /// file it found ([`Session::stamps`]), taken before the bytes the
    /// tool is given are read, as TeX's are: a Rebuild or `r` reads it
    /// again when its key moved. A name its search does not find that the
    /// editor has a buffer of (a `.bib` made in the editor, not saved) is
    /// the buffer's, at `./name`, as TeX's finder finds one.
    fn tool_finder(&self) -> Option<phitex_tex::ToolFinder> {
        let search = self.host.tool_finder()?;
        let (host, buffers) = (self.host.clone(), self.buffers.clone());
        let (stamps, reads) = (self.stamps.clone(), self.tool_reads.clone());
        Some(Arc::new(move |s: phitex_tex::ToolSearch, name: &str| {
            let found = search(s, name);
            {
                let path = found.as_ref().map(|(p, _)| PathBuf::from(p));
                let mut r = reads.lock().unwrap_or_else(PoisonError::into_inner);
                match r.iter_mut().find(|(t, n, _)| *t == s && n == name) {
                    Some(e) => e.2 = path,
                    None => r.push((s, name.to_owned(), path)),
                }
            }
            let Some((p, bytes)) = found else {
                let plain = plain_name(name);
                let bufs = buffers.lock().unwrap_or_else(PoisonError::into_inner);
                let t = bufs.iter().rev().find(|(b, _)| *b == plain)?.1.as_ref()?;
                return Some((format!("./{plain}"), tex::bytes(t)));
            };
            let path = PathBuf::from(&p);
            let bytes = if let Some(t) = buffered(&*host, &buffers, &p) {
                // (an editor's text: no key of the disk's holds for it)
                stamps
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&path);
                tex::bytes(&t)
            } else if let Some(k) = host.stamp(&path) {
                // (read again after the key, the project's: what the search
                // read before it may be older than the key says; the
                // distribution's files do not change)
                let bytes = if host.distribution(&path) {
                    bytes
                } else {
                    host.read(&path).unwrap_or(bytes)
                };
                let mut m = stamps.lock().unwrap_or_else(PoisonError::into_inner);
                match m.get_mut(&path) {
                    Some(old) if *old != k => old.clear(),
                    Some(_) => {}
                    None => {
                        m.insert(path.clone(), k);
                    }
                }
                bytes
            } else {
                bytes
            };
            host.fed(&path, &bytes);
            Some((p, bytes))
        }))
    }

    /// Writes what the build made: `JOB.pdf` or `JOB.dvi` (with `main_too`),
    /// the files TeX wrote, `JOB.log`, `JOB.fls` (`-recorder`), through
    /// the host's sink.
    pub fn write(&self, r: &Report, main_too: bool) -> Result<Written, String> {
        let sink = &self.sink;
        let _held = sink.hold();
        sink.begin()?;
        phitex_tex::timeline::lap("write: the output directory");
        let mut files = Vec::new();
        let mut main = None;
        // (XeTeX's -no-pdf: the XDV file as `.xdv`)
        let xdv = |e: &'static str| {
            if e == "dvi" && self.job.engine.output == tex::Output::XdvFile {
                "xdv"
            } else {
                e
            }
        };
        let ext = r
            .main_output()
            .map_or(self.job.engine.output.ext(), |(e, _)| xdv(e));
        if let (Some(l), true, true) = (&r.out.layout, sink.updates(), main_too) {
            let p = sink.put_update(&format!("{}.pdf", self.job.jobname), l)?;
            phitex_tex::timeline::lap("write: the main output (an update section)");
            files.push((p.clone(), tex::ANY_BYTES));
            main = Some(p);
        }
        if let Some((e, _)) = r.main_output().filter(|_| main_too) {
            let shared = if r.out.pdf.is_empty() {
                &r.out.dvi
            } else {
                &r.out.pdf
            };
            let h = tex::fingerprint(shared);
            let p = sink.put_main(&format!("{}.{}", self.job.jobname, xdv(e)), shared, h)?;
            phitex_tex::timeline::lap("write: the main output");
            files.push((p.clone(), h));
            main = Some(p);
        }
        let mut put = |name: &str, bytes: &[u8]| -> Result<PathBuf, String> {
            let h = tex::fingerprint(bytes);
            let p = sink.put(name, bytes, h)?;
            files.push((p.clone(), h));
            Ok(p)
        };
        let mut ours: Vec<(&str, PathBuf)> = Vec::new();
        for (n, t) in &r.out.writes {
            // (TeX Live's `openout_any = p`: never outside the output
            // directory, never a dot file; a document can't overwrite
            // ~/.bashrc with `\openout`)
            if !out_name_ok(n) {
                eprintln!("phitex: not writing to {n} (openout_any = p)");
                continue;
            }
            let p = put(n, &tex::bytes(t))?;
            ours.push((n.as_str(), p));
        }
        // (a file the job writes and reads back, `.aux`, `.out`: what it
        // wrote is what the build holds of it, its read-back, so its key
        // is the written file's from now on, one not found when the build
        // began too. Kept as read, the watch's own write was a change
        // made outside to the next `r`, which read it again and evaluated
        // it: Grail's first `r` 4 ms of a round that ran no node)
        {
            let mut m = self.stamps.lock().unwrap_or_else(PoisonError::into_inner);
            let mut wrote = self.wrote.lock().unwrap_or_else(PoisonError::into_inner);
            for (n, written) in ours {
                let Some(p) = self.host.locate_key(n) else {
                    continue;
                };
                let kept = m.contains_key(&p)
                    || self
                        .inputs
                        .iter()
                        .any(|(i, found, ..)| !found && plain_name(i) == plain_name(n));
                if kept
                    && self
                        .host
                        .same_file(&p.to_string_lossy(), &written.to_string_lossy())
                    && let Some(now) = self.host.stamp(&p)
                {
                    wrote.insert(p.clone());
                    m.insert(p, now);
                }
            }
        }
        for (n, b) in &r.out.shell_files {
            if !out_name_ok(n) {
                continue;
            }
            match b {
                Some(b) => {
                    sink.dir_of(n)?;
                    put(n, b)?;
                }
                None => sink.remove(n),
            }
        }
        if !self.watching {
            put(
                &format!("{}.log", self.job.jobname),
                &tex::bytes(&r.out.log),
            )?;
        }
        if self.job.recorder {
            let fls = self.recorder(r, &format!("{}.{ext}", self.job.jobname));
            put(&format!("{}.fls", self.job.jobname), fls.as_bytes())?;
        }
        // (`-synctex`: from the pages' glyph origins, the files named from
        // the main file's directory)
        // (a watch's at idle, [`Session::write_synctex`]: the pages'
        // origins matched off the typing path)
        if self.job.synctex
            && let Some(b) = &self.build
        {
            if self.watching {
                self.synctex_due
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                // (what it is made from taken now, for a way out that
                // writes it while the next edit's build runs: the file of
                // the PDF file written, not of what the Build became)
                let cap = b.origins_capture();
                let root = self.synctex_root();
                sink.synctex_due(
                    &format!("{}.synctex.gz", self.job.jobname),
                    Some(Arc::new(move || {
                        crate::synctex::Writer::default().write_capture(&cap, &root)
                    })),
                );
            } else if let Some(Some(gz)) = self.synctex_bytes(&|_| false) {
                put(&format!("{}.synctex.gz", self.job.jobname), &gz)?;
                phitex_tex::timeline::lap("write: the SyncTeX file");
            }
        }
        phitex_tex::timeline::lap("write: the log, the files TeX wrote");
        Ok(Written { main, files })
    }

    /// `JOB.synctex.gz`'s bytes for the build as it is now (none when
    /// unchanged since the last made).
    #[allow(clippy::option_option)]
    fn synctex_bytes(&self, stop: &dyn Fn(bool) -> bool) -> Option<Option<Vec<u8>>> {
        let Some(b) = self.build.as_ref() else {
            return Some(None);
        };
        let root = self.synctex_root();
        self.synctex
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write_until(b, &root, stop)
    }

    /// The directory `JOB.synctex.gz` names the files from: the main
    /// file's.
    fn synctex_root(&self) -> PathBuf {
        let root = match self.job.path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
        self.host.canonical(&root)
    }

    /// Whether a watch's `JOB.synctex.gz` waits for idle.
    #[must_use]
    pub fn synctex_due(&self) -> bool {
        self.synctex_due.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// A watch's `JOB.synctex.gz`, left by the last build for idle, written
    /// now: the file and its bytes' hash (none when none was due or it
    /// is unchanged).
    ///
    /// # Errors
    /// The sink's.
    pub fn write_synctex(&self) -> Result<Option<(PathBuf, u64)>, String> {
        self.write_synctex_until(&|_| false)
    }

    /// [`Session::write_synctex`], given up between two pages once `stop`
    /// says so (an event waits: a keystroke never waits for it): still
    /// due then, the pages made so far kept for the next call.
    ///
    /// # Errors
    /// The sink's.
    pub fn write_synctex_until(
        &self,
        stop: &dyn Fn(bool) -> bool,
    ) -> Result<Option<(PathBuf, u64)>, String> {
        match self.synctex_made_until(stop) {
            Some(Some(gz)) => self.put_synctex(&gz).map(Some),
            _ => Ok(None),
        }
    }

    /// A watch's `JOB.synctex.gz`'s bytes, left by the last build for
    /// idle, made now, given up between two pages once `stop` says so
    /// (`None`: still due, the pages made so far kept for the next call;
    /// `Some(None)`: none due or none to write).
    #[allow(clippy::option_option)]
    pub fn synctex_made_until(&self, stop: &dyn Fn(bool) -> bool) -> Option<Option<Vec<u8>>> {
        use std::sync::atomic::Ordering::Relaxed;
        if !self.synctex_due.load(Relaxed) {
            return Some(None);
        }
        let gz = self.synctex_bytes(stop)?;
        self.synctex_due.store(false, Relaxed);
        Some(gz)
    }

    /// The last build's `JOB.synctex.gz` made now from its pages' glyph
    /// origins, whatever was made before (`phitex session pdf`); none
    /// without a build or its origins.
    pub fn synctex_now(&self) -> Option<Vec<u8>> {
        let b = self.build.as_ref()?;
        if !(self.job.origins || self.job.synctex) {
            return None;
        }
        crate::synctex::Writer::default().write_capture(&b.origins_capture(), &self.synctex_root())
    }

    /// `JOB.synctex.gz` written: the file and its bytes' hash.
    ///
    /// # Errors
    /// The sink's.
    pub fn put_synctex(&self, gz: &[u8]) -> Result<(PathBuf, u64), String> {
        let h = tex::fingerprint(gz);
        let name = format!("{}.synctex.gz", self.job.jobname);
        let p = self.sink.put(&name, gz, h)?;
        self.sink.synctex_due(&name, None);
        phitex_tex::timeline::lap("idle: the SyncTeX file");
        Ok((p, h))
    }

    /// The build's transcript as it is now, the job's `.log` (laid out
    /// here when a watch's builds skipped it: the viewer's "View log",
    /// `--report`).
    #[must_use]
    pub fn transcript(&self) -> String {
        self.build
            .as_ref()
            .map(|b| b.output_shared().1)
            .unwrap_or_default()
    }

    /// `JOB.log` written from the build as it is now (a watch's `--log`,
    /// when idle).
    ///
    /// # Errors
    /// The sink's.
    pub fn write_log(&self) -> Result<(), String> {
        let Some(b) = &self.build else {
            return Ok(());
        };
        let (_, log) = b.output_shared();
        self.sink
            .write(&format!("{}.log", self.job.jobname), &tex::bytes(&log))
    }

    /// `JOB.fls` as `-recorder` writes it, of what is known: the main
    /// file, the outputs.
    fn recorder(&self, r: &Report, out_name: &str) -> String {
        let mut s = String::new();
        let cwd = self.sink.here();
        s.push_str(&format!("PWD {}\n", cwd.display()));
        s.push_str(&format!("INPUT {}\n", self.job.path.display()));
        if self.build.is_some() {
            for (_, found, p, _) in &self.inputs {
                if let Some(p) = p.as_ref().filter(|_| *found) {
                    s.push_str(&format!("INPUT {}\n", p.display()));
                }
            }
        }
        let out = |n: &str| self.sink.path(n).display().to_string();
        for (n, _) in &r.out.writes {
            s.push_str(&format!("OUTPUT {}\n", out(n)));
        }
        if r.main_output().is_some() {
            s.push_str(&format!("OUTPUT {}\n", out(out_name)));
        }
        s.push_str(&format!(
            "OUTPUT {}\n",
            out(&format!("{}.log", self.job.jobname))
        ));
        s
    }

    /// What the terminal shows of the document's job, as TeX's own
    /// terminal with it on (`nonstop_mode`): `head`, the events less the
    /// log's alone, the end and `Transcript written on JOB.log.`
    /// ([`phitex_tex::Build::terminal`]); the log's text where the build
    /// is gone (the engine failed).
    #[must_use]
    pub fn terminal(&self, r: &Report, head: &str) -> String {
        let log = format!("{}.log", self.job.jobname);
        let log = print_file_name(&self.job.out_dir.join(&log).to_string_lossy());
        match &self.build {
            Some(b) => b.terminal(head, log.trim_start_matches("./")),
            None => r.out.log.clone(),
        }
    }
}

/// A file's name as TeX prints it: in quotes when it has a space.
fn print_file_name(name: &str) -> String {
    if name.contains(' ') {
        format!("\"{}\"", name.replace('"', ""))
    } else {
        name.to_owned()
    }
}

/// The notes a job's options that the native engine cannot do yet give, once.
pub fn waiting_notes(_job: &Job) -> Vec<String> {
    Vec::new()
}

/// The `.aux` file latexmk writes before its first run where the job has
/// none (latexmk.pl, `set_trivial_aux_fdb`): what LaTeX writes for a
/// one-page document without cross-references, so that such a document
/// needs one run, not two.
const LATEXMK_AUX: &str = "\\relax \n\\gdef \\@abspage@last{1}\n";

/// The build's time limit from `PHITEX_TIME_LIMIT_SECS` (`var`): that
/// many seconds, none for 0; unset or unreadable, the options' own
/// (`fallback`: none by default, as pdflatex has none, so a large
/// document's clean build is never cut short).
fn time_limit_of(var: Option<&str>, fallback: Option<Duration>) -> Option<Duration> {
    match var.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(0) => None,
        Some(secs) => Some(Duration::from_secs(secs)),
        None => fallback,
    }
}

/// Whether a file the document writes may be written under `name`
/// (kpathsea's `kpse_out_name_ok` in its paranoid mode, TeX Live's
/// default `openout_any = p`): a relative name, no `..` component, no
/// component that is a dot file.
fn out_name_ok(name: &str) -> bool {
    let p = Path::new(name);
    !p.is_absolute()
        && !name.starts_with('~')
        && p.components().all(|c| match c {
            std::path::Component::Normal(s) => !s.to_string_lossy().starts_with('.'),
            std::path::Component::CurDir => true,
            _ => false,
        })
}

/// A file's name without a leading `./`.
/// The session's inputs by name ([`Session::inputs`]' places), and by
/// each name a change of one comes as: its name, with `.tex`, the file
/// found ([`Session::reads_of`]).
#[derive(Default)]
struct InputIndex {
    name: HashMap<String, usize>,
    change: HashMap<String, Vec<usize>>,
}

impl InputIndex {
    /// Input `i`, named `n`, found at `p`.
    fn add(&mut self, n: &str, p: Option<&Path>, i: usize) {
        self.name.insert(n.to_owned(), i);
        let plain = plain_name(n);
        self.key(format!("{plain}.tex"), i);
        self.key(plain, i);
        if let Some(p) = p {
            self.key(plain_name(&p.to_string_lossy()), i);
        }
    }

    /// A change of `k` is one of input `i`.
    fn key(&mut self, k: String, i: usize) {
        let v = self.change.entry(k).or_default();
        if !v.contains(&i) {
            v.push(i);
        }
    }
}

/// [`Session::tool_reads`]' type: each search, the name, the file found.
type ToolReads = Arc<Mutex<Vec<(phitex_tex::ToolSearch, String, Option<PathBuf>)>>>;

fn plain_name(n: &str) -> String {
    n.strip_prefix("./").unwrap_or(n).to_owned()
}

/// An editor's text of the file at `path` (as the host found it), if it
/// has one: its latest buffer, by name or as the same file.
fn buffered(
    host: &dyn Host,
    buffers: &Mutex<Vec<(String, Option<String>)>>,
    path: &str,
) -> Option<String> {
    let key = plain_name(path);
    buffers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .rev()
        .find(|(n, _)| *n == key || host.same_file(n, &key))
        .and_then(|(_, t)| t.clone())
}

/// Shared bytes of a report's output, for the viewer.
pub fn shared(b: &[u8]) -> Arc<[u8]> {
    Arc::from(b)
}

/// The DVI preamble's comment TeX writes: `" TeX output YYYY.MM.DD:HHMM"`
/// (§617), of `epoch` in UTC (TeX Live's with `SOURCE_DATE_EPOCH`).
fn dvi_comment(epoch: i64) -> String {
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    // (days to a civil date: Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        " TeX output {y}.{m:02}.{d:02}:{:02}{:02}",
        secs / 3600,
        secs % 3600 / 60
    )
}

/// Whether two texts are equal (the same shared text at once).
fn same_text(a: &Arc<str>, b: &Arc<str>) -> bool {
    Arc::ptr_eq(a, b) || a == b
}

/// The line ends in `b`, eight bytes at a time.
fn newlines(b: &[u8]) -> usize {
    let (words, rest) = b.as_chunks::<8>();
    let mut c = 0usize;
    for w in words {
        let v = u64::from_ne_bytes(*w) ^ 0x0a0a_0a0a_0a0a_0a0a;
        let x = (v & 0x7f7f_7f7f_7f7f_7f7f).wrapping_add(0x7f7f_7f7f_7f7f_7f7f);
        c += (!(x | v | 0x7f7f_7f7f_7f7f_7f7f)).count_ones() as usize;
    }
    c + rest.iter().map(|&b| usize::from(b == b'\n')).sum::<usize>()
}

/// The first line (from 1) where `b` differs from `a` (none: equal):
/// the first differing byte found a block at a time, the line ends
/// before it counted a word at a time.
fn first_difference_line(a: &str, b: &str) -> Option<usize> {
    const B: usize = 4096;
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let m = x.len().min(y.len());
    let mut at = 0;
    while at + B <= m && x[at..at + B] == y[at..at + B] {
        at += B;
    }
    while at < m && x[at] == y[at] {
        at += 1;
    }
    if at == m && x.len() == y.len() {
        return None;
    }
    let (words, rest) = y[..at].as_chunks::<8>();
    let mut n = 0usize;
    for w in words {
        let v = u64::from_ne_bytes(*w) ^ 0x0a0a_0a0a_0a0a_0a0a;
        let t = (v & 0x7f7f_7f7f_7f7f_7f7f).wrapping_add(0x7f7f_7f7f_7f7f_7f7f);
        n += (!(t | v | 0x7f7f_7f7f_7f7f_7f7f)).count_ones() as usize;
    }
    n += rest.iter().map(|&c| usize::from(c == b'\n')).sum::<usize>();
    Some(n + 1)
}

/// The store's `wkeys` ([`Session::load_wkeys`]): one file per line, its
/// name then its keys, separated by NUL. (Its encoding is
/// [`crate::host::RECORDS_VERSION`]'s.)
fn wkeys_bytes(sets: &[(String, Vec<String>)]) -> String {
    let mut out = String::new();
    for (n, ks) in sets {
        out.push_str(n);
        for k in ks {
            out.push('\0');
            out.push_str(k);
        }
        out.push('\n');
    }
    out
}

fn wkeys_of(b: &[u8]) -> Vec<(String, Vec<String>)> {
    String::from_utf8_lossy(b)
        .lines()
        .filter_map(|l| {
            let mut xs = l.split('\0').map(str::to_owned);
            Some((xs.next()?, xs.collect()))
        })
        .collect()
}

/// The store's `wnames` ([`Session::written_init`]): a name a line.
/// (Its encoding is [`crate::host::RECORDS_VERSION`]'s.)
fn wnames_bytes(names: &[String]) -> String {
    let mut out = String::new();
    for n in names {
        out.push_str(n);
        out.push('\n');
    }
    out
}

fn wnames_of(b: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(b)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The store's name of the package load record under load key `key`
/// (beside the format: one per load, so a build reads and writes its
/// own loads' records only).
fn pkgrec_name(key: &str) -> String {
    format!("pkgrecs/{:016x}", tex::Fnv::new().add(key.as_bytes()).0)
}

/// The name a package load's kept runs are stored under beside the format
/// ([`phitex_tex::Build::fresh_pkgmemos`]).
fn pkgmemo_name(key: &str) -> String {
    format!("pkgmemo/{:016x}", tex::Fnv::new().add(key.as_bytes()).0)
}

/// `the main file byte N` in `s`, the engine's place in the main text
/// `text`, said as `file:line`; `s` as it is where it names none.
fn main_byte_as_line(s: &str, text: &str, file: &str) -> String {
    let key = "the main file byte ";
    let Some(k) = s.find(key) else {
        return s.to_owned();
    };
    let rest = &s[k + key.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let Ok(pos) = digits.parse::<usize>() else {
        return s.to_owned();
    };
    // (a byte inside a character, the engine's place in a line of UTF-8
    // text: the character's line; slicing there panicked over the
    // failure it reports, circularglyphs-doc's `©`, gate 41484960160)
    let lineno = text[..text.floor_char_boundary(pos.min(text.len()))]
        .matches('\n')
        .count()
        + 1;
    format!("{}{file}:{lineno}{}", &s[..k], &rest[digits.len()..])
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    /// `PHITEX_TIME_LIMIT_SECS=0` is no limit, as the engine's options
    /// read it: the scoreboard's cold builds set it so, and the watch
    /// read it as a limit of zero seconds, so every build ended at once
    /// with the engine's deadline (mc 80017: circuitikz "ran past its time
    /// limit" after 88 ms at every thread count).
    #[test]
    fn a_time_limit_of_zero_is_none() {
        let fb = Some(Duration::from_secs(600));
        assert_eq!(super::time_limit_of(Some("0"), fb), None);
        assert_eq!(super::time_limit_of(Some(" 0\n"), fb), None);
        assert_eq!(
            super::time_limit_of(Some("90"), fb),
            Some(Duration::from_secs(90))
        );
        assert_eq!(super::time_limit_of(None, fb), fb);
        assert_eq!(super::time_limit_of(Some("x"), fb), fb);
        // (unset, the engine's default: no limit, as pdflatex)
        assert_eq!(super::time_limit_of(None, None), None);
    }

    #[test]
    fn a_main_file_byte_inside_a_character_is_its_line() {
        let text = "a\n\u{a9} b\nc";
        // (byte 3 is inside `©`, bytes 2..4)
        assert_eq!(
            super::main_byte_as_line("stuck at the main file byte 3 here", text, "m.tex"),
            "stuck at m.tex:2 here"
        );
        assert_eq!(
            super::main_byte_as_line("stuck at the main file byte 99", text, "m.tex"),
            "stuck at m.tex:3"
        );
    }

    use super::*;

    /// The document's records' encodings as [`crate::host::RECORDS_VERSION`]
    /// 1 has them: a change to them fails here, and is made with that
    /// version bumped (and these bytes with it), so that a record of the
    /// old encoding is not read as the new.
    #[test]
    fn records_encodings_are_locked() {
        assert_eq!(crate::host::RECORDS_VERSION, 1);
        let sets = vec![
            ("doc.aux".to_owned(), vec!["r@a".to_owned(), "b".to_owned()]),
            ("doc.toc".to_owned(), Vec::new()),
        ];
        let w = wkeys_bytes(&sets);
        assert_eq!(w, "doc.aux\0r@a\0b\ndoc.toc\n");
        assert_eq!(wkeys_of(w.as_bytes()), sets);
        let names = vec!["doc.aux".to_owned(), "sub/c.aux".to_owned()];
        let n = wnames_bytes(&names);
        assert_eq!(n, "doc.aux\nsub/c.aux\n");
        assert_eq!(wnames_of(n.as_bytes()), names);
    }

    #[test]
    fn edit_lines() {
        assert_eq!(first_difference_line("a\nb\nc", "a\nb\nc"), None);
        assert_eq!(first_difference_line("a\nb\nc", "a\nx\nc"), Some(2));
        assert_eq!(first_difference_line("a\n", "a\nb\n"), Some(2));
        assert_eq!(first_difference_line("x", "y"), Some(1));
    }

    #[test]
    fn comment() {
        assert_eq!(dvi_comment(0), " TeX output 1970.01.01:0000");
        assert_eq!(dvi_comment(1_791_810_000), " TeX output 2026.10.12:1300");
    }
}

/// `\pdfshellescape` where the job does not ask for it: TeX Live's
/// `shell_escape` as kpathsea reads it, the environment over texmf.cnf's `p`
/// (`f` or `0` off, `t` or `1` on, else restricted).
fn shell_escape_default() -> i32 {
    match std::env::var("shell_escape").as_deref() {
        Ok("f" | "F" | "0") => 0,
        Ok("t" | "T" | "y" | "Y" | "1") => 1,
        _ => 2,
    }
}

#[cfg(test)]
mod out_name_tests {
    use super::out_name_ok;

    #[test]
    fn written_files_stay_in_the_output_directory() {
        for ok in ["paper.aux", "./paper.toc", "sub/chap.aux"] {
            assert!(out_name_ok(ok), "{ok}");
        }
        for bad in [
            "/home/u/.bashrc",
            "../x.tex",
            "a/../../x",
            ".bashrc",
            "sub/.hidden",
            "~/x",
        ] {
            assert!(!out_name_ok(bad), "{bad}");
        }
    }
}

/// What `r`'s check of the files did ([`Session::reread_all_timed`]).
#[derive(Clone, Debug, Default)]
pub struct Reread {
    /// The files and names checked.
    pub checked: usize,
    /// Those to be read again.
    pub changed: usize,
    /// Of those checked, the names not found, looked up again.
    pub looked_up: usize,
    /// The time the keys of the files found took (a stat each).
    pub keys: Duration,
    /// The time the lookups of the names not found took.
    pub lookups: Duration,
    /// The paths of the files found whose keys were taken, in the order
    /// taken.
    pub found: Vec<PathBuf>,
    /// The names not found, looked up again, in the order looked up.
    pub absent: Vec<String>,
}
