//! The client: a document's text as nodes, the prelude's environment,
//! the files the graph asks for, edits, and the outputs read back (DVI
//! bytes, the log).
//!
//! Nodes come from the syntactic pass ([`phitex_source::pass`]) sliced by
//! `hints::slices_of`: one per paragraph region or loading command of a
//! document, one for a whole format. Files a run reads come in place
//! from the environment provider (`Graph::provide`).

use crate::exec::LockWait as _;
use phitex_defuse::FxHashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, OnceLock};

use phitex_defuse::{
    Engine, Field, NodeId, OpId, Report, SeqMonoid, SumMonoid, UnitId, Value, ValueId, Values,
};
use phitex_source::pass;

use crate::hints::Defs;

pub(crate) mod persist;
use crate::incr::Incr;
use crate::names;
use crate::ops::{Dvi, Exec, Files, Mark, Put, Shared};
use crate::run::{Ops, slice_args, slice_args_in_file};
use crate::val::{field_name, int_of, list_of, str_of};
pub use persist::{EnvReask, LoadStats, Save};

/// Finds a file by the name TeX asks for: the name to print and the
/// bytes. The key is TeX's own lookup (`\\input`, `\\openin`,
/// `\\pdfximage`, `\\pdffilesize`: kpathsea's `tex` format whatever the
/// name's extension), or the font side's, its name behind [`FONT_KEY`]
/// ([`font_name`]: in the format the extension names, a TFM, a VF, a
/// map, an encoding, a font file or a PK font). A name and the path are
/// the client's strings, as the file system names files, whatever the
/// engine: pdfTeX's names, bytes one a character inside it, are decoded
/// before the client sees one (`crate::names`), as is every name the
/// options hold and [`Build`] takes or gives.
pub type Finder = Arc<dyn Fn(&str) -> Option<(String, Vec<u8>)> + Send + Sync>;

/// What a font-side lookup's key starts with ([`Finder`]): pdfTeX finds
/// `\\font`'s TFM, a VF, a map and a map line's encoding and font file
/// in kpathsea's font formats, TeX's `\\input` and `\\openin` in its
/// `tex` format, so `\\input CJK.enc` reads TEXINPUTS's `CJK.enc`, not an
/// encoding of ENCFONTS's: two lookups, two keys.
pub const FONT_KEY: &str = "\u{1}font:";

/// The environment's field of a file's modification time (seconds),
/// by its path: `fdate:<path>` (`\pdffilemoddate`'s, [`Graph::provide`]).
pub(crate) const FILE_DATE: &str = "fdate:";

/// The modification time (seconds since the epoch) of the file at
/// `path` on this machine's disk; none where it has none.
fn file_date(path: &str) -> Option<i64> {
    std::fs::metadata(names::to_host(false, path).as_ref())
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok())
}

/// pdfTeX's banner as its terminal's first line begins: `\pdftexbanner`
/// without kpathsea's version.
#[must_use]
pub fn terminal_banner() -> &'static str {
    crate::pdfout::BANNER
        .split_once(" kpathsea version")
        .map_or(crate::pdfout::BANNER, |(b, _)| b)
}

/// The key of the font side's lookup of file `name` ([`FONT_KEY`]).
pub(crate) fn font_key(name: &str) -> String {
    format!("{FONT_KEY}{name}")
}

/// A [`Finder`]'s key as its lookup: the name the font side asks for,
/// or `None` for TeX's own lookup of the key as it is.
#[must_use]
pub fn font_name(key: &str) -> Option<&str> {
    key.strip_prefix(FONT_KEY)
}

/// A file located and keyed by the name TeX asks for, no bytes read
/// ([`Options::content_key`]): the path the finder would give and its
/// content key, opaque bytes compared for equality only. The contract: a
/// file's key changes whenever its bytes change, so equal keys promise
/// equal bytes; `None` where the host has none (the file is read and
/// hashed).
pub type ContentKey = Arc<dyn Fn(&str) -> Option<(String, Vec<u8>)> + Send + Sync>;

/// A prelude's exported state, asked when needed
/// ([`Options::prelude_fallback`]).
pub type PreludeSource = Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;

/// One package load's record by its key (`crate::pkgrec`): the bytes
/// [`Build::changed_pkgrecs`] gave for it, asked when the build first
/// meets the load ([`Options::pkgrec_source`]); none when not kept.
pub type PkgrecSource = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

/// The searches a tool's support files are found by ([`Options::tool_finder`]):
/// kpathsea's formats for them, as `bibtex`, `biber` and `makeindex` ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolSearch {
    /// A bibliography style (kpathsea's `bst` format).
    BibStyle,
    /// A bibliography database (kpathsea's `bib` format).
    BibData,
    /// An index style (kpathsea's `ist` format).
    IndexStyle,
    /// A font of Ghostscript's `Resource/Font` by its file name
    /// (`NimbusRoman-Regular`), what the EPS converter
    /// (`repstopdf`, `phitex-ps`) reads for the base 35.
    GsFont,
    /// METAFONT's input (kpathsea's `mf` format: `MFINPUTS`, a font's
    /// source, `mf.ini`), for the fonts the engine makes where the finder
    /// misses them ([`Options::mktex`]).
    Mf,
    /// web2c's files (kpathsea's `web2c files` format: `cp227.tcx`, the
    /// TCX file METAFONT's base is built with).
    Web2c,
}

impl ToolSearch {
    /// Every search, each once ([`Build::stage_file`] stages a file under
    /// each one's field).
    pub(crate) const ALL: [ToolSearch; 6] = [
        ToolSearch::BibStyle,
        ToolSearch::BibData,
        ToolSearch::IndexStyle,
        ToolSearch::GsFont,
        ToolSearch::Mf,
        ToolSearch::Web2c,
    ];

    /// The search's code in its environment field (`tools::support_field`).
    pub(crate) fn code(self) -> u8 {
        match self {
            ToolSearch::BibStyle => 0,
            ToolSearch::BibData => 1,
            ToolSearch::IndexStyle => 2,
            ToolSearch::GsFont => 3,
            ToolSearch::Mf => 4,
            ToolSearch::Web2c => 5,
        }
    }

    fn of_code(c: &str) -> Option<ToolSearch> {
        match c {
            "0" => Some(ToolSearch::BibStyle),
            "1" => Some(ToolSearch::BibData),
            "2" => Some(ToolSearch::IndexStyle),
            "3" => Some(ToolSearch::GsFont),
            "4" => Some(ToolSearch::Mf),
            "5" => Some(ToolSearch::Web2c),
            _ => None,
        }
    }
}

/// Finds a tool's support file by its search and the name the tool asks
/// for: the name to print and the bytes.
pub type ToolFinder = Arc<dyn Fn(ToolSearch, &str) -> Option<(String, Vec<u8>)> + Send + Sync>;

/// Whether the job may write a file under a name (`\openout`): the
/// client's `kpse_out_name_ok` (its `openout_any`, its output
/// directories).
pub type OutNameOk = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Where the analyses of the files a job reads by `\input` are kept
/// between builds ([`Options::analyses`]): bytes by a key that names the
/// text, its kind and the engine (the CLI's cache directory). A class or
/// package in the document's directory, which no format holds, is then
/// analysed once per text, not once per process.
pub trait AnalysisStore: Send + Sync {
    fn get(&self, key: &str) -> Option<Vec<u8>>;
    fn put(&self, key: &str, bytes: &[u8]);
}

/// How the fonts a finder misses are made ([`Options::mktex`]): where
/// METAFONT's runs are kept between builds and the runs' settings (the
/// date in the GF and PK files' comments).
#[derive(Clone)]
pub struct Mktex {
    pub cache: Arc<dyn phitex_mf::mktex::Cache>,
    pub settings: phitex_mf::mktex::Settings,
}

/// How a document is run.
#[derive(Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct Options {
    /// The name `(…` prints for the document (`./story.tex`).
    pub name: String,
    /// `\jobname`.
    pub jobname: String,
    /// The DVI preamble's comment (`" TeX output YYYY.MM.DD:HHMM"`).
    pub comment: String,
    /// Where `\input`, `\openin` and fonts come from.
    pub finder: Finder,
    /// Where the prelude (a format) finds its files, if not `finder`: a
    /// format is built away from the document's directory (fmtutil runs
    /// it in a scratch directory), so a document named `plain.tex` is not
    /// what `\input plain` reads while the format is made.
    pub prelude_finder: Option<Finder>,
    /// Each file the prelude's finder gives, located and keyed without
    /// its bytes ([`ContentKey`]): a prelude kept on disk is checked
    /// against the files it read by it, a file whose path and key are as
    /// stored holding without the finder, one with none or another read
    /// and hashed. A host whose files carry an exact content identity
    /// gives it here (a pack's content hash, a hash made once at load;
    /// natively the lookup and the file's stat, [`file_stat_key`]);
    /// `None`: the finder's file, keyed by its stat.
    pub content_key: Option<ContentKey>,
    /// The job's start (`SOURCE_DATE_EPOCH` with `FORCE_SOURCE_DATE`):
    /// `\time`, `\day`, `\month`, `\year` (§241) and the PDF file's
    /// date; `None` keeps the prelude's.
    pub epoch: Option<i64>,
    /// Whether the files the job writes and reads back (`.aux`, `.toc`,
    /// ...) go round to their fixpoint (as `latexmk` runs LaTeX until
    /// they settle), or are absent before the job writes them (one run
    /// from nothing).
    pub fixpoint: bool,
    /// `\jobname` while the prelude runs (`latex` for `latex.ini`).
    pub prelude_jobname: String,
    /// The program's name as invoked (`pdflatex`, kpathsea's
    /// `kpse_invocation_name`): what pdfTeX's fatal `pdftex_fail` names.
    pub program: String,
    /// A prelude's environment from [`Build::export_prelude`]: used
    /// instead of evaluating the prelude when its key matches (the same
    /// prelude text, every file it read unchanged).
    pub prelude_bytes: Option<Vec<u8>>,
    /// The format to take when [`Options::prelude_bytes`] is none, is
    /// another prelude's, or is stale (a file it read changed): asked
    /// then, once (the format the files' release publishes for this
    /// engine, Shelf's); none, or one that does not hold either, and the
    /// prelude is evaluated.
    pub prelude_fallback: Option<PreludeSource>,
    /// The wall time one evaluation (the prelude, a build, an edit) may
    /// take; past it the build ends with the engine's deadline error,
    /// naming what waits, in the log. `None`: no limit.
    pub time_limit: Option<std::time::Duration>,
    /// How long a build's workers may all stay idle with work left (a
    /// wake lost) before it ends stuck, six times that
    /// (`phitex_defuse::Limits::stall`): `None` takes `PHITEX_STUCK_SECS`
    /// (0: never), else 300 s. A run that reads no new line of its input
    /// is held to a bound in an edit's evaluation only, which a front end
    /// sets from the cold build's time ([`Build::set_stuck_after`],
    /// [`crate::run::Run::watchdog`]); a cold build's runs stop at the
    /// time limit.
    pub stuck_after: Option<std::time::Duration>,
    /// The bytes of the build's own values past which a run is stuck
    /// (`phitex_defuse::Limits::memory_bytes`, [`crate::run::Run::watchdog`];
    /// the build's value store, not the process's resident memory, which
    /// other builds in the process share):
    /// `None` takes `PHITEX_STUCK_MB` (0: never), else the smaller of half
    /// the machine's memory and three quarters of its cgroup's limit.
    pub memory_limit: Option<u64>,
    /// The commands a run of the document's text does before it may end
    /// at its text's end with a paragraph or a box of its own open, its
    /// rest a continuation node (`crate::cut`): `None` the default
    /// (`PHITEX_CUT_MIN`, else 3000); `u64::MAX` never. The output is the
    /// same whatever it is.
    pub cut_min: Option<u64>,
    /// The speculation window on a clean build's evaluation
    /// (docs/spec-window.md; `PHITEX_SPEC_WINDOW=1`): the text runs no
    /// further past the page layer's frontier than running ahead was
    /// found to pay. Off by default; never on an edit's evaluation.
    pub spec_window: bool,
    /// The threads the engine's batches run on: `None` takes
    /// `PHITEX_THREADS`, else the available parallelism; `Some(1)` runs
    /// them in order. The output is the same at any count.
    pub threads: Option<usize>,
    /// Where the build reports what it runs ([`Build::progress`]), for
    /// a reader that polls it during the cold build; `None` makes one.
    pub progress: Option<Arc<crate::exec::Progress>>,
    /// Where texts for the build come from while it runs
    /// ([`EditSender`]): the engine takes the latest between its steps,
    /// and the build ends with the result for it. `None` makes one
    /// ([`Build::edit_sender`]).
    pub edits: Option<EditSender>,
    /// Called after each build or edit for every page whose hash
    /// ([`Build::pages`]) is new or changed: the page's index (0 the
    /// first), its hash, and the version of the text it is for.
    pub on_page_settled: Option<PageSettled>,
    /// A test's hook into the build's pictures ([`crate::PicHook`]):
    /// `None`, none.
    #[doc(hidden)]
    pub pic_hook: Option<crate::PicHook>,
    /// Whether a package load never seen runs on the optimistic hint
    /// (`crate::pkgrec`): not `Off`. The output is the same either way.
    pub speculation: Speculation,
    /// The round-one key sets of the read-back files that only define
    /// (`.aux`: `wkeys:<name>`), as [`Build::wkeys`] gave them in an
    /// earlier session (the last build's values); a file not listed has
    /// no guess. A right guess saves the loop-back's second round; a
    /// wrong one costs nothing more than no guess.
    pub wkeys: Vec<(String, Vec<String>)>,
    /// The files the job writes as they are when the build begins (name,
    /// text), as an earlier run left them on disk (`fixpoint` only): the
    /// first round reads each back from this text where the job reads it
    /// (`crate::run::Run::seed_written`), as TeX's next run reads the file
    /// the last one wrote, so a round that writes the files as it read
    /// them is the last. A file not listed starts absent. The engine
    /// reads no file of its own.
    pub written_init: Vec<(String, String)>,
    /// What the tools made in an earlier build of the document (the
    /// `.bbl` biber or BibTeX made, makeindex's `.ind`;
    /// [`Build::export_made`], `fixpoint` only): the first round reads
    /// each where TeX opens it, as TeX's next run reads the `.bbl` the
    /// tool left after the last one, so a round whose tool makes it again
    /// as it was read is the last. Empty: none, the first round finds no
    /// tool's output (BibTeX's and biber's "no .bbl"), as pdflatex's
    /// first run in an empty directory.
    pub made_init: Vec<u8>,
    /// The package loads' records ([`Build::export_pkgrec`]): kept
    /// machine-wide beside the format, keyed by the load and the files
    /// it read, never by the document, so a new document's first build
    /// uses what any earlier one learned (`crate::pkgrec`). Empty: none
    /// (every load unbounded, or optimistic under speculation).
    pub pkgrec: Vec<u8>,
    /// The package loads' records one by one, by load key: asked for
    /// each load the build meets that [`Self::pkgrec`] does not hold, so
    /// a build reads its own loads' records only, never every record
    /// the machine kept (thousands of loads, each with its published
    /// values: a one-page document read, merged and wrote them all
    /// again, two seconds and gigabytes). Stored back by
    /// [`Build::changed_pkgrecs`].
    pub pkgrec_source: Option<PkgrecSource>,
    /// The runs kept of a package load, asked by its key as the build meets
    /// it: what [`Build::fresh_pkgmemos`] gave. A load one of them stands
    /// for is applied from it, not run. None: every load runs.
    pub pkgmemo_source: Option<PkgrecSource>,
    /// The document nodes' records ([`Build::export_noderec`]): those
    /// whose own text cannot bound what they define, keyed by their
    /// text, kept per document (`crate::pkgrec`). Merged with
    /// [`Self::pkgrec`]. Empty: none.
    pub noderec: Vec<u8>,
    /// Whether a document node whose text cannot bound what it defines
    /// is recorded as a package load is (`crate::pkgrec::is_recorded`):
    /// off, its runs record nothing and [`Self::noderec`] is not read.
    pub node_records: bool,
    /// The host makes this one build and no edit of it (`phitex build`,
    /// whose process ends): the link keeps nothing for a next one, the
    /// writer's state every so many records above all (17 ms of acmart's
    /// sample). An edit made all the same is linked from the start.
    pub one_build: bool,
    /// Whether the records carry the values each load published, and a
    /// load whose key matches is given them as the prediction of its
    /// outputs (also `PHITEX_PKG_PREDICT=1`).
    pub pkg_predict: bool,
    /// Whether a page's finisher is given the definitions the last
    /// finisher running its routine made as its prediction (on by
    /// default; off, the readers after it wait for its run: a test that
    /// the build's bytes do not hang on the predictions).
    pub finisher_predictions: bool,
    /// `\\pdfshellescape` (pdfTeX's `shellenabledp`): 0 off, 1 on,
    /// 2 restricted (TeX Live's `shell_escape = p`, the default). No
    /// command runs as a process in the engine: an allowed `bibtex`,
    /// `biber` or `makeindex` runs in process (`crate::tools`); any other
    /// runs through [`Options::shell_hook`], or is refused with a
    /// diagnostic without one.
    pub shell_escape: i32,
    /// What restricted shell escape allows: the first words of TeX Live's
    /// `shell_escape_commands` ([`crate::shell::texlive_commands`]).
    pub shell_commands: Vec<String>,
    /// The client's runner of the commands `\write18` allows that the
    /// engine has no in-process version of ([`crate::ShellHook`],
    /// docs/note-shell-hook.md): `None` refuses them.
    pub shell_hook: Option<Arc<dyn crate::shell::ShellHook>>,
    /// The most evaluations a build makes again because the files its
    /// commands made changed (as `latexmk` runs `pdflatex` again while
    /// they do; default [`LATEXMK_MAX_REPEAT`] runs in all): past them
    /// the output is the last one's, and the build fails as latexmk's
    /// does ([`Build::no_fixpoint`]).
    pub shell_passes: usize,
    /// Where a tool's support files come from (bibliography styles and
    /// databases, index styles: [`ToolSearch`]); `None` asks
    /// [`Options::finder`] by name.
    pub tool_finder: Option<ToolFinder>,
    /// BibTeX's options and capacities (TeX Live's `texmf.cnf`:
    /// `max_strings`, `ent_str_size`, ...), for the BibTeX runs a read
    /// makes (`crate::tools`).
    pub bibtex: phitex_bibtex::Options,
    /// How a TFM or PK file the finder misses is made (kpathsea's
    /// `mktextfm`, `mktexpk`: METAFONT on the font's source, a source the
    /// job writes first, `crate::tools`): where the runs are kept and
    /// their settings. `None`: kept in the process's memory, at the job's
    /// date.
    pub mktex: Option<Mktex>,
    /// Where the files' analyses are kept between builds
    /// ([`AnalysisStore`]); `None`: in the process's memory only.
    pub analyses: Option<Arc<dyn AnalysisStore>>,
    /// Whether `\openout` may write a file under a name (pdfTeX asks
    /// kpathsea, §1374; a refused name ends a nonstop job); `None`:
    /// TeX Live's default, `openout_any = p` with no output directory
    /// (`control::out_name_ok_p`).
    pub out_name_ok: Option<OutNameOk>,
    /// The engine is XeTeX (docs/spec-xetex.md): UTF-8 input, its
    /// primitives, native fonts, an XDV file; `None` runs pdfTeX. The
    /// format is XeTeX's too: a format is built by the engine that loads
    /// it.
    pub xetex: Option<crate::XeTeX>,
    /// The TCX file's bytes (web2c's `--translate-file`, or the one a
    /// `%&` first line names, [`crate::translate_file`]): pdfTeX reads
    /// each file byte through its `xord` and writes each character
    /// through its `xchr` and `xprn` (`crate::tcx`); `None` keeps the
    /// format's tables.
    pub tcx: Option<Vec<u8>>,
    /// Whether the pages' writers keep each page's glyphs, for
    /// [`Build::page_origins`] (docs/note-origins.md): off by default.
    /// The output is the same either way.
    pub origins: bool,
}

/// Whether a package load never seen runs on the optimistic hint
/// ([`Options::speculation`], `crate::pkgrec`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speculation {
    /// Never.
    Off,
    /// On nodes a previous run predicts.
    Predicted,
    /// On any candidate.
    All,
}

/// The callback of [`Options::on_page_settled`].
pub type PageSettled = Arc<dyn Fn(usize, u64, u64) + Send + Sync>;

/// A handle to send a build the document's new texts from any thread.
/// Each text gets the next version number; a text sent while the build
/// runs is taken between the engine's steps (only the latest counts:
/// each is the whole document), and [`Build::version`] says which text
/// a result is for.
#[derive(Clone, Default)]
pub struct EditSender(Arc<Mutex<Pending>>);

#[derive(Default)]
struct Pending {
    text: Option<(Arc<str>, Option<Hint>)>,
    version: u64,
}

/// What a sender knows of a text against the one it sent before: that
/// text, and the lengths of the prefix and suffix they share (a check
/// the engine then skips when that is the text it has).
pub type Hint = (Arc<str>, usize, usize);

impl EditSender {
    /// Sends the document's text: its version.
    #[allow(
        clippy::must_use_candidate,
        reason = "a send; the version is for whoever wants it"
    )]
    pub fn send(&self, text: &str) -> u64 {
        self.send_shared(Arc::from(text))
    }

    /// [`EditSender::send`], the text shared (not copied).
    #[allow(
        clippy::must_use_candidate,
        reason = "a send; the version is for whoever wants it"
    )]
    pub fn send_shared(&self, text: Arc<str>) -> u64 {
        self.send_edit(text, None)
    }

    /// [`EditSender::send_shared`] with what the sender knows of the
    /// change ([`Hint`]).
    #[allow(
        clippy::must_use_candidate,
        reason = "a send; the version is for whoever wants it"
    )]
    pub fn send_edit(&self, text: Arc<str>, hint: Option<Hint>) -> u64 {
        let mut p = self.0.locked();
        p.version += 1;
        // (a hint against a text the engine has not taken is no hint)
        let hint = if p.text.is_some() { None } else { hint };
        p.text = Some((text, hint));
        p.version
    }

    /// Whether a text waits that no build has taken.
    #[must_use]
    pub fn pending(&self) -> bool {
        self.0.locked().text.is_some()
    }

    fn take(&self) -> Option<(Arc<str>, Option<Hint>, u64)> {
        let mut p = self.0.locked();
        let v = p.version;
        p.text.take().map(|(t, h)| (t, h, v))
    }

    /// The text waiting taken, when `same` says it is the one the build
    /// has: it and its version; none (and the text left waiting) else.
    fn take_if_same(&self, same: impl FnOnce(&str) -> bool) -> Option<(Arc<str>, u64)> {
        let mut p = self.0.locked();
        if p.text.as_ref().is_some_and(|(t, _)| same(t)) {
            let v = p.version;
            p.text.take().map(|(t, _)| (t, v))
        } else {
            None
        }
    }
}

/// The engine's source of edits during an evaluation: the latest text
/// sent, applied to the document's nodes.
struct Absorb<'a> {
    edits: &'a EditSender,
    nodes: &'a mut Vec<(u64, NodeId, Src)>,
    exec: OpId,
    /// The first node after the text's ([`Build::end`]).
    end: NodeId,
    /// The document's units and their analyses (`None`: a format's
    /// text, one node).
    incr: Option<&'a mut Incr>,
    /// The latest version taken whose text was the one the nodes have
    /// already: nothing applied, so not reported to the engine (its
    /// contract: `None` when nothing was applied); the result is for it.
    unchanged: Option<u64>,
    /// The text applied.
    text: &'a mut String,
    /// The text sent that `text` is the canonical text of (the next
    /// one's is made where they differ only, [`canonical_splice`]).
    raw: &'a mut Option<Arc<str>>,
    /// `text`'s line starts where known ([`Build::lines`]).
    lines: &'a Mutex<Option<Vec<usize>>>,
    /// Whether the nodes hold the document's canonical text
    /// ([`canonical_text`]; off for good once a text cannot be), and its
    /// comments, for the environment (`doc:mark:<id>`).
    canon: &'a mut bool,
    marks: Marks,
    /// The package loads' hints (`crate::pkgrec`).
    loads: Option<&'a crate::pkgrec::LoadHints>,
    /// The build's hint registry (`crate::hints::Registry`).
    hints: Arc<crate::hints::Registry>,
    /// The nodes the texts applied replaced, inserted or removed.
    applied: usize,
    /// The lines before each node's text as the environment has them
    /// ([`dlines_of`]), moved with each text applied.
    dlines: &'a mut FxHashMap<u64, i64>,
    /// A format's text's chunks as the environment has them
    /// ([`Graph::ini`]), cut again with each text applied.
    ini: &'a mut crate::chunks::Chunks,
    /// The build's progress: told each text taken
    /// ([`crate::Progress::set_document`]).
    progress: Arc<crate::exec::Progress>,
}

impl phitex_defuse::EditSource for Absorb<'_> {
    /// Nothing: an edit waiting is text (`EditSender`), and an edit taken
    /// is the nodes it pushed, whose arguments the engine holds; the
    /// document's analyses (`Incr`), sources and comment marks are
    /// offsets and strings, no values.
    fn roots(&self, _keep: &mut dyn FnMut(ValueId)) {}

    #[allow(clippy::too_many_lines)]
    fn absorb(&mut self, eng: &Engine) -> Option<u64> {
        let (raw, hint, version) = self.edits.take()?;
        crate::timeline::lap("engine: the edit taken");
        // (the pages it streams matched against it when asked)
        self.progress.document_text(raw.clone());
        // (the units hold the last text as a file, [`as_file`]: a range of
        // the last text is one of theirs only where that text ended its
        // lines already; a text cut off mid-line, as a file read while
        // its editor writes it, has them a byte longer)
        let whole = self.text.is_empty() || self.text.ends_with('\n');
        // (the text the nodes were cut from: a slice is kept where its
        // text is the same, `apply_slices`)
        let old_text = self.text.clone();
        // (the sender's prefix and suffix, where its last text is the one
        // the canonical text is of: what changed is looked at alone)
        let ends = hint
            .filter(|h| self.raw.as_ref().is_some_and(|r| Arc::ptr_eq(r, &h.0)))
            .map(|h| (h.1, h.2));
        let t0 = std::time::Instant::now();
        let raw_marks = match ends {
            Some((p, s)) => {
                let b = raw.as_bytes();
                let (a, z) = (
                    p.saturating_sub(1),
                    (b.len() - s.min(b.len()) + 1).min(b.len()),
                );
                let mid = &b[a.min(z)..z];
                mid.contains(&0) || mid.windows(2).any(|w| w == b"^^")
            }
            None => has_raw_marks(&raw),
        };
        crate::timeline::note("canonical: NUL and ^^ looked for", t0.elapsed());
        // (the canonical text made in place where the last raw text is
        // known: the range of it replaced)
        let mut range = None;
        let canon = if *self.canon && !raw_marks {
            match self.raw.as_deref() {
                Some(old) => {
                    match canonical_splice(old, self.text, &self.marks.get(), &raw, ends) {
                        None => canonical_text(&raw).map(|(t, ms)| (Some(t), ms)),
                        Some((ms, r)) => {
                            // (`PHITEX_CANON_CHECK`: against the whole text's)
                            if crate::exec::obs_flag!("PHITEX_CANON_CHECK") {
                                assert!(
                                    canonical_text(&raw).as_ref()
                                        == Some(&(self.text.clone(), ms.clone())),
                                    "canonical_splice differs from canonical_text"
                                );
                            }
                            range = Some(r);
                            // (the line starts: those in the range made again,
                            // those after it moved)
                            let mut ls = self.lines.locked();
                            if let Some(v) = ls.as_mut() {
                                let (a, b, c) = r;
                                let i = v.partition_point(|&k| k <= a);
                                let j = v.partition_point(|&k| k <= b);
                                let made: Vec<usize> = self.text.as_bytes()[a..c]
                                    .iter()
                                    .enumerate()
                                    .filter(|x| *x.1 == b'\n')
                                    .map(|x| a + x.0 + 1)
                                    .collect();
                                let n = made.len();
                                v.splice(i..j, made);
                                for k in &mut v[i + n..] {
                                    *k = *k + c - b;
                                }
                                if crate::exec::obs_flag!("PHITEX_CANON_CHECK") {
                                    assert!(
                                        *v == line_starts(self.text),
                                        "the line starts moved wrong"
                                    );
                                }
                            }
                            Some((None, ms))
                        }
                    }
                }
                None => canonical_text(&raw).map(|(t, ms)| (Some(t), ms)),
            }
        } else {
            None
        };
        if let Some((t, ms)) = canon {
            self.marks.set(ms);
            *self.raw = Some(raw);
            if let Some(t) = t {
                *self.text = t;
                *self.lines.locked() = None;
            }
        } else {
            *self.lines.locked() = None;
            *self.canon = false;
            self.marks.set(Vec::new());
            *self.raw = None;
            *self.text = raw.to_string();
        }
        crate::timeline::lap("engine: the canonical text (comments marked)");
        let n = apply_text(
            &self.hints,
            eng,
            self.exec,
            self.end,
            self.nodes,
            self.text,
            &old_text,
            range.filter(|_| whole),
            self.incr.as_deref_mut(),
            self.loads,
        );
        self.applied += n;
        // (a format's text: its chunks cut again where it changed, the
        // fields of those that changed or moved pushed; the node's
        // arguments name its first chunk only)
        let mut moved = false;
        if self.incr.is_none() {
            let (old, new) = (as_file(&old_text), as_file(self.text));
            let cs = crate::chunks::rechunk(self.ini, &old, &new);
            if crate::exec::obs_flag!("PHITEX_CANON_CHECK") {
                assert!(
                    cs.cs
                        .iter()
                        .map(|c| (c.start, c.end, c.h))
                        .eq(crate::chunks::chunks_of(&new)
                            .cs
                            .iter()
                            .map(|c| (c.start, c.end, c.h))),
                    "the chunks cut again differ from the text's"
                );
            }
            let changes = crate::chunks::changes(eng.values(), self.ini, &cs, &new);
            *self.ini = cs;
            crate::timeline::lap("engine: the format's chunks cut again");
            if !changes.is_empty() {
                eng.update_environment(&changes);
                moved = true;
            }
        }
        // (the lines before each node's text, where the text moved them:
        // a run that reads a line of one reads them, `dline:<node>`)
        if self.incr.is_some() {
            // (from the text's line starts, kept and moved by the edit:
            // not a count of the whole text's lines each edit)
            let now = {
                let mut ls = self.lines.locked();
                let starts = ls.get_or_insert_with(|| line_starts(self.text));
                dlines_from_starts(starts, self.text.len(), self.nodes)
            };
            if crate::exec::obs_flag!("PHITEX_CANON_CHECK") {
                assert!(
                    now == dlines_of(self.text, self.nodes),
                    "the nodes' lines from the line starts differ"
                );
            }
            let changes = dline_changes(eng.values(), self.dlines, now);
            if !changes.is_empty() {
                eng.update_environment(&changes);
            }
        }
        if n > 0 || moved {
            self.unchanged = None;
            Some(version)
        } else {
            self.unchanged = Some(version);
            None
        }
    }
}

/// `PHITEX_TEX_TIME`: an edit's apply, its phases (`t`: slices, hints,
/// diff, as elapsed since `t_all`) and slice counts (`n`: old, new, kept,
/// replaced, removed, inserted, text bytes).
fn edit_apply_note(t_all: std::time::Instant, t: [std::time::Duration; 3], n: [usize; 7]) {
    if !crate::exec::prof_flag!("PHITEX_TEX_TIME") {
        return;
    }
    let [t_slices, t_hints, t_diff] = t;
    eprintln!(
        "edit apply: {:?} total; hint pass (units spliced, the chunks analysed again) {t_slices:?}, nodes and keys {:?}, slice-key diff {:?}, engine replace/insert/remove {:?}; {} old / {} new slices, {} kept, {} replaced, {} removed, {} inserted, text {} bytes",
        t_all.elapsed(),
        t_hints.checked_sub(t_slices).unwrap_or_default(),
        t_diff.checked_sub(t_hints).unwrap_or_default(),
        t_all.elapsed().checked_sub(t_diff).unwrap_or_default(),
        n[0],
        n[1],
        n[2],
        n[3],
        n[4],
        n[5],
        n[6]
    );
}

/// The lengths of the key prefix and suffix `old` and `new` share
/// (not overlapping).
/// Whether node `old` (cut from `texts.0`) is slice `new` of `texts.1`:
/// the same key, and the same text (the key is its hash).
fn slice_same(old: &(u64, NodeId, Src), new: &(u64, DocNode), texts: (&str, &str)) -> bool {
    old.0 == new.0
        && match new.1 {
            DocNode::Doc(s, e) => old.2.text(texts.0) == texts.1.get(s..e).unwrap_or(""),
            // (a format's text: its first chunk, which its arguments name)
            DocNode::Ini(_) => !texts.0.is_empty(),
        }
}

fn common_ends(
    old: &[(u64, NodeId, Src)],
    new: &[(u64, DocNode)],
    same: &dyn Fn(usize, usize) -> bool,
) -> (usize, usize) {
    let mut a = 0;
    while a < old.len() && a < new.len() && same(a, a) {
        a += 1;
    }
    let mut b = 0;
    while b < old.len() - a && b < new.len() - a && same(old.len() - 1 - b, new.len() - 1 - b) {
        b += 1;
    }
    (a, b)
}

/// The text's nodes and their keys: a document's (`incr`) per chunk of
/// its units ([`doc_nodes`]), its analysis registered under its name
/// (`file`: a document file's, else the document's), a format's the
/// whole text as one.
fn slice_keys(
    reg: &crate::hints::Registry,
    v: &Values,
    text: &str,
    incr: Option<&Incr>,
    file: Option<ValueId>,
) -> Vec<(u64, DocNode)> {
    match incr {
        Some(inc) => {
            match file {
                Some(name) => register_file(reg, name, inc),
                None => register_doc(reg, v, inc),
            }
            doc_nodes(text, inc)
        }
        None => ini_node(text).into_iter().collect(),
    }
}

/// A document file's analysis registered under its name: its chunks'
/// (a node made from part of a slice's line is hinted from the chunk
/// holding it, by the file's offsets).
fn register_file(reg: &crate::hints::Registry, name: ValueId, inc: &Incr) {
    let cs: Vec<(usize, Arc<crate::hints::TextHints>)> =
        inc.chunks.iter().map(|c| (c.start, c.th.clone())).collect();
    crate::hints::register_chunks(reg, name, Arc::from(cs));
}

/// A text cut again (the document's, or a document file's, `file`): its
/// units spliced where it changed (`range`, as [`Incr::set_text_edit`]
/// takes it; none: anywhere), the chunks that reaches analysed again;
/// its slices and their keys ([`slice_keys`]).
fn cut_text(
    reg: &crate::hints::Registry,
    v: &Values,
    text: &str,
    range: Option<(usize, usize, usize)>,
    incr: Option<&mut Incr>,
    file: Option<ValueId>,
) -> Vec<(u64, DocNode)> {
    match incr {
        Some(inc) => {
            match range {
                Some(r) => inc.set_text_edit(text, r),
                None => inc.set_text(text),
            }
            crate::timeline::lap("engine: the units spliced and walked");
            slice_keys(reg, v, text, Some(inc), file)
        }
        None => slice_keys(reg, v, text, None, file),
    }
}

/// The lines of `text` before each node's text (`nodes`, in the text's
/// order): the line starts before its first byte, as the environment's
/// `dline:<node>` ([`crate::run::dline_field`]) gives them to its runs.
fn dlines_of(text: &str, nodes: &[(u64, NodeId, Src)]) -> Vec<(u64, i64)> {
    let b = text.as_bytes();
    let (mut at, mut nl) = (0usize, 0i64);
    let mut out = Vec::with_capacity(nodes.len());
    for (_, n, src) in nodes {
        let Src::Doc(s, _) = *src;
        // (the line starts before byte s: the text's start, and each line
        // end before s - 1)
        let end = s.saturating_sub(1).min(b.len());
        if end > at {
            nl += b[at..end].iter().fold(0, |n, &c| n + i64::from(c == b'\n'));
            at = end;
        }
        out.push((n.raw(), nl + i64::from(s > 0)));
    }
    out
}

/// [`dlines_of`] from the text's line starts (`starts`, [`line_starts`]:
/// 0 and each byte after a line end) and its length `len`: a binary
/// search per node, not a pass over the text.
fn dlines_from_starts(
    starts: &[usize],
    len: usize,
    nodes: &[(u64, NodeId, Src)],
) -> Vec<(u64, i64)> {
    nodes
        .iter()
        .map(|(_, n, src)| {
            let Src::Doc(s, _) = *src;
            (n.raw(), lines_before(starts, len, s))
        })
        .collect()
}

/// The lines of a text before its byte `s`, as [`dlines_of`] counts them,
/// from its line starts.
fn lines_before(starts: &[usize], len: usize, s: usize) -> i64 {
    // (the line ends before byte s - 1: the starts after them up to it,
    // the text's own start not one)
    let end = s.saturating_sub(1).min(len);
    let nl = starts.partition_point(|&k| k <= end).saturating_sub(1);
    i64::try_from(nl).unwrap_or(i64::MAX) + i64::from(s > 0)
}

/// The environment's changes for the nodes' lines now (`dlines_of`)
/// against those given before (`given`, brought up to date): a node's
/// that moved or is new, and a node's gone (none).
fn dline_changes(
    v: &Values,
    given: &mut FxHashMap<u64, i64>,
    now: Vec<(u64, i64)>,
) -> Vec<(Field, Option<ValueId>)> {
    let mut out = Vec::new();
    let mut seen: FxHashMap<u64, i64> = FxHashMap::default();
    seen.reserve(now.len());
    for (n, k) in now {
        if given.get(&n) != Some(&k) {
            out.push((crate::run::dline_field(v, n), Some(v.int(k))));
        }
        seen.insert(n, k);
    }
    for n in given.keys() {
        if !seen.contains_key(n) {
            out.push((crate::run::dline_field(v, *n), None));
        }
    }
    *given = seen;
    out
}

/// Where an edit puts the nodes it inserts ([`apply_slices`]).
#[derive(Clone, Copy)]
enum Placing {
    /// The document's: top-level nodes, before the one given (the
    /// writer, [`Build::end`]) where none precedes.
    Top(NodeId),
    /// A document file's pieces: placed beside the others, as the run
    /// that placed those placed them, listed among its placements
    /// (`Engine::insert_placed`, `Engine::remove_placed`), so its next run
    /// keeps them and makes no second node of a slice.
    Placed,
}

/// What [`apply_slices`] did: the nodes kept, replaced, removed and
/// inserted.
#[derive(Clone, Copy, Default)]
struct Applied {
    /// The nodes kept at the start and at the end.
    prefix: usize,
    suffix: usize,
    replaced: usize,
    removed: usize,
    inserted: usize,
}

impl Applied {
    /// The nodes it changed.
    fn changed(self) -> usize {
        self.replaced + self.removed + self.inserted
    }
}

/// Edits the nodes `nodes_now` (each with its key) to the slices `new`:
/// the slices both share at the start and the end stay, and those
/// between that are the same on both sides ([`middle_matches`]); the rest
/// are replaced, removed or inserted (their arguments `args_of`'s).
/// The document's text and a document file's are edited so alike, the
/// file's pieces under each node that placed them ([`Build::stage_file`]).
/// A slice is the node's again where its key is and its text is
/// (`texts`: the text the nodes were cut from, the text now): the key is
/// the text's hash, compared whole on a match. `None`: a file's pieces
/// with none to place new ones beside.
fn apply_slices(
    eng: &Engine,
    exec: OpId,
    at: Placing,
    nodes_now: &mut Vec<(u64, NodeId, Src)>,
    new: &[(u64, DocNode)],
    texts: (&str, &str),
    args_of: &dyn Fn(&Engine, usize) -> Vec<ValueId>,
) -> Option<Applied> {
    let old = &*nodes_now;
    let same = |i: usize, j: usize| slice_same(&old[i], &new[j], texts);
    if old.len() == new.len() && (0..old.len()).all(|i| same(i, i)) {
        // (a format's text's node: the same node, its text the text now,
        // which an edit made longer or shorter)
        let prefix = old.len();
        if let ([(_, _, src)], [(_, n @ DocNode::Ini(_))]) = (nodes_now.as_mut_slice(), new) {
            *src = Src::of(n);
        }
        return Some(Applied {
            prefix,
            ..Applied::default()
        });
    }
    if old.is_empty() && matches!(at, Placing::Placed) {
        return None;
    }
    let (a, b) = common_ends(old, new, &same);
    let (old_mid, new_mid) = (old.len() - a - b, new.len() - a - b);
    crate::timeline::lap("engine: the slice-key diff");
    // (between the ends: the slices the same on both sides kept too, as
    // the ends are, each edit between them its own: an edit in two places
    // (a diff's marked-up text, a search and replace) runs its two places,
    // not every slice between them)
    let kept = middle_matches(
        old_mid,
        new_mid,
        &|i| old[a + i].0,
        &|j| new[a + j].0,
        &|i, j| same(a + i, a + j),
    );
    // (each new slice of the middle: an old node kept, an old node given
    // its text, or a new node; the old nodes neither, removed)
    let mut plan: Vec<Option<(usize, bool)>> = vec![None; new_mid];
    let mut gone: Vec<usize> = Vec::new();
    let (mut oi, mut nj) = (0usize, 0usize);
    for &(ki, kj) in kept.iter().chain(std::iter::once(&(old_mid, new_mid))) {
        let (dels, ins) = (ki - oi, kj - nj);
        for k in 0..dels.min(ins) {
            plan[nj + k] = Some((oi + k, true));
        }
        gone.extend(oi + dels.min(ins)..ki);
        oi = ki + 1;
        nj = kj + 1;
        if kj < new_mid {
            plan[kj] = Some((ki, false));
        }
    }
    for &k in &gone {
        match at {
            Placing::Top(_) => eng.remove(old[a + k].1),
            Placing::Placed => eng.remove_placed(old[a + k].1),
        }
    }
    let (mut replaced, mut inserted) = (0usize, 0usize);
    let mut nodes: Vec<(u64, NodeId, Src)> = Vec::with_capacity(new.len());
    for i in 0..new.len() {
        let n = if i < a || i >= a + new_mid {
            let oi = if i < a { i } else { i - new_mid + old_mid };
            old[oi].1
        } else if let Some((k, give)) = plan[i - a] {
            let n = old[a + k].1;
            if give {
                let args = args_of(eng, i);
                eng.replace(n, exec, args);
                replaced += 1;
            }
            n
        } else {
            let args = args_of(eng, i);
            inserted += 1;
            // (the node after it: the next one of the middle kept or given
            // its text, else the end's first)
            let next = plan[i - a + 1..]
                .iter()
                .flatten()
                .map(|&(k, _)| old[a + k].1)
                .next()
                .or_else(|| old.get(a + old_mid).map(|x| x.1));
            match (at, nodes.last()) {
                (Placing::Top(_), Some(&(_, p, _))) => eng.insert_after(p, exec, args),
                (Placing::Top(end), None) => eng.insert_before(next.unwrap_or(end), exec, args),
                (Placing::Placed, Some(&(_, p, _))) => eng.insert_placed(p, true, exec, args),
                (Placing::Placed, None) => eng.insert_placed(next?, false, exec, args),
            }
        };
        nodes.push((new[i].0, n, Src::of(&new[i].1)));
    }
    *nodes_now = nodes;
    crate::timeline::lap("engine: replace/insert/remove, the node list made");
    Some(Applied {
        prefix: a + kept.len(),
        suffix: b,
        replaced,
        removed: gone.len(),
        inserted,
    })
}

/// The slices of an edit's middle (`om` old, `nm` new, keys `ko` and `kn`)
/// that are the same on both sides (`same`), in order, as pairs (old,
/// new): those whose key is in each side once, the longest run of them in
/// order (patience), then their equal neighbours. Linear but for a sort:
/// no quadratic diff of a large middle.
fn middle_matches(
    om: usize,
    nm: usize,
    ko: &dyn Fn(usize) -> u64,
    kn: &dyn Fn(usize) -> u64,
    same: &dyn Fn(usize, usize) -> bool,
) -> Vec<(usize, usize)> {
    if om == 0 || nm == 0 {
        return Vec::new();
    }
    // (each key's count and place on each side)
    let mut seen: phitex_defuse::FxHashMap<u64, (u32, usize, u32, usize)> =
        phitex_defuse::FxHashMap::default();
    for i in 0..om {
        let e = seen.entry(ko(i)).or_insert((0, i, 0, 0));
        e.0 += 1;
        e.1 = i;
    }
    for j in 0..nm {
        if let Some(e) = seen.get_mut(&kn(j)) {
            e.2 += 1;
            e.3 = j;
        }
    }
    let mut pairs: Vec<(usize, usize)> = seen
        .values()
        .filter(|e| e.0 == 1 && e.2 == 1 && same(e.1, e.3))
        .map(|e| (e.1, e.3))
        .collect();
    pairs.sort_unstable_by_key(|p| p.1);
    // (the longest run increasing in the old place: patience sorting)
    let mut tails: Vec<usize> = Vec::new();
    let mut back: Vec<Option<usize>> = vec![None; pairs.len()];
    for (k, &(i, _)) in pairs.iter().enumerate() {
        let at = tails.partition_point(|&t| pairs[t].0 < i);
        back[k] = at.checked_sub(1).map(|p| tails[p]);
        if at == tails.len() {
            tails.push(k);
        } else {
            tails[at] = k;
        }
    }
    let mut chain = Vec::with_capacity(tails.len());
    let mut k = tails.last().copied();
    while let Some(x) = k {
        chain.push(pairs[x]);
        k = back[x];
    }
    chain.reverse();
    // (their equal neighbours, between one and the next)
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(chain.len());
    let (mut lo_i, mut lo_j) = (0usize, 0usize);
    for (c, &(i, j)) in chain.iter().enumerate() {
        let (mut bi, mut bj) = (i, j);
        while bi > lo_i && bj > lo_j && same(bi - 1, bj - 1) {
            bi -= 1;
            bj -= 1;
        }
        out.extend((0..i - bi).map(|d| (bi + d, bj + d)));
        out.push((i, j));
        let (hi_i, hi_j) = chain.get(c + 1).map_or((om, nm), |&(x, y)| (x, y));
        let (mut fi, mut fj) = (i + 1, j + 1);
        while fi < hi_i && fj < hi_j && same(fi, fj) {
            out.push((fi, fj));
            fi += 1;
            fj += 1;
        }
        lo_i = fi;
        lo_j = fj;
    }
    out
}

/// Edits the document's nodes `nodes`, cut from `old_text`, to the text
/// `text` ([`cut_text`], [`apply_slices`]). The nodes replaced, inserted
/// or removed (0: a text whose slices are the nodes' already).
// one call site (Absorb::absorb), which passes its fields apart
#[allow(clippy::too_many_arguments)]
fn apply_text(
    reg: &crate::hints::Registry,
    eng: &Engine,
    exec: OpId,
    end: NodeId,
    nodes_now: &mut Vec<(u64, NodeId, Src)>,
    text: &str,
    old_text: &str,
    range: Option<(usize, usize, usize)>,
    mut incr: Option<&mut Incr>,
    loads: Option<&crate::pkgrec::LoadHints>,
) -> usize {
    let t_all = std::time::Instant::now();
    let text = as_file(text);
    let old_text = as_file(old_text);
    crate::timeline::lap("engine: the text as a file");
    // (the range that changed where it is known and the text is the file
    // as it is)
    let range = range.filter(|_| matches!(text, std::borrow::Cow::Borrowed(_)));
    let new = cut_text(reg, eng.values(), &text, range, incr.as_deref_mut(), None);
    crate::timeline::lap("engine: the slices and their keys");
    let t_hints = t_all.elapsed();
    let incr = incr.as_deref();
    let old_len = nodes_now.len();
    let args_of =
        |eng: &Engine, k: usize| node_args(eng.values(), &text, incr, &new[k].1, loads, None);
    let t_diff = t_all.elapsed();
    let Some(d) = apply_slices(
        eng,
        exec,
        Placing::Top(end),
        nodes_now,
        &new,
        (&old_text, &text),
        &args_of,
    ) else {
        return 0;
    };
    if d.changed() == 0 {
        return 0;
    }
    edit_apply_note(
        t_all,
        [t_hints, t_hints, t_diff],
        [
            old_len,
            new.len(),
            d.prefix + d.suffix,
            d.replaced,
            d.removed,
            d.inserted,
            text.len(),
        ],
    );
    d.changed()
}

impl Default for Options {
    fn default() -> Self {
        Options {
            name: "./texput.tex".to_owned(),
            jobname: "texput".to_owned(),
            comment: String::new(),
            finder: Arc::new(|_| None),
            prelude_finder: None,
            content_key: None,
            epoch: None,
            fixpoint: false,
            wkeys: Vec::new(),
            written_init: Vec::new(),
            made_init: Vec::new(),
            pkgrec: Vec::new(),
            pkgrec_source: None,
            pkgmemo_source: None,
            noderec: Vec::new(),
            node_records: true,
            one_build: false,
            pkg_predict: false,
            finisher_predictions: true,
            shell_escape: 2,
            shell_commands: crate::shell::texlive_commands(),
            shell_hook: None,
            shell_passes: LATEXMK_MAX_REPEAT as usize - 1,
            prelude_jobname: "texput".to_owned(),
            program: "pdftex".to_owned(),
            prelude_bytes: None,
            prelude_fallback: None,
            // (no limit, as pdflatex has none: a large document's clean
            // build takes as long as it takes, and a stuck one is the
            // user's to stop; `PHITEX_TIME_LIMIT_SECS` sets one, 0 none)
            time_limit: match std::env::var("PHITEX_TIME_LIMIT_SECS")
                .ok()
                .and_then(|x| x.trim().parse::<u64>().ok())
            {
                Some(0) | None => None,
                Some(n) => Some(std::time::Duration::from_secs(n)),
            },
            stuck_after: None,
            memory_limit: None,
            cut_min: crate::exec::env_str!("PHITEX_CUT_MIN").and_then(|x| x.parse().ok()),
            spec_window: crate::exec::env_flag!("PHITEX_SPEC_WINDOW"),
            threads: None,
            progress: None,
            edits: None,
            on_page_settled: None,
            pic_hook: None,
            // free on a cold build, helps edits; All (the engine's advice
            // for cold builds) mispredicts most of its runs while the
            // commands answer `Any`
            speculation: Speculation::Predicted,
            tool_finder: None,
            bibtex: phitex_bibtex::Options::default(),
            mktex: None,
            analyses: None,
            out_name_ok: None,
            xetex: None,
            tcx: None,
            origins: false,
        }
    }
}

/// A value outside any table, to carry an environment between engines.
#[derive(Clone, Debug)]
pub(crate) enum Tree {
    Leaf(Value),
    List(Vec<Tree>),
    Seq(Vec<Tree>),
}

pub(crate) fn export(v: &Values, x: ValueId) -> Tree {
    match &*v.get(x) {
        Value::List(xs) => Tree::List(xs.iter().map(|&y| export(v, y)).collect()),
        Value::Seq(_) => Tree::Seq(v.seq_to_vec(x).into_iter().map(|y| export(v, y)).collect()),
        other => Tree::Leaf(other.clone()),
    }
}

pub(crate) fn import(v: &Values, t: &Tree) -> ValueId {
    match t {
        // (a string or a number interned from where it is: no copy of the
        // leaf made first)
        Tree::Leaf(Value::Str(x)) => v.str(x),
        Tree::Leaf(Value::Int(i)) => v.int(*i),
        Tree::Leaf(x) => v.intern(x.clone()),
        Tree::List(xs) => {
            let ys = xs.iter().map(|y| import(v, y)).collect();
            v.list(ys)
        }
        Tree::Seq(xs) => {
            let mut s = ValueId::NIL;
            for y in xs {
                let e = import(v, y);
                s = v.seq_concat(s, v.seq_unit(e));
            }
            s
        }
    }
}

/// Value `x` as bytes, outside any table ([`tree_from_bytes`]).
pub(crate) fn tree_bytes(v: &Values, x: ValueId) -> Vec<u8> {
    let mut out = Vec::new();
    put_tree(&mut out, &export(v, x));
    out
}

/// The value [`tree_bytes`] wrote, in `v`.
pub(crate) fn tree_from_bytes(v: &Values, b: &[u8]) -> Option<ValueId> {
    let mut r = Rd(b);
    let t = r.tree()?;
    r.0.is_empty().then(|| import(v, &t))
}

/// [`Build::export_made`]'s bytes: per output, its name's length and
/// name, its value's length and [`tree_bytes`], the lengths as `u32`
/// little-endian.
fn made_bytes(v: &Values, made: &[(String, ValueId)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (n, x) in made {
        let t = tree_bytes(v, *x);
        for part in [n.as_bytes(), &t] {
            out.extend_from_slice(&u32::try_from(part.len()).unwrap_or(u32::MAX).to_le_bytes());
            out.extend_from_slice(part);
        }
    }
    out
}

/// The outputs [`made_bytes`] wrote, in `v`; none from bytes it did not
/// write (another version's: no guess, as before any build).
fn made_entries(v: &Values, b: &[u8]) -> Vec<(String, ValueId)> {
    fn part<'a>(b: &mut &'a [u8]) -> Option<&'a [u8]> {
        let (len, rest) = b.split_first_chunk::<4>()?;
        let len = usize::try_from(u32::from_le_bytes(*len)).ok()?;
        let (x, rest) = (rest.get(..len)?, rest.get(len..)?);
        *b = rest;
        Some(x)
    }
    let mut b = b;
    let mut out = Vec::new();
    while !b.is_empty() {
        let Some((n, t)) = part(&mut b).zip(part(&mut b)) else {
            return Vec::new();
        };
        let (Ok(n), Some(x)) = (std::str::from_utf8(n), tree_from_bytes(v, t)) else {
            return Vec::new();
        };
        out.push((n.to_owned(), x));
    }
    out
}

type Env = Arc<crate::fmtenv::FormatEnv>;

/// A prelude's environment with what it read: each file's name and the
/// digest of what the finder gave (zeros: absent, [`file_digest`]).
struct Cached {
    key: [u8; 32],
    text_key: u64,
    /// The SHA-256 of its text and jobname (and the engine's tag): what
    /// a prelude found under `text_key` is compared by.
    text_digest: [u8; 32],
    /// Each file it read: its name, digest ([`file_digest`]), and the
    /// path and content key it was digested under ([`located_key`];
    /// empty key: none, the file is read and hashed).
    reads: Vec<Read>,
    env: Env,
    /// The prelude's evaluation errors: such a prelude is not cached.
    errors: Vec<String>,
    /// TeX's errors in the prelude (a format whose text stops on them),
    /// at their places in its files: reported with every build on it,
    /// and such a prelude is never exported.
    diags: Vec<Diagnostic>,
    /// The definitions harvested from its text and files
    /// ([`prelude_defs`]), as the exported prelude kept them: read when
    /// first asked, not harvested again.
    defs_bytes: Option<Vec<u8>>,
    /// Its harvested definitions, once made or read.
    defs: OnceLock<Defs>,
}

/// Prelude environments by the hash of the prelude's text; each is good
/// while the files it read are unchanged.
fn env_cache() -> &'static Mutex<FxHashMap<u64, Vec<Arc<Cached>>>> {
    static C: OnceLock<Mutex<FxHashMap<u64, Vec<Arc<Cached>>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(FxHashMap::default()))
}

/// The SHA-256 of a file as the finder gives it (its path and bytes),
/// zeros where it gives none: what a prelude kept on disk is checked
/// against, across sessions (a 64-bit hash of a file changed since could
/// meet the old one's, and the stale prelude would stay found).
fn file_digest(f: Option<&(String, Vec<u8>)>) -> [u8; 32] {
    f.map_or([0; 32], |(path, bytes)| {
        let mut b = path.as_bytes().to_vec();
        b.push(0);
        b.extend_from_slice(bytes);
        phitex_codecs::sha256::sha256(&b)
    })
}

/// A file a prelude read: its name, digest, path and content key.
type Read = (String, [u8; 32], String, Vec<u8>);

/// The native content key of the file at `path`: its length,
/// modification time (ns) and inode, little-endian (Windows, which has
/// no inode in `std`: its creation time, in 100 ns, in the inode's
/// place: a file put over another is a new one there too); empty where
/// the metadata is not there. What a native host's [`ContentKey`] gives
/// with the path its lookup finds.
#[must_use]
pub fn file_stat_key(path: &str) -> Vec<u8> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if let Ok(m) = std::fs::metadata(path) {
            let ns = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
            return [m.len(), ns, m.creation_time()]
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect();
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(m) = std::fs::metadata(path) {
            let ns = u64::try_from(m.mtime())
                .unwrap_or(0)
                .wrapping_mul(1_000_000_000)
                .wrapping_add(u64::try_from(m.mtime_nsec()).unwrap_or(0));
            return [m.len(), ns, m.ino()]
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect();
        }
    }
    let _ = path;
    Vec::new()
}

/// File `n`'s path and content key, `found` its finder's file: the
/// host's ([`Options::content_key`]), else the finder's path and its
/// stat ([`file_stat_key`]); an empty key: none.
fn located_key(
    keys: Option<&ContentKey>,
    n: &str,
    found: Option<&(String, Vec<u8>)>,
) -> (String, Vec<u8>) {
    match keys {
        Some(k) => k(n).unwrap_or_default(),
        None => found.map_or_else(Default::default, |(p, _)| {
            (p.clone(), file_stat_key(&names::to_host(false, p)))
        }),
    }
}

/// Whether file `n` is as a prelude read it (digest `h`, `path`, `key`):
/// located with the same path and key, without the finder (no bytes
/// read: a session start reads and hashes none of the files the prelude
/// read), else, the finder's file, its stat or its digest the same.
fn read_holds(
    finder: &Finder,
    keys: Option<&ContentKey>,
    n: &str,
    h: &[u8; 32],
    path: &str,
    key: &[u8],
) -> bool {
    if !key.is_empty()
        && let Some(k) = keys
        && k(n).is_some_and(|(p, x)| p == path && x == key)
    {
        return true;
    }
    let f = finder(n);
    if keys.is_none()
        && !key.is_empty()
        && let Some((p, _)) = &f
        && p == path
        && file_stat_key(&names::to_host(false, p)) == key
    {
        return true;
    }
    file_digest(f.as_ref()) == *h
}

/// The hash of a file as the finder gives it.
fn file_hash(f: Option<&(String, Vec<u8>)>) -> u64 {
    f.map_or(0, |(path, bytes)| {
        let mut b = path.as_bytes().to_vec();
        b.push(0);
        b.extend_from_slice(bytes);
        phitex_defuse::hash_bytes(3, &b).max(1)
    })
}

/// The texts of the files written: the `streams` entries (`[name]` opens
/// a file empty, `[name, text]` adds to it, `[name, "", "close"]` closes
/// it: what is written to it until it is opened again goes nowhere, as
/// TeX's §1370 sends a closed stream's writes to the log), in the order
/// first opened.
pub(crate) fn stream_texts(v: &Values, entries: &[ValueId]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut closed: Vec<String> = Vec::new();
    for &e in entries {
        if is_cand_marker(v, e) {
            continue;
        }
        let xs = list_of(v, stream_entry(v, e));
        let name = xs.first().map(|&n| str_of(v, n)).unwrap_or_default();
        let k = if let Some(k) = out.iter().position(|(n, _)| *n == name) {
            k
        } else {
            out.push((name.clone(), String::new()));
            out.len() - 1
        };
        if xs
            .get(2)
            .is_some_and(|&c| v.as_str(c).as_deref() == Some("close"))
        {
            if !closed.contains(&name) {
                closed.push(name);
            }
            continue;
        }
        if let Some(&t) = xs.get(1) {
            if !closed.contains(&name) {
                out[k].1.push_str(&str_of(v, t));
            }
        } else {
            closed.retain(|n| *n != name);
            out[k].1.clear();
        }
    }
    out
}

/// The first element of a candidate marker among a stream's entries
/// ([`crate::run::Run::contribute_stream`]).
pub(crate) const CAND: &str = "cand";

/// Whether `e` is a candidate marker `["cand", piece, c]`, not an entry.
pub(crate) fn is_cand_marker(v: &Values, e: ValueId) -> bool {
    // (the list and its tag looked at in place: no copy of either per
    // entry)
    let tag = v
        .with_list(e, |xs| (xs.len() == 3).then(|| xs[0]))
        .unwrap_or_else(|| {
            let xs = list_of(v, e);
            (xs.len() == 3).then(|| xs[0])
        });
    tag.is_some_and(|t| v.with_str(t, |s| s == CAND).unwrap_or(false))
}

/// A `streams` entry without its page tag (`[page, entry]` or
/// `[page, entry, piece, candidate]` from a page's finisher, `page` its
/// `[piece, nth]`, [`crate::run::Run::contribute_stream`]).
pub(crate) fn stream_entry(v: &Values, e: ValueId) -> ValueId {
    let xs = list_of(v, e);
    match xs.as_slice() {
        [p, x] | [p, x, _, _] if page_of(v, *p).is_some() => *x,
        _ => e,
    }
}

/// A page tag's page: the piece it fired in and the pages fired in that
/// piece before it.
type PageOf = (i64, i64);

/// The [`PageOf`] a page tag names.
fn page_of(v: &Values, p: ValueId) -> Option<PageOf> {
    v.with_list(p, |xs| match xs {
        [a, n] => Some((v.as_int(*a)?, v.as_int(*n)?)),
        _ => None,
    })
    .flatten()
}

/// A page-tagged entry's page and, for a page whose break is inside a
/// piece, that piece and candidate.
pub(crate) fn page_tag(v: &Values, e: ValueId) -> Option<(PageOf, Option<(i64, i64)>)> {
    // (the entry's ids looked at in place: no copy of the list)
    let ids = |xs: &[ValueId]| match xs {
        [j, _] => Some((*j, None)),
        [j, _, p, k] => Some((*j, Some((*p, *k)))),
        _ => None,
    };
    let (j, pk) = v.with_list(e, ids).unwrap_or_else(|| ids(&list_of(v, e)))?;
    Some((
        page_of(v, j)?,
        match pk {
            None => None,
            Some((p, k)) => Some((v.as_int(p)?, v.as_int(k)?)),
        },
    ))
}

/// The `streams` entries (an accumulator's, in the nodes' order) in the
/// order TeX writes them, the candidate markers dropped: a page's
/// entries where its finisher stands (right after the piece it fires
/// in), the pages placed after one piece in their order, and a piece's
/// entries after its candidate `c` after the entries of a page whose
/// break is inside that piece at a candidate before `c` (the page shipped
/// there first: its deferred `\write`s before a later `\closeout`,
/// §1370, §1374). Nothing is dropped but the markers; no read depends on
/// how the finishers placed after one piece are ordered among
/// themselves.
///
/// Example: piece P writes a, passes its candidate 1, closes the file
/// (`m1, close`); page 3 breaks in P at candidate 0 and writes b: the
/// entries `a, m1, close, [3, b, P, 0]` are written `a, b, close`.
pub(crate) fn doc_order(v: &Values, entries: &[ValueId]) -> Vec<ValueId> {
    // (runs of consecutive page entries: the finishers placed after one
    // piece in the order they fired there, stable within one page; the
    // pieces in the run's order)
    let mut es: Vec<ValueId> = Vec::with_capacity(entries.len());
    let mut i = 0;
    while i < entries.len() {
        if page_tag(v, entries[i]).is_none() {
            es.push(entries[i]);
            i += 1;
            continue;
        }
        let a = i;
        while i < entries.len() && page_tag(v, entries[i]).is_some() {
            i += 1;
        }
        let mut run: Vec<ValueId> = entries[a..i].to_vec();
        let mut pieces: Vec<i64> = Vec::new();
        for &e in &run {
            if let Some(((p, _), _)) = page_tag(v, e)
                && !pieces.contains(&p)
            {
                pieces.push(p);
            }
        }
        run.sort_by_key(|&e| {
            page_tag(v, e).map_or((0, 0), |((p, n), _)| {
                (pieces.iter().position(|&q| q == p).unwrap_or(0), n)
            })
        });
        es.extend(run);
    }
    // (each page's last entry, by the piece its break is inside of)
    let mut pages_of: FxHashMap<i64, Vec<(usize, i64)>> = FxHashMap::default();
    for (p, &e) in es.iter().enumerate() {
        if let Some((_, Some((pid, k)))) = page_tag(v, e) {
            let last = es
                .get(p + 1)
                .and_then(|&n| page_tag(v, n))
                .is_none_or(|t| Some(t.0) != page_tag(v, e).map(|u| u.0));
            if last {
                pages_of.entry(pid).or_default().push((p, k));
            }
        }
    }
    let mut anchor: Vec<Option<usize>> = vec![None; es.len()];
    if !pages_of.is_empty() {
        let mut i = 0;
        while i < es.len() {
            let xs = list_of(v, es[i]);
            if !is_cand_marker(v, es[i]) {
                i += 1;
                continue;
            }
            let (pid, c) = (int_of(v, xs[1]), int_of(v, xs[2]));
            let to = pages_of.get(&pid).and_then(|ps| {
                ps.iter()
                    .filter(|&&(p, k)| p > i && k < c)
                    .map(|&(p, _)| p)
                    .max()
            });
            if to.is_some() {
                anchor[i] = to;
                if let Some(&n) = es.get(i + 1)
                    && !is_cand_marker(v, n)
                {
                    anchor[i + 1] = to;
                    i += 2;
                    continue;
                }
            }
            i += 1;
        }
    }
    let mut after: FxHashMap<usize, Vec<ValueId>> = FxHashMap::default();
    for (i, a) in anchor.iter().enumerate() {
        if let Some(p) = a {
            after.entry(*p).or_default().push(es[i]);
        }
    }
    let mut out = Vec::with_capacity(es.len());
    for (i, &x) in es.iter().enumerate() {
        if anchor[i].is_none() && !is_cand_marker(v, x) {
            out.push(x);
        }
        if let Some(m) = after.remove(&i) {
            out.extend(m.into_iter().filter(|&y| !is_cand_marker(v, y)));
        }
    }
    out
}

/// The texts of the files the job wrote, from an accumulated `streams`
/// sequence, in the order first opened.
pub(crate) fn written_texts(v: &Values, streams: Option<ValueId>) -> Vec<(String, String)> {
    let streams = streams.map(|s| v.seq_to_vec(s)).unwrap_or_default();
    stream_texts(v, &doc_order(v, &streams))
}

/// The definitions the read-back of each job-written file would make
/// (the third element of its `streams` entries, [`Run::interpret_line`]),
/// in TeX's order: per file, `(field, [value, global])`, each field once,
/// where it was first defined, with its last value.
pub(crate) fn written_defs(
    v: &Values,
    streams: Option<ValueId>,
) -> Vec<(String, Vec<(String, ValueId)>)> {
    let streams = streams.map(|s| v.seq_to_vec(s)).unwrap_or_default();
    let mut out: Vec<(String, Vec<(String, ValueId)>)> = Vec::new();
    for e in doc_order(v, &streams) {
        let xs = list_of(v, stream_entry(v, e));
        let Some(&made) = xs.get(2) else { continue };
        let name = str_of(v, xs[0]);
        let k = if let Some(k) = out.iter().position(|(n, _)| *n == name) {
            k
        } else {
            out.push((name, Vec::new()));
            out.len() - 1
        };
        merge_defs(v, &mut out[k].1, made);
    }
    out
}

/// One line's definitions (`made`, [`Run::interpret_line`]) added to a
/// file's read-back definitions `ds` ([`written_defs`]): each field
/// once, where it was first defined, with its last value.
pub(crate) fn merge_defs(v: &Values, ds: &mut Vec<(String, ValueId)>, made: ValueId) {
    for d in list_of(v, made) {
        let xs = list_of(v, d);
        // (`[field]`: a definition a read-back nested in the line
        // made, the other file's: a key of this file whose value that
        // file publishes, `UNIT` here)
        let (f, val) = match xs.as_slice() {
            [f, x, g] => (str_of(v, *f), v.list(vec![*x, *g])),
            [f] => (str_of(v, *f), ValueId::UNIT),
            _ => continue,
        };
        match ds.iter_mut().find(|(n, _)| *n == f) {
            Some(slot) if val != ValueId::UNIT => slot.1 = val,
            Some(_) => {}
            None => ds.push((f, val)),
        }
    }
}

/// The key set of file `name` read back per field (`wkeys:<name>`) from
/// its definitions `ds` ([`written_defs`]): [`WRITTEN_KEY`], then each
/// field, a key a nested read-back's file publishes by its id. A set: in
/// the order of the fields' names, not of their first definitions, which
/// moves with the text (biblatex's `.aux` read back as a fold: its
/// `\blx@prelim@lastcites@0` first defined 14th in one pass and 93rd in
/// the next, the same 104 keys, and `\begin{document}` and its
/// bibliography ran again on the key set at every edit, accl 25569). A
/// read-back sets each key's field apart; two keys of one field (a nested
/// file's) keep their order, as do the errors (`rberr:`) a file gives.
pub(crate) fn key_set(v: &Values, name: &str, ds: &[(String, ValueId)]) -> ValueId {
    let mut keyed: Vec<(usize, String)> = ds
        .iter()
        .enumerate()
        .map(|(i, (f, val))| {
            (
                i,
                if *val == ValueId::UNIT {
                    wdef_id(name, f)
                } else {
                    f.clone()
                },
            )
        })
        .collect();
    keyed.sort_by(|(i, a), (j, b)| {
        let (fa, fb) = (wdef_field(a), wdef_field(b));
        match (fa.starts_with("rberr:"), fb.starts_with("rberr:")) {
            (true, true) => i.cmp(j),
            (x, y) if x != y => x.cmp(&y),
            _ => fa.cmp(fb).then(i.cmp(j)),
        }
    });
    let mut keys = vec![v.str(WRITTEN_KEY)];
    keys.extend(keyed.iter().map(|(_, k)| v.str(k)));
    v.list(keys)
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u64).to_le_bytes());
    out.extend_from_slice(b);
}

fn put_tree(out: &mut Vec<u8>, t: &Tree) {
    match t {
        Tree::Leaf(Value::Unit) => out.push(0),
        Tree::Leaf(Value::Bool(b)) => out.extend([1, u8::from(*b)]),
        Tree::Leaf(Value::Int(i)) => {
            out.push(2);
            out.extend_from_slice(&i.to_le_bytes());
        }
        Tree::Leaf(Value::Str(x)) => {
            out.push(3);
            put_bytes(out, x.as_bytes());
        }
        Tree::Leaf(_) => out.push(4),
        Tree::List(xs) | Tree::Seq(xs) => {
            out.push(if matches!(t, Tree::List(_)) { 5 } else { 6 });
            out.extend_from_slice(&(xs.len() as u64).to_le_bytes());
            for x in xs {
                put_tree(out, x);
            }
        }
    }
}

/// A reader over serialised bytes.
struct Rd<'a>(&'a [u8]);

impl Rd<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn string(&mut self) -> Option<String> {
        let n = usize::try_from(self.u64()?).ok()?;
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
    fn tree(&mut self) -> Option<Tree> {
        let tag = self.take(1)?[0];
        Some(match tag {
            0 => Tree::Leaf(Value::Unit),
            1 => Tree::Leaf(Value::Bool(self.take(1)?[0] != 0)),
            2 => Tree::Leaf(Value::Int(i64::from_le_bytes(
                self.take(8)?.try_into().ok()?,
            ))),
            3 => Tree::Leaf(Value::Str(self.string()?.into_boxed_str())),
            4 => Tree::Leaf(Value::Nil),
            5 | 6 => {
                let n = usize::try_from(self.u64()?).ok()?;
                let mut xs = Vec::with_capacity(n.min(1 << 20));
                for _ in 0..n {
                    xs.push(self.tree()?);
                }
                if tag == 5 {
                    Tree::List(xs)
                } else {
                    Tree::Seq(xs)
                }
            }
            _ => return None,
        })
    }
}

/// The layout of an exported prelude and of what it binds. Bump when
/// the serialised environment's layout, the node args, the `Fields` set,
/// the hint args or the state fields' names change: a prelude exported
/// under another layout is refused (rebuilt), never loaded.
// (4: fonts by key, `crate::fonts::key_of`; the format's font order
// `fontorder`)
// (5: the environment a table of distinct value nodes and the bindings
// by field, `crate::fmtenv`)
// (9: the files a prelude read and its text by their SHA-256, each file
// with its path and content key)
pub const PRELUDE_LAYOUT: u32 = 9;

/// latexmk's `max_repeat`: the most runs of pdflatex it makes while the
/// files a document reads back change. Past them it stops with "Maximum
/// runs of pdflatex reached without getting stable files" and fails
/// ("'pdflatex' needed too many passes", exit 12), the last run's PDF
/// left in place (latexmk 4.87 on an `.aux` file that never settles, mc 76769).
/// A build here makes the same runs (the first evaluation's, and the
/// passes of the readers of a file read back, `Limits::final_reruns`,
/// or the evaluations made again for `\write18`'s files,
/// [`Options::shell_passes`]) and fails the same way
/// ([`Build::no_fixpoint`]).
pub const LATEXMK_MAX_REPEAT: u32 = 5;

/// The exported prelude's magic, before the layout and the engine's
/// identity.
const PRELUDE_MAGIC: &[u8; 8] = b"PHITEXPR";

/// The engine's identity ([`engine_identity`]): a format exported by an
/// engine of another identity is not read, one of the same is, whatever
/// else the binary holding it changed (a cache names formats by it).
#[must_use]
pub fn engine_id() -> u64 {
    engine_identity()
}

/// The engine's identity: a hash of this crate's sources and of those it
/// depends on by path, the engine's among them (`build.rs`), so changing
/// the engine or how this crate encodes its state invalidates every
/// exported prelude.
fn engine_identity() -> u64 {
    u64::from_str_radix(env!("PHITEX_TEX_SRC_HASH"), 16).unwrap_or(0)
}

/// The format's fonts by key in the order it loaded them (`fontorder`,
/// an environment field): TeX numbers a document's fonts after them,
/// in the order of the document's first loads ([`font_order`]).
pub(crate) const FONT_ORDER: &str = "fontorder";

/// What pdfTeX's `pdftex_fail` says after its line (`utils.c`): the
/// job's last words, no PDF file written.
pub const FAIL_END: &str = " ==> Fatal error occurred, no output PDF file produced!";

/// The program's name ([`Options::program`]), a job binding: what the
/// output's fatal errors name (`pdftex_fail`, `crate::assemble`).
pub(crate) const PROGRAM: &str = "program";

/// The fonts' keys in the order of their first `fontload` records in
/// `line` (the line's accumulator, a sequence), each once.
pub(crate) fn font_order(v: &Values, line: Option<ValueId>) -> Vec<i64> {
    let mut seen = phitex_defuse::FxHashSet::default();
    let mut out = Vec::new();
    for x in line
        .map(|l| crate::val::cat_to_vec(v, l))
        .unwrap_or_default()
    {
        if let Some(k) = crate::pdfout::fontload_key(v, x)
            && seen.insert(k)
        {
            out.push(k);
        }
    }
    out
}

/// The key of a prelude: the SHA-256 of the layout and the engine, its
/// text and jobname (their digest) and what it read (each file's).
fn prelude_key_of(text_digest: &[u8; 32], reads: &[Read]) -> [u8; 32] {
    let mut b = PRELUDE_LAYOUT.to_le_bytes().to_vec();
    b.extend_from_slice(&engine_identity().to_le_bytes());
    b.extend_from_slice(text_digest);
    for (n, h, _, _) in reads {
        b.extend_from_slice(n.as_bytes());
        b.push(0);
        b.extend_from_slice(h);
    }
    phitex_codecs::sha256::sha256(&b)
}

/// `[magic][layout][engine][key][reads][env]`, as
/// [`Build::export_prelude`] writes it.
fn serialise(c: &Cached) -> Vec<u8> {
    serialise_as(c, PRELUDE_LAYOUT, engine_identity())
}

fn serialise_as(c: &Cached, layout: u32, engine: u64) -> Vec<u8> {
    let mut out = PRELUDE_MAGIC.to_vec();
    out.extend_from_slice(&layout.to_le_bytes());
    out.extend_from_slice(&engine.to_le_bytes());
    out.extend_from_slice(&c.key);
    out.extend_from_slice(&c.text_key.to_le_bytes());
    out.extend_from_slice(&c.text_digest);
    out.extend_from_slice(&(c.reads.len() as u64).to_le_bytes());
    for (n, h, path, key) in &c.reads {
        put_bytes(&mut out, n.as_bytes());
        out.extend_from_slice(h);
        put_bytes(&mut out, path.as_bytes());
        put_bytes(&mut out, key);
    }
    c.env.write(&mut out);
    // (its harvested definitions: as read, else as made in this process)
    let made = c.defs.get().map(|d| d.to_bytes());
    match c.defs_bytes.as_ref().or(made.as_ref()) {
        Some(d) => {
            out.push(1);
            put_bytes(&mut out, d);
        }
        None => out.push(0),
    }
    out
}

/// A prelude exported under this layout and engine; `None` (rebuild)
/// for any other.
fn deserialise(b: &[u8]) -> Option<Cached> {
    let c = deserialise_as(b, PRELUDE_LAYOUT, engine_identity());
    if c.is_none() && !b.is_empty() {
        eprintln!("format cache rebuilt (layout changed)");
    }
    c
}

fn deserialise_as(b: &[u8], layout: u32, engine: u64) -> Option<Cached> {
    let mut r = Rd(b);
    if r.take(8)? != PRELUDE_MAGIC
        || u32::from_le_bytes(r.take(4)?.try_into().ok()?) != layout
        || r.u64()? != engine
    {
        return None;
    }
    let key: [u8; 32] = r.take(32)?.try_into().ok()?;
    let text_key = r.u64()?;
    let text_digest: [u8; 32] = r.take(32)?.try_into().ok()?;
    let n = usize::try_from(r.u64()?).ok()?;
    let mut reads = Vec::new();
    for _ in 0..n {
        let name = r.string()?;
        let h: [u8; 32] = r.take(32)?.try_into().ok()?;
        let path = r.string()?;
        let k = usize::try_from(r.u64()?).ok()?;
        let key = r.take(k)?.to_vec();
        reads.push((name, h, path, key));
    }
    let (env, rest) = crate::fmtenv::FormatEnv::read(r.0)?;
    let mut r = Rd(rest);
    let defs_bytes = match r.take(1)?[0] {
        0 => None,
        1 => {
            let n = usize::try_from(r.u64()?).ok()?;
            Some(r.take(n)?.to_vec())
        }
        _ => return None,
    };
    if !r.0.is_empty() {
        return None;
    }
    Some(Cached {
        defs_bytes,
        defs: OnceLock::new(),
        key,
        text_key,
        text_digest,
        reads,
        env: Arc::new(env),
        errors: Vec::new(),
        diags: Vec::new(),
    })
}

/// `\time`, `\day`, `\month`, `\year` at `t` seconds since 1970 (UTC,
/// as with `SOURCE_DATE_EPOCH`).
fn date_params(t: i64) -> [(&'static str, i64); 4] {
    let d = phitex_pdf::pdf_date(t);
    let n = |a: usize, b: usize| d.get(a..b).and_then(|x| x.parse().ok()).unwrap_or(0);
    [
        ("param:time", n(10, 12) * 60 + n(12, 14)),
        ("param:day", n(8, 10)),
        ("param:month", n(6, 8)),
        ("param:year", n(2, 6)),
    ]
}

/// What the evaluations of one build or edit did.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// Memory after the build: the process's resident set (kB, from
    /// /proc; 0 where there is none), the value store's payload (bytes),
    /// and the collections the evaluations made.
    pub rss_kb: u64,
    pub values_bytes: u64,
    pub collections: u64,
    /// The engine's counters, summed over the evaluations.
    pub nodes_run: u64,
    pub runs: u64,
    /// Nodes run again other than by resumptions, the resumptions (runs
    /// going on from where their node parked, woken by what it parked
    /// on) and the parks (`phitex_defuse::Report`'s).
    pub refuted_nodes: u64,
    pub resumptions: u64,
    pub parks: u64,
    /// Runs that waited, before doing anything, for a node before them
    /// that may define a name they read (`phitex_defuse::Report::waits`):
    /// not counted in `runs`.
    pub waits: u64,
    pub cutoffs: u64,
    pub created: u64,
    pub freed: u64,
    /// Evaluations (one, plus one per round of files supplied).
    pub rounds: u64,
    /// Live nodes after.
    pub live: usize,
    /// Always 0: no expansion reads on into another node any more.
    pub tails: u64,
    /// Paragraph-ending items after which the list was not vertical
    /// (OUTPUT.md §5). Always 0: a region runs on its own nest.
    pub par_boundary_violations: u64,
    /// Outer `\fi`s that found no conditional at the depth the text's
    /// nesting gave their node (OUTPUT.md §6).
    pub if_depth_violations: u64,
    /// Always 0 (see `tails`).
    pub tail_siblings: u64,
    /// Children that ran out of text (a claim measured short: a bug).
    pub starved: u64,
    /// Cuts the finishers asked for (`crate::pages`: a routine run after
    /// the piece its page finished inside of changed what the piece's
    /// commands after the candidate saw): each costs a round.
    pub cuts: u64,
    /// The passes the files read back took to their fixpoint
    /// (`Report::passes`).
    pub loop_rounds: u64,
    /// The evaluations made again because the files `\write18`'s
    /// commands made changed ([`Options::shell_passes`]): a cold build of
    /// a minted document makes one, as `pdflatex` is run twice.
    pub shell_passes: u64,
    /// The runs of each pass of the last evaluation (`Report::pass_runs`).
    pub pass_runs: Vec<u64>,
    /// Nodes that waited on a value not known yet, and stops.
    pub pending_waits: u64,
    /// Waits on a node whose declared set was pending.
    pub pending_sets: u64,
    pub stops: u64,
    /// The runs' periodic checks (`phitex_defuse::Report::ticks`), summed
    /// over the build's evaluations.
    pub ticks: u64,
    /// Attempts that resumed a stopped run at its blocked read, and that
    /// started over though one was kept (a read changed).
    pub resumed: u64,
    /// Runs that ended at their text's end with a continuation
    /// (`crate::cut`).
    pub text_cuts: u64,
    /// Runs that ended at a group's close with a continuation
    /// (`crate::cut`).
    pub group_cuts: u64,
    /// Pictures whose body a run read inline though they were found
    /// (`crate::pic`): a child's refusal, a picture after a refused one.
    /// With [`Stats::runs_by_op`]'s `pic` runs, the pictures' runs.
    pub pics_inline: u64,
    /// Costly calls whose child's output a run took in their place
    /// (`crate::call`).
    pub calls_taken: u64,
    /// Runs of the text's pieces begun after a run claimed the rest of
    /// the input at a fatal error (none: the job ends there, §93).
    pub starts_after_fatal: u64,
    pub cut_in_run: u64,
    pub restarted: u64,
    /// Stopped runs restarted instead of resumed, by the first read that
    /// refused the resume.
    pub restarted_by: Vec<(&'static str, u64)>,
    /// Environment reads the engine's provider answered in place.
    pub env_provided: u64,
    /// The executor's threads.
    pub threads: usize,
    /// The evaluate calls' wall time, summed (zero without a clock).
    pub wall: std::time::Duration,
    /// The operations' run time, summed over every run, timed inside
    /// the run (zero without a clock): useful work, so `busy / wall`
    /// is the parallelism achieved. A worker waiting for work counts
    /// nothing.
    pub busy: std::time::Duration,
    /// The engine's own count of the runs' time, summed over workers
    /// (`phitex_defuse::Times::op_ns`, always measured, unlike `busy`),
    /// and of it the runs thrown away (`Times::wasted_ns`: not their
    /// node's last).
    pub engine_busy: std::time::Duration,
    pub engine_wasted: std::time::Duration,
    /// The most operation runs at once (not worker loops).
    pub peak_running: usize,
    /// The batches of tasks the executor was given, those it ran on
    /// the calling thread (one task, or one thread), and the largest.
    /// A task is a worker's loop over runs, so a batch's size is the
    /// engine's task count, not the runs ready.
    pub batches: u64,
    pub batches_inline: u64,
    pub jobs_max_batch: usize,
    /// The longest chain of runs that waited on each other over this
    /// build's evaluations (`realised_critical_path`), in nodes.
    pub critical_path: Option<usize>,
    /// The engine's realised critical path (`Report::realised_critical_path`:
    /// the longest chain of runs that waited for each other, counted from
    /// 1; reads a guess or a prediction answered are no link), the most
    /// over this build's evaluations.
    pub realised_critical_path: u32,
    /// The engine's realised critical path by time
    /// (`Report::realised_critical_time`: the same chain, summed by run
    /// time), the most over this build's evaluations, and that
    /// evaluation's run times by node (`Report::run_times`, longest
    /// first, the first ten): where the chain's time goes.
    pub realised_critical_time: std::time::Duration,
    pub run_times: Vec<(u64, std::time::Duration)>,
    /// The light page steps run (OUTPUT.md §4.2a), and those of them
    /// with no output routine, which may define anything.
    pub page_steps: u64,
    /// The engine's runs by operation (`exec`, `fold`, `finish`,
    /// `resume`, `place`, ...), every attempt, summed over the evaluations.
    pub runs_by_op: Vec<(&'static str, u64)>,
    /// Every node made to run again in the last build or edit: its raw
    /// id, its operation, and why (the engine's `Rerun` kind and the
    /// field's name).
    pub reruns: Vec<(u64, &'static str, String)>,
    /// The nodes of the last build or edit whose run stood on its last
    /// run's reads (`phitex_defuse::Report::stood`): made to run again
    /// (`reruns`), their operation did not run.
    pub stood: Vec<u64>,
    /// (measure, with `PHITEX_RUN_LOG` set) every run attempt in the last
    /// build or edit, in order: the node's raw id, its operation, whether
    /// it resumed a parked run, whether it ran speculatively, how it
    /// ended (`o` finished, `s` stopped, `x` other), and the evaluation's
    /// index in the build or edit (its round).
    pub run_log: Vec<(u64, &'static str, bool, bool, u8, u64)>,
    /// The version of the text the result is for ([`Build::version`]).
    pub version: u64,
    /// The texts taken while the engine evaluated (the engine's
    /// `edits_applied`): each one's version and the step it came before.
    pub absorbed: Vec<(u64, u64)>,
    /// Scheduler steps.
    pub steps: u64,
    /// Nodes whose text bounded what they may define ([`crate::hints`]),
    /// and those that may define anything, among the live nodes that
    /// ran.
    pub nodes_bounded: u64,
    pub nodes_any: u64,
    /// Nodes whose hint's assumptions (catcodes, meanings) did not hold
    /// when they ran: a diagnostic, never a silent fallback.
    pub regime_violations: u64,
    /// The engine's undeclared-definition errors (a definition outside
    /// a node's `may_define` bound). A static definition list is a
    /// guess the engine widens: a run defining outside it is counted in
    /// [`Stats::defs_refuted`], not here.
    pub undeclared_definitions: u64,
    /// The engine's guess counters (spec-redesign §0.2): declared
    /// claims, effects and definition lists a run refuted, and the
    /// siblings a refuted claim took or released.
    pub claims_refuted: u64,
    pub effects_refuted: u64,
    pub claim_siblings: u64,
    pub defs_refuted: u64,
    /// Nodes answering `Any` because their class is demoted
    /// (`crate::hints`; `PHITEX_HINTS=1` names the class).
    pub hints_demoted: u64,
    /// Nodes whose text is a token list (`["t", ...]`), and nodes
    /// reading source text (a document slice, a line, a file).
    pub nodes_token_frames: u64,
    pub nodes_text_frames: u64,
    /// Nodes whose own slice is a paragraph region (`hints::slices_of`):
    /// a paragraph another node's run took is not one.
    pub nodes_paragraphs: u64,
    /// Paragraph-region slices run inside another node's run (pulled).
    pub paragraphs_taken: u64,
    /// Runs that read on with their one group open because leaving it
    /// to the engine as a scope would define a field both at the run's
    /// level and in the scope: 0 since the engine takes both entries
    /// (kept as a check).
    pub scope_both_levels: u64,
    /// The fields whose speculative reads were refuted, with counts,
    /// most first.
    pub refuted_by_field: Vec<(String, u64)>,
    /// The refuted predictions by field, with counts, most first.
    pub predictions_refuted_by_field: Vec<(String, u64)>,
    /// The readers re-asked by field, by the reader's operation: `(op,
    /// field, count)` over the build ([`Stats::refuted_by_op`]).
    pub refuted_by_op_field: Vec<(&'static str, String, u64)>,
    /// Nodes the placements made, by operation, over the build's
    /// evaluations (a placement kept makes none).
    pub placed_by_op: Vec<(&'static str, u64)>,
    /// Placements relocated instead of remade over the build's
    /// evaluations (`phitex_defuse::Report::placements_moved`), and by
    /// the relocated node's operation.
    pub placements_moved: u64,
    pub placements_moved_by_op: Vec<(&'static str, u64)>,
    /// Runs whose commit found every output of the node's run before
    /// equal (`phitex_defuse::Report::runs_wasted`: definitions,
    /// relations, contributions, output, brackets, placements), over
    /// the build's evaluations, and by operation: the ledger's wasted
    /// runs (`acct: ledger`).
    pub runs_wasted: u64,
    pub wasted_by_op: Vec<(&'static str, u64)>,
    /// The profile units the page loop folded over all its runs.
    pub units_folded: u64,
    /// The siblings the runs read on into (`Run::pull`), over all runs:
    /// a run on a wrong guess that reads on counts what it took.
    pub siblings_pulled: u64,
    /// What the last build or edit's evaluations ran ([`RunReport`]).
    pub last: RunReport,
    /// The engine's speculative runs: kept with outstanding
    /// assumptions, confirmed, and whose assumptions failed.
    pub speculations: u64,
    pub confirmations: u64,
    pub mispredictions: u64,
    /// Predicted definitions ([`Options::pkg_predict`]) the runs
    /// confirmed, and refuted (their readers re-ran).
    pub predictions_confirmed: u64,
    pub predictions_refuted: u64,
    /// Results dropped at apply because the node went away or was
    /// re-bound (`dead_result`), or no longer takes a result
    /// (`state_result`): the engine's probe counters, totals since their
    /// last reset, with the `profile` feature only (0 without it).
    pub dead_result: u64,
    pub state_result: u64,
    /// The engine's parallel-apply probe counters (`profile` feature,
    /// totals since their last reset): tail passes, use records, and
    /// slices aborted.
    pub tail: u64,
    pub use_record: u64,
    pub slice_abort: u64,
    /// The most nodes ready at one step, and the speculative runs that
    /// ran out of fuel.
    pub max_ready: usize,
    pub fuel_outs: u64,
    /// The document's package loads (`crate::pkgrec`), those given a
    /// record and those given the optimistic hint (since the build
    /// began), their finished runs (speculative ones included), the
    /// most at once, the span from the first's start to the last's
    /// end, and how many are on the critical chain.
    pub pkg_loads: u64,
    /// Of those, the loads another node's run took (claimed: not run
    /// as their own node).
    pub pkg_claimed: u64,
    pub pkg_recorded: u64,
    /// The package loads applied from a kept run ([`Options::pkgmemo_source`]),
    /// and those with kept runs none of which held.
    pub pkg_applied: u64,
    pub pkg_not_applied: u64,
    pub pkg_optimistic: u64,
    pub pkg_runs: u64,
    pub pkg_max_concurrent: usize,
    pub pkg_wall: std::time::Duration,
    pub pkg_on_critical: u64,
    /// Loads whose record predicted their outputs
    /// ([`Options::pkg_predict`]), of those whose run published exactly
    /// the predicted values, and the fields predicted wrong (a value
    /// that differs, or a field one side lacks), as `key: field`.
    pub pkg_predicted: u64,
    pub pkg_predict_right: u64,
    pub pkg_predict_wrong: Vec<String>,
    /// Document nodes given their record's hint (`crate::pkgrec`, since
    /// the build began).
    pub node_recorded: u64,
    /// Each node's run time in the evaluations (all its attempts), in
    /// microseconds, by node (`Report::run_times`, all of them).
    pub piece_times: Vec<(u64, u64)>,
    /// spec-final §1: where each evaluation's time went (the engine's
    /// `Report::times`).
    pub round_times: Vec<phitex_defuse::Times>,
    /// The operations' run time and runs by node kind
    /// (`crate::exec::KINDS`), over the evaluations.
    pub op_by_kind: Vec<(&'static str, std::time::Duration, u64)>,
    /// The environment pushes made to the engine (spec-final §4.5).
    pub env_calls: u64,
}

/// A rerun cause's kind and field (`phitex_defuse::Cause`).
fn cause_parts(c: &phitex_defuse::Cause) -> (&'static str, Option<Field>) {
    use phitex_defuse::Cause as C;
    match c {
        C::Rebind { field, .. } => ("Rebind", Some(*field)),
        C::Changed { field, site } => (
            if site.is_some() {
                "Changed"
            } else {
                "ChangedStart"
            },
            Some(*field),
        ),
        C::Range { field, .. } => ("Range", Some(*field)),
        C::Output { .. } => ("Output", None),
        C::Environment { field } => ("Environment", Some(*field)),
        C::Structure => ("Structure", None),
        C::Created { .. } => ("Created", None),
        C::Edited => ("Edited", None),
    }
}

/// (`PHITEX_RUN_AUDIT`) Every node run again in the evaluation by what
/// made it: its operation, the cause's kind and field.
fn print_rerun_classes(eng: &Engine, r: &Report) {
    let v = eng.values();
    let mut by: std::collections::BTreeMap<(String, &'static str, String), u64> =
        std::collections::BTreeMap::new();
    for (n, c) in &r.rerun_causes {
        let op = eng.node_info(*n).map_or("gone", |i| i.op).to_owned();
        let (kind, field) = cause_parts(c);
        let f = field.map_or_else(|| "-".to_owned(), |f| crate::val::field_name(v, f));
        *by.entry((op, kind, f)).or_default() += 1;
    }
    let mut rows: Vec<_> = by.into_iter().collect();
    rows.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
    for ((op, kind, f), n) in rows {
        eprintln!("acct-edit: rerun class {op} {kind} {f}: {n} runs");
    }
}

/// The ledger of an evaluation (`acct: ledger`, with `PHITEX_TEX_TIME`):
/// one row per operation: its live nodes, its runs, its wasted runs
/// (`Report::runs_wasted`: reruns that left every output as it was),
/// the three fields that re-asked its nodes most (`Report::rerun_causes`
/// by the woken node's operation), the nodes its placements made and
/// the nodes of the operation relocated. The ideal row is nodes == runs,
/// 0 wasted, made == nodes, 0 moved.
fn print_ledger(
    eng: &Engine,
    r: &Report,
    nodes_by_op: &std::collections::BTreeMap<&'static str, u64>,
) {
    let v = eng.values();
    let mut refuted: std::collections::BTreeMap<
        &'static str,
        std::collections::BTreeMap<String, u64>,
    > = std::collections::BTreeMap::new();
    for (n, c) in &r.rerun_causes {
        let Some(f) = cause_parts(c).1 else { continue };
        let Some(op) = eng.node_info(*n).map(|i| i.op) else {
            continue;
        };
        *refuted
            .entry(op)
            .or_default()
            .entry(field_name(v, f))
            .or_default() += 1;
    }
    let by = |list: &[(&'static str, u64)], op: &str| Report::by_op(list, op);
    let mut ops: Vec<&'static str> = nodes_by_op.keys().copied().collect();
    for &(op, _) in r.runs_by_op.iter().chain(&r.placed_by_op) {
        if !ops.contains(&op) {
            ops.push(op);
        }
    }
    eprintln!("acct: ledger (op: nodes runs wasted | refuted by field, top three | placed moved)");
    for op in ops {
        let mut top: Vec<(String, u64)> = refuted
            .get(op)
            .map(|m| m.iter().map(|(f, n)| (f.clone(), *n)).collect())
            .unwrap_or_default();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top.truncate(3);
        let top: Vec<String> = top.iter().map(|(f, n)| format!("{f} {n}")).collect();
        eprintln!(
            "acct: ledger {op}: {} {} {} | {} | {} {}",
            nodes_by_op.get(op).copied().unwrap_or(0),
            by(&r.runs_by_op, op),
            by(&r.wasted_by_op, op),
            if top.is_empty() {
                "-".to_owned()
            } else {
                top.join(", ")
            },
            by(&r.placed_by_op, op),
            by(&r.placements_moved_by_op, op)
        );
    }
    eprintln!(
        "acct: ledger all: {} {} {} | placed {} moved {}",
        eng.live_nodes(),
        r.runs,
        r.runs_wasted,
        r.placed_by_op.iter().map(|x| x.1).sum::<u64>(),
        r.placements_moved
    );
}

/// The cold accounting of an evaluation (spec-final §1), with
/// `PHITEX_TEX_TIME`: the engine's split of its time, the runs per node,
/// the op time by node kind, the realised critical path in nodes and
/// time and the kinds on the engine's critical chain, and the
/// environment pushes.
#[allow(clippy::too_many_lines)]
fn print_accounting(
    eng: &Engine,
    r: &Report,
    threads: usize,
    by_kind: &[(&'static str, std::time::Duration, u64)],
    env_calls: u64,
) {
    #[allow(clippy::cast_precision_loss)]
    let ms = |ns: u64| ns as f64 / 1e6;
    let t = &r.times;
    eprintln!(
        "acct: wall {:.3} ms at {threads} threads; summed over workers: op {:.3} ms (wasted {:.3}), commit {:.3} ms ({} commits, max {:.3} ms), re-ask {:.3} ms, idle {:.3} ms, lock wait {:.3} ms (max {:.3} ms)",
        ms(t.wall_ns),
        ms(t.op_ns),
        ms(t.wasted_ns),
        ms(t.commit_ns),
        r.commits,
        ms(t.commit_max_ns),
        ms(t.reask_ns),
        ms(t.idle_ns),
        ms(t.lock_wait_ns),
        ms(t.lock_wait_max_ns)
    );
    if phitex_defuse::obs::enabled() {
        let sites: Vec<String> = phitex_defuse::obs::snapshot()
            .lock_sites
            .iter()
            .filter(|s| s.1 > 0)
            .map(|(f, w)| format!("{f} {:.3}", ms(*w)))
            .collect();
        eprintln!(
            "acct: lock wait by the file taking it (ms, the process so far): {}",
            sites.join(", ")
        );
        let lines: Vec<String> = phitex_defuse::obs::lock_lines()
            .iter()
            .take(12)
            .map(|(l, w)| format!("{l} {:.3}", ms(*w)))
            .collect();
        eprintln!(
            "acct: lock wait by line (ms, the process so far): {}",
            lines.join(", ")
        );
    }
    if let Some(n) = r.commit_max_node {
        let i = eng.node_info(n);
        let head: String = i
            .as_ref()
            .and_then(|i| i.args.first().map(|&a| eng.values().render(a)))
            .unwrap_or_default()
            .chars()
            .take(60)
            .collect();
        eprintln!(
            "acct: longest commit {:.3} ms: node {} {} [defs, contribs, reads, placed] {:?} {head}",
            ms(t.commit_max_ns),
            n.raw(),
            i.map_or("gone", |i| i.op),
            eng.record_sizes(n)
        );
    }
    let live = eng.live_nodes().max(1);
    #[allow(clippy::cast_precision_loss)]
    let rpn = r.runs as f64 / live as f64;
    eprintln!(
        "acct: {} runs, {} nodes run, {} live nodes, {rpn:.2} runs/node, {} refuted, {} resumed of {} parks, {} relations resolved, {} shaped, {} steals, {} segments, {} passes",
        r.runs,
        r.nodes_run,
        live,
        r.refuted_nodes,
        r.resumed,
        r.parks,
        r.relative_resolved,
        r.shaped,
        r.steals,
        r.segments,
        r.passes
    );
    let kinds: Vec<String> = by_kind
        .iter()
        .filter(|k| k.2 > 0)
        .map(|(k, d, n)| format!("{k} {:.3} ms/{n}", d.as_secs_f64() * 1e3))
        .collect();
    eprintln!("acct: op time by kind: {}", kinds.join(", "));
    {
        eprintln!(
            "acct: frontier: {} reads held past the page layer's frontier",
            eng.frontier_held()
        );
        let (w, held, halved, doubled, first) = eng.window_stats();
        eprintln!(
            "acct: window: width {w} places, {held} runs held, {halved} halvings, {doubled} doublings, {first} first reads waited"
        );
    }
    // (runs against live nodes per operation: where the runs beyond one a
    // node go)
    let nodes_by_op: std::collections::BTreeMap<&'static str, u64> = {
        let mut nodes: std::collections::BTreeMap<&'static str, u64> =
            std::collections::BTreeMap::new();
        let (mut found, mut i, target) = (0usize, 0u64, eng.live_nodes());
        while found < target && i < 1 << 32 {
            if let Some(info) = eng.node_info(phitex_defuse::NodeId::from_raw(i)) {
                *nodes.entry(info.op).or_default() += 1;
                found += 1;
            }
            i += 1;
        }
        nodes
    };
    {
        let nodes = &nodes_by_op;
        let by: Vec<String> = nodes
            .iter()
            .map(|(op, n)| {
                let runs = r.runs_by_op.iter().find(|x| x.0 == *op).map_or(0, |x| x.1);
                #[allow(clippy::cast_precision_loss)]
                let per = runs as f64 / *n as f64;
                format!("{op} {runs}/{n} ({per:.2})")
            })
            .collect();
        eprintln!("acct: runs/live nodes by op: {}", by.join(", "));
    }
    if !r.collections.is_empty() {
        let cs: Vec<String> = r
            .collections
            .iter()
            .map(|(c, held)| {
                format!(
                    "{} -> {} MB ({} lists, {} sequence nodes; held {} ms)",
                    c.bytes_before >> 20,
                    c.bytes_after >> 20,
                    c.lists,
                    c.ropes,
                    held / 1_000_000
                )
            })
            .collect();
        eprintln!(
            "acct: collections {}: {}; reader records swept {}",
            cs.len(),
            cs.join(", "),
            r.readers_swept
        );
    }
    let commits: Vec<String> = r
        .commit_by_op
        .iter()
        .take(8)
        .map(|(o, t, k)| {
            format!(
                "{o} {:.3} ms/{k} reads",
                std::time::Duration::from_nanos(*t).as_secs_f64() * 1e3
            )
        })
        .collect();
    eprintln!(
        "acct: commits by op (whole time, reads filed): {}; placed by op {:?}; moved {}; held wakes {} deferred, {} fired, {} passes",
        commits.join(", "),
        r.placed_by_op,
        r.placements_moved,
        r.held_deferred,
        r.held_fired,
        r.held_passes,
    );
    let mut by_field: Vec<(String, u64)> = r
        .refuted_by_field
        .iter()
        .map(|&(f, n)| (crate::val::field_name(eng.values(), f), n))
        .collect();
    by_field.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    by_field.truncate(20);
    eprintln!(
        "acct: {} nodes refuted; refuted by field {by_field:?}",
        r.refuted_nodes
    );
    print_ledger(eng, r, &nodes_by_op);
    if crate::exec::prof_flag!("PHITEX_RUN_AUDIT") {
        print_rerun_classes(eng, r);
    }
    // (the kinds on the engine's critical chain, and why each link waited)
    let mut on_chain: std::collections::BTreeMap<&'static str, usize> =
        std::collections::BTreeMap::new();
    let chain = eng.critical_chain();
    let mut links: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut first = Vec::new();
    for (n, c) in &chain {
        let op = eng.node_info(*n).map_or("?", |i| i.op);
        *on_chain.entry(op).or_default() += 1;
        let c = cause_parts(c).0;
        *links.entry(format!("{op} {c}")).or_default() += 1;
        if first.len() < 40 {
            first.push(format!("{op}:{c}"));
        }
    }
    // (`PHITEX_CHAIN_ALL=1`, profile: every link of the chain, its field
    // by name, and its run, commit, re-ask and gap before it)
    if crate::exec::prof_flag!("PHITEX_CHAIN_ALL") {
        let times: FxHashMap<phitex_defuse::NodeId, [u64; 4]> =
            eng.critical_chain_times().into_iter().collect();
        let v = eng.values();
        for (n, c) in &chain {
            let op = eng.node_info(*n).map_or("?", |i| i.op);
            let (k, f) = cause_parts(c);
            let f = f.map(|f| crate::val::field_name(v, f)).unwrap_or_default();
            let t = times.get(n).copied().unwrap_or_default();
            eprintln!(
                "acct-chain: {op} {} run {:.3} commit {:.3} reask {:.3} gap {:.3} ms {k} {f}",
                n.raw(),
                ms(t[0]),
                ms(t[1]),
                ms(t[2]),
                ms(t[3]),
            );
        }
    }
    eprintln!(
        "acct: critical chain {} links by kind and cause {links:?}; first: {}",
        chain.len(),
        first.join(" ")
    );
    eprintln!(
        "acct: critical path {} nodes, {:.3} ms; chain kinds {on_chain:?}; env calls {env_calls}",
        r.realised_critical_path,
        r.realised_critical_time.as_secs_f64() * 1e3
    );
    {
        // (the client's locks runs found held, by call site)
        let waits = crate::exec::lock_waits();
        let all: std::time::Duration = waits.iter().map(|w| w.2).sum();
        let top: Vec<String> = waits
            .iter()
            .take(12)
            .map(|(at, n, d)| format!("{at} {:.3} ms/{n}", d.as_secs_f64() * 1e3))
            .collect();
        eprintln!(
            "acct: client lock waits {:.3} ms in all; by site: {}",
            all.as_secs_f64() * 1e3,
            top.join(", ")
        );
    }
    let ld = |a: &std::sync::atomic::AtomicU64| a.load(std::sync::atomic::Ordering::Relaxed);
    eprintln!(
        "acct: commands {} (exec {}, finish {}, resume {}, other {}); exec claims declared: none {}, a count {}, pending {}; second passes {} (first passes' commands {})",
        ld(&crate::ops::COMMANDS),
        ld(&crate::ops::COMMANDS_BY[0]),
        ld(&crate::ops::COMMANDS_BY[1]),
        ld(&crate::ops::COMMANDS_BY[2]),
        ld(&crate::ops::COMMANDS_BY[3]),
        ld(&crate::ops::EXEC_CLAIMS[0]),
        ld(&crate::ops::EXEC_CLAIMS[1]),
        ld(&crate::ops::EXEC_CLAIMS[2]),
        ld(&crate::ops::RECUTS[0]),
        ld(&crate::ops::RECUTS[1])
    );
    let mut longest: Vec<(phitex_defuse::NodeId, std::time::Duration)> = r.run_times.clone();
    longest.sort_by_key(|x| std::cmp::Reverse(x.1));
    let longest: Vec<String> = longest
        .iter()
        .take(8)
        .map(|&(n, t)| {
            let info = eng.node_info(n);
            let op = info.as_ref().map_or("gone", |i| i.op);
            let a = info
                .and_then(|i| i.args.first().map(|&x| eng.values().render(x)))
                .unwrap_or_default()
                .chars()
                .take(40)
                .collect::<String>();
            format!("{:.1} ms {op} {a}", t.as_secs_f64() * 1e3)
        })
        .collect();
    eprintln!("acct: longest runs: {longest:?}");
    eprintln!(
        "acct: stops by reader and field (top 15): {:?}",
        crate::run::take_stops(eng.values(), 15)
    );
}

/// An evaluation's counters (`PHITEX_TEX_TIME`).
/// (`PHITEX_PERFECT=n`, a measure) The document built again `n` times from
/// nothing on perfect predictions, the build just made: every node runs
/// once more, nothing it reads a guess ([`Engine::rerun_all`],
/// docs/spec-settled-checks.md §1). A line an evaluation.
fn perfect_build(eng: &Engine, threads: usize) -> Result<Report, phitex_defuse::EvalError> {
    let times = crate::exec::env_str!("PHITEX_PERFECT")
        .and_then(|x| x.parse::<usize>().ok())
        .unwrap_or(1);
    let mut last = None;
    for i in 0..times.max(1) {
        // (the first evaluation's log lines are all out: what follows is this one's)
        eprintln!("perfect begins");
        let asked = eng.rerun_all();
        let r = eng.evaluate(threads)?;
        let ms = |x: u64| std::time::Duration::from_nanos(x).as_secs_f64() * 1e3;
        let t = &r.times;
        eprintln!(
            "perfect {i} -j{threads}: wall {:.1} ms; asked {asked}, {} nodes, {} runs, {} commits, {} waits, {} parks, passes {}; op {:.1} wasted {:.1} commit {:.1} max {:.1} re-ask {:.1} idle {:.1} lock wait {:.1} ms; runs {:?}",
            ms(t.wall_ns),
            r.nodes_run,
            r.runs,
            r.commits,
            r.waits,
            r.parks,
            r.held_passes,
            ms(t.op_ns),
            ms(t.wasted_ns),
            ms(t.commit_ns),
            ms(t.commit_max_ns),
            ms(t.reask_ns),
            ms(t.idle_ns),
            ms(t.lock_wait_ns),
            r.runs_by_op
        );
        let (used, stood, refuted) = eng.starts_checked();
        if used > 0 {
            eprintln!("perfect {i}: starts used {used}, confirmed {stood}, refuted {refuted}");
        }
        last = Some(r);
    }
    Ok(last.expect("at least one evaluation"))
}

fn print_round(eng: &Engine, t: std::time::Duration, r: &Report) {
    // (why nodes ran again, by kind: `Report::rerun_causes`)
    let mut causes = std::collections::BTreeMap::<&'static str, usize>::new();
    if crate::exec::obs_flag!("PHITEX_RERUN_SHOW") {
        for (n, c) in &r.rerun_causes {
            // (the field by name)
            let f = cause_parts(c).1.map(|f| field_name(eng.values(), f));
            eprintln!("rerun: node {} {c:?} {}", n.raw(), f.unwrap_or_default());
        }
    }
    for (_, c) in &r.rerun_causes {
        *causes.entry(cause_parts(c).0).or_default() += 1;
    }
    eprintln!(
        "finishers: {} created with a prediction, {} without",
        crate::pages::FIN_PREDICTED.load(std::sync::atomic::Ordering::Relaxed),
        crate::pages::FIN_UNPREDICTED.load(std::sync::atomic::Ordering::Relaxed),
    );
    eprintln!("{}", crate::pages::Feedback::report());
    eprintln!(
        "lines: {} runs' reads of the lines before them taken back",
        crate::control::LINES_TAKEN.load(std::sync::atomic::Ordering::Relaxed)
    );
    eprintln!(
        "stopped: {} runs stopped at a check on a read that moved while they ran",
        r.stopped_stale
    );
    let mut longest: Vec<(phitex_defuse::NodeId, std::time::Duration)> = r.run_times.clone();
    longest.sort_by_key(|x| std::cmp::Reverse(x.1));
    eprintln!(
        "round rerun causes: {} nodes, {causes:?}, realised cp {} nodes {:?}, longest runs {:?}",
        r.rerun_causes.len(),
        r.realised_critical_path,
        r.realised_critical_time,
        longest
            .iter()
            .take(5)
            .map(|&(n, t)| (n.raw(), t))
            .collect::<Vec<_>>()
    );
    eprintln!(
        "round: {t:?}, {} nodes run, {} runs, {} first runs, {} commits, {} edits, by op {:?}",
        r.nodes_run, r.runs, r.first_runs, r.commits, r.edits, r.runs_by_op
    );
    eprintln!(
        "round predictions: {} confirmed, {} refuted; {} relations resolved, {} shaped; {} refuted nodes",
        r.predictions_confirmed,
        r.predictions_refuted,
        r.relative_resolved,
        r.shaped,
        r.refuted_nodes
    );
}

/// What one build or edit ran, over its evaluations: its runs, by
/// operation, and the nodes its placements made.
#[derive(Clone, Debug, Default)]
pub struct RunReport {
    pub runs: u64,
    pub runs_by_op: Vec<(&'static str, u64)>,
    pub placed_by_op: Vec<(&'static str, u64)>,
    /// Placements relocated instead of remade over the evaluations
    /// (`phitex_defuse::Report::placements_moved`,
    /// docs/spec-continuations.md §2.3), and by the relocated node's
    /// operation.
    pub placements_moved: u64,
    pub placements_moved_by_op: Vec<(&'static str, u64)>,
    /// Runs that left every output of their node's run before as it was
    /// (`phitex_defuse::Report::runs_wasted`), and by operation.
    pub runs_wasted: u64,
    pub wasted_by_op: Vec<(&'static str, u64)>,
}

impl RunReport {
    /// The nodes of operation `op` its placements made.
    #[must_use]
    pub fn placements_made(&self, op: &str) -> usize {
        self.placed_by_op
            .iter()
            .find(|x| x.0 == op)
            .map_or(0, |x| usize::try_from(x.1).unwrap_or(usize::MAX))
    }

    /// The nodes of operation `op` relocated.
    #[must_use]
    pub fn placements_moved_of(&self, op: &str) -> usize {
        self.placements_moved_by_op
            .iter()
            .find(|x| x.0 == op)
            .map_or(0, |x| usize::try_from(x.1).unwrap_or(usize::MAX))
    }

    /// The wasted runs of operation `op`.
    #[must_use]
    pub fn runs_wasted_of(&self, op: &str) -> usize {
        self.wasted_by_op
            .iter()
            .find(|x| x.0 == op)
            .map_or(0, |x| usize::try_from(x.1).unwrap_or(usize::MAX))
    }

    /// The runs of operation `op`.
    #[must_use]
    pub fn runs_of(&self, op: &str) -> usize {
        self.runs_by_op
            .iter()
            .find(|x| x.0 == op)
            .map_or(0, |x| usize::try_from(x.1).unwrap_or(usize::MAX))
    }
}

impl Stats {
    /// The nodes of operation `op` the placements made over the build.
    #[must_use]
    pub fn placements_of(&self, op: &str) -> usize {
        self.placed_by_op
            .iter()
            .find(|x| x.0 == op)
            .map_or(0, |x| usize::try_from(x.1).unwrap_or(usize::MAX))
    }

    /// The profile units the page loop (`op`, "pages") folded over all
    /// its runs.
    #[must_use]
    pub fn units_folded(&self, op: &str) -> u64 {
        if op == "pages" { self.units_folded } else { 0 }
    }

    /// The readers of operation `op` re-asked through field `name`, or a
    /// field of its family (`name:…`), over the build.
    #[must_use]
    pub fn refuted_by_op(&self, op: &str, name: &str) -> usize {
        self.refuted_by_op_field
            .iter()
            .filter(|e| {
                e.0 == op
                    && (e.1 == name || e.1.strip_prefix(name).is_some_and(|r| r.starts_with(':')))
            })
            .map(|e| usize::try_from(e.2).unwrap_or(usize::MAX))
            .sum()
    }

    /// The predictions of field `name` refuted at their node's commit,
    /// over the build.
    #[must_use]
    pub fn predictions_refuted_by(&self, name: &str) -> u64 {
        self.predictions_refuted_by_field
            .iter()
            .filter(|e| e.0 == name)
            .map(|e| e.1)
            .sum()
    }

    /// The readers re-asked through field `name`, or a field of its
    /// family (`name:…`, a field in parts), over the build.
    #[must_use]
    pub fn refuted_by(&self, name: &str) -> usize {
        self.refuted_by_field
            .iter()
            .filter(|e| e.0 == name || e.0.strip_prefix(name).is_some_and(|r| r.starts_with(':')))
            .map(|e| usize::try_from(e.1).unwrap_or(usize::MAX))
            .sum()
    }

    /// One evaluation's wall time on `threads` threads, and the
    /// operations' counters since the last ([`crate::exec::take_counters`]).
    fn add_exec(
        &mut self,
        threads: usize,
        wall: std::time::Duration,
        by_kind: &[(&'static str, std::time::Duration, u64)],
        busy: std::time::Duration,
        peak: usize,
    ) {
        self.wall += wall;
        self.threads = threads;
        self.busy += busy;
        for &(k, d, n) in by_kind {
            match self.op_by_kind.iter_mut().find(|x| x.0 == k) {
                Some(x) => {
                    x.1 += d;
                    x.2 += n;
                }
                None => self.op_by_kind.push((k, d, n)),
            }
        }
        self.peak_running = self.peak_running.max(peak);
        if phitex_defuse::obs::enabled() {
            for &(name, n) in &phitex_defuse::obs::snapshot().counters {
                match name {
                    "dead_result" => self.dead_result = n,
                    "state_result" => self.state_result = n,
                    "tail" => self.tail = n,
                    "use_record" => self.use_record = n,
                    "slice_abort" => self.slice_abort = n,
                    _ => {}
                }
            }
        }
    }

    /// The hint counters of `unit` (the live nodes' accumulators), and
    /// the engine's undeclared-definition errors so far.
    fn add_hints(&mut self, eng: &Engine, unit: UnitId, errors: &[String]) {
        let v = eng.values();
        let get = |name: &str| -> u64 {
            eng.acc_value(unit, v.field(name))
                .and_then(|x| v.as_int(x))
                .and_then(|x| u64::try_from(x).ok())
                .unwrap_or(0)
        };
        let c = crate::hints::COUNTERS;
        self.nodes_bounded = get(c[0]);
        self.nodes_any = get(c[1]);
        self.regime_violations = get(c[2]);
        self.hints_demoted = get(c[3]);
        self.nodes_token_frames = get(c[4]);
        self.nodes_text_frames = get(c[5]);
        self.nodes_paragraphs = get(c[6]);
        self.paragraphs_taken = get(c[7]);
        self.scope_both_levels = get(c[8]);
        self.undeclared_definitions = u64::try_from(
            errors
                .iter()
                .filter(|e| e.contains("UndeclaredDefinition"))
                .count(),
        )
        .unwrap_or(u64::MAX);
    }

    fn add_refuted(&mut self, eng: &Engine, r: &Report) {
        let v = eng.values();
        for (n, c) in &r.rerun_causes {
            let Some(f) = cause_parts(c).1 else { continue };
            let Some(op) = eng.node_info(*n).map(|i| i.op) else {
                continue;
            };
            let name = field_name(v, f);
            match self
                .refuted_by_op_field
                .iter_mut()
                .find(|e| e.0 == op && e.1 == name)
            {
                Some(e) => e.2 += 1,
                None => self.refuted_by_op_field.push((op, name, 1)),
            }
        }
        for &(f, n) in &r.refuted_by_field {
            let name = field_name(v, f);
            match self.refuted_by_field.iter_mut().find(|e| e.0 == name) {
                Some(e) => e.1 += n,
                None => self.refuted_by_field.push((name, n)),
            }
        }
        self.refuted_by_field
            .sort_by_key(|e| std::cmp::Reverse(e.1));
        for &(f, n) in &r.predictions_refuted_by_field {
            let name = field_name(v, f);
            match self
                .predictions_refuted_by_field
                .iter_mut()
                .find(|e| e.0 == name)
            {
                Some(e) => e.1 += n,
                None => self.predictions_refuted_by_field.push((name, n)),
            }
        }
        self.predictions_refuted_by_field
            .sort_by_key(|e| std::cmp::Reverse(e.1));
    }

    fn add_reruns(&mut self, eng: &Engine, r: &Report) {
        let v = eng.values();
        for (n, c) in &r.rerun_causes {
            let op = eng.node_info(*n).map_or("?", |i| i.op);
            let (kind, f) = cause_parts(c);
            let mut why = match c {
                // (whose output: a picture child's, a finisher's, ...)
                phitex_defuse::Cause::Output { of } => {
                    format!("{kind} {}", eng.node_info(*of).map_or("?", |i| i.op))
                }
                _ => f.map_or_else(
                    || kind.to_owned(),
                    |f| format!("{kind} {}", field_name(v, f)),
                ),
            };
            if crate::exec::prof_flag!("PHITEX_RUN_LOG") {
                why = format!("{why} #r{}", self.rounds);
            }
            self.reruns.push((n.raw(), op, why));
        }
        self.stood.extend(r.stood.iter().map(|n| n.raw()));
        self.ticks += r.ticks;
        if crate::exec::prof_flag!("PHITEX_RUN_LOG") {
            let log = std::mem::take(&mut *crate::ops::RUN_LOG.locked());
            let round = self.rounds;
            for (n, resumed, spec, how) in log {
                let op = eng
                    .node_info(phitex_defuse::NodeId::from_raw(n))
                    .map_or("?", |i| i.op);
                self.run_log.push((n, op, resumed, spec, how, round));
            }
        }
    }

    fn add(&mut self, r: &Report) {
        self.engine_busy += std::time::Duration::from_nanos(r.times.op_ns);
        self.engine_wasted += std::time::Duration::from_nanos(r.times.wasted_ns);
        self.collections += r.collections.len() as u64;
        self.rss_kb = rss_kb();
        self.piece_times.extend(
            r.run_times
                .iter()
                .map(|(n, t)| (n.raw(), u64::try_from(t.as_micros()).unwrap_or(u64::MAX))),
        );
        self.nodes_run += r.nodes_run;
        self.runs += r.runs;
        self.refuted_nodes += r.refuted_nodes;
        self.resumptions += r.resumed;
        self.waits += r.waits;
        self.parks += r.parks;
        self.rounds += 1;
        // (the passes the files read back took: one, and each rerun a
        // node took on them)
        self.loop_rounds = self.loop_rounds.max(u64::from(r.passes));
        self.pass_runs.clone_from(&r.pass_runs);
        self.version = r.version;
        self.absorbed.extend_from_slice(&r.absorbed);
        self.predictions_confirmed += r.predictions_confirmed;
        self.predictions_refuted += r.predictions_refuted;
        self.round_times.push(r.times);
        self.realised_critical_path = self.realised_critical_path.max(r.realised_critical_path);
        // (the chain of runs that waited on each other, in nodes)
        self.critical_path = Some(self.realised_critical_path as usize);
        if r.realised_critical_time >= self.realised_critical_time {
            self.realised_critical_time = r.realised_critical_time;
            let mut ts = r.run_times.clone();
            ts.sort_by_key(|x| std::cmp::Reverse(x.1));
            self.run_times = ts.iter().take(10).map(|&(n, t)| (n.raw(), t)).collect();
        }
        self.page_steps += Report::by_op(&r.runs_by_op, "finish");
        self.placements_moved += r.placements_moved;
        self.last.placements_moved += r.placements_moved;
        self.runs_wasted += r.runs_wasted;
        self.last.runs_wasted += r.runs_wasted;
        let merge = |into: &mut Vec<(&'static str, u64)>, from: &[(&'static str, u64)]| {
            for &(k, n) in from {
                match into.iter_mut().find(|x| x.0 == k) {
                    Some(x) => x.1 += n,
                    None => into.push((k, n)),
                }
            }
        };
        merge(&mut self.placements_moved_by_op, &r.placements_moved_by_op);
        merge(
            &mut self.last.placements_moved_by_op,
            &r.placements_moved_by_op,
        );
        merge(&mut self.wasted_by_op, &r.wasted_by_op);
        merge(&mut self.last.wasted_by_op, &r.wasted_by_op);
        for &(k, n) in &r.placed_by_op {
            match self.placed_by_op.iter_mut().find(|x| x.0 == k) {
                Some(x) => x.1 += n,
                None => self.placed_by_op.push((k, n)),
            }
            match self.last.placed_by_op.iter_mut().find(|x| x.0 == k) {
                Some(x) => x.1 += n,
                None => self.last.placed_by_op.push((k, n)),
            }
        }
        self.last.runs += r.runs;
        for &(k, n) in &r.runs_by_op {
            match self.last.runs_by_op.iter_mut().find(|x| x.0 == k) {
                Some(x) => x.1 += n,
                None => self.last.runs_by_op.push((k, n)),
            }
        }
        for &(k, n) in &r.runs_by_op {
            match self.runs_by_op.iter_mut().find(|x| x.0 == k) {
                Some(x) => x.1 += n,
                None => self.runs_by_op.push((k, n)),
            }
        }
    }
}

/// An engine with the operations registered.
struct Graph {
    /// (shared with the thread that makes the loads' values meanwhile,
    /// [`crate::pkgrec::LoadHints::warm`])
    eng: Arc<Engine>,
    /// The values the job's environment sets at the start of the
    /// document ([`job_env`]), for `PHITEX_RECORD_CHECK`
    /// ([`crate::run::record_check`]).
    start_env: FxHashMap<Field, ValueId>,
    /// The evaluation errors met (the engine's), as messages.
    eval_errors: Vec<String>,
    /// The warnings an evaluation ended with (the page layout not
    /// settled at `Limits::settle_passes`), as messages.
    eval_warnings: Vec<String>,
    /// The files read back, or those `\write18`'s commands made, still
    /// changing after [`LATEXMK_MAX_REPEAT`] runs: the build fails, as
    /// latexmk's does, its output the last run's ([`Build::no_fixpoint`]).
    no_fixpoint: Vec<String>,
    /// [`Options::tool_finder`].
    tool_finder: Option<ToolFinder>,
    /// The files `\write18`'s commands made, as the last evaluation
    /// left them (`crate::shell`): name, text (TeX's characters), `None`
    /// for a name removed. With `fixpoint` (latexmk's runs), what the
    /// next evaluation starts from, as `pdflatex`'s next run starts from
    /// the directory; without (one run from nothing), what the run made,
    /// read by no evaluation: every read of a name before its command, in
    /// TeX's order, finds none, as TeX's first run does.
    shell_store: std::collections::BTreeMap<String, Option<String>>,
    /// [`Options::shell_passes`].
    shell_cap: usize,
    ops: Ops,
    mark: OpId,
    dvi: OpId,
    /// The link (`crate::ops::Link`), pushed before the end node.
    link: OpId,
    /// The environment and the absent fields as last pushed to the
    /// engine (sorted), and the engine calls the pushes made
    /// ([`Graph::push_env`], spec-final §4.5).
    env_pushed: Vec<(Field, ValueId)>,
    absent_pushed: Vec<Field>,
    /// The comments `env_pushed` holds, by id ([`Marks::ids`]): a change
    /// of the comments alone pushed as theirs ([`Graph::push_marks`]).
    marks_pushed: FxHashMap<u64, Arc<str>>,
    /// A format's text's chunks as [`Graph::push_text`] pushed them
    /// (the build keeps them, [`Build::ini`]).
    ini: crate::chunks::Chunks,
    /// The PDF line (`crate::pdfout::XPAGES`) the last evaluation's
    /// pruning kept the commands and pages of.
    xpages_pruned: Mutex<Option<ValueId>>,
    /// The unit whose last evaluation's leavings are still there
    /// ([`Graph::tidy`]), and whether an evaluation leaves them to be
    /// dropped later (the clean build's).
    untidy: Mutex<Option<UnitId>>,
    tidy_later: bool,
    pub(crate) env_calls: u64,
    /// The job's bindings (the format's state, the job's names and
    /// dates: [`job_env`]), pushed with the environment.
    job: Vec<(Field, ValueId)>,
    files_op: OpId,
    /// The files supplied so far, with the hash of what the finder gave.
    files: Vec<(Field, ValueId)>,
    reads: Vec<(String, u64)>,
    /// The finder's answers since the last evaluation began.
    queries: Vec<(String, bool)>,
    /// The finder's answers to the files staged since the last evaluation
    /// ([`Build::stage_file`]): the next one's first [`Graph::queries`].
    /// Dropped with the others when it began, a name staged was never
    /// among [`Build::reads`]: a file found first by a Rebuild's staging
    /// stayed "not found" in the session's inputs, and its removal was no
    /// change (a deleted `\\input` file kept on the page).
    staged_queries: Vec<(String, bool)>,
    /// The names a tool's search was asked for (`tfile:` fields: a
    /// `.bib`, a `.bst`, an `.ist`), and whether found: a watch rebuilds
    /// when one of them changes ([`Build::tool_reads`]).
    tool_reads: Vec<(String, bool)>,
    /// The files the finder does not have.
    absent: Vec<Field>,
    /// The files the job writes and reads back: loop-back fields
    /// (`fixpoint`), or absent before the job writes them.
    written: Vec<String>,
    /// The files the job writes whose text the client gave as the build
    /// began ([`Options::written_init`]): their loop-backs are declared by
    /// the run that reads them back first (`crate::run::Run::seed_written`).
    seeds: Vec<(String, String)>,
    /// What the tools made in the build the client's [`Options::made_init`]
    /// came from: round one's guesses of their outputs.
    made_seeds: Vec<u8>,
    /// The files the last evaluation's runs opened for writing: their
    /// nodes are placed from the streams (`ops::Files`), so `loopfiles`
    /// lists only the files written before and not opened now.
    opened_last: Vec<String>,
    /// The executor's threads ([`Options::threads`]).
    threads: usize,
    /// The comments of the document's canonical text
    /// ([`canonical_text`]): `doc:mark:<id>` in the environment, read by a
    /// run that reads a comment's mark as text (`Run::splice_mark`).
    marks: Marks,
    /// The names of the files opened for writing ([`Graph::opened`]), by
    /// the `streams` value they were read from.
    opened_memo: std::sync::Mutex<Option<(Option<ValueId>, Vec<String>)>>,
    /// The guessed key sets of the read-back files that only define, the
    /// environment's `wkeys:<name>` until their files' nodes define them.
    wkeys_guess: Vec<(String, Vec<String>)>,
    /// What the executor runs now, for readers on other threads.
    watch: crate::exec::Watch,
    /// The files the environment provider found or missed during runs
    /// (name, field, value, hash), merged into `files`/`absent`/`reads`
    /// before the environment is set again (`Graph::provide`).
    provided: Arc<std::sync::Mutex<Vec<Provided>>>,
    /// The package loads' records and hints (`crate::pkgrec`), once the
    /// build has set them.
    loads: Option<Arc<crate::pkgrec::LoadHints>>,
    /// The format's bindings as the environment's base ([`job_env`]):
    /// asked before the files ([`Graph::provide`]).
    env_base: Option<EnvBase>,
}

/// The format's bindings by field, each made when first asked.
type EnvBase = Arc<dyn Fn(&phitex_defuse::Values, Field) -> Option<ValueId> + Send + Sync>;

/// A file the environment provider answered: name, field, the value
/// (`None`: absent), and the finder's hash.
type Provided = (String, Field, Option<ValueId>, u64);

/// A document file a document's `\input` reads, cut as the document's
/// text is: its slices, by the same analysis and keys ([`cut_text`]),
/// are the pieces each run reaching the file places, their texts their
/// arguments ([`doc_file_pieces`], [`node_args`]); an edit of the file
/// edits those pieces as an edit of the document edits its nodes
/// ([`apply_slices`], [`Build::stage_file`]). The runs read
/// `dfile:<name>` = `[path, 1]` ([`cut_doc_file`]), never its text, so
/// an edit inside it runs its pieces it changed, not their reader.
pub(crate) struct DocFile {
    path: String,
    text: String,
    incr: Incr,
    /// Its slices and their keys.
    slices: Vec<(u64, DocNode)>,
    /// The nodes whose runs placed its pieces ([`doc_file_pieces`]).
    readers: Vec<NodeId>,
    /// The pieces an edit kept where its text moved, by node: their
    /// arguments' frames and how far the text moved since they were
    /// made (a kept piece keeps its text and the places in it, as a
    /// document's node does, [`apply_slices`]).
    shifts: FxHashMap<u64, (ValueId, i64)>,
    /// Each reader's pieces as the last edit left them, in order.
    placed: FxHashMap<u64, Vec<NodeId>>,
    /// Each slice's arguments as its pieces hold them: a slice an edit
    /// kept where its text moved keeps the arguments it was made with
    /// ([`DocFile::shifts`]), so a reader running again places the piece
    /// it placed, not one moved; none: made from the text.
    args: Vec<Option<Vec<ValueId>>>,
    /// The lines before each slice's text, by the value of its frames
    /// ([`crate::run::lines_owner`]), as given to its runs
    /// (`dline:<frames>`, [`doc_file_line`]). Empty until a reader reaches
    /// the file; two slices with the same frames (a kept one's stale place
    /// a new one's now) have none: their runs fold the lines.
    dlines: FxHashMap<u64, i64>,
}

impl DocFile {
    /// Every value it holds, for a collection ([`crate::collect`]).
    pub(crate) fn roots(&self, keep: &mut dyn FnMut(ValueId)) {
        self.shifts.values().for_each(|&(x, _)| keep(x));
        self.args.iter().flatten().flatten().for_each(|&x| keep(x));
    }

    /// Each slice's arguments made, and the lines before each text now
    /// ([`DocFile::dlines`]).
    fn lines_now(
        &mut self,
        v: &Values,
        loads: Option<&crate::pkgrec::LoadHints>,
    ) -> Vec<(u64, i64)> {
        let name = v.str(&self.path);
        let starts = line_starts(&self.text);
        let len = self.text.len();
        self.args.resize(self.slices.len(), None);
        let mut now: FxHashMap<u64, Option<i64>> = FxHashMap::default();
        for ((_, n), a) in self.slices.iter().zip(self.args.iter_mut()) {
            let a = a.get_or_insert_with(|| {
                node_args(v, &self.text, Some(&self.incr), n, loads, Some(name))
            });
            let s = n.start();
            now.entry(crate::run::frames_owner(v, a[0]))
                .and_modify(|k| *k = None)
                .or_insert(Some(lines_before(&starts, len, s)));
        }
        now.into_iter()
            .filter_map(|(n, k)| k.map(|k| (n, k)))
            .collect()
    }
}

/// The lines given for the text of a piece of a cut file
/// ([`DocFile::dlines`]).
fn doc_file_line(docs: &DocFiles, n: u64) -> Option<i64> {
    // (observe, `PHITEX_DLINE_ENV`: each answer, by file)
    if crate::exec::obs_flag!("PHITEX_DLINE_ENV") {
        for d in docs.locked().values() {
            let d = d.locked();
            if let Some(k) = d.dlines.get(&n) {
                eprintln!(
                    "dline-env: {n} in {} = {k} (of {} pieces)",
                    d.path,
                    d.dlines.len()
                );
            }
        }
    }
    docs.locked()
        .values()
        .find_map(|d| d.locked().dlines.get(&n).copied())
}

/// The lines before the pieces runs cut of the rest of a file they read
/// the first lines of themselves ([`rest_lines`]), by the value of their
/// frames, given as `dline:<frames>` as a cut file's pieces' are
/// ([`DocFile::dlines`]): those lines, read by the run with numbers of
/// their own, are in no fold of the lines the nodes before a piece began.
/// (Keyed by the frames' value, kept alive by a collection, `crate::collect`.)
pub(crate) type RestLines = Arc<std::sync::Mutex<FxHashMap<ValueId, i64>>>;

/// The lines before the piece whose frames' value is `n`, where a run
/// cut it of a file's rest ([`RestLines`]).
fn rest_line(v: &Values, rest: &RestLines, n: u64) -> Option<i64> {
    rest.locked()
        .iter()
        .find_map(|(f, &k)| (crate::run::frames_owner(v, *f) == n).then_some(k))
}

/// [`RestLines`] for the pieces `(frames, byte)` cut of the rest of
/// `text`: the lines of the text before each.
pub(crate) fn rest_lines(rest: &RestLines, text: &str, pieces: &[(ValueId, usize)]) {
    let starts = line_starts(text);
    let mut m = rest.locked();
    for &(n, s) in pieces {
        let k = *m
            .entry(n)
            .or_insert_with(|| lines_before(&starts, text.len(), s));
        if crate::exec::obs_flag!("PHITEX_DLINE_ENV") {
            eprintln!("rest-lines: {} at byte {s} = {k}", n.raw());
        }
    }
}

/// The build's cut document files, by name ([`DocFile`]).
pub(crate) type DocFiles = Arc<std::sync::Mutex<FxHashMap<String, Arc<std::sync::Mutex<DocFile>>>>>;

/// Each document file cut so far ([`DocFile`]): its path and its text,
/// each file's lock held only while its text is copied (a page streamed
/// is matched against them, [`crate::origins::StreamedOrigins`], while
/// the evaluation cuts more).
pub(crate) fn doc_file_texts(docs: &DocFiles) -> Vec<(String, Arc<str>)> {
    let files: Vec<Arc<std::sync::Mutex<DocFile>>> = docs.locked().values().cloned().collect();
    files
        .iter()
        .map(|d| {
            let d = d.locked();
            (d.path.clone(), Arc::from(d.text.as_str()))
        })
        .collect()
}

/// The provider's answers for cut files in an evaluation, by name: each
/// file cut once.
type DocCuts = std::sync::Mutex<FxHashMap<String, Arc<OnceLock<Option<ValueId>>>>>;

/// Whether a clean build's text is run ahead of its pieces ([`Graph::guide`]),
/// on `threads`: with others to work on what it says, and not where the
/// pieces are given an earlier build's states (`started`), which say it at once.
/// Only with `PHITEX_GUIDE=1`: floats2col's float macros rest on its routine,
/// which the guide leaves out, and its routines ran more than 1.1 times a page in
/// 1 build of 12 (docs/note-first-build.md). By default it would be on but in
/// WebAssembly, where its state beside the text's is memory a build may not have.
fn guided(threads: usize, started: bool) -> bool {
    let on = crate::exec::env_flag!("PHITEX_GUIDE");
    on && threads > 1 && !started
}

/// Document file `name` (at `path`, its `bytes`) cut ([`DocFile`]):
/// `dfile:<name>`'s value, `[path, 1]`; a file that is not a document's
/// text (`inputs::document_file`) is not cut, `[path, 0]`, its readers
/// read its text.
fn cut_doc_file(
    v: &Values,
    reg: &crate::hints::Registry,
    defs: &Defs,
    docs: &DocFiles,
    name: &str,
    path: &str,
    bytes: &[u8],
) -> ValueId {
    let text = latin1(bytes);
    let pv = v.str(path);
    if !crate::inputs::document_file(path, &text) {
        docs.locked().remove(name);
        return v.list(vec![pv, v.int(0)]);
    }
    let mut incr = Incr::new(defs.clone());
    let slices = cut_text(reg, v, &text, None, Some(&mut incr), Some(pv));
    let df = DocFile {
        path: path.to_owned(),
        text,
        incr,
        slices,
        readers: Vec::new(),
        shifts: FxHashMap::default(),
        placed: FxHashMap::default(),
        args: Vec::new(),
        dlines: FxHashMap::default(),
    };
    docs.locked()
        .insert(name.to_owned(), Arc::new(std::sync::Mutex::new(df)));
    v.list(vec![pv, v.int(1)])
}

/// The pieces of cut document file `key` a run reaching it places
/// (`Run::doc_file_regions`): its slices with the arguments the
/// document's nodes get ([`node_args`]); the run's node `node` is kept
/// among the file's readers, whose pieces an edit of the file edits
/// ([`Build::stage_file`]).
pub(crate) fn doc_file_pieces(
    v: &Values,
    docs: &DocFiles,
    key: &str,
    node: NodeId,
    loads: Option<&crate::pkgrec::LoadHints>,
) -> Vec<Vec<ValueId>> {
    let Some(df) = docs.locked().get(key).cloned() else {
        return Vec::new();
    };
    let mut df = df.locked();
    if !df.readers.contains(&node) {
        df.readers.push(node);
    }
    let df = &mut *df;
    // (the lines given as the file is first reached; an edit moves them,
    // [`Build::stage_doc_file`])
    let now = df.lines_now(v, loads);
    if df.dlines.is_empty() {
        df.dlines = now.into_iter().collect();
    }
    df.args.iter().flatten().cloned().collect()
}

/// The arguments of slices `new` an edit made of `old` (`args` theirs,
/// [`DocFile::args`]): those of the ends the two share kept, the others
/// none (made from the text).
fn kept_args(
    old: &[(u64, DocNode)],
    new: &[(u64, DocNode)],
    args: &[Option<Vec<ValueId>>],
) -> Vec<Option<Vec<ValueId>>> {
    let mut a = 0;
    while a < old.len() && a < new.len() && old[a].0 == new[a].0 {
        a += 1;
    }
    let mut b = 0;
    while b < old.len() - a
        && b < new.len() - a
        && old[old.len() - 1 - b].0 == new[new.len() - 1 - b].0
    {
        b += 1;
    }
    (0..new.len())
        .map(|i| {
            let oi = if i < a {
                Some(i)
            } else if i >= new.len() - b {
                Some(i + old.len() - new.len())
            } else {
                None
            };
            oi.and_then(|oi| args.get(oi).cloned().flatten())
        })
        .collect()
}

/// The pieces of the cut file named `name` (its path, a string value)
/// that node `r` placed, in order ([`doc_file_pieces`]).
fn pieces_of(eng: &Engine, r: NodeId, name: ValueId) -> Vec<NodeId> {
    let v = eng.values();
    eng.children(r)
        .into_iter()
        .filter(|&k| {
            eng.node_info(k).is_some_and(|i| {
                i.args.len() == 3
                    && i.args.first().is_some_and(|&fs| {
                        list_of(v, fs).first().is_some_and(|&f| {
                            let xs = list_of(v, f);
                            xs.first().is_some_and(|&t| str_of(v, t) == "s")
                                && xs.get(5) == Some(&name)
                        })
                    })
            })
        })
        .collect()
}

/// Whether `kids` are still node `r`'s placements, in order and one
/// after another ([`DocFile::placed`]).
fn placed_still(eng: &Engine, r: NodeId, kids: &[NodeId]) -> bool {
    let ch = eng.children(r);
    ch.iter()
        .position(|&k| k == kids[0])
        .is_some_and(|p| ch.get(p..p + kids.len()) == Some(kids))
}

/// How far an edit of its file moved the text of node `n` or of the
/// piece it is under ([`DocFile::shifts`]): 0 where none did.
fn piece_shift(eng: &Engine, shifts: &FxHashMap<u64, (ValueId, i64)>, n: NodeId) -> i64 {
    if shifts.is_empty() {
        return 0;
    }
    let mut n = n;
    loop {
        let Some(i) = eng.node_info(n) else { return 0 };
        if let Some(&(fs, d)) = shifts.get(&n.raw())
            && i.args.first() == Some(&fs)
        {
            return d;
        }
        match i.parent {
            Some(p) => n = p,
            None => return 0,
        }
    }
}

impl Graph {
    #[allow(clippy::too_many_lines)]
    fn new(
        time: Option<std::time::Duration>,
        threads: Option<usize>,
        stuck_after: Option<std::time::Duration>,
        memory_limit: Option<u64>,
    ) -> Graph {
        let eng = Engine::new();
        if crate::seeds::across() {
            eng.values().name_across();
        }
        // (`PHITEX_COLLECT_MB`: the value store collected when its payload
        // passes it, `phitex_defuse::Limits::collect_at_bytes`; default
        // 1024, 0 never: without a collection every rerun's values stay
        // for the session, an 18-page paper reached 40 GB resident in a
        // watch session)
        let collect_at_bytes =
            match crate::exec::env_str!("PHITEX_COLLECT_MB").and_then(|x| x.parse::<u64>().ok()) {
                Some(0) => None,
                Some(mb) => Some(mb << 20),
                // (a wasm core's whole memory is 4 GiB: a quarter of it in
                // dead values before the first collection is too much)
                None if cfg!(target_family = "wasm") => Some(256u64 << 20),
                None => Some(1u64 << 30),
            };
        // (`PHITEX_RUNS_PER_NODE`: a node run more often in one evaluation
        // ends it with `EvalError::RunawayNode`, naming the node: a run
        // that never settles found, not waited for)
        let runs_per_node = crate::exec::env_str!("PHITEX_RUNS_PER_NODE")
            .and_then(|x| x.parse::<u32>().ok())
            .unwrap_or(phitex_defuse::Limits::default().runs_per_node);
        // (a build that stops making progress ends stuck, reported, never
        // waited on: 300 s without a new line read by a run (an edit's
        // bound set from the cold build's time by the front end), or the
        // workers idle a sixth of it with work left; `PHITEX_STUCK_SECS`,
        // 0 never. A run past half the machine's memory, or three
        // quarters of its cgroup's limit, is stuck too; `PHITEX_STUCK_MB`)
        let stall = match (
            stuck_after,
            crate::exec::env_str!("PHITEX_STUCK_SECS").and_then(|x| x.parse::<u64>().ok()),
        ) {
            (Some(d), _) => Some(d),
            (None, Some(0)) => None,
            (None, Some(s)) => Some(std::time::Duration::from_secs(s)),
            (None, None) => Some(std::time::Duration::from_secs(300)),
        };
        let memory_bytes = match (
            memory_limit,
            crate::exec::env_str!("PHITEX_STUCK_MB").and_then(|x| x.parse::<u64>().ok()),
        ) {
            (Some(b), _) => Some(b),
            (None, Some(0)) => None,
            (None, Some(mb)) => Some(mb << 20),
            (None, None) => half_of_memory(),
        };
        eng.set_limits(phitex_defuse::Limits {
            time,
            collect_at_bytes,
            runs_per_node,
            stall,
            memory_bytes,
            // (latexmk's runs: the first pass and four more)
            final_reruns: LATEXMK_MAX_REPEAT - 1,
            ..phitex_defuse::Limits::default()
        });
        let shared: Shared = Arc::new(OnceLock::new());
        let exec = eng.register(Arc::new(Exec(shared.clone())));
        let put = eng.register(Arc::new(Put(shared.clone())));
        let pages = eng.register(Arc::new(crate::pages::Pages(shared.clone())));
        let kick = eng.register(Arc::new(crate::pages::Kick(shared.clone())));
        let finish = eng.register(Arc::new(crate::pages::Finish(shared.clone())));
        let resume = eng.register(Arc::new(crate::pages::Resume(shared.clone())));
        let brk = eng.register(Arc::new(crate::parbreak::Break(shared.clone())));
        let dvi = eng.register(Arc::new(Dvi(shared.clone())));
        let link = eng.register(Arc::new(crate::ops::Link(shared.clone())));
        let mark = eng.register(Arc::new(Mark));
        let files_op = eng.register(Arc::new(Files(shared.clone())));
        let tool = eng.register(Arc::new(crate::tools::ToolRun(shared.clone())));
        let toolnode = eng.register(Arc::new(crate::tools::ToolNode(shared.clone())));
        let origins_on: Arc<std::sync::atomic::AtomicBool> = Arc::default();
        let stream_on: Arc<std::sync::atomic::AtomicBool> = Arc::default();
        let stream_objs: Arc<std::sync::Mutex<crate::pdfout::StreamObjs>> = Arc::default();
        let watch: Arc<std::sync::RwLock<Option<crate::exec::Watch>>> = Arc::default();
        let docs: DocFiles = Arc::default();
        let pdfpage = eng.register(Arc::new(crate::pdfout::PdfPage {
            origins: origins_on.clone(),
            stream: stream_on.clone(),
            watch: watch.clone(),
            objs: stream_objs.clone(),
            docs: docs.clone(),
        }));
        let xe: Arc<std::sync::OnceLock<crate::xetex::XeTeX>> = Arc::default();
        let xdvpage = eng.register(Arc::new(crate::xdvpdf::XdvPage {
            stream: stream_on.clone(),
            watch: watch.clone(),
            xe: xe.clone(),
            start: Arc::default(),
            origins: origins_on.clone(),
            docs: docs.clone(),
        }));
        let readback = eng.register(Arc::new(crate::ops::ReadBack(shared.clone())));
        let pic = eng.register(Arc::new(crate::pic::Pic(shared.clone())));
        let shell = eng.register(Arc::new(crate::shell::ShellChild(shared.clone())));
        let fields = Arc::new(crate::fields::Fields::new(eng.values()));
        let class_proj = eng.register_projection(Arc::new(crate::val::class_projection));
        let box_shape_proj = eng.register_projection(Arc::new(crate::val::box_shape_projection));
        let outer_proj = eng.register_projection(Arc::new(crate::val::outer_projection));
        // (an undefined name steps as a plain macro does: class 0, so its
        // first definition, a macro's, asks no stepping reader again)
        let step_proj = eng.register_projection_with_none(
            Arc::new(crate::val::step_projection),
            eng.values().int(0),
        );
        let defined_proj = eng.register_projection(Arc::new(crate::val::defined_projection));
        let mean_class_proj = eng.register_projection(Arc::new(crate::val::mean_class_projection));
        let tail_proj = eng.register_projection(Arc::new(crate::val::tail_projection));
        let forced_proj = eng.register_projection(Arc::new(crate::val::forced_projection));
        let num_proj = eng.register_projection(Arc::new(crate::val::num_projection));
        let clist_proj = eng.register_projection(Arc::new(crate::val::clist_projection));
        let append_proj = eng.register_projection(Arc::new(crate::val::append_projection));
        let set_proj = eng.register_projection(Arc::new(crate::val::set_projection));
        eng.set_append(Arc::new(crate::val::append_items));
        let skel_proj = eng.register_projection(Arc::new(crate::val::skeleton_projection));
        let ops = Ops {
            exec,
            put,
            pages,
            kick,
            finish,
            resume,
            brk,
            tool,
            toolnode,
            pdfpage,
            xdvpage,
            readback,
            pic,
            shell,
            tool_opts: Arc::default(),
            fields,
            defs: Arc::new(Mutex::new(crate::hints::no_defs().clone())),
            hints: Arc::default(),
            pkg_log: Arc::new(Mutex::new(Vec::new())),
            rec_ran: Arc::default(),
            pkg_loads: Arc::new(std::sync::RwLock::new(None)),
            docs,
            rest_lines: Arc::default(),
            syms: Arc::default(),
            out_ok: Arc::new(Mutex::new(None)),
            fin_defs: Arc::default(),
            fin_defs_start: Arc::default(),
            fin_class: Arc::default(),
            audit: Arc::default(),
            fin_predict: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            edit_stall_ms: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            calls: Arc::default(),
            origins: origins_on,
            stream: stream_on,
            stream_objs,
            units_folded: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            text_cuts: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            group_cuts: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            pic_inline: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            pic_hook: Arc::default(),
            cut_min: Arc::new(std::sync::atomic::AtomicU64::new(crate::cut::CUT_MIN)),
            spec_window: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            give_back_guesses: Arc::new([const { std::sync::atomic::AtomicU64::new(0) }; 2]),
            give_back_streak: Arc::default(),
            fatal_starts: Arc::default(),
            siblings_pulled: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            counters: Arc::default(),
            scope_learned: Arc::default(),
            watch,
            fmt_made: Arc::default(),
            held: Arc::default(),
            node_rec: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            one_build: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            pdf_cmds: Arc::default(),
            xe,
            tcx: Arc::default(),
            rel_keys: Arc::default(),
            class_proj,
            box_shape_proj,
            outer_proj,
            step_proj,
            defined_proj,
            mean_class_proj,
            tail_proj,
            forced_proj,
            num_proj,
            clist_proj,
            append_proj,
            set_proj,
            skel_proj,
        };
        let _ = shared.set(ops.clone());
        declare_fields(&eng);
        Graph {
            start_env: FxHashMap::default(),
            eng: Arc::new(eng),
            ops,
            mark,
            dvi,
            link,
            env_pushed: Vec::new(),
            absent_pushed: Vec::new(),
            marks_pushed: FxHashMap::default(),
            ini: crate::chunks::Chunks::default(),
            xpages_pruned: Mutex::default(),
            untidy: Mutex::default(),
            tidy_later: false,
            env_calls: 0,
            job: Vec::new(),
            files_op,
            files: Vec::new(),
            reads: Vec::new(),
            queries: Vec::new(),
            staged_queries: Vec::new(),
            tool_reads: Vec::new(),
            absent: Vec::new(),
            written: Vec::new(),
            seeds: Vec::new(),
            made_seeds: Vec::new(),
            threads: crate::exec::threads(threads),
            marks: Marks::default(),
            opened_memo: std::sync::Mutex::new(None),
            wkeys_guess: Vec::new(),
            opened_last: Vec::new(),
            watch: crate::exec::Watch::new(crate::exec::threads(threads), None),
            eval_errors: Vec::new(),
            eval_warnings: Vec::new(),
            no_fixpoint: Vec::new(),
            tool_finder: None,
            shell_store: std::collections::BTreeMap::new(),
            shell_cap: LATEXMK_MAX_REPEAT as usize - 1,
            provided: Arc::default(),
            loads: None,
            env_base: None,
        }
    }

    /// An evaluation error as a reader can act on it: the error, and
    /// each node it names with what it is.
    fn diagnose(&self, e: &phitex_defuse::EvalError, unit: UnitId) -> String {
        use phitex_defuse::EvalError as E;
        let _ = unit;
        let mut ids: Vec<NodeId> = Vec::new();
        match e {
            E::RunawayNode { node, .. } | E::OpPanicked { node, .. } => ids.push(*node),
            E::Stuck { node: Some(n), .. } => ids.push(*n),
            E::Unsettled { nodes, .. } => ids.extend(nodes.iter().copied()),
            E::TotalRuns { .. } | E::Deadline | E::Stuck { node: None, .. } => {}
        }
        // (the field and the nodes' texts first: a harness shows the
        // head of the message; the error's full form last)
        let mut out = format!("evaluation: {e}");
        let v = self.eng.values();
        // (a runaway node's last causes, their fields named)
        if let E::RunawayNode { node, .. } = e {
            let r = self.eng.debug_reads(*node);
            let _ = write!(
                out,
                "\n  its reads now: {}",
                r.lines().take(20).collect::<Vec<_>>().join("; ")
            );
        }
        for id in ids {
            let what = self.eng.node_info(id).map_or_else(
                || "gone".to_owned(),
                |i| {
                    let args: Vec<String> = i
                        .args
                        .iter()
                        .map(|&a| v.render(a).chars().take(200).collect())
                        .collect();
                    // (and the node's hint: what its text was taken to be)
                    let h = crate::hints::hint_of_args(&self.ops.hints, v, &i.args);
                    format!(
                        "{} {:?}, parent {:?}, hint {:?} ({}), args {}",
                        i.op,
                        i.state,
                        i.parent,
                        h.excerpt,
                        h.cause,
                        args.join(" ")
                    )
                },
            );
            let _ = write!(out, "\n  {id:?}: {what}");
        }
        let _ = write!(out, "\n  {e:?}");
        out
    }

    /// Supplies file `name` to the environment now, through the finder,
    /// unless it is supplied, absent or written already: a read of it
    /// then hits on the run's first attempt instead of stopping the run
    /// and costing a round (every file a previous build of this prelude
    /// or document read is supplied up front, [`Build::with`]).
    fn supply(&mut self, finder: &Finder, name: &str) {
        let f = self.eng.values().field(&format!("file:{name}"));
        if self.files.iter().any(|(g, _)| *g == f)
            || self.absent.contains(&f)
            || self.written.iter().any(|w| w == name)
        {
            return;
        }
        let found = finder(name);
        self.queries.push((name.to_owned(), found.is_some()));
        let v = self.eng.values();
        self.reads
            .push((name.to_owned(), file_hash(found.as_ref())));
        if let Some((path, bytes)) = found {
            let text = latin1(&bytes);
            let val = v.list(vec![v.str(&path), v.str(&text)]);
            self.files.push((f, val));
        } else {
            self.absent.push(f);
        }
    }

    /// Whether the provider's answer for field `name` is made of something
    /// besides the format and this code ([`Graph::provide`]): the files
    /// (`file:`, `dfile:`, `fsize:`, a tool's `tfile:`, a file's time
    /// [`FILE_DATE`]) and the lines a cut file's pieces are given
    /// (`dline:`). Every other answer (the
    /// format's bindings, a box register's default, a field the format
    /// does not bind) is the format's and the code's, keyed by them: a
    /// loaded graph asks again only these ([`Build::reask_environment`]).
    /// Every kind the provider answers is listed here.
    pub(crate) fn outside_answer(name: &str) -> bool {
        ["file:", "dfile:", "fsize:", "tfile:", "dline:", FILE_DATE]
            .iter()
            .any(|p| name.starts_with(p))
    }

    /// Installs the environment provider: a run reading a file the
    /// environment does not hold gets it from the finder in place, as
    /// [`Graph::supply`] would have supplied it, instead of stopping;
    /// a file the job writes is not answered (it is read back).
    #[allow(clippy::too_many_lines)]
    fn provide(&mut self, finder: &Finder) {
        let finder = Arc::clone(finder);
        let log = Arc::clone(&self.provided);
        let written = self.written.clone();
        let t0 = std::time::Instant::now();
        let count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let spent = Arc::new(std::sync::atomic::AtomicU64::new(0));
        // a file asked for again in the evaluation (by every page step,
        // say) is answered from here, not read and converted again; its
        // first asker reads it, concurrent askers wait for that answer
        let answered: std::sync::Mutex<
            FxHashMap<String, Arc<std::sync::OnceLock<Option<ValueId>>>>,
        > = std::sync::Mutex::new(FxHashMap::default());
        // (a document file cut, [`DocFile`]: cut once, `dfile:` answered
        // from the cut)
        let cut: DocCuts = std::sync::Mutex::new(FxHashMap::default());
        let cut_log = Arc::clone(&self.provided);
        let (reg, defs) = (Arc::clone(&self.ops.hints), Arc::clone(&self.ops.defs));
        let docs = Arc::clone(&self.ops.docs);
        let rest = Arc::clone(&self.ops.rest_lines);
        let finder_u = Arc::clone(&finder);
        let finder_t = Arc::clone(&finder);
        let tools = self.tool_finder.clone();
        let base = self.env_base.clone();
        self.eng.set_env_provider(Box::new(move |v, f| {
            if let Some(x) = base.as_ref().and_then(|b| b(v, f)) {
                return Some(Some(x));
            }
            let field = v.as_str(f.0)?;
            // (a box register no run has set is void at level 0, the value
            // a `\global` void assignment gives it, `Run::set_box_reg`:
            // read as unset, a reader whose last answer was that void
            // value saw its answer move when the run that made it went,
            // though TeX's box is the same. Grail, a figure deleted: tikz's
            // `\pgf@layerbox@background`, voided globally by each picture's
            // end, unset again before the next one, which ran again, five
            // pictures at 0.2-1.3 s each, mc 80606)
            if field
                .strip_prefix("box:")
                .or_else(|| field.strip_prefix("tbox:"))
                .is_some_and(|n| n.parse::<i64>().is_ok())
            {
                return Some(Some(v.list(vec![v.int(0), ValueId::UNIT])));
            }
            // (a cut file's size, `\pdffilesize`'s answer without its
            // text)
            if let Some(name) = field.strip_prefix("fsize:") {
                if written.iter().any(|w| w == name) {
                    return None;
                }
                let found = finder_u(name);
                let hash = file_hash(found.as_ref());
                let val = found.map(|(_, b)| v.int(i64::try_from(b.len()).unwrap_or(i64::MAX)));
                if let Ok(mut l) = cut_log.lock() {
                    l.push((name.to_owned(), f, val, hash));
                }
                return Some(val);
            }
            if let Some(name) = field.strip_prefix("dfile:") {
                if written.iter().any(|w| w == name) {
                    return None;
                }
                let cell = cut
                    .locked()
                    .entry(name.to_owned())
                    .or_default()
                    .clone();
                return Some(*cell.get_or_init(|| {
                    let found = finder_u(name);
                    let hash = file_hash(found.as_ref());
                    let defs = defs.locked().clone();
                    let val = found.map(|(path, bytes)| {
                        cut_doc_file(v, &reg, &defs, &docs, name, &path, &bytes)
                    });
                    if let Ok(mut l) = cut_log.lock() {
                        l.push((name.to_owned(), f, val, hash));
                    }
                    val
                }));
            }
            // (a file's time by its path, `\\pdffilemoddate`'s, [`FILE_DATE`]:
            // its modification time in seconds, none where no disk here has
            // it)
            if let Some(path) = field.strip_prefix(FILE_DATE) {
                return Some(file_date(path).map(|t| v.int(t)));
            }
            // (the lines before a piece of a cut file, [`DocFile::dlines`])
            if let Some(n) = field.strip_prefix("dline:") {
                let n = n.parse().ok()?;
                let k = doc_file_line(&docs, n).or_else(|| rest_line(v, &rest, n));
                return Some(k.map(|k| v.int(k)));
            }
            // (a tool's support file, `tfile:<search>:<name>`: the
            // client's lookup for tools, else its finder by name)
            if let Some(rest) = field.strip_prefix("tfile:") {
                let (code, name) = rest.split_once(':')?;
                let search = ToolSearch::of_code(code)?;
                let found = match &tools {
                    Some(t) => t(search, name),
                    None => finder_t(name),
                };
                let hash = file_hash(found.as_ref());
                let val = found.map(|(path, bytes)| {
                    let text = latin1(&bytes);
                    v.list(vec![v.str(&path), v.str(&text)])
                });
                if let Ok(mut l) = log.lock() {
                    l.push((field.clone(), f, val, hash));
                }
                return Some(val);
            }
            let name = field.strip_prefix("file:")?;
            if written.iter().any(|w| w == name) {
                return None;
            }
            let cell = answered
                .locked()
                .entry(name.to_owned())
                .or_default()
                .clone();
            let answer = || {
                let n = count.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                let t1 = std::time::Instant::now();
                let found = finder(name);
                let hash = file_hash(found.as_ref());
                let val = found.map(|(path, bytes)| {
                    let text = latin1(&bytes);
                    v.list(vec![v.str(&path), v.str(&text)])
                });
                if let Ok(mut l) = log.lock() {
                    l.push((name.to_owned(), f, val, hash));
                }
                let ns = u64::try_from(t1.elapsed().as_nanos()).unwrap_or(u64::MAX);
                let all = spent.fetch_add(ns, std::sync::atomic::Ordering::Relaxed) + ns;
                if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
                    #[allow(clippy::cast_precision_loss)]
                    let all = all as f64 / 1e9;
                    eprintln!(
                        "provider: at {:.1} s, {n} answers, {all:.3} s in the provider, last {name}",
                        t0.elapsed().as_secs_f64()
                    );
                }
                val
            };
            Some(*cell.get_or_init(answer))
        }));
    }

    /// Merges what the provider answered into the supplied files, so the
    /// next environment set is the whole environment.
    fn absorb_provided(&mut self) {
        let got = self
            .provided
            .lock()
            .map(|mut l| std::mem::take(&mut *l))
            .unwrap_or_default();
        for (name, f, val, hash) in got {
            if self.files.iter().any(|(g, _)| *g == f)
                || self.absent.contains(&f)
                || self.written.contains(&name)
            {
                continue;
            }
            // (a tool's support file: in the environment, not among the
            // names the finder is asked for again; a file read both cut
            // and whole, [`DocFile`], listed once)
            if let Some(t) = name.strip_prefix("tfile:").and_then(|r| r.split_once(':')) {
                if !self.tool_reads.iter().any(|(n, _)| n == t.1) {
                    self.tool_reads.push((t.1.to_owned(), val.is_some()));
                }
            } else if !self.reads.iter().any(|(n, _)| *n == name) {
                self.queries.push((name.clone(), val.is_some()));
                self.reads.push((name, hash));
            }
            match val {
                Some(x) => self.files.push((f, x)),
                None => self.absent.push(f),
            }
        }
    }

    /// Where the tools' searches found their files: each `tfile:` value's
    /// name asked for and path, as the client's lookup gave it.
    fn tool_paths(&self) -> Vec<(String, String)> {
        let v = self.eng.values();
        let mut out: Vec<(String, String)> = Vec::new();
        for &(g, x) in &self.files {
            let fname = field_name(v, g);
            if let Some((_, name)) = fname.strip_prefix("tfile:").and_then(|r| r.split_once(':'))
                && let [p, _] = list_of(v, x)[..]
            {
                let e = (name.to_owned(), str_of(v, p));
                if !out.contains(&e) {
                    out.push(e);
                }
            }
        }
        out
    }

    /// A file's whole text as the build holds it: its `file:` value (by
    /// its name or its path), else a cut file's ([`DocFile`]).
    fn file_text(&self, name: &str) -> Option<Arc<str>> {
        let v = self.eng.values();
        for &(g, x) in &self.files {
            let fname = field_name(v, g);
            let xs = list_of(v, x);
            if let Some(n) = fname.strip_prefix("file:")
                && let [p, t] = xs[..]
                && (n == name || str_of(v, p) == name)
            {
                return Some(str_of(v, t).into());
            }
        }
        let docs = self.ops.docs.locked();
        docs.iter()
            .find(|(n, d)| *n == name || d.locked().path == name)
            .map(|(_, d)| d.locked().text.as_str().into())
    }

    /// A cut file ([`DocFile`]) dropped: the file the job writes, read
    /// back. Its `dfile:` (and `fsize:`) absent, pushed as `file:<name>`
    /// is: the engine keeps what the provider answered, so a field only
    /// left out of the list kept the cut, and a run read it cut while its
    /// text, `file:<name>`, read absent (an `.aux` on disk in a compat
    /// build: `\@input` of it read empty lines for ever).
    fn drop_cut(&mut self, name: &str) {
        let v = self.eng.values();
        for g in [
            v.field(&format!("dfile:{name}")),
            v.field(&format!("fsize:{name}")),
        ] {
            self.files.retain(|&(h, _)| h != g);
            if !self.absent.contains(&g) {
                self.absent.push(g);
            }
        }
        self.ops.docs.locked().remove(name);
    }

    /// The names of the files the job opened for writing.
    fn opened(&self, unit: UnitId) -> Vec<String> {
        let v = self.eng.values();
        let f = v.field("streams");
        let streams = self.eng.acc_value(unit, f);
        let mut m = self.opened_memo.locked();
        if let Some((from, names)) = &*m
            && *from == streams
        {
            return names.clone();
        }
        let entries = streams.map(|s| v.seq_to_vec(s)).unwrap_or_default();
        let names: Vec<String> = stream_texts(v, &entries)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        *m = Some((streams, names.clone()));
        names
    }

    /// Round one's guesses for the loop-backs: the last build's values
    /// (`opts`); none without one.
    fn guesses(&mut self, opts: &Options) {
        if opts.fixpoint {
            self.seeds.clone_from(&opts.written_init);
            self.made_seeds.clone_from(&opts.made_init);
        }
        // (a file read back from its text needs no guess of its keys)
        self.wkeys_guess = opts
            .wkeys
            .iter()
            .filter(|(n, _)| !self.seeds.iter().any(|(m, _)| m == n))
            .cloned()
            .collect();
    }

    /// A file the job writes is read back as the job writes it
    /// (`fixpoint`: its fields, `crate::ops::Files`, read at their last
    /// definition), or absent; `file:<name>` is absent, so a run that
    /// read it from the finder before this runs again and reads them.
    fn written_file(&mut self, name: &str, fixpoint: bool, _finder: &Finder) {
        if self.written.iter().any(|w| w == name) {
            return;
        }
        let f = self.eng.values().field(&format!("file:{name}"));
        self.files.retain(|(g, _)| *g != f);
        self.absent.retain(|g| *g != f);
        self.reads.retain(|(n, _)| n != name);
        self.drop_cut(name);
        // (with `fixpoint`, `file:<name>` given a value of its own, the
        // empty list, which a run reads as no file: a run that read it
        // absent before the `\openout` declared the loop-back, LaTeX's
        // `\@input` of the `.aux` in `\document` and `\@starttoc`'s
        // `.toc`, runs again and reads the loop-back; left absent,
        // nothing it read changed and it kept the empty read. Without
        // it the file stays absent, as the reader found it: the empty
        // list would be a change of the environment at the next edit,
        // and every reader of the file would run again on it)
        if fixpoint {
            let none = self.eng.values().list(Vec::new());
            self.files.push((f, none));
        } else {
            self.absent.push(f);
        }
        self.written.push(name.to_owned());
    }

    /// Pushes the environment (spec-final §4.5): once per evaluation,
    /// and only when it changed since the last push (the entries and the
    /// absent fields compared as sorted lists; an unchanged one is no
    /// call to the engine).
    fn push_env(&mut self, env: Vec<(Field, ValueId)>) {
        self.push_env_as(env, false);
    }

    /// [`Graph::push_env`]; `staged`: a file staged after an evaluation
    /// ([`Build::stage_file`]), whose changes are pushed with their readers
    /// re-asked however many there are. Past 64 changes the environment
    /// is set whole, which re-asks no reader, and the first push after a
    /// cold build differs from the last pushed by every file the provider
    /// answered in it: the staged file went unread (the bayesnet example's
    /// first edit of an `\input` file ran no node, on dev too; with `r` a
    /// no-op the first edit after an `r` too, accl 25876).
    fn push_env_as(&mut self, env: Vec<(Field, ValueId)>, staged: bool) {
        // (a field given twice: the later entry, as the engine's map has
        // it; the job's bindings first, by field once for the job
        // ([`job_env`]), merged with the few entries here: the format's
        // bindings neither hashed nor sorted again per push)
        let env = merge_by_field(&self.job, &by_field(env));
        let mut absent = self.absent.clone();
        absent.sort_unstable_by_key(|f| f.0.raw());
        absent.dedup();
        crate::timeline::lap("env: merged with the job's");
        if env != self.env_pushed {
            // (a few fields changed, an edit's file: those alone, not
            // the whole environment again)
            match env_changes(&self.env_pushed, &env, staged) {
                Some(cs) if !self.env_pushed.is_empty() => self.eng.update_environment(&cs),
                _ => self.eng.set_environment(env.iter().copied()),
            }
            crate::timeline::lap("env: set in the engine");
            self.env_calls += 1;
            self.env_pushed = env;
        }
        self.marks_pushed = self.marks.ids();
        if absent != self.absent_pushed {
            let gone: Vec<(Field, Option<ValueId>)> = absent.iter().map(|&f| (f, None)).collect();
            self.eng.update_environment(&gone);
            self.env_calls += 1;
            self.absent_pushed = absent;
        }
    }

    /// The comments' entries pushed where they changed since the last
    /// push ([`Graph::marks_pushed`]), the rest of the environment as it
    /// is: an edit that changed the comments or moved their lines (and
    /// nothing the provider gives) neither makes nor compares the whole
    /// environment again. False where none was pushed yet.
    fn push_marks(&mut self) -> bool {
        if self.env_pushed.is_empty() {
            return false;
        }
        let new = self.marks.ids();
        let v = self.eng.values();
        let field = |id: u64| v.field(&format!("{DOC_MARKS}{id:016x}"));
        let mut cs: Vec<(Field, Option<ValueId>)> = new
            .iter()
            .filter(|(id, t)| self.marks_pushed.get(id) != Some(t))
            .map(|(&id, t)| (field(id), Some(v.str(t))))
            .collect();
        cs.extend(
            self.marks_pushed
                .keys()
                .filter(|id| !new.contains_key(id))
                .map(|&id| (field(id), None)),
        );
        crate::timeline::lap("env: the comments' changes");
        if !cs.is_empty() {
            self.eng.update_environment(&cs);
            self.env_calls += 1;
            for &(f, x) in &cs {
                match (
                    self.env_pushed
                        .binary_search_by_key(&f.0.raw(), |e| e.0.0.raw()),
                    x,
                ) {
                    (Ok(i), Some(x)) => self.env_pushed[i].1 = x,
                    (Ok(i), None) => {
                        self.env_pushed.remove(i);
                    }
                    (Err(i), Some(x)) => self.env_pushed.insert(i, (f, x)),
                    (Err(_), None) => {}
                }
            }
        }
        self.marks_pushed = new;
        crate::timeline::lap("env: the comments' entries pushed");
        true
    }

    /// The commands' results of the last evaluation ([`crate::shell::OUTS`],
    /// in TeX's order) applied to the store of command files: each name's
    /// last result there, a name the job writes left to the job. The
    /// names whose file changed.
    fn shell_absorb(&mut self, unit: UnitId, fixpoint: bool) -> Vec<String> {
        let v = self.eng.values();
        let outs = self.eng.acc_value(unit, v.field(crate::shell::OUTS));
        let mut last: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        for e in outs.map(|o| v.seq_to_vec(o)).unwrap_or_default() {
            let [n, x] = list_of(v, e)[..] else { continue };
            last.insert(str_of(v, n), list_of(v, x).get(1).map(|&t| str_of(v, t)));
        }
        // (one run from nothing: what it made is reported, and no
        // evaluation reads it, neither this build's nor an edit's)
        if !fixpoint {
            last.retain(|n, _| !self.written.contains(n));
            self.shell_store = last;
            return Vec::new();
        }
        let mut changed = Vec::new();
        for (n, t) in last {
            if self.written.contains(&n) {
                continue;
            }
            // (a name removed that the store never had: nothing to keep)
            if t.is_none() && !self.shell_store.contains_key(&n) {
                continue;
            }
            if self.shell_store.get(&n) != Some(&t) {
                if crate::exec::obs_flag!("PHITEX_AUX_TRACE") {
                    eprintln!(
                        "shell store: {n} {}",
                        t.as_ref().map_or_else(
                            || "removed".to_owned(),
                            |t| format!("{} chars", t.chars().count())
                        )
                    );
                }
                self.shell_store.insert(n.clone(), t);
                changed.push(n);
            }
        }
        changed
    }

    /// The environment's entries of the store's files `names` and of the
    /// store's list ([`crate::shell::STORE`]), given to the engine so that
    /// their readers are asked again.
    fn shell_publish(&mut self, names: &[String]) {
        let v = self.eng.values();
        let mut changes: Vec<(Field, Option<ValueId>)> = names
            .iter()
            .map(|n| {
                let x = match self.shell_store.get(n) {
                    Some(Some(t)) => crate::shell::made_value(v, n, v.str(t)),
                    _ => crate::shell::removed_value(v),
                };
                (crate::tools::out_field(v, n), Some(x))
            })
            .collect();
        let list = self
            .shell_store
            .iter()
            .filter(|(_, t)| t.is_some())
            .map(|(n, _)| v.str(n))
            .collect();
        changes.push((v.field(crate::shell::STORE), Some(v.list(list))));
        self.eng.update_environment(&changes);
    }

    /// The environment: the files supplied, and the loop-back files.
    fn environment(&self, fixpoint: bool) -> Vec<(Field, ValueId)> {
        let v = self.eng.values();
        let mut env = self.files.clone();
        env.extend(self.marks.entries(v));
        // (the files the commands made, as the evaluation before left
        // them: a read before any command reads them, `crate::shell`;
        // only between latexmk's runs, a fixpoint's)
        if fixpoint && !self.shell_store.is_empty() {
            let mut names = Vec::new();
            for (n, t) in &self.shell_store {
                let x = match t {
                    Some(t) => {
                        names.push(v.str(n));
                        crate::shell::made_value(v, n, v.str(t))
                    }
                    None => crate::shell::removed_value(v),
                };
                env.push((crate::tools::out_field(v, n), x));
            }
            env.push((v.field(crate::shell::STORE), v.list(names)));
        }
        // (the files the job writes kept in memory, a fixpoint's; none
        // otherwise: `UNIT`, never a wait on the client. Listed: the files
        // written before that the last evaluation did not open, each
        // published absent; a file the runs open is placed from its
        // stream, so learning its name after the evaluation changes
        // nothing here)
        if fixpoint {
            let names = self
                .written
                .iter()
                .filter(|n| !self.opened_last.contains(n))
                .map(|n| v.str(n))
                .collect();
            env.push((v.field("loopfiles"), v.list(names)));
            // (the texts the client gave for the files the job writes,
            // read back in round one where the job first reads each)
            env.push((
                v.field(crate::run::SEEDS),
                v.list(
                    self.seeds
                        .iter()
                        .map(|(n, _)| v.list(vec![v.str(n)]))
                        .collect(),
                ),
            ));
            for (n, t) in &self.seeds {
                let t = v.str(t);
                env.push((v.field(&format!("{}:{n}", crate::run::SEEDS)), t));
                // (its text and size as the client gave it, for its tools
                // and lookups, and written as given until its node finds
                // otherwise: its readers read the text,
                // `crate::ops::WSAME`)
                env.push((crate::tools::text_field(v, n), t));
                env.push((
                    crate::tools::size_field(v, n),
                    crate::tools::size_value(v, t),
                ));
                env.push((v.field(&format!("{}:{n}", crate::ops::WSAME)), v.bool(true)));
            }
            // (what the tools made last, read where TeX opens it until the
            // files' nodes define what they make of this round's files:
            // `crate::tools::made_field`)
            for (n, x) in made_entries(v, &self.made_seeds) {
                env.push((crate::tools::made_field(v, &n), x));
            }
            // (a key set guessed for a file written before, until its node
            // defines the file's)
            for (n, ks) in &self.wkeys_guess {
                if self.written.contains(n) {
                    env.push((
                        v.field(&format!("wkeys:{n}")),
                        v.list(ks.iter().map(|k| v.str(k)).collect()),
                    ));
                }
            }
        } else {
            env.push((v.field("loopfiles"), ValueId::UNIT));
            env.push((v.field(crate::run::SEEDS), v.list(Vec::new())));
        }
        env
    }

    /// The PDF commands and pages no record of the last evaluation names
    /// dropped: they are room taken, nothing reads them.
    fn tidy(&self) {
        let Some(unit) = self.untidy.locked().take() else {
            return;
        };
        let v = self.eng.values();
        // (the line the last pruning kept: the same value, the
        // same records named, nothing to drop that it did not)
        let now = self.eng.acc_value(unit, v.field(crate::pdfout::XPAGES));
        let mut pruned = self.xpages_pruned.locked();
        if let Some(line) = now.filter(|_| now != *pruned) {
            *pruned = now;
            let mut memo = crate::val::CatMemo::default();
            let mut line: Vec<ValueId> = memo.walk(v, line, Some);
            // (and what a record a run may take again names: its
            // pages and commands are on the line once more then.
            // Left out, a definition put back in amsldoc found
            // its piece's commands gone: the link wrote no file)
            for x in self.eng.named_off_line(v.field(crate::pdfout::XPAGES)) {
                line.extend(memo.walk(v, x, Some));
            }
            crate::pdfout::prune_cmds(v, &line, &self.ops.pdf_cmds);
            crate::pdfout::prune_pieces(v, &line);
        }
    }

    /// Evaluates; when the graph asks for files, supplies them and
    /// evaluates again.
    #[allow(clippy::too_many_lines)]
    fn settle(
        &mut self,
        unit: UnitId,
        finder: &Finder,
        stats: &mut Stats,
        fixpoint: bool,
        edits: &mut (dyn phitex_defuse::EditSource + Send),
    ) {
        let needs_f = self.eng.values().field("needs");
        let tm = crate::exec::prof_flag!("PHITEX_TEX_TIME");
        debug_nodes(&self.eng, "before the evaluation");
        let (mut t_prov, mut t_eval, mut t_after) = (
            std::time::Duration::ZERO,
            std::time::Duration::ZERO,
            std::time::Duration::ZERO,
        );
        let mut t_mark = std::time::Instant::now();
        loop {
            t_after += t_mark.elapsed();
            let tp = std::time::Instant::now();
            self.provide(finder);
            t_prov += tp.elapsed();
            // (the comments of a text applied before this evaluation)
            if self.marks.dirty() && !self.push_marks() {
                let env = self.environment(fixpoint);
                env_trace(&self.eng, &env);
                self.push_env(env);
            }
            crate::timeline::lap("engine: the provider, the comments' environment");
            // (the finishers' table as the evaluation begins: what the
            // routines' guesses read, [`crate::run::Ops::fin_defs_start`])
            {
                let o = &self.ops;
                let fd = o.fin_defs.locked().clone();
                *o.fin_defs_start.locked() = Arc::new(fd);
                // (what the build holds outside the engine: roots of a
                // collection in the evaluation, `crate::collect`)
                let mut held: Vec<ValueId> = Vec::new();
                for (f, x) in self
                    .start_env
                    .iter()
                    .chain(self.env_pushed.iter().map(|(f, x)| (f, x)))
                    .chain(self.job.iter().map(|(f, x)| (f, x)))
                    .chain(self.files.iter().map(|(f, x)| (f, x)))
                {
                    held.extend([f.0, *x]);
                }
                if let Some((x, _)) = &*self.opened_memo.locked() {
                    held.extend(*x);
                }
                *o.held
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = held;
            }
            crate::timeline::lap("engine: the finishers' table, the roots held");
            let t0 = std::time::Instant::now();
            // (every evaluation on the pool: it starts no thread for a
            // few nodes (`sched`: workers start when a deque holds more
            // than its owner runs next), and one that grows takes them.
            // An edit that began with few nodes ran on this thread alone
            // to its end: a one-letter edit of amsldoc that reran 1275
            // nodes took 26 s on one thread of 24)
            let n = self.threads;
            // (`PHITEX_MEM_LOG=secs`, profile: every `secs` seconds of the
            // evaluation, the resident memory, the value store and the live
            // nodes)
            let mem_log = crate::exec::env_str!("PHITEX_MEM_LOG")
                .and_then(|x| x.parse::<f64>().ok())
                .filter(|_| cfg!(feature = "profile"));
            let done = std::sync::atomic::AtomicBool::new(false);
            let res = std::thread::scope(|sc| {
                if let Some(secs) = mem_log {
                    let (eng, done) = (&self.eng, &done);
                    sc.spawn(move || {
                        let t = std::time::Instant::now();
                        let mut next = secs;
                        while !done.load(std::sync::atomic::Ordering::Relaxed) {
                            std::thread::sleep(std::time::Duration::from_millis(50));
                            if t.elapsed().as_secs_f64() < next {
                                continue;
                            }
                            next += secs;
                            let (n, b, sq) = eng.values().footprint();
                            eprintln!(
                                "mem-log: {:.0} s: resident {} MB; values {n} ({} MB payload), seq nodes {sq}; {}",
                                t.elapsed().as_secs_f64(),
                                mem_mb().0,
                                b >> 20,
                                eng.footprint()
                            );
                        }
                    });
                }
                if crate::exec::env_str!("PHITEX_STARTS_OUT").is_some() {
                    self.eng.note_reads();
                }
                let mut r = self.eng.evaluate_absorbing(n, edits);
                // (the seeds were the first evaluation's: from now on each
                // node's last run is its own)
                self.eng.set_seeds(None);
                // (`PHITEX_SEEDS_OUT=<file>`, a measure: the seeds this
                // build leaves, docs/spec-settled-checks.md §1)
                if let Ok(r) = &r
                    && crate::exec::env_flag!("PHITEX_STARTS_REPORT")
                {
                    let (used, stood, refuted) = self.eng.starts_checked();
                    let ([timely, again, late, placed, astray], ms, from) = self.eng.guided();
                    eprintln!(
                        "guided: {timely} in time, {again} again, {late} late, {placed} on the way ({astray} astray), {ms:.1} ms from {from:.1}"
                    );
                    eprintln!(
                        "starts: used {used}, confirmed {stood}, refuted {refuted}; {} nodes, {} runs, {:.1} ms",
                        r.nodes_run,
                        r.runs,
                        std::time::Duration::from_nanos(r.times.wall_ns).as_secs_f64() * 1e3
                    );
                }
                if r.is_ok()
                    && let Some(p) = crate::exec::env_str!("PHITEX_STARTS_OUT")
                {
                    let b = crate::seeds::encode_starts(
                        self.eng.values(),
                        &self.eng.starts_out(),
                        &self.eng.finals_out(),
                        &self.eng.ids_out(),
                        &self.ops.syms.snapshot(),
                    );
                    if let Err(e) = std::fs::write(p, b) {
                        eprintln!("phitex: PHITEX_STARTS_OUT: {p}: {e}");
                    }
                }
                if r.is_ok()
                    && let Some(p) = crate::exec::env_str!("PHITEX_SEEDS_OUT")
                {
                    let b = crate::seeds::encode(self.eng.values(), &self.eng.seeds_out());
                    if let Err(e) = std::fs::write(p, b) {
                        eprintln!("phitex: PHITEX_SEEDS_OUT: {p}: {e}");
                    }
                }
                if r.is_ok() && crate::exec::env_flag!("PHITEX_PERFECT") {
                    r = perfect_build(&self.eng, n);
                }
                done.store(true, std::sync::atomic::Ordering::Relaxed);
                r
            });
            crate::timeline::lap("engine: the evaluation proper");
            {
                // (the PDF commands no record names any more dropped, with
                // no run in work; a clean build's once it has been told of,
                // [`Build::tidy`])
                *self.untidy.locked() = Some(unit);
                if !self.tidy_later {
                    self.tidy();
                }
                crate::timeline::lap("engine: the PDF commands pruned");
                // (the hints of nodes gone, by their arguments: a
                // continuation run again is another node's arguments;
                // once they are as many as the live nodes, so that an
                // edit's few go with the next pruning, not with a pass
                // over every node, `hints::hint_count`)
                if crate::hints::hint_count(&self.ops.hints) > 2 * self.eng.live_nodes() + 64 {
                    let live: phitex_defuse::FxHashSet<u64> = self
                        .eng
                        .order(unit)
                        .into_iter()
                        .filter_map(|n| self.eng.node_info(n))
                        .map(|i| crate::hints::args_key(&i.args))
                        .collect();
                    crate::hints::prune(&self.ops.hints, &live);
                }
                crate::timeline::lap("engine: the hints pruned");
            }
            if let (Ok(r), Some(path)) = (&res, crate::exec::env_str!("PHITEX_CHAIN_TSV")) {
                dump_chain(&self.eng, r, path);
            }
            // (`PHITEX_SKEL=<file>`, features `observe`, `skel`: the
            // skeleton's runs against the build's, docs/spec-skeleton.md)
            if cfg!(any(feature = "observe", feature = "skel"))
                && res.is_ok()
                && let Some(path) = crate::exec::env_str!("PHITEX_SKEL")
            {
                crate::skeleton::report(&self.eng, &self.ops, path);
            }
            let (by_kind, busy, peak) = crate::exec::take_counters();
            crate::exec::after_evaluation();
            let r = match res {
                Ok(r) => r,
                Err(e) => {
                    debug_nodes(&self.eng, "at the evaluation's error");
                    // the build ends here; the error is a diagnostic
                    let m = self.diagnose(&e, unit);
                    if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
                        eprintln!("{m}");
                    }
                    stats.rounds += 1;
                    stats.add_exec(n, t0.elapsed(), &by_kind, busy, peak);
                    stats.live = self.eng.live_nodes();
                    self.eval_errors.push(m);
                    stats.add_hints(&self.eng, unit, &self.eval_errors);
                    return;
                }
            };
            t_eval += t0.elapsed();
            self.eval_warnings.clear();
            self.no_fixpoint.clear();
            // (a reader of a file read back still moving at the cap,
            // latexmk's maximum runs: the build fails as latexmk's does,
            // the output its last run's, kept and written; the document's
            // failure, not the engine's, so not `eval_errors`, which
            // ends the build without output)
            if !r.capped.is_empty() {
                let v = self.eng.values();
                let mut moving: Vec<String> = r
                    .rerun_causes
                    .iter()
                    .filter(|(n, _)| r.capped.binary_search(n).is_ok())
                    .filter_map(|(_, c)| cause_parts(c).1)
                    .map(|f| crate::val::field_name(v, f))
                    .collect();
                moving.sort_unstable();
                moving.dedup();
                self.no_fixpoint.push(format!(
                    "no fixpoint after {} rounds, latexmk's maximum (its \"Maximum runs of pdflatex reached without getting stable files\"): the output is the last round's; still changing: {}",
                    self.eng.limits().final_reruns + 1,
                    moving.join(", ")
                ));
            }
            for (k, d, n) in &by_kind {
                if *n > 0 {
                    crate::timeline::note(&format!("runs: {k} ×{n} (summed over threads)"), *d);
                }
            }
            {
                let ns = std::time::Duration::from_nanos;
                crate::timeline::note("evaluation: wall", ns(r.times.wall_ns));
                crate::timeline::note("evaluation: commit (summed)", ns(r.times.commit_ns));
                crate::timeline::note("evaluation: re-ask (summed)", ns(r.times.reask_ns));
            }
            crate::timeline::lap("engine: evaluate (the runs, their commits)");
            t_mark = std::time::Instant::now();
            crate::timeline::lap("engine: the evaluation's report");
            // (debug, `PHITEX_RERUN_CHECK=1`: every committed node run
            // again on the line as it stands; a product that differs from
            // its record is a dependency its reads did not record)
            if crate::exec::obs_flag!("PHITEX_RERUN_CHECK") {
                let lines = self.eng.rerun_check();
                for l in &lines {
                    eprintln!("rerun_check: {l}");
                }
                eprintln!("rerun_check: {} differ", lines.len());
            }
            if crate::exec::obs_flag!("PHITEX_CHECK_READS")
                || crate::exec::obs_flag!("PHITEX_CHECK_INVARIANTS")
            {
                // (debug: every committed node's reads and relations checked
                // again after this evaluation; `PHITEX_CHECK_READS=fail`: a
                // stale one fails, the tests' setting)
                let tc = std::time::Instant::now();
                let lines = self.eng.check_invariants();
                for l in &lines {
                    eprintln!("check_reads: {l}");
                }
                eprintln!(
                    "check_reads: {} stale (checked in {:?})",
                    lines.len(),
                    tc.elapsed()
                );
                assert!(
                    lines.is_empty() || crate::exec::obs_str!("PHITEX_CHECK_READS") != Some("fail"),
                    "{} committed reads no longer hold",
                    lines.len()
                );
                crate::timeline::lap("engine: the reads checked again (PHITEX_CHECK_READS only)");
            }
            if crate::exec::prof_flag!("PHITEX_ROUND_ACCT") {
                // (the edit's cost: its runs, the nodes run, the runs by
                // operation, where the time went)
                let mut ops: Vec<(&str, u64)> =
                    r.runs_by_op.iter().copied().filter(|x| x.1 > 0).collect();
                ops.sort_unstable();
                let ms = |x: u64| std::time::Duration::from_nanos(x).as_secs_f64() * 1e3;
                eprintln!(
                    "acct-edit: wall {:.1} ms, {} runs, {} nodes run, {} commits, runs by op {ops:?}; op {:.1} ms commit {:.1} ms re-ask {:.1} ms idle {:.1} ms lock wait {:.1} ms",
                    t0.elapsed().as_secs_f64() * 1e3,
                    r.runs,
                    r.nodes_run,
                    r.commits,
                    ms(r.times.op_ns),
                    ms(r.times.commit_ns),
                    ms(r.times.reask_ns),
                    ms(r.times.idle_ns),
                    ms(r.times.lock_wait_ns),
                );
                if crate::exec::prof_flag!("PHITEX_RUN_AUDIT") {
                    print_rerun_classes(&self.eng, &r);
                }
                let v = self.eng.values();
                let mut by: Vec<(String, u64)> = r
                    .refuted_by_field
                    .iter()
                    .map(|&(f, n)| (crate::val::field_name(v, f), n))
                    .collect();
                by.sort_by_key(|e| std::cmp::Reverse(e.1));
                by.truncate(8);
                eprintln!(
                    "acct-edit: guesses: refuted nodes {} wasted {:.1} ms; refuted by field {by:?}; relations resolved {} shaped {}",
                    r.refuted_nodes,
                    ms(r.wasted_ns),
                    r.relative_resolved,
                    r.shaped
                );
            }
            if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
                print_round(&self.eng, t0.elapsed(), &r);
                // (`PHITEX_PRED_MISSES`: the refuted predictions by field)
                phitex_defuse::obs::flush_pred_misses(self.eng.values());
                crate::exec::flush_later();
                print_accounting(&self.eng, &r, n, &by_kind, self.env_calls);
                {
                    // (the reruns by cause and field, most first)
                    let v = self.eng.values();
                    let mut by = FxHashMap::<String, usize>::default();
                    for (node, c) in &r.rerun_causes {
                        let (k, f) = cause_parts(c);
                        let name =
                            f.map_or_else(|| "-".to_owned(), |f| crate::val::field_name(v, f));
                        if crate::exec::obs_flag!("PHITEX_RERUN_OPS") {
                            let d: String = describe(&self.eng, *node).chars().take(60).collect();
                            eprintln!("rerunop: {} [{d}] {k} {name}", node.raw());
                        }
                        *by.entry(format!("{k} {name}")).or_default() += 1;
                    }
                    let mut by: Vec<_> = by.into_iter().collect();
                    by.sort_by_key(|a| std::cmp::Reverse(a.1));
                    by.truncate(12);
                    eprintln!("  reruns by field {by:?}");
                }
            }
            crate::timeline::lap("engine: the accounting printed (PHITEX_TEX_TIME only)");
            stats.values_bytes = self.eng.values().payload_bytes();
            stats.add(&r);
            stats.units_folded = self
                .ops
                .units_folded
                .load(std::sync::atomic::Ordering::Relaxed);
            stats.text_cuts += self
                .ops
                .text_cuts
                .swap(0, std::sync::atomic::Ordering::Relaxed);
            stats.group_cuts += self
                .ops
                .group_cuts
                .swap(0, std::sync::atomic::Ordering::Relaxed);
            stats.calls_taken += self.ops.calls.taken();
            stats.pics_inline += self
                .ops
                .pic_inline
                .swap(0, std::sync::atomic::Ordering::Relaxed);
            // (the evaluation's: the next one's fatal run, if any, sets it
            // again)
            let (_, after) = std::mem::take(
                &mut *self
                    .ops
                    .fatal_starts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            stats.starts_after_fatal += after;
            stats.siblings_pulled = self
                .ops
                .siblings_pulled
                .load(std::sync::atomic::Ordering::Relaxed);
            stats.env_calls = self.env_calls;
            stats.add_reruns(&self.eng, &r);
            stats.add_refuted(&self.eng, &r);
            stats.add_exec(n, t0.elapsed(), &by_kind, busy, peak);
            stats.add_hints(&self.eng, unit, &self.eval_errors);
            crate::timeline::lap("engine: the evaluation's stats");
            let opened = self.opened(unit);
            let mut asked = false;
            // (a file written before that no run opens any more: listed
            // in `loopfiles` from now on, its node publishes it absent;
            // an evaluation more where that happens)
            let dropped = self
                .opened_last
                .iter()
                .any(|n| !opened.contains(n) && self.written.contains(n));
            self.opened_last.clone_from(&opened);
            if fixpoint && dropped {
                asked = true;
            }
            // (`PHITEX_TEX_TIME`: why the build evaluates again)
            let ask_why = |why: &str| {
                if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
                    eprintln!("  evaluate again: {why}");
                }
            };
            // a file supplied from the finder that the job turns out to
            // write is read back instead
            // (every file a run opened for writing is the job's: in a
            // fixpoint the run declared its loop-back and its readers ran
            // again on it within the evaluation, `Run::written_decl`; a
            // file read from the finder before is read again only where
            // there is no fixpoint, as absent)
            // (what the provider answered counts as supplied: a file it
            // found is read again as absent; one it did not find was read
            // as absent already)
            self.absorb_provided();
            for name in &opened {
                if self.written.contains(name) {
                    continue;
                }
                let f = self.eng.values().field(&format!("file:{name}"));
                let supplied = self
                    .files
                    .iter()
                    .any(|&(g, x)| g == f && !list_of(self.eng.values(), x).is_empty());
                self.written_file(name, fixpoint, finder);
                if supplied && !fixpoint {
                    asked = true;
                    ask_why(&format!("supplied file written: {name}"));
                }
            }
            // (the provider answers every file read in place: none asked
            // after the evaluation)
            let asked_names: Vec<String> = Vec::new();
            // (a document file asked for cut, [`DocFile`], with no
            // provider: cut here)
            let asked_cut: Vec<String> = Vec::new();
            for name in asked_cut {
                let d = self.eng.values().field(&format!("dfile:{name}"));
                if self.files.iter().any(|&(g, _)| g == d)
                    || self.absent.contains(&d)
                    || self.written.contains(&name)
                {
                    continue;
                }
                let defs = self.ops.defs.locked().clone();
                let found = finder(&name);
                if !self.reads.iter().any(|(n, _)| *n == name) {
                    self.queries.push((name.clone(), found.is_some()));
                    self.reads.push((name.clone(), file_hash(found.as_ref())));
                }
                match found {
                    Some((path, bytes)) => {
                        let x = cut_doc_file(
                            self.eng.values(),
                            &self.ops.hints,
                            &defs,
                            &self.ops.docs,
                            &name,
                            &path,
                            &bytes,
                        );
                        self.files.push((d, x));
                    }
                    None => self.absent.push(d),
                }
                asked = true;
                ask_why(&format!("cut file supplied: {name}"));
            }
            if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
                eprintln!("  asked: {asked_names:?}");
            }
            let v = self.eng.values();
            let needs = self
                .eng
                .acc_value(unit, needs_f)
                .map(|n| v.seq_to_vec(n))
                .unwrap_or_default();
            let needs: Vec<(String, String)> = needs
                .into_iter()
                .map(|x| {
                    let xs = list_of(v, x);
                    (
                        xs.first().map(|&k| str_of(v, k)).unwrap_or_default(),
                        xs.get(2).map(|&n| str_of(v, n)).unwrap_or_default(),
                    )
                })
                .collect();
            for (kind, _) in &needs {
                if kind == "starve" {
                    stats.starved += 1;
                }
            }
            for name in asked_names {
                let f = self.eng.values().field(&format!("file:{name}"));
                if self.files.iter().any(|(g, _)| *g == f)
                    || self.absent.contains(&f)
                    || self.written.contains(&name)
                {
                    continue;
                }
                if opened.contains(&name) {
                    self.written_file(&name, fixpoint, finder);
                    asked = true;
                    ask_why(&format!("opened file: {name}"));
                    continue;
                }
                self.supply(finder, &name);
                asked = true;
                ask_why(&format!("file supplied: {name}"));
            }
            // what the provider answered in place joins the supplied
            // files (an edit of one replaces it, [`Build::edit_file`]),
            // whether or not this round asked for more
            self.absorb_provided();
            // (the files the commands made, in TeX's order, into the
            // store: changed, the next evaluation starts from them, as
            // latexmk runs pdflatex again, up to its cap)
            let shell_changed = self.shell_absorb(unit, fixpoint);
            if !shell_changed.is_empty() {
                if stats.shell_passes < self.shell_cap as u64 {
                    stats.shell_passes += 1;
                    asked = true;
                    ask_why("the files the commands made changed");
                } else {
                    self.no_fixpoint.push(format!(
                        "no fixpoint after {} runs, latexmk's maximum (its \"Maximum runs of pdflatex reached without getting stable files\"): the files \\write18's commands make still changed; the output is the last run's",
                        self.shell_cap + 1
                    ));
                }
            }
            // (an edit taken during the evaluation changed the comments:
            // the environment holds them before it ends)
            asked |= self.marks.dirty();
            if !asked {
                t_after += t_mark.elapsed();
                break;
            }
            let env = self.environment(fixpoint);
            let env: Vec<(Field, ValueId)> = (env).into_iter().collect();
            env_trace(&self.eng, &env);
            self.push_env(env);
            // (the commands' files changed: their readers asked again,
            // whichever way the environment went in)
            if !shell_changed.is_empty() {
                self.shell_publish(&shell_changed);
            }
        }
        let v = self.eng.values();
        if let Some(t) = self.eng.acc_value(unit, v.field("ifviol")) {
            stats.if_depth_violations += u64::try_from(v.seq_to_vec(t).len()).unwrap_or(0);
        }
        crate::timeline::lap("engine: after the rounds (files, loop-backs, stats)");
        if tm {
            eprintln!(
                "settle phases: provider {t_prov:?}, evaluate (rounds, the writer's nodes among them) {t_eval:?}, after the rounds (files, loop-backs, stats) {t_after:?}"
            );
        }
        debug_nodes(&self.eng, "after the evaluation");
    }

    /// The document's nodes pushed onto `unit`, with its units kept for
    /// its edits.
    fn push_document(
        &mut self,
        unit: UnitId,
        text: &str,
        defs: Defs,
        doc: bool,
    ) -> (Vec<(u64, NodeId, Src)>, Incr) {
        let mut incr = Incr::new(defs);
        incr.threads = self.threads;
        let nodes = self.push_text(unit, &as_file(text), doc.then_some(&mut incr));
        (nodes, incr)
    }

    /// The next evaluation, a clean build's, has the text run ahead of its
    /// pieces ([`crate::skelall::guide`]).
    fn guide(&self, nodes: &[(u64, NodeId, Src)]) {
        let v = self.eng.values();
        let begins = |n: NodeId| {
            self.eng
                .node_info(n)
                .and_then(|i| i.args.first().copied())
                .is_some_and(|a| v.render(a).contains("\\begin{document}"))
        };
        let Some(b) = nodes.iter().position(|x| begins(x.1)) else {
            return;
        };
        let pieces: Vec<NodeId> = nodes[b..].iter().map(|x| x.1).collect();
        let ops = self.ops.clone();
        let mine = pieces.clone();
        self.eng.set_guide(
            &pieces,
            Box::new(|e, f| {
                e.values()
                    .with_str(f.0, |s| {
                        !(s.starts_with("pages:")
                            || s.starts_with("cont:")
                            || s.starts_with("pic:")
                            || s.starts_with("outer:")
                            // (what the brackets of a piece rest on)
                            || matches!(s, "skind" | "ag" | "lvlfix")
                            || s == "count:0"
                            || s == "deadcycles")
                    })
                    .unwrap_or(true)
            }),
            crate::skelall::place_key(&pieces),
            Box::new(move |g| crate::skelall::guide(g, &ops, &mine)),
        );
    }

    /// The text's nodes pushed onto `unit`: a document's (`incr`) its
    /// paragraph regions (an `\\input` file's are its run's, split where
    /// the run reaches it, `Run::leftover`); a format's one node.
    fn push_text(
        &mut self,
        unit: UnitId,
        text: &str,
        mut incr: Option<&mut Incr>,
    ) -> Vec<(u64, NodeId, Src)> {
        let t0 = std::time::Instant::now();
        // a format's text is one node: a sequential run over the whole
        // file, its `\input`s inline; what it may define is unknowable
        // from its parts, so anything (it runs once, serially, cached)
        let nodes = cut_text(
            &self.ops.hints,
            self.eng.values(),
            text,
            None,
            incr.as_deref_mut(),
            None,
        );
        let incr = incr.as_deref();
        // (a format's text: its chunks, which its node reads, in the
        // environment)
        if incr.is_none() {
            self.ini = crate::chunks::chunks_of(text);
            let env = crate::chunks::fields(self.eng.values(), &self.ini, text);
            self.eng.set_environment(env);
        }
        let t1 = t0.elapsed();
        crate::timeline::lap("push: the nodes' slices and keys");
        // (the nodes' arguments made on the pool: values are named by
        // their content, whichever worker makes them)
        // (the loads' values meanwhile, waited for before the nodes are
        // made with them)
        let args = {
            let v = self.eng.values();
            let loads = self.loads.as_deref();
            let reg = &*self.ops.hints;
            let mut ex = crate::exec::Coarse(self.threads);
            crate::exec::map_on(&mut ex, nodes.len(), &|k| {
                let a = node_args(v, text, incr, &nodes[k].1, loads, None);
                crate::hints::prepare(reg, v, &a);
                a
            })
        };
        let t2 = t0.elapsed();
        crate::timeline::lap("push: the nodes' arguments (on the pool)");
        if let Some(l) = &self.loads {
            l.warmed();
        }
        crate::timeline::lap("push: the loads' values waited for");
        if crate::exec::obs_flag!("PHITEX_TEX_TRACE") {
            for (k, _) in &nodes {
                eprintln!("node {k:?}");
            }
        }
        // (one append of every node, in order)
        let names = if incr.is_some() {
            crate::pkgmemo::names(nodes.iter().map(|(_, n)| match *n {
                DocNode::Doc(s, e) => text.get(s..e.min(text.len())).unwrap_or(""),
                DocNode::Ini(_) => "",
            }))
        } else {
            Vec::new()
        };
        let ids = self
            .eng
            .push_named(unit, self.ops.exec, args, &names, self.threads);
        crate::hints::prepared_done(&self.ops.hints);
        crate::timeline::lap("push: the engine's push");
        let out: Vec<(u64, NodeId, Src)> = nodes
            .iter()
            .zip(ids)
            .map(|((k, n), id)| (*k, id, Src::of(n)))
            .collect();
        let t3 = t0.elapsed();
        if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
            eprintln!(
                "push_text: slices {t1:?}, push {:?} (arguments {:?}, engine push {:?}, loop-back declarations {:?}), {} nodes",
                t0.elapsed().checked_sub(t1).unwrap(),
                t2.checked_sub(t1).unwrap(),
                t3.checked_sub(t2).unwrap(),
                t0.elapsed().checked_sub(t3).unwrap(),
                out.len()
            );
        }
        out
    }
}

/// Whether `s` is [`latin1`] of `bytes`, compared without making it.
fn latin1_is(s: &str, bytes: &[u8]) -> bool {
    if s.is_ascii() {
        s.as_bytes() == bytes
    } else {
        s.chars().eq(bytes.iter().map(|&b| char::from(b)))
    }
}

/// A file's bytes as TeX's characters, one each (Latin-1): ASCII bytes
/// are their characters' UTF-8 already, copied at once.
pub(crate) fn latin1(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes)
        && s.is_ascii()
    {
        return s.to_owned();
    }
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// The id of file `file`'s read-back definition of field `f`
/// (`wdef:<id>`): per file, as two files that define one field (LaTeX's
/// scratch macros, `\reserved@a`) each give their own value, the last
/// file read the one in force.
/// A key already naming its file (a read-back nested in another file's
/// line, [`crate::run::Run::read_back`]) is its own id.
pub(crate) fn wdef_id(file: &str, f: &str) -> String {
    if f.contains('\u{1}') {
        f.to_owned()
    } else {
        format!("{file}\u{1}{f}")
    }
}

/// The field a read-back key defines (a key naming its file: after it).
pub(crate) fn wdef_field(k: &str) -> &str {
    k.rsplit('\u{1}').next().unwrap_or(k)
}

/// The first key of a written file's key set (`wkeys:<name>`) when the
/// job wrote the file, whatever its lines define: the file exists (TeX
/// finds a file the job wrote though no line of it defines anything);
/// no field's.
pub(crate) const WRITTEN_KEY: &str = "\u{2}written";

/// The value a written file's `wkeys:<name>` takes when the file is read
/// back as its text (`wfile:<name>`): a line written to it does more than
/// define ([`written_as_text`]).
pub(crate) fn text_mark(v: &Values) -> ValueId {
    v.str("\u{1}read back as text")
}

/// The job-written files read back as their text: those a line of which
/// did more than define as it was interpreted (`UNIT` in place of its
/// definitions, [`crate::run::Run::interpret_line`]); every other file
/// is read back per field.
/// The tag of a name in a written line's reads that the line looked at only
/// for whether it is the parameter character or, skipping, a conditional or
/// `\\outer` (`Run::param_look`, `Run::in_skip`).
pub(crate) const PARAM_LOOK: &str = "\u{1}#";

pub(crate) fn written_as_text(v: &Values, streams: Option<ValueId>) -> Vec<String> {
    let (mut out, folds) = written_kinds(v, streams);
    out.extend(folds);
    out
}

/// The job-written files not read back per line's definitions, in two
/// kinds: those a line of which did more than define (read back as
/// their text), and the FOLDS: files each line of which only defines,
/// some line reading what a line before it defines (biblatex's
/// `\abx@aux@cite` adding a key to the list the lines before it built,
/// `\blx@pagesum@old` taking a digit per `\abx@aux@page`), whose lines
/// define, read one after another from the read-back point, what their
/// whole text read at once defines ([`crate::ops::fold_node`]).
pub(crate) fn written_kinds(v: &Values, streams: Option<ValueId>) -> (Vec<String>, Vec<String>) {
    let streams = streams.map(|s| v.seq_to_vec(s)).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let mut folds: Vec<String> = Vec::new();
    // (per file, the fields its lines so far define, in the order TeX
    // writes them: a line that reads one depends on the lines before it,
    // which TeX reads first and its read-back by fields, each line on its
    // own, does not: beamer's `\headcommand` advances a count line by
    // line, and the file is read back as its text)
    let mut defined: Vec<(
        String,
        phitex_defuse::FxHashSet<String>,
        phitex_defuse::FxHashSet<String>,
    )> = Vec::new();
    for e in doc_order(v, &streams) {
        let xs = list_of(v, stream_entry(v, e));
        let name = xs.first().map(|&n| str_of(v, n)).unwrap_or_default();
        if out.contains(&name) && !crate::exec::obs_flag!("PHITEX_AUX_TRACE") {
            continue;
        }
        // (the file opened again: its lines so far gone)
        if xs.len() == 1 {
            defined.retain(|(n, _, _)| *n != name);
            continue;
        }
        let Some(&made) = xs.get(2) else { continue };
        if made == ValueId::UNIT {
            if !out.contains(&name) {
                out.push(name);
            }
            continue;
        }
        let k = if let Some(k) = defined.iter().position(|(n, _, _)| *n == name) {
            k
        } else {
            defined.push((
                name.clone(),
                phitex_defuse::FxHashSet::default(),
                phitex_defuse::FxHashSet::default(),
            ));
            defined.len() - 1
        };
        if let Some(&reads) = xs.get(3)
            && let Some(&r) = list_of(v, reads).iter().find(|&&r| {
                v.with_str(r, |s| match s.strip_prefix(PARAM_LOOK) {
                    // (only a line before it making it the parameter
                    // character changes what this one did)
                    Some(n) => defined[k].2.contains(n),
                    None => defined[k].1.contains(s),
                })
                .unwrap_or(false)
            })
        {
            if crate::exec::obs_flag!("PHITEX_AUX_TRACE") && !folds.contains(&name) {
                eprintln!(
                    "aux-trace: {name} read back as a fold: line {:?} reads {}, which a line before it defines",
                    xs.get(1)
                        .map(|&l| str_of(v, l).chars().take(70).collect::<String>()),
                    str_of(v, r)
                );
            }
            // (its definitions still counted: a later line that does more
            // than define makes the file one read back as its text)
            if !folds.contains(&name) {
                folds.push(name.clone());
            }
        }
        for d in list_of(v, made) {
            if let [f, x, _] = list_of(v, d).as_slice() {
                let name = str_of(v, *f);
                let looked_at = match crate::val::Mean::decode(v, Some(*x)) {
                    crate::val::Mean::Prim(_, c, _) | crate::val::Mean::Char(c, _) => {
                        c == crate::val::cmd::MAC_PARAM
                            || c == crate::val::cmd::IF_TEST
                            || c == crate::val::cmd::FI_OR_ELSE
                    }
                    // (§336: an `\\outer` macro in skipped text)
                    crate::val::Mean::Macro(m) => m.flags & 2 != 0,
                    _ => false,
                };
                if looked_at {
                    defined[k].2.insert(name.clone());
                }
                defined[k].1.insert(name);
            }
        }
    }
    folds.retain(|n| !out.contains(n));
    (out, folds)
}

/// The hint of a format's node (`hints::Hint` encoded): unbounded.
const FORMAT_HINT: &str = "A\x1eformat: the whole text, run once\x1e";

/// Whether the job's text is a document's (paragraph regions): always
/// after a format; without one, unless it reads as a format's source.
fn is_doc(prelude: Option<&str>, text: &str) -> bool {
    prelude.is_some()
        || crate::hints::kind_of(text, pass::FileKind::Document) == pass::FileKind::Document
}

/// The name a document's own text is registered under for the hints
/// of nodes made from parts of it (`hints::register_text`).
pub(crate) const DOC_NAME: &str = "\u{10FFFE}document";

/// Registers the document's analysis for the hints of nodes made from
/// parts of its slices (`hints::register_text`, by the document's
/// offsets): when one chunk is the whole document. A document of several
/// chunks has no whole analysis; such a node's hint answers `Any` (an
/// analysis registered for an earlier text of the build is withdrawn).
fn register_doc(reg: &crate::hints::Registry, v: &Values, inc: &Incr) {
    if let [c] = inc.chunks.as_slice() {
        crate::hints::register_text(reg, v.str(DOC_NAME), &c.th);
    } else {
        crate::hints::unregister_text(reg, v.str(DOC_NAME));
    }
}

/// A document node's text: a slice of the document (its bytes); or a
/// format's whole text (its length), read from its chunks
/// (`crate::chunks`).
enum DocNode {
    Doc(usize, usize),
    Ini(usize),
}

impl DocNode {
    /// Its text's first byte.
    fn start(&self) -> usize {
        match *self {
            DocNode::Doc(s, _) => s,
            DocNode::Ini(_) => 0,
        }
    }
}

/// A format's text as its node (`crate::chunks`): its arguments name its
/// first line, whatever the text, which the run reads from the chunks'
/// fields (`crate::chunks::fields`); none for an empty text.
fn ini_node(text: &str) -> Option<(u64, DocNode)> {
    (!text.is_empty()).then(|| (key("", true), DocNode::Ini(text.len())))
}

/// The document's slices and their keys as [`doc_nodes`] made them
/// last (`Incr::slices`): each `(key, start, end)`, where each chunk's
/// begin, and the texts set when made (`Incr::edits`).
pub(crate) struct SliceMemo {
    edits: u64,
    out: Vec<(u64, usize, usize)>,
    first: Vec<usize>,
}

/// Chunk `c`'s slices keyed: the keys made when it was analysed, a slice
/// at its start not beginning a line keyed again.
fn chunk_slices(text: &str, c: &crate::incr::Chunk, out: &mut Vec<(u64, usize, usize)>) {
    out.extend(c.th.slices.iter().zip(c.keys.iter()).map(|(&(s, e), &k)| {
        let (s, e) = (c.start + s, c.start + e);
        let k = if s == c.start && s > 0 && text.as_bytes()[s - 1] != b'\n' {
            key(&text[s..e], false)
        } else {
            k
        };
        (k, s, e)
    }));
}

/// The document's nodes, keyed: per chunk of its units, its slices. (An
/// `\\input` file's regions are made where a run reaches the file,
/// whatever route reaches it: `Run::leftover`.) Made from the last ones
/// where the text set since changed one chunk only (`Incr::one`): its
/// slices and the next chunk's (whose first slice's key reads the
/// byte before it) made again, those after moved.
fn doc_nodes(text: &str, inc: &Incr) -> Vec<(u64, DocNode)> {
    let mut g = inc
        .slices
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let n = inc.chunks.len();
    let patched = match (g.as_mut(), inc.one) {
        (Some(m), Some(_)) if m.edits == inc.edits => true,
        (Some(m), Some((usize::MAX, 0))) if m.edits + 1 == inc.edits && m.first.len() == n => true,
        (Some(m), Some((k, d))) if m.edits + 1 == inc.edits && m.first.len() == n && k < n => {
            let to = (k + 2).min(n);
            let (a, b) = (m.first[k], m.first.get(to).copied().unwrap_or(m.out.len()));
            let mut mid = Vec::new();
            for c in &inc.chunks[k..to] {
                chunk_slices(text, c, &mut mid);
            }
            let grown = mid.len().cast_signed() - (b - a).cast_signed();
            for e in &mut m.out[b..] {
                e.1 = e.1.saturating_add_signed(d);
                e.2 = e.2.saturating_add_signed(d);
            }
            m.out.splice(a..b, mid);
            let mut at = a;
            for (j, c) in inc.chunks[k..to].iter().enumerate() {
                m.first[k + j] = at;
                at += c.th.slices.len();
            }
            for f in &mut m.first[to..] {
                *f = f.saturating_add_signed(grown);
            }
            true
        }
        _ => false,
    };
    if !patched {
        let mut out = Vec::new();
        let mut first = Vec::with_capacity(n);
        for c in &inc.chunks {
            first.push(out.len());
            chunk_slices(text, c, &mut out);
        }
        *g = Some(SliceMemo {
            edits: inc.edits,
            out,
            first,
        });
    }
    let m = g.as_mut().expect("made above");
    m.edits = inc.edits;
    if crate::exec::obs_flag!("PHITEX_SLICE_CHECK") {
        let mut all = Vec::new();
        for c in &inc.chunks {
            chunk_slices(text, c, &mut all);
        }
        assert!(
            all == m.out,
            "slice check: the slices made from the last ones are not those made anew"
        );
    }
    m.out
        .iter()
        .map(|&(k, s, e)| (k, DocNode::Doc(s, e)))
        .collect()
}

/// A document node's arguments: its text with its origin, and its hint;
/// a document file's piece (`file`, its name) alike, a region a run
/// placed; a format's (`incr` `None`): its text, and the format's hint.
fn node_args(
    v: &Values,
    text: &str,
    incr: Option<&Incr>,
    n: &DocNode,
    loads: Option<&crate::pkgrec::LoadHints>,
    file: Option<ValueId>,
) -> Vec<ValueId> {
    match (n, incr) {
        (&DocNode::Doc(s, e), Some(inc)) => {
            let starts = s == 0 || text.as_bytes()[s - 1] == b'\n';
            let name = file.unwrap_or_else(|| v.str(DOC_NAME));
            let mut a = slice_args_in_file(
                v,
                crate::run::file_slice(text, s, e).as_ref(),
                starts,
                name,
                s,
                ValueId::UNIT,
            );
            // (a document node is a top-level node)
            if file.is_none() {
                a[1] = v.int(3);
            }
            // (a package load: its record's hint, or the optimistic one;
            // a node whose text cannot bound what it defines: its
            // record's, `crate::pkgrec`)
            let (c, at) = inc.chunk_at(s);
            let own = crate::hints::slice_hint_of(&c.th, at);
            let slice = &text[s..e];
            let rec = loads
                .filter(|_| {
                    crate::pkgrec::unbounded(&own) || crate::pkgrec::load_key(slice).is_some()
                })
                .and_then(|l| l.hint_for(v, slice));
            a.push(v.str(rec.as_deref().unwrap_or(&*own)));
            a
        }
        (&DocNode::Doc(s, e), None) => {
            let mut a = slice_args(v, &text[s..e], true);
            a.push(v.str(FORMAT_HINT));
            a
        }
        // (a format's text: its first chunk named, from its first line;
        // the run reads the chunks' fields, `crate::chunks`)
        (&DocNode::Ini(_), _) => {
            vec![
                v.list(vec![crate::chunks::frame(v, crate::chunks::FIRST, 0)]),
                v.int(1),
                v.str(FORMAT_HINT),
            ]
        }
    }
}

/// Where a text node's text is: the document's bytes, or a file's
/// (a slice of a file the document inputs).
#[derive(Clone)]
enum Src {
    Doc(usize, usize),
}

impl Src {
    fn of(n: &DocNode) -> Src {
        match *n {
            DocNode::Doc(s, e) => Src::Doc(s, e),
            DocNode::Ini(n) => Src::Doc(0, n),
        }
    }

    /// Its text, the document's being `doc`.
    fn text<'a>(&'a self, doc: &'a str) -> &'a str {
        match self {
            &Src::Doc(s, e) => doc.get(s..e.min(doc.len())).unwrap_or(""),
        }
    }
}

/// A node's identity for edits: the hash of its text and whether it
/// begins a line.
pub(crate) fn key(piece: &str, starts: bool) -> u64 {
    phitex_defuse::hash_bytes(1 + u64::from(starts), piece.as_bytes())
}

/// The prefix of the environment fields of the canonical text's
/// comments ([`canonical_text`]): `doc:mark:<id>`, a comment's text by
/// the id its mark carries ([`CommentMark`]).
pub(crate) const DOC_MARKS: &str = "doc:mark:";

/// A comment of the canonical text: its line (1-based), the hash of its
/// line's text before the `%` ([`prefix_hash`]), its text. The mark in
/// the text is a NUL and the comment's id ([`mark_id`], 16 hex digits),
/// so a run reads its comment by the id in its own line, not by where
/// the line is in the file.
pub(crate) type CommentMark = (u32, u64, Arc<str>);

/// The hash of a comment line's text before its `%`.
fn prefix_hash(prefix: &str) -> u64 {
    phitex_defuse::hash_bytes(0x5c0d_e5ed, prefix.as_bytes())
}

/// The id of comment `c` on a line whose text before the `%` hashes to
/// `h`: `h` itself, unless another comment's line has the same text
/// before its `%` and another comment (`collide`): then the comment's
/// text too. So a comment-only edit keeps the line's text (its id), and
/// two marks of one id have the same comment.
fn mark_id(h: u64, c: &str, collide: bool) -> u64 {
    if collide {
        phitex_defuse::hash_bytes(h, c.as_bytes())
    } else {
        h
    }
}

/// The prefix hashes of `marks` with more than one comment.
fn collisions<'a>(
    marks: impl IntoIterator<Item = &'a CommentMark>,
) -> phitex_defuse::FxHashSet<u64> {
    let mut first: FxHashMap<u64, &str> = FxHashMap::default();
    let mut out = phitex_defuse::FxHashSet::default();
    for (_, h, c) in marks {
        match first.get(h) {
            Some(&c0) if c0 != &**c => {
                out.insert(*h);
            }
            Some(_) => {}
            None => {
                first.insert(*h, c);
            }
        }
    }
    out
}

/// Writes the ids of `marks` over their places in `out` (`at`: where each
/// one's 16 digits begin, [`canonical_line`]).
fn fill_ids(
    out: &mut String,
    at: &[usize],
    marks: &[CommentMark],
    collide: &phitex_defuse::FxHashSet<u64>,
) {
    for (&p, (_, h, c)) in at.iter().zip(marks) {
        let id = format!("{:016x}", mark_id(*h, c, collide.contains(h)));
        out.replace_range(p..p + 16, &id);
    }
}

/// The comments of the document's canonical text by line, shared with
/// the edits a running evaluation takes ([`Absorb`]); `dirty` while the
/// environment does not hold them yet.
#[derive(Clone, Default)]
pub(crate) struct Marks(Arc<Mutex<MarksState>>);

/// [`Build`]'s memo of its output and pages, by the values they come
/// from.
#[derive(Default)]
struct OutMemo {
    #[allow(clippy::type_complexity)]
    output: Option<(
        (
            Option<ValueId>,
            Option<ValueId>,
            Option<ValueId>,
            usize,
            u64,
            u64,
        ),
        (Arc<Vec<u8>>, String),
    )>,
    pages: Option<(Option<ValueId>, Vec<u64>)>,
    log: crate::log::LayoutMemo,
    /// The log's end the last output was made with (§642's line, or a
    /// fatal error's), for [`Build::terminal`].
    end: String,
    /// The files' texts ([`Build::files`]) by the `streams` value.
    #[allow(clippy::type_complexity)]
    files: Option<(Option<ValueId>, Arc<Vec<(String, String)>>)>,
    /// Those by the client's names ([`Build::files_shared`]), made of the
    /// list beside them, where a name is not the same.
    #[allow(clippy::type_complexity)]
    files_named: Option<(Arc<Vec<(String, String)>>, Arc<Vec<(String, String)>>)>,
}

/// The comments by line, and whether the environment lacks them.
type MarksState = (Vec<CommentMark>, bool);

impl Marks {
    fn get(&self) -> Vec<CommentMark> {
        self.0.locked().0.clone()
    }

    fn set(&self, ms: Vec<CommentMark>) {
        let mut m = self.0.locked();
        if m.0 != ms {
            *m = (ms, true);
        }
    }

    /// The `doc:mark:<id>` entries; the environment holds them from here.
    fn entries(&self, v: &Values) -> Vec<(Field, ValueId)> {
        let mut m = self.0.locked();
        m.1 = false;
        let collide = collisions(&m.0);
        m.0.iter()
            .map(|(_, h, c)| {
                let id = mark_id(*h, c, collide.contains(h));
                (v.field(&format!("{DOC_MARKS}{id:016x}")), v.str(c))
            })
            .collect()
    }

    /// Each comment's id and text ([`Marks::entries`] without a field
    /// or a value made); the environment holds them from here.
    fn ids(&self) -> FxHashMap<u64, Arc<str>> {
        let mut m = self.0.locked();
        m.1 = false;
        let collide = collisions(&m.0);
        m.0.iter()
            .map(|(_, h, c)| (mark_id(*h, c, collide.contains(h)), c.clone()))
            .collect()
    }

    /// Whether marks changed since the environment was set.
    fn dirty(&self) -> bool {
        self.0.locked().1
    }
}

/// The document's text as its tokens need it (spec-redesign §8: a unit's
/// value is its tokens, not its text): each comment's text after its
/// `%` replaced by a NUL and the comment's id ([`CommentMark`]), and the
/// comments (each its line, 1-based). Under the catcodes a document is read with (`\\` an
/// escape, `%` a comment) the tokens are the same, and a comment-only
/// edit changes no node. A run that reads a mark as text (`%` no
/// comment there, a verbatim's) puts the comment back in its line from
/// `doc:mark:<id>`, by the id its mark carries after the NUL
/// (`Run::splice_mark`): the tokens are TeX's either way.
/// `None` for a text this cannot mark (one holding NUL, or `^^`, which
/// can spell an escape or a `%`).
pub(crate) fn canonical_text(text: &str) -> Option<(String, Vec<CommentMark>)> {
    if has_raw_marks(text) {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let (mut marks, mut at) = (Vec::new(), Vec::new());
    canonical_lines(text, 0, &mut out, &mut marks, &mut at);
    fill_ids(&mut out, &at, &marks, &collisions(&marks));
    ids_hold(&marks).then_some((out, marks))
}

/// Whether the ids of `marks` ([`mark_id`], hashes) name one comment
/// each: two comments of one id would read each other's text. Where not,
/// the text is not marked ([`canonical_text`]'s `None`: its comments stay
/// where they are).
fn ids_hold(marks: &[CommentMark]) -> bool {
    let collide = collisions(marks);
    let mut by: FxHashMap<u64, &str> = FxHashMap::default();
    marks
        .iter()
        .all(|(_, h, c)| *by.entry(mark_id(*h, c, collide.contains(h))).or_insert(c) == &**c)
}

/// Whether `text` has what [`canonical_text`] cannot stand for (a NUL,
/// `^^`).
fn has_raw_marks(text: &str) -> bool {
    text.contains('\0') || text.contains("^^")
}

/// The line ends among eight bytes `w` (little-endian): the top bit of
/// each such byte set, exactly.
fn nl_mask(w: [u8; 8]) -> u64 {
    let x = u64::from_le_bytes(w) ^ 0x0a0a_0a0a_0a0a_0a0a;
    let t = (x & 0x7f7f_7f7f_7f7f_7f7f).wrapping_add(0x7f7f_7f7f_7f7f_7f7f);
    !(t | x | 0x7f7f_7f7f_7f7f_7f7f)
}

/// The number of line ends in `b`, eight bytes at a time.
fn newlines(b: &[u8]) -> usize {
    let (words, rest) = b.as_chunks::<8>();
    let n: usize = words
        .iter()
        .map(|w| nl_mask(*w).count_ones() as usize)
        .sum();
    n + rest.iter().map(|&c| usize::from(c == b'\n')).sum::<usize>()
}

/// Where the `k`-th line after byte `from` of `b` begins (past its `k`
/// line ends; `b.len()` if there are fewer), eight bytes at a time.
fn skip_lines(b: &[u8], from: usize, mut k: usize) -> usize {
    if k == 0 {
        return from;
    }
    let (words, rest) = b[from..].as_chunks::<8>();
    for (i, w) in words.iter().enumerate() {
        let mut m = nl_mask(*w);
        let c = m.count_ones() as usize;
        if c < k {
            k -= c;
            continue;
        }
        while k > 1 {
            m &= m - 1;
            k -= 1;
        }
        return from + i * 8 + (m.trailing_zeros() / 8) as usize + 1;
    }
    let base = from + words.len() * 8;
    for (i, &c) in rest.iter().enumerate() {
        if c == b'\n' {
            k -= 1;
            if k == 0 {
                return base + i + 1;
            }
        }
    }
    b.len()
}

/// The starts of `s`'s lines, eight bytes at a time.
fn line_starts(s: &str) -> Vec<usize> {
    let b = s.as_bytes();
    let mut v = vec![0];
    let (words, rest) = b.as_chunks::<8>();
    for (i, w) in words.iter().enumerate() {
        let mut m = nl_mask(*w);
        while m != 0 {
            v.push(i * 8 + (m.trailing_zeros() / 8) as usize + 1);
            m &= m - 1;
        }
    }
    let base = words.len() * 8;
    v.extend(
        rest.iter()
            .enumerate()
            .filter(|c| *c.1 == b'\n')
            .map(|c| base + c.0 + 1),
    );
    v
}

/// The culprit of a diagnostic as bytes of `text`, the file it is in,
/// where the line read so far is `text[ls..b]`: `message` names a key in
/// quotes (``Reference `x' on page 1 undefined``, ``File `x.tex' not
/// found``), the command whose argument holds the key on that line
/// (`\ref{x}`, `\cite[p.~3]{x,y}`, `\input{x}`; the key without its
/// extension too); it names a control sequence (``Paragraph ended before
/// \textbf was complete``), the last one read as a token since `from`
/// (the line's text node: a runaway argument began lines above); else a
/// written warning's (`written`) is the last control sequence read
/// (`\bfseries` before a font substitution). None found: none.
fn culprit(
    message: &str,
    text: &str,
    ls: usize,
    b: usize,
    from: usize,
    written: bool,
) -> Option<(usize, usize)> {
    let before = &text[ls..b];
    if let Some(key) = quoted(message) {
        let stem = key
            .rsplit_once('.')
            .map(|(s, _)| s)
            .filter(|s| !s.is_empty());
        if let Some((s, e)) =
            key_argument(before, key).or_else(|| stem.and_then(|s| key_argument(before, s)))
        {
            return Some((ls + s, ls + e));
        }
        // (on a line read before it: a command that looked ahead for a
        // trailing optional argument, fontspec's
        // `\newfontfamily\x{IPAexMincho}`, fails with TeX reading the
        // next line; the argument is the last one read that holds the
        // key. Only a LaTeX3 message's key, in double quotes: xparse's
        // commands read trailing optional arguments; LaTeX2e's (`\ref`,
        // `\cite`, `\input`, keys in `` `x' ``) end at their argument,
        // so their key on an earlier line is another command's)
        let read = &text[from.min(ls)..ls];
        if latex3_quoted(message) == Some(key)
            && let Some((s, e)) = key_argument(read, key)
        {
            return Some((from.min(ls) + s, from.min(ls) + e));
        }
    }
    if let Some(cs) = named_cs(message)
        && let Some(k) = last_cs_token(&text[from..b], &cs)
    {
        return Some((from + k, from + k + cs.len()));
    }
    if written {
        let t = before.trim_end();
        let n = trailing_cs(t);
        if n > 0 {
            return Some((ls + t.len() - n, ls + t.len()));
        }
    }
    None
}

/// Whether `message` is one TeX gives at the end of the text, with no
/// line read: §338's runaway ("File ended while scanning use of
/// \textbf") or §360's abort.
fn at_text_end(message: &str) -> bool {
    message.starts_with("File ended while scanning")
        || message == "*** (job aborted, no legal \\end found)"
}

/// Just after the first brace `text[from..]` leaves open, as its source
/// reads (`\{` and `\}` no braces, a comment read past to its line's
/// end): where a runaway argument or definition began.
fn runaway_open(text: &str, from: usize) -> Option<usize> {
    let b = text.as_bytes();
    let mut open: Vec<usize> = Vec::new();
    let mut i = from.min(b.len());
    while i < b.len() {
        match b[i] {
            b'\\' => {
                i += 1;
                if b.get(i).is_some_and(u8::is_ascii_alphabetic) {
                    while b.get(i).is_some_and(u8::is_ascii_alphabetic) {
                        i += 1;
                    }
                    continue;
                }
            }
            b'%' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'{' => open.push(i),
            b'}' => {
                open.pop();
            }
            _ => {}
        }
        i += 1;
    }
    open.first().map(|&k| k + 1)
}

/// Whether `message` is an error of a font not found: fontspec's (`The
/// font "X" cannot be found`), TeX's (`Font \\x="X" not loadable:
/// Metric (TFM) file or installed font not found`), NFSS's (`Font
/// TU/x/m/n/10 not found`).
fn font_not_found(message: &str) -> bool {
    (message.contains("font \"") && message.contains("cannot be found"))
        || message.contains("installed font not found")
        || (message.contains("LaTeX Error: Font ") && message.ends_with("not found."))
}

/// The text `m` quotes in double quotes, `LaTeX3`'s way, where it has
/// no key quoted TeX's way before it ([`quoted`]'s second choice).
fn latex3_quoted(m: &str) -> Option<&str> {
    if m.contains('`') && m.find('`') < m.find('"') {
        return None;
    }
    let i = m.find('"')?;
    let r = &m[i + 1..];
    let k = &r[..r.find('"')?];
    (!k.is_empty() && !k.contains('\n')).then_some(k)
}

/// The first text `m` quotes TeX's way (`` `x' ``), else in double
/// quotes (`LaTeX3`'s messages, fontspec's `The font "x" cannot be found`).
fn quoted(m: &str) -> Option<&str> {
    let tex = || {
        let i = m.find('`')?;
        let r = &m[i + 1..];
        let k = &r[..r.find('\'')?];
        (!k.is_empty() && !k.contains(['\n', '`'])).then_some(k)
    };
    let double = || {
        let i = m.find('"')?;
        let r = &m[i + 1..];
        let k = &r[..r.find('"')?];
        (!k.is_empty() && !k.contains('\n')).then_some(k)
    };
    tex().or_else(double)
}

/// Bytes of `before` of the command whose argument holds `key` (`{key}`,
/// one of `{a,key,b}`), the last on the line, from its control sequence
/// (over blanks, `*` and `[...]`; none: from the brace) to the argument's
/// closing brace.
fn key_argument(before: &str, key: &str) -> Option<(usize, usize)> {
    let (k, _) = before.rmatch_indices(key).find(|&(k, _)| {
        let lead = before[..k].trim_end_matches(' ');
        let after = before[k + key.len()..].trim_start_matches(' ');
        lead.ends_with(['{', ',']) && (after.is_empty() || after.starts_with(['}', ',']))
    })?;
    let open = before[..k].rfind('{')?;
    if before[open..k].contains('}') {
        return None;
    }
    let end = before[k + key.len()..]
        .find('}')
        .map_or(before.len(), |e| k + key.len() + e + 1);
    let mut p = open;
    loop {
        let t = before[..p].trim_end_matches([' ', '*']).len();
        if before[..t].ends_with(']')
            && let Some(o) = before[..t].rfind('[')
        {
            p = o;
            continue;
        }
        p = t;
        break;
    }
    let n = trailing_cs(&before[..p]);
    Some((if n > 0 { p - n } else { open }, end))
}

/// The control sequence `msg` names (`Paragraph ended before \textbf was
/// complete`), with its backslash.
fn named_cs(msg: &str) -> Option<String> {
    let i = msg.find('\\')?;
    let rest = &msg[i + 1..];
    let letters = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
    if letters > 0 {
        Some(format!("\\{}", &rest[..letters]))
    } else {
        rest.chars()
            .next()
            .filter(|c| !c.is_whitespace())
            .map(|c| format!("\\{c}"))
    }
}

/// [`last_cs_token`]'s first.
fn first_cs_token(text: &str, cs: &str) -> Option<usize> {
    let word = cs.len() > 2 || cs.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic);
    text.match_indices(cs)
        .find(|&(k, _)| {
            (!word || !text[k + cs.len()..].starts_with(|c: char| c.is_ascii_alphabetic()))
                && !text[..k].ends_with('\\')
        })
        .map(|(k, _)| k)
}

/// Where `cs` is last in `text` as a token: a control word not followed
/// by a letter, its backslash not escaped.
fn last_cs_token(text: &str, cs: &str) -> Option<usize> {
    let word = cs.len() > 2 || cs.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic);
    text.rmatch_indices(cs)
        .find(|&(k, _)| {
            (!word || !text[k + cs.len()..].starts_with(|c: char| c.is_ascii_alphabetic()))
                && !text[..k].ends_with('\\')
        })
        .map(|(k, _)| k)
}

/// The bytes of the control sequence `s` ends with (a control word, a
/// control symbol), 0 when it ends with none.
fn trailing_cs(s: &str) -> usize {
    let b = s.as_bytes();
    let n = b.len();
    let mut i = n;
    while i > 0 && b[i - 1].is_ascii_alphabetic() {
        i -= 1;
    }
    if i > 0 && i < n && b[i - 1] == b'\\' {
        return n - i + 1;
    }
    if n >= 2 && b[n - 2] == b'\\' && b[n - 1].is_ascii() {
        return 2;
    }
    0
}

#[cfg(test)]
mod key_set_tests {
    use super::*;

    /// The same definitions in another order give the same key set: a
    /// fold's run puts its fields in the order of their last definitions,
    /// which moves from one run to the next on the same text (biblatex's
    /// `.aux`, `\blx@prelim@lastcites@0` 14th of 104 keys in one run and
    /// 93rd in the next, and `\begin{document}` ran again on the key set
    /// at every edit, accl 25569). Two keys of one field, a file's errors,
    /// keep their order.
    #[test]
    fn a_key_set_is_in_the_order_of_its_fields() {
        let v = Values::new();
        let d = |f: &str, x: i64| (f.to_owned(), v.int(x));
        let a = [d("cs:b", 1), d("cs:a", 2), d("cs:c", 3)];
        let b = [d("cs:c", 3), d("cs:b", 1), d("cs:a", 2)];
        assert_eq!(key_set(&v, "f.aux", &a), key_set(&v, "f.aux", &b));
        let names =
            |x: ValueId| -> Vec<String> { list_of(&v, x).iter().map(|&k| str_of(&v, k)).collect() };
        assert_eq!(
            names(key_set(&v, "f.aux", &a)),
            [WRITTEN_KEY, "cs:a", "cs:b", "cs:c"]
        );
        let e = [d("rberr:2", 1), d("cs:a", 2), d("rberr:1", 3)];
        assert_eq!(
            names(key_set(&v, "f.aux", &e)),
            [WRITTEN_KEY, "cs:a", "rberr:2", "rberr:1"]
        );
    }
}

#[cfg(test)]
mod culprit_tests {
    use super::*;

    #[test]
    fn a_key_names_its_command() {
        let line = "See \\ref{nosuchlabel} here.";
        let b = line.find(" here").unwrap();
        let r = culprit(
            "LaTeX Warning: Reference `nosuchlabel' on page 1 undefined on input line 3.",
            line,
            0,
            b,
            0,
            true,
        );
        assert_eq!(r.map(|(s, e)| &line[s..e]), Some("\\ref{nosuchlabel}"));
        let line = "Cite \\cite[p.~3]{a, nosuchkey,b} and";
        let b = line.len();
        let r = culprit(
            "LaTeX Warning: Citation `nosuchkey' on page 1 undefined on input line 3.",
            line,
            0,
            b,
            0,
            true,
        );
        assert_eq!(
            r.map(|(s, e)| &line[s..e]),
            Some("\\cite[p.~3]{a, nosuchkey,b}")
        );
        let line = "Include \\input{nosuchfile}";
        let r = culprit(
            "LaTeX Error: File `nosuchfile.tex' not found.",
            line,
            0,
            line.len(),
            0,
            false,
        );
        assert_eq!(r.map(|(s, e)| &line[s..e]), Some("\\input{nosuchfile}"));
        // (the key on an earlier line: not on this one)
        let text = "a \\ref{x}\nb";
        assert_eq!(
            culprit("Reference `x' undefined", text, 10, 11, 0, false),
            None
        );
    }

    #[test]
    fn a_named_control_sequence_is_found_in_the_node() {
        let text = "Open \\textbf{never closed here.\n\n";
        let r = culprit(
            "Paragraph ended before \\textbf was complete",
            text,
            32,
            32,
            0,
            false,
        );
        assert_eq!(r.map(|(s, e)| &text[s..e]), Some("\\textbf"));
        // (not inside a longer name, not escaped)
        let text = "\\textbfx \\\\textbf \\textbf{} y";
        let r = culprit(
            "Paragraph ended before \\textbf was complete",
            text,
            0,
            text.len(),
            0,
            false,
        );
        assert_eq!(r, Some((18, 25)));
    }

    #[test]
    fn a_written_warning_falls_back_on_the_last_control_sequence() {
        let line = "Shape {\\fontshape{sc}\\bfseries ";
        let r = culprit(
            "LaTeX Font Warning: Font shape `OT1/cmr/bx/sc' undefined",
            line,
            0,
            line.len(),
            0,
            true,
        );
        assert_eq!(r.map(|(s, e)| &line[s..e]), Some("\\bfseries"));
        assert_eq!(
            culprit(
                "LaTeX Warning: Label(s) may have changed.",
                "x\\\\",
                0,
                3,
                0,
                true
            ),
            Some((1, 3))
        );
        assert_eq!(
            culprit(
                "LaTeX Warning: Label(s) may have changed.",
                "plain",
                0,
                5,
                0,
                true
            ),
            None
        );
        assert_eq!(
            culprit(
                "LaTeX Warning: Label(s) may have changed.",
                "plain \\x",
                0,
                8,
                0,
                false
            ),
            None
        );
    }
}

/// [`canonical_text`] of `new`, made in `canon` from that of `old` (the
/// text `canon` and its `marks` are made from): the lines where the
/// texts differ made again in place, the rest kept (each line's
/// canonical form is its own; the marks after them renumbered). The new
/// marks, and the range of `canon` replaced, `(start, old end, new end)`;
/// `None` (`canon` untouched) where a comment's line made again or gone
/// has the text before its `%` of a line kept, and that text now names
/// one comment where it named more, or more where it named one: the
/// kept line's id changes ([`mark_id`]), the whole text is made again.
fn canonical_splice(
    old: &str,
    canon: &mut String,
    marks: &[CommentMark],
    new: &str,
    ends: Option<(usize, usize)>,
) -> Option<(Vec<CommentMark>, (usize, usize, usize))> {
    let (o, n) = (old.as_bytes(), new.as_bytes());
    let (p, s) = ends.unwrap_or_else(|| byte_ends(o, n));
    canonical_lines_splice(old, canon, marks, new, p, s)
}

/// The lengths of the prefix and the suffix `o` and `n` share (not
/// overlapping), compared a block at a time.
#[must_use]
pub fn byte_ends(o: &[u8], n: &[u8]) -> (usize, usize) {
    const B: usize = 4096;
    // (the bytes both begin and end with, a block at a time)
    let mut p = 0;
    let m = o.len().min(n.len());
    while p + B <= m && o[p..p + B] == n[p..p + B] {
        p += B;
    }
    while p < m && o[p] == n[p] {
        p += 1;
    }
    let mut s = 0;
    let room = m - p;
    while s + B <= room && o[o.len() - s - B..o.len() - s] == n[n.len() - s - B..n.len() - s] {
        s += B;
    }
    while s < room && o[o.len() - 1 - s] == n[n.len() - 1 - s] {
        s += 1;
    }
    // (at a character's start in both, for texts: two characters that
    // differ only in their last UTF-8 byte, a Latin-1 file's é and è, share
    // its first; a range from inside one cuts no text. A figure replaced by
    // a JPG of its size, cut as a document's text, stopped the engine:
    // "byte index 303 is not a char boundary")
    let inside = |b: &[u8], i: usize| b.get(i).is_some_and(|&c| c & 0xC0 == 0x80);
    while p > 0 && (inside(o, p) || inside(n, p)) {
        p -= 1;
    }
    while s > 0 && inside(o, o.len() - s) {
        s -= 1;
    }
    (p, s)
}

/// [`canonical_splice`] where `old` and `new` share `p` bytes at their
/// start and `s` at their end.
fn canonical_lines_splice(
    old: &str,
    canon: &mut String,
    marks: &[CommentMark],
    new: &str,
    p: usize,
    s: usize,
) -> Option<(Vec<CommentMark>, (usize, usize, usize))> {
    let (o, n) = (old.as_bytes(), new.as_bytes());
    // (whole lines: from the start of the line the first difference is
    // on to the end of the line the last one is on)
    let t0 = std::time::Instant::now();
    let ls = n[..p]
        .iter()
        .rposition(|&c| c == b'\n')
        .map_or(0, |k| k + 1);
    // (the end: a line's end in both texts. Where the changed bytes end
    // after a newline in the new text only, the old line goes on into
    // the suffix: an Enter typed inside a line, "a b" made "a\nb", ends
    // the new range after the "a\n" it made while the old one, "a", ends
    // mid-line; cut there, the old lines counted none, the canonical
    // splice inserted "a\n" before the whole old line, and the document
    // read that line's start twice, Grail's \ac{cgra} counted 4 times
    // in a watch where a cold build counts 3)
    let q = n.len() - s;
    let q_old = o.len() - s;
    let line_end = |b: &[u8], k: usize| k == 0 || k == b.len() || b[k - 1] == b'\n';
    let le = if line_end(n, q) && line_end(o, q_old) {
        q
    } else {
        n[q..]
            .iter()
            .position(|&c| c == b'\n')
            .map_or(n.len(), |k| q + k + 1)
    };
    let le_old = le + o.len() - n.len();
    let old_lines = newlines(&o[ls..le_old]);
    // (those lines in the canonical text: the same lines, by number;
    // without comments it is the text itself)
    // (by number: a line's blanks at its end are not in the canonical
    // text, nor a comment's text)
    let first = newlines(&o[..ls]);
    let cb = canon.as_bytes();
    let cs = skip_lines(cb, 0, first);
    let ce = if le_old == o.len() {
        cb.len()
    } else {
        skip_lines(cb, cs, old_lines)
    };
    crate::timeline::note(
        &format!("canonical: the lines found ({} bytes)", le - ls),
        t0.elapsed(),
    );
    let t0 = std::time::Instant::now();
    let mut out = String::with_capacity(le - ls + 16);
    let (mut mid, mut at) = (Vec::new(), Vec::new());
    canonical_lines(&new[ls..le], 0, &mut out, &mut mid, &mut at);
    // (the changed lines' marks numbered from their first line's)
    let lift = u32::try_from(first).unwrap_or(u32::MAX);
    for m in &mut mid {
        m.0 = m.0.saturating_add(lift);
    }
    // (the marks of the lines kept, and of those made again or gone)
    let lo = u32::try_from(first).unwrap_or(u32::MAX);
    let hi = u32::try_from(first + old_lines).unwrap_or(u32::MAX);
    // (the marks: before the lines, theirs made again, after them moved)
    let new_lines = newlines(&n[ls..le]);
    let shift = |l: u32| -> u32 {
        let l = i64::from(l) + i64::try_from(new_lines).unwrap_or(0)
            - i64::try_from(old_lines).unwrap_or(0);
        u32::try_from(l).unwrap_or(u32::MAX)
    };
    let mut ms: Vec<CommentMark> = marks.iter().filter(|m| m.0 <= lo).cloned().collect();
    ms.extend(mid.iter().cloned());
    ms.extend(
        marks
            .iter()
            .filter(|m| m.0 > hi && le_old < o.len())
            .map(|(l, h, c)| (shift(*l), *h, c.clone())),
    );
    // (a line kept whose text before its `%` is that of a comment made
    // again or gone keeps its id while that text names more than one
    // comment before and after, or one alone both times ([`mark_id`]);
    // where that changed, the whole text again)
    let kept: phitex_defuse::FxHashSet<u64> = marks
        .iter()
        .filter(|m| m.0 <= lo || m.0 > hi)
        .map(|m| m.1)
        .collect();
    let shared: Vec<u64> = marks
        .iter()
        .filter(|m| m.0 > lo && m.0 <= hi)
        .chain(&mid)
        .map(|m| m.1)
        .filter(|h| kept.contains(h))
        .collect();
    let collide = collisions(&ms);
    if !shared.is_empty() {
        let before = collisions(marks);
        if shared
            .iter()
            .any(|h| before.contains(h) != collide.contains(h))
        {
            return None;
        }
    }
    if !ids_hold(&ms) {
        return None;
    }
    fill_ids(&mut out, &at, &mid, &collide);
    canon.replace_range(cs..ce, &out);
    crate::timeline::note("canonical: spliced in place", t0.elapsed());
    Some((ms, (cs, ce, cs + out.len())))
}

/// [`canonical_text`]'s lines of `text`, the first numbered `first`
/// (from 0), onto `out` and `marks`.
fn canonical_lines(
    text: &str,
    first: usize,
    out: &mut String,
    marks: &mut Vec<CommentMark>,
    at: &mut Vec<usize>,
) {
    // (only a line with a `%` or blanks at its end can change: the lines
    // between two such lines are copied at once)
    let b = text.as_bytes();
    let (mut copied, mut ls, mut n) = (0, 0, first);
    while ls < b.len() {
        let le = text[ls..].find('\n').map_or(b.len(), |k| ls + k);
        let body = &text[ls..le];
        if body.contains('%') || blanks_at_end(body).is_some() {
            out.push_str(&text[copied..ls]);
            canonical_line(body, n, out, marks, at);
            copied = le;
        }
        n += 1;
        ls = le + 1;
    }
    out.push_str(&text[copied..]);
}

/// Where the spaces web2c's `input_line` drops from line `body` (its end
/// not in it) begin and end, if it has any, among the carriage returns it
/// drops with them ([`crate::input::Line::of_str`]): the first dropped
/// byte and the end of the last space. Tabs stay.
fn blanks_at_end(body: &str) -> Option<(usize, usize)> {
    let b = body.as_bytes();
    let mut e = b.len();
    while e > 0 && b[e - 1] == b'\r' {
        e -= 1;
    }
    let mut f = e;
    while f > 0 && matches!(b[f - 1], b' ' | b'\r') {
        f -= 1;
    }
    (f < e).then_some((f, e))
}

/// [`canonical_lines`] of one line `body` (its end not in it), line `n`
/// (0-based) of the text.
fn canonical_line(
    body: &str,
    n: usize,
    out: &mut String,
    marks: &mut Vec<CommentMark>,
    at: &mut Vec<usize>,
) {
    let b = body.as_bytes();
    let mut i = 0;
    let mut cut = None;
    while i < b.len() {
        match b[i] {
            // (a control symbol's character, or a control word's first
            // letter: never a comment)
            b'\\' => i += 2,
            b'%' => {
                cut = Some(i);
                break;
            }
            _ => i += 1,
        }
    }
    match cut {
        Some(k) if k + 1 < body.len() => {
            out.push_str(&body[..=k]);
            out.push('\0');
            // (its id's place, [`fill_ids`])
            at.push(out.len());
            out.push_str("0000000000000000");
            // (the comment as web2c's `input_line` keeps it: the
            // line's end, then its trailing blanks removed, §31)
            let c = body[k + 1..].trim_end_matches([' ', '\r', '\n']);
            marks.push((
                u32::try_from(n + 1).unwrap_or(u32::MAX),
                prefix_hash(&body[..k]),
                Arc::from(c),
            ));
        }
        // (TeX reads the line without its blanks at the end: a trailing
        // space typed or taken away changes no node)
        _ => match blanks_at_end(body) {
            Some((f, e)) => {
                out.push_str(&body[..f]);
                out.push_str(&body[e..]);
            }
            None => out.push_str(body),
        },
    }
}

/// A text as TeX reads a file: every line ends (§31).
fn as_file(text: &str) -> std::borrow::Cow<'_, str> {
    if text.is_empty() || text.ends_with('\n') {
        std::borrow::Cow::Borrowed(text)
    } else {
        std::borrow::Cow::Owned(format!("{text}\n"))
    }
}

/// Whether a file the prelude read is TeX text worth harvesting (fonts,
/// encodings and maps are not).
fn is_tex_text(name: &str) -> bool {
    let base = name.rsplit('/').next().unwrap_or(name);
    match base.rsplit_once('.') {
        None => true,
        Some((_, ext)) => matches!(
            ext,
            "tex" | "ltx" | "sty" | "cls" | "def" | "fd" | "clo" | "cfg" | "ini" | "dtx" | "ldf"
        ),
    }
}

/// The definitions the prelude's text and the files it read make, in
/// load order (the format's recorded reads, in the order it read them):
/// the format's macros, which the hints bound a document's calls with
/// ([`crate::hints`]). Harvested once per prelude key (a text pass, no
/// evaluation), for a prelude evaluated here or imported from bytes.
fn prelude_defs(c: &Cached, prelude: Option<&str>, finder: &Finder) -> Defs {
    static C: OnceLock<Mutex<FxHashMap<[u8; 32], Defs>>> = OnceLock::new();
    if let Some(d) = c.defs.get() {
        return d.clone();
    }
    let cache = C.get_or_init(|| Mutex::new(FxHashMap::default()));
    if let Some(d) = cache.locked().get(&c.key) {
        let _ = c.defs.set(d.clone());
        return d.clone();
    }
    // (as the exported prelude kept them: its key covers the text, every
    // file read and this build of the harvest, `engine_identity`)
    if let Some(d) = c
        .defs_bytes
        .as_deref()
        .and_then(pass::Definitions::from_bytes)
    {
        let d: Defs = Arc::new(d);
        let _ = c.defs.set(d.clone());
        cache.locked().insert(c.key, d.clone());
        return d;
    }
    let t0 = std::time::Instant::now();
    let mut defs = pass::Definitions::new();
    let mut order: Vec<u32> = Vec::new();
    if let Some(p) = prelude {
        defs.harvest(p, crate::hints::kind_of(p, pass::FileKind::Package), 0);
        order.push(0);
    }
    for (k, (name, h, _, _)) in c.reads.iter().enumerate() {
        if *h == [0; 32] || !is_tex_text(name) {
            continue;
        }
        let Some((_, bytes)) = finder(name) else {
            continue;
        };
        let text = latin1(&bytes);
        let file = u32::try_from(k + 1).unwrap_or(u32::MAX);
        let kind = crate::hints::kind_of(&text, pass::FileKind::from_path(name));
        defs.harvest(&text, kind, file);
        order.push(file);
    }
    defs.set_load_order(&order);
    if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
        eprintln!(
            "prelude definitions: {} names from {} files in {:?}",
            defs.len(),
            order.len(),
            t0.elapsed()
        );
    }
    let d: Defs = Arc::new(defs);
    let _ = c.defs.set(d.clone());
    cache.locked().insert(c.key, d.clone());
    d
}

/// The cached prelude of text key `key` still good under the finder, or
/// the files stale entries read (to supply up front).
impl Options {
    /// The finder the prelude reads its files with.
    fn prelude_finder(&self) -> &Finder {
        self.prelude_finder.as_ref().unwrap_or(&self.finder)
    }
}

/// The check of a format given as bytes ([`cached_prelude`]), running
/// beside the build's start, and whether that format was the fallback
/// ([`Options::prelude_fallback`]). The build's own: two builds in one
/// process never take each other's.
struct FormatCheck {
    holds: crate::exec::Beside<bool>,
    fallback: bool,
}

impl FormatCheck {
    /// Whether the format still has every file it read as the finder
    /// gives it now.
    fn holds(self) -> bool {
        self.holds.join().unwrap_or(false)
    }
}

fn cached_prelude(
    key: u64,
    digest: &[u8; 32],
    opts: &Options,
) -> Result<(Arc<Cached>, Option<FormatCheck>), Vec<String>> {
    let finder = opts.prelude_finder();
    let candidates: Vec<Arc<Cached>> = env_cache()
        .locked()
        .get(&key)
        .map(|cs| {
            cs.iter()
                .filter(|c| c.text_digest == *digest)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let t0 = std::time::Instant::now();
    let take = |b: &[u8]| {
        deserialise(b)
            .filter(|c| c.text_key == key && c.text_digest == *digest)
            .map(Arc::new)
    };
    // (the given format, else the fallback, asked now: a format that is
    // another prelude's, or none, is as good as stale)
    let mut fallback = false;
    let given = opts.prelude_bytes.as_deref().and_then(take).or_else(|| {
        let f = opts.prelude_fallback.as_ref()?;
        fallback = true;
        f().as_deref().and_then(take)
    });
    if crate::exec::prof_flag!("PHITEX_TEX_TIME") && opts.prelude_bytes.is_some() {
        eprintln!(
            "format deserialise: {:?} ({} bytes, {})",
            t0.elapsed(),
            opts.prelude_bytes.as_ref().map_or(0, Vec::len),
            if given.is_some() {
                "accepted"
            } else {
                "rejected"
            }
        );
    }
    // (a format read from the cache is taken at once, its files found and
    // hashed on a thread of their own beside the job's start; the build
    // takes the answer before its first evaluation, `format_holds`)
    if let Some(c) = given {
        let (finder, cc, keys) = (finder.clone(), c.clone(), opts.content_key.clone());
        let h = crate::exec::thread(move || {
            let t1 = std::time::Instant::now();
            let fresh = cc
                .reads
                .iter()
                .all(|(n, h, p, key)| read_holds(&finder, keys.as_ref(), n, h, p, key));
            if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
                eprintln!(
                    "format check: {} files found and hashed in {:?} ({}, beside the start)",
                    cc.reads.len(),
                    t1.elapsed(),
                    if fresh { "fresh" } else { "stale" }
                );
            }
            fresh
        });
        return Ok((c, Some(FormatCheck { holds: h, fallback })));
    }
    let mut known: Vec<String> = Vec::new();
    for c in candidates {
        let t1 = std::time::Instant::now();
        // (the files found, read and hashed on the pool)
        let mut ex = crate::exec::Coarse(crate::exec::threads(opts.threads));
        let fresh = crate::exec::map_on(&mut ex, c.reads.len(), &|k| {
            let (n, h, p, key) = &c.reads[k];
            read_holds(finder, opts.content_key.as_ref(), n, h, p, key)
        })
        .into_iter()
        .all(|x| x);
        if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
            eprintln!(
                "format check: {} files found and hashed in {:?} ({})",
                c.reads.len(),
                t1.elapsed(),
                if fresh { "fresh" } else { "stale" }
            );
        }
        if fresh {
            return Ok((c, None));
        }
        // (a stale cache entry still names the files the prelude reads)
        for (n, _, _, _) in &c.reads {
            if !known.contains(n) {
                known.push(n.clone());
            }
        }
    }
    Err(known)
}

/// INITEX's state, and the prelude's on top of it: a format, `\dump`
/// ending it (or its text's end). Cached by the prelude's text, and good
/// while every file it read is what the finder gives now.
// (its phases timed and measured inline, PHITEX_TEX_TIME)
#[allow(clippy::too_many_lines)]
fn prelude_env(prelude: Option<&str>, opts: &Options) -> (Arc<Cached>, Option<FormatCheck>) {
    // (a XeTeX format is another format: its INITEX is XeTeX's)
    let tag: u64 = if opts.xetex.is_some() {
        0x58_6554_6558
    } else {
        7
    };
    let src = prelude.map_or_else(Vec::new, |p| {
        let mut b = p.as_bytes().to_vec();
        b.push(0);
        b.extend_from_slice(opts.prelude_jobname.as_bytes());
        b
    });
    let key = phitex_defuse::hash_bytes(tag, &src);
    // (what a prelude found under `key` is compared by)
    let text_digest = {
        let mut b = tag.to_le_bytes().to_vec();
        b.extend_from_slice(&src);
        phitex_codecs::sha256::sha256(&b)
    };
    let key = if prelude.is_none() && opts.xetex.is_none() {
        0
    } else {
        key
    };
    let t_start = std::time::Instant::now();
    let time = crate::exec::prof_flag!("PHITEX_TEX_TIME");
    let known = match cached_prelude(key, &text_digest, opts) {
        Ok(c) => {
            if time {
                eprintln!(
                    "prelude: cached ({:?} to find and check it)",
                    t_start.elapsed()
                );
            }
            return c;
        }
        Err(known) => known,
    };
    // (made here: the host says so while it is, `Progress::on_format`;
    // INITEX's bare state, no prelude, is no format: not told)
    if let (Some(p), Some(_)) = (&opts.progress, prelude) {
        p.note_format(false);
    }
    let t_check = t_start.elapsed();
    let m_check = mem_mb();
    let finder = opts.prelude_finder();
    let mut g = Graph::new(
        opts.time_limit,
        opts.threads,
        opts.stuck_after,
        opts.memory_limit,
    );
    if let Some(x) = &opts.xetex {
        let _ = g.ops.xe.set(x.clone());
    }
    if let Some(h) = &opts.pic_hook {
        let _ = g.ops.pic_hook.set(h.clone());
    }
    if let Some(n) = opts.cut_min {
        g.ops.cut_min.store(n, std::sync::atomic::Ordering::Relaxed);
    }
    g.ops.fin_predict.store(
        opts.finisher_predictions,
        std::sync::atomic::Ordering::Relaxed,
    );
    let unit = g.eng.new_unit();
    // the files a previous build of this prelude read, supplied before
    // the first evaluation: no run stops on them, no round per file
    for n in &known {
        g.supply(finder, n);
    }
    if !known.is_empty() {
        g.absorb_provided();
        let env = g.environment(false);
        let env: Vec<(Field, ValueId)> = (env).into_iter().collect();
        env_trace(&g.eng, &env);
        g.push_env(env);
    }
    let t_supply = t_start.elapsed();
    let m_supply = mem_mb();
    let mut m_settle = m_supply;
    let mut t_settle = t_supply;
    let mut diags = Vec::new();
    let mut env: Vec<(String, ValueId)> = crate::val::initex(g.eng.values(), opts.xetex.is_some());
    for (name, x) in &env {
        let f = g.eng.values().field(name);
        g.eng.set_environment([(f, *x)]);
    }
    if let Some(p) = prelude {
        {
            let v = g.eng.values();
            let (f, x) = (v.field("jobname"), v.str(&opts.prelude_jobname));
            g.eng.set_environment([(f, x)]);
        }
        // (the prelude's own slices: INITEX knows no definitions yet)
        g.push_text(unit, &as_file(p), None);
        // the point the prelude's final bindings are read at
        let end = g.eng.push(unit, g.mark, Vec::new());
        let mut stats = Stats::default();
        let t0 = std::time::Instant::now();
        g.settle(unit, finder, &mut stats, false, &mut phitex_defuse::NoEdits);
        if time {
            eprintln!("prelude settle {:?}", t0.elapsed());
        }
        diags = prelude_diagnostics(&g, unit, &as_file(p), finder);
        t_settle = t_start.elapsed();
        m_settle = mem_mb();
        env = final_bindings(&g, unit, end, env);
        // (the order the prelude's fonts were loaded in, by key: the
        // first numbers of a document's fonts, [`FONT_ORDER`])
        let v = g.eng.values();
        let order = font_order(v, g.eng.acc_value(unit, v.field(crate::pdfout::XPAGES)));
        env.retain(|(k, _)| k != FONT_ORDER);
        env.push((
            FONT_ORDER.to_owned(),
            v.list(order.into_iter().map(|k| v.int(k)).collect()),
        ));
    }
    let t_bindings = t_start.elapsed();
    let m_bindings = mem_mb();
    let v = g.eng.values();
    let e = Arc::new(crate::fmtenv::FormatEnv::of(v, &env));
    if time {
        eprintln!(
            "prelude: freshness check {t_check:?}, supply known files {:?}, run (settle) {:?}, final bindings {:?}, export {:?}; {} bindings",
            t_supply.checked_sub(t_check).unwrap_or_default(),
            t_settle.checked_sub(t_supply).unwrap_or_default(),
            t_bindings.checked_sub(t_settle).unwrap_or_default(),
            t_start
                .elapsed()
                .checked_sub(t_bindings)
                .unwrap_or_default(),
            e.len()
        );
        let m_export = mem_mb();
        eprintln!(
            "prelude memory (MB resident/peak): before {m_check:?}, after supply {m_supply:?}, after the run {m_settle:?}, after final bindings {m_bindings:?}, after export {m_export:?}"
        );
    }
    // (each file it read by its digest, found again: what the prelude is
    // checked against in a later session)
    let reads: Vec<Read> = g
        .reads
        .iter()
        .map(|(n, h)| {
            let f = finder(n);
            // (one changed since the build read it: a digest no file has
            // and no stat, so the prelude is never found fresh)
            match &f {
                Some(_) if *h != 0 && file_hash(f.as_ref()) == *h => {
                    let (p, key) = located_key(opts.content_key.as_ref(), n, f.as_ref());
                    (n.clone(), file_digest(f.as_ref()), p, key)
                }
                _ if *h == 0 => (n.clone(), [0; 32], String::new(), Vec::new()),
                _ => (n.clone(), [0xff; 32], String::new(), Vec::new()),
            }
        })
        .collect();
    let c = Arc::new(Cached {
        defs_bytes: None,
        defs: OnceLock::new(),
        key: prelude_key_of(&text_digest, &reads),
        text_key: key,
        text_digest,
        reads,
        env: e,
        errors: g.eval_errors.clone(),
        diags,
    });
    if c.errors.is_empty() {
        env_cache().locked().entry(key).or_default().push(c.clone());
    }
    (c, None)
}

/// The name a diagnostic in the prelude's own text carries (its
/// `\\input`s carry their files' names).
pub const PRELUDE_NAME: &str = "(format)";

/// Where in `text` (a file's text as a `Build` holds it: one character a
/// byte of the file) the units `units` of a line TeX read from byte
/// `from` end: as many of its characters as the units were read from
/// ([`crate::xetex::source_width`]: XeTeX's units are the bytes decoded,
/// `xe`). A diagnostic's column counts units; past a byte above 127 on
/// its line, XeTeX's count is short of the file's, and the place it gave
/// was early on the line or inside a character (the whole document's
/// first line then).
fn column_in(text: &str, from: usize, units: &[u32], xe: bool) -> usize {
    let mut from = from.min(text.len());
    while !text.is_char_boundary(from) {
        from -= 1;
    }
    let rest = &text[from..];
    let src: Vec<u32> = rest
        .chars()
        .take(4 * units.len() + 3)
        .map(u32::from)
        .collect();
    let n = crate::xetex::source_width(&src, units, xe);
    from + rest.chars().take(n).map(char::len_utf8).sum::<usize>()
}

/// The length (bytes) of the control sequence `t` begins with (`\\`
/// and a name of letters, or one character).
fn cs_len(t: &str) -> usize {
    let name = t
        .get(1..)
        .map_or(0, |r| r.bytes().take_while(u8::is_ascii_alphabetic).count());
    if name > 0 {
        1 + name
    } else {
        t.chars().take(2).map(char::len_utf8).sum()
    }
}

/// Bytes as a `Build`'s text holds them: one character a byte.
fn tex_chars(b: &[u8]) -> String {
    b.iter().map(|&c| char::from(c)).collect()
}

/// Part of a line of a `Build`'s text as TeX's context shows it: its
/// bytes (one character each) read as UTF-8 where they are, so a
/// context shows the line's characters, not one character a byte.
fn shown(t: &str) -> std::borrow::Cow<'_, str> {
    if t.is_ascii() || t.chars().any(|c| u32::from(c) > 0xFF) {
        return t.into();
    }
    let b: Vec<u8> = t
        .chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect();
    match String::from_utf8(b) {
        Ok(s) => s.into(),
        Err(_) => t.into(),
    }
}

/// TeX's errors in the prelude (`text`, its own text) at their places:
/// the file and line, TeX's context (§318), as [`Build::diagnostics`]
/// places a document's.
#[allow(clippy::too_many_lines)]
fn prelude_diagnostics(g: &Graph, unit: UnitId, text: &str, finder: &Finder) -> Vec<Diagnostic> {
    let v = g.eng.values();
    let xe = g.ops.xe.get().is_some();
    let entries = g
        .eng
        .acc_value(unit, v.field("diags"))
        .map(|s| v.seq_to_vec(s))
        .unwrap_or_default();
    let mut out = Vec::new();
    for e in entries {
        let xs = list_of(v, e);
        let int = |i: usize| xs.get(i).map_or(0, |&x| int_of(v, x));
        // (TeX's errors only: the engine's own checks are not the format's)
        if int(0) != 1 {
            continue;
        }
        let message = xs.get(1).map(|&x| str_of(v, x)).unwrap_or_default();
        let loc = usize::try_from(int(6)).unwrap_or(0);
        // (the column a count of the line's units: as many of its
        // characters as they were read from, [`column_in`])
        let units: Vec<u32> = xs
            .get(5)
            .map(|&x| str_of(v, x))
            .unwrap_or_default()
            .chars()
            .take(loc)
            .map(u32::from)
            .collect();
        let width = |t: &str, b: usize| {
            let e = column_in(t, b, &units, xe);
            t.get(b.min(e)..e).map_or(loc, |r| r.chars().count())
        };
        let name = xs
            .get(2)
            .filter(|&&n| n != ValueId::UNIT)
            .map(|&n| str_of(v, n));
        // (the file's characters are its bytes; the prelude's own text
        // is its characters)
        // (a line of the prelude's text read from its chunks: its byte by
        // its chunk and line in it, `crate::chunks`)
        let chunked = name
            .as_deref()
            .filter(|&n| n == crate::chunks::PLACE)
            .and_then(|_| {
                crate::chunks::line_start(
                    &g.ini,
                    text,
                    u64::from_ne_bytes(int(7).to_ne_bytes()),
                    u32::try_from(int(3)).unwrap_or(u32::MAX),
                )
            });
        let (file, chars, at): (String, Vec<char>, usize) = match name {
            _ if let Some(b) = chunked => {
                let at = text
                    .get(..b.min(text.len()))
                    .map_or(0, |t| t.chars().count())
                    + width(text, b);
                (PRELUDE_NAME.to_owned(), text.chars().collect(), at)
            }
            Some(n) if n != DOC_NAME && n != crate::chunks::PLACE && int(3) >= 0 => {
                let bytes = finder(n.trim_start_matches("./"))
                    .map(|(_, b)| b)
                    .unwrap_or_default();
                // (the line's place a byte of the text one character per
                // byte of the file makes, [`crate::run::FileRest::line_at`]:
                // its characters before it counted)
                let t = latin1(&bytes);
                let b = usize::try_from(int(3)).unwrap_or(0);
                let at = t.get(..b.min(t.len())).map_or(0, |h| h.chars().count()) + width(&t, b);
                (n, t.chars().collect(), at)
            }
            _ => {
                let chars: Vec<char> = text.chars().collect();
                let at = if int(3) >= 0 {
                    let b = usize::try_from(int(3)).unwrap_or(0);
                    text.get(..b.min(text.len()))
                        .map_or(0, |t| t.chars().count())
                        + width(text, b)
                } else {
                    0
                };
                (PRELUDE_NAME.to_owned(), chars, at)
            }
        };
        let ci = at.min(chars.len());
        let line = chars[..ci].iter().filter(|&&c| c == '\n').count() + 1;
        let ls = chars[..ci]
            .iter()
            .rposition(|&c| c == '\n')
            .map_or(0, |k| k + 1);
        let le = chars[ci..]
            .iter()
            .position(|&c| c == '\n')
            .map_or(chars.len(), |k| ci + k);
        let before: String = chars[ls..ci].iter().collect();
        let after: String = chars[ci..le]
            .iter()
            .collect::<String>()
            .trim_end_matches('\r')
            .to_owned();
        // (the culprit: an undefined name the one just read; else the
        // command whose argument holds the key the message names, on
        // this line or one read before it, [`culprit`])
        let (start, end) = if message == "Undefined control sequence" {
            let s = before
                .rfind('\\')
                .map_or(ci, |k| ls + before[..k].chars().count());
            (s, ci)
        } else {
            let t: String = chars[..ci].iter().collect();
            let at = |k: usize| chars[..k].iter().map(|c| c.len_utf8()).sum::<usize>();
            culprit(&message, &t, at(ls), t.len(), 0, false).map_or((ci, ci), |(s, e)| {
                (t[..s].chars().count(), t[..e].chars().count())
            })
        };
        // (the diagnostic's line the culprit's; TeX's in the context)
        let place_line = if start < ls {
            chars[..start].iter().filter(|&&c| c == '\n').count() + 1
        } else {
            line
        };
        let lead = format!("l.{line} ");
        let context = format!(
            "{lead}{before}\n{}{after}",
            " ".repeat(lead.len() + before.chars().count())
        );
        out.push(Diagnostic {
            file,
            range: (start, end),
            line: place_line,
            severity: Severity::Error,
            message,
            context,
            help: None,
        });
    }
    out
}

/// The prelude's bindings at its end (`end`, the mark after its text):
/// the INITEX ones `env`, each field it defines bound to its final
/// value instead (open files and the PDF writer's state are not
/// dumped).
fn final_bindings(
    g: &Graph,
    unit: UnitId,
    end: NodeId,
    mut env: Vec<(String, ValueId)>,
) -> Vec<(String, ValueId)> {
    let v = g.eng.values();
    let defs_f = v.field("defs");
    let mut seen = phitex_defuse::FxHashSet::default();
    // (each name's last binding replaces its earlier one, which keeps
    // its place empty: the order is the one remove-then-push gives)
    let mut at: phitex_defuse::FxHashMap<String, usize> = env
        .iter()
        .enumerate()
        .map(|(k, (n, _))| (n.clone(), k))
        .collect();
    let mut slots: Vec<Option<(String, ValueId)>> = env.drain(..).map(Some).collect();
    let t0 = std::time::Instant::now();
    let z = std::time::Duration::ZERO;
    let (mut t_name, mut t_reach, mut t_value) = (z, z, z);
    let mut raw = 0usize;
    let acc = g.eng.acc_value(unit, defs_f).map(|d| v.seq_to_vec(d));
    let t_acc = t0.elapsed();
    if let Some(ls) = acc {
        for l in ls {
            for n in list_of(v, l) {
                raw += 1;
                if !seen.insert(n) {
                    continue;
                }
                let f = Field(n);
                let t = std::time::Instant::now();
                let name = field_name(v, f);
                t_name += t.elapsed();
                // open files are not dumped
                // nor is the PDF writer's state (pdfTeX dumps no objects)
                if [
                    "wopen:",
                    "write:",
                    "file:",
                    "read:",
                    "pdf:formfonts",
                    "pdf:imagefiles",
                ]
                .iter()
                .any(|p| name.starts_with(p))
                {
                    continue;
                }
                let t = std::time::Instant::now();
                let d = g.eng.reaching_def(end, f);
                t_reach += t.elapsed();
                let t = std::time::Instant::now();
                let x = d.and_then(|d| g.eng.def_value(d, f));
                t_value += t.elapsed();
                if let Some(x) = x {
                    if let Some(k) = at.insert(name.clone(), slots.len()) {
                        slots[k] = None;
                    }
                    slots.push(Some((name, x)));
                }
            }
        }
    }
    if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
        eprintln!(
            "final bindings: defs fold {t_acc:?}, {raw} entries, {} fields; names {t_name:?}, reaching_def {t_reach:?}, def_value {t_value:?}, total {:?}",
            seen.len(),
            t0.elapsed()
        );
    }
    slots.into_iter().flatten().collect()
}

/// The process's resident and peak resident memory now, in MB
/// (`PHITEX_TEX_TIME`'s phase lines), from `/proc/self/status` (zeros
/// elsewhere).
pub(crate) fn mem_mb() -> (u64, u64) {
    let t = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let kb = |k: &str| {
        t.lines()
            .find_map(|l| l.strip_prefix(k))
            .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
            .unwrap_or(0)
            / 1024
    };
    (kb("VmRSS:"), kb("VmHWM:"))
}

/// How bad a [`Diagnostic`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// TeX's error (`! ...` in the log, in TeX's error count).
    Error,
    Warning,
    /// The engine's own check (a hint's regime violated, an undeclared
    /// definition): not TeX's error, counted apart; it decides neither
    /// the output nor the exit status.
    Diagnostic,
}

/// A message about the document, at a place in one of its files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// The file: the document's name, or an `\input` file's path.
    pub file: String,
    /// Bytes of that file.
    pub range: (usize, usize),
    /// The line of `range.0`, from 1.
    pub line: usize,
    pub severity: Severity,
    pub message: String,
    /// TeX's two-line context (§318): the line up to the error point,
    /// then the rest of it below.
    pub context: String,
    pub help: Option<String>,
}

/// A build's diagnostics kept with the evaluation and text they are of
/// ([`Build::diagnostics`]).
type DiagsKept = ((u64, usize), Vec<Diagnostic>);

/// A build's number among the process's ([`Build::settled_key`]).
fn next_serial() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A document built on the graph, kept for edits.
#[allow(clippy::struct_excessive_bools)]
pub struct Build {
    g: Graph,
    unit: UnitId,
    opts: Options,
    /// The nodes of the text, with their keys.
    nodes: Vec<(u64, NodeId, Src)>,
    /// A format's text's chunks as the environment has them
    /// (`crate::chunks`): its node reads its lines from them.
    ini: crate::chunks::Chunks,
    /// The lines of the text before each node's, as the environment
    /// gives them (`dline:<node>`, [`dlines_of`]).
    dlines: FxHashMap<u64, i64>,
    dvi: NodeId,
    /// The first node after the text's (the writer): new text nodes go
    /// before it, also when the text has none left.
    end: NodeId,
    prelude: Arc<Cached>,
    /// What the last build or edit ran.
    pub stats: Stats,
    /// Where new texts come from ([`Options::edits`]).
    edits: EditSender,
    /// The pages' hashes the callback last saw.
    settled: Vec<u64>,
    /// Whether the job's text is a document's ([`is_doc`]).
    doc: bool,
    /// The document's text last applied (`edit_file` applies it again
    /// when a file sliced into it changed): its canonical text
    /// ([`canonical_text`]) while `canon`.
    text: String,
    /// Whether `text` is the document's canonical text.
    canon: bool,
    /// The text `text` is the canonical text of, while `canon`.
    raw: Option<Arc<str>>,
    /// The output and the pages as last asked, by the values they come
    /// from (asked again with those unchanged: given again, not made).
    memo: Mutex<OutMemo>,
    /// `text`'s line starts, made when a diagnostic asks and kept
    /// through edits (`Absorb` moves them).
    lines: Mutex<Option<Vec<usize>>>,
    /// The diagnostics placed by the last [`Build::diagnostics`], by
    /// their entry, place and line ([`diag_key`]): an edit places only
    /// the entries it made or moved (a viewer asks after each edit; a
    /// document of thousands of LaTeX errors placed them all again).
    diag_memo: Mutex<FxHashMap<u64, Diagnostic>>,
    /// The diagnostics last made ([`Build::diagnostics`]) and the
    /// evaluations settled (`settles`) and text length they were made at
    /// (the text moves only in an evaluation settled): a build that settled nothing since (`r` with nothing
    /// changed) gives them again, not made anew (Grail: 279, 1.7 ms).
    diags_last: Mutex<Option<DiagsKept>>,
    /// Evaluations settled (`Build::settle` past its nothing-to-settle).
    settles: u64,
    /// This build's number among the process's ([`Build::settled_key`]).
    serial: u64,
    /// The document's units and their analyses ([`Incr`]).
    incr: Incr,
    /// Whether a package load ran in the last evaluation: only then do
    /// the loads' records change (`crate::pkgrec`; a record is only a
    /// load's run's), so only then are they merged and stored.
    loads_ran: bool,
    /// The recorded nodes that ran whose records are not merged yet
    /// ([`Build::merge_due`]).
    recs_due: std::sync::Mutex<phitex_defuse::FxHashSet<u64>>,
    /// Files changed ([`Build::stage_file`]) not evaluated yet: the next
    /// [`Build::absorb_pending`] evaluates them with the text sent, one
    /// evaluation (its stats the nodes both ran).
    staged: bool,
    /// The job's bindings with this process's date, where a loaded build
    /// had only its date move ([`Build::reask_environment`]): pushed at
    /// the start of the next evaluation that runs for another change, its
    /// readers re-asked then; until then the saved build's date holds and
    /// a reopened document whose sources did not change runs nothing.
    date_due: Option<Vec<(Field, ValueId)>>,
    /// Whether the build has evaluated (its cold build done).
    evaluated: bool,
    /// Glyph origins' memos ([`Build::page_origins`]), shared with the
    /// captures of them ([`Build::origins_capture`]).
    origins: Arc<crate::origins::State>,
    /// Files staged ([`Build::stage_file`]), for [`Build::origins_key`].
    stages: u64,
    /// The text nodes' spans ([`Build::spans_named`]) by the
    /// [`Build::origins_key`] they were made at.
    #[allow(clippy::type_complexity)]
    spans_memo: Mutex<Option<(u64, Arc<[crate::origins::SpanRow]>)>>,
}

impl Drop for Build {
    /// The files its link made go with it ([`crate::assemble::forget_linked`]).
    fn drop(&mut self) {
        crate::assemble::forget_linked(self.g.eng.values().instance());
    }
}

impl Build {
    /// A cold build of `document` after `prelude` (`None`: INITEX).
    #[must_use]
    pub fn new(prelude: Option<&str>, document: &str) -> Build {
        Build::with(Options::default(), prelude, document)
    }

    /// [`Build::new`] with options.
    ///
    /// # Panics
    ///
    /// If the engine reports an evaluation error (a cycle).
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn with(opts: Options, prelude: Option<&str>, document: &str) -> Build {
        let opts = opts.inward();
        // (its lines as web2c's `input_line` ends them, a CR alone too)
        let crs = crate::expand::cr_lines(document);
        let document = crs.as_deref().unwrap_or(document);
        let t0 = std::time::Instant::now();
        // the package loads' records (`crate::pkgrec`); a load never seen
        // runs optimistically under speculation
        // (the document nodes' records, the document's own, beside them)
        let mut recs = crate::pkgrec::parse(&opts.pkgrec);
        recs.extend(crate::pkgrec::parse(&opts.noderec));
        let loads = Arc::new(crate::pkgrec::LoadHints::new(
            recs,
            opts.pkgrec_source.clone(),
            opts.finder.clone(),
            opts.speculation != Speculation::Off,
            opts.pkg_predict,
        ));
        if let Some(s) = &opts.pkgmemo_source {
            let _ = loads.memo_source.set(Arc::clone(s));
        }
        if opts.threads != Some(1) && opts.pkg_predict && is_doc(prelude, document) {
            loads.read_ahead(document);
        }
        // (the format beside the document's graph, which is made of nothing
        // of it: the graph on a thread of its own where the build has more
        // than one, the format here, where the first runs find what it
        // left warm)
        let format = || {
            let (cached, check) = prelude_env(prelude, &opts);
            let t_env = t0.elapsed();
            let defs = prelude_defs(&cached, prelude, opts.prelude_finder());
            crate::timeline::note("the format loaded (its environment)", t_env);
            crate::timeline::note(
                "the format's definitions",
                t0.elapsed().saturating_sub(t_env),
            );
            (cached, check, defs)
        };
        let graph = || {
            let g = Graph::new(
                opts.time_limit,
                opts.threads,
                opts.stuck_after,
                opts.memory_limit,
            );
            // (from here on, the values the loads' kept runs define: the
            // nodes' predictions hand them out as they are made,
            // `push_text`)
            loads.warm(&g.eng, g.threads);
            g
        };
        let (mut g, (cached, check, defs)) =
            if crate::exec::THREADED && crate::exec::threads(opts.threads) > 1 {
                std::thread::scope(|s| {
                    let g = std::thread::Builder::new()
                        .stack_size(phitex_defuse::WORKER_STACK)
                        .spawn_scoped(s, graph)
                        .expect("a thread");
                    let f = format();
                    match g.join() {
                        Ok(g) => (g, f),
                        Err(e) => std::panic::resume_unwind(e),
                    }
                })
            } else {
                let f = format();
                (graph(), f)
            };
        if let Some(p) = &opts.progress {
            p.note_format(true);
        }
        let t1 = t0.elapsed();
        let env = cached.env.clone();
        crate::timeline::lap("engine: the format loaded, the graph made");
        if let Some(x) = &opts.xetex {
            let _ = g.ops.xe.set(x.clone());
        }
        if let Some(h) = &opts.pic_hook {
            let _ = g.ops.pic_hook.set(h.clone());
        }
        if let Some(n) = opts.cut_min {
            g.ops.cut_min.store(n, std::sync::atomic::Ordering::Relaxed);
        }
        g.ops.fin_predict.store(
            opts.finisher_predictions,
            std::sync::atomic::Ordering::Relaxed,
        );
        g.ops
            .origins
            .store(opts.origins, std::sync::atomic::Ordering::Relaxed);
        g.ops
            .node_rec
            .store(opts.node_records, std::sync::atomic::Ordering::Relaxed);
        g.ops
            .one_build
            .store(opts.one_build, std::sync::atomic::Ordering::Relaxed);
        (*g.ops.out_ok.locked()).clone_from(&opts.out_name_ok);
        if let Some(s) = &opts.analyses {
            let _ = g.ops.hints.store.set(s.clone());
        }
        {
            let mut t = g.ops.tool_opts.locked();
            t.bibtex.clone_from(&opts.bibtex);
            t.mktex.clone_from(&opts.mktex);
            t.shell_hook.clone_from(&opts.shell_hook);
            t.shell_commands.clone_from(&opts.shell_commands);
        }
        g.shell_cap = opts.shell_passes;
        g.tool_finder.clone_from(&opts.tool_finder);
        if let Some(p) = &opts.progress {
            g.watch = crate::exec::Watch::new(g.threads, Some(p.clone()));
        }
        let unit = g.eng.new_unit();
        crate::timeline::lap("engine: the graph set up");
        // (the files the format read are not supplied up front: a run
        // reading one gets it from the provider in place, `Graph::provide`,
        // and one no run reads is never read, hashed or made a value)
        g.guesses(&opts);
        crate::timeline::lap("engine: the guesses (read-back keys)");
        // (a document's nodes hold its canonical text, [`canonical_text`],
        // unless it has none: a comment-only edit changes no node)
        let canon_text = (is_doc(prelude, document))
            .then(|| canonical_text(document))
            .flatten();
        let g_canon = canon_text.is_some();
        let text = match canon_text {
            Some((t, ms)) => {
                g.marks.set(ms);
                t
            }
            None => document.to_owned(),
        };
        crate::timeline::lap("engine: the canonical text");
        // (the files the job writes and reads back are loop-backs the
        // `\openout` that opens them declares, `Run::written_decl`: a read
        // before it runs again on the loop-back)
        {
            g.absorb_provided();
            let env = g.environment(opts.fixpoint);
            let env: Vec<(Field, ValueId)> = (env).into_iter().collect();
            env_trace(&g.eng, &env);
            g.push_env(env);
        }
        crate::timeline::lap("engine: the environment pushed");
        // (the values the job made of the format's nodes: each once)
        let made = Arc::new(env.made());
        *g.ops
            .fmt_made
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(made.clone());
        job_env(&mut g, unit, &env, &made, &opts);
        // (the writers' start, with the format's glyph table, made now
        // beside the job: `crate::pdfout::warm_g2u`)
        if let Some(t) = env.get(g.eng.values(), "pdf:glyphtounicode", &made) {
            crate::pdfout::warm_g2u(g.eng.values(), t);
        }
        // §1337: `\everyjob`, before the job's first line
        let every = env.get(g.eng.values(), "param:everyjob", &made);
        if let Some(t) = every {
            let v = g.eng.values();
            let toks = crate::val::toks_of(v, Some(t));
            if !toks.is_empty() {
                let frame = v.list(vec![v.str("t"), crate::val::toks_value(v, &toks)]);
                let args = vec![v.list(vec![frame]), v.int(1)];
                let exec = g.ops.exec;
                g.eng.push(unit, exec, args);
            }
        }
        *g.ops.defs.locked() = defs.clone();
        let doc = is_doc(prelude, document);
        g.loads = Some(loads);
        if let (Some(l), Some(b)) = (&g.loads, &g.env_base) {
            let _ = l.memos.base.set(Arc::clone(b));
            l.alone
                .store(g.threads <= 1, std::sync::atomic::Ordering::Relaxed);
        }
        // (the loads' predictions, asked by the engine per load node)
        g.ops
            .pkg_loads
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone_from(&g.loads);
        crate::timeline::lap("engine: the job's environment, the loads' records");
        // (`PHITEX_SEEDS_IN=<file>`, a measure: an earlier build's seeds,
        // asked by each node made in the first evaluation,
        // docs/spec-settled-checks.md §1)
        if doc
            && let Some(ix) = crate::exec::env_str!("PHITEX_SEEDS_IN")
                .and_then(|p| std::fs::read(p).ok())
                .and_then(crate::seeds::index)
        {
            g.eng
                .set_seeds(Some(Box::new(move |v: &Values, k: u64| ix.seed(v, k))));
        }
        // (whether the text's nodes are given an earlier build's states)
        let mut started = false;
        // (`PHITEX_STARTS_IN=<file>`, a measure: the states an earlier
        // build's nodes started from, each checked once)
        if doc
            && let Some(ix) = crate::exec::env_str!("PHITEX_STARTS_IN")
                .and_then(|p| std::fs::read(p).ok())
                .and_then(crate::seeds::index)
        {
            let given = ix.starts(g.eng.values());
            let mut all = given.starts;
            // (`PHITEX_STARTS_FINALS=1`: its loop-back values alone)
            if crate::exec::env_flag!("PHITEX_STARTS_FINALS") {
                all.clear();
            }
            if !crate::exec::env_flag!("PHITEX_STARTS_NOFINALS") {
                g.eng.set_finals(given.finals);
            }
            if !crate::exec::env_flag!("PHITEX_STARTS_NOIDS") {
                g.eng.set_ids(&given.ids.0, given.ids.1);
                // (they name nodes by those ids)
                if g.ops.syms.counts() == (0, 0) {
                    g.ops.syms.restore(given.syms);
                }
            }
            started = !all.is_empty();
            let held = all.values().cloned().collect();
            g.eng.set_starts(
                Box::new(move |e, _, op, args| all.get(&e.seed_key(op, args)).cloned()),
                held,
            );
        }
        g.eng.set_unseeded(
            crate::seeds::UNSEEDED
                .iter()
                .map(|&p| p.to_owned())
                .collect(),
        );
        let (nodes, incr) = g.push_document(unit, &text, defs, doc);
        // (one that begins no document has no guide: seen in its text, not in
        // its nodes', 11 ms for para4000's)
        if doc && guided(g.threads, started) && text.contains("\\begin{document}") {
            g.guide(&nodes);
        }
        // (the lines before each node's text: a run reads a line of a
        // node's text from them, `dline:<node>`)
        let mut dlines = FxHashMap::default();
        if doc {
            let env: Vec<(Field, ValueId)> = dline_changes(
                g.eng.values(),
                &mut dlines,
                dlines_of(&as_file(&text), &nodes),
            )
            .into_iter()
            .filter_map(|(f, x)| x.map(|x| (f, x)))
            .collect();
            g.eng.set_environment(env);
        }
        // (the pages: the first page step, where the text ends: it folds
        // the pieces' profiles to its page's fire and places the page's
        // finisher and the next step, `crate::pages::Pages`; new text
        // pieces go before the mark it follows. It is placed by a node
        // where the text begins, right before the text's first piece (not
        // after it: the pieces split off that piece stand before its next
        // sibling, and the page loop started only after them, the text
        // there reading what the first page's routine had not yet left):
        // the steps run beside the text, not after the last block of it; on one thread so TeX's own order holds, a page's
        // routine before the text after it, which reads what the routine
        // left (LaTeX's `\@freelist` after a marginpar: run after the
        // text, each routine ran all the text after it again))
        let steps = g.eng.push(unit, g.mark, Vec::new());
        match nodes.first() {
            Some(&(_, first, _)) => {
                let v = g.eng.values();
                let args = crate::pages::kick_args(v, steps, first);
                g.eng.insert_before(first, g.ops.kick, args);
            }
            _ => {
                g.eng.push(unit, g.ops.pages, Vec::new());
            }
        }
        // (the files' node, then the link and the end node: new text
        // pieces go before all three; the files' node, whose run gives the
        // loop-backs, before the link and the end node, which run once
        // the loop-backs settle (`final_only`): no range it reads holds
        // them)
        let files_op = g.files_op;
        let files = g.eng.push(unit, files_op, Vec::new());
        g.eng.push(unit, g.link, Vec::new());
        let dvi = g.eng.push(unit, g.dvi, Vec::new());
        let _ = files;
        let end = steps;
        crate::timeline::lap("engine: the link, end and files nodes");
        // (a format whose files changed since it was cached: the
        // fallback taken, else the prelude built again)
        if let Some(c) = check {
            let fallback = c.fallback;
            if !c.holds() {
                crate::timeline::lap("engine: the cached format stale");
                return Build::with(
                    Options {
                        prelude_bytes: if fallback {
                            None
                        } else {
                            opts.prelude_fallback.as_ref().and_then(|f| f())
                        },
                        prelude_fallback: None,
                        ..opts
                    },
                    prelude,
                    document,
                );
            }
        }
        crate::timeline::lap("engine: the format's check taken");
        let edits = opts.edits.clone().unwrap_or_default();
        let ini = std::mem::take(&mut g.ini);
        let mut b = Build {
            g,
            unit,
            opts,
            nodes,
            ini,
            dlines,
            dvi,
            end,
            prelude: cached,
            incr,
            stats: Stats::default(),
            edits,
            settled: Vec::new(),
            doc,
            text,
            canon: g_canon,
            raw: g_canon.then(|| Arc::from(document)),
            memo: Mutex::default(),
            lines: Mutex::default(),
            diag_memo: Mutex::default(),
            diags_last: Mutex::default(),
            settles: 0,
            serial: next_serial(),
            loads_ran: false,
            recs_due: std::sync::Mutex::default(),
            staged: false,
            date_due: None,
            evaluated: false,
            origins: Arc::default(),
            stages: 0,
            spans_memo: Mutex::new(None),
        };
        b.settle();
        if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
            eprintln!(
                "time: prelude {t1:?}, document {:?}",
                t0.elapsed().checked_sub(t1).unwrap()
            );
        }
        b
    }

    /// `PHITEX_READERS=1`: after a settle, the fields most nodes read,
    /// each with its readers, the nodes in all, and where the reads found
    /// it (the environment, or the nodes defining it).
    fn dump_readers(&self) {
        if !crate::exec::obs_flag!("PHITEX_READERS") {
            return;
        }
        let eng = &self.g.eng;
        let mut todo: Vec<NodeId> = self.nodes.iter().map(|(_, n, _)| *n).collect();
        todo.extend([self.end, self.dvi]);
        let mut seen = phitex_defuse::FxHashSet::default();
        // field -> (readers, reads from the environment, definers)
        let mut by: FxHashMap<String, (usize, usize, phitex_defuse::FxHashSet<String>)> =
            FxHashMap::default();
        while let Some(n) = todo.pop() {
            if !seen.insert(n.raw()) {
                continue;
            }
            todo.extend(eng.children(n));
            let mut mine = phitex_defuse::FxHashSet::default();
            for l in eng.debug_reads(n).lines() {
                let Some((name, rest)) = l.split_once(" (") else {
                    continue;
                };
                let from = rest
                    .split_once("): from ")
                    .map_or("?", |(_, r)| r.split(' ').next().unwrap_or("?"));
                let e = by.entry(name.to_owned()).or_default();
                if mine.insert(name.to_owned()) {
                    e.0 += 1;
                }
                if from == "env" {
                    e.1 += 1;
                } else {
                    e.2.insert(from.to_owned());
                }
            }
        }
        let mut rows: Vec<_> = by.into_iter().collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.1.0));
        for (f, (readers, env, defs)) in rows.iter().take(60) {
            let mut d: Vec<&String> = defs.iter().collect();
            d.sort();
            d.truncate(4);
            eprintln!(
                "readers: {f} read by {readers} of {} nodes; {env} reads from the environment, {} definers {d:?}",
                seen.len(),
                defs.len()
            );
        }
    }

    /// `PHITEX_CLAIMS=<text>`: the debugging dump after a settle.
    fn dump_claims(&self) {
        // `PHITEX_CLAIMS=<text>`: the nodes whose slice holds the text,
        // their claims and their descendants' (a debugging dump)
        if let Some(want) = crate::exec::obs_str!("PHITEX_CLAIMS") {
            fn dump(eng: &Engine, v: &Values, n: NodeId, depth: usize) {
                let Some(i) = eng.node_info(n) else { return };
                let a = i
                    .args
                    .first()
                    .map(|&x| v.render(x).chars().take(60).collect::<String>())
                    .unwrap_or_default();
                let claimed: Vec<String> = eng
                    .claimed(n)
                    .iter()
                    .map(|&c| {
                        eng.node_info(c)
                            .and_then(|ci| ci.args.first().map(|&x| v.render(x)))
                            .map_or_else(
                                || "?".to_owned(),
                                |t| t.chars().take(30).collect::<String>(),
                            )
                    })
                    .collect();
                eprintln!(
                    "{}{} {:?} {} claims {:?}",
                    "  ".repeat(depth),
                    n.raw() % 100_000,
                    i.state,
                    a,
                    claimed
                );
                if depth < 4 {
                    for c in eng.children(n) {
                        dump(eng, v, c, depth + 1);
                    }
                }
            }
            let v = self.g.eng.values();
            let eng = &self.g.eng;
            for (_, n, src) in &self.nodes {
                if src.text(&self.text).contains(want) {
                    dump(eng, v, *n, 0);
                }
            }
        }
    }

    /// The text nodes' offsets in the document, for the progress (an
    /// edit of a long document keeps the last ones: a place shown while
    /// it runs is off by the edit's length at most, and the map is not
    /// made again for every edit).
    fn progress_offsets(&mut self) {
        if self.g.watch.offsets.is_empty() || self.nodes.len() < 4096 {
            let mut offsets = FxHashMap::with_capacity_and_hasher(
                self.nodes.len(),
                std::hash::BuildHasherDefault::default(),
            );
            for (_, n, src) in &self.nodes {
                let Src::Doc(s, _) = *src;
                offsets.insert(n.raw(), u64::try_from(s).unwrap_or(0));
            }
            self.g.watch.offsets = Arc::new(offsets);
        }
    }

    /// The loads' records as the evaluation left them: a load inserted
    /// by a later edit uses them. A record is what a load's run left
    /// (`crate::pkgrec::entry`), so an evaluation in which no load ran
    /// leaves the merged records as they were.
    fn merge_load_records(&mut self) {
        // (the records of the nodes whose run was recorded in it: the
        // others' are merged already)
        let mut ran: phitex_defuse::FxHashSet<u64> =
            std::mem::take(&mut *self.g.ops.rec_ran.locked())
                .into_iter()
                .collect();
        ran.extend(self.g.ops.pkg_log.locked().iter().map(|r| r.0));
        self.loads_ran = !ran.is_empty();
        self.recs_due
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(ran);
    }

    /// The records of the nodes that ran, merged with the rest: when they
    /// are asked for (stored, saved, or an edit about to run on them), not
    /// at the evaluation's end. A record holds every definition's value
    /// written out, 40 ms for acmart's class, which the build that made it
    /// does not need.
    fn merge_due(&self) {
        let ran = std::mem::take(&mut *self.recs_due.locked());
        if !ran.is_empty()
            && let Some(l) = &self.g.loads
        {
            let fresh = self.fresh_records(|n, _| ran.contains(&n));
            crate::timeline::lap("engine: the loads' records decoded");
            l.merge(fresh);
            crate::timeline::lap("engine: the loads' records merged");
        }
    }

    /// What the clean build's evaluation left that nothing names dropped:
    /// off its wall, once it has been told of, before the build is saved or
    /// evaluated again.
    pub fn tidy(&self) {
        self.g.tidy();
    }

    /// `PHITEX_TEX_TIME`: the evaluation's phases (ends `t_before`,
    /// `t_apply`, `t_settle` from its start `t_all`) and the sizes.
    fn note_edit_phases(
        &self,
        t_all: std::time::Instant,
        t_before: std::time::Duration,
        t_apply: std::time::Duration,
        t_settle: std::time::Duration,
    ) {
        eprintln!(
            "edit phases: before the apply (offsets, inputs) {t_before:?}, apply (intake, hint pass, slice-key diff, engine replace/insert/remove: `edit apply`) {:?}, settle (`settle phases`) {:?}, after (stats, guesses kept) {:?}",
            t_apply.saturating_sub(t_before),
            t_settle.saturating_sub(t_apply),
            t_all.elapsed().saturating_sub(t_settle)
        );
        let (nodes, units, values) = self.sizes();
        let (node, use_) = (std::mem::size_of::<phitex_defuse::NodeInfo>(), 0);
        let rss = format!("{} kB", rss_kb());
        eprintln!(
            "sizes: {nodes} live nodes ({node} B), {units} live units, {values} values (use {use_} B), rss {rss}"
        );
    }

    /// The pages whose hash changed since last told, to the
    /// `on_page_settled` callback.
    fn tell_settled_pages(&mut self) {
        if let Some(cb) = self.opts.on_page_settled.clone() {
            let pages = self.pages();
            for (k, &h) in pages.iter().enumerate() {
                if self.settled.get(k) != Some(&h) {
                    cb(k, h, self.stats.version);
                }
            }
            self.settled = pages;
        }
    }

    /// Whether an evaluation now has nothing to do, after one that ended
    /// without an evaluation error: no file staged, and the text waiting,
    /// if one does, the text the nodes hold. Its version taken, the
    /// result the last one's, no node run, no output made again: `r` in
    /// a watch with nothing changed, an editor saving files unchanged
    /// ([`Build::stage_file`] stages none of them). The stats say so.
    fn nothing_to_settle(&mut self) -> bool {
        if self.staged || !self.evaluated || !self.g.eval_errors.is_empty() {
            return false;
        }
        let v = if self.edits.pending() {
            let (raw, text, canon) = (self.raw.as_deref(), self.text.as_str(), self.canon);
            let same = |t: &str| match raw {
                Some(r) => r == t,
                None => !canon && text == t,
            };
            match self.edits.take_if_same(same) {
                Some((t, v)) => {
                    // (the sender's next hint is against this text: kept
                    // as the one the canonical text is of)
                    if self.raw.is_some() {
                        self.raw = Some(t);
                    }
                    v
                }
                None => return false,
            }
        } else {
            self.stats.version
        };
        let last = std::mem::take(&mut self.stats);
        self.stats = Stats {
            version: last.version.max(v),
            live: last.live,
            threads: last.threads,
            ..Stats::default()
        };
        self.loads_ran = false;
        crate::timeline::lap("engine: nothing changed, no evaluation");
        true
    }

    #[allow(clippy::too_many_lines)]
    fn settle(&mut self) {
        if self.nothing_to_settle() {
            return;
        }
        self.merge_due();
        self.tidy();
        // (a loaded build's date, kept while nothing else changed: this
        // evaluation runs, so its date is now the job's)
        if let Some(job) = self.date_due.take() {
            self.g.job = job;
            let env = self.g.environment(self.opts.fixpoint);
            self.g.push_env_as(env, true);
        }
        self.settles += 1;
        self.staged = false;
        let t_all = std::time::Instant::now();
        self.progress_offsets();
        self.g
            .watch
            .progress
            .keep_ships(|n| self.g.eng.is_live(NodeId::from_raw(n)));
        self.g.watch.progress.begin();
        // (the pages streamed in this evaluation or not: the pages' PDF
        // sides run as their pages ship, or once the loop-backs settle)
        let streaming = self.g.watch.progress.streaming();
        self.g
            .ops
            .stream
            .store(streaming, std::sync::atomic::Ordering::Relaxed);
        // (the commands' objects kept for the pages streamed only while
        // they are: an evaluation that streams none keeps none)
        if !streaming {
            *self
                .g
                .ops
                .stream_objs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                crate::pdfout::StreamObjs::default();
        }
        *self
            .g
            .ops
            .watch
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(self.g.watch.clone());
        crate::timeline::lap("engine: the nodes' offsets (progress)");
        let mut stats = Stats::default();
        self.g.queries = std::mem::take(&mut self.g.staged_queries);
        self.g.ops.pkg_log.locked().clear();
        self.g.ops.rec_ran.locked().clear();
        let loads = self.g.loads.clone();
        let mut absorb = Absorb {
            edits: &self.edits,
            nodes: &mut self.nodes,
            exec: self.g.ops.exec,
            hints: self.g.ops.hints.clone(),
            end: self.end,
            incr: self.doc.then_some(&mut self.incr),
            unchanged: None,
            text: &mut self.text,
            raw: &mut self.raw,
            lines: &self.lines,
            canon: &mut self.canon,
            marks: self.g.marks.clone(),
            loads: loads.as_deref(),
            applied: 0,
            dlines: &mut self.dlines,
            ini: &mut self.ini,
            progress: self.g.watch.progress.clone(),
        };
        let t_before = t_all.elapsed();
        crate::timeline::lap("engine: the edit's inputs");
        // a text sent before the evaluation starts is the one it is for
        if let Some(v) = phitex_defuse::EditSource::absorb(&mut absorb, &self.g.eng) {
            self.g.eng.set_version(v);
        }
        let t_apply = t_all.elapsed();
        self.evaluated = true;
        // (the speculation window: the clean build's evaluation alone, an
        // edit's never, docs/spec-window.md)
        self.g
            .eng
            .set_spec_window(self.opts.spec_window && self.settles == 1);
        // (the first-read wait: the clean build's evaluation alone, the
        // window on or not, docs/spec-window.md, First reads)
        self.g.eng.set_first_read_wait(self.settles == 1);
        self.g.ops.spec_window.store(
            self.opts.spec_window && self.settles == 1,
            std::sync::atomic::Ordering::Release,
        );
        self.g.tidy_later = self.settles == 1;
        self.g.settle(
            self.unit,
            &self.opts.finder,
            &mut stats,
            self.opts.fixpoint,
            &mut absorb,
        );
        // (`PHITEX_WINDOW_LOG`: the window as the evaluation left it)
        if self.opts.spec_window && self.settles == 1 && crate::exec::env_flag!("PHITEX_WINDOW_LOG")
        {
            let (w, held, halved, doubled, first) = self.g.eng.window_stats();
            eprintln!(
                "window: width {w} places, {held} runs held, {halved} halvings, {doubled} doublings, {first} first reads waited"
            );
        }
        // (a text taken last that changed nothing: the result is for it)
        let t_settle = t_all.elapsed();
        if let Some(v) = absorb.unchanged {
            stats.version = stats.version.max(v);
        }
        stats.live = self.g.eng.live_nodes();
        crate::timeline::lap("engine: live nodes counted");
        self.pkg_stats(&mut stats);
        crate::timeline::lap("engine: package load stats");
        self.merge_load_records();
        crate::timeline::lap("engine: package load records merged");
        self.audit_live();
        crate::timeline::lap("engine: the gone nodes' audits dropped");
        self.stats = stats;
        if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
            self.note_edit_phases(t_all, t_before, t_apply, t_settle);
        }
        self.dump_claims();
        self.dump_readers();
        crate::timeline::lap("engine: the edit's phases noted");
        // (the pages streamed that do not stand as told withdrawn, before
        // the build is in: `Progress::withdraw_gone`)
        if streaming {
            self.g
                .watch
                .progress
                .withdraw_gone(|n| self.g.eng.is_live(NodeId::from_raw(n)));
        }
        self.tell_settled_pages();
        crate::timeline::lap("engine: the pages settled told");
        // (a debug or observe build stops on a defect of the settled
        // line, not on a run's it does not keep: `Run::order_after_pages`)
        if cfg!(any(debug_assertions, feature = "observe"))
            && let Some(d) = self.diagnostics().into_iter().find(|d| {
                d.severity == Severity::Diagnostic
                    && d.message.starts_with(crate::pages::PAGES_OBJECTS_DEFECT)
            })
        {
            panic!("{}:{}: {}", d.file, d.line, d.message);
        }
    }

    /// A handle to send this build new texts from another thread
    /// ([`EditSender`]); a text it sends while an edit or the cold
    /// build runs is taken by that evaluation.
    #[must_use]
    pub fn edit_sender(&self) -> EditSender {
        self.edits.clone()
    }

    /// How many symbols of the deferred counters this build's engine has
    /// numbered, of each kind (`crate::defer::SymTable`): the register
    /// symbols and the derived names. A symbol's control sequence name is
    /// its kind's and its number's, so the names the process holds for
    /// them are those below the most any engine numbered.
    #[doc(hidden)]
    #[must_use]
    pub fn symbols_numbered(&self) -> (u32, u32) {
        self.g.ops.syms.counts()
    }

    /// The version of the text the last result is for ([`EditSender`];
    /// 0: the text the build began with).
    #[must_use]
    pub fn version(&self) -> u64 {
        self.stats.version
    }

    /// Builds the latest text sent, if one waits that no evaluation took:
    /// whether there was one.
    pub fn absorb_pending(&mut self) -> bool {
        if !self.edits.pending() && !self.staged {
            return false;
        }
        self.settle();
        true
    }

    /// What the build runs now, readable from another thread while
    /// [`Build::with`] or [`Build::edit`] runs (the CLI polls it).
    #[must_use]
    pub fn progress(&self) -> Arc<crate::exec::Progress> {
        self.g.watch.progress.clone()
    }

    /// The engine's live nodes, the build's units (one) and the values
    /// in its table.
    #[must_use]
    pub fn sizes(&self) -> (usize, usize, usize) {
        (self.g.eng.live_nodes(), 1, self.g.eng.values().len())
    }

    /// The document changed to `text`: the nodes whose slices differ are
    /// replaced, inserted or removed, and the graph re-evaluated.
    pub fn edit(&mut self, text: &str) {
        self.merge_due();
        let crs = crate::expand::cr_lines(text);
        let text = crs.as_deref().unwrap_or(text);
        let t0 = std::time::Instant::now();
        self.stats.last = RunReport::default();
        let _ = self.edits.send(text);
        self.settle();
        if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
            eprintln!("time: edit {:?}", t0.elapsed());
        }
    }

    /// Whether the engine is XeTeX, whose names are the client's
    /// (`crate::names`).
    fn xe(&self) -> bool {
        self.opts.xetex.is_some()
    }

    /// TeX's name or message `s` as the client's.
    fn host_name(&self, s: String) -> String {
        match names::to_host(self.xe(), &s) {
            std::borrow::Cow::Borrowed(_) => s,
            std::borrow::Cow::Owned(h) => h,
        }
    }

    /// The client's name `name` as TeX's: the name a run asked for, that
    /// this build gave the client ([`Build::reads`]), else its bytes.
    fn tex_name(&self, name: &str) -> String {
        let t = names::to_tex(self.xe(), name);
        // (a name that is no UTF-8 was given as its characters)
        let asked = |n: &str| {
            self.g.queries.iter().any(|q| q.0 == n) || self.g.tool_reads.iter().any(|q| q.0 == n)
        };
        if *t != *name && asked(name) && !asked(&t) {
            return name.to_owned();
        }
        t.into_owned()
    }

    /// Diagnostics as the client reads them: their file's name, and the
    /// names in what they say.
    fn diagnostics_out(&self, mut ds: Vec<Diagnostic>) -> Vec<Diagnostic> {
        if !self.xe() {
            for d in &mut ds {
                for s in [&mut d.file, &mut d.message, &mut d.context]
                    .into_iter()
                    .chain(&mut d.help)
                {
                    if !s.is_ascii() {
                        *s = names::to_host(false, s).into_owned();
                    }
                }
            }
        }
        ds
    }

    /// A file other than the document changed (`None`: as the finder
    /// gives it again): its `file:` field is replaced, and the nodes that
    /// read it run again.
    pub fn edit_file(&mut self, name: &str, text: Option<&[u8]>) {
        self.stage_file(name, text);
        if self.staged {
            self.settle();
        }
    }

    /// [`Build::edit_file`] without the evaluation: the next
    /// [`Build::absorb_pending`] (or edit) evaluates it, with the text
    /// sent, as one.
    #[allow(clippy::too_many_lines)]
    pub fn stage_file(&mut self, name: &str, text: Option<&[u8]>) {
        let name = &*self.tex_name(name);
        self.stages += 1;
        // (what the provider answered in the last evaluation joins the
        // supplied files first, as `push_staged` joins it: the file is
        // looked up among all the build holds)
        self.g.absorb_provided();
        let tools = self.stage_tool_file(name, text);
        let v = self.g.eng.values();
        let f = v.field(&format!("file:{name}"));
        let d = v.field(&format!("dfile:{name}"));
        let cut_path = self
            .g
            .files
            .iter()
            .find(|&&(g, _)| g == d)
            .and_then(|&(_, x)| list_of(v, x).first().map(|&p| str_of(v, p)));
        // (a file the job writes is never cut, [`Graph::drop_cut`])
        let cut = (cut_path.is_some() || self.g.absent.contains(&d))
            && !self.g.written.iter().any(|w| w == name);
        let held = self.g.files.iter().position(|(g, _)| *g == f);
        let has_dfile = cut_path.is_some();
        let f_absent = held.is_none() && self.g.absent.contains(&f);
        if held.is_none() && !f_absent && !cut {
            if tools {
                self.push_staged();
            }
            return;
        }
        let old = held
            .map(|k| list_of(v, self.g.files[k].1))
            .unwrap_or_default();
        let found = match text {
            Some(t) => Some((
                old.first()
                    .map(|&p| str_of(v, p))
                    .or(cut_path)
                    .unwrap_or_else(|| format!("./{name}")),
                t.to_vec(),
            )),
            None => (self.opts.finder)(name),
        };
        self.g
            .staged_queries
            .push((name.to_owned(), found.is_some()));
        // (the same bytes at the same path, or still no file: no field, no
        // record and no node changes, a cut file's included. `r` in a
        // watch stages every file the build read, and an editor may save
        // a file unchanged: each cut file's package-load records were
        // dropped and the nodes whose loads list it ran again, its value
        // made anew first, Grail's `r` 7 s)
        let unchanged = self.restage_unchanged(name, held, f_absent, cut, found.as_ref());
        // (its time, where a run asked it (`\\pdffilemoddate`, [`FILE_DATE`]),
        // asked again at its path then and now: a file touched, its bytes
        // the same, moves it alone)
        {
            let v = self.g.eng.values();
            let mut dates: Vec<Field> = old
                .first()
                .map(|&p| str_of(v, p))
                .into_iter()
                .chain(found.as_ref().map(|(p, _)| p.clone()))
                .map(|p| v.field(&format!("{FILE_DATE}{p}")))
                .collect();
            dates.dedup();
            if self.g.eng.reask_answers(&dates) > 0 {
                self.staged = true;
            }
        }
        // (`PHITEX_STAGE_TRACE`, observe: each file staged, what the build
        // held of it and whether it changed)
        if crate::exec::obs_flag!("PHITEX_STAGE_TRACE") {
            eprintln!(
                "stage: {name}: file: {}, cut {cut} (dfile {}, doc {}), found {}, unchanged {unchanged}",
                if held.is_some() {
                    "held"
                } else if f_absent {
                    "absent"
                } else {
                    "none"
                },
                has_dfile,
                self.g.ops.docs.locked().contains_key(name),
                found.as_ref().map_or_else(
                    || "none".to_owned(),
                    |(p, b)| format!("{p} ({} bytes)", b.len())
                ),
            );
        }
        if unchanged {
            if tools {
                self.push_staged();
            }
            return;
        }
        let k = if held.is_some() {
            held
        } else if f_absent {
            self.g.absent.retain(|g| *g != f);
            self.g.files.push((f, v.list(Vec::new())));
            Some(self.g.files.len() - 1)
        } else {
            None
        };
        if let Some(k) = k {
            let val = match &found {
                Some((path, bytes)) => {
                    let t: String = bytes.iter().map(|&b| char::from(b)).collect();
                    v.list(vec![v.str(path), v.str(&t)])
                }
                None => v.list(Vec::new()),
            };
            if found.is_none() {
                self.g.files.remove(k);
                self.g.absent.push(f);
            } else {
                self.g.files[k].1 = val;
            }
        }
        // (a record listing the file is matched against its new text)
        if let Some(l) = &self.g.loads {
            l.forget(name);
        }
        // (its size, where a run asked for it, `fsize:`)
        let z = v.field(&format!("fsize:{name}"));
        if let Some(k) = self.g.files.iter().position(|(g, _)| *g == z) {
            if let Some((_, b)) = &found {
                self.g.files[k].1 = v.int(i64::try_from(b.len()).unwrap_or(i64::MAX));
            } else {
                self.g.files.remove(k);
                self.g.absent.push(z);
            }
        }
        crate::timeline::lap("stage: the file's field");
        // (a document file cut, [`DocFile`]: cut again where it changed,
        // its pieces edited as the document's nodes are; one that comes,
        // goes, or stops or starts being a document's text: cut afresh,
        // `dfile:` changed, its readers run again)
        if cut {
            let doc = self.g.ops.docs.locked().get(name).cloned();
            let text = found.as_ref().map(|(p, b)| (p, latin1(b)));
            match (doc, text) {
                (Some(df), Some((path, t))) if crate::inputs::document_file(path, &t) => {
                    self.stage_doc_file(&df, t);
                }
                (_, found_text) => {
                    self.g.files.retain(|&(g, _)| g != d);
                    self.g.absent.retain(|&g| g != d);
                    // (the lines it gave go with it: a run of a later cut's
                    // text with the same frames asks them anew)
                    let gone = self.g.ops.docs.locked().remove(name);
                    if let Some(df) = gone {
                        let changes =
                            dline_changes(self.g.eng.values(), &mut df.locked().dlines, Vec::new());
                        self.g.eng.update_environment(&changes);
                    }
                    if let (Some((path, bytes)), Some(_)) = (&found, found_text) {
                        let defs = self.g.ops.defs.locked().clone();
                        let x = cut_doc_file(
                            self.g.eng.values(),
                            &self.g.ops.hints,
                            &defs,
                            &self.g.ops.docs,
                            name,
                            path,
                            bytes,
                        );
                        self.g.files.push((d, x));
                    } else {
                        self.g.absent.push(d);
                    }
                }
            }
            crate::timeline::lap("stage: the file cut again, its pieces edited");
        }
        if let Some(r) = self.g.reads.iter_mut().find(|(n, _)| n == name) {
            r.1 = file_hash(found.as_ref());
        }
        // a package load whose record lists the file: its key no longer
        // matches, so its hint goes back to the unrecorded one
        // (`crate::pkgrec`)
        // (keyed only where a node's record lists the file: every node's
        // text hashed for each file staged was 1.9 ms of each keystroke
        // in Grail's chapters, no record listing them)
        if let Some(l) = self.g.loads.clone() {
            l.forget(name);
        }
        if let Some(l) = self.g.loads.clone().filter(|l| l.node_reads_file(name)) {
            let text = as_file(&self.text);
            let incr = self.doc.then_some(&self.incr);
            let redo: Vec<(NodeId, Vec<ValueId>)> = self
                .nodes
                .iter()
                .filter_map(|(_, n, src)| match *src {
                    Src::Doc(s, e) if l.reads_file(src.text(&text), name) => Some((
                        *n,
                        node_args(
                            self.g.eng.values(),
                            &text,
                            incr,
                            &match incr {
                                Some(_) => DocNode::Doc(s, e),
                                None => ini_node(&text)?.1,
                            },
                            Some(&l),
                            None,
                        ),
                    )),
                    Src::Doc(..) => None,
                })
                .collect();
            for (n, args) in redo {
                self.g.eng.replace(n, self.g.ops.exec, args);
            }
        }
        crate::timeline::lap("stage: the loads' records");
        self.push_staged();
    }

    /// Whether file `name`, found now as `found` (its path and bytes; none:
    /// no file), is what the build holds already: its `file:` field
    /// (`held`: its place among the supplied files; `f_absent`: absent)
    /// the same path and text, or absent still; and, a `cut` file
    /// ([`DocFile`]), its cut text and path the same, or still no file.
    /// Compared in place, no value made ([`Build::stage_file`]).
    fn restage_unchanged(
        &self,
        name: &str,
        held: Option<usize>,
        f_absent: bool,
        cut: bool,
        found: Option<&(String, Vec<u8>)>,
    ) -> bool {
        let v = self.g.eng.values();
        let whole = match (held, found) {
            (Some(k), Some((path, bytes))) => match list_of(v, self.g.files[k].1)[..] {
                [p, t] => {
                    v.with_str(p, |s| s == path) == Some(true)
                        && v.with_str(t, |s| latin1_is(s, bytes)) == Some(true)
                }
                _ => false,
            },
            (Some(_), None) => false,
            (None, found) => !f_absent || found.is_none(),
        };
        if !whole || !cut {
            return whole;
        }
        let d = v.field(&format!("dfile:{name}"));
        let doc = self.g.ops.docs.locked().get(name).cloned();
        match (doc, found) {
            (Some(df), Some((path, bytes))) => {
                let df = df.locked();
                df.path == *path && latin1_is(&df.text, bytes)
            }
            // (read whole, not a document's text, `[path, 0]`
            // ([`cut_doc_file`]): its text the `file:` field compared
            // above, so not a document's text still)
            (None, Some((path, _))) => {
                held.is_some()
                    && self.g.files.iter().any(|&(g, x)| {
                        g == d
                            && match list_of(v, x)[..] {
                                [p, k] => {
                                    int_of(v, k) == 0 && v.with_str(p, |s| s == path) == Some(true)
                                }
                                _ => false,
                            }
                    })
            }
            (None, None) => self.g.absent.contains(&d),
            (Some(_), None) => false,
        }
    }

    /// The environment pushed after a file was staged ([`Build::stage_file`]).
    fn push_staged(&mut self) {
        self.g.absorb_provided();
        let env = self.g.environment(self.opts.fixpoint);
        let env: Vec<(Field, ValueId)> = (env).into_iter().collect();
        env_trace(&self.g.eng, &env);
        crate::timeline::lap("stage: the environment made");
        self.g.push_env_as(env, true);
        crate::timeline::lap("stage: the environment set");
        self.staged = true;
    }

    /// File `name` staged where a tool's search found it in the project
    /// (`tfile:<search>:<name>`, a `.bib` BibTeX or biber read, a `.bst`,
    /// an `.ist`): its new text there (`text`, an editor's), or come where
    /// the search had found none (its first element is the current
    /// directory, `./`); no text, as the searches find it now
    /// ([`Build::reask_tool_file`]). A tool's files are not `file:` fields, so
    /// a database edited during a watch was read as it was at the first
    /// build. Whether one changed.
    fn stage_tool_file(&mut self, name: &str, text: Option<&[u8]>) -> bool {
        let Some(b) = text else {
            return self.reask_tool_file(name);
        };
        let v = self.g.eng.values();
        let mut changed = false;
        for search in ToolSearch::ALL {
            let f = crate::tools::support_field(v, search, name);
            if let Some(k) = self.g.files.iter().position(|(g, _)| *g == f) {
                let Some(path) = list_of(v, self.g.files[k].1).first().map(|&p| str_of(v, p))
                else {
                    continue;
                };
                // (found elsewhere by the search, TEXMF's: not this file)
                if path.trim_start_matches("./") != name {
                    continue;
                }
                // (the same text: compared in place, no value made)
                let same = match list_of(v, self.g.files[k].1)[..] {
                    [_, t] => v.with_str(t, |s| latin1_is(s, b)) == Some(true),
                    _ => false,
                };
                if same {
                    continue;
                }
                let x = v.list(vec![v.str(&path), v.str(&latin1(b))]);
                if self.g.files[k].1 != x {
                    self.g.files[k].1 = x;
                    changed = true;
                }
            } else if self.g.absent.contains(&f) {
                self.g.absent.retain(|g| *g != f);
                let x = v.list(vec![v.str(&format!("./{name}")), v.str(&latin1(b))]);
                self.g.files.push((f, x));
                changed = true;
            }
        }
        // (`name` as the search found it, by its path: a `.bib` or `.bst`
        // found in a folder of BIBINPUTS or BSTINPUTS, a name asked for
        // as `refs` and found as `../common/refs.bib`)
        let plain = name.trim_start_matches("./");
        for k in 0..self.g.files.len() {
            let (g, x) = self.g.files[k];
            let fname = field_name(v, g);
            let Some(rest) = fname.strip_prefix("tfile:") else {
                continue;
            };
            // (asked for by this name: taken above)
            if rest.split_once(':').is_some_and(|(_, n)| n == name) {
                continue;
            }
            let xs = list_of(v, x);
            let [p, t] = xs[..] else { continue };
            if str_of(v, p).trim_start_matches("./") != plain {
                continue;
            }
            if v.with_str(t, |s| latin1_is(s, b)) == Some(true) {
                continue;
            }
            self.g.files[k].1 = v.list(vec![p, v.str(&latin1(b))]);
            changed = true;
        }
        changed
    }

    /// [`Build::stage_tool_file`] of a file as it is now (no text given):
    /// every tool's search that asked for `name`, or found its file at
    /// `name`, asked of the provider again (the client's search for tools,
    /// [`Options::tool_finder`]), as a loaded build's are
    /// ([`Build::reask_environment`]); one whose answer moved, came or
    /// went taken. Read at the path it had, a file removed kept the old
    /// answer ("the search's answer stands"), and one found nowhere was
    /// looked for with TeX's finder, not the tool's search: a `.bst` of
    /// the project's removed was not the distribution's again, a `.bib`
    /// removed stayed in the bibliography. Whether one changed.
    fn reask_tool_file(&mut self, name: &str) -> bool {
        let plain = name.trim_start_matches("./");
        let hits: Vec<(Field, Option<ValueId>)> = {
            let v = self.g.eng.values();
            let asked = |f: Field| {
                v.with_str(f.0, |n| {
                    n.strip_prefix("tfile:")
                        .and_then(|r| r.split_once(':'))
                        .is_some_and(|(_, a)| a.trim_start_matches("./") == plain)
                }) == Some(true)
            };
            let tool = |f: Field| v.with_str(f.0, |n| n.starts_with("tfile:")) == Some(true);
            let at = |x: ValueId| match list_of(v, x)[..] {
                [p, _] => v.with_str(p, |s| s.trim_start_matches("./") == plain) == Some(true),
                _ => false,
            };
            self.g
                .files
                .iter()
                .filter(|&&(f, x)| tool(f) && (asked(f) || at(x)))
                .map(|&(f, x)| (f, Some(x)))
                .chain(
                    self.g
                        .absent
                        .iter()
                        .filter(|&&f| tool(f) && asked(f))
                        .map(|&f| (f, None)),
                )
                .collect()
        };
        let mut changed = false;
        for (f, held) in hits {
            let now = self.g.eng.ask_provider(f);
            if now == held {
                continue;
            }
            self.g.files.retain(|&(h, _)| h != f);
            self.g.absent.retain(|&h| h != f);
            match now {
                Some(x) => self.g.files.push((f, x)),
                None => self.g.absent.push(f),
            }
            changed = true;
        }
        changed
    }

    /// Cut document file `df` ([`DocFile`]) whose text is now `text`:
    /// cut again where it changed (the range from the ends the two texts
    /// share), and the pieces each node that placed them holds edited to
    /// the new slices as the document's nodes are ([`apply_slices`]); a
    /// node whose pieces are not the last cut's runs again. The pieces
    /// replaced, inserted or removed.
    #[allow(clippy::too_many_lines)]
    fn stage_doc_file(&mut self, df: &Arc<std::sync::Mutex<DocFile>>, text: String) {
        let mut df = df.locked();
        if df.text == text {
            return;
        }
        let (p, s) = byte_ends(df.text.as_bytes(), text.as_bytes());
        let range = (p, df.text.len() - s, text.len() - s);
        let old = std::mem::take(&mut df.slices);
        let old_text = std::mem::replace(&mut df.text, text);
        let pv = self.g.eng.values().str(&df.path);
        let new = {
            let DocFile { text, incr, .. } = &mut *df;
            cut_text(
                &self.g.ops.hints,
                self.g.eng.values(),
                text,
                Some(range),
                Some(incr),
                Some(pv),
            )
        };
        crate::timeline::lap("stage: the file cut again");
        let loads = self.g.loads.clone();
        let exec = self.g.ops.exec;
        let mut redo = Vec::new();
        let readers = std::mem::take(&mut df.readers);
        let mut kept = Vec::with_capacity(readers.len());
        let mut shifts = std::mem::take(&mut df.shifts);
        let mut placed = std::mem::take(&mut df.placed);
        let delta =
            i64::try_from(df.text.len()).unwrap_or(0) - i64::try_from(range.1 + s).unwrap_or(0);
        for r in readers {
            if !self.g.eng.is_live(r) {
                continue;
            }
            // (its pieces as the last edit left them, where they still are
            // its placements in order; else found again)
            let kids = match placed.remove(&r.raw()) {
                Some(k) if !k.is_empty() && placed_still(&self.g.eng, r, &k) => k,
                _ => pieces_of(&self.g.eng, r, pv),
            };
            // (a node that no longer places the file's pieces: not its
            // reader now)
            if kids.is_empty() && !old.is_empty() {
                continue;
            }
            kept.push(r);
            if kids.len() != old.len() {
                redo.push(r);
                continue;
            }
            let mut nodes: Vec<(u64, NodeId, Src)> = old
                .iter()
                .zip(&kids)
                .map(|((k, d), &id)| (*k, id, Src::of(d)))
                .collect();
            let args_of = |eng: &Engine, k: usize| {
                node_args(
                    eng.values(),
                    &df.text,
                    Some(&df.incr),
                    &new[k].1,
                    loads.as_deref(),
                    Some(pv),
                )
            };
            match apply_slices(
                &self.g.eng,
                exec,
                Placing::Placed,
                &mut nodes,
                &new,
                (&old_text, &df.text),
                &args_of,
            ) {
                Some(a) => {
                    // (each piece's move since it was made: a kept one's
                    // text, and the places in it, as when it was made; those
                    // made now are where they are; those after the change
                    // moved by as much as the text grew)
                    let mid = a.prefix..nodes.len() - a.suffix;
                    for (i, (_, id, _)) in nodes.iter().enumerate() {
                        if mid.contains(&i) {
                            shifts.remove(&id.raw());
                        } else if i >= mid.end && delta != 0 {
                            let e = match shifts.get(&id.raw()) {
                                Some(&(fs, d)) => Some((fs, d + delta)),
                                None => self
                                    .g
                                    .eng
                                    .node_info(*id)
                                    .and_then(|x| x.args.first().copied())
                                    .map(|fs| (fs, delta)),
                            };
                            if let Some(e) = e {
                                shifts.insert(id.raw(), e);
                            }
                        }
                    }
                    placed.insert(r.raw(), nodes.iter().map(|x| x.1).collect());
                }
                None => redo.push(r),
            }
        }
        // (a node whose pieces are not the cut's, or with none to edit:
        // runs again, placing the new cut's)
        for r in redo {
            if let Some(i) = self.g.eng.node_info(r) {
                let args = i.args;
                self.g.eng.refresh_where(&|_, a, _| *a == args[..]);
            }
        }
        shifts.retain(|&k, _| self.g.eng.is_live(NodeId::from_raw(k)));
        // (each slice's arguments: a kept one's as its pieces hold them,
        // a new one's made from the text, [`DocFile::args`])
        df.args = kept_args(&old, &new, &df.args);
        df.readers = kept;
        df.shifts = shifts;
        df.placed = placed;
        df.slices = new;
        // (the lines given its pieces, moved with the text; none yet where
        // no reader has reached it)
        if !df.dlines.is_empty() {
            let now = df.lines_now(self.g.eng.values(), loads.as_deref());
            let changes = dline_changes(self.g.eng.values(), &mut df.dlines, now);
            drop(df);
            if !changes.is_empty() {
                self.g.eng.update_environment(&changes);
            }
        }
        crate::timeline::lap("stage: the file's pieces edited");
    }

    /// The document's nodes' texts: each node's raw id, its text (`None`:
    /// the document's, as given to [`Self::edit`]; else the file's text
    /// it is a slice of) and its byte range in it.
    #[must_use]
    pub fn node_spans(&self) -> Vec<(u64, Option<Arc<str>>, usize, usize)> {
        self.spans_named()
            .into_iter()
            .map(|(n, f, s, e, ..)| (n, f.map(|f| f.1), s, e))
            .collect()
    }

    /// What glyph origins are made from (`crate::origins`): the pages'
    /// identities in the link, the text nodes, the document's text.
    pub(crate) fn origins_input(&self) -> crate::origins::Input<'_> {
        let v = self.g.eng.values();
        let shown = self
            .g
            .eng
            .acc_value(self.unit, v.field(crate::pdfout::SHOWN))
            .and_then(|x| v.seq_to_vec(x).first().map(|&l| list_of(v, l)))
            .unwrap_or_default()
            .into_iter()
            .map(|x| u64::from_ne_bytes(int_of(v, x).to_ne_bytes()))
            .collect();
        let key = self.origins_key();
        let spans = {
            let mut m = self.spans_memo.locked();
            if let Some(x) = m.as_ref().filter(|x| x.0 == key) {
                x.1.clone()
            } else {
                let t0 = std::time::Instant::now();
                let sp: Arc<[_]> = Arc::from(self.spans_named());
                crate::timeline::note("origins: the nodes' spans made", t0.elapsed());
                *m = Some((key, sp.clone()));
                sp
            }
        };
        crate::origins::Input {
            key,
            inst: v.instance(),
            shown,
            spans,
            doc_name: self.host_name(self.opts.name.trim_start_matches("./").to_owned()),
            doc_text: &self.text,
            doc_raw: if self.canon {
                self.raw.as_deref()
            } else {
                None
            },
            glyphs: None,
        }
    }

    /// Which state of the Build glyph origins are made of
    /// ([`crate::origins::Input::key`]): its evaluations settled and the
    /// files staged since, the text's length (the nodes, their texts and
    /// places change with these alone).
    fn origins_key(&self) -> u64 {
        phitex_defuse::hash_words(
            0x6f6b_6579,
            &[
                self.serial,
                self.settles,
                self.stages,
                self.text.len() as u64,
            ],
        )
        .max(1)
    }

    /// Glyph origins' memos.
    pub(crate) fn origins_state(&self) -> &crate::origins::State {
        &self.origins
    }

    /// [`Self::origins_state`], shared ([`Build::origins_capture`]).
    pub(crate) fn origins_shared(&self) -> Arc<crate::origins::State> {
        self.origins.clone()
    }

    /// [`Build::node_spans`] with each file's name, and the index of the
    /// document node each node is under (its place in the document).
    #[allow(clippy::too_many_lines, clippy::type_complexity)]
    pub(crate) fn spans_named(&self) -> Vec<crate::origins::SpanRow> {
        let mut out: Vec<crate::origins::SpanRow> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, (_, n, src))| match src {
                &Src::Doc(s, e) => (n.raw(), None, s, e, i, n.raw()),
            })
            .collect();
        let mut readers: Vec<(NodeId, usize)> = Vec::new();
        // (the nodes a run made of a file's slices, under the document's
        // nodes: each in its file's text, at the slice's place, moved as
        // far as an edit of its file moved the piece it is under,
        // [`Run::doc_file_regions`], [`DocFile::shifts`])
        let v = self.g.eng.values();
        let shifts: FxHashMap<u64, (ValueId, i64)> = self
            .g
            .ops
            .docs
            .locked()
            .values()
            .flat_map(|d| {
                d.locked()
                    .shifts
                    .iter()
                    .map(|(&k, &x)| (k, x))
                    .collect::<Vec<_>>()
            })
            .collect();
        // (each file's name and text by its name's value, made once)
        let mut texts: FxHashMap<ValueId, Option<(String, Arc<str>)>> = FxHashMap::default();
        let s_tag = v.str("s");
        let mut seen: phitex_defuse::FxHashSet<u64> = phitex_defuse::FxHashSet::default();
        // (a shift is of one file's places: the file of the piece the
        // edit moved, its name's value; the nodes under it reading
        // another file, an `\input` one, are where that file has them)
        let first_name = |fs: ValueId| {
            v.with_list(fs, |frames| {
                frames.iter().find_map(|&f| {
                    v.with_list(f, |xs| match xs {
                        &[t, _, _, _, _, name, _] if t == s_tag => Some(name),
                        _ => None,
                    })
                    .flatten()
                })
            })
            .flatten()
        };
        let mut stack: Vec<(NodeId, Option<(ValueId, i64)>, usize)> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(k, (_, n, _))| (*n, None, k))
            .collect();
        while let Some((x, sh, top)) = stack.pop() {
            if !seen.insert(x.raw()) {
                continue;
            }
            readers.push((x, top));
            let Some(i) = self.g.eng.node_info(x) else {
                stack.extend(self.g.eng.children(x).into_iter().map(|c| (c, sh, top)));
                continue;
            };
            let sh = match (shifts.get(&x.raw()), i.args.first()) {
                (Some(&(fs, d)), Some(&a)) if fs == a => first_name(fs).map(|n| (n, d)),
                _ => sh,
            };
            stack.extend(self.g.eng.children(x).into_iter().map(|c| (c, sh, top)));
            let Some(&fs) = i.args.first() else { continue };
            // (the frames read in place: no string made of a line's text
            // or a frame's name, a name compared by its value)
            let mut span: Option<(ValueId, usize, usize)> = None;
            v.with_list(fs, |frames| {
                for (k, &f) in frames.iter().enumerate() {
                    let Some((name, s, e)) = v
                        .with_list(f, |xs| match xs {
                            &[t, seg, _, _, _, name, pos] if t == s_tag => {
                                let d = sh.filter(|&(n, _)| n == name).map_or(0, |x| x.1);
                                let s = usize::try_from(int_of(v, pos) + d).unwrap_or(0);
                                Some((name, s, s + v.with_str(seg, str::len).unwrap_or(0) + 1))
                            }
                            _ => None,
                        })
                        .flatten()
                    else {
                        continue;
                    };
                    // (the span is of the first frame's file: one that is
                    // no file's text, the document's own lines, has none,
                    // and the rest of its frames are not read)
                    if k == 0
                        && texts
                            .entry(name)
                            .or_insert_with(|| {
                                let n = str_of(v, name);
                                self.g.file_text(&n).map(|t| (n, t))
                            })
                            .is_none()
                    {
                        break;
                    }
                    span = Some(match span {
                        Some((n, a, z)) if n == name => (n, a.min(s), z.max(e)),
                        Some(sp) => sp,
                        None => (name, s, e),
                    });
                }
            });
            let Some((name, s, e)) = span else { continue };
            let text = texts
                .entry(name)
                .or_insert_with(|| {
                    let n = str_of(v, name);
                    self.g.file_text(&n).map(|t| (n, t))
                })
                .clone();
            if let Some((n, t)) = text {
                out.push((x.raw(), Some((n, t)), s, e, top, x.raw()));
            }
        }
        self.spans_read_inline(&mut out, &readers);
        // (the files by the client's names, as origins give them)
        for (n, _) in out.iter_mut().filter_map(|r| r.1.as_mut()) {
            if !n.is_ascii() {
                *n = names::to_host(self.xe(), n).into_owned();
            }
        }
        out
    }

    /// The document files a run read inline ([`Run::load_written`]: an
    /// `\input` inside a paragraph goes on into the file, and no node
    /// of its own holds that text): the parts of each that no span holds,
    /// as spans of the first node that read it (its `fread`), under that
    /// node's document node. A glyph of such a file has its own file and
    /// bytes, not the `\input` that read it.
    fn spans_read_inline(
        &self,
        out: &mut Vec<crate::origins::SpanRow>,
        readers: &[(NodeId, usize)],
    ) {
        let v = self.g.eng.values();
        let docs: Vec<(String, String, Arc<str>)> = self
            .g
            .ops
            .docs
            .locked()
            .iter()
            .map(|(k, d)| {
                let d = d.locked();
                (k.clone(), d.path.clone(), Arc::from(d.text.as_str()))
            })
            .collect();
        if docs.is_empty() {
            return;
        }
        let fread = v.field("fread");
        let bare = |n: &str| n.trim_start_matches("./").to_owned();
        let which = |n: &str| {
            let n = bare(n);
            docs.iter()
                .position(|(k, p, _)| bare(k) == n || bare(p) == n)
        };
        // (each file's places the spans hold)
        let mut held: Vec<Vec<(usize, usize)>> = vec![Vec::new(); docs.len()];
        for (_, f, s, e, ..) in out.iter() {
            if let Some((n, _)) = f
                && let Some(d) = which(n)
            {
                held[d].push((*s, *e));
            }
        }
        let mut done = vec![false; docs.len()];
        for &(x, top) in readers {
            for (f, val) in self.g.eng.contribs_of(x) {
                if f != fread {
                    continue;
                }
                for e in v.seq_to_vec(val) {
                    let Some(&n) = list_of(v, e).first() else {
                        continue;
                    };
                    let Some(d) = which(&str_of(v, n)) else {
                        continue;
                    };
                    if std::mem::replace(&mut done[d], true) {
                        continue;
                    }
                    let (_, path, text) = &docs[d];
                    let h = &mut held[d];
                    h.sort_unstable();
                    let mut at = 0;
                    let mut gaps = Vec::new();
                    for &(s, e) in h.iter() {
                        if s > at {
                            gaps.push((at, s));
                        }
                        at = at.max(e);
                    }
                    if at < text.len() {
                        gaps.push((at, text.len()));
                    }
                    for (s, e) in gaps {
                        if text.get(s..e).is_none_or(|t| t.trim().is_empty()) {
                            continue;
                        }
                        let raw =
                            phitex_defuse::hash_words(0x696e_6c69, &[x.raw(), d as u64, s as u64]);
                        out.push((raw, Some((path.clone(), text.clone())), s, e, top, x.raw()));
                    }
                }
            }
        }
    }

    /// The files the job writes and reads back, with their text.
    #[must_use]
    pub fn read_back_texts(&self) -> Vec<(String, String)> {
        let mut t = self.files_tex().to_vec();
        t.retain(|(n, _)| self.g.written.iter().any(|w| w == n));
        t.into_iter().map(|(n, t)| (self.host_name(n), t)).collect()
    }

    /// The finder's answers in the last evaluation: each name asked for,
    /// and whether it was found.
    #[must_use]
    pub fn reads(&self) -> Vec<(String, bool)> {
        let q = self.g.queries.iter();
        q.map(|(n, f)| (self.host_name(n.clone()), *f)).collect()
    }

    /// The values the build's store holds (the format's, the runs'): a
    /// saved graph's size is about 50 bytes each ([`Build::save`]).
    #[must_use]
    pub fn values_held(&self) -> usize {
        self.g.eng.values().len()
    }

    /// The prelude's key: its text and every file it read.
    #[must_use]
    pub fn prelude_key(&self) -> [u8; 32] {
        self.prelude.key
    }

    /// Whether the prelude's evaluation finished: no deadline, no
    /// evaluation error (a node left waiting ends the evaluation with
    /// one).
    #[must_use]
    pub fn prelude_complete(&self) -> bool {
        self.prelude.errors.is_empty() && self.prelude.diags.is_empty()
    }

    /// The names tools' searches were asked for in this build's life,
    /// each with whether it was found ([`ToolSearch`]: a bibliography's
    /// database and style, an index style).
    #[must_use]
    pub fn tool_reads(&self) -> Vec<(String, bool)> {
        let q = self.g.tool_reads.iter();
        q.map(|(n, f)| (self.host_name(n.clone()), *f)).collect()
    }

    /// Where the tools' searches of [`Build::tool_reads`] found their
    /// files: each name asked for with its path, as the client's lookup
    /// named it (a watch watches them:
    /// a `.bib` or `.bst` found through BIBINPUTS or BSTINPUTS).
    #[must_use]
    pub fn tool_paths(&self) -> Vec<(String, String)> {
        let p = self.g.tool_paths().into_iter();
        p.map(|(n, p)| (self.host_name(n), self.host_name(p)))
            .collect()
    }

    /// The document's files read back still changing after
    /// [`LATEXMK_MAX_REPEAT`] runs, as messages (among
    /// [`Build::diagnostics`]' errors at no place): the build failed as
    /// latexmk's does, the document's failure and not the engine's, its
    /// output the last run's.
    #[must_use]
    pub fn no_fixpoint(&self) -> &[String] {
        &self.g.no_fixpoint
    }

    /// The engine's own diagnostics (an undeclared definition, a hint's
    /// regime violated), counted apart from TeX's errors: they are not in
    /// the log, and decide neither the output nor the history.
    #[must_use]
    pub fn engine_diagnostics(&self) -> usize {
        self.diagnostics()
            .iter()
            .filter(|d| d.severity == Severity::Diagnostic)
            .count()
    }

    /// TeX's errors in the prelude, at their places in its files (a
    /// format that stopped on them): every build on it reports them.
    #[must_use]
    pub fn prelude_diagnostics(&self) -> &[Diagnostic] {
        &self.prelude.diags
    }

    /// The prelude's environment, serialised, for
    /// [`Options::prelude_bytes`]; `None` when its evaluation did not
    /// finish ([`Self::prelude_complete`]): a part of a format is never
    /// stored.
    #[must_use]
    pub fn export_prelude(&self) -> Option<Vec<u8>> {
        self.prelude_complete().then(|| serialise(&self.prelude))
    }

    /// The package loads' records ([`Options::pkgrec`]): those the build
    /// was given, each load this build ran replacing its own
    /// (`crate::pkgrec`; merged at the end of each evaluation in which a
    /// load ran). Kept machine-wide, beside the format.
    #[must_use]
    pub fn export_pkgrec(&self) -> Vec<u8> {
        self.merge_due();
        match &self.g.loads {
            Some(l) => l.bytes_where(|k| !crate::pkgrec::is_node_key(k)),
            None => self.opts.pkgrec.clone(),
        }
    }

    /// The package loads' records this build changed or made since this was
    /// last asked, each as the bytes [`Options::pkgrec_source`] gives back for its key: what
    /// a host keeping the records one by one stores (the rest are as it
    /// gave them).
    #[must_use]
    pub fn changed_pkgrecs(&self) -> Vec<(String, Vec<u8>)> {
        self.merge_due();
        let Some(l) = &self.g.loads else {
            return Vec::new();
        };
        l.changed(|k| !crate::pkgrec::is_node_key(k))
    }

    /// The runs of the package loads that ran their commands since this was
    /// last asked, each by its load's key as the bytes
    /// [`Options::pkgmemo_source`] gives back for it (those kept before
    /// among them, a few a load): a later build where every read of such a
    /// run gives the same answer applies it instead of running the load
    /// (`crate::pkgmemo`). None without that source.
    #[must_use]
    pub fn fresh_pkgmemos(&self) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        self.fresh_pkgmemos_until(&|| false, &mut |k, b| out.push((k.to_owned(), b.to_vec())));
        out
    }

    /// [`Build::fresh_pkgmemos`], each given to `put` as it is made; `stop`
    /// is asked before each, and what is left is there at the next call.
    pub fn fresh_pkgmemos_until(&self, stop: &dyn Fn() -> bool, put: &mut dyn FnMut(&str, &[u8])) {
        let Some(l) = self
            .g
            .loads
            .as_ref()
            .filter(|l| l.memo_source.get().is_some())
        else {
            return;
        };
        let fresh = l.memos.take_fresh();
        let Some(base) = l.memos.base.get().filter(|_| !fresh.is_empty()) else {
            return;
        };
        let mut left = false;
        for (_, n, src) in &self.nodes {
            if fresh.binary_search(&n.raw()).is_err() {
                continue;
            }
            left = left || stop();
            if left {
                l.memos.runs(n.raw());
                continue;
            }
            let Some(key) = crate::pkgrec::load_key(src.text(&self.text)) else {
                continue;
            };
            match crate::pkgmemo::make(&self.g.eng, &self.g.ops, &**base, *n) {
                Ok(b) => put(&key, &l.memo_joined(&key, &b)),
                Err(e) => {
                    if crate::exec::obs_flag!("PHITEX_PKG_TRACE") {
                        eprintln!("pkgmemo: load {} {key}: not kept: {e}", n.raw());
                    }
                }
            }
        }
    }

    /// The document nodes' records ([`Options::noderec`]): those of the
    /// nodes live in this build (a record whose node is gone is not
    /// kept), the runs of this build's replacing their own. Kept per
    /// document.
    #[must_use]
    pub fn export_noderec(&self) -> Vec<u8> {
        self.merge_due();
        let Some(l) = &self.g.loads else {
            return self.opts.noderec.clone();
        };
        let v = self.g.eng.values();
        let live: phitex_defuse::FxHashSet<String> = self
            .g
            .eng
            .acc_value(self.unit, v.field("pkgrecs"))
            .map(|acc| v.seq_to_vec(acc))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|e| crate::pkgrec::entry_head(v, e).map(|(_, k)| k))
            .filter(|k| crate::pkgrec::is_node_key(k))
            .collect();
        l.bytes_where(|k| live.contains(k))
    }

    /// Whether a package load or a recorded document node ran in the
    /// last evaluation, so that the records [`Self::export_pkgrec`] and
    /// [`Self::export_noderec`] give may differ from those they gave
    /// before; `false`: they are the same.
    #[must_use]
    pub fn pkgrec_changed(&self) -> bool {
        self.loads_ran
    }

    /// The predicted publications of the package load `text` (what the
    /// engine's hook is given, `crate::pkgrec::LoadHints::prediction`):
    /// each field, whether global, and its value rendered; `None` when
    /// not predicting or the load's key does not match.
    #[doc(hidden)]
    #[must_use]
    pub fn pkg_prediction(&self, text: &str) -> Option<Vec<(String, bool, String)>> {
        let v = self.g.eng.values();
        let p = self.g.loads.as_ref()?.prediction(v, text)?;
        Some(p.into_iter().map(|(n, g, x)| (n, g, v.render(x))).collect())
    }

    /// The records the recorded nodes' last runs left (`pkgrecs`), by
    /// key, of the nodes and keys `keep` keeps.
    fn fresh_records(&self, keep: impl Fn(u64, &str) -> bool) -> Vec<(String, crate::pkgrec::Rec)> {
        let v = self.g.eng.values();
        let Some(acc) = self.g.eng.acc_value(self.unit, v.field("pkgrecs")) else {
            return Vec::new();
        };
        v.seq_to_vec(acc)
            .into_iter()
            .filter(|&e| crate::pkgrec::entry_head(v, e).is_some_and(|(n, k)| keep(n, &k)))
            .filter_map(|e| {
                let (_, k, r) = crate::pkgrec::decode_entry(v, e)?;
                Some((k, r))
            })
            .collect()
    }

    /// The package loads' counters ([`Stats::pkg_loads`] and the rest).
    #[allow(clippy::too_many_lines)]
    fn pkg_stats(&self, stats: &mut Stats) {
        // (the loads found once: a pass over every node's text)
        let loads: Vec<NodeId> = self
            .nodes
            .iter()
            .filter(|(_, _, src)| crate::pkgrec::load_key(src.text(&self.text)).is_some())
            .map(|(_, n, _)| *n)
            .collect();
        stats.pkg_loads = loads.len() as u64;
        stats.pkg_claimed = loads
            .iter()
            .filter(|&&n| {
                self.g
                    .eng
                    .node_info(n)
                    .is_some_and(|i| i.state == phitex_defuse::NodeState::Inert)
            })
            .count() as u64;
        if crate::exec::obs_flag!("PHITEX_MEMO_CHECK")
            && let Some(l) = &self.g.loads
            && let Some(base) = l.memos.base.get()
        {
            for x in l.memos.check(&self.g.eng, &self.g.ops, &**base) {
                eprintln!("{x}");
            }
        }
        if crate::exec::obs_flag!("PHITEX_PKG_TRACE")
            && let Some(l) = &self.g.loads
        {
            let (yes, no) = l.memos.counts();
            eprintln!("pkgmemo: {yes} loads applied, {no} not");
        }
        if crate::exec::obs_flag!("PHITEX_PKG_TRACE") {
            let fresh = self.fresh_records(|_, k| !crate::pkgrec::is_node_key(k));
            for (_, n, src) in &self.nodes {
                let Some(k) = crate::pkgrec::load_key(src.text(&self.text)) else {
                    continue;
                };
                let st = self.g.eng.node_info(*n).map(|i| i.state);
                let r = fresh.iter().find(|(f, _)| *f == k).map(|(_, r)| {
                    (
                        r.files
                            .iter()
                            .map(|(n, h)| format!("{n}:{h:x}"))
                            .collect::<Vec<_>>(),
                        r.writes.len(),
                        r.reads.len(),
                    )
                });
                eprintln!(
                    "pkgrec: load {k} node {} state {st:?}: fresh {r:?}",
                    n.raw()
                );
            }
            // per load: its runs (speculative ones), and the fields its
            // record reads whose definition reaching it is another load's
            let v = self.g.eng.values();
            let keyed: Vec<(NodeId, String)> = self
                .nodes
                .iter()
                .filter_map(|(_, n, src)| {
                    Some((*n, crate::pkgrec::load_key(src.text(&self.text))?))
                })
                .collect();
            let log = self.g.ops.pkg_log.locked().clone();
            let mut chain: FxHashMap<String, u64> = FxHashMap::default();
            for (n, k) in &keyed {
                let runs = log.iter().filter(|r| r.0 == n.raw()).count();
                let spec = log.iter().filter(|r| r.0 == n.raw() && r.3).count();
                let mut deps: Vec<String> = Vec::new();
                if let Some((_, r)) = fresh.iter().find(|(f, _)| f == k) {
                    for f in &r.reads {
                        if let Some(p) = self.g.eng.reaching_def(*n, v.field(f))
                            && let Some((_, pk)) = keyed.iter().find(|(m, _)| *m == p)
                        {
                            *chain.entry(f.clone()).or_default() += 1;
                            deps.push(format!("{f} <- {pk}"));
                        }
                    }
                }
                let nd = deps.len();
                eprintln!(
                    "pkgrec: runs of {k}: {runs} ({spec} speculative); reads {nd} fields another load defined: {deps:?}"
                );
            }
            // the fields that still chain loads, by the number of loads
            // reading one from another
            let mut chain: Vec<(String, u64)> = chain.into_iter().collect();
            chain.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            eprintln!(
                "pkgrec: chaining fields ({}): {:?}",
                chain.len(),
                chain.iter().take(40).collect::<Vec<_>>()
            );
            eprintln!(
                "pkgrec: refuted by field {:?}; restarted by {:?}; speculations {} confirmed {} mispredicted {}",
                stats.refuted_by_field.iter().take(20).collect::<Vec<_>>(),
                stats.restarted_by,
                stats.speculations,
                stats.confirmations,
                stats.mispredictions
            );
        }
        if let Some(l) = &self.g.loads {
            (stats.pkg_applied, stats.pkg_not_applied) = l.memos.counts();
            stats.pkg_recorded = l.given[0].load(std::sync::atomic::Ordering::Relaxed);
            stats.pkg_optimistic = l.given[1].load(std::sync::atomic::Ordering::Relaxed);
            stats.node_recorded = l.given[2].load(std::sync::atomic::Ordering::Relaxed);
            // each prediction against what the load's last run published
            // (where a load ran in this evaluation: an edit's that ran
            // none compares nothing, every record not decoded again)
            let ran = !self.g.ops.pkg_log.locked().is_empty();
            let predicted = if ran {
                l.predicted.locked().clone()
            } else {
                FxHashMap::default()
            };
            if !predicted.is_empty() {
                let fresh: FxHashMap<String, crate::pkgrec::Rec> = self
                    .fresh_records(|_, k| predicted.contains_key(k))
                    .into_iter()
                    .collect();
                stats.pkg_predicted = predicted.len() as u64;
                stats.pkg_predict_wrong.clear();
                let mut keys: Vec<&String> = predicted.keys().collect();
                keys.sort();
                for k in keys {
                    let want = &predicted[k];
                    let Some(got) = fresh.get(k) else {
                        stats
                            .pkg_predict_wrong
                            .push(format!("{k}: (no record of its run)"));
                        continue;
                    };
                    let a: FxHashMap<&str, (bool, &[u8])> = want
                        .iter()
                        .map(|(n, g, b)| (n.as_str(), (*g, b.as_slice())))
                        .collect();
                    let b: FxHashMap<&str, (bool, &[u8])> = got
                        .values
                        .iter()
                        .map(|(n, g, b)| (n.as_str(), (*g, b.as_slice())))
                        .collect();
                    let mut wrong: Vec<&str> = a
                        .iter()
                        .filter(|(n, x)| b.get(*n) != Some(*x))
                        .map(|(n, _)| *n)
                        .chain(b.keys().filter(|n| !a.contains_key(*n)).copied())
                        .collect();
                    wrong.sort_unstable();
                    if wrong.is_empty() {
                        stats.pkg_predict_right += 1;
                    }
                    stats
                        .pkg_predict_wrong
                        .extend(wrong.into_iter().map(|f| format!("{k}: {f}")));
                }
            }
        }
        let log = self.g.ops.pkg_log.locked().clone();
        stats.pkg_runs = log.len() as u64;
        // the most load runs at once, and the span from the first's start
        // to the last's end
        let mut ev: Vec<(std::time::Instant, i64)> = Vec::with_capacity(2 * log.len());
        for &(_, a, b, _) in &log {
            ev.push((a, 1));
            ev.push((b, -1));
        }
        ev.sort_by(|x, y| x.0.cmp(&y.0).then(x.1.cmp(&y.1)));
        let (mut cur, mut max) = (0i64, 0i64);
        for &(_, d) in &ev {
            cur += d;
            max = max.max(cur);
        }
        stats.pkg_max_concurrent = usize::try_from(max).unwrap_or(0);
        stats.pkg_wall = match (ev.first(), ev.last()) {
            (Some(a), Some(b)) => b.0.duration_since(a.0),
            _ => std::time::Duration::ZERO,
        };
        // the loads on the critical chain (a walk of it: asked for)
        if !crate::exec::prof_flag!("PHITEX_PKG_STATS") {
            return;
        }
        let on: phitex_defuse::FxHashSet<u64> = self
            .g
            .eng
            .critical_chain()
            .iter()
            .map(|(n, _)| n.raw())
            .collect();
        stats.pkg_on_critical = loads.iter().filter(|n| on.contains(&n.raw())).count() as u64;
    }

    /// (observe) The persisted graph's probe (docs/spec-persisted-graph.md
    /// §9): the engine's state encoded and decoded, the client's values
    /// with it, and the build's own tables counted. Call between
    /// evaluations; the client's caches of ids are dropped as a
    /// collection drops them (`crate::collect`), nothing else changes.
    #[must_use]
    pub fn persist_probe(&self) -> (String, Vec<u8>) {
        let eng = &self.g.eng;
        let p = eng.persist_probe(Some(&mut |keep: &mut dyn FnMut(ValueId)| {
            eng.client_roots(keep);
        }));
        let line = format!(
            "{}; build: text {} B, text nodes {}, dlines {}, files read {}, pdf {} B; {}",
            p.line(),
            self.text.len(),
            self.nodes.len(),
            self.dlines.len(),
            self.files_read().len(),
            self.output_bytes().len(),
            self.persist_round_trip(),
        );
        (line, p.bytes)
    }

    /// (observe) The engine's half of the persisted graph, measured
    /// (docs/spec-persisted-graph.md §11, step 1): the engine exported
    /// with the client's roots (`Engine::export`), imported into a fresh
    /// graph's engine (`Engine::import`; the client's tables are step 2's
    /// and are not moved), every read of the import checked
    /// (`Engine::verify_reads`), and an evaluation of it with nothing
    /// changed, its runs. Nothing of this build changes.
    fn persist_round_trip(&self) -> String {
        let eng = &self.g.eng;
        let mut roots = Vec::new();
        eng.client_roots(&mut |x| roots.push(x));
        let t0 = std::time::Instant::now();
        let bytes = eng.export(&roots);
        let export_ms = t0.elapsed().as_secs_f64() * 1e3;
        let fresh = Graph::new(None, None, None, None);
        let t1 = std::time::Instant::now();
        let got = fresh.eng.import(&bytes);
        let import_ms = t1.elapsed().as_secs_f64() * 1e3;
        #[allow(clippy::cast_precision_loss, reason = "a duration in ms, printed")]
        let ms = |n: u64| n as f64 / 1e6;
        match got {
            Err(e) => format!(
                "persist-rt: export {export_ms:.1} ms {} B; import refused: {e}",
                bytes.len()
            ),
            Ok(got) => {
                let s = &got.stats;
                let t2 = std::time::Instant::now();
                let rc = fresh.eng.verify_reads();
                let verify_ms = t2.elapsed().as_secs_f64() * 1e3;
                let orig = eng.verify_reads();
                let threads = self.g.threads.max(1);
                let runs = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    fresh.eng.evaluate(threads).map(|r| r.runs)
                }));
                format!(
                    "persist-rt: export {export_ms:.1} ms {} B ({} roots); import {import_ms:.1} ms [check {:.1} values {:.1} ({}) decode {:.1} install {:.1} products {:.1} reads {:.1}] nodes {} records {} reads {} not-holding {}; verify {verify_ms:.1} ms: {} reads in {} nodes, failed {} (the build's own: {} reads, failed {}); evaluation after: {}",
                    bytes.len(),
                    roots.len(),
                    ms(s.check_ns),
                    ms(s.values_ns),
                    s.values,
                    ms(s.decode_ns),
                    ms(s.install_ns),
                    ms(s.products_ns),
                    ms(s.reads_ns),
                    s.nodes,
                    s.records,
                    s.reads,
                    s.not_holding,
                    rc.reads,
                    rc.nodes,
                    rc.failed,
                    orig.reads,
                    orig.failed,
                    match runs {
                        Ok(Ok(k)) => format!("{k} runs"),
                        Ok(Err(e)) => format!("error {e:?}"),
                        Err(_) => "panicked".to_owned(),
                    }
                )
            }
        }
    }

    /// The files the document's runs opened for reading, with a hash of
    /// the text each read, in the order read (the format's are in its
    /// key, [`Self::prelude_key`]).
    #[must_use]
    pub fn files_read(&self) -> Vec<(String, u64)> {
        let v = self.g.eng.values();
        self.g
            .eng
            .acc_value(self.unit, v.field("fread"))
            .map(|s| v.seq_to_vec(s))
            .unwrap_or_default()
            .into_iter()
            .map(|e| {
                (
                    self.host_name(str_of(v, crate::val::list_of(v, e)[0])),
                    crate::val::int_at(v, e, 1).cast_unsigned(),
                )
            })
            .collect()
    }

    /// What the last evaluation's link did with the exact PDF's pages:
    /// The units accumulator `field` holds now (a fold over the
    /// document: asked for, not counted after every evaluation).
    #[must_use]
    pub fn units_contributed(&self, field: &str) -> u64 {
        let v = self.g.eng.values();
        let n = self
            .g
            .eng
            .acc_value(self.unit, v.field(field))
            .map_or(0, |x| v.seq_to_vec(x).len());
        u64::try_from(n).unwrap_or(0)
    }

    /// `(placed, shipped again)`, the pages placed as their own steps
    /// wrote them and those it wrote again itself (none linked: zeros).
    #[must_use]
    pub fn link_pages(&self) -> (u64, u64) {
        let v = self.g.eng.values();
        let acc = self
            .g
            .eng
            .acc_value(self.unit, v.field(crate::pdfout::LINKED));
        acc.map(|a| v.seq_to_vec(a))
            .and_then(|es| es.last().copied())
            .map_or((0, 0), |e| {
                let xs = list_of(v, e);
                let n = |k: usize| {
                    xs.get(k)
                        .map_or(0, |&x| u64::try_from(int_of(v, x)).unwrap_or(0))
                };
                (n(0), n(1))
            })
    }

    /// The files the job wrote (`\openout`, `\write`), with their text,
    /// in the order first opened: what TeX leaves in them.
    #[must_use]
    pub fn files(&self) -> Vec<(String, String)> {
        self.files_shared().to_vec()
    }

    /// [`Build::files`], shared: the evaluation's list, not a copy of
    /// every file's text (a reader of their names only, the session's
    /// records of a build, copied them all at each keystroke).
    #[must_use]
    pub fn files_shared(&self) -> Arc<Vec<(String, String)>> {
        let fs = self.files_tex();
        if self.xe() || fs.iter().all(|(n, _)| n.is_ascii()) {
            return fs;
        }
        let mut m = self.memo.locked();
        if let Some((from, named)) = &m.files_named
            && Arc::ptr_eq(from, &fs)
        {
            return named.clone();
        }
        let named = Arc::new(
            fs.iter()
                .map(|(n, t)| (self.host_name(n.clone()), t.clone()))
                .collect::<Vec<_>>(),
        );
        m.files_named = Some((fs, named.clone()));
        named
    }

    /// [`Build::files_shared`] by TeX's names.
    fn files_tex(&self) -> Arc<Vec<(String, String)>> {
        let v = self.g.eng.values();
        let streams = self.g.eng.acc_value(self.unit, v.field("streams"));
        let mut m = self.memo.locked();
        if let Some((from, fs)) = &m.files
            && *from == streams
        {
            return fs.clone();
        }
        let fs = Arc::new(
            written_texts(v, streams)
                .into_iter()
                .map(|(n, t)| (n, crate::defer::resolve_marked_eng(&self.g.eng, &t)))
                .collect::<Vec<_>>(),
        );
        m.files = Some((streams, fs.clone()));
        fs
    }

    /// The files `\write18`'s commands made through the hook, as the last
    /// evaluation left them (`crate::shell`): name, bytes, `None` for a
    /// name a command removed. What `pdflatex` leaves in its directory
    /// (minted's `_minted/`).
    #[must_use]
    pub fn shell_files(&self) -> Vec<(String, Option<Vec<u8>>)> {
        self.g
            .shell_store
            .iter()
            .map(|(n, t)| {
                let b = t
                    .as_ref()
                    .map(|t| t.chars().map(|c| u8::try_from(c).unwrap_or(b'?')).collect());
                (self.host_name(n.clone()), b)
            })
            .collect()
    }

    /// What [`Build::wkeys`] is made from (the written files'
    /// accumulator, as a value): equal, the same key sets.
    #[must_use]
    pub fn wkeys_source(&self) -> Option<u64> {
        let v = self.g.eng.values();
        self.g
            .eng
            .acc_value(self.unit, v.field("streams"))
            .map(ValueId::raw)
    }

    /// The text a tool made as `name` (a `.bbl`, an `.ind`) of one of
    /// `written`, the files the job wrote ([`Build::files`]), as the last
    /// evaluation left it: what `\input` of `name` read.
    fn made_text(&self, written: &[(String, String)], name: &str) -> Option<String> {
        let v = self.g.eng.values();
        if !written
            .iter()
            .any(|(input, _)| crate::tools::made_names(input).iter().any(|o| o == name))
        {
            return None;
        }
        let defs = self
            .g
            .eng
            .defined_by_live(crate::tools::made_field(v, name));
        let &(_, x) = defs.first().filter(|_| defs.len() == 1)?;
        // (`[path, text, ..]`, as the run reads it)
        match list_of(v, x)[..] {
            [_, t, ..] => Some(str_of(v, t)),
            _ => None,
        }
    }

    /// What the tools made of the files the job wrote, as the last
    /// evaluation left it (the `.bbl`, the `.ind`): [`Options::made_init`]
    /// for a later session of the same document.
    #[must_use]
    pub fn export_made(&self) -> Vec<u8> {
        made_bytes(self.g.eng.values(), &self.made_values())
    }

    /// What [`Build::export_made`] is made from: each file a tool may
    /// make of the files written, and the definitions of it filed
    /// ([`phitex_defuse::Engine::defs_digest`]): the same, the same bytes
    /// (a value is never changed in place), found without a pass over
    /// every node's record per name.
    #[must_use]
    pub fn made_source(&self) -> u64 {
        let v = self.g.eng.values();
        let mut h = 0x6d61_6465;
        for (input, _) in self.files_tex().iter() {
            for o in crate::tools::made_names(input) {
                h = phitex_defuse::hash_words(
                    phitex_defuse::hash_bytes(h, o.as_bytes()),
                    &[self.g.eng.defs_digest(crate::tools::made_field(v, &o))],
                );
            }
        }
        h
    }

    /// The files the tools made, by name: their values as defined.
    fn made_values(&self) -> Vec<(String, ValueId)> {
        let v = self.g.eng.values();
        let mut made: Vec<(String, ValueId)> = Vec::new();
        for (input, _) in self.files_tex().iter() {
            for o in crate::tools::made_names(input) {
                if made.iter().any(|(n, _)| *n == o) {
                    continue;
                }
                let defs = self.g.eng.defined_by_live(crate::tools::made_field(v, &o));
                if let Some(&(_, x)) = defs.first()
                    && defs.len() == 1
                    && x != ValueId::UNIT
                {
                    made.push((o, x));
                }
            }
        }
        made
    }

    /// The key sets of the read-back files that only define,
    /// as the last build published them: [`Options::wkeys`] for a later
    /// session of the same document.
    #[must_use]
    pub fn wkeys(&self) -> Vec<(String, Vec<String>)> {
        let v = self.g.eng.values();
        let acc = |n: &str| self.g.eng.acc_value(self.unit, v.field(n));
        let text = written_as_text(v, acc("streams"));
        written_defs(v, acc("streams"))
            .into_iter()
            .filter(|(n, _)| !text.contains(n))
            .map(|(n, ds)| {
                let mut ks = vec![WRITTEN_KEY.to_owned()];
                ks.extend(ds.into_iter().map(|(f, _)| f));
                (self.host_name(n), ks)
            })
            .collect()
    }

    /// Whether the output is a PDF file (`\pdfoutput` at the first
    /// `\shipout`); else DVI.
    #[must_use]
    pub fn is_pdf(&self) -> bool {
        let v = self.g.eng.values();
        self.pdf_layout().is_some()
            || self
                .end_file()
                .is_some_and(|x| crate::assemble::file_bytes_shared(v, x).starts_with(b"%PDF"))
    }

    /// Whether pdfTeX leaves a PDF file of no bytes: a read-time write
    /// (`\immediate\pdfobj`, `\pdfximage`, `\pdfcatalog ...
    /// openaction`: hyperref's at `\begin{document}`) opened it
    /// (`check_pdfversion`), no page was shipped, and the job did not end
    /// on a fatal error. pdfTeX's header sits in its buffer, which only
    /// the finished file flushes ("No pages of output.").
    #[must_use]
    pub fn empty_pdf(&self) -> bool {
        let v = self.g.eng.values();
        self.g
            .eng
            .def_value(self.dvi, v.field(crate::assemble::END_OPENED))
            .is_some_and(|x| v.as_int(x).is_some_and(|n| n != 0))
            && self.pages().is_empty()
            && !self.fatal()
    }

    /// The PDF file's layout, the link's (none: a DVI file, or no file):
    /// its exact bytes made when asked ([`phitex_pdf::Layout::exact`]),
    /// or an update section of a file holding an earlier one
    /// ([`phitex_pdf::Updater`]).
    #[must_use]
    pub fn pdf_layout(&self) -> Option<phitex_pdf::Layout> {
        let v = self.g.eng.values();
        self.end_file()
            .and_then(|x| crate::assemble::file_layout(v, x))
    }

    /// The output file's bytes (the exact PDF file, made from its layout
    /// if not yet; a DVI file), without the log.
    #[must_use]
    pub fn output_bytes(&self) -> Arc<Vec<u8>> {
        let v = self.g.eng.values();
        self.end_file()
            .map(|x| crate::assemble::file_bytes_shared(v, x))
            .unwrap_or_default()
    }

    /// [`Self::output_bytes`] of the file as it is now, made when asked
    /// (from any thread, whatever the Build has become meanwhile).
    pub(crate) fn output_bytes_later(&self) -> Arc<dyn Fn() -> Arc<Vec<u8>> + Send + Sync> {
        let v = self.g.eng.values();
        match self.end_file() {
            Some(x) => crate::assemble::file_bytes_later(v, x),
            None => Arc::new(|| Arc::new(Vec::new())),
        }
    }

    /// Whether TeX's history is `error_message_issued` or worse: an
    /// error, or a `\\show` of any kind (§1293), was logged.
    #[must_use]
    pub fn errors_logged(&self) -> bool {
        let v = self.g.eng.values();
        self.g
            .eng
            .acc_value(self.unit, v.field(crate::run::LOG_ERRORS))
            .is_some_and(|x| int_of(v, x) > 0)
    }

    /// The log's error lines (`! ...`, and pdfTeX's fatal `pdftex_fail`'s
    /// `!pdfTeX error: ...`), read without laying the log out: none
    /// unless the errors' count says there are some.
    #[must_use]
    pub fn error_lines(&self) -> Vec<String> {
        let v = self.g.eng.values();
        let n = self
            .g
            .eng
            .acc_value(self.unit, v.field(crate::run::LOG_ERRORS))
            .map_or(0, |x| int_of(v, x));
        if n == 0 {
            return Vec::new();
        }
        let (error, errmsg) = (v.str("error"), v.str("errmsg"));
        let (fail, driver) = (v.str(crate::log::FAIL), v.str(crate::log::DRIVER));
        self.g
            .eng
            .acc_value(self.unit, v.field("log"))
            .map(|e| v.seq_to_vec(e))
            .unwrap_or_default()
            .into_iter()
            .flat_map(|x| {
                let xs = list_of(v, x);
                let k = xs.first().copied();
                let text = xs.get(1).map(|&t| str_of(v, t)).unwrap_or_default();
                if k == Some(fail) || k == Some(driver) {
                    // (`pdftex_fail`'s line, or xdvipdfmx's fatal one, its
                    // warnings before it left, as the log has it)
                    vec![text.rsplit('\n').next().unwrap_or_default().to_owned()]
                } else if k == Some(error) || k == Some(errmsg) {
                    vec![format!("! {text}.")]
                } else {
                    Vec::new()
                }
            })
            .collect()
    }

    /// How long a run of this build's later evaluations may read no new
    /// line before the build ends stuck ([`Options::stuck_after`]): a
    /// front end sets it from the cold build's time, so that an edit is
    /// held to what the document has shown it needs. `None`: no bound by
    /// time (the command and memory bounds stay).
    pub fn set_stuck_after(&self, d: Option<std::time::Duration>) {
        // (the runs' bound, `Run::watchdog`'s no-new-line rule: an edit's
        // only)
        self.g.ops.edit_stall_ms.store(
            d.map_or(0, |d| {
                u64::try_from(d.as_millis()).unwrap_or(u64::MAX).max(1)
            }),
            std::sync::atomic::Ordering::Relaxed,
        );
        let l = self.g.eng.limits();
        self.g
            .eng
            .set_limits(phitex_defuse::Limits { stall: d, ..l });
    }

    /// Whether the job ended on a fatal error (§93, `history =
    /// fatal_error_stop`).
    #[must_use]
    pub fn fatal(&self) -> bool {
        let v = self.g.eng.values();
        self.g
            .eng
            .acc_value(self.unit, v.field("log"))
            .is_some_and(|e| {
                // (the kind compared as a value: no string made per entry;
                // pdfTeX's `pdftex_fail` ends the job as fatally)
                let (fatal, fail) = (v.str("fatal"), v.str(crate::log::FAIL));
                v.seq_to_vec(e).into_iter().any(|x| {
                    list_of(v, x)
                        .first()
                        .is_some_and(|&k| k == fatal || k == fail)
                })
            })
    }

    /// The output file's value as the end node defined it
    /// ([`crate::assemble::END_FILE`]).
    fn end_file(&self) -> Option<ValueId> {
        let v = self.g.eng.values();
        self.g
            .eng
            .def_value(self.dvi, v.field(crate::assemble::END_FILE))
    }

    /// The output file (DVI or PDF) and the log.
    #[must_use]
    pub fn output(&self) -> (Vec<u8>, String) {
        let (b, log) = self.output_shared();
        (b.as_ref().clone(), log)
    }

    /// [`Build::output`], the file's bytes shared with the engine's
    /// (not copied).
    #[must_use]
    pub fn output_shared(&self) -> (Arc<Vec<u8>>, String) {
        let v = self.g.eng.values();
        let t0 = std::time::Instant::now();
        let key = (
            self.end_file(),
            self.g.eng.acc_value(self.unit, v.field("log")),
            self.g.eng.acc_value(self.unit, v.field("pagehash")),
            self.g.eval_errors.len(),
            // (the heads of the lines the log shows from a place on, as the
            // text has them now, `crate::log::HEAD_MARK`)
            phitex_defuse::hash_bytes(
                0,
                self.memo
                    .locked()
                    .log
                    .heads_now(&|r| self.line_text(r))
                    .concat()
                    .as_bytes(),
            ),
            // (the lines before the text's nodes: the log's reports name
            // lines by them, `crate::log::LINE_MARK`)
            self.g.ops.docs.locked().values().fold(
                self.dlines.iter().fold(0u64, |h, (&n, &k)| {
                    h.wrapping_add(phitex_defuse::hash_words(n, &[k.cast_unsigned()]))
                }),
                |h, d| {
                    d.locked().dlines.iter().fold(h, |h, (&n, &k)| {
                        h.wrapping_add(phitex_defuse::hash_words(n, &[k.cast_unsigned()]))
                    })
                },
            ),
        );
        crate::timeline::note("output: the key (log, pagehash folds)", t0.elapsed());
        if let Some((k, x)) = &self.memo.locked().output
            && *k == key
        {
            return x.clone();
        }
        let x = self.output_made();
        self.memo.locked().output = Some((key, x.clone()));
        x
    }

    /// A line as the text holds it, `\n` and `\r` and trailing spaces
    /// left out (as web2c's `input_line` reads it): what the log shows of
    /// its head ([`crate::log::HEAD_MARK`]'s request, [`crate::log::LineText`]).
    fn line_text(&self, req: &str) -> Option<String> {
        let nth = |text: &str, l: i64| {
            let i = usize::try_from(l.checked_sub(1)?).ok()?;
            text.split('\n')
                .nth(i)
                .map(|x| x.trim_end_matches(['\r', ' ']).to_owned())
        };
        let (kind, rest) = req.split_once(':')?;
        if kind == "f" {
            // (line LINE of file NAME: the document's, or a file's text)
            let (l, name) = rest.split_once(':')?;
            let l = l.parse::<i64>().ok()?;
            let bare = name.strip_prefix("./").unwrap_or(name);
            let main = self.opts.name.strip_prefix("./").unwrap_or(&self.opts.name);
            if bare == main || name == DOC_NAME {
                return nth(&self.text, l);
            }
            let text = self.g.file_text(name).or_else(|| self.g.file_text(bare))?;
            return nth(&text, l);
        }
        let (n, k) = rest.split_once(':')?;
        self.piece_line_text(n.parse().ok()?, k.parse().ok()?)
    }

    /// Line `k` of node `n`'s text as the text holds it (the document's,
    /// or a cut file's): [`Build::line_text`]'s piece.
    fn piece_line_text(&self, n: u64, k: u32) -> Option<String> {
        let nth = |text: &str, l: i64| {
            let i = usize::try_from(l.checked_sub(1)?).ok()?;
            text.split('\n')
                .nth(i)
                .map(|x| x.trim_end_matches(['\r', ' ']).to_owned())
        };
        if let Some(&d) = self.dlines.get(&n) {
            return nth(&self.text, d + i64::from(k));
        }
        if let Some(t) = self.g.ops.docs.locked().values().find_map(|d| {
            let d = d.locked();
            let l = d.dlines.get(&n).copied()?;
            nth(&d.text, l + i64::from(k))
        }) {
            return Some(t);
        }
        // (a piece of the rest of a file a run read the first lines of
        // itself, [`rest_lines`]: its file named by its first frame's
        // origin)
        let v = self.g.eng.values();
        let (frames, l) = self
            .g
            .ops
            .rest_lines
            .locked()
            .iter()
            .find_map(|(&f, &l)| (crate::run::frames_owner(v, f) == n).then_some((f, l)))?;
        let first = list_of(v, frames).first().copied()?;
        let name = str_of(v, *list_of(v, first).get(5)?);
        let bare = name.strip_prefix("./").unwrap_or(&name);
        let main = self.opts.name.strip_prefix("./").unwrap_or(&self.opts.name);
        if bare == main || name == DOC_NAME {
            return nth(&self.text, l + i64::from(k));
        }
        let text = self.g.file_text(&name).or_else(|| self.g.file_text(bare))?;
        nth(&text, l + i64::from(k))
    }

    fn output_made(&self) -> (Arc<Vec<u8>>, String) {
        let v = self.g.eng.values();
        let mut dvi: Arc<Vec<u8>> = self
            .end_file()
            .map(|x| crate::assemble::file_bytes_shared(v, x))
            .unwrap_or_default();
        let t0 = std::time::Instant::now();
        let n = self.pages().len();
        crate::timeline::note("output: the pages", t0.elapsed());
        let t0 = std::time::Instant::now();
        let mut memo = self.memo.locked();
        let fatal = memo.log.update(
            v,
            &self.opts.name,
            self.g.eng.acc_value(self.unit, v.field("log")),
            &|n| {
                self.dlines
                    .get(&n)
                    .copied()
                    .or_else(|| doc_file_line(&self.g.ops.docs, n))
                    .or_else(|| rest_line(v, &self.g.ops.rest_lines, n))
            },
            &|r| self.line_text(r),
        );
        // (TeX's fatal error removes pdfTeX's PDF file only: XeTeX's XDV
        // is closed with the pages shipped and xelatex's xdvipdfmx makes
        // the PDF of them, "! Emergency stop." then "Output written on
        // NAME.pdf (n pages)."; pdfTeX's `pdftex_fail` stops the job
        // before its PDF file is written)
        let fatal = fatal.filter(|&f| {
            f != crate::log::Fatal::Tex || (dvi.starts_with(b"%PDF") && self.opts.xetex.is_none())
        });
        crate::timeline::note(
            "output: the log laid out (fatal errors found)",
            t0.elapsed(),
        );
        // (pdfTeX §794: after a fatal error the PDF file is removed;
        // `pdftex_fail` (`utils.c`) says so on a line of its own)
        let end = if let Some(f) = fatal {
            dvi = Arc::default();
            if f == crate::log::Fatal::Fail {
                FAIL_END.to_owned()
            } else if f == crate::log::Fatal::Driver {
                crate::log::driver_end(&format!("{}.pdf", self.opts.jobname))
            } else {
                "!  ==> Fatal error occurred, no output PDF file produced!".to_owned()
            }
        } else if n == 0 {
            "No pages of output.".to_owned()
        } else {
            // §642 (pdfTeX §794): the file's name, its pages and bytes
            // (XeTeX's pages not made a PDF: its XDV, as `xelatex
            // -no-pdf` names it)
            let ext = if dvi.starts_with(b"%PDF") {
                "pdf"
            } else if self.opts.xetex.is_some() {
                "xdv"
            } else {
                "dvi"
            };
            format!(
                "Output written on {}.{ext} ({n} page{}, {} bytes).",
                self.opts.jobname,
                if n == 1 { "" } else { "s" },
                dvi.len()
            )
        };
        let log = memo.log.finish(&end);
        memo.end = end;
        (dvi, log)
    }

    /// The terminal of a job run with it on (`nonstop_mode`,
    /// `scroll_mode`), as pdfTeX prints it: `head` (the banner and what
    /// is said before the log opens), the events less those the log
    /// alone has (`\wlog`, and with `\tracingonline` not positive the
    /// diagnostics, shown boxes and `\openout` lines), laid out at the
    /// terminal's own columns, the end, `Transcript written on
    /// LOG_NAME.` ([`crate::log::terminal`]).
    #[must_use]
    pub fn terminal(&self, head: &str, log_name: &str) -> String {
        let _ = self.output_shared();
        let v = self.g.eng.values();
        let end = self.memo.locked().end.clone();
        // (pdfTeX's files said by their paths, as kpathsea found them)
        let path =
            |n: &str| (self.opts.finder)(&font_key(n)).map_or_else(|| n.to_owned(), |(p, _)| p);
        let layout = self.pdf_layout();
        let files = layout
            .as_ref()
            .map(phitex_pdf::Layout::font_files)
            .unwrap_or_default();
        let reads = layout
            .as_ref()
            .map(phitex_pdf::Layout::font_reads)
            .unwrap_or_default()
            .into_iter()
            .map(|(page, name)| {
                let n = name.map_or_else(
                    || "pdftex.map".to_owned(),
                    |n| String::from_utf8_lossy(&n).into_owned(),
                );
                (page, path(&n))
            })
            .collect();
        let fonts: String = files
            .iter()
            .map(|(n, subset)| {
                let p = path(&String::from_utf8_lossy(n));
                if *subset {
                    format!("<{p}>")
                } else {
                    format!("<<{p}>>")
                }
            })
            .collect();
        crate::log::terminal(
            v,
            &self.opts.name,
            self.g.eng.acc_value(self.unit, v.field("log")),
            &|n| {
                self.dlines
                    .get(&n)
                    .copied()
                    .or_else(|| doc_file_line(&self.g.ops.docs, n))
                    .or_else(|| rest_line(v, &self.g.ops.rest_lines, n))
            },
            &|r| self.line_text(r),
            &crate::log::TermParts {
                head,
                end: &end,
                log_name: &names::to_tex(self.xe(), log_name),
                reads,
                fonts,
            },
        )
    }

    /// A node by its raw id ([`Stats::reruns`]): its operation and
    /// the start of its first argument.
    #[must_use]
    pub fn describe_node(&self, raw: u64) -> String {
        describe(&self.g.eng, phitex_defuse::NodeId::from_raw(raw))
    }

    /// Up to three defined control sequences within two edits of `name`,
    /// for an undefined one's help: those the document's text `doc` has
    /// first, then nearest first; a name with a character not a letter
    /// only when `name` has it too (a format's internal names left out).
    fn near_names(&self, name: &str, doc: &str, known: &mut Option<Vec<String>>) -> Vec<String> {
        if name.is_empty() {
            return Vec::new();
        }
        let known = known.get_or_insert_with(|| {
            let v = self.g.eng.values();
            let mut names: Vec<String> = self
                .prelude
                .env
                .names()
                .filter_map(|k| k.strip_prefix("cs:").map(str::to_owned))
                .collect();
            // TeX82's primitives live in the primitive table, not the
            // environment (INITEX's §226 `primitive` calls)
            names.extend(crate::prims::PRIMS.iter().map(|p| p.0.to_owned()));
            let f = v.field("defs");
            if let Some(d) = self.g.eng.acc_value(self.unit, f) {
                for l in v.seq_to_vec(d) {
                    for n in list_of(v, l) {
                        if let Some(c) = field_name(v, Field(n)).strip_prefix("cs:") {
                            names.push(c.to_owned());
                        }
                    }
                }
            }
            names.sort_unstable();
            names.dedup();
            names
        });
        let mut near: Vec<(bool, usize, &String)> = known
            .iter()
            .filter(|k| k.as_str() != name)
            .filter(|k| k.chars().all(|c| c.is_alphabetic() || name.contains(c)))
            .filter_map(|k| {
                let d = edit_distance(name, k);
                (d <= 2).then(|| (!uses_name(doc, k), d, k))
            })
            .collect();
        near.sort();
        near.into_iter()
            .take(3)
            .map(|(_, _, k)| k.clone())
            .collect()
    }

    /// Each diagnostic's message and what it holds of its line, as the
    /// runs made them ([`Run::diag_place`]).
    #[must_use]
    pub fn diagnostic_places(&self) -> Vec<(String, String)> {
        let v = self.g.eng.values();
        self.g
            .eng
            .acc_value(self.unit, v.field("diags"))
            .map(|s| v.seq_to_vec(s))
            .unwrap_or_default()
            .into_iter()
            .map(|e| {
                let xs = list_of(v, e);
                let s = |i: usize| xs.get(i).map(|&x| str_of(v, x)).unwrap_or_default();
                (s(1), s(5))
            })
            .collect()
    }

    /// The diagnostics of the last build or edit: TeX's errors and
    /// warnings (box reports, missing characters) where the input was,
    /// and the engine's evaluation errors; by file, then byte.
    #[must_use]
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        let key = (self.settles, self.text.len());
        if let Some((k, d)) = self.diags_last.locked().as_ref()
            && *k == key
        {
            return d.clone();
        }
        let d = self.diagnostics_out(self.diagnostics_made(false));
        *self.diags_last.locked() = Some((key, d.clone()));
        d
    }

    /// [`Build::diagnostics`]'s errors alone, at their places (with the
    /// engine's own at no place): what an edit shows at once, its
    /// warnings placed later, when the editing pauses. The warnings are
    /// not placed, and what the next [`Build::diagnostics`] keeps from
    /// the last one stays as it is.
    #[must_use]
    pub fn error_diagnostics(&self) -> Vec<Diagnostic> {
        let key = (self.settles, self.text.len());
        if let Some((k, d)) = self.diags_last.locked().as_ref()
            && *k == key
        {
            return d
                .iter()
                .filter(|d| d.severity != Severity::Warning || d.range == (0, 0))
                .cloned()
                .collect();
        }
        self.diagnostics_out(self.diagnostics_made(true))
    }

    /// Which evaluation the build's results are of: the build's number
    /// in the process and the evaluations it settled. The same key, the
    /// same results (a rebuild that settled nothing).
    #[must_use]
    pub fn settled_key(&self) -> (u64, u64) {
        (self.serial, self.settles)
    }

    /// [`Build::diagnostics`], made; `errors_only`: TeX's warnings left
    /// out, not placed ([`Build::error_diagnostics`]).
    #[allow(clippy::too_many_lines)]
    fn diagnostics_made(&self, errors_only: bool) -> Vec<Diagnostic> {
        let t_spans = std::time::Instant::now();
        let v = self.g.eng.values();
        // the document's text and its nodes' spans: the text itself where
        // the nodes cover it in order (every document), not a copy
        let contiguous = {
            let mut at = 0;
            self.nodes.iter().all(|(_, _, src)| {
                let Src::Doc(s, e) = *src;
                let ok = s == at;
                at = e;
                ok
            }) && self.nodes.last().is_none_or(|(_, _, src)| {
                let Src::Doc(_, e) = *src;
                e >= self.text.len()
            })
        };
        let mut owned = String::new();
        let mut spans = Vec::with_capacity(self.nodes.len());
        for (_, _, src) in &self.nodes {
            if contiguous {
                let Src::Doc(s, _) = *src;
                spans.push(s.min(self.text.len()));
            } else {
                spans.push(owned.len());
                owned.push_str(src.text(&self.text));
            }
        }
        let doc: &str = if contiguous { &self.text } else { &owned };
        // (the document's line starts, once: a diagnostic's line by a
        // search, not by counting the text before it)
        crate::timeline::note("diagnostics: the nodes' spans", t_spans.elapsed());
        let t_lines = std::time::Instant::now();
        let mut kept = self.lines.locked();
        let made;
        let doc_lines: &[usize] = if contiguous {
            kept.get_or_insert_with(|| line_starts(doc))
        } else {
            made = line_starts(doc);
            &made
        };
        crate::timeline::note("diagnostics: the document's line starts", t_lines.elapsed());
        // (an offset of the canonical text as the file's: the same line,
        // the same column, at most its end; the canonical text has a
        // comment's text and a line's blanks at its end left out)
        let raw = (contiguous && self.canon)
            .then_some(self.raw.as_deref())
            .flatten();
        let raw_lines = raw.map(line_starts);
        let to_raw = |o: usize| -> usize {
            let (Some(raw), Some(r)) = (raw, raw_lines.as_ref()) else {
                return o;
            };
            let l = doc_lines.partition_point(|&x| x <= o).saturating_sub(1);
            let col = o - doc_lines.get(l).copied().unwrap_or(0);
            let end = r.get(l + 1).map_or(raw.len(), |&x| x.saturating_sub(1));
            (r.get(l).copied().unwrap_or(0) + col).min(end)
        };
        // (a place in the raw text, or the document's own, as its file's
        // byte: the text holds one character a byte of the file)
        // (made at the first diagnostic in the document's text)
        let doc_bytes = std::cell::OnceCell::new();
        let doc_byte = |o: usize| {
            let bs = doc_bytes.get_or_init(|| crate::origins::Bytes::of(raw.unwrap_or(doc)));
            usize::try_from(bs.at(u32::try_from(o).unwrap_or(u32::MAX))).unwrap_or(o)
        };
        let mut file_bytes: FxHashMap<String, crate::origins::Bytes> = FxHashMap::default();
        let xe = self.opts.xetex.is_some();
        // the node of the text a node is under, by its parents: the text's
        // nodes by id made only for a diagnostic placed by its node alone
        let mut top_map: Option<phitex_defuse::FxHashMap<u64, usize>> = None;
        let mut top = |node: u64| -> usize {
            let m = top_map.get_or_insert_with(|| {
                self.nodes
                    .iter()
                    .enumerate()
                    .map(|(i, (_, n, _))| (n.raw(), i))
                    .collect()
            });
            let mut n = phitex_defuse::NodeId::from_raw(node);
            loop {
                if let Some(&i) = m.get(&n.raw()) {
                    return i;
                }
                match self.g.eng.node_info(n).and_then(|i| i.parent) {
                    Some(p) => n = p,
                    None => return 0,
                }
            }
        };
        let docname = self.opts.name.clone();
        let mut out = Vec::new();
        // the control sequences defined, gathered at the first undefined one
        let mut known: Option<Vec<String>> = None;
        let f = v.field("diags");
        let entries = self
            .g
            .eng
            .acc_value(self.unit, f)
            .map(|s| v.seq_to_vec(s))
            .unwrap_or_default();
        let t_entries = std::time::Instant::now();
        let n_entries = entries.len();
        // (an `\input` file's text, read once a call, not once an entry)
        let mut files: phitex_defuse::FxHashMap<String, Arc<str>> =
            phitex_defuse::FxHashMap::default();
        // (each file's line starts, made once a call)
        let mut file_lines: FxHashMap<String, Vec<usize>> = FxHashMap::default();
        // (the files the job wrote, as it wrote them: made once a call,
        // at the first diagnostic in one)
        let mut written: Option<Vec<(String, String)>> = None;
        // (each text node's move since it was sliced, by its index)
        let mut shifts: phitex_defuse::FxHashMap<usize, i64> = phitex_defuse::FxHashMap::default();
        // (and each cut file's pieces', [`DocFile::shifts`])
        let doc_shifts: FxHashMap<u64, (ValueId, i64)> = self
            .g
            .ops
            .docs
            .locked()
            .values()
            .flat_map(|d| {
                d.locked()
                    .shifts
                    .iter()
                    .map(|(&k, &x)| (k, x))
                    .collect::<Vec<_>>()
            })
            .collect();
        // (errors alone: none taken from the kept ones, none kept)
        let memo_old = if errors_only {
            FxHashMap::default()
        } else {
            std::mem::take(&mut *self.diag_memo.locked())
        };
        let mut memo_new: FxHashMap<u64, Diagnostic> = FxHashMap::default();
        for e in entries {
            let xs = list_of(v, e);
            let int = |i: usize| xs.get(i).map_or(0, |&x| int_of(v, x));
            let kind = int(0);
            if errors_only && kind != 1 {
                continue;
            }
            let message = xs.get(1).map(|&x| str_of(v, x)).unwrap_or_default();
            let seg = xs.get(5).map(|&x| str_of(v, x)).unwrap_or_default();
            let loc = usize::try_from(int(6)).unwrap_or(0);
            let units: Vec<u32> = seg.chars().take(loc).map(u32::from).collect();
            let in_doc = xs.get(2).is_some_and(|&n| str_of(v, n) == DOC_NAME);
            // (whose text the line is, [`crate::run::DiagPlace`]: a run
            // reads on into the next node's or piece's lines, which move
            // with that one, not with the running node)
            let whose = xs
                .get(8)
                .filter(|&&o| o != ValueId::UNIT)
                .map(|&o| u64::from_ne_bytes(int_of(v, o).to_ne_bytes()));
            let file_text: Arc<str>;
            // (the document's text node the line is in: where a culprit
            // is looked for past the line, [`culprit`])
            let mut node_from: Option<usize> = None;
            // (where TeX read no line: the node's text, its start to the
            // next node's, where an undefined name is looked for)
            let mut node_text: Option<(usize, usize)> = None;
            let (file, text, at): (String, &str, usize) = if int(3) >= 0 && in_doc {
                // a line of the document's own text: the position the
                // node's frame carries is the byte in the document as the
                // text node was sliced, moved by as much as an edit since
                // moved that node (a node an edit left keeps its text, and
                // the positions in it, [`apply_text`])
                let node = whose
                    .filter(|&o| {
                        self.g
                            .eng
                            .node_info(phitex_defuse::NodeId::from_raw(o))
                            .is_some()
                    })
                    .unwrap_or_else(|| u64::from_ne_bytes(int(4).to_ne_bytes()));
                let i = top(node);
                let shift = *shifts.entry(i).or_insert_with(|| {
                    let n = self.nodes.get(i).map(|x| x.1);
                    let sliced = n
                        .and_then(|n| self.g.eng.node_info(n))
                        .and_then(|info| info.args.first().copied())
                        .and_then(|fs| list_of(v, fs).first().copied())
                        .map(|f| list_of(v, f))
                        .filter(|xs| xs.first().is_some_and(|&t| str_of(v, t) == "s"))
                        .and_then(|xs| xs.get(6).map(|&p| int_of(v, p)));
                    let now = spans.get(i).copied().and_then(|s| i64::try_from(s).ok());
                    match (sliced, now) {
                        (Some(a), Some(b)) if contiguous => b - a,
                        _ => 0,
                    }
                });
                // (the column a count of the line's units: XeTeX's are
                // its bytes decoded, [`column_in`])
                let start = usize::try_from(int(3) + shift).unwrap_or(0);
                let at = column_in(doc, start, &units, xe);
                node_from = spans.get(i).copied();
                (docname.clone(), doc, at)
            } else if xs
                .get(2)
                .is_some_and(|&n| v.with_str(n, |t| t == crate::chunks::PLACE) == Some(true))
                && let Some(start) = crate::chunks::line_start(
                    &self.ini,
                    doc,
                    u64::from_ne_bytes(int(7).to_ne_bytes()),
                    u32::try_from(int(3)).unwrap_or(u32::MAX),
                )
            {
                // a line of a format's text read from its chunks: placed
                // by its chunk and its line in it, as the chunks are now
                let at = column_in(doc, start, &units, xe);
                node_from = Some(0);
                (docname.clone(), doc, at)
            } else if int(3) >= 0
                && let Some(&n) = xs.get(2)
                && n != ValueId::UNIT
                && v.with_str(n, |t| t == crate::chunks::PLACE) != Some(true)
            {
                // a line of an `\input` file: its characters are bytes
                let name = str_of(v, n);
                // (a file the job writes and reads back, an `.aux` or a
                // `.toc`: the text it wrote, which a settled build read
                // back; a tool's output, a `.bbl`: the text the build was
                // given, its `file:` value. Both as characters, one per
                // byte. The finder has none of them, or a stale copy on
                // disk, and every error in one was placed at its first
                // line: "paper.bbl:1" for an error on line 16)
                file_text = files
                    .entry(name.clone())
                    .or_insert_with(|| {
                        let bare = name.trim_start_matches("./");
                        if self
                            .g
                            .written
                            .iter()
                            .any(|w| w.trim_start_matches("./") == bare)
                            && let Some((_, t)) = written
                                .get_or_insert_with(|| self.files_tex().to_vec())
                                .iter()
                                .find(|(n, _)| n.trim_start_matches("./") == bare)
                        {
                            return t.as_str().into();
                        }
                        if let Some(t) = self.made_text(
                            written.get_or_insert_with(|| self.files_tex().to_vec()),
                            bare,
                        ) {
                            return t.into();
                        }
                        // (else the text the build holds, its `file:` value or
                        // a cut file's text, as an edit left it: where the
                        // places are; the finder's, a file on disk an
                        // editor's buffer or an edit has changed since, is
                        // the last resort)
                        if let Some(t) = self.g.file_text(&name).or_else(|| self.g.file_text(bare))
                        {
                            return t;
                        }
                        (self.opts.finder)(bare)
                            .map(|(_, bytes)| latin1(&bytes).into())
                            .unwrap_or_default()
                    })
                    .clone();
                // (a cut file's line: the place its piece was made at,
                // moved as far as an edit of the file moved the piece,
                // [`DocFile::shifts`])
                let node =
                    phitex_defuse::NodeId::from_raw(u64::from_ne_bytes(int(4).to_ne_bytes()));
                // (the piece whose frames the line is of: its move, none
                // where it has not moved since it was made)
                let shift = match whose {
                    Some(o) => doc_shifts
                        .values()
                        .find(|(fs, _)| crate::run::frames_owner(v, *fs) == o)
                        .map_or(0, |&(_, d)| d),
                    None => piece_shift(&self.g.eng, &doc_shifts, node),
                };
                // (the line's place a byte of the file's text, one
                // character per byte of the file,
                // [`crate::run::FileRest::line_at`]; the column a count of
                // the line's units, [`column_in`])
                let start = usize::try_from(int(3) + shift).unwrap_or(0);
                // (a line of a file's rest a cut left: its number)
                let by_line = xs
                    .get(7)
                    .is_some_and(|&u| v.with_str(u, |t| t == crate::run::BY_LINE) == Some(true));
                let start = if by_line {
                    crate::run::byte_of_line(&file_text, start)
                } else {
                    start
                };
                let at = column_in(&file_text, start, &units, xe);
                (name, &*file_text, at)
            } else {
                let node = u64::from_ne_bytes(int(4).to_ne_bytes());
                let i = top(node);
                let from = spans.get(i).copied().unwrap_or(0);
                if seg.is_empty() {
                    node_text = Some((from, spans.get(i + 1).copied().unwrap_or(doc.len())));
                }
                // (the line as the text holds it: its characters, or, read
                // by XeTeX, their UTF-8 bytes one character each)
                let held: String = if xe {
                    tex_chars(seg.as_bytes())
                } else {
                    seg.clone()
                };
                let at = doc
                    .get(from..)
                    .and_then(|d| {
                        (!seg.is_empty())
                            .then(|| d.find(&seg).or_else(|| d.find(&held)))
                            .flatten()
                    })
                    .map_or(from, |k| column_in(doc, from + k, &units, xe));
                let at = if self.nodes.is_empty() { 0 } else { at };
                // (the text's end met with an argument or a definition
                // open, §338, and §360's abort after it: TeX read no line
                // there, `<*> paper.tex`. Placed after the brace the
                // runaway opened, the first one the text from the node's
                // start leaves open, where the culprit is the command
                // before it (`\textbf{bold words`, `\section{Results`);
                // else at the text's end. At the node's start, it named
                // the paragraph the run began at, lines above, an
                // abstract's for a `\textbf` left open in the last one)
                let at = if seg.is_empty() && at_text_end(&message) {
                    runaway_open(doc, from).unwrap_or(doc.len())
                } else {
                    at
                };
                (docname.clone(), doc, at)
            };
            // the line around `at`, a byte of the text (the document's,
            // or a file's: one character per byte of the file)
            let b = if text.is_char_boundary(at.min(text.len())) {
                at.min(text.len())
            } else {
                0
            };
            let head = &text[..b];
            // (the document's line by its line starts; a file's by its own,
            // made once a call)
            let line = if file == docname {
                doc_lines.partition_point(|&k| k <= b)
            } else {
                file_lines
                    .entry(file.clone())
                    .or_insert_with(|| line_starts(text))
                    .partition_point(|&k| k <= b)
            };
            // (placed by the last call: the same entry at the same place
            // in the same line, of the same number: an edit that adds a
            // line before it and leaves the bytes before it as many, a word
            // made a wider character, moves its line, and the message's
            // "on input line N" with it; the place kept was a line early)
            let key = {
                let ls = head.rfind('\n').map_or(0, |k| k + 1);
                let le = text[b..].find('\n').map_or(text.len(), |k| b + k);
                phitex_defuse::hash_words(
                    phitex_defuse::hash_bytes(e.raw(), &text.as_bytes()[ls..le]),
                    &[
                        u64::try_from(at).unwrap_or(0),
                        phitex_defuse::hash_bytes(0, file.as_bytes()),
                        u64::try_from(line).unwrap_or(0),
                    ],
                )
            };
            // (an undefined name's help names the names defined near it,
            // which the edit may have changed: placed again)
            if let Some(d) = memo_old
                .get(&key)
                .filter(|_| message != "Undefined control sequence")
            {
                memo_new.insert(key, d.clone());
                out.push(d.clone());
                continue;
            }
            let ls = head.rfind('\n').map_or(0, |k| k + 1);
            let le = text[b..].find('\n').map_or(text.len(), |k| b + k);
            let before: String = text[ls..b].to_owned();
            let after: String = text[b..le].trim_end_matches('\r').to_owned();
            // (a written warning's continuation lines are its help)
            let (message, more) = match message.split_once('\n') {
                Some((m, h)) if kind == 3 => (m.to_owned(), Some(h.to_owned())),
                _ => (message, None),
            };
            // (a line number the format wrote, `\on@line`'s, is a mark the
            // log's layout resolves ([`crate::log::LINE_MARK`]): here it
            // is the line read when the text was written, this one)
            let mark = |m: String| {
                if m.contains(crate::log::LINE_MARK) {
                    m.replace(crate::log::LINE_MARK, &line.to_string())
                } else {
                    m
                }
            };
            let (message, more) = (mark(message), more.map(mark));
            let undefined = message == "Undefined control sequence";
            // the culprit's bytes in `text`: an undefined name is the one
            // just read; else the command whose argument holds the key
            // the message names, the control sequence it names, or the
            // last one read before a written warning ([`culprit`])
            let found = if undefined {
                // (the name alone: TeX reads on past it where it was in an
                // argument, `\\textlang{arabic}{... \\foo ...}` read whole)
                let just = before
                    .rfind('\\')
                    .map(|k| (ls + k, ls + k + cs_len(&before[k..])));
                // (the name TeX read, [`crate::run::Run::diag_at`]: the one
                // on the line where it is the last read; else its last
                // spelling in the text TeX read it from, the node's, lines
                // above; where TeX read no line (a beamer frame's body, read
                // whole as an argument and run from its tokens: `\arwTHE` on
                // line 165, TeX at `l.175 \end{frame}`), its first in the
                // node's text; else none, never another command of the line
                // (`{\darkslide` underlined as not defined))
                match xs.get(9).map(|&x| str_of(v, x)).filter(|n| !n.is_empty()) {
                    Some(n) => just
                        .filter(|&(a, z)| text.get(a..z) == Some(n.as_str()))
                        .or_else(|| {
                            if let Some((a, z)) = node_text {
                                first_cs_token(text.get(a..z)?, &n)
                                    .map(|k| (a + k, a + k + n.len()))
                            } else {
                                let from = node_from.map_or(ls, |f| f.min(ls));
                                last_cs_token(&text[from..b], &n)
                                    .map(|k| (from + k, from + k + n.len()))
                            }
                        })
                        .or(Some((b, b))),
                    None => just,
                }
            } else if (kind == 1 || kind == 3) && !message.starts_with("*** (job aborted") {
                // (§360's abort names `\end` as what it found none of: no
                // culprit, the place the text's end has, [`at_text_end`];
                // as a culprit, the last `\end{align}` read before the
                // runaway, a line above the runaway's error)
                // (from the node's start, and at least from the line
                // with text before this one: a command that looked ahead
                // for an optional argument, `\newfontfamily\x{F}`, fails
                // with TeX on the next line, which may be the next node's)
                let prev = {
                    let mut p = ls;
                    while p > 0 {
                        let s = text[..p - 1].rfind('\n').map_or(0, |k| k + 1);
                        p = s;
                        // (blank lines and comments' lines read past)
                        if text[s..ls]
                            .lines()
                            .any(|l| !l.trim().is_empty() && !l.trim_start().starts_with('%'))
                        {
                            break;
                        }
                    }
                    p
                };
                let from = node_from.map_or(prev, |f| f.min(prev));
                culprit(&message, text, ls, b, from, kind == 3)
            } else {
                None
            };
            // (places in `text`, made the file's bytes below)
            let (start, end) = found.unwrap_or((b, b));
            // (a culprit on a line read before TeX's, or after the node's
            // start where TeX read no line (its tokens run, a beamer
            // frame's body): the diagnostic's line is the culprit's,
            // TeX's stays in the context)
            let place_line = if start < ls || start > le {
                if file == docname {
                    doc_lines.partition_point(|&k| k <= start)
                } else {
                    file_lines
                        .get(&file)
                        .map_or(line, |ls| ls.partition_point(|&k| k <= start))
                }
            } else {
                line
            };
            // (the context as TeX shows the line: the file's bytes read as
            // UTF-8 where they are, not one character a byte)
            let (shown_before, shown_after) = (shown(&before), shown(&after));
            let lead = format!("l.{line} ");
            // (the levels above TeX's line, as the log lays them out: a
            // macro's, its arguments, tokens put back, `crate::context`)
            let above = xs
                .get(10)
                .map(|&x| crate::log::context_lines(&str_of(v, x)))
                .filter(|a| !a.is_empty())
                .map(|a| a + "\n")
                .unwrap_or_default();
            let context = format!(
                "{above}{lead}{shown_before}\n{}{shown_after}",
                " ".repeat(lead.len() + shown_before.chars().count())
            );
            let help = if undefined {
                let mut h = "The control sequence at the end of the top line\n\
                 of your error message was never \\def'ed. If you have\n\
                 misspelled it (e.g., `\\hobx'), type `I' and the correct\n\
                 spelling (e.g., `I\\hbox'). Otherwise just continue,\n\
                 and I'll forget about whatever was undefined."
                    .to_owned();
                let name = before.rfind('\\').map_or("", |k| &before[k + 1..]);
                let near = self.near_names(name, doc, &mut known);
                if !near.is_empty() {
                    let l: Vec<String> = near.iter().map(|n| format!("\\{n}")).collect();
                    let _ = std::fmt::Write::write_fmt(
                        &mut h,
                        format_args!("\nDid you mean {}?", l.join(", ")),
                    );
                }
                Some(h)
            } else {
                more
            };
            // (the file's bytes: the text holds one character a byte of
            // its file, [`crate::origins::Bytes`])
            let (start, end) = if file == docname {
                (doc_byte(to_raw(start)), doc_byte(to_raw(end)))
            } else {
                let bs = file_bytes
                    .entry(file.clone())
                    .or_insert_with(|| crate::origins::Bytes::of(text));
                let at = |p: usize| {
                    usize::try_from(bs.at(u32::try_from(p).unwrap_or(u32::MAX))).unwrap_or(p)
                };
                (at(start), at(end))
            };
            let d = Diagnostic {
                file,
                range: (start, end),
                line: place_line,
                severity: match kind {
                    0 | 3 => Severity::Warning,
                    1 => Severity::Error,
                    _ => Severity::Diagnostic,
                },
                message,
                context,
                help,
            };
            memo_new.insert(key, d.clone());
            out.push(d);
        }
        if !errors_only {
            *self.diag_memo.locked() = memo_new;
        }
        // pdfTeX's fatal `pdftex_fail` (the output's: a font without a
        // map entry), or XeTeX's driver's: at no place of the text, so at
        // its end, where the job stopped; its message as pdfTeX's line has
        // it but for the `!`, what pdfTeX (XeTeX) says under it its help
        let (fail, driver) = (v.str(crate::log::FAIL), v.str(crate::log::DRIVER));
        for x in self
            .g
            .eng
            .acc_value(self.unit, v.field("log"))
            .map(|e| v.seq_to_vec(e))
            .unwrap_or_default()
        {
            let xs = list_of(v, x);
            // (xdvipdfmx's fatal error, its last line: the warnings before
            // it and XeTeX's words after it its help)
            let all = xs.get(1).map(|&t| str_of(v, t)).unwrap_or_default();
            let (before, text) = all.rsplit_once('\n').unwrap_or(("", &all));
            let help = match xs.first() {
                Some(&k) if k == fail => FAIL_END.to_owned(),
                Some(&k) if k == driver => {
                    let end = crate::log::driver_end(&format!("{}.pdf", self.opts.jobname));
                    if before.is_empty() {
                        end
                    } else {
                        format!("{before}\n{end}")
                    }
                }
                _ => continue,
            };
            let end = doc.trim_end_matches(['\n', '\r']).len();
            let at = doc_byte(to_raw(end));
            out.push(Diagnostic {
                file: docname.clone(),
                range: (at, at),
                line: doc_lines.partition_point(|&k| k <= end).max(1),
                severity: Severity::Error,
                message: text.strip_prefix('!').unwrap_or(text).to_owned(),
                context: String::new(),
                help: Some(help),
            });
        }
        crate::timeline::note(
            &format!("diagnostics: {n_entries} entries"),
            t_entries.elapsed(),
        );
        self.why_read_stopped(&mut out);
        out.extend(self.prelude.diags.iter().cloned());
        for m in &self.g.eval_warnings {
            out.push(Diagnostic {
                file: docname.clone(),
                range: (0, 0),
                line: 1,
                severity: Severity::Warning,
                message: m.clone(),
                context: String::new(),
                help: None,
            });
        }
        for m in self
            .prelude
            .errors
            .iter()
            .chain(&self.g.eval_errors)
            .chain(&self.g.no_fixpoint)
        {
            out.push(Diagnostic {
                file: docname.clone(),
                range: (0, 0),
                line: 1,
                severity: Severity::Error,
                message: m.clone(),
                context: String::new(),
                help: None,
            });
        }
        self.fonts_note(&mut out);
        out.sort_by(|a, b| (&a.file, a.range.0).cmp(&(&b.file, b.range.0)));
        out
    }

    /// A job stopped at `\read` in a run that cannot ask (`*** (cannot
    /// \read from terminal in nonstop modes)`): LaTeX asks so after saying
    /// why with a message, not an error (`\@missingfileerror`'s "!
    /// LaTeX Error: File x.sty not found.", typed out). That line, the
    /// last such before the stop, is the diagnostic's message, the stop its
    /// help; without it the reason was not shown at all. The log is not
    /// changed.
    fn why_read_stopped(&self, out: &mut [Diagnostic]) {
        let Some(d) = out.iter_mut().find(|d| {
            d.severity == Severity::Error
                && d.message.starts_with("*** (cannot \\read from terminal")
        }) else {
            return;
        };
        let v = self.g.eng.values();
        let mut why = None;
        for x in self
            .g
            .eng
            .acc_value(self.unit, v.field("log"))
            .map(|e| v.seq_to_vec(e))
            .unwrap_or_default()
        {
            let xs = list_of(v, x);
            let Some(&t) = xs.get(1) else { continue };
            let text = str_of(v, t);
            let nl = xs.get(2).map_or(-1, |&n| int_of(v, n));
            let nl = u32::try_from(nl)
                .ok()
                .and_then(char::from_u32)
                .unwrap_or('\n');
            for line in text.split([nl, '\n']) {
                if let Some(m) = line.trim_start().strip_prefix("! ")
                    && m.contains("Error")
                {
                    why = Some(m.trim_end().trim_end_matches('.').to_owned());
                }
            }
            if str_of(v, xs[0]) == "error" && text.starts_with("*** (cannot") {
                break;
            }
        }
        if let Some(m) = why {
            let stop = std::mem::replace(&mut d.message, m);
            d.help = Some(format!(
                "LaTeX then asks for what to do, and a run that cannot ask stops there ({stop}), as pdflatex does"
            ));
            // (the message now names the file: its command is the culprit)
            self.place_culprit(d);
        }
    }

    /// `d`'s range as [`culprit`] finds it for its message on the line
    /// it is at: for a diagnostic whose message is given after its place
    /// was made ([`Build::why_read_stopped`]: a file not found, named in
    /// quotes by the message at the stop after it, so `\input{x}`).
    fn place_culprit(&self, d: &mut Diagnostic) {
        // (the document's range is in its raw text's bytes; a file's in
        // its characters, which are its bytes)
        let (text, bytes): (String, bool) = if d.file == self.opts.name {
            (
                self.raw
                    .as_deref()
                    .map_or_else(|| self.text.clone(), str::to_owned),
                true,
            )
        } else {
            let b = (self.opts.finder)(d.file.trim_start_matches("./"))
                .map(|(_, b)| b)
                .unwrap_or_default();
            (b.iter().map(|&c| char::from(c)).collect(), false)
        };
        let b = if bytes {
            d.range.0.min(text.len())
        } else {
            text.char_indices()
                .nth(d.range.0)
                .map_or(text.len(), |(k, _)| k)
        };
        if !text.is_char_boundary(b) {
            return;
        }
        let ls = text[..b].rfind('\n').map_or(0, |k| k + 1);
        if let Some((s, e)) = culprit(&d.message, &text, ls, b, ls, false) {
            let unit = |p: usize| if bytes { p } else { text[..p].chars().count() };
            d.range = (unit(s), unit(e));
        }
    }

    /// A font not found, in a host whose fonts are its own
    /// ([`crate::XeTeX::fonts_note`]): said which fonts it has, before
    /// TeX's help.
    fn fonts_note(&self, out: &mut [Diagnostic]) {
        let Some(note) = self.g.ops.xe.get().and_then(|x| x.fonts_note.clone()) else {
            return;
        };
        for d in out {
            if d.severity == Severity::Error && font_not_found(&d.message) {
                let note = note();
                d.help = Some(match d.help.take() {
                    Some(h) if !h.is_empty() => format!("{note}\n{h}"),
                    _ => note,
                });
            }
        }
    }

    /// The diagnostics at no place alone (the engine's own warnings and
    /// errors, the format's): what [`Build::diagnostics`] gives but the
    /// document's, without placing those.
    #[must_use]
    pub fn unplaced_diagnostics(&self) -> Vec<Diagnostic> {
        let docname = self.opts.name.clone();
        let at = |severity: Severity, m: &String| Diagnostic {
            file: docname.clone(),
            range: (0, 0),
            line: 1,
            severity,
            message: m.clone(),
            context: String::new(),
            help: None,
        };
        let mut out: Vec<Diagnostic> = self.prelude.diags.clone();
        out.extend(
            self.g
                .eval_warnings
                .iter()
                .map(|m| at(Severity::Warning, m)),
        );
        out.extend(
            self.prelude
                .errors
                .iter()
                .chain(&self.g.eval_errors)
                .chain(&self.g.no_fixpoint)
                .map(|m| at(Severity::Error, m)),
        );
        self.fonts_note(&mut out);
        self.diagnostics_out(out)
    }

    /// The critical chain in full, one line per link, last node first,
    /// with each node's height:
    /// the link's cause with what it names (the site that defined the
    /// field read, the node waited on, the creator, the height a raise
    /// went to) and the node, each as its operation and text.
    #[must_use]
    pub fn critical_chain_lines(&self) -> Vec<String> {
        use phitex_defuse::Cause;
        let eng = &self.g.eng;
        let v = eng.values();
        let d = |n: Option<phitex_defuse::NodeId>| {
            n.map_or_else(|| "(unit start)".to_owned(), |n| describe(eng, n))
        };
        eng.critical_chain_heights()
            .into_iter()
            .enumerate()
            .map(|(i, (n, h, c))| {
                let why = match c {
                    Cause::Rebind { field, to, .. } => {
                        format!("Rebind {} to [{}]", field_name(v, field), d(to))
                    }
                    Cause::Changed { field, site } => {
                        format!("Changed {} at [{}]", field_name(v, field), d(site))
                    }
                    Cause::Output { of } => format!("Output of [{}]", d(Some(of))),
                    Cause::Environment { field } => format!("Environment {}", field_name(v, field)),
                    Cause::Structure => "Structure".to_owned(),
                    Cause::Range { field, by } => {
                        format!("Range {} by [{}]", field_name(v, field), d(Some(by)))
                    }
                    Cause::Created { by } => format!("Created by [{}]", d(by)),
                    Cause::Edited => "Edited".to_owned(),
                };
                format!("{i:4} h{h:<5} {why}\n       node [{}]", describe(eng, n))
            })
            .collect()
    }

    /// Every document node's declaration (a measure): its text's start,
    /// what it may define (`Any`, or the kind and size of its bound),
    /// its hint's cause, and how many reads it declares.
    #[doc(hidden)]
    #[must_use]
    pub fn node_declarations(&self) -> Vec<(String, String, String, usize)> {
        let v = self.g.eng.values();
        self.nodes
            .iter()
            .filter_map(|(_, n, _)| {
                let i = self.g.eng.node_info(*n)?;
                if i.op != "exec" {
                    return None;
                }
                let text: String = i
                    .args
                    .first()
                    .map(|&x| v.render(x))
                    .unwrap_or_default()
                    .chars()
                    .take(60)
                    .collect();
                let md = match crate::hints::may_define(&self.g.ops.hints, v, &i.args) {
                    phitex_defuse::MayDefine::Any => "Any".to_owned(),
                    other => format!("{other:?}").chars().take(12).collect(),
                };
                let h = crate::hints::hint_of_args(&self.g.ops.hints, v, &i.args);
                let reads =
                    crate::hints::reads(&self.g.ops.hints, v, &i.args).map_or(0, |r| r.len());
                Some((text, md, h.cause.clone(), reads))
            })
            .collect()
    }

    /// Every document node's bound (a measure): its text's start, the
    /// fields it may define (`None`: anything; a prefix ends in `*`),
    /// and the siblings it declares it takes (`None`: only its run
    /// knows).
    #[doc(hidden)]
    #[must_use]
    pub fn node_bounds(&self) -> Vec<(String, Option<Vec<String>>, Option<usize>)> {
        let v = self.g.eng.values();
        self.nodes
            .iter()
            .filter_map(|(_, n, _)| {
                let i = self.g.eng.node_info(*n)?;
                if i.op != "exec" {
                    return None;
                }
                let text: String = i
                    .args
                    .first()
                    .map(|&x| v.render(x))
                    .unwrap_or_default()
                    .chars()
                    .take(60)
                    .collect();
                let md = match crate::hints::may_define(&self.g.ops.hints, v, &i.args) {
                    phitex_defuse::MayDefine::Any => None,
                    phitex_defuse::MayDefine::Nothing => Some(Vec::new()),
                    phitex_defuse::MayDefine::Names(fs) => {
                        Some(fs.iter().map(|&f| crate::val::field_name(v, f)).collect())
                    }
                    phitex_defuse::MayDefine::Prefixes(ps) => {
                        Some(ps.iter().map(|p| format!("{p}*")).collect())
                    }
                };
                let h = crate::hints::hint_of_args(&self.g.ops.hints, v, &i.args);
                let claim = h.bound.as_ref().and_then(|b| b.claim);
                Some((text, md, claim))
            })
            .collect()
    }

    /// The critical chain's waits in detail (a measure): for each
    /// `Woken` link, the waiter and the node it waited on (text, the
    /// hint's class and cause, `may_define`, effect, the hinted reads);
    /// for each `Raised` link, the node and its hinted reads.
    #[must_use]
    pub fn chain_waits(&self) -> Vec<String> {
        use phitex_defuse::Cause;
        let v = self.g.eng.values();
        let describe = |n: phitex_defuse::NodeId| -> String {
            let Some(i) = self.g.eng.node_info(n) else {
                return "gone".to_owned();
            };
            let text: String = i
                .args
                .first()
                .map(|&x| v.render(x))
                .unwrap_or_default()
                .chars()
                .take(40)
                .collect();
            if i.op != "exec" {
                return format!("{} {text}", i.op);
            }
            let h = crate::hints::hint_of_args(&self.g.ops.hints, v, &i.args);
            let md = match crate::hints::may_define(&self.g.ops.hints, v, &i.args) {
                phitex_defuse::MayDefine::Any => "Any".to_owned(),
                other => format!("{other:?}").chars().take(160).collect(),
            };
            let eff = if crate::hints::effect_none(&self.g.ops.hints, v, &i.args) {
                "None"
            } else {
                "Pending"
            };
            let reads: Vec<String> = crate::hints::reads(&self.g.ops.hints, v, &i.args)
                .unwrap_or_default()
                .iter()
                .map(|f| field_name(v, *f))
                .collect();
            format!(
                "{text:?} [{}] may_define {md} effect {eff} reads {reads:?}",
                h.cause
            )
        };
        let mut out = Vec::new();
        for (n, c) in self.g.eng.critical_chain() {
            let (kind, field) = cause_parts(&c);
            let by = match c {
                Cause::Changed { site, .. } => site,
                Cause::Rebind { to, .. } => to,
                Cause::Range { by, .. } => Some(by),
                Cause::Output { of } => Some(of),
                Cause::Created { by } => by,
                _ => None,
            };
            out.push(format!(
                "{kind} {}\n    reader: {}\n    writer: {}",
                field.map_or_else(|| "-".to_owned(), |f| field_name(v, f)),
                describe(n),
                by.map_or_else(|| "-".to_owned(), describe)
            ));
        }
        out
    }

    /// The critical chain's links whose reader and writer are both page
    /// steps (the target graph forbids any): reader, writer, the cause.
    #[must_use]
    pub fn page_step_links(&self) -> Vec<String> {
        use phitex_defuse::Cause;
        let eng = &self.g.eng;
        let v = eng.values();
        let step = |n: phitex_defuse::NodeId| eng.node_info(n).is_some_and(|i| i.op == "finish");
        let mut out = Vec::new();
        for (n, c) in eng.critical_chain() {
            let (w, f) = match c {
                Cause::Changed { field, site } => (site, Some(field)),
                Cause::Rebind { field, to, .. } => (to, Some(field)),
                Cause::Range { by, field } => (Some(by), Some(field)),
                Cause::Output { of } => (Some(of), None),
                _ => (None, None),
            };
            if let Some(w) = w
                && step(n)
                && step(w)
            {
                out.push(format!(
                    "[{}] <- [{}] {}",
                    describe(eng, n),
                    describe(eng, w),
                    f.map_or_else(String::new, |f| field_name(v, f))
                ));
            }
        }
        out
    }

    /// The engine's critical chain, from the highest finished node back:
    /// for each link the node's operation and first argument (shortened),
    /// the cause's kind, and its field if any ([`Engine::critical_chain`]).
    #[must_use]
    pub fn critical_chain(&self) -> Vec<(String, String, String)> {
        let v = self.g.eng.values();
        self.g
            .eng
            .critical_chain()
            .into_iter()
            .map(|(n, c)| {
                let what = self.g.eng.node_info(n).map_or_else(String::new, |i| {
                    let a: String = i
                        .args
                        .first()
                        .map(|&x| v.render(x))
                        .unwrap_or_default()
                        .chars()
                        .take(60)
                        .collect();
                    format!("{} {a}", i.op)
                });
                let (kind, field) = cause_parts(&c);
                let field = field.map_or_else(String::new, |f| field_name(v, f));
                (what, kind.to_owned(), field)
            })
            .collect()
    }

    /// The page chain: the wakes that ended at the last page's
    /// finisher (its routine), from the first page node on them, in
    /// nodes: the page layer's own (loop rests and finishers). Each page's
    /// loop rest waits for the routine of the page before it (no fold past
    /// a give-back not known), so on a clean build it grows with the pages,
    /// the same in DVI and PDF; the critical path traced from whichever
    /// node committed last ([`Stats::critical_path`]) sees it only where
    /// that node is on it. Not the text nodes that woke its first page
    /// node: which of them is last to wake it (the text's last piece, or
    /// the first page's routine before it) is the commits' order, and
    /// counted, a text that ran ahead of the first page's routine made the
    /// chain one rest and one routine longer than one that did not
    /// (`census_plain`'s para400 133 or 131 nodes for 66 pages, by run).
    #[must_use]
    pub fn page_chain(&self) -> usize {
        let e = &self.g.eng;
        let page = |n: phitex_defuse::NodeId| {
            e.node_info(n)
                .is_some_and(|i| i.op == "finish" || i.op == "pages")
        };
        e.order(self.unit)
            .into_iter()
            .rfind(|&n| e.node_info(n).is_some_and(|i| i.op == "finish"))
            .map_or(0, |n| {
                let chain = e.chain_to(n);
                chain.len()
                    - chain
                        .iter()
                        .rposition(|(x, _)| !page(*x))
                        .map_or(0, |k| k + 1)
            })
    }

    /// The live nodes of operation `op`.
    #[must_use]
    pub fn nodes_by_op(&self, op: &str) -> usize {
        let e = &self.g.eng;
        e.order(self.unit)
            .into_iter()
            .filter(|&n| e.node_info(n).is_some_and(|i| i.op == op))
            .count()
    }

    /// The live nodes a claim of a node of operation `op` holds.
    #[must_use]
    pub fn nodes_held_by(&self, op: &str) -> usize {
        let e = &self.g.eng;
        e.order(self.unit)
            .into_iter()
            .filter(|&n| {
                e.node_info(n)
                    .and_then(|i| i.claimer)
                    .and_then(|c| e.node_info(c))
                    .is_some_and(|c| c.op == op)
            })
            .count()
    }

    /// The index of the first page shipped whose text (its characters, a
    /// space for each glue and each box's end) holds `s`; `usize::MAX`
    /// where none does.
    #[must_use]
    pub fn page_of_text(&self, s: &str) -> usize {
        fn text(list: &[phitex_typeset::node::Node], out: &mut String) {
            use phitex_typeset::node::Node;
            for n in list {
                match n {
                    Node::Char { ch, .. } => {
                        out.push(char::from_u32(u32::from(*ch)).unwrap_or('?'));
                    }
                    Node::Lig(l) => out.extend(
                        l.original
                            .iter()
                            .map(|&c| char::from_u32(u32::from(c)).unwrap_or('?')),
                    ),
                    Node::Box(b) => {
                        text(&b.list, out);
                        out.push(' ');
                    }
                    Node::Glue(_) => out.push(' '),
                    _ => {}
                }
            }
        }
        let v = self.g.eng.values();
        let pages = self
            .g
            .eng
            .acc_value(self.unit, v.field("pages"))
            .map(|x| v.seq_to_vec(x))
            .unwrap_or_default();
        // (a page's sealed lines, `crate::pages::seal`, filled from their
        // pieces' units as the page's writer fills them: each piece's
        // last unit's items)
        let mut units: crate::FxHashMap<i64, ValueId> = crate::FxHashMap::default();
        if let Some(s) = self
            .g
            .eng
            .acc_value(self.unit, v.field(crate::pages::PITEMS))
        {
            for u in v.seq_to_vec(s) {
                let xs = list_of(v, u);
                if let (Some(&p), Some(&items)) = (xs.first(), xs.get(2)) {
                    units.insert(int_of(v, p), items);
                }
            }
        }
        let mut line = |s: &crate::nodes::Sealed| -> Option<ValueId> {
            let items = *units.get(&s.piece)?;
            let item = v
                .with_list(items, |xs| xs.get(s.k as usize).copied())
                .flatten()?;
            v.with_list(item, |ys| ys.get(1).copied()).flatten()
        };
        let mut memo = crate::FxHashMap::default();
        pages
            .iter()
            .position(|&p| {
                let b = list_of(v, p).first().copied().unwrap_or(ValueId::UNIT);
                let b = crate::nodes::unseal_value(v, b, &mut line, &mut memo).unwrap_or(b);
                let mut t = String::new();
                if let Some(phitex_typeset::node::Node::Box(bx)) =
                    crate::nodes::decode(v, b, &mut crate::nodes::Side::default())
                {
                    text(&bx.list, &mut t);
                }
                t.contains(s)
            })
            .unwrap_or(usize::MAX)
    }

    /// The live nodes by operation (`finish`: one a page fired, the
    /// ordinary and the special ones; `exec`: the document's text nodes).
    #[must_use]
    pub fn live_by_op(&self) -> std::collections::BTreeMap<&'static str, u64> {
        let eng = &self.g.eng;
        let mut nodes = std::collections::BTreeMap::new();
        let (mut found, mut i, target) = (0usize, 0u64, eng.live_nodes());
        while found < target && i < 1 << 32 {
            if let Some(info) = eng.node_info(phitex_defuse::NodeId::from_raw(i)) {
                *nodes.entry(info.op).or_default() += 1;
                found += 1;
            }
            i += 1;
        }
        nodes
    }

    /// The pages shipped, first first: a hash of what each shows (a PDF
    /// page's content stream, uncompressed, with its size and
    /// `\pdfpageattr`; a DVI page's `bop`..`eop` bytes, the back pointer
    /// left out), with no object numbers or file offsets, so a page
    /// an edit leaves alone keeps its hash.
    #[must_use]
    pub fn pages(&self) -> Vec<u64> {
        let v = self.g.eng.values();
        let t0 = std::time::Instant::now();
        // (a PDF file's pages are the link's, each its identity there
        // (`crate::pdfout::SHOWN`, one contribution): not the fold of
        // every page's hash, which an edit would join again)
        let shown = self.pdf_layout().and_then(|_| {
            self.g
                .eng
                .acc_value(self.unit, v.field(crate::pdfout::SHOWN))
        });
        let acc = if let Some(s) = shown {
            Some(v.list(vec![ValueId::UNIT, s]))
        } else {
            let f = v.field("pagehash");
            self.g.eng.acc_value(self.unit, f).map(|x| {
                let r = self
                    .g
                    .eng
                    .acc_value(self.unit, v.field(crate::pdfout::SHOWN));
                v.list(vec![x, r.unwrap_or(ValueId::UNIT)])
            })
        };
        crate::timeline::note("pages: the key", t0.elapsed());
        if let Some((k, x)) = &self.memo.locked().pages
            && *k == acc
        {
            return x.clone();
        }
        let x = match shown {
            Some(s) => v
                .seq_to_vec(s)
                .first()
                .map(|&l| list_of(v, l))
                .unwrap_or_default()
                .iter()
                .map(|&x| phitex_defuse::hash_words(0x7061_6765, &[v.digest(x)]))
                .collect(),
            None => self.pages_made(),
        };
        self.memo.locked().pages = Some((acc, x.clone()));
        x
    }

    fn pages_made(&self) -> Vec<u64> {
        let v = self.g.eng.values();
        let f = v.field("pagehash");
        let mut out: Vec<u64> = self
            .g
            .eng
            .acc_value(self.unit, f)
            .map(|s| {
                v.seq_to_vec(s)
                    .into_iter()
                    .map(|x| u64::from_ne_bytes(int_of(v, x).to_ne_bytes()))
                    .collect()
            })
            .unwrap_or_default();
        // (a sealed page's hash is its shape's, which names its lines'
        // pieces by their nodes: the link's identity of it is what it
        // holds, its sealed lines filled in, `crate::pdfout::SHOWN`; a
        // DVI's page's is its filled content's digest alone, the same in
        // any build of the same text)
        let shown = self
            .g
            .eng
            .acc_value(self.unit, v.field(crate::pdfout::SHOWN))
            .and_then(|x| v.seq_to_vec(x).first().map(|&l| list_of(v, l)))
            .unwrap_or_default();
        if shown.len() == out.len() {
            let dvi = self.pdf_layout().is_none();
            for (h, s) in out.iter_mut().zip(shown) {
                *h = if dvi {
                    phitex_defuse::hash_words(0x7061_6765, &[v.digest(s)])
                } else {
                    phitex_defuse::hash_words(*h, &[v.digest(s)])
                };
            }
        }
        out
    }

    /// The gone nodes' runs' records ([`crate::run::NodeAudit`])
    /// dropped.
    fn audit_live(&self) {
        self.g
            .ops
            .audit
            .locked()
            .retain(|&n, _| self.g.eng.is_live(NodeId::from_raw(n)));
    }

    /// The relations (`Ctx::define_rel`) on `field` the live nodes of
    /// operation `op` filed at their last runs (tests/state.rs), counted
    /// when asked, not after every evaluation.
    #[must_use]
    pub fn relations_by_op(&self, op: &str, field: &str) -> u64 {
        let f = self.g.eng.values().field(field);
        self.g
            .ops
            .audit
            .locked()
            .iter()
            .filter(|(n, x)| x.op == op && self.g.eng.is_live(NodeId::from_raw(**n)))
            .map(|(_, x)| x.defs.iter().filter(|d| d.0 == f && d.1).count() as u64)
            .sum()
    }

    /// The reads of fields whose name starts with `prefix` the live
    /// nodes of operation `op` recorded at their last runs
    /// (tests/state.rs: per item used, never a table).
    #[must_use]
    pub fn reads_by_op(&self, op: &str, prefix: &str) -> u64 {
        let v = self.g.eng.values();
        let a = self.g.ops.audit.locked();
        let mut n = 0u64;
        for (&node, x) in a.iter() {
            if x.op != op || !self.g.eng.is_live(NodeId::from_raw(node)) {
                continue;
            }
            n += x
                .reads
                .iter()
                .filter(|r| r.0.starts_with(prefix))
                .map(|r| u64::from(r.1))
                .sum::<u64>();
            n += x
                .other_reads
                .iter()
                .filter(|&&f| field_name(v, f).starts_with(prefix))
                .count() as u64;
        }
        n
    }

    /// The definitions (values, not relations) of field `field` the live
    /// nodes of operation `op` filed at their last runs.
    #[must_use]
    pub fn definitions_by_op(&self, op: &str, field: &str) -> u64 {
        let f = self.g.eng.values().field(field);
        let a = self.g.ops.audit.locked();
        a.iter()
            .filter(|(node, x)| x.op == op && self.g.eng.is_live(NodeId::from_raw(**node)))
            .map(|(_, x)| x.defs.iter().filter(|d| d.0 == f && !d.1).count() as u64)
            .sum()
    }

    /// The `\write` streams' lines: `(stream, text)`.
    #[must_use]
    pub fn writes(&self) -> Vec<(i64, String)> {
        let v = self.g.eng.values();
        let f = v.field("writes");
        self.g
            .eng
            .acc_value(self.unit, f)
            .map(|s| {
                v.seq_to_vec(s)
                    .into_iter()
                    .map(|e| {
                        let xs = list_of(v, e);
                        (
                            xs.first().map_or(0, |&k| int_of(v, k)),
                            xs.get(1)
                                .map(|&t| {
                                    crate::defer::resolve_marked_eng(&self.g.eng, &str_of(v, t))
                                })
                                .unwrap_or_default(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Nodes live in the graph.
    #[must_use]
    pub fn live_nodes(&self) -> usize {
        self.g.eng.live_nodes()
    }
}

/// Whether `text` has the control sequence `\name`: the name after a
/// backslash, and no letter after a name that ends in one.
fn uses_name(text: &str, name: &str) -> bool {
    let ends_in_letter = name.chars().last().is_some_and(char::is_alphabetic);
    text.match_indices('\\').any(|(k, _)| {
        text[k + 1..].strip_prefix(name).is_some_and(|rest| {
            !ends_in_letter || !rest.chars().next().is_some_and(char::is_alphabetic)
        })
    })
}

/// The Levenshtein distance between `a` and `b`, by characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// (`PHITEX_CHAIN_TSV=<file>`) The evaluation's realised critical chain appended to
/// `path`, one tab-separated line per link, highest run first: index,
/// height, node, operation, the cause's kind, its field, the prefix or
/// node that placed it or whose output it read, the run's run, commit,
/// re-ask and gap before it (ns), its run time over all attempts (ns), its unit and
/// parent; for a definition read, the definers before the writer that
/// defined the same value (relays), the first of them, the definer
/// before that, and the value; and its arguments as text (tabs and
/// newlines escaped). The
/// next line is the node it waited on. An evaluation starts with a line
/// `# eval <links> <realised path> <realised ns>`.
#[allow(clippy::too_many_lines)]
fn dump_chain(eng: &Engine, r: &Report, path: &str) {
    use phitex_defuse::Cause;
    use std::io::Write as _;
    let v = eng.values();
    let times: FxHashMap<u64, u128> = r
        .run_times
        .iter()
        .map(|(n, d)| (n.raw(), d.as_nanos()))
        .collect();
    // (the chain's run, commit, re-ask and gap before each, ns; its heights)
    let at: Vec<[u64; 4]> = eng
        .critical_chain_times()
        .into_iter()
        .map(|(_, t)| t)
        .collect();
    let chain = eng.critical_chain_heights();
    let mut s = format!(
        "# eval {} {} {}\n",
        chain.len(),
        r.realised_critical_path,
        r.realised_critical_time.as_nanos()
    );
    let fname = |f: Field| field_name(v, f);
    for (i, (n, h, c)) in chain.iter().enumerate() {
        let (kind, field) = cause_parts(c);
        let field = field.map(fname).unwrap_or_default();
        let extra = match c {
            Cause::Created { by: Some(b) } => b.raw().to_string(),
            Cause::Output { of } => of.raw().to_string(),
            _ => String::new(),
        };
        let info = eng.node_info(*n);
        let op = info.as_ref().map_or("?", |i| i.op);
        let (unit, parent) = info.as_ref().map_or((String::new(), 0), |i| {
            (
                format!("{:?}", i.unit),
                i.parent.map_or(0, phitex_defuse::NodeId::raw),
            )
        });
        let text: String = info
            .as_ref()
            .map(|i| {
                i.args
                    .iter()
                    .take(3)
                    .map(|&x| v.render(x))
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .unwrap_or_default()
            .chars()
            .take(400)
            .collect::<String>()
            .replace('\\', "\\\\")
            .replace('\t', "\\t")
            .replace('\n', "\\n");
        let t = at.get(i).copied().unwrap_or_default();
        // (a definition read: the value the writer defined, and how many
        // definers before it defined that same value (relays: the value
        // came from further up), with the first of them)
        let relay = match c {
            Cause::Changed {
                field,
                site: Some(w),
            }
            | Cause::Rebind {
                field, to: Some(w), ..
            } => {
                let x = eng.def_value(*w, *field);
                let (mut cur, mut k) = (*w, 0u32);
                while k < 100_000 {
                    match eng.reaching_def(cur, *field) {
                        Some(p) if p != cur && eng.def_value(p, *field) == x => {
                            cur = p;
                            k += 1;
                        }
                        _ => break,
                    }
                }
                let first = eng.reaching_def(cur, *field);
                let val: String = x
                    .map(|x| v.render(x))
                    .unwrap_or_default()
                    .chars()
                    .take(60)
                    .collect();
                format!(
                    "{k}\t{}\t{}\t{}",
                    cur.raw(),
                    first.map_or(0, phitex_defuse::NodeId::raw),
                    val.replace(['\t', '\n'], " ")
                )
            }
            _ => "\t\t\t".to_owned(),
        };
        let _ = writeln!(
            s,
            "{i}\t{h}\t{}\t{op}\t{kind}\t{field}\t{extra}\t{}\t{}\t{}\t{}\t{}\t{unit}\t{parent}\t{relay}\t{text}",
            n.raw(),
            t[0],
            t[1],
            t[2],
            t[3],
            times.get(&n.raw()).copied().unwrap_or(0)
        );
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(s.as_bytes());
    }
}

/// A node: its operation and the start of its first argument.
fn describe(eng: &Engine, n: phitex_defuse::NodeId) -> String {
    eng.node_info(n).map_or_else(String::new, |i| {
        let a = i.args.first().map(|&x| eng.values().render(x));
        let a: String = a.unwrap_or_default().chars().take(80).collect();
        format!("{} {a}", i.op)
    })
}

/// The job's environment: the format's parameters, the job name, the
/// PDF options and the date (§241), set on `unit` before the first line.
fn job_env(
    g: &mut Graph,
    unit: UnitId,
    env: &Env,
    made: &Arc<crate::fmtenv::Made>,
    opts: &Options,
) {
    // (the format's bindings the environment's base: each made when a
    // run first reads it, a value two bindings share made once; one no
    // run reads is never made, nor its name)
    let base: EnvBase = {
        let (fmt, made) = (Arc::clone(env), Arc::clone(made));
        let base: EnvBase = Arc::new(move |v, f| fmt.get_field(v, f, &made));
        g.env_base = Some(Arc::clone(&base));
        let b = Arc::clone(&base);
        g.eng
            .set_env_provider(Box::new(move |v, f| b(v, f).map(Some)));
        base
    };
    let v = g.eng.values();
    let sets = job_sets(v, &base, opts);
    if crate::exec::obs_flag!("PHITEX_RECORD_CHECK") {
        // (the check reads the format's bindings too: all of them made)
        g.start_env.extend(
            env.bindings(v, made, 0..env.len())
                .iter()
                .chain(&sets)
                .copied(),
        );
    }
    // (spec-final §4.5: the job's bindings go with the environment, one
    // push for all of them, made again only where an entry changed; the
    // graph has one unit, so the unit's start and the environment are
    // one place to read them)
    let _ = unit;
    g.job = by_field(sets);
    let env = g.environment(opts.fixpoint);
    g.push_env(env);
}

/// The job's bindings that are its date ([`job_sets`]): the PDF's
/// (`pdfdate`, XeTeX's `epoch`), the DVI comment's, and `\time`, `\day`,
/// `\month`, `\year`.
pub(crate) const DATE_FIELDS: &[&str] = &[
    "pdfdate",
    crate::xdvpdf::EPOCH,
    "dvicomment",
    "param:time",
    "param:day",
    "param:month",
    "param:year",
];

/// The job's bindings (its name, program, date, shell escape, TCX), as
/// the options give them over the format's (`base`): [`job_env`]'s, and
/// a loaded build's made again ([`Build::reask_environment`]).
fn job_sets(v: &Values, base: &EnvBase, opts: &Options) -> Vec<(Field, ValueId)> {
    let mut sets = vec![
        (v.field("jobname"), v.str(&opts.jobname)),
        (v.field(PROGRAM), v.str(&opts.program)),
        (v.field("dvicomment"), v.str(&opts.comment)),
        (v.field("shellescape"), v.int(i64::from(opts.shell_escape))),
        (
            v.field("pdfdate"),
            v.str(&phitex_pdf::pdf_date(opts.epoch.unwrap_or(0))),
        ),
    ];
    // (TeX's `\parshape` starts empty, `par_shape_ptr = null` (§232), and
    // `normal_paragraph` (§1070) empties it again, defining it inside the
    // group a list set it in: its empty list is the job's start value
    // too, not the format's absence of one. Unbound at the start, a
    // reader the scopes moved between such a definition and the start
    // saw another answer for the same shape and ran again: 560 000 of
    // the 774 000 re-asks in the first 300 s of biblatex's manual at -j4
    // were readers of `\parshape` moved between "unset" and "empty",
    // mc 80695)
    let shape = v.field("parshape");
    if base(v, shape).is_none() {
        sets.push((shape, v.list(Vec::new())));
    }
    if let Some(t) = &opts.tcx
        && opts.xetex.is_none()
    {
        sets.push((v.field("tcx"), v.str(&latin1(t))));
    }
    if let Some(t) = opts.epoch {
        // §241 fix_date_and_time, at the job's start
        for (k, x) in date_params(t) {
            sets.push((v.field(k), v.int(x)));
        }
        // (the date whole, for XeTeX's PDF, `crate::xdvpdf::file`)
        sets.push((v.field(crate::xdvpdf::EPOCH), v.int(t)));
    }
    sets
}

/// `base` with `over` over it, both by field with each field once: by
/// field, `over`'s entry for a field both give.
fn merge_by_field(base: &[(Field, ValueId)], over: &[(Field, ValueId)]) -> Vec<(Field, ValueId)> {
    let mut merged = Vec::with_capacity(base.len() + over.len());
    let (mut i, mut j) = (0, 0);
    loop {
        match (base.get(i), over.get(j)) {
            (Some(a), Some(b)) if a.0 == b.0 => {
                merged.push(*b);
                (i, j) = (i + 1, j + 1);
            }
            (Some(a), Some(b)) if a.0.0.raw() > b.0.0.raw() => {
                merged.push(*b);
                j += 1;
            }
            (Some(a), _) => {
                merged.push(*a);
                i += 1;
            }
            (None, Some(b)) => {
                merged.push(*b);
                j += 1;
            }
            (None, None) => break,
        }
    }
    merged
}

/// Bindings by field, each field once: the last given for it.
fn by_field(mut xs: Vec<(Field, ValueId)>) -> Vec<(Field, ValueId)> {
    // (reversed, then a stable sort: the last given first among a
    // field's, which the dedup keeps)
    xs.reverse();
    xs.sort_by_key(|e| e.0.0.raw());
    xs.dedup_by_key(|e| e.0);
    xs
}

/// The fields that differ between environments `old` and `new` (both
/// by field, [`merge_by_field`]), each with its new value (`None`: no
/// longer given); `None` where more than [`ENV_CHANGES`] do, unless
/// `all`.
fn env_changes(
    old: &[(Field, ValueId)],
    new: &[(Field, ValueId)],
    all: bool,
) -> Option<Vec<(Field, Option<ValueId>)>> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    loop {
        match (old.get(i), new.get(j)) {
            (Some(a), Some(b)) if a.0 == b.0 => {
                if a.1 != b.1 {
                    out.push((b.0, Some(b.1)));
                }
                (i, j) = (i + 1, j + 1);
            }
            (Some(a), Some(b)) if a.0.0.raw() > b.0.0.raw() => {
                out.push((b.0, Some(b.1)));
                j += 1;
            }
            (Some(a), _) => {
                out.push((a.0, None));
                i += 1;
            }
            (None, Some(b)) => {
                out.push((b.0, Some(b.1)));
                j += 1;
            }
            (None, None) => break,
        }
        if !all && out.len() > ENV_CHANGES {
            return None;
        }
    }
    Some(out)
}

/// The most fields [`env_changes`] lists: past them the environment is
/// set whole.
const ENV_CHANGES: usize = 64;

/// The graph's accumulators and loop-backs (their round-one values).
fn declare_fields(eng: &Engine) {
    for f in [
        "items",
        "log",
        "diags",
        "needs",
        "defs",
        "pages",
        "pagehash",
        "writes",
        "ifviol",
        "streams",
        "fread",
        "pkgrecs",
        "gdefs",
        crate::vprof::VPROF,
        crate::pages::PITEMS,
    ] {
        let fld = eng.values().field(f);
        eng.declare_accumulator(fld, Arc::new(SeqMonoid));
    }
    // (the items of each list left open, `crate::boxscope`)
    eng.declare_accumulator_prefix(
        crate::boxscope::ITEMS_PREFIX,
        Arc::new(crate::boxscope::ResetMonoid),
    );
    // (the streams by file, `run::stream_bucket`, and the files' names)
    let mut per: Vec<Field> = (0..crate::run::STREAM_BUCKETS)
        .map(|k| eng.values().field(&format!("wstreams:{k}")))
        .collect();
    per.push(eng.values().field(crate::shell::OUTS));
    per.push(eng.values().field(crate::shell::NAMES));
    for fld in per {
        eng.declare_accumulator(fld, Arc::new(SeqMonoid));
    }
    // (the names of the files the streams write, each once, in the
    // order they first come: `\write`s more to a file written already
    // leave the names as they were, `NamesMonoid`)
    let wnames = eng.values().field(crate::run::WNAMES);
    eng.declare_accumulator(wnames, Arc::new(NamesMonoid));
    let lines = eng.values().field("lines");
    eng.declare_accumulator(lines, Arc::new(LinesMonoid));
    let allocs = eng.values().field(crate::pdfout::ALLOCS);
    eng.declare_accumulator(allocs, Arc::new(SeqMonoid));
    let shown = eng.values().field(crate::pdfout::SHOWN);
    eng.declare_accumulator(shown, Arc::new(SeqMonoid));
    let rels = eng.values().field(crate::pdfprim::RT_RELS);
    eng.declare_accumulator(rels, Arc::new(SeqMonoid));
    let linked = eng.values().field(crate::pdfout::LINKED);
    eng.declare_accumulator(linked, Arc::new(SeqMonoid));
    // (the link's line and the pieces' items as the link reads them,
    // whole: pairs, not joined sequences, `crate::val::CatMonoid`)
    for f in [crate::pdfout::XPAGES, crate::pages::LINK_ITEMS] {
        let fld = eng.values().field(f);
        eng.declare_accumulator(fld, Arc::new(crate::val::CatMonoid));
    }
    for f in crate::hints::COUNTERS
        .iter()
        .chain(&[crate::run::LOG_ERRORS, crate::pages::FIN_DONE])
    {
        let fld = eng.values().field(f);
        eng.declare_accumulator(fld, Arc::new(SumMonoid));
    }
}

/// The `lines` accumulator: the lines of documents' pieces begun, by
/// file name, as `[[name, count], ...]` sorted by name
/// ([`crate::run::Run::doc_lines`]).
/// The names of the files the job's streams write ([`crate::run::WNAMES`]):
/// a sequence of names, each once, in the order they first come. Its
/// readers take it as a set (the files' root, a command's view of the
/// files, `crate::shell`), so a node's `\write` more to a file written
/// before it, one entry more in the stream, leaves it as it was: a
/// `\cite` added to Grail's text, a `\citation` more in the `.aux`,
/// ran a minted listing's run again (`exec <- wnames`, 65 ms).
struct NamesMonoid;

impl phitex_defuse::Monoid for NamesMonoid {
    fn empty(&self, _: &Values) -> ValueId {
        ValueId::NIL
    }

    fn combine(&self, v: &Values, a: ValueId, b: ValueId) -> ValueId {
        let xs = v.seq_to_vec(a);
        let new: Vec<ValueId> = {
            let mut seen: crate::FxHashMap<ValueId, ()> = xs.iter().map(|&x| (x, ())).collect();
            v.seq_to_vec(b)
                .into_iter()
                .filter(|&n| seen.insert(n, ()).is_none())
                .collect()
        };
        new.into_iter()
            .fold(a, |acc, n| v.seq_concat(acc, v.seq_unit(n)))
    }
}

struct LinesMonoid;

impl phitex_defuse::Monoid for LinesMonoid {
    fn empty(&self, v: &Values) -> ValueId {
        v.list(Vec::new())
    }

    fn combine(&self, v: &Values, a: ValueId, b: ValueId) -> ValueId {
        let (xs, ys) = (list_of(v, a), list_of(v, b));
        if xs.is_empty() {
            return b;
        }
        if ys.is_empty() {
            return a;
        }
        // (both sorted by name: merged in one walk, the names compared
        // borrowed, no string made)
        let pair = |e: ValueId| {
            v.with_list(e, |p| (p.first().copied(), p.get(1).copied()))
                .unwrap_or((None, None))
        };
        let cmp = |a: ValueId, b: ValueId| {
            if a == b {
                return std::cmp::Ordering::Equal;
            }
            v.with_str(a, |x| v.with_str(b, |y| x.cmp(y)))
                .flatten()
                .unwrap_or(std::cmp::Ordering::Equal)
        };
        let mut out: Vec<ValueId> = Vec::with_capacity(xs.len() + ys.len());
        let mut last: Option<(ValueId, i64)> = None;
        let (mut i, mut j) = (0, 0);
        let mut push = |n: ValueId, k: i64, out: &mut Vec<ValueId>| match &mut last {
            Some((m, c)) if cmp(*m, n).is_eq() => *c += k,
            _ => {
                if let Some((m, c)) = last.replace((n, k)) {
                    out.push(v.list(vec![m, v.int(c)]));
                }
            }
        };
        while i < xs.len() || j < ys.len() {
            let a = xs.get(i).map(|&e| pair(e));
            let b = ys.get(j).map(|&e| pair(e));
            let take_a = match (a, b) {
                (Some((Some(na), _)), Some((Some(nb), _))) => !cmp(na, nb).is_gt(),
                (Some(_), _) => true,
                _ => false,
            };
            let (n, k) = if take_a {
                i += 1;
                a.unwrap_or((None, None))
            } else {
                j += 1;
                b.unwrap_or((None, None))
            };
            if let (Some(n), Some(k)) = (n, k) {
                push(n, int_of(v, k), &mut out);
            }
        }
        if let Some((m, c)) = last {
            out.push(v.list(vec![m, v.int(c)]));
        }
        v.list(out)
    }
}

/// `PHITEX_DECL_TRACE`: a full environment map, by family: fields new,
/// changed, unchanged and dropped against the map supplied before.
fn env_trace(eng: &Engine, env: &[(Field, ValueId)]) {
    // (the last environment pushed, with the value store its fields are
    // of: a build after another in one process has its own, and an
    // earlier build's field is no name in it)
    #[allow(clippy::type_complexity)]
    static LAST: std::sync::Mutex<Option<(usize, FxHashMap<Field, ValueId>)>> =
        std::sync::Mutex::new(None);

    if !crate::exec::obs_flag!("PHITEX_DECL_TRACE") {
        return;
    }
    let v = eng.values();
    let store = std::ptr::from_ref(v) as usize;
    let mut l = LAST.locked();
    let old = l
        .take()
        .filter(|(s, _)| *s == store)
        .map(|(_, m)| m)
        .unwrap_or_default();
    let new: FxHashMap<Field, ValueId> = env.iter().copied().collect();
    let fam = |f: Field| field_name(v, f).split(':').next().unwrap_or("").to_owned();
    let mut c: std::collections::BTreeMap<String, [u32; 4]> = std::collections::BTreeMap::new();
    for (&f, &x) in &new {
        let k = match old.get(&f) {
            None => 0,
            Some(&y) if y != x => 1,
            Some(_) => 2,
        };
        c.entry(fam(f)).or_default()[k] += 1;
    }
    for &f in old.keys().filter(|f| !new.contains_key(f)) {
        c.entry(fam(f)).or_default()[3] += 1;
    }
    let s: Vec<String> = c
        .iter()
        .map(|(k, [a, b, d, e])| format!("{k}: {a} new {b} changed {d} same {e} dropped"))
        .collect();
    eprintln!(
        "decl-trace: set_environment {} fields; {}",
        new.len(),
        s.join("; ")
    );
    *l = Some((store, new));
}

/// [`debug_nodes`]' `PHITEX_NODE_DUMP` file: the unit of `root`'s nodes in
/// text order.
fn node_dump(eng: &Engine, path: &str, root: &phitex_defuse::NodeInfo) {
    use std::fmt::Write as _;
    use std::hash::{Hash as _, Hasher as _};
    let v = eng.values();
    let dig = |x: ValueId| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        v.render(x).hash(&mut h);
        h.finish()
    };
    let mut out = String::new();
    for n in eng.order(root.unit) {
        let Some(i) = eng.node_info(n) else { continue };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for &a in &i.args {
            dig(a).hash(&mut h);
        }
        let o = eng.output(n).map_or(0, dig);
        let head: String = i
            .args
            .first()
            .map(|&a| v.render(a))
            .unwrap_or_default()
            .chars()
            .take(60)
            .collect();
        let _ = write!(
            out,
            "{} {} {:?} parent {:?} claimer {:?} args {:016x} out {o:016x} {head}",
            n.raw(),
            i.op,
            i.state,
            i.parent.map(phitex_defuse::NodeId::raw),
            i.claimer.map(phitex_defuse::NodeId::raw),
            h.finish()
        );
        // (a page's finisher: what it gave back; `PHITEX_NODE_DUMP_READS`
        // names nodes whose reads follow)
        if i.op == "finish" {
            let r: String = eng
                .output(n)
                .map(|x| v.render(x))
                .unwrap_or_default()
                .chars()
                .take(300)
                .collect();
            let _ = write!(out, " | {r}");
        }
        out.push('\n');
        // (`PHITEX_NODE_DUMP_DEFS=1`: each node's definitions, a digest
        // of each value)
        if crate::exec::obs_flag!("PHITEX_NODE_DUMP_DEFS") {
            let mut ds: Vec<(String, u64)> = eng
                .defs_of(n)
                .into_iter()
                .map(|(f, x)| (v.render(f.0), dig(x)))
                .collect();
            ds.sort();
            for (f, d) in ds {
                let _ = writeln!(out, "  def {f} {d:016x}");
            }
            let mut cs: Vec<(String, u64, String)> = eng
                .contribs_of(n)
                .into_iter()
                .map(|(f, x)| {
                    (
                        v.render(f.0),
                        dig(x),
                        v.render(x).chars().take(200).collect(),
                    )
                })
                .collect();
            cs.sort();
            for (f, d, t) in cs {
                let _ = writeln!(out, "  contrib {f} {d:016x} {t}");
            }
        }
        let argd = format!("{:016x}", {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for &a in &i.args {
                dig(a).hash(&mut h);
            }
            h.finish()
        });
        if crate::exec::obs_str!("PHITEX_NODE_DUMP_READS").is_some_and(|l| {
            l == "all"
                || l.split(',')
                    .any(|x| x.trim().parse::<u64>().ok() == Some(n.raw()) || x.trim() == argd)
        }) {
            let _ = writeln!(out, "    node {}", eng.debug_node(n));
            for l in eng.debug_reads(n).lines() {
                let _ = writeln!(out, "    read {}", l.replace("}, ", "},\n    read "));
            }
        }
    }
    let _ = std::fs::write(path, out);
}

/// Debug: `PHITEX_DEBUG_NODES=id,id,...` prints the engine's view of
/// those nodes (`debug_node`: label, state, flags; the parent) at the
/// evaluation's start and end.
fn debug_nodes(eng: &Engine, when: &str) {
    // (`PHITEX_NODE_DUMP=<file>`, after the evaluation: the main unit's
    // nodes in text order, each its operation, a digest of its arguments
    // and of its output, to compare two runs' committed nodes)
    if when == "after the evaluation"
        && let Some(path) = crate::exec::obs_str!("PHITEX_NODE_DUMP")
        && let Some(root) = eng.node_info(phitex_defuse::NodeId::from_raw(1))
    {
        node_dump(eng, path, &root);
    }
    // (`PHITEX_ORDER_AROUND=a,b`: the unit's nodes in text order from
    // node `a` to node `b`, each as the engine has it)
    if let Some(ab) = crate::exec::obs_str!("PHITEX_ORDER_AROUND") {
        let ids: Vec<u64> = ab
            .split(',')
            .filter_map(|s| s.trim().parse().ok())
            .collect();
        if let [a, b] = ids[..]
            && let Some(i) = eng.node_info(phitex_defuse::NodeId::from_raw(a))
        {
            let order = eng.order(i.unit);
            let at = |x: u64| order.iter().position(|n| n.raw() == x);
            if let (Some(p), Some(q)) = (at(a), at(b)) {
                eprintln!("order {when} from {a} to {b}:");
                for n in &order[p.min(q)..=p.max(q)] {
                    let d = eng.debug_node(*n);
                    eprintln!("  {} {}", n.raw(), d.chars().take(4000).collect::<String>());
                }
            }
        }
    }
    let Some(list) = crate::exec::obs_str!("PHITEX_DEBUG_NODES") else {
        return;
    };
    eprintln!("debug nodes {when}:");
    for id in list.split(',').filter_map(|s| s.trim().parse::<u64>().ok()) {
        let n = phitex_defuse::NodeId::from_raw(id);
        let parent = eng
            .node_info(n)
            .map(|i| i.parent.map(phitex_defuse::NodeId::raw));
        let d = eng.debug_node(n);
        let tail = d.rfind(" flags ").map_or(d.as_str(), |i| &d[i..]);
        let head: String = d.chars().take(40).collect();
        eprintln!("  {id}: parent {parent:?}; {head} ...{tail}");
        for l in eng.debug_reads(n).lines() {
            if l.contains("count:0") || l.starts_with("\"ps\"") || l.starts_with("ps ") {
                eprintln!("    read: {}", l.chars().take(160).collect::<String>());
            }
        }
    }
}

#[cfg(test)]
mod prelude_tests {
    use super::*;

    /// A file a prelude read holds where it is located with the path and
    /// key it was digested under, the finder never called (a host's key,
    /// or natively the lookup and the stat); else the finder's file holds
    /// by its stat (no host key) or its SHA-256: a changed path or key
    /// reads it and hashes it, the same bytes holding, other bytes not.
    #[test]
    fn a_read_file_holds_by_its_located_key_or_its_digest() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = std::env::temp_dir().join(format!("phitex-read-holds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.tex").to_string_lossy().into_owned();
        std::fs::write(&path, b"\\relax").unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let (p2, c2) = (path.clone(), calls.clone());
        let finder: Finder = Arc::new(move |_: &str| {
            c2.fetch_add(1, Ordering::SeqCst);
            std::fs::read(&p2).ok().map(|b| (p2.clone(), b))
        });
        let f = finder("a.tex");
        let h = file_digest(f.as_ref());
        // (natively, no host key: the finder's file and its stat)
        let (p, st) = located_key(None, "a.tex", f.as_ref());
        assert_eq!((p.as_str(), st.len()), (path.as_str(), 24));
        assert!(
            read_holds(&finder, None, "a.tex", &[1; 32], &path, &st),
            "the stat holds"
        );
        assert!(
            read_holds(&finder, None, "a.tex", &h, &path, &[]),
            "the digest holds"
        );
        assert!(!read_holds(&finder, None, "a.tex", &[1; 32], &path, &[]));
        assert!(
            !read_holds(&finder, None, "a.tex", &[1; 32], "/elsewhere/a.tex", &st),
            "another path: the digest"
        );
        // (a host's located key: the same path and key, no finder)
        let key = |p: String, k: &'static [u8]| -> ContentKey {
            Arc::new(move |_: &str| Some((p.clone(), k.to_vec())))
        };
        let n0 = calls.load(Ordering::SeqCst);
        assert!(
            read_holds(
                &finder,
                Some(&key(path.clone(), b"pack:1")),
                "a.tex",
                &[1; 32],
                &path,
                b"pack:1"
            ),
            "the same key"
        );
        assert_eq!(calls.load(Ordering::SeqCst), n0, "the finder not called");
        assert!(
            !read_holds(
                &finder,
                Some(&key(path.clone(), b"pack:2")),
                "a.tex",
                &[1; 32],
                &path,
                b"pack:1"
            ),
            "another key: read and hashed"
        );
        assert!(
            read_holds(
                &finder,
                Some(&key(path.clone(), b"pack:2")),
                "a.tex",
                &h,
                &path,
                b"pack:1"
            ),
            "another key, the same bytes"
        );
        assert!(
            !read_holds(
                &finder,
                Some(&key("/b/a.tex".into(), b"pack:1")),
                "a.tex",
                &[1; 32],
                &path,
                b"pack:1"
            ),
            "another path: read and hashed"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            n0 + 3,
            "the finder called for each change"
        );
        let none: ContentKey = Arc::new(|_: &str| None);
        assert!(
            !read_holds(&finder, Some(&none), "a.tex", &[1; 32], &path, b"pack:1"),
            "no key now: the digest"
        );
        // (natively, other bytes: another stat and digest)
        std::fs::write(&path, b"\\relax\\relax").unwrap();
        assert!(
            !read_holds(&finder, None, "a.tex", &h, &path, &st),
            "another length, other bytes"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn another_layout_or_engine_is_refused() {
        let c = Cached {
            defs_bytes: None,
            defs: OnceLock::new(),
            key: [3; 32],
            text_key: 5,
            text_digest: [7; 32],
            reads: vec![(
                "a.tex".to_owned(),
                [9; 32],
                "/a.tex".to_owned(),
                vec![1, 2, 3],
            )],
            env: {
                let v = Values::new();
                Arc::new(crate::fmtenv::FormatEnv::of(
                    &v,
                    &[("x".to_owned(), v.int(1))],
                ))
            },
            errors: Vec::new(),
            diags: Vec::new(),
        };
        let b = serialise(&c);
        assert!(deserialise_as(&b, PRELUDE_LAYOUT, engine_identity()).is_some());
        let other = serialise_as(&c, PRELUDE_LAYOUT + 1, engine_identity());
        assert!(deserialise(&other).is_none());
        let other = serialise_as(&c, PRELUDE_LAYOUT, engine_identity() ^ 1);
        assert!(deserialise(&other).is_none());
        // the old layout, with no header
        assert!(deserialise(&b[20..]).is_none());
    }
}

#[cfg(test)]
mod canonical_tests {
    use super::*;

    /// The nodes' lines from the kept line starts are those a pass over
    /// the text counts: nodes at the start, mid-line, at a line's start,
    /// after a blank line, at the end; a text with no final line end.
    #[test]
    fn nodes_lines_from_line_starts_are_the_texts() {
        for t in ["a\nbc\n\nd\ne", "\n\nx\ny\n", "abc", "", "a\n"] {
            let n = |k: u64| NodeId::from_raw(k);
            let nodes: Vec<(u64, NodeId, Src)> = (0..=t.len())
                .map(|s| (s as u64, n(s as u64 + 1), Src::Doc(s, t.len())))
                .collect();
            assert_eq!(
                dlines_from_starts(&line_starts(t), t.len(), &nodes),
                dlines_of(t, &nodes),
                "{t:?}"
            );
        }
    }

    /// A slice whose key is a node's but whose text is not (forced: both
    /// keyed 5) is no node's: the edit replaces it. (Matched by the key
    /// alone, the node kept its old text.)
    #[test]
    fn a_slice_whose_key_meets_another_text_is_replaced() {
        let (old_t, new_t) = ("a\nb\nc\n", "a\nx\nc\n");
        let n = |k: u64| NodeId::from_raw(k);
        let old = vec![
            (1, n(1), Src::Doc(0, 2)),
            (5, n(2), Src::Doc(2, 4)),
            (3, n(3), Src::Doc(4, 6)),
        ];
        let new = vec![
            (1, DocNode::Doc(0, 2)),
            (5, DocNode::Doc(2, 4)),
            (3, DocNode::Doc(4, 6)),
        ];
        let same = |i: usize, j: usize| slice_same(&old[i], &new[j], (old_t, new_t));
        assert!(same(0, 0) && !same(1, 1) && same(2, 2));
        assert_eq!(common_ends(&old, &new, &same), (1, 1));
        let same_t = |i: usize, j: usize| slice_same(&old[i], &new[j], (old_t, old_t));
        assert_eq!(common_ends(&old, &new, &same_t), (3, 0));
    }

    /// Comments whose ids meet (forced: a line's prefix hash is the id
    /// two other comments on a shared prefix get) are no marks: two
    /// comments of one id would read each other's text. Apart, they are.
    #[test]
    fn comments_whose_ids_meet_are_not_marked() {
        let k = prefix_hash("x ");
        let met = mark_id(k, "b", true);
        let marks: Vec<CommentMark> = vec![
            (1, met, Arc::from("a")),
            (2, k, Arc::from("b")),
            (3, k, Arc::from("c")),
        ];
        assert!(!ids_hold(&marks));
        let apart: Vec<CommentMark> = vec![
            (1, met ^ 1, Arc::from("a")),
            (2, k, Arc::from("b")),
            (3, k, Arc::from("c")),
        ];
        assert!(ids_hold(&apart));
        // (one comment twice under one id: the same text, one mark)
        assert!(ids_hold(&[(1, k, Arc::from("a")), (2, k, Arc::from("a"))]));
    }

    /// The marking line by line, as it was before the copy between
    /// lines with comments (the invariant: the same text and marks).
    fn by_lines(text: &str) -> (String, Vec<CommentMark>) {
        let (mut out, mut marks, mut at) = (String::new(), Vec::new(), Vec::new());
        for (n, line) in text.split_inclusive('\n').enumerate() {
            let (body, nl) = match line.strip_suffix('\n') {
                Some(b) => (b, "\n"),
                None => (line, ""),
            };
            canonical_line(body, n, &mut out, &mut marks, &mut at);
            out.push_str(nl);
        }
        fill_ids(&mut out, &at, &marks, &collisions(&marks));
        (out, marks)
    }

    /// The canonical text spliced in place for an edit, a line split
    /// (Enter) or two lines joined at every place of a text with
    /// comments, is the whole new text's, and its range is where the
    /// two canonical texts differ.
    #[test]
    fn a_line_split_or_joined_splices_the_canonical_text_as_made_whole() {
        let text = "a b % one\n% two\nc d e\n\nf % three\ng h\n";
        let mut edits: Vec<String> = Vec::new();
        for (i, c) in text.char_indices() {
            if c == ' ' {
                edits.push(format!("{}\n{}", &text[..i], &text[i..]));
                edits.push(format!("{}\n{}", &text[..i], &text[i + 1..]));
            }
            if c == '\n' && i + 1 < text.len() {
                edits.push(format!("{}{}", &text[..i], &text[i + 1..]));
                edits.push(format!("{} {}", &text[..i], &text[i + 1..]));
            }
        }
        for new in &edits {
            let (old_c, marks) = canonical_text(text).unwrap();
            let want = canonical_text(new).unwrap();
            for ends in [None, Some(byte_ends(text.as_bytes(), new.as_bytes()))] {
                let mut canon = old_c.clone();
                if let Some((ms, (a, b, c))) = canonical_splice(text, &mut canon, &marks, new, ends)
                {
                    assert_eq!((&canon, &ms), (&want.0, &want.1), "{text:?} -> {new:?}");
                    assert_eq!(
                        (&old_c[..a], &old_c[b..]),
                        (&canon[..a], &canon[c..]),
                        "{new:?}: the range"
                    );
                }
            }
        }
    }

    /// A line's blanks at its end are not in the canonical text (TeX
    /// reads the line without them), unless what is left would end in a
    /// carriage return; spliced in place as made whole.
    #[test]
    fn blanks_at_line_ends_are_left_out() {
        for (t, want) in [
            ("a b  \nc\t\n", "a b\nc\t\n"),
            ("a \r\nb", "a\r\nb"),
            ("a\r \n", "a\n"),
            ("   \n\t\n", "\n\t\n"),
            ("x % c  \ny \\% \n", "x %\0"),
            ("end ", "end"),
        ] {
            let (c, _) = canonical_text(t).unwrap();
            assert!(c.starts_with(want), "{t:?}: {c:?}");
            assert_eq!(
                (c.clone(), canonical_text(t).unwrap().1),
                by_lines(t),
                "{t:?}"
            );
        }
        let text = "a b\nc d % one\n\ne f\n";
        for (i, ch) in text.char_indices() {
            if ch != '\n' {
                continue;
            }
            for blanks in [" ", "   "] {
                let new = format!("{}{blanks}{}", &text[..i], &text[i..]);
                let (old_c, marks) = canonical_text(text).unwrap();
                assert_eq!(canonical_text(&new).unwrap().0, old_c, "{new:?}");
                for ends in [None, Some(byte_ends(text.as_bytes(), new.as_bytes()))] {
                    let mut canon = old_c.clone();
                    if let Some((ms, _)) = canonical_splice(text, &mut canon, &marks, &new, ends) {
                        assert_eq!((&canon, &ms), (&old_c, &marks), "{new:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn lines_without_comments_are_copied_as_they_are() {
        for t in [
            "",
            "a\n",
            "a",
            "no comment\nat all\n",
            "x % one\n\n\\% not one\n\\\\% one \t\r\nend",
            "%\n% \n%%\n\\%%\n",
            "a\nb\nc % c\nd\ne\\% f % g\n\n\nh\n% last",
            "é % ü\nü\n",
        ] {
            assert_eq!(canonical_text(t).unwrap(), by_lines(t), "{t:?}");
            let (mut out, mut marks, mut at) = (String::new(), Vec::new(), Vec::new());
            canonical_lines(t, 7, &mut out, &mut marks, &mut at);
            fill_ids(&mut out, &at, &marks, &collisions(&marks));
            let (o, m) = by_lines(t);
            assert_eq!(out, o);
            assert_eq!(
                marks,
                m.into_iter()
                    .map(|(n, h, c)| (n + 7, h, c))
                    .collect::<Vec<_>>()
            );
        }
    }
}

/// Half the machine's memory (/proc/meminfo's `MemTotal`), or three
/// quarters of the cgroup's limit where that is less (none where there is
/// neither): past it a run is stuck ([`Run::watchdog`]).
fn half_of_memory() -> Option<u64> {
    let host = std::fs::read_to_string("/proc/meminfo").ok().and_then(|t| {
        let kb: u64 = t
            .lines()
            .find_map(|l| l.strip_prefix("MemTotal:"))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()?;
        Some((kb << 10) / 2)
    });
    // (a job in a cgroup whose memory is limited, a cluster's job or a
    // container: three quarters of that limit, so the run stops stuck
    // before the kernel kills the process; half the host's memory is
    // past it on a large machine)
    let group = cgroup_memory_max().map(|m| m / 4 * 3);
    match (host, group) {
        (Some(h), Some(g)) => Some(h.min(g)),
        (h, g) => h.or(g),
    }
}

/// The smallest `memory.max` of the process's cgroup (v2) and those
/// above it, where one is set.
fn cgroup_memory_max() -> Option<u64> {
    let t = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = t.lines().find_map(|l| l.strip_prefix("0::"))?;
    let mut dir = std::path::PathBuf::from("/sys/fs/cgroup");
    dir.push(path.trim_start_matches('/'));
    let mut least: Option<u64> = None;
    for d in dir
        .ancestors()
        .take_while(|d| d.starts_with("/sys/fs/cgroup"))
    {
        if let Some(m) = std::fs::read_to_string(d.join("memory.max"))
            .ok()
            .and_then(|x| x.trim().parse::<u64>().ok())
        {
            least = Some(least.map_or(m, |l| l.min(m)));
        }
    }
    least
}

/// The process's resident set in kB (/proc/self/status; 0 where there is
/// none).
pub fn rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.split_whitespace().next().and_then(|n| n.parse().ok()))
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tool_search_tests {
    use super::ToolSearch;

    /// Every search a `tfile:` field may name is in [`ToolSearch::ALL`],
    /// which `stage_file` stages a changed file under.
    #[test]
    fn every_search_is_staged() {
        let named: Vec<ToolSearch> = (0..=u8::MAX)
            .filter_map(|c| ToolSearch::of_code(&c.to_string()))
            .collect();
        assert_eq!(named, ToolSearch::ALL);
        for (k, s) in ToolSearch::ALL.iter().enumerate() {
            assert_eq!(usize::from(s.code()), k);
        }
    }
}
