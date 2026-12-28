//! The live viewer's protocol, without its transport: the state a
//! viewer is shown (the last build's pages and PDF, its diagnostics, the
//! host's messages, the diff) and the answers to its requests. The CLI
//! serves it over a WebSocket (`phitex watch`'s `view.rs`: HTTP, the
//! token, the browsers), the frontends' wasm core over its host's calls;
//! the events ([`Viewer::on_emit`]) go to every viewer either way.
//!
//! - **Requests.** The Overleaf extension's core requests (`session.ts`'s
//!   `CoreReq`) as JSON, `{"id":N,"op":…}`, answered `{"id":N,"ok":…,
//!   "json":…}` ([`Viewer::answer`]). Ops: `open`, `status`, `pages`,
//!   `diagnostics`, `console` (the messages so far), `rebuild`, `frame`
//!   (a page as strips, [`Viewer::frame`]; their pixels are
//!   [`Viewer::strips`]), `text` (every page's, for finding), `outline`
//!   (the PDF's bookmarks, else the `.toc`'s entries, [`crate::toc`]),
//!   `source` (a
//!   double-click's or an error's place: the host shows it,
//!   [`Viewer::on_goto`]), and the editor's buffer: `set_file {file, text}`
//!   and `edit {file, start, end, text}` (UTF-16 offsets) become the
//!   Build's new versions of the file, built as an edit ([`Ask`], taken by
//!   the watch). `origins` answers a page's characters with the source
//!   bytes each came from (what a double-click finds and forward search
//!   highlights; docs/note-origins.md): `{files, files_from, n, file,
//!   start, end, synth, x, y}`, each array base64 of its little-endian
//!   words (`u32`, `f32`), `files` the names from the client's
//!   `files_from` on (the table only grows). The diff ops (`diff_*`) are
//!   asked of the host, which diffs.
//! - **Events.** `settled` (a build is in: the viewer loads the PDF again
//!   and draws the pages whose hashes changed; or an edit answered
//!   `queued` left nothing to build, no `ms` then: each such edit's end is
//!   told, [`Viewer::nothing_to_build`]), `origins` before it where
//!   the host tells it (`{pages, edits}`: the pages whose origins changed,
//!   from 0, and the edits since the last as `[file, at, delta]`, the
//!   viewer shifting the offsets it keeps, [`OriginsChanged`]),
//!   `building` (a build began or ended), `progress` (the build's progress record:
//!   docs/spec-editor-protocol.md §2.1, [`crate::progress`]), `diagnostics`,
//!   `console` (each message the host shows, and its status line), `diff`,
//!   `written`, and `reveal` (forward search: `{"event":"reveal","page":K,
//!   "text":…,"texts":[…],"file":…,"line":L}`, the editor's cursor at line
//!   `L` (from 1) of `file`; `texts` are the words around it as a page would
//!   show them, longest first, and the build found `text`, one of them, on
//!   page `K` (from 1); the viewer finds the words there in the page's text
//!   and marks them, with `K` null (no page found: a PDF build, whose page
//!   text the engine does not read) the first of `texts` it finds, nearest
//!   the place it last revealed).
//!   The pages are drawn here, as strips (`phitex_render`): the viewer
//!   loads no PDF.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The cache's account, emptied first when asked ([`Viewer::on_cache`]).
pub type CacheFn = Box<dyn Fn(bool) -> Result<Value, String> + Send>;

/// The user's viewer preferences kept by the host across ports and
/// browsers (the user's `phitex.toml`: the tips seen, ...): given `Some`
/// keys and values, those set first; the preferences answered as an
/// object ([`Viewer::on_prefs`]).
pub type PrefsFn =
    Box<dyn Fn(Option<&serde_json::Map<String, Value>>) -> Result<Value, String> + Send>;

/// What the host tells the viewer when asked (`{"op":"info","what":...}`):
/// this version's news, a file's lines around a problem (the request's
/// other fields), ...; `None`: not here ([`Viewer::on_info`]).
pub type InfoFn = Box<dyn Fn(&str, &Value) -> Option<Value> + Send>;

/// The host's answer to a review op (`review_*`: notes and changes,
/// docs/spec-editor-protocol.md §9.5), the op's name and the request
/// given ([`Viewer::on_review`]).
pub type ReviewFn = Box<dyn Fn(&str, &Value) -> Result<Value, String> + Send + Sync>;

/// The host's blame of the project's files named (the `blame` op, the
/// viewer's Blame: `{commits, files, refs, now}`, docs/spec-editor-protocol.md
/// §10) ([`Viewer::on_blame`]).
pub type BlameFn = Box<dyn Fn(&[String], &Value) -> Result<Value, String> + Send>;

/// What a build left, for the viewer.
pub struct Built {
    /// The PDF to show (none: no pages, or a DVI that dvipdfmx refused).
    pub pdf: Option<Arc<[u8]>>,
    /// Its pages' hashes, first first (the build's: what changed).
    pub hashes: Vec<u64>,
    /// TeX's history (0 spotless … 2 errors).
    pub history: i32,
    pub ms: f64,
    /// Its errors and warnings, each a JSON object; none: made later,
    /// when the editing pauses ([`crate::session::Report::diagnostics_pending`],
    /// [`Viewer::set_diagnostics`]), the last ones shown meanwhile.
    pub diagnostics: Option<Vec<Value>>,
    /// The time from the change (a save, an editor's keystroke) to now
    /// (none: no change, a cold build): the viewer adds its drawing to it
    /// for the ⚡ chip.
    pub since_ms: Option<f64>,
    /// The pages' glyph origins and the files they name (none: not
    /// kept, `phitex_tex::Build::page_origins`).
    pub origins: Option<Origins>,
    /// The pages whose origins changed and the edits' deltas, for a viewer
    /// that keeps the origins it asked for (none: not told; the event
    /// `origins`).
    pub changed: Option<OriginsChanged>,
    /// The build's parts for a timing popover, merged into the `settled`
    /// event (`Built::parts_of`; empty: none, a failed build).
    pub parts: serde_json::Map<String, Value>,
    /// The engine did not finish it (a layout that never settles, a
    /// panic, the time limit: [`crate::session::Report::internal`]): its
    /// pages are those of a pass on the way, no document's. The last
    /// build's stay, their PDF and hashes, as its files do on disk
    /// (`pdf` and `hashes` are not read).
    pub unfinished: bool,
}

impl Built {
    /// The parts of session `s`'s build `r`: `cold` (the first build, or
    /// one from nothing: the format, the packages, the whole document),
    /// `passes` (latexmk's runs of LaTeX), `ran` (the steps run) and `kept`
    /// (those kept from the last build), `threads`, `fetched` (the packages'
    /// packs fetched in it).
    pub fn parts_of(
        s: &crate::session::Session,
        r: &crate::session::Report,
    ) -> serde_json::Map<String, Value> {
        let (ran, passes) = r
            .runs
            .iter()
            .fold((0, 0), |(a, b), x| (a + x.commands_run, b + x.rounds));
        let live = r.runs.last().map_or(0, |x| x.live as u64);
        let mut m = serde_json::Map::new();
        m.insert(
            "cold".into(),
            json!(r.runs.first().is_some_and(|x| x.why == "cold")),
        );
        m.insert("passes".into(), json!(passes.max(1)));
        m.insert("ran".into(), json!(ran));
        m.insert("kept".into(), json!(live.saturating_sub(ran)));
        m.insert(
            "threads".into(),
            json!(r.runs.last().map_or(0, |x| x.threads)),
        );
        m.insert("fetched".into(), json!(s.status().meter().fetched()));
        m
    }
}

/// The pages' glyph origins (`phitex_tex::Build::all_page_origins`) and
/// the files they name (`origin_files`).
#[derive(Clone, Default)]
pub struct Origins {
    pub files: Vec<String>,
    pub pages: Vec<Option<Arc<phitex_tex::PageOrigins>>>,
}

/// What changed in the pages' origins since a viewer last asked
/// (`phitex_tex::Build::origins_changed`): the pages (from 0) whose
/// answer changed, and the edits as `(file, at, delta)` in
/// [`Origins::files`] indices: a byte at or past `at` of the file as it
/// was is now `delta` further.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OriginsChanged {
    pub pages: Vec<usize>,
    pub edits: Vec<(u32, u32, i64)>,
}

/// What the browsers ask the watch for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Build again (the console's Rebuild).
    Rebuild,
    /// The last build's transcript wanted (the `log` op): made by the
    /// session's owner and given back with [`Viewer::set_transcript`].
    Transcript,
    /// Page `.0`'s glyph origins wanted (the `origins` op): made by the
    /// session's owner, for that page alone, and given back with
    /// [`Viewer::put_origins`]; a build makes none.
    Origins(usize),
    /// The pages byte `at` of `file`'s lines were placed on wanted (the
    /// `page_of` op, a forward search's page): made by the session's
    /// owner and given back with [`Viewer::put_page_of`].
    PageOf {
        file: String,
        at: usize,
    },
    /// The citation a point of page `page` (from 0) shows wanted (the
    /// `cites` op: its keys, labels and entries), `x` and `y` the point
    /// in the origins' coordinates as `f32` bits: made by the session's
    /// owner and given back with [`Viewer::put_cites`].
    Cites {
        page: usize,
        x: u32,
        y: u32,
    },
    /// The document's outline from its `.toc` wanted (the `outline` op of
    /// a PDF with none of its own: [`crate::toc`]), made by the session's
    /// owner and given back with [`Viewer::put_outline`].
    Outline,
    /// Build again from nothing: the session's build dropped, its format
    /// kept (the editor's `phitex.rebuild`).
    Cold,
    /// The exact PDF of the last build written now, `JOB.pdf` in the
    /// output folder or `to` (`phitex session pdf`), its .synctex.gz beside
    /// it with `synctex`: done by the session's owner, which says when.
    WritePdf {
        to: Option<String>,
        synctex: bool,
    },
    /// What `phitex session png` and `where` look at, made now of the
    /// last build: its exact PDF and the last build's before it, as
    /// `build-N.pdf` in folder `dir`, the pages the lines of the source
    /// ranges `at` (file, start, end) were placed on, and the glyph
    /// origins of those and of `pages` (from 0): done by the session's
    /// owner, which says when, by `id`.
    Shot {
        id: u64,
        dir: String,
        at: Vec<(String, usize, usize)>,
        pages: Vec<usize>,
        label: Option<String>,
    },
    /// `phitex session blame`: the glyph origins of pages `pages` (from 0;
    /// none: every page) of the last build, read by the session's owner,
    /// which blames them and says when, by `id`.
    Blame {
        id: u64,
        pages: Vec<usize>,
    },
    /// `phitex session compare` (and `png --compare`): the files as they
    /// are diffed against version `rev` (a git revision, or the path of an
    /// older copy of the main file) by a diff session of the agent's own,
    /// beside the viewer's (none: the last one again; `stop`: ended), in
    /// the look `look` (markup, subtype, added and deleted colours, each
    /// none: as it was), its build waited for; `at` (a file and a line
    /// from 1): where what that line made is on the diff's pages too.
    /// Done by the session's owner, which says when, by `id`.
    Compare {
        id: u64,
        rev: Option<String>,
        stop: bool,
        look: [Option<String>; 4],
        at: Option<(String, usize)>,
    },
    /// A change reached the screen this long after it was made.
    Painted(u64),
    /// File `file`'s text is the editor's buffer from now on.
    SetFile {
        file: String,
        text: String,
    },
    /// Characters `start..end` (UTF-16 code units) of `file`'s buffer
    /// replaced by `text`.
    Edit {
        file: String,
        start: usize,
        end: usize,
        text: String,
    },
    /// Diff version `rev` against `to` (none: the files as they are), in
    /// look `look` (as [`Ask::DiffRestyle`]'s).
    DiffStart {
        rev: String,
        to: Option<String>,
        look: [Option<String>; 7],
    },
    /// Show the diff's pages (true) or the document's.
    DiffShow(bool),
    /// The diff's look: markup, subtype, the added and deleted colours,
    /// and the viewer's own styles of added text, deleted text and a
    /// replaced figure (each none: as it is).
    DiffRestyle {
        look: [Option<String>; 7],
    },
    DiffStop,
    /// The editor's buffer of `file` is gone (closed): the file as on
    /// disk again.
    Closed {
        file: String,
    },
    /// File `file` changed outside the editor (on disk, or as the host
    /// gave it: created, saved over, removed): read again at the next
    /// build where the editor has no buffer of it, as a watch's file
    /// event is (the viewer's `changed`, LSP's
    /// `workspace/didChangeWatchedFiles`).
    Changed {
        file: String,
    },
    /// The editor's cursor at byte `at` of `file`'s text (the glyph
    /// origins' offsets), in word `word` (bytes; none: not in a word) of
    /// line `line` (bytes, without its end), and its selection `select`
    /// (bytes; none: the editor sent no range, empty: none selected):
    /// shown on the pages ([`Viewer::follow`], [`Viewer::select`]).
    Cursor {
        file: String,
        at: usize,
        word: Option<(usize, usize)>,
        line: (usize, usize),
        select: Option<(usize, usize)>,
    },
}

/// The diff the viewer is told of: its state (`compare.rs`'s), whether
/// its pages are the ones shown, its PDF, pages and marked-up text.
#[derive(Default)]
struct Diff {
    state: Value,
    shown: bool,
    pdf: Option<Arc<[u8]>>,
    hashes: Vec<u64>,
    tex: Option<String>,
    /// Its pages' glyph origins, in the user's files (the host maps them
    /// through the diff's map): served while the diff is shown.
    origins: Option<Origins>,
    /// The pages its build streamed while it runs ([`Viewer::diff_stream_page`]),
    /// until it is in ([`Viewer::diff`]): the diff's own, never the
    /// document's, shown while the diff is.
    streamed: Streamed,
}

/// The pages of the last build.
#[derive(Default)]
struct Pages {
    pdf: Option<Arc<[u8]>>,
    hashes: Vec<u64>,
    /// The last build's that had pages: what the viewers go on showing
    /// after one that shipped none, and what the next one's pages are
    /// streamed over ([`Pages::stand`]).
    last: Vec<u64>,
    history: i32,
    ms: f64,
    /// The pages' origins made so far for this build, each when asked
    /// ([`Ask::Origins`]): none made after a build.
    origins: Option<Origins>,
    /// The pages asked whose answer is made: `origins.pages[k]` none
    /// among them is a page without origins, not one to come.
    made: std::collections::HashSet<usize>,
    /// The pages a source place's lines were placed on, by file and byte,
    /// made when asked ([`Ask::PageOf`]) for this build.
    placed: std::collections::HashMap<(String, usize), Vec<usize>>,
    /// The `cites` answers made for this build, by page and point.
    cites: std::collections::HashMap<(usize, u32, u32), Value>,
    /// The outline made from the `.toc` for this build, when asked
    /// ([`Ask::Outline`]).
    outline: Option<Value>,
}

impl Pages {
    /// The pages the viewers show while the next build streams its own.
    /// (After a build that shipped none they keep the ones before it: the
    /// next build's first page streamed alone made a document of 15 pages
    /// one of 1, then 2, until it was in.)
    fn stand(&self) -> &[u64] {
        if self.hashes.is_empty() {
            &self.last
        } else {
            &self.hashes
        }
    }
}

/// A viewer's state and its requests' answers.
/// [`Viewer::on_select`]'s: file, the start's and the end's (line, column), from 1.
pub type SelectFn = Box<dyn Fn(&str, (usize, usize), (usize, usize)) + Send>;

/// How many edits were answered `queued` ([`Viewer::answer`]'s `edit` and
/// `set_file`), taken by the host, and told their end (`settled`): each
/// counted from the first.
#[derive(Default)]
struct Ends {
    queued: AtomicU64,
    taken: AtomicU64,
    told: AtomicU64,
}

pub struct Viewer {
    pages: Mutex<Pages>,
    diagnostics: Mutex<Value>,
    /// The first build's time and the builds so far: what a tab that joins
    /// later was not told.
    built_times: Mutex<(Option<f64>, u64)>,
    /// The last build's `settled` and `stats` events, as sent: a tab that
    /// joins after it is given them ([`Viewer::answer`]'s `info` `built`),
    /// not "no build yet" until the next edit.
    last_built: Mutex<(Value, Value)>,
    asks: Mutex<Vec<Ask>>,
    /// The edits answered `queued`, whose end the viewer waits for.
    ends: Ends,
    wake: Mutex<Option<Box<dyn Fn() + Send>>>,
    building: AtomicBool,
    /// The build under way's last progress record, as sent (none between
    /// builds): a tab that joins mid-build is given it with `status`, the
    /// step it missed (a pack being fetched), not the first one until the
    /// next record.
    progress: Mutex<Option<Value>>,
    /// The host's messages so far (the last [`CONSOLE`]), and its status
    /// line: what a viewer that joins shows first.
    console: Mutex<(std::collections::VecDeque<Value>, Value)>,
    diff: Mutex<Diff>,
    /// The last build's transcript, the job's `.log` (the `log` op: the
    /// viewer's "View log"), and the build it is of ([`Viewer::built`]'s
    /// count): made only when asked, never on the typing path.
    transcript: Mutex<(Arc<str>, u64)>,
    /// The builds announced ([`Viewer::built`]).
    builds: std::sync::atomic::AtomicU64,
    /// The cache's size and limit, emptied when asked (the `cache` op:
    /// the viewer's Clear cache; the host's).
    cache: Mutex<Option<CacheFn>>,
    prefs: Mutex<Option<PrefsFn>>,
    info: Mutex<Option<InfoFn>>,
    /// The review ops' host (none: no notes here).
    review: Mutex<Option<Arc<ReviewFn>>>,
    /// The commits of the project's history (the diff's picker).
    log: Mutex<Option<Box<dyn Fn(usize, usize) -> Result<Vec<Value>, String> + Send>>>,
    /// The project's files blamed (the `blame` op: the viewer's Blame, an
    /// overlay on the pages): the host's history ([`BlameFn`]).
    blame: Mutex<Option<BlameFn>>,
    /// Shows a source place (file, line, column from 1, and the place as
    /// `FILE:LINE:COL`): the host's editor.
    goto: Mutex<Option<Box<dyn Fn(&str, usize, usize, &str) + Send>>>,
    /// A selection on the pages, selected in the editor: file, its start's
    /// and its end's line and column (from 1).
    select: Mutex<Option<SelectFn>>,
    /// The bytes of a file of the project, by its name.
    read: Mutex<Option<Box<dyn Fn(&str) -> Option<Vec<u8>> + Send>>>,
    /// Where the events go (every viewer).
    emit: Mutex<Option<Box<dyn Fn(&str) + Send>>>,
    /// What every ask goes through before it is queued ([`Viewer::route_asks`]).
    route: Mutex<Option<Box<dyn Fn(Ask) -> Ask + Send>>>,
    /// The pages drawn as strips, their text and the outline
    /// (`phitex_render`, [`Viewer::frame`], [`Viewer::strips`]).
    strips: Mutex<phitex_render::Renderer>,
    /// The document's job name, its PDF's name where the PDF has no
    /// title ([`Viewer::set_job`]).
    job: Mutex<String>,
    /// The pages streamed while the build runs ([`Viewer::stream_page`]),
    /// until it is in ([`Viewer::built`]).
    streamed: Mutex<Streamed>,
    /// The origins of the pages streamed, made when asked while the
    /// build runs ([`StreamReads`]).
    stream_reads: Mutex<StreamReads>,
}

/// The pages a build streamed while it runs: each one's identity as the
/// viewer is told it (a page's own, [`STREAMED`] in it) and its file of its
/// own, by page (from 0).
#[derive(Default)]
struct Streamed {
    hashes: Vec<Option<u64>>,
    pdfs: std::collections::HashMap<usize, Arc<[u8]>>,
    /// The pages whose files draw them otherwise than the build's file will
    /// ([`phitex_tex::StreamedPage::exact`]: what they lack left out).
    inexact: std::collections::BTreeSet<usize>,
    /// Each page's glyphs as its writer showed them, its origins made
    /// when asked while the build runs ([`phitex_tex::StreamedOrigins`]):
    /// none where origins are off.
    origins: std::collections::HashMap<usize, phitex_tex::StreamedOrigins>,
}

/// The answers made of the pages streamed while the build runs
/// ([`Streamed::origins`]), each by its page and its identity as told
/// (a page streamed again with another one is asked again): the files
/// they name and the page's origins (none: no glyph had a source).
#[derive(Default)]
struct StreamReads {
    pages: std::collections::HashMap<
        (usize, u64),
        (Vec<String>, Option<Arc<phitex_tex::PageOrigins>>),
    >,
}

/// How long one ask of the pages streamed makes their origins for at
/// most, past its first page ([`Viewer::streamed_page_of`]): the rest
/// made at its next ask, which a viewer makes at once ("pending"). A
/// core without threads answers in a turn its build gives the host.
const STREAM_READ_SLICE: std::time::Duration = std::time::Duration::from_millis(30);

impl Streamed {
    /// Page `k` streamed ([`Viewer::stream_page`]'s arguments): kept, and
    /// the `page` event to tell (none: nothing new to tell).
    fn put(
        &mut self,
        k: usize,
        hash: u64,
        pdf: Vec<u8>,
        pages: u64,
        exact: bool,
        origins: Option<phitex_tex::StreamedOrigins>,
    ) -> Option<String> {
        let h = hash ^ STREAMED;
        if self.hashes.get(k) == Some(&Some(h)) {
            if !(exact && self.inexact.remove(&k)) {
                return None;
            }
        } else if pdf.is_empty() {
            return None;
        } else {
            if self.hashes.len() <= k {
                self.hashes.resize(k + 1, None);
            }
            self.hashes[k] = Some(h);
            self.pdfs.insert(k, Arc::from(pdf));
            match origins {
                Some(o) => self.origins.insert(k, o),
                None => self.origins.remove(&k),
            };
            if exact {
                self.inexact.remove(&k);
            } else {
                self.inexact.insert(k);
            }
        }
        let n = pages.max(u64::try_from(k).unwrap_or(u64::MAX).saturating_add(1));
        Some(
            json!({"event": "page", "k": k, "hash": format!("{h:016x}"), "pages": n, "exact": exact})
                .to_string(),
        )
    }

    /// Page `k` streamed withdrawn ([`Viewer::withdraw_page`]): no file of
    /// its own, its identity none; and the `withdrawn` event to tell,
    /// `settled` the pages the build in has (none: it was not streamed).
    fn withdraw(&mut self, k: usize, settled: usize) -> Option<String> {
        if !matches!(self.hashes.get(k), Some(Some(_))) {
            return None;
        }
        self.hashes[k] = None;
        while self.hashes.last() == Some(&None) {
            self.hashes.pop();
        }
        self.pdfs.remove(&k);
        self.inexact.remove(&k);
        self.origins.remove(&k);
        let n = settled.max(self.hashes.len());
        Some(json!({"event": "withdrawn", "k": k, "pages": n}).to_string())
    }

    /// `hashes` with the pages streamed over them (a viewer that asks
    /// while the build runs is shown them), and those drawn otherwise
    /// than the build's file will.
    fn over(&self, mut hashes: Vec<u64>) -> (Vec<u64>, Vec<usize>) {
        if hashes.len() < self.hashes.len() {
            hashes.resize(self.hashes.len(), 0);
        }
        for (k, h) in self.hashes.iter().enumerate() {
            if let Some(h) = h {
                hashes[k] = *h;
            }
        }
        (hashes, self.inexact.iter().copied().collect())
    }
}

/// What a streamed page's identity has in it (xor): no page the build
/// settles with is named so, and each streamed page is drawn again from
/// the build's file when it is in. A streamed page is the page as a pass
/// of the build made it, which the build may make otherwise; and its file
/// of its own has no other page to link to.
pub const STREAMED: u64 = 0x5354_5245_414d_4544;

/// The messages a viewer that joins is shown.
const CONSOLE: usize = 2000;

impl Default for Viewer {
    fn default() -> Viewer {
        Viewer {
            pages: Mutex::new(Pages::default()),
            diagnostics: Mutex::new(json!([])),
            built_times: Mutex::new((None, 0)),
            last_built: Mutex::new((Value::Null, Value::Null)),
            asks: Mutex::new(Vec::new()),
            wake: Mutex::new(None),
            building: AtomicBool::new(false),
            progress: Mutex::new(None),
            console: Mutex::new((std::collections::VecDeque::new(), Value::Null)),
            diff: Mutex::new(Diff::default()),
            transcript: Mutex::new((Arc::from(""), u64::MAX)),
            builds: std::sync::atomic::AtomicU64::new(0),
            ends: Ends::default(),
            cache: Mutex::new(None),
            prefs: Mutex::new(None),
            info: Mutex::new(None),
            review: Mutex::new(None),
            log: Mutex::new(None),
            blame: Mutex::new(None),
            goto: Mutex::new(None),
            select: Mutex::new(None),
            read: Mutex::new(None),
            emit: Mutex::new(None),
            route: Mutex::new(None),
            strips: Mutex::new(phitex_render::Renderer::new()),
            job: Mutex::new(String::new()),
            streamed: Mutex::new(Streamed::default()),
            stream_reads: Mutex::new(StreamReads::default()),
        }
    }
}

thread_local! {
    /// The events made on this thread while it answers in the broadcasts'
    /// turn ([`Viewer::answer_in_turn`]), sent after its reply.
    static ANSWERING: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

impl Viewer {
    /// The events from now on go to `emit` (each a JSON text).
    pub fn on_emit(&self, emit: Box<dyn Fn(&str) + Send>) {
        *lock(&self.emit) = Some(emit);
    }

    fn emit(&self, text: &str) {
        // (an answer under way on this thread holds the broadcasts' turn:
        // the event goes out after its reply, [`Viewer::answer_in_turn`])
        if ANSWERING.with(|a| {
            a.borrow_mut()
                .as_mut()
                .map(|q| q.push(text.to_owned()))
                .is_some()
        }) {
            return;
        }
        if let Some(e) = lock(&self.emit).as_ref() {
            e(text);
        }
    }

    /// [`Viewer::answer`] for a browser, its reply given to `send` in the
    /// broadcasts' turn (the `emit` lock): an event made after the answer
    /// was made reaches the browser after the reply, never before it. The
    /// socket's sends take turns with the broadcasts, and a reply made
    /// before an event but sent after it misled the browser: the console's
    /// backlog made before a build's end, replayed after the end's live
    /// "busy" line, left the tab saying "Building…" (the browser suite's
    /// title red, 1 run in 20); a page's origins answered "not made yet"
    /// after the `origins` event said they were. An event the answer makes
    /// itself goes after the reply. `send`'s result returned.
    pub fn answer_in_turn(&self, req: &Value, send: impl FnOnce(&str) -> bool) -> bool {
        // (the origins of a page streamed made before the turn: the
        // pages streamed meanwhile are told, not held behind them)
        self.streamed_reads(req);
        let turn = lock(&self.emit);
        ANSWERING.with(|a| *a.borrow_mut() = Some(Vec::new()));
        let reply = self.answer(req);
        let later = ANSWERING
            .with(|a| a.borrow_mut().take())
            .unwrap_or_default();
        let ok = send(&reply);
        if let Some(e) = turn.as_ref() {
            for t in &later {
                e(t);
            }
        }
        ok
    }

    /// A `source` place shown by `goto(file, line, col, place)`.
    pub fn on_goto(&self, goto: Box<dyn Fn(&str, usize, usize, &str) + Send>) {
        *lock(&self.goto) = Some(goto);
    }

    /// A selection on the pages (the `select` op: bytes of a file) given
    /// to `select` as lines and columns, for the editor to select.
    pub fn on_select(&self, select: SelectFn) {
        *lock(&self.select) = Some(select);
    }

    /// The project's files read by `read` (a `source` place's line).
    pub fn on_read(&self, read: Box<dyn Fn(&str) -> Option<Vec<u8>> + Send>) {
        *lock(&self.read) = Some(read);
    }

    /// The bytes of the project's file `name`, as the host's `read` gives
    /// them (none: no such file, or no `read`).
    pub fn file(&self, name: &str) -> Option<Vec<u8>> {
        lock(&self.read).as_ref().and_then(|r| r(name))
    }

    /// Page `k` of the PDF shown ([`Viewer::pdf`]) at `scale` pixels a
    /// point, as strips (`phitex_render`): its size in pixels and points,
    /// its bands (each `[key, top, height, left, width]`, the key in hex:
    /// a line, or its part in one column), its text and
    /// links (`viewer/src/types.ts`' `Link`), and what drawing it took
    /// (`drawn` and `kept` bands, microseconds).
    pub fn frame(&self, k: usize, scale: f32) -> Option<Value> {
        self.frame_in(k, scale, None)
    }

    /// [`Viewer::frame`], only the part of the page in `win` drawn
    /// (fractions of its width and height: left, top, right, bottom;
    /// `phitex_render::Renderer::frame_in`): its `win` the part drawn in
    /// pixels (left, top, width, height), each band's strip that wide,
    /// from its left. A zoomed-in viewer's, past the pixels a whole page
    /// can take.
    pub fn frame_in(&self, k: usize, scale: f32, win: Option<[f32; 4]>) -> Option<Value> {
        use phitex_render::Target;
        if !(0.05..=16.0).contains(&scale) {
            return None;
        }
        // (a page streamed while the build runs: its file of its own; the
        // diff's own while the diff is shown)
        let streamed = {
            let d = lock(&self.diff);
            if d.shown {
                d.streamed.pdfs.get(&k).cloned()
            } else {
                drop(d);
                lock(&self.streamed).pdfs.get(&k).cloned()
            }
        };
        // (the page's identity with the file it is drawn from, read with
        // it: a frame asked as a build came in is said to be the last
        // build's page, which the viewer draws again, not the new one's)
        let (pdf, at, hash) = if let Some(p) = streamed {
            (p, 0, lock(&self.streamed).hashes.get(k).copied().flatten())
        } else {
            let d = lock(&self.diff);
            if d.shown {
                (d.pdf.clone()?, k, d.hashes.get(k).copied())
            } else {
                drop(d);
                let p = lock(&self.pages);
                (p.pdf.clone()?, k, p.hashes.get(k).copied())
            }
        };
        let t = std::time::Instant::now();
        let f = lock(&self.strips).frame_in(&pdf, at, scale, win)?;
        let us = t.elapsed().as_micros();
        let bands: Vec<Value> = f
            .bands
            .iter()
            .map(|b| json!([format!("{:016x}", b.key), b.y, b.h, b.x, b.w]))
            .collect();
        let links: Vec<Value> = f
            .links
            .iter()
            .map(|l| {
                let [a, b, c, d] = l.rect;
                match &l.target {
                    Target::Uri(u) => json!([a, b, c, d, u]),
                    // (the destination's name last where it has one:
                    // hyperref's `cite.KEY`, `section.2`)
                    Target::Page(p, y) => match &l.name {
                        Some(n) => json!([a, b, c, d, p, y, n]),
                        None => json!([a, b, c, d, p, y]),
                    },
                }
            })
            .collect();
        Some(json!({
            "pw": f.pw, "ph": f.ph, "w": f.w, "h": f.h,
            "bands": bands, "text": lines_json(&f.text), "links": links,
            "drawn": f.drawn, "kept": f.kept, "win": f.win,
            "hash": hash.map(|h| format!("{h:016x}")),
            "us": {"open": f.open_us, "probe": f.probe_us, "draw": f.draw_us, "all": us},
        }))
    }

    /// The strips of `keys` (hex, comma-separated, as [`Viewer::frame`]
    /// gives them): each one's width and height (`u32`, little-endian)
    /// and its RGBA pixels, in the order asked; one unknown (dropped since
    /// its frame) 0 by 0.
    pub fn strips(&self, keys: &str) -> Vec<u8> {
        let r = lock(&self.strips);
        let mut out = Vec::new();
        for key in keys.split(',').filter(|k| !k.is_empty()) {
            match u64::from_str_radix(key, 16).ok().and_then(|k| r.strip(k)) {
                Some(st) => {
                    out.extend_from_slice(&st.w.to_le_bytes());
                    out.extend_from_slice(&st.h.to_le_bytes());
                    out.extend_from_slice(&st.rgba);
                }
                None => out.extend_from_slice(&[0; 8]),
            }
        }
        out
    }

    /// [`Viewer::frame`] and the strips of its bands the viewer has not
    /// got, in one answer (a host whose requests queue on one thread: one
    /// round trip a page). `have`: the keys it has (hex, comma-separated;
    /// those of the page it last showed do). The bytes are the frame's
    /// JSON's length (`u32`, little-endian), the JSON (with `sent`: the
    /// keys whose strips follow), then those strips as [`Viewer::strips`]
    /// gives them.
    pub fn frame_with(&self, k: usize, scale: f32, have: &str) -> Option<Vec<u8>> {
        self.frame_with_in(k, scale, have, None)
    }

    /// [`Viewer::frame_with`] of [`Viewer::frame_in`]'s part of the page.
    pub fn frame_with_in(
        &self,
        k: usize,
        scale: f32,
        have: &str,
        win: Option<[f32; 4]>,
    ) -> Option<Vec<u8>> {
        let mut f = self.frame_in(k, scale, win)?;
        let have: std::collections::HashSet<&str> =
            have.split(',').filter(|s| !s.is_empty()).collect();
        let mut sent: Vec<String> = Vec::new();
        for b in f["bands"].as_array().into_iter().flatten() {
            if let Some(key) = b[0].as_str()
                && !have.contains(key)
                && !sent.iter().any(|s| s == key)
            {
                sent.push(key.to_owned());
            }
        }
        let strips = self.strips(&sent.join(","));
        f["sent"] = json!(sent);
        let text = f.to_string();
        let mut out = Vec::with_capacity(4 + text.len() + strips.len());
        out.extend_from_slice(&u32::try_from(text.len()).unwrap_or(u32::MAX).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
        out.extend_from_slice(&strips);
        Some(out)
    }

    /// Every page's text of the PDF shown, line by line (for finding).
    fn text_json(&self) -> Value {
        let Some(pdf) = self.pdf() else {
            return json!([]);
        };
        let mut r = lock(&self.strips);
        let n = r.pages(&pdf).unwrap_or(0);
        Value::Array(
            (0..n)
                .map(|k| {
                    r.text(&pdf, k)
                        .map_or_else(|| json!([]), |t| lines_json(&t))
                })
                .collect(),
        )
    }

    /// The outline of the PDF shown, as the viewer's entries
    /// (`viewer/src/outline.ts`' `Entry`: title, page, its printed number, place, entries).
    fn outline_json(&self) -> Value {
        fn conv(es: &[phitex_render::Entry]) -> Value {
            Value::Array(
                es.iter()
                    .map(|e| json!({"t": e.title, "p": e.page, "l": e.label, "y": e.y, "k": conv(&e.kids)}))
                    .collect(),
            )
        }
        let Some(pdf) = self.pdf() else {
            return json!([]);
        };
        conv(&lock(&self.strips).outline(&pdf))
    }

    /// The PDF the viewer loads (`doc.pdf`): the diff's while its pages
    /// are the ones shown, else the last build's.
    pub fn pdf(&self) -> Option<Arc<[u8]>> {
        // (one lock at a time: the answers take the pages' before the
        // diff's)
        let d = lock(&self.diff);
        if d.shown {
            return d.pdf.clone();
        }
        drop(d);
        lock(&self.pages).pdf.clone()
    }

    /// The last build's pages, by hash (the document's, whatever is shown).
    pub fn page_hashes(&self) -> Vec<u64> {
        lock(&self.pages).hashes.clone()
    }

    /// The document's job name (`thesis` of `thesis.tex`, `--jobname`'s):
    /// its downloads' name where its PDF has no title.
    pub fn set_job(&self, job: &str) {
        job.clone_into(&mut lock(&self.job));
    }

    /// The last build's PDF's title (its Info dictionary's `/Title`), as
    /// text; none: no PDF, or no title.
    pub fn title(&self) -> Option<String> {
        let pdf = lock(&self.pages).pdf.clone()?;
        lock(&self.strips).title(&pdf)
    }

    /// The document's downloads' name, without its extension: its PDF's
    /// title, else its job's, made a file name ([`crate::filename`]).
    pub fn file_stem(&self) -> String {
        let job = lock(&self.job).clone();
        crate::filename::file_stem(self.title().as_deref(), &job)
    }

    /// The diff's PDF and marked-up text (none: no diff yet).
    pub fn diff_pdf(&self) -> Option<Arc<[u8]>> {
        lock(&self.diff).pdf.clone()
    }

    pub fn diff_tex(&self) -> Option<String> {
        lock(&self.diff).tex.clone()
    }

    /// Every ask from now on (a request's, [`Viewer::answer`], or a host's,
    /// [`Viewer::push`]) goes through `route` before it is queued, in the
    /// order they came (the live document's main-file edits sent to a
    /// running build, [`crate::document::Document::absorber`]).
    pub fn route_asks(&self, route: Box<dyn Fn(Ask) -> Ask + Send>) {
        *lock(&self.route) = Some(route);
    }

    /// Call `wake` when a browser asks the watch for something.
    pub fn on_ask(&self, wake: Box<dyn Fn() + Send>) {
        *lock(&self.wake) = Some(wake);
    }

    /// Where the host's messages go (the CLI's `Ui::tap`): kept,
    /// and pushed to the browsers as `{"event":"console","item":…}`.
    pub fn console(self: &Arc<Self>) -> Box<dyn Fn(Value) + Send> {
        let s = self.clone();
        Box::new(move |item: Value| {
            // (kept and sent in one turn of the broadcasts: a backlog
            // answered in its turn holds every item sent before it and
            // none sent after, [`Viewer::answer_in_turn`])
            let answering = ANSWERING.with(|a| a.borrow().is_some());
            let turn = (!answering).then(|| lock(&s.emit));
            {
                let mut c = lock(&s.console);
                if item["kind"] == "status" {
                    c.1 = item.clone();
                } else {
                    if c.0.len() == CONSOLE {
                        c.0.pop_front();
                    }
                    c.0.push_back(item.clone());
                }
            }
            let text = json!({"event": "console", "item": item}).to_string();
            match &turn {
                Some(t) => {
                    if let Some(e) = t.as_ref() {
                        e(&text);
                    }
                }
                None => s.emit(&text),
            }
        })
    }

    /// The editor's cursor at byte `at` of `file`'s text, in word `word`
    /// of line `line` (bytes, as [`Ask::Cursor`]): the browsers show it
    /// from the pages' glyph origins (`{event: "follow"}`, the session's
    /// `followBytes`).
    pub fn follow(
        &self,
        file: &str,
        at: usize,
        word: Option<(usize, usize)>,
        line: (usize, usize),
    ) {
        let word = word.map(|(a, b)| json!([a, b]));
        self.emit(
            &json!({"event": "follow", "file": file, "at": at, "word": word, "line": [line.0, line.1]})
                .to_string(),
        );
    }

    /// The editor's cursor and selection ([`Ask::Cursor`]'s) shown on
    /// the pages: the selection as itself, its range (the cursor at its
    /// end marked too put a word past the selection on the page, the one
    /// the end stood before, as Overleaf's editor never does); else the
    /// cursor followed, and an empty selection told.
    pub fn cursor(
        &self,
        file: &str,
        at: usize,
        word: Option<(usize, usize)>,
        line: (usize, usize),
        select: Option<(usize, usize)>,
    ) {
        match select {
            Some((a, b)) if a != b => self.select(file, a, b),
            _ => {
                self.follow(file, at, word, line);
                if let Some((a, b)) = select {
                    self.select(file, a, b);
                }
            }
        }
    }

    /// The editor's selection, bytes `from..to` of `file`'s text (empty:
    /// none): the browsers mark its glyphs on every page (`{event:
    /// "select"}`, the session's `selectBytes`).
    pub fn select(&self, file: &str, from: usize, to: usize) {
        self.emit(&json!({"event": "select", "file": file, "from": from, "to": to}).to_string());
    }

    /// The history the diff's picker lists, from `log(skip, limit)`.
    /// The last build's transcript (its `.log`), for the `log` op: the
    /// answer to [`Ask::Transcript`].
    pub fn set_transcript(&self, text: &str) {
        let n = self.builds.load(Ordering::Relaxed);
        *lock(&self.transcript) = (Arc::from(text), n);
    }

    /// The cache's account for the `cache` op (`true`: emptied first):
    /// `{bytes, limit, dir, freed}`.
    pub fn on_cache(&self, cache: CacheFn) {
        *lock(&self.cache) = Some(cache);
    }

    /// The user's preferences for the `prefs` op ([`PrefsFn`]).
    pub fn on_prefs(&self, prefs: PrefsFn) {
        *lock(&self.prefs) = Some(prefs);
    }

    /// The user's preferences as they are now (the `prefs` op's answer,
    /// nothing set): none without a host's, or when they can't be read.
    pub fn prefs_now(&self) -> Option<Value> {
        lock(&self.prefs).as_ref().and_then(|f| f(None).ok())
    }

    /// What the host tells for the `info` op ([`InfoFn`]).
    pub fn on_info(&self, info: InfoFn) {
        *lock(&self.info) = Some(info);
    }

    /// The review ops (`review_*`) answered by `review` ([`ReviewFn`]).
    pub fn on_review(&self, review: ReviewFn) {
        *lock(&self.review) = Some(Arc::new(review));
    }

    /// An event of the host's own (`v`, with its `event`) to every viewer:
    /// the review's state (§9.5).
    pub fn event(&self, v: &Value) {
        self.emit(&v.to_string());
    }

    pub fn on_log(&self, log: Box<dyn Fn(usize, usize) -> Result<Vec<Value>, String> + Send>) {
        *lock(&self.log) = Some(log);
    }

    /// The `blame` op answered by `blame` ([`BlameFn`]).
    pub fn on_blame(&self, blame: BlameFn) {
        *lock(&self.blame) = Some(blame);
    }

    /// A diff's build begins: its state (its changes, known before it is
    /// typeset) and marked-up text; the browsers told. It has no pages
    /// until its build is in ([`Viewer::diff`]) but those it streams
    /// ([`Viewer::diff_stream_page`]): the last diff's PDF, pages and
    /// origins are another text's, dropped (a viewer keeps showing what it
    /// shows until a page comes).
    pub fn diff_begins(&self, state: Value, tex: String) {
        let mut d = lock(&self.diff);
        d.streamed = Streamed::default();
        d.tex = Some(tex);
        d.pdf = None;
        d.hashes = Vec::new();
        d.origins = None;
        d.state = state;
        let shown = d.shown;
        if let Some(o) = d.state.as_object_mut() {
            o.insert("shown".into(), Value::Bool(shown));
        }
        let msg = json!({"event": "diff", "diff": d.state}).to_string();
        drop(d);
        self.emit(&msg);
    }

    /// Page `k` (from 0) of the diff's build streamed while it runs, as
    /// [`Viewer::stream_page`] is the document's: kept until the diff's
    /// build is in, and told (`{"event":"page",...}`) while the diff's
    /// pages are the ones shown. A viewer that shows the diff after it
    /// is given them with the pages ([`Viewer::diff_shown`]'s `settled`).
    pub fn diff_stream_page(&self, k: usize, hash: u64, pdf: Vec<u8>, pages: u64, exact: bool) {
        let mut d = lock(&self.diff);
        // (a page the diff's build in already has: as `stream_page`)
        if d.hashes.get(k) == Some(&hash) {
            return;
        }
        let told = d.streamed.put(k, hash, pdf, pages, exact, None);
        let shown = d.shown;
        drop(d);
        if let Some(e) = told.filter(|_| shown) {
            self.emit(&e);
        }
    }

    /// Page `k` (from 0) of the diff's build streamed while it runs is
    /// withdrawn, as [`Viewer::withdraw_page`] is the document's.
    pub fn diff_withdraw_page(&self, k: usize) {
        let mut d = lock(&self.diff);
        let settled = d.hashes.len();
        let told = d.streamed.withdraw(k, settled);
        let shown = d.shown;
        drop(d);
        if let Some(e) = told.filter(|_| shown) {
            self.emit(&e);
        }
    }

    /// The diff is (still) under way: its state, PDF, pages and text; the
    /// browsers told, and given its pages if they are the ones shown (the
    /// pages it streamed, its own from now on).
    pub fn diff(
        &self,
        state: Value,
        pdf: Option<Arc<[u8]>>,
        hashes: Vec<u64>,
        tex: String,
        origins: Option<Origins>,
    ) {
        let mut d = lock(&self.diff);
        let streamed = !std::mem::take(&mut d.streamed).hashes.is_empty();
        let redraw = d.shown && (d.hashes != hashes || d.pdf.is_none() || streamed);
        d.pdf = pdf;
        d.hashes = hashes;
        d.tex = Some(tex);
        d.origins = origins;
        d.state = state;
        let shown = d.shown;
        if let Some(o) = d.state.as_object_mut() {
            o.insert("shown".into(), Value::Bool(shown));
        }
        let msg = json!({"event": "diff", "diff": d.state}).to_string();
        drop(d);
        self.emit(&msg);
        if redraw {
            self.emit(&json!({"event": "settled", "since_ms": null}).to_string());
        }
    }

    /// The diff's pages shown (`on`) or the document's: the browsers draw
    /// the ones now shown.
    pub fn diff_shown(&self, on: bool) {
        let mut d = lock(&self.diff);
        let on = on && d.tex.is_some();
        if d.shown == on {
            return;
        }
        d.shown = on;
        if let Some(o) = d.state.as_object_mut() {
            o.insert("shown".into(), Value::Bool(on));
        }
        let msg = json!({"event": "diff", "diff": d.state}).to_string();
        drop(d);
        self.emit(&msg);
        self.emit(&json!({"event": "settled", "since_ms": null}).to_string());
    }

    /// Whether the diff's pages are the ones shown.
    pub fn diff_is_shown(&self) -> bool {
        lock(&self.diff).shown
    }

    /// No diff any more: the document's pages shown.
    pub fn diff_stopped(&self) {
        let shown = std::mem::take(&mut *lock(&self.diff)).shown;
        self.emit(&json!({"event": "diff", "diff": {}}).to_string());
        if shown {
            self.emit(&json!({"event": "settled", "since_ms": null}).to_string());
        }
    }

    /// Ask `a` of the watch, as a viewer's request would (an editor's
    /// change pushed by the host).
    pub fn push(&self, a: Ask) {
        self.ask(a);
    }

    /// What the browsers asked for since last taken.
    /// Whether an ask waits to be taken (an edit, a request of the
    /// watch's): work nobody waits for is put off while one does.
    pub fn has_asks(&self) -> bool {
        !lock(&self.asks).is_empty()
    }

    /// The pages' origins, made after the build that changed them was
    /// announced (off the typing path: when no ask waits, or when asked),
    /// and the viewers told which pages' origins changed.
    pub fn set_origins(&self, origins: Option<Origins>, changed: Option<OriginsChanged>) {
        {
            let mut p = lock(&self.pages);
            p.made = origins
                .as_ref()
                .map(|o| (0..o.pages.len()).collect())
                .unwrap_or_default();
            p.origins = origins;
        }
        if let Some(c) = &changed {
            self.emit(&json!({"event": "origins", "pages": c.pages, "edits": c.edits}).to_string());
        }
    }

    /// Page `k`'s origins, made when asked ([`Ask::Origins`]), `files`
    /// the files they name (all the build's so far), for the `origins`
    /// op; none: the page has none.
    pub fn put_origins(
        &self,
        k: usize,
        files: Vec<String>,
        page: Option<Arc<phitex_tex::PageOrigins>>,
    ) {
        let mut p = lock(&self.pages);
        let o = p.origins.get_or_insert_with(Origins::default);
        o.files = files;
        if o.pages.len() <= k {
            o.pages.resize(k + 1, None);
        }
        o.pages[k] = page;
        p.made.insert(k);
    }

    /// The pages byte `at` of `file` was placed on, made when asked
    /// ([`Ask::PageOf`]), for the `page_of` op.
    pub fn put_page_of(&self, file: String, at: usize, pages: Vec<usize>) {
        lock(&self.pages).placed.insert((file, at), pages);
    }

    /// The outline made from the `.toc` ([`crate::toc`]), when asked
    /// ([`Ask::Outline`]), for the `outline` op.
    pub fn put_outline(&self, items: Value) {
        lock(&self.pages).outline = Some(items);
    }

    /// The pages in the PDF shown (0: none, or not read).
    pub fn page_count(&self) -> usize {
        let Some(pdf) = self.pdf() else { return 0 };
        lock(&self.strips).pages(&pdf).unwrap_or(0)
    }

    /// The citation at a point of a page, made when asked
    /// ([`Ask::Cites`]), for the `cites` op: `{"cites": [...]}`, or
    /// `{"cites": null}` (no citation there).
    pub fn put_cites(&self, page: usize, x: u32, y: u32, answer: Value) {
        lock(&self.pages).cites.insert((page, x, y), answer);
    }

    /// The citation links under point (`x`, `y`) of page `k` (points from
    /// its top left, a point's slack around each link's box), as hyperref
    /// makes them: each a link to the named destination `cite.KEY`. Each
    /// key in the links' order, with where its link goes (its entry: page
    /// from 0, its top, its left). Exact, read from the PDF: a document
    /// without hyperref's citation links has none.
    pub fn cite_links(
        &self,
        k: usize,
        x: f64,
        y: f64,
    ) -> Vec<(String, usize, Option<f64>, Option<f64>)> {
        let Some(pdf) = self.pdf() else {
            return Vec::new();
        };
        let links = lock(&self.strips).links(&pdf, k);
        links
            .iter()
            .filter(|l| {
                let [a, b, c, d] = l.rect;
                x >= a - 1.0 && x <= c + 1.0 && y >= b - 1.0 && y <= d + 1.0
            })
            .filter_map(|l| {
                let key = l.name.as_deref()?.strip_prefix("cite.")?.to_owned();
                match l.target {
                    phitex_render::Target::Page(p, top) => Some((key, p, top, l.left)),
                    phitex_render::Target::Uri(_) => None,
                }
            })
            .collect()
    }

    pub fn take_asks(&self) -> Vec<Ask> {
        let mut q = lock(&self.asks);
        self.ends
            .taken
            .store(self.ends.queued.load(Ordering::Relaxed), Ordering::Relaxed);
        std::mem::take(&mut *q)
    }

    /// The asks taken left nothing to build (a character replaced by
    /// itself, a file no build reads): the edits among them whose end no
    /// build has told are told it, `settled` with no build's time. A
    /// viewer sends its next edit only once the last one's end is told.
    pub fn nothing_to_build(&self) {
        let taken = self.ends.taken.load(Ordering::Relaxed);
        if self.ends.told.fetch_max(taken, Ordering::Relaxed) < taken {
            self.emit(&json!({"event": "settled", "since_ms": null}).to_string());
        }
    }

    /// Page `k` (from 0) made while the build runs, `hash` its identity
    /// as the build would name it, `pdf` a file of that page alone
    /// ([`phitex_tex::StreamedPage`]), `pages` the pages shipped so far:
    /// `exact` whether it draws the page as the build's file will: kept
    /// until the build is in and the viewers told,
    /// `{"event":"page","k":K,"hash":H,"pages":N,"exact":E}` (`H` as
    /// [`STREAMED`] says). The same page again tells nothing, but where it
    /// was not exact and now is (`pdf` empty: the page told before, now
    /// known exact): told again, exact. Told only while the document's
    /// pages are the ones shown, not the diff's ([`Viewer::diff_shown`]
    /// gives them to the viewer when they are again).
    pub fn stream_page(&self, k: usize, hash: u64, pdf: Vec<u8>, pages: u64, exact: bool) {
        self.stream_page_with(k, hash, pdf, pages, exact, None);
    }

    /// Page `p` streamed while the build runs, `pages` the pages shipped
    /// so far (the session's [`crate::progress::Meter::on_streamed`]):
    /// [`Viewer::stream_page`], with its glyphs (its origins made when
    /// asked, while the build goes on), or [`Viewer::withdraw_page`].
    pub fn streamed(&self, p: &phitex_tex::StreamedPage, pages: u64) {
        let Ok(k) = usize::try_from(p.page.saturating_sub(1)) else {
            return;
        };
        if p.gone {
            self.withdraw_page(k);
        } else {
            self.stream_page_with(k, p.hash, p.pdf.clone(), pages, p.exact, p.origins.clone());
        }
    }

    fn stream_page_with(
        &self,
        k: usize,
        hash: u64,
        pdf: Vec<u8>,
        pages: u64,
        exact: bool,
        origins: Option<phitex_tex::StreamedOrigins>,
    ) {
        // (a page the build in already has, as it is: its file made beside
        // the evaluation came after the build was in. Kept, it took the
        // build's page over, the viewer drew it again from a file of its
        // own, blank meanwhile, as a view scrolled over it)
        if lock(&self.pages).hashes.get(k) == Some(&hash) {
            return;
        }
        let told = lock(&self.streamed).put(k, hash, pdf, pages, exact, origins);
        if let Some(e) = told.filter(|_| !lock(&self.diff).shown) {
            self.emit(&e);
        }
    }

    /// Page `k` (from 0) streamed while the build runs is withdrawn
    /// ([`phitex_tex::StreamedPage::gone`]: the run that made it was
    /// refuted, and no page that stands is there as told): its file
    /// dropped, the page the last build has there shown again, or none
    /// past those, and the viewers told,
    /// `{"event":"withdrawn","k":K,"pages":N}` (`N` the pages there are
    /// now: the last build's, or as far as a page streamed that stands).
    /// Told only while the document's pages are the ones shown, as
    /// [`Viewer::stream_page`]'s.
    pub fn withdraw_page(&self, k: usize) {
        let settled = lock(&self.pages).stand().len();
        let told = lock(&self.streamed).withdraw(k, settled);
        if let Some(e) = told.filter(|_| !lock(&self.diff).shown) {
            self.emit(&e);
        }
    }

    /// Page `k` streamed while the build runs, shown from its own file:
    /// its origins (of the page as streamed: [`phitex_tex::StreamedOrigins`])
    /// and the files they name, made now where `make` (else only those
    /// made). None: no page streamed there with its glyphs, or not made.
    fn streamed_origins(
        &self,
        k: usize,
        make: bool,
    ) -> Option<(Vec<String>, Option<Arc<phitex_tex::PageOrigins>>)> {
        let (h, o, pdf) = {
            let st = lock(&self.streamed);
            let h = st.hashes.get(k).copied().flatten()?;
            (h, st.origins.get(&k)?.clone(), st.pdfs.get(&k)?.clone())
        };
        if let Some(a) = lock(&self.stream_reads).pages.get(&(k, h)) {
            return Some(a.clone());
        }
        if !make {
            return None;
        }
        // (made with no lock of the viewer's held: the build streams on)
        let a = o.page(&pdf);
        // (kept while the page is the one streamed there: the build in
        // clears them, [`Viewer::built`])
        let mut r = lock(&self.stream_reads);
        if lock(&self.streamed).hashes.get(k).copied().flatten() == Some(h) {
            r.pages.insert((k, h), a.clone());
        }
        Some(a)
    }

    /// The pages streamed while the build runs that show a glyph of the
    /// text node holding byte `at` of `file` (the `page_of` op's, as the
    /// build's own pages answer it), their origins made as needed where
    /// `make`, for [`STREAM_READ_SLICE`] past the first: none found
    /// (none streamed, none of them, or not all made yet), none.
    fn streamed_page_of(&self, file: &str, at: usize, make: bool) -> Option<Vec<usize>> {
        let (mut ks, any) = {
            let st = lock(&self.streamed);
            let ks: Vec<usize> = st.origins.keys().copied().collect();
            (ks, st.origins.values().next().cloned()?)
        };
        ks.sort_unstable();
        let (a, b) = any.node_of(file, at)?;
        let bare = file.trim_start_matches("./");
        let t0 = std::time::Instant::now();
        let mut made_one = false;
        let mut found = Vec::new();
        for k in ks {
            let fresh = make && (!made_one || t0.elapsed() < STREAM_READ_SLICE);
            let was = self.streamed_origins(k, false);
            let got = match was {
                Some(x) => Some(x),
                None if fresh => {
                    made_one = true;
                    self.streamed_origins(k, true)
                }
                None => None,
            };
            let Some((files, Some(g))) = got else {
                continue;
            };
            let Some(f) = files
                .iter()
                .position(|n| n == bare || format!("{n}.tex") == bare)
                .and_then(|f| u32::try_from(f).ok())
            else {
                continue;
            };
            if (0..g.len()).any(|i| g.file[i] == f && g.start[i] < b && g.end[i] > a) {
                found.push(k);
            }
        }
        (!found.is_empty()).then_some(found)
    }

    /// What `req` reads of the pages streamed made now, before its
    /// answer is made in the broadcasts' turn ([`Viewer::answer_in_turn`]).
    fn streamed_reads(&self, req: &Value) {
        match req.get("op").and_then(Value::as_str) {
            Some("origins") => {
                if !lock(&self.diff).shown {
                    let k = req.get("page").and_then(index).unwrap_or(0);
                    self.streamed_origins(k, true);
                }
            }
            Some("page_of") => {
                let file = req.get("file").and_then(Value::as_str).unwrap_or("");
                let at = req.get("at").and_then(index).unwrap_or(0);
                self.streamed_page_of(file, at, true);
            }
            _ => {}
        }
    }

    /// The pages streamed so far (from 0; none: not streamed).
    pub fn streamed_hashes(&self) -> Vec<Option<u64>> {
        lock(&self.streamed).hashes.clone()
    }

    /// A progress record of the build under way (the session's
    /// [`crate::progress::Meter`]): `{"event":"progress", ...}`.
    pub fn progress(&self, p: &crate::progress::Progress) {
        let e = p.event();
        self.emit(&e.to_string());
        *lock(&self.progress) = Some(e);
    }

    /// A build began (`true`) or ended: its progress records forgotten.
    pub fn building(&self, on: bool) {
        self.building.store(on, Ordering::Relaxed);
        *lock(&self.progress) = None;
        self.emit(&json!({"event": "building", "on": on}).to_string());
    }

    /// The file on disk is exact already (nothing to write when idle):
    /// the browsers told, as when it is written.
    /// A build's stats, as the watch's `s` shows them (one object, the
    /// same fields every build): `{"event":"stats", ...}`, for a timing
    /// popover's "Copy debug info". Sent for every build, after `settled`.
    pub fn stats(&self, stats: &Value) {
        let mut e = serde_json::Map::new();
        e.insert("event".into(), json!("stats"));
        if let Value::Object(m) = stats {
            e.extend(m.clone());
        }
        let stats = Value::Object(e);
        self.emit(&stats.to_string());
        lock(&self.last_built).1 = stats;
    }

    pub fn written_exact(&self) {
        self.emit(&json!({"event": "written", "exact": true}).to_string());
    }

    /// The PDF served replaced by the same pages' exact file (written
    /// when idle over the updated one), the browsers told.
    pub fn pdf_replaced(&self, pdf: Option<Arc<[u8]>>) {
        lock(&self.pages).pdf = pdf;
        self.emit(&json!({"event": "written", "exact": true}).to_string());
    }

    /// The diagnostics the viewers have, each a JSON object.
    pub fn diagnostics_items(&self) -> Vec<Value> {
        lock(&self.diagnostics)
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// The last build's diagnostics, each a JSON object, given to the
    /// viewers (a build's own, or made after it, when the editing paused):
    /// sent only where they are not the last ones.
    pub fn set_diagnostics(&self, d: &[Value]) {
        let items = Value::from(d.to_vec());
        // (the lock let go before the event: an answer holds the events'
        // turn and then reads them)
        let fresh = {
            let mut last = lock(&self.diagnostics);
            let fresh = *last != items;
            if fresh {
                last.clone_from(&items);
            }
            fresh
        };
        if fresh {
            self.emit(&json!({"event": "diagnostics", "items": items}).to_string());
        }
    }

    /// A build is in: its PDF and pages' hashes kept, the viewers told
    /// (they draw the pages that changed). The pages (from 1) whose hashes
    /// changed, and how many there are.
    pub fn built(&self, b: &Built) -> (Vec<usize>, usize) {
        self.builds.fetch_add(1, Ordering::Relaxed);
        // (the pages streamed while it ran: the build's own from now on)
        *lock(&self.streamed) = Streamed::default();
        *lock(&self.stream_reads) = StreamReads::default();
        let mut pages = lock(&self.pages);
        let (mut changed, mut gone) = (Vec::new(), 0);
        if !b.unfinished {
            changed = b
                .hashes
                .iter()
                .enumerate()
                .filter(|&(k, h)| pages.hashes.get(k) != Some(h))
                .map(|(k, _)| k + 1)
                .collect();
            // (pages the build has no more: a change too, as one it drew again)
            gone = pages.hashes.len().saturating_sub(b.hashes.len());
            pages.pdf.clone_from(&b.pdf);
            // (a build's origins: none made, each page's when it is asked,
            // the `origins` op; never on the typing path)
            pages.origins.clone_from(&b.origins);
            pages.placed.clear();
            pages.cites.clear();
            pages.outline = None;
            pages.made = b
                .origins
                .as_ref()
                .map(|o| (0..o.pages.len()).collect())
                .unwrap_or_default();
            pages.hashes.clone_from(&b.hashes);
            if !b.hashes.is_empty() {
                pages.last.clone_from(&b.hashes);
            }
        }
        pages.history = b.history;
        pages.ms = b.ms;
        let n = pages.hashes.len();
        drop(pages);
        if let Some(d) = &b.diagnostics {
            self.set_diagnostics(d);
        }
        // (the pages' origins asked again: a page this build did not draw
        // again may have moved in its file)
        let c = b.changed.clone().unwrap_or_default();
        self.emit(&json!({"event": "origins", "pages": c.pages, "edits": c.edits}).to_string());
        {
            let mut t = lock(&self.built_times);
            t.1 += 1;
            if b.parts.get("cold") == Some(&json!(true)) {
                t.0 = Some(b.ms);
            }
        }
        // (the build's time and parts: a timing popover's, the first build's
        // too, which has no change to time from)
        let mut e = serde_json::Map::new();
        e.insert("event".into(), json!("settled"));
        e.insert("since_ms".into(), json!(b.since_ms));
        e.insert("ms".into(), json!(b.ms));
        // (how many pages it changed, drawn again or gone: a viewer says
        // "no page changed" only on a 0 here, never from when its paint came)
        e.insert("pages_changed".into(), json!(changed.len() + gone));
        e.insert("history".into(), json!(b.history));
        e.extend(b.parts.clone());
        let settled = Value::Object(e);
        // (the end of every edit asked before it)
        self.ends
            .told
            .fetch_max(self.ends.queued.load(Ordering::Relaxed), Ordering::Relaxed);
        self.emit(&settled.to_string());
        lock(&self.last_built).0 = settled;
        (changed, n)
    }
}

/// Pages `1 3 4 5` as `1, 3–5`.
pub fn ranges(ks: &[usize]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < ks.len() {
        let mut j = i;
        while j + 1 < ks.len() && ks[j + 1] == ks[j] + 1 {
            j += 1;
        }
        out.push(if i == j {
            ks[i].to_string()
        } else {
            format!("{}–{}", ks[i], ks[j])
        });
        i = j + 1;
    }
    out.join(", ")
}

fn hashes_json(hs: &[u64]) -> Value {
    hs.iter().map(|h| format!("{h:016x}")).collect()
}

impl Viewer {
    /// [`Viewer::ask`] of an edit answered `queued`: its end is told, by
    /// the build that takes it or [`Viewer::nothing_to_build`].
    fn ask_queued(&self, a: Ask) {
        self.ask_as(a, true);
    }

    fn ask(&self, a: Ask) {
        self.ask_as(a, false);
    }

    fn ask_as(&self, a: Ask, queued: bool) {
        // (the editor's cursor: the viewers' alone, shown at once, never
        // queued behind a build: the pages it streams follow it, their
        // origins made while it runs)
        if let Ask::Cursor {
            file,
            at,
            word,
            line,
            select,
        } = a
        {
            self.cursor(&file, at, word, line, select);
            return;
        }
        // (routed and queued under the queue's lock: the asks keep their
        // order, whatever thread sends them)
        let mut q = lock(&self.asks);
        let a = match lock(&self.route).as_ref() {
            Some(r) => r(a),
            None => a,
        };
        q.push(a);
        if queued {
            self.ends.queued.fetch_add(1, Ordering::Relaxed);
        }
        drop(q);
        if let Some(w) = lock(&self.wake).as_ref() {
            w();
        }
    }
}

/// Lines of a page's text as the viewer takes them (`viewer/src/text.ts`'
/// `TextLine`).
/// The pages' text lines as the viewer takes them, every place to a
/// hundredth of a point (a twelfth of a pixel at 800%): written whole, a
/// place was 17 digits, and a Grail page's frame 215 KB of them, each
/// keystroke's made, sent and parsed.
fn lines_json(lines: &[phitex_render::TextLine]) -> Value {
    let r = |x: f64| (x * 100.0).round() / 100.0;
    let all = |xs: &[f64]| xs.iter().map(|&x| r(x)).collect::<Vec<f64>>();
    Value::Array(
        lines
            .iter()
            .map(|l| json!({"x": r(l.x), "y": r(l.y), "w": r(l.w), "size": r(l.size), "text": l.text, "xs": all(&l.xs), "rs": all(&l.rs)}))
            .collect(),
    )
}

/// A number as an index or count (none if negative or not whole).
/// A request's `win`: the part of a page to draw, fractions of its width
/// and height (left, top, right, bottom); none, or not four numbers, the
/// whole page.
#[allow(clippy::cast_possible_truncation, reason = "fractions of a page")]
fn win_of(req: &Value) -> Option<[f32; 4]> {
    let w = req.get("win")?.as_array()?;
    let f = |i: usize| w.get(i)?.as_f64().map(|x| x as f32);
    if w.len() != 4 {
        return None;
    }
    Some([f(0)?, f(1)?, f(2)?, f(3)?])
}

fn index(v: &Value) -> Option<usize> {
    v.as_u64().and_then(|n| usize::try_from(n).ok())
}

impl Viewer {
    /// The reply to request `req` (`session.ts`'s `CoreRes`, with its `id`):
    /// what it asks of the watch pushed as an [`Ask`] (the host told,
    /// [`Viewer::on_ask`]), the rest answered from the state here.
    pub fn answer(&self, req: &Value) -> String {
        let s = self;
        let id = req.get("id").and_then(index).unwrap_or(0);
        let op = req.get("op").and_then(Value::as_str).unwrap_or("");
        let page = req.get("page").and_then(index);
        let text = |k: &str| req.get(k).and_then(Value::as_str).map(str::to_owned);
        // (a diff's look: markup, subtype, colours, the viewer's styles)
        let look = || {
            [
                "markup",
                "subtype",
                "add_color",
                "del_color",
                "ins_style",
                "del_style",
                "fig_style",
            ]
            .map(text)
        };
        let state = || {
            let p = lock(&s.pages);
            let d = lock(&s.diff);
            // (the pages streamed while the build runs, over the last
            // build's: a viewer that asks then is shown them, and those
            // drawn otherwise than the build's file will; the diff's own
            // while it is shown)
            let (hashes, inexact) = if d.shown {
                d.streamed.over(d.hashes.clone())
            } else {
                let st = lock(&s.streamed);
                st.over(if st.hashes.is_empty() {
                    p.hashes.clone()
                } else {
                    p.stand().to_vec()
                })
            };
            (hashes, p.history, p.ms, inexact)
        };
        let ok = |json: Value| json!({"id": id, "ok": true, "json": json});
        let fail = |e: &str| json!({"id": id, "ok": false, "error": e});
        let reply = match op {
            "open" | "status" => {
                let (hs, history, ms, inexact) = state();
                ok(json!({
                    "pages": hs.len(),
                    "hashes": hashes_json(&hs),
                    "inexact": inexact,
                    "history": history,
                    "build_ms": ms,
                    "engine": "phitex",
                    "fetches": true,
                    "missing": [],
                    // (the parts not read for want of fuel or support: none,
                    // the engine reads every part; a build running is said
                    // by the `building` event, never here, where the
                    // viewer read it as a part out of fuel)
                    "pending": 0,
                    "undefined_names": [],
                    // (a build running now: a tab that joins mid-build
                    // missed its `building` event)
                    "building": s.building.load(Ordering::Relaxed),
                    // (and the step it is at, its last progress record: a
                    // tab that joined while the build fetched said its first
                    // step until the next record, the editor's status bar
                    // "Fetching …" all the while)
                    "progress": lock(&s.progress).clone(),
                }))
            }
            "pages" => {
                let (hs, _, _, inexact) = state();
                ok(json!({"pages": hashes_json(&hs), "inexact": inexact}))
            }
            "png" => fail("the pages are drawn as strips: frame and strips"),
            "frame" => {
                #[allow(clippy::cast_possible_truncation, reason = "a scale: pixels a point")]
                let scale = req.get("scale").and_then(Value::as_f64).unwrap_or(1.0) as f32;
                match s.frame_in(page.unwrap_or(0), scale, win_of(req)) {
                    Some(f) => ok(f),
                    None => fail("no such page"),
                }
            }
            "text" => ok(json!({"pages": s.text_json()})),
            // (the last build's PDF's title, and the name its download
            // takes: the title made a file name, else the job's)
            "title" => ok(json!({"title": s.title(), "name": s.file_stem()})),
            // (the PDF's own outline, hyperref's bookmarks, exact; else the
            // `.toc`'s, made when asked by the session's owner: the viewer
            // asks again, as for `origins`)
            "outline" => {
                let items = s.outline_json();
                let shown = lock(&s.diff).shown;
                let made = lock(&s.pages).outline.clone();
                if items.as_array().is_some_and(|a| !a.is_empty()) || shown {
                    ok(json!({"items": items}))
                } else if let Some(made) = made {
                    ok(json!({"items": made}))
                } else if s.pdf().is_none() {
                    ok(json!({"items": []}))
                } else {
                    if !lock(&s.asks).contains(&Ask::Outline) {
                        s.ask(Ask::Outline);
                    }
                    ok(json!({"pending": true}))
                }
            }
            // (the transcript of the last build if it is made, else asked
            // for: the viewer asks again)
            "log" => {
                let (text, of) = lock(&s.transcript).clone();
                if of == s.builds.load(Ordering::Relaxed) {
                    ok(json!({"text": &*text}))
                } else {
                    s.ask(Ask::Transcript);
                    ok(json!({"pending": true}))
                }
            }
            "set_file" | "edit" => {
                let file = text("file").unwrap_or_default();
                let body = text("text").unwrap_or_default();
                let a = if op == "set_file" {
                    Ask::SetFile { file, text: body }
                } else {
                    Ask::Edit {
                        file,
                        start: req.get("start").and_then(index).unwrap_or(0),
                        end: req.get("end").and_then(index).unwrap_or(0),
                        text: body,
                    }
                };
                s.ask_queued(a);
                // (answered at once with the last build's pages, the edit
                // queued: its build's time and parts come with `settled`
                // when it is in, and a `settled` without them when it
                // left nothing to build; the last build's were said as this
                // keystroke's, a reopen's 7.8 s as a letter's)
                let (hs, history, _, _) = state();
                ok(json!({
                    "ok": true,
                    "queued": true,
                    "pages": hs.len(),
                    "history": history,
                    "painted_hash": null,
                }))
            }
            // (made when asked, by the session's owner: the viewer asks
            // again, as for `origins`)
            "page_of" => {
                let file = text("file").unwrap_or_default();
                let at = req.get("at").and_then(index).unwrap_or(0);
                // (the pages streamed while the build runs first: those
                // that show its node's text; none yet, the last build's,
                // or asked of the build once it is in)
                let streamed = s.streamed_page_of(&file, at, !in_turn());
                let p = lock(&s.pages);
                if let Some(ks) = streamed {
                    ok(json!({"pages": ks}))
                } else if let Some(ks) = p.placed.get(&(file.clone(), at)) {
                    ok(json!({"pages": ks}))
                } else {
                    drop(p);
                    let a = Ask::PageOf { file, at };
                    let queued = lock(&s.asks).contains(&a);
                    if !queued {
                        s.ask(a);
                    }
                    ok(json!({"pending": true}))
                }
            }
            // (the citation under a point: `{"op":"cites","page":K,"x":X,
            // "y":Y}`, made when asked, by the session's owner: the
            // viewer asks again, as for `page_of`)
            "cites" => {
                let num = |k: &str| req.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN);
                #[allow(clippy::cast_possible_truncation, reason = "a point on a page")]
                let (x, y) = ((num("x") as f32).to_bits(), (num("y") as f32).to_bits());
                let page = page.unwrap_or(usize::MAX);
                let p = lock(&s.pages);
                if let Some(v) = p.cites.get(&(page, x, y)) {
                    ok(v.clone())
                } else if page >= p.hashes.len() {
                    ok(json!({"cites": null}))
                } else {
                    drop(p);
                    let a = Ask::Cites { page, x, y };
                    let queued = lock(&s.asks).contains(&a);
                    if !queued {
                        s.ask(a);
                    }
                    ok(json!({"pending": true}))
                }
            }
            "origins" => match origins(
                s,
                page.unwrap_or(0),
                req.get("files_from").and_then(index).unwrap_or(0),
            ) {
                Ok(v) => ok(v),
                Err(e) => fail(&e),
            },
            "source" => {
                let file = text("file").unwrap_or_default();
                let at = req
                    .get("line")
                    .and_then(index)
                    .map(|l| (l, req.get("col").and_then(index).unwrap_or(1)));
                let start = req.get("start").and_then(index).unwrap_or(0);
                match s.to_source(&file, start, at) {
                    Ok(place) => ok(json!({"place": place})),
                    Err(e) => fail(e),
                }
            }
            "select" => {
                let file = text("file").unwrap_or_default();
                let start = req.get("start").and_then(index).unwrap_or(0);
                let end = req.get("end").and_then(index).unwrap_or(start);
                match s.to_select(&file, start, end.max(start)) {
                    Ok(place) => ok(json!({"place": place})),
                    Err(e) => fail(e),
                }
            }
            "diagnostics" => ok(json!({"items": lock(&s.diagnostics).clone()})),
            "painted" => {
                // (in microseconds: Ask stays Eq)
                if let Some(ms) = req.get("ms").and_then(Value::as_f64) {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    s.ask(Ask::Painted((ms.max(0.0) * 1e3) as u64));
                }
                ok(json!({}))
            }
            "rebuild" => {
                s.ask(Ask::Rebuild);
                ok(json!({}))
            }
            // (`{"op":"changed","files":[...]}`: files changed outside the
            // editor, each read again, not every file a Rebuild checks)
            "changed" => {
                let files: Vec<String> = req
                    .get("files")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f.as_str().map(str::to_owned))
                    .collect();
                let n = files.len();
                for file in files {
                    s.ask(Ask::Changed { file });
                }
                ok(json!({"queued": n}))
            }
            // (Clean rebuild: the build dropped, made again from nothing)
            "cold" => {
                s.ask(Ask::Cold);
                ok(json!({}))
            }
            "console" => {
                let c = lock(&s.console);
                ok(json!({"items": c.0.iter().collect::<Vec<_>>(), "status": c.1}))
            }
            "cache" => {
                let clear = req.get("clear").and_then(Value::as_bool).unwrap_or(false);
                match lock(&s.cache).as_ref().map(|f| f(clear)) {
                    Some(Ok(v)) => ok(v),
                    Some(Err(e)) => fail(&e),
                    None => fail("no cache here"),
                }
            }
            // (`{"op":"prefs"}`: the user's viewer preferences; with
            // `"set":{...}` those set first)
            "prefs" => {
                let set = req.get("set").and_then(Value::as_object);
                match lock(&s.prefs).as_ref().map(|f| f(set)) {
                    Some(Ok(v)) => ok(v),
                    Some(Err(e)) => fail(&e),
                    None => fail("no preferences here"),
                }
            }
            "info" if text("what").as_deref() == Some("built") => {
                let t = lock(&s.built_times);
                let last = lock(&s.last_built);
                ok(json!({"first_ms": t.0, "builds": t.1, "settled": last.0, "stats": last.1}))
            }
            "info" => {
                let what = text("what").unwrap_or_default();
                match lock(&s.info).as_ref().and_then(|f| f(&what, req)) {
                    Some(v) => ok(v),
                    None => fail(&format!("no {what:?} here")),
                }
            }
            o if o.starts_with("review_") => {
                // (the host answers on this thread, the lock let go first:
                // an answer may emit the review's event)
                let f = lock(&s.review).clone();
                match f.map(|f| f(o, req)) {
                    Some(Ok(v)) => ok(v),
                    Some(Err(e)) => fail(&e),
                    None => fail("no notes here"),
                }
            }
            "diff" => ok(lock(&s.diff).state.clone()),
            "diff_log" => {
                let skip = req.get("skip").and_then(index).unwrap_or(0);
                let limit = req.get("limit").and_then(index).unwrap_or(100);
                match lock(&s.log).as_ref().map(|f| f(skip, limit)) {
                    Some(Ok(commits)) => ok(json!({"commits": commits})),
                    Some(Err(e)) => fail(&e),
                    None => fail("no history here"),
                }
            }
            // (the files' blame, the viewer's overlay: no build, no new pages)
            "blame" => {
                let files: Vec<String> = req
                    .get("files")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|f| f.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                match lock(&s.blame).as_ref().map(|f| f(&files, req)) {
                    Some(Ok(v)) => ok(v),
                    Some(Err(e)) => fail(&e),
                    None => fail("no history here"),
                }
            }
            "diff_start" => match text("rev") {
                Some(rev) => {
                    s.ask(Ask::DiffStart {
                        rev,
                        to: text("to"),
                        look: look(),
                    });
                    ok(json!({}))
                }
                None => fail("diff_start: which version (rev)?"),
            },
            "diff_show" => {
                s.ask(Ask::DiffShow(text("which").as_deref() != Some("current")));
                ok(json!({}))
            }
            "diff_restyle" => {
                s.ask(Ask::DiffRestyle { look: look() });
                ok(json!({}))
            }
            "diff_stop" => {
                s.ask(Ask::DiffStop);
                ok(json!({}))
            }
            o if o.starts_with("diff_") => fail(&format!("no op {o:?} here")),
            "trace" | "check" => ok(json!({"ok": true, "ms": 0})),
            _ => fail(&format!("no op {op:?} here")),
        };
        reply.to_string()
    }
}

/// The line and column (from 1; the column in characters) of byte `at`
/// of `text`.
fn line_col(text: &[u8], at: usize) -> (usize, usize) {
    let at = at.min(text.len());
    let before = &text[..at];
    let line = before.split(|&c| c == b'\n').count();
    let start = before
        .iter()
        .rposition(|&c| c == b'\n')
        .map_or(0, |p| p + 1);
    let col = String::from_utf8_lossy(&before[start..]).chars().count() + 1;
    (line, col)
}

impl Viewer {
    /// A double-click's source, byte `start` of `file`, or an error's
    /// line and column `at`: shown by the host ([`Viewer::on_goto`]). The
    /// place, `FILE:LINE:COL`.
    fn to_source(
        &self,
        file: &str,
        start: usize,
        at: Option<(usize, usize)>,
    ) -> Result<String, &'static str> {
        if file.is_empty() || file.starts_with('/') || file.contains("..") {
            return Err("not a file of the project");
        }
        let Some(text) = lock(&self.read).as_ref().and_then(|r| r(file)) else {
            return Err("no such file");
        };
        let (line, col) = at.unwrap_or_else(|| line_col(&text, start));
        let place = format!("{file}:{line}:{col}");
        if let Some(g) = lock(&self.goto).as_ref() {
            g(file, line, col, &place);
        }
        Ok(place)
    }

    /// A selection on the pages, bytes `start`..`end` of `file`: given to
    /// [`Viewer::on_select`]'s host as lines and columns. The place,
    /// `FILE:LINE:COL-LINE:COL`.
    fn to_select(&self, file: &str, start: usize, end: usize) -> Result<String, &'static str> {
        if file.is_empty() || file.starts_with('/') || file.contains("..") {
            return Err("not a file of the project");
        }
        let Some(text) = lock(&self.read).as_ref().and_then(|r| r(file)) else {
            return Err("no such file");
        };
        let (a, b) = (line_col(&text, start), line_col(&text, end));
        if let Some(f) = lock(&self.select).as_ref() {
            f(file, a, b);
        }
        Ok(format!("{file}:{}:{}-{}:{}", a.0, a.1, b.0, b.1))
    }
}

/// Page `k`'s characters with their sources (the module's `origins`):
/// none where the build kept none.
fn origins(s: &Viewer, k: usize, files_from: usize) -> Result<Value, String> {
    // (the diff's pages while it is shown: their glyphs in the user's files)
    {
        let d = lock(&s.diff);
        if d.shown {
            return match &d.origins {
                Some(o) => origins_json(o, k, files_from),
                None => Err("the diff's origins are not made yet".into()),
            };
        }
    }
    // (a page streamed while the build runs, shown from its own file:
    // its origins, of the page as streamed, made when asked; not made
    // yet, or none matched: asked again, the build's own once it is in)
    if let Some(made) = s.streamed_origins(k, !in_turn()) {
        return Ok(match made {
            (files, Some(g)) => page_json(&files, &g, files_from),
            (_, None) => json!({"pending": true}),
        });
    }
    let p = lock(&s.pages);
    if p.made.contains(&k)
        && let Some(o) = &p.origins
    {
        return origins_json(o, k, files_from);
    }
    let n = p.hashes.len();
    drop(p);
    // (made when asked, by the session's owner, that page alone: the
    // viewer asks again, as for the `log` op)
    if k < n {
        let queued = lock(&s.asks).contains(&Ask::Origins(k));
        if !queued {
            s.ask(Ask::Origins(k));
        }
        return Ok(json!({"pending": true}));
    }
    Err(format!("page {k}'s origins are not made yet"))
}

/// [`origins`]'s answer from the pages' origins `o`: page `k`'s, or not
/// made yet (a page still streaming, or past the pages there are). Never
/// an empty answer for a page whose origins are to come: a viewer keeps an
/// answer by the page's hash, and an empty one would stay (the frontends'
/// follow drew nothing on two pages answered while the first build
/// streamed).
fn origins_json(o: &Origins, k: usize, files_from: usize) -> Result<Value, String> {
    let Some(Some(g)) = o.pages.get(k) else {
        return Err(format!("page {k}'s origins are not made yet"));
    };
    Ok(page_json(&o.files, g, files_from))
}

/// A page's origins `g` as the `origins` op gives them, `files` the
/// files they name (those from `files_from` on given).
fn page_json(files: &[String], g: &phitex_tex::PageOrigins, files_from: usize) -> Value {
    let files: Vec<&String> = files.iter().skip(files_from).collect();
    let words = |xs: &mut dyn Iterator<Item = u32>| {
        let mut b = Vec::new();
        for x in xs {
            b.extend_from_slice(&x.to_le_bytes());
        }
        base64(&b)
    };
    json!({
        "files": files,
        "files_from": files_from,
        "n": g.len(),
        "file": words(&mut g.file.iter().copied()),
        "start": words(&mut g.start.iter().copied()),
        "end": words(&mut g.end.iter().copied()),
        "synth": words(&mut g.synth.iter().copied()),
        "x": words(&mut g.x.iter().map(|x| x.to_bits())),
        "y": words(&mut g.y.iter().map(|y| y.to_bits())),
    })
}

/// Whether this thread answers in the broadcasts' turn
/// ([`Viewer::answer_in_turn`]): nothing long made then (the pages
/// streamed wait on that turn), only what was made before it.
fn in_turn() -> bool {
    ANSWERING.with(|a| a.borrow().is_some())
}

/// `b` in base64 (RFC 4648, padded).
pub fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for (i, sh) in [18, 12, 6, 0].into_iter().enumerate() {
            out.push(if i <= c.len() {
                char::from(A[(n >> sh & 63) as usize])
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    /// A reply made before an event is sent before it: the console's
    /// backlog answered while a build ends, its live "busy" clear made
    /// meanwhile on another thread, reaches the browser after the reply
    /// (it went first, and the replayed backlog left the tab "Building…").
    /// A tab that joins after a build is given that build's stats (and
    /// its `settled`) in `info` `built`, not nothing until the next one.
    #[test]
    fn a_tab_that_joins_late_is_given_the_last_builds_stats() {
        let v = Viewer::default();
        let built = |v: &Viewer| -> Value {
            serde_json::from_str(&v.answer(&json!({"id": 1, "op": "info", "what": "built"})))
                .unwrap()
        };
        assert_eq!(built(&v)["json"]["stats"], Value::Null);
        v.stats(&json!({"build": 3, "wall_ms": 7.0}));
        let j = built(&v);
        assert_eq!(j["json"]["stats"]["event"], "stats");
        assert_eq!(j["json"]["stats"]["build"], 3);
    }

    /// A tab that joins while a build fetches a pack (a first build's
    /// format, seconds on a slow line) is told that step with `status`: it
    /// had said its first step ("Starting phitex watch") until the next
    /// record, the editor's status bar "Fetching …" meanwhile. Between
    /// builds there is none.
    #[test]
    fn a_tab_that_joins_mid_build_is_given_the_builds_last_progress() {
        use crate::progress::{Phase, Progress};
        let v = Viewer::default();
        let status = |v: &Viewer| -> Value {
            serde_json::from_str::<Value>(&v.answer(&json!({"id": 1, "op": "status"}))).unwrap()
                ["json"]
                .clone()
        };
        assert_eq!(status(&v)["progress"], Value::Null);
        v.building(true);
        let fetch = Progress {
            phase: Phase::Fetching,
            pass: 1,
            pages: 0,
            name: Some("pdflatex.fmt".into()),
            pack: Some("pdflatex-1".into()),
            done: Some(0),
            total: Some(1),
            downloaded: false,
        };
        v.progress(&fetch);
        let s = status(&v);
        assert_eq!(s["building"], true);
        assert_eq!(s["progress"], fetch.event());
        v.building(false);
        assert_eq!(status(&v)["progress"], Value::Null);
    }

    #[test]
    fn a_reply_goes_before_the_events_made_after_it() {
        use std::sync::mpsc;
        let v = Arc::new(Viewer::default());
        let got: Arc<Mutex<Vec<String>>> = Arc::default();
        {
            let got = got.clone();
            v.on_emit(Box::new(move |t: &str| lock(&got).push(t.to_owned())));
        }
        let tell = v.console();
        tell(json!({"kind": "busy", "text": "build 1"}));
        let (answered, go) = mpsc::channel();
        let w = {
            let (v, got) = (v.clone(), got.clone());
            std::thread::spawn(move || {
                v.answer_in_turn(&json!({"id": 1, "op": "console"}), |r| {
                    answered.send(()).unwrap();
                    // (the other thread's event made now, while the reply waits to go)
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    lock(&got).push(format!("reply {r}"));
                    true
                })
            })
        };
        go.recv().unwrap();
        tell(json!({"kind": "busy", "text": ""}));
        assert!(w.join().unwrap());
        let got = lock(&got).clone();
        let reply = got.iter().position(|t| t.starts_with("reply")).unwrap();
        assert!(
            got[reply].contains("build 1") && !got[reply].contains(r#""text":"""#),
            "{got:?}"
        );
        let clear = got.iter().position(|t| t.contains(r#""text":"""#)).unwrap();
        assert!(
            reply < clear,
            "the clear made after the answer went before its reply: {got:?}"
        );
    }

    use super::*;

    /// The diff's pages streamed while its build runs: kept apart from the
    /// document's, told (`page`) only while the diff is shown, and answered
    /// by `pages` then; the document's streamed meanwhile not told while
    /// the diff is shown. Its build in, its own pages from then on; the
    /// document's shown again with what they streamed.
    #[test]
    fn a_diffs_pages_stream_while_it_is_shown() {
        let v = Viewer::default();
        let got: Arc<Mutex<Vec<Value>>> = Arc::default();
        {
            let got = got.clone();
            v.on_emit(Box::new(move |t: &str| {
                lock(&got).push(serde_json::from_str(t).unwrap());
            }));
        }
        let take = || std::mem::take(&mut *lock(&got));
        let pages = |v: &Viewer| -> Value {
            serde_json::from_str::<Value>(&v.answer(&json!({"id": 1, "op": "pages"}))).unwrap()
                ["json"]["pages"]
                .clone()
        };
        let named = |h: u64| json!(format!("{:016x}", h ^ STREAMED));
        // (begun: its changes told before it is typeset, nothing shown yet)
        v.diff_begins(json!({"label": "a → b", "changes": [{}]}), "diff".into());
        let e = take();
        assert_eq!(e.len(), 1, "{e:?}");
        assert_eq!(e[0]["event"], "diff");
        assert_eq!(e[0]["diff"]["changes"], json!([{}]));
        assert_eq!(e[0]["diff"]["shown"], false);
        // (a page of the diff streamed while the document's are shown: kept, not told)
        v.diff_stream_page(0, 7, vec![1; 10], 1, true);
        assert_eq!(take(), Vec::<Value>::new());
        assert_eq!(pages(&v), json!([]));
        // (the diff shown: its pages so far with the pages, then each one told)
        v.diff_shown(true);
        let e = take();
        assert_eq!(e.last().unwrap()["event"], "settled", "{e:?}");
        assert_eq!(pages(&v), json!([named(7)]));
        v.diff_stream_page(1, 8, vec![2; 10], 2, false);
        let e = take();
        assert_eq!(e.len(), 1, "{e:?}");
        assert_eq!(
            e[0],
            json!({"event": "page", "k": 1, "hash": named(8), "pages": 2, "exact": false})
        );
        let all: Value = serde_json::from_str(&v.answer(&json!({"id": 2, "op": "pages"}))).unwrap();
        assert_eq!(all["json"]["pages"], json!([named(7), named(8)]));
        assert_eq!(all["json"]["inexact"], json!([1]));
        // (the document's own streamed meanwhile: kept, not told, not shown)
        v.stream_page(0, 9, vec![3; 10], 1, true);
        assert_eq!(take(), Vec::<Value>::new());
        assert_eq!(pages(&v), json!([named(7), named(8)]));
        // (the diff's build in: its pages, the streamed ones dropped)
        v.diff(
            json!({"label": "a → b", "changes": [{}]}),
            None,
            vec![0x11, 0x12, 0x13],
            "diff".into(),
            None,
        );
        let e = take();
        assert_eq!(
            e.iter().map(|e| e["event"].clone()).collect::<Vec<_>>(),
            [json!("diff"), json!("settled")]
        );
        assert_eq!(
            pages(&v),
            json!(["0000000000000011", "0000000000000012", "0000000000000013"])
        );
        // (the document's again: with what it streamed)
        v.diff_shown(false);
        assert_eq!(pages(&v), json!([named(9)]));
        v.stream_page(1, 10, vec![4; 10], 2, true);
        assert_eq!(take().last().unwrap()["event"], "page");
    }

    /// A build the engine did not finish leaves the last one's pages, and
    /// one that shipped none does not make the next one's first pages all
    /// there are: a document of 15 pages was shown as one of 2, for good
    /// after a layout that never settled, until the build was in after an
    /// error with no page.
    #[test]
    fn the_last_builds_pages_stand_where_a_build_has_none_of_its_own() {
        let v = Viewer::default();
        let got: Arc<Mutex<Vec<Value>>> = Arc::default();
        {
            let got = got.clone();
            v.on_emit(Box::new(move |t: &str| {
                lock(&got).push(serde_json::from_str(t).unwrap());
            }));
        }
        let pages = |v: &Viewer| -> usize {
            serde_json::from_str::<Value>(&v.answer(&json!({"id": 1, "op": "pages"}))).unwrap()
                ["json"]["pages"]
                .as_array()
                .unwrap()
                .len()
        };
        let build = |pdf: Option<&[u8]>, hashes: Vec<u64>, unfinished: bool| Built {
            pdf: pdf.map(Arc::from),
            hashes,
            history: 2,
            ms: 0.0,
            diagnostics: None,
            since_ms: None,
            origins: None,
            changed: None,
            parts: serde_json::Map::new(),
            unfinished,
        };
        let doc: Vec<u64> = (1..=15).collect();
        v.built(&build(Some(b"15 pages"), doc.clone(), false));
        // (a pass on the way had two)
        v.stream_page(1, 0x77, vec![5; 10], 2, true);
        assert_eq!(pages(&v), 15);
        assert_eq!(v.built(&build(None, vec![1, 0x77], true)), (Vec::new(), 15));
        assert_eq!(pages(&v), 15);
        assert_eq!(v.pdf().as_deref(), Some(&b"15 pages"[..]));
        // (one that shipped none says so, and the next streams over the
        // pages still shown)
        v.built(&build(None, Vec::new(), false));
        assert_eq!(pages(&v), 0);
        v.stream_page(0, 0x78, vec![6; 10], 1, true);
        v.stream_page(1, 0x79, vec![6; 10], 2, true);
        assert_eq!(pages(&v), 15);
        lock(&got).clear();
        v.withdraw_page(1);
        assert_eq!(
            *lock(&got),
            [json!({"event": "withdrawn", "k": 1, "pages": 15})]
        );
        // (a shorter document is one, once its build is in)
        v.built(&build(Some(b"2 pages"), vec![0x78, 0x79], false));
        assert_eq!(pages(&v), 2);
    }

    #[test]
    fn a_page_streamed_after_its_build_is_in_takes_nothing_over() {
        let v = Viewer::default();
        let got: Arc<Mutex<Vec<Value>>> = Arc::default();
        {
            let got = got.clone();
            v.on_emit(Box::new(move |t: &str| {
                lock(&got).push(serde_json::from_str(t).unwrap());
            }));
        }
        let take = || std::mem::take(&mut *lock(&got));
        let pages = |v: &Viewer| -> Value {
            serde_json::from_str::<Value>(&v.answer(&json!({"id": 1, "op": "pages"}))).unwrap()
                ["json"]["pages"]
                .clone()
        };
        v.built(&Built {
            pdf: None,
            hashes: vec![0x21, 0x22],
            history: 0,
            ms: 0.0,
            diagnostics: Some(Vec::new()),
            since_ms: None,
            origins: None,
            changed: None,
            parts: serde_json::Map::new(),
            unfinished: false,
        });
        take();
        // (page 2's file, made beside the evaluation, after its build came
        // in, as the build has it: nothing told, the build's page kept)
        v.stream_page(1, 0x22, vec![5; 10], 2, true);
        assert_eq!(take(), Vec::<Value>::new());
        assert_eq!(pages(&v), json!(["0000000000000021", "0000000000000022"]));
        assert_eq!(v.streamed_hashes(), Vec::<Option<u64>>::new());
        // (a page the next build changes: streamed as before)
        v.stream_page(1, 0x23, vec![6; 10], 2, true);
        let e = take();
        assert_eq!(e.len(), 1, "{e:?}");
        assert_eq!(e[0]["event"], "page");
    }

    /// A page streamed and then withdrawn (the run that made it refuted)
    /// is the last build's page again, or no page past those: its file
    /// dropped, the viewers told the pages there are now. One never
    /// streamed, or withdrawn already, tells nothing.
    #[test]
    fn a_page_withdrawn_is_the_builds_again() {
        let v = Viewer::default();
        let got: Arc<Mutex<Vec<Value>>> = Arc::default();
        {
            let got = got.clone();
            v.on_emit(Box::new(move |t: &str| {
                lock(&got).push(serde_json::from_str(t).unwrap());
            }));
        }
        let take = || std::mem::take(&mut *lock(&got));
        let pages = |v: &Viewer| -> Value {
            serde_json::from_str::<Value>(&v.answer(&json!({"id": 1, "op": "pages"}))).unwrap()
                ["json"]["pages"]
                .clone()
        };
        v.built(&Built {
            pdf: None,
            hashes: vec![0x21, 0x22],
            history: 0,
            ms: 0.0,
            diagnostics: Some(Vec::new()),
            since_ms: None,
            origins: None,
            changed: None,
            parts: serde_json::Map::new(),
            unfinished: false,
        });
        take();
        v.stream_page(1, 0x23, vec![6; 10], 2, true);
        v.stream_page(3, 0x24, vec![7; 10], 4, true);
        assert_eq!(take().len(), 2);
        // (a page past the build's: none there again, the pages two)
        v.withdraw_page(3);
        assert_eq!(take(), [json!({"event": "withdrawn", "k": 3, "pages": 2})]);
        assert_eq!(v.streamed_hashes(), vec![None, Some(0x23 ^ STREAMED)]);
        // (one of the build's: its page again)
        v.withdraw_page(1);
        assert_eq!(take(), [json!({"event": "withdrawn", "k": 1, "pages": 2})]);
        assert_eq!(v.streamed_hashes(), Vec::<Option<u64>>::new());
        assert_eq!(pages(&v), json!(["0000000000000021", "0000000000000022"]));
        // (nothing streamed there: nothing told)
        v.withdraw_page(1);
        v.withdraw_page(7);
        assert_eq!(take(), Vec::<Value>::new());
    }

    #[test]
    fn lines_and_columns() {
        let t = "ab\nçd e\n\nlast".as_bytes();
        assert_eq!(line_col(t, 0), (1, 1));
        assert_eq!(line_col(t, 3), (2, 1));
        assert_eq!(line_col(t, 6), (2, 3));
    }

    /// A selection on the pages (the `select` op, bytes) reaches the host
    /// as lines and columns, for the editor to select; a name outside the
    /// project is refused.
    #[test]
    fn cache_op_is_the_hosts() {
        let v = Viewer::default();
        let ask = |clear: bool| -> Value {
            serde_json::from_str(&v.answer(&json!({"id": 1, "op": "cache", "clear": clear})))
                .unwrap()
        };
        assert_eq!(ask(false)["ok"], false, "no cache: refused");
        v.on_cache(Box::new(|clear| {
            Ok(json!({"bytes": if clear { 0 } else { 42 }, "freed": if clear { 42 } else { 0 }}))
        }));
        assert_eq!(ask(false)["json"]["bytes"], 42);
        assert_eq!(ask(true)["json"]["freed"], 42);
    }

    #[test]
    fn log_op_is_made_when_asked() {
        let v = Viewer::default();
        let ask = |id: u64| -> Value {
            serde_json::from_str(&v.answer(&json!({"id": id, "op": "log"}))).unwrap()
        };
        // (none made yet: asked of the session's owner, the viewer told to wait)
        assert_eq!(ask(1)["json"]["pending"], true);
        assert_eq!(v.take_asks(), vec![Ask::Transcript]);
        v.set_transcript("This is pdfTeX\nOutput written on doc.pdf (1 page, 9 bytes).\n");
        assert!(
            ask(2)["json"]["text"]
                .as_str()
                .unwrap()
                .contains("Output written")
        );
        // (a build since: the transcript is the last build's, asked again)
        v.built(&Built {
            pdf: None,
            hashes: Vec::new(),
            history: 0,
            ms: 0.0,
            diagnostics: Some(Vec::new()),
            since_ms: None,
            origins: None,
            changed: None,
            parts: serde_json::Map::new(),
            unfinished: false,
        });
        assert_eq!(ask(3)["json"]["pending"], true);
    }

    #[test]
    fn select_op() {
        let v = Viewer::default();
        v.on_read(Box::new(|f: &str| {
            (f == "a.tex").then(|| "one\ntwo three\n".as_bytes().to_vec())
        }));
        let got: Arc<Mutex<Vec<(String, (usize, usize), (usize, usize))>>> = Arc::default();
        let g = got.clone();
        v.on_select(Box::new(move |f: &str, a, b| {
            lock(&g).push((f.to_owned(), a, b));
        }));
        let r: Value = serde_json::from_str(
            &v.answer(&json!({"id": 1, "op": "select", "file": "a.tex", "start": 8, "end": 13})),
        )
        .unwrap();
        assert_eq!(r["json"]["place"], "a.tex:2:5-2:10", "{r}");
        assert_eq!(
            lock(&got).clone(),
            vec![("a.tex".to_owned(), (2, 5), (2, 10))]
        );
        let r: Value = serde_json::from_str(
            &v.answer(&json!({"id": 2, "op": "select", "file": "../x.tex", "start": 0, "end": 1})),
        )
        .unwrap();
        assert_eq!(r["ok"], false);
    }

    #[test]
    fn base64_as_rfc_4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    /// A page's origins as the viewer gets them: little-endian words in
    /// base64, the files from `files_from` on.
    #[test]
    fn origins_answer() {
        let g = phitex_tex::PageOrigins {
            file: vec![1, u32::MAX],
            start: vec![5, 0],
            end: vec![6, 0],
            synth: vec![0],
            x: vec![1.0, 2.0],
            y: vec![3.0, 4.0],
            w: vec![0.5, 0.0],
            size: vec![10.0, 0.0],
        };
        let o = Origins {
            files: vec!["a.tex".into(), "b.tex".into()],
            pages: vec![Some(Arc::new(g))],
        };
        let v = origins_json(&o, 0, 1).unwrap();
        assert_eq!(v["n"], 2);
        assert_eq!(v["files"], json!(["b.tex"]));
        assert_eq!(v["file"], base64(&[1, 0, 0, 0, 255, 255, 255, 255]));
        assert_eq!(v["start"], base64(&[5, 0, 0, 0, 0, 0, 0, 0]));
        // (a page whose origins are not made: not ready, never an empty answer)
        assert!(origins_json(&o, 3, 0).is_err());
    }

    #[test]
    fn page_ranges() {
        assert_eq!(ranges(&[1, 3, 4, 5, 7, 8]), "1, 3–5, 7–8");
        assert_eq!(ranges(&[]), "");
    }

    /// A text line's places go to the viewer to a hundredth of a point.
    #[test]
    fn text_places_to_a_hundredth() {
        let l = phitex_render::TextLine {
            x: 72.123_456_789,
            y: 100.0 / 3.0,
            w: 10.005_1,
            size: 9.962_59,
            text: "ab".into(),
            xs: vec![72.123_456_789, 77.777_777],
            rs: vec![77.777_777, 82.004_999],
        };
        let j = lines_json(&[l]);
        assert_eq!(
            j,
            json!([{"x": 72.12, "y": 33.33, "w": 10.01, "size": 9.96, "text": "ab",
                    "xs": [72.12, 77.78], "rs": [77.78, 82.0]}])
        );
    }
}
