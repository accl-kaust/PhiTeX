//! Package loads' records: what a load (`\documentclass`, `\usepackage`,
//! `\RequirePackage`, `\LoadClass` with its arguments, one document
//! node) defined and read when it last ran, kept machine-wide beside the
//! format and given to the same load in any later build as its declared
//! hint, so loads that touch disjoint fields run side by side.
//!
//! A record is keyed by the load, never by the document: the command
//! as written (its kind, options and names, blanks dropped) and every
//! file its run read, each with the hash of its text (or absent). A key
//! that no longer matches (a file changed, appeared or went) leaves the
//! load unbounded and the next run records it anew. A record is a hint:
//! a run that defines outside it refutes it (a guess the engine widens:
//! the node then may define anything, its readers re-run)
//! and the run's own sets replace the record. A load never seen gets
//! [`crate::hints::optimistic_hint`] under speculation.
//!
//! Every other document node whose text alone cannot bound what it
//! defines (its static hint answers `Any`: a main-file slice, a region
//! of a file `\input` reads) is recorded the same way, keyed by its
//! text ([`node_key`], `n:` and its hash), kept per document: a later
//! build gives it its record's hint and predicts its outputs from its
//! record's values.

use crate::exec::LockWait as _;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use phitex_defuse::{FxHashMap, FxHashSet, ValueId, Values};

use crate::val::{int_of, list_of, str_of};

/// The most threads the values of the kept runs are made on
/// ([`LoadHints::warm`]): they share the store's index, and more of them
/// gain nothing.
const WARM_THREADS: usize = 7;

/// The commands whose slice is a package load.
const LOADERS: [&str; 4] = ["documentclass", "usepackage", "RequirePackage", "LoadClass"];

/// One load's record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rec {
    /// Every file the run read, in order, with its text's hash (0:
    /// absent).
    pub files: Vec<(String, u64)>,
    /// The fields it defined.
    pub writes: Vec<String>,
    /// The fields it read from outside its run.
    pub reads: Vec<String>,
    /// Its run opened and closed no scope, and took no sibling.
    pub no_scope: bool,
    pub claim0: bool,
    /// The values it published: per field, its
    /// name, whether global, and the value as bytes
    /// ([`crate::api::tree_bytes`]); the prediction of its outputs when
    /// its key matches again.
    pub values: RecValues,
}

/// A record's published values: per field its name, whether global,
/// and the value as bytes.
pub(crate) type RecValues = Vec<(String, bool, Vec<u8>)>;

/// Records by key ([`node_key`]).
pub(crate) type Recs = FxHashMap<String, Rec>;

/// [`LoadHints::persisted`]: the records' bytes ([`serialise`]), the
/// keys asked and changed, the files' hashes, the predictions given, the
/// counts.
pub(crate) struct PkgState {
    pub recs: Vec<u8>,
    pub asked: Vec<String>,
    pub changed: Vec<String>,
    pub now: Vec<(String, u64)>,
    pub predicted: Vec<(String, RecValues)>,
    pub given: [u64; 3],
}

/// The key of a slice that is a package load: its text up to the end
/// of its arguments, blanks and comment lines dropped; `None` for any
/// other slice.
pub(crate) fn load_key(text: &str) -> Option<String> {
    // (the body's head first: a slice that does not begin with a
    // loader's name is no load, its whole text not copied; every
    // paragraph of a document asks)
    // (its first command's name, past blanks and comment lines, read
    // where it is: no copy, no look past it)
    let mut t = text;
    loop {
        t = t.trim_start();
        match t.strip_prefix('%') {
            Some(r) => t = r.find('\n').map_or("", |k| &r[k..]),
            None => break,
        }
    }
    let rest = t.strip_prefix('\\')?;
    let name_len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
    if !LOADERS.contains(&&rest[..name_len]) {
        return None;
    }
    let body = load_body(text, usize::MAX);
    let rest = body.strip_prefix('\\')?;
    let name_len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
    LOADERS.contains(&&rest[..name_len]).then_some(body)
}

/// The keys the loads of `text`'s preamble have, as far as its lines tell
/// before the text is cut: a line that begins with a loader's name, with
/// those after it up to the brace that ends its argument. A guess, to have
/// what is kept of them read meanwhile; one no load turns out to have is a
/// record asked for and not used.
pub(crate) fn likely_keys(text: &str) -> Vec<String> {
    let preamble = text.find("\\begin{document}").map_or(text, |k| &text[..k]);
    let mut out = Vec::new();
    let mut at = 0;
    while at < preamble.len() {
        let rest = &preamble[at..];
        let line = rest.find('\n').map_or(rest.len(), |k| k + 1);
        let end = if load_key(&rest[..line]).is_some() {
            // (the lines till one ends with every brace closed)
            let (mut depth, mut opened, mut end) = (0i64, false, 0);
            for l in rest.split_inclusive('\n') {
                end += l.len();
                for c in l.split('%').next().unwrap_or("").bytes() {
                    depth += i64::from(c == b'{') - i64::from(c == b'}');
                    opened |= c == b'{';
                }
                if depth <= 0 && opened {
                    break;
                }
            }
            out.extend(load_key(&rest[..end]));
            end
        } else {
            line
        };
        at += end;
    }
    out
}

/// The key of a node's record: a package load's [`load_key`], else
/// `n:` and the hash of the slice's text as its node runs it (each
/// line's blanks at its end dropped, [`crate::run::slice_args`]).
pub(crate) fn node_key(text: &str) -> String {
    load_key(text).unwrap_or_else(|| {
        let mut t = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(k) = rest.find('\n') {
            t.push_str(rest[..k].trim_end_matches([' ', '\r']));
            t.push('\n');
            rest = &rest[k + 1..];
        }
        t.push_str(rest);
        text_key(&t)
    })
}

/// A document node's key from its text as run.
fn text_key(t: &str) -> String {
    format!(
        "n:{:016x}",
        phitex_defuse::hash_bytes(0x6e6f_6465, t.as_bytes())
    )
}

/// Whether `key` is a document node's ([`node_key`]), not a load's.
pub(crate) fn is_node_key(key: &str) -> bool {
    key.starts_with("n:")
}

/// The text a node's arguments run when they are a document slice's
/// lines (`s` frames only): each segment, a line's end after one that
/// ends its line.
fn args_text(v: &Values, args: &[ValueId]) -> Option<String> {
    let mut out = String::new();
    for f in list_of(v, *args.first()?) {
        let xs = list_of(v, f);
        if xs.first().map(|&t| str_of(v, t)).as_deref() != Some("s") {
            return None;
        }
        out.push_str(&str_of(v, *xs.get(1)?));
        if xs.get(4).is_some_and(|&x| int_of(v, x) & 2 != 0) {
            out.push('\n');
        }
    }
    Some(out)
}

/// The record key of a node from its arguments: a document slice's
/// [`node_key`].
pub(crate) fn args_key(
    _reg: &crate::hints::Registry,
    v: &Values,
    args: &[ValueId],
) -> Option<String> {
    args_text(v, args).map(|t| node_key(&t))
}

/// Whether a node's run is recorded: a top-level package load
/// ([`is_load`]), or a document node (a main-file slice, kind 3; a
/// region of a file `\input` reads, kind 2) whose hint answers `Any`
/// or is its record's.
pub(crate) fn is_recorded(reg: &crate::hints::Registry, v: &Values, args: &[ValueId]) -> bool {
    if is_load(v, args) {
        return true;
    }
    if args.get(1).is_none_or(|&t| !matches!(int_of(v, t), 2 | 3)) {
        return false;
    }
    let Some(&fr) = args.first() else {
        return false;
    };
    let fs = list_of(v, fr);
    let frame = |f: ValueId| list_of(v, f).first().map(|&t| str_of(v, t));
    let slice = match fs.as_slice() {
        [] => false,
        [f] => matches!(frame(*f).as_deref(), Some("s" | "w")),
        _ => fs.iter().all(|&f| frame(f).as_deref() == Some("s")),
    };
    if !slice {
        return false;
    }
    let h = crate::hints::hint_of_args(reg, v, args);
    h.bound.is_none() || crate::hints::is_record(&h)
}

/// Whether a hint string (a node's hint argument) answers `Any`.
pub(crate) fn unbounded(hint: &str) -> bool {
    hint.starts_with("A\x1e")
}

/// [`load_key`]'s body: the text, blank and comment lines dropped before
/// it, comments and blanks dropped, up to `max` characters.
fn load_body(text: &str, max: usize) -> String {
    let mut body = String::new();
    for line in text.lines() {
        if body.len() >= max {
            break;
        }
        let t = line.trim_start();
        if body.is_empty() && (t.is_empty() || t.starts_with('%')) {
            continue;
        }
        // (a comment ends the line's text)
        let t = match t.find('%') {
            Some(i) if i == 0 || t.as_bytes()[i - 1] != b'\\' => &t[..i],
            _ => t,
        };
        let room = max.saturating_sub(body.len());
        body.extend(t.chars().filter(|c| !c.is_ascii_whitespace()).take(room));
    }
    body
}

/// Whether a node's arguments are a top-level document slice that is a
/// package load (its first frame the slice's text).
pub(crate) fn is_load(v: &Values, args: &[ValueId]) -> bool {
    if args.get(1).is_none_or(|&t| int_of(v, t) != 3) {
        return false;
    }
    let Some(&fr) = args.first() else {
        return false;
    };
    let Some(&f) = list_of(v, fr).first() else {
        return false;
    };
    let xs = list_of(v, f);
    if xs.first().map(|&t| str_of(v, t)).as_deref() != Some("s") {
        return false;
    }
    xs.get(1)
        .is_some_and(|&t| load_key(&str_of(v, t)).is_some())
}

/// Whether a name can go into a hint's encoding (its separators are
/// control characters no TeX name of a package uses).
fn encodable(n: &str) -> bool {
    !n.bytes().any(|b| (0x1d..=0x1f).contains(&b))
}

impl Rec {
    /// The hint the record gives its load (a document node's, `node`),
    /// when every name encodes.
    pub(crate) fn hint(&self, node: bool) -> Option<String> {
        (self.writes.iter().chain(&self.reads).all(|n| encodable(n))).then(|| {
            // (`PHITEX_PKG_NOREADS=1`: the definitions only, for comparison)
            let reads: &[String] = if false { &[] } else { &self.reads };
            // (`PHITEX_PKG_NOSCOPE=1`, `PHITEX_PKG_NOCLAIM=1`: the record's
            // effect, its claim left to the run, for comparison)
            crate::hints::record_hint(&self.writes, reads, self.no_scope, self.claim0, node)
        })
    }

    /// Whether the files it read are as `now` says (a text's hash, 0
    /// absent, `None` unknown: no match); a file read as units
    /// ([`UNITS`]) matches while it is found.
    pub(crate) fn matches(&self, now: impl Fn(&str) -> Option<u64>) -> bool {
        self.files.iter().all(|(n, h)| match *h {
            UNITS => now(n).is_some_and(|x| x != 0),
            h => now(n) == Some(h),
        })
    }
}

/// A record's hash of a file its run read cut (a document file `\input`
/// reads, `crate::run::Run::read_cut`): what the run read is that it is
/// cut, not the text, so any text of it matches.
pub(crate) const UNITS: u64 = u64::MAX;

/// A value's bytes past which a document node's record keeps no value
/// (the field stays in its writes: no prediction of it).
const VALUE_MAX: usize = 64 << 10;

/// The entry a recorded run contributes to `pkgrecs`: `[node, files,
/// writes, reads, flags, values, key]`, files `[name, hash]` (hash 0:
/// absent), flags 1 no scope, 2 no sibling taken, 4 the place of its text
/// in the file used (`Run::at_used`), values `name, global,
/// value` one after another, key its [`node_key`]. Names are fields'
/// own values: a load defines thousands, on its build's wait.
#[allow(clippy::too_many_arguments)]
pub(crate) fn entry(
    v: &Values,
    node: u64,
    key: &str,
    files: &[(String, u64)],
    writes: Vec<ValueId>,
    reads: Vec<ValueId>,
    flags: i64,
    values: Vec<ValueId>,
) -> ValueId {
    let fs = files
        .iter()
        .map(|(n, h)| v.list(vec![v.str(n), crate::val::int_id(v, h.cast_signed())]))
        .collect();
    v.list(vec![
        crate::val::int_id(v, node.cast_signed()),
        v.list(fs),
        v.list(writes),
        v.list(reads),
        v.int(flags),
        v.list(values),
        v.str(key),
    ])
}

/// An entry's node and key, its record not decoded.
pub(crate) fn entry_head(v: &Values, e: ValueId) -> Option<(u64, String)> {
    let xs = list_of(v, e);
    Some((
        crate::val::int_at(v, e, 0).cast_unsigned(),
        str_of(v, *xs.get(6)?),
    ))
}

/// Whether the run of entry `e` used where in its file its text is.
pub(crate) fn entry_placed(v: &Values, e: ValueId) -> bool {
    crate::val::int_at(v, e, 4) & 4 != 0
}

/// An entry decoded: its node, key and record (its values always:
/// predicting or not, a later build may predict from it; a document
/// node's past [`VALUE_MAX`] bytes left out).
pub(crate) fn decode_entry(v: &Values, e: ValueId) -> Option<(u64, String, Rec)> {
    let xs = list_of(v, e);
    let (node, key) = entry_head(v, e)?;
    let node_rec = is_node_key(&key);
    let files = list_of(v, *xs.get(1)?)
        .into_iter()
        .map(|f| {
            (
                str_of(v, list_of(v, f)[0]),
                crate::val::int_at(v, f, 1).cast_unsigned(),
            )
        })
        .collect();
    let strs = |x: ValueId| list_of(v, x).into_iter().map(|s| str_of(v, s)).collect();
    let flags = int_of(v, *xs.get(4)?);
    let values = xs
        .get(5)
        .map(|&l| {
            list_of(v, l)
                .as_chunks::<3>()
                .0
                .iter()
                .filter_map(|&[n, g, x]| {
                    let b = crate::api::tree_bytes(v, x);
                    (!node_rec || b.len() <= VALUE_MAX)
                        .then(|| (str_of(v, n), int_of(v, g) != 0, b))
                })
                .collect()
        })
        .unwrap_or_default();
    Some((
        node,
        key,
        Rec {
            files,
            writes: strs(*xs.get(2)?),
            reads: strs(*xs.get(3)?),
            no_scope: flags & 1 != 0,
            claim0: flags & 2 != 0,
            values,
        },
    ))
}

/// The records a build gives its loads and document nodes (the
/// machine-wide loads' and the document's own, merged), the files'
/// hashes as the build finds them now, and whether never-seen loads get
/// the optimistic hint.
pub(crate) struct LoadHints {
    pub recs: Mutex<Recs>,
    /// Where a load's record not in `recs` is asked, once per load key
    /// ([`crate::Options::pkgrec_source`]).
    source: Option<crate::api::PkgrecSource>,
    /// The keys asked of `source` (found or not).
    asked: Mutex<FxHashSet<String>>,
    /// The keys whose record [`Self::merge`] changed or made.
    changed: Mutex<FxHashSet<String>>,
    finder: crate::api::Finder,
    /// The hash of each file's text as found (0: absent), asked once.
    now: Mutex<FxHashMap<String, u64>>,
    pub optimistic: bool,
    /// Whether a matching load's record
    /// predicts its outputs (`PHITEX_PKG_PREDICT=1`, or
    /// [`crate::Options::pkg_predict`]).
    pub predict: bool,
    /// The predictions given this build, by load key (loads' only).
    pub predicted: Mutex<FxHashMap<String, RecValues>>,
    /// The loads' runs kept whole, applied where they hold
    /// ([`crate::pkgmemo`]).
    pub memos: crate::pkgmemo::Memos,
    /// Where they are asked ([`crate::Options::pkgmemo_source`]; none: none
    /// applied, none made).
    pub memo_source: std::sync::OnceLock<crate::api::PkgrecSource>,
    /// Loads given a record, given the optimistic hint, document nodes
    /// given a record (counts).
    pub given: [std::sync::atomic::AtomicU64; 3],
    /// The build has one thread: no reader runs before the load it reads,
    /// nothing is predicted of one with kept runs.
    pub alone: std::sync::atomic::AtomicBool,
    /// The loads whose kept runs are read ahead ([`LoadHints::read_ahead`]).
    ahead: std::sync::OnceLock<Vec<String>>,
    warming: Mutex<Option<crate::exec::Beside<()>>>,
}

impl LoadHints {
    pub(crate) fn new(
        recs: Recs,
        source: Option<crate::api::PkgrecSource>,
        finder: crate::api::Finder,
        optimistic: bool,
        predict: bool,
    ) -> LoadHints {
        LoadHints {
            recs: Mutex::new(recs),
            source,
            asked: Mutex::new(FxHashSet::default()),
            changed: Mutex::new(FxHashSet::default()),
            finder,
            now: Mutex::new(FxHashMap::default()),
            optimistic,
            predict,
            predicted: Mutex::new(FxHashMap::default()),
            memos: crate::pkgmemo::Memos::default(),
            memo_source: std::sync::OnceLock::new(),
            given: Default::default(),
            alone: std::sync::atomic::AtomicBool::new(false),
            ahead: std::sync::OnceLock::new(),
            warming: Mutex::new(None),
        }
    }

    /// The kept runs of the loads `text` seems to have ([`likely_keys`])
    /// read and decoded on a thread of their own, from where the build
    /// begins: a large class's are 17 MB, and its load would wait for them.
    pub(crate) fn read_ahead(self: &std::sync::Arc<Self>, text: &str) {
        let keys = likely_keys(text);
        if keys.is_empty() || self.memo_source.get().is_none() {
            return;
        }
        let _ = self.ahead.set(keys.clone());
        let l = self.clone();
        crate::exec::thread(move || {
            for k in &keys {
                l.memos(k);
            }
        });
    }

    /// The values the runs read ahead define made in `eng`'s store
    /// ([`crate::pkgmemo::Memo::warm`]) beside what the caller goes on
    /// with, [`LoadHints::warmed`] waiting for them: what the prediction of
    /// each load, asked for as its node is made, hands out.
    pub(crate) fn warm(
        self: &std::sync::Arc<Self>,
        eng: &std::sync::Arc<phitex_defuse::Engine>,
        threads: usize,
    ) {
        if threads < 2 || self.ahead.get().is_none() {
            return;
        }
        let (l, eng) = (self.clone(), eng.clone());
        let n = threads.min(WARM_THREADS);
        *self.warming.locked() = Some(crate::exec::thread(move || {
            for k in l.ahead.get().into_iter().flatten() {
                if let Some(m) = l.memos(k).first() {
                    m.warm(eng.values(), n);
                }
            }
        }));
    }

    /// What the records read ahead ask of the format, `base`, and their PDF
    /// commands, made beside the push ([`crate::pkgmemo::Memo::warm_reads`]).
    pub(crate) fn warm_reads(
        self: &std::sync::Arc<Self>,
        eng: &std::sync::Arc<phitex_defuse::Engine>,
        base: &crate::api::EnvBase,
        threads: usize,
    ) {
        if threads < 2 || self.ahead.get().is_none() {
            return;
        }
        let (l, eng, base) = (self.clone(), eng.clone(), base.clone());
        let n = threads.min(WARM_THREADS);
        crate::exec::thread(move || {
            for k in l.ahead.get().into_iter().flatten() {
                if let Some(m) = l.memos(k).first() {
                    m.warm_reads(eng.values(), &*base, n);
                }
            }
        });
    }

    /// The values [`LoadHints::warm`] makes are made.
    pub(crate) fn warmed(&self) {
        if let Some(t) = self.warming.locked().take() {
            let _ = t.join();
        }
    }

    /// The record under `key`: the build's, else the source's, asked
    /// the first time the key is. The ask holds `asked` (not the
    /// records' lock, which the build's other loads take): a thread
    /// asking the same key meanwhile waits for its answer rather than
    /// taking the key as recordless.
    fn rec(&self, key: &str) -> Option<Rec> {
        if let Some(r) = self.recs.locked().get(key) {
            return Some(r.clone());
        }
        // (a document node's record is the document's own, all given
        // up front: [`crate::Options::noderec`])
        let src = self.source.as_ref().filter(|_| !is_node_key(key))?;
        let mut asked = self.asked.locked();
        if let Some(r) = self.recs.locked().get(key) {
            return Some(r.clone());
        }
        if !asked.insert(key.to_owned()) {
            return None;
        }
        // (the bytes hold their key: another key's record, one whose
        // name only hashed alike, is not taken)
        let r = parse(&src(key)?).remove(key)?;
        self.recs.locked().insert(key.to_owned(), r.clone());
        drop(asked);
        Some(r)
    }

    /// The runs kept of load `key` ([`crate::pkgmemo`]).
    pub(crate) fn memos(&self, key: &str) -> Vec<std::sync::Arc<crate::pkgmemo::Memo>> {
        self.memos.of(key, self.memo_source.get())
    }

    /// `fresh`, a run of load `key`, as the bytes to keep with those kept.
    pub(crate) fn memo_joined(&self, key: &str, fresh: &[u8]) -> Vec<u8> {
        let old = self.memo_source.get().and_then(|s| s(key));
        crate::pkgmemo::joined(fresh, old.as_deref())
    }

    /// The record under `key` when it matches the files as they are now.
    fn matching(&self, v: &Values, key: &str) -> Option<Rec> {
        let r = self.rec(key)?;
        r.matches(|n| Some(self.hash_now(v, n))).then_some(r)
    }

    /// The predicted publications of the node `text` (the hook's
    /// answer): the values its record says it defines, when predicting
    /// and its key matches; each field's name, whether global, and value.
    pub(crate) fn prediction(
        &self,
        v: &Values,
        text: &str,
    ) -> Option<Vec<(String, bool, ValueId)>> {
        self.prediction_of(v, &node_key(text))
    }

    /// [`Self::prediction`] of the record under `key` ([`node_key`]).
    pub(crate) fn prediction_of(
        &self,
        v: &Values,
        key: &str,
    ) -> Option<Vec<(String, bool, ValueId)>> {
        if !self.predict {
            return None;
        }
        let r = self.matching(v, key)?;
        r.values
            .iter()
            .map(|(n, g, b)| Some((n.clone(), *g, crate::api::tree_from_bytes(v, b)?)))
            .collect()
    }

    /// The hash of file `name`'s text as the build's finder gives it
    /// now: its text value's content digest (as a run's `fread` records
    /// it, [`crate::val::digest`]), 0 when absent.
    fn hash_now(&self, v: &Values, name: &str) -> u64 {
        if let Some(&h) = self.now.locked().get(name) {
            return h;
        }
        let h = (self.finder)(name).map_or(0, |(_, bytes)| {
            let text: String = bytes.iter().map(|&b| char::from(b)).collect();
            crate::val::digest(v, v.str(&text))
        });
        self.now.locked().insert(name.to_owned(), h);
        h
    }

    /// File `name` changed: asked again next time.
    pub(crate) fn forget(&self, name: &str) {
        self.now.locked().remove(name);
    }

    /// Whether any record asked for so far lists file `name` by its text
    /// ([`Loads::reads_file`] of some node's): none, and no node's text
    /// need be keyed to ask. A document node's records are all given up
    /// front ([`crate::Options::noderec`]), and a load's is asked when
    /// its node is made (its hint, [`Loads::hint_for`]).
    pub(crate) fn node_reads_file(&self, name: &str) -> bool {
        self.recs
            .locked()
            .values()
            .any(|r| r.files.iter().any(|(n, h)| n == name && *h != UNITS))
    }

    /// Whether the record of the node `text` lists file `name` by its
    /// text (one it read cut, [`UNITS`], matches any text of it).
    pub(crate) fn reads_file(&self, text: &str, name: &str) -> bool {
        self.rec(&node_key(text))
            .is_some_and(|r| r.files.iter().any(|(n, h)| n == name && *h != UNITS))
    }

    /// The hint for the slice `text` (a package load, or a document node
    /// whose own hint answers `Any`: the caller asks for those only),
    /// keyed by [`node_key`]: its record's when the key matches, else
    /// for a load the optimistic one (when on); `None`: the text's own
    /// hint.
    pub(crate) fn hint_for(&self, v: &Values, text: &str) -> Option<String> {
        let k = node_key(text);
        let node = is_node_key(&k);
        // (a load whose runs are kept needs no record: it is most likely
        // applied from one, and predicted from it; its runs read here,
        // where the nodes' arguments are made on the pool, not on the chain
        // of the loads. Its record's files were each read and hashed, its
        // values decoded, to no use: 0.25 s of acmart's 0.8 s preamble)
        if !node && !self.memos(&k).is_empty() {
            self.given[1].fetch_add(1, Ordering::Relaxed);
            return self.optimistic.then(crate::hints::optimistic_hint);
        }
        let rec = self.rec(&k);
        if crate::exec::obs_flag!("PHITEX_PKG_TRACE") {
            match &rec {
                None => eprintln!("pkgrec: {k}: no record"),
                Some(r) => {
                    let bad: Vec<String> = r
                        .files
                        .iter()
                        .filter(|(n, h)| self.hash_now(v, n) != *h)
                        .map(|(n, h)| {
                            format!("{n} (recorded {h:x}, now {:x})", self.hash_now(v, n))
                        })
                        .collect();
                    eprintln!(
                        "pkgrec: {k}: record of {} files, {} writes, {} reads; differing {bad:?}",
                        r.files.len(),
                        r.writes.len(),
                        r.reads.len()
                    );
                }
            }
        }
        if let Some(r) = rec
            && r.matches(|n| Some(self.hash_now(v, n)))
            && let Some(h) = r.hint(node)
        {
            if node {
                self.given[2].fetch_add(1, Ordering::Relaxed);
                return Some(h);
            }
            self.given[0].fetch_add(1, Ordering::Relaxed);
            if self.predict {
                self.predicted.locked().insert(k, r.values);
            }
            return Some(h);
        }
        if self.optimistic && !node {
            self.given[1].fetch_add(1, Ordering::Relaxed);
            return Some(crate::hints::optimistic_hint());
        }
        None
    }

    /// The records with `fresh` (load key, record) replacing theirs;
    /// those that differ noted as changed ([`Self::changed`]).
    /// (the persisted graph, `crate::api::Build::save`) What the build
    /// learnt of the loads: every record, the keys asked of the source and
    /// those merged, the files' hashes asked, the predictions given and
    /// the counts.
    pub(crate) fn persisted(&self) -> PkgState {
        let sorted = |s: &FxHashSet<String>| {
            let mut v: Vec<String> = s.iter().cloned().collect();
            v.sort();
            v
        };
        let mut now: Vec<(String, u64)> = self
            .now
            .locked()
            .iter()
            .map(|(k, &h)| (k.clone(), h))
            .collect();
        now.sort();
        let mut predicted: Vec<(String, RecValues)> = self
            .predicted
            .locked()
            .iter()
            .map(|(k, r)| (k.clone(), r.clone()))
            .collect();
        predicted.sort_by(|a, b| a.0.cmp(&b.0));
        PkgState {
            recs: serialise(&self.recs.locked()),
            asked: sorted(&self.asked.locked()),
            changed: sorted(&self.changed.locked()),
            now,
            predicted,
            given: std::array::from_fn(|i| self.given[i].load(Ordering::Relaxed)),
        }
    }

    /// (the persisted graph, `crate::api::Build::load`) [`Self::persisted`]'s
    /// state put back.
    pub(crate) fn restore(&self, s: PkgState) {
        *self.recs.locked() = parse(&s.recs);
        *self.asked.locked() = s.asked.into_iter().collect();
        *self.changed.locked() = s.changed.into_iter().collect();
        *self.now.locked() = s.now.into_iter().collect();
        *self.predicted.locked() = s.predicted.into_iter().collect();
        for (g, x) in self.given.iter().zip(s.given) {
            g.store(x, Ordering::Relaxed);
        }
    }

    pub(crate) fn merge(&self, fresh: Vec<(String, Rec)>) {
        for (k, x) in fresh {
            // (the kept record asked first: one equal to it is not new)
            let _ = self.rec(&k);
            let mut r = self.recs.locked();
            if r.get(&k) != Some(&x) {
                r.insert(k.clone(), x);
                drop(r);
                self.changed.locked().insert(k);
            }
        }
    }

    /// The records [`Self::merge`] changed since this was last asked whose
    /// key `keep` keeps, each by its key as the bytes of it alone
    /// ([`serialise`]). (Taken: given again at every asking, an edit in
    /// which one small load ran wrote out and hashed the class's record
    /// too, 40 ms of a 65 ms edit.)
    pub(crate) fn changed(&self, keep: impl Fn(&str) -> bool) -> Vec<(String, Vec<u8>)> {
        let mut keys: Vec<String> = Vec::new();
        self.changed.locked().retain(|k| {
            let take = keep(k);
            if take {
                keys.push(k.clone());
            }
            !take
        });
        keys.sort();
        let r = self.recs.locked();
        keys.into_iter()
            .filter_map(|k| {
                let one: Recs = std::iter::once((k.clone(), r.get(&k)?.clone())).collect();
                Some((k, serialise(&one)))
            })
            .collect()
    }

    /// The records whose key `keep` keeps, as bytes.
    pub(crate) fn bytes_where(&self, keep: impl Fn(&str) -> bool) -> Vec<u8> {
        let r = self.recs.locked();
        let kept: Recs = r
            .iter()
            .filter(|(k, _)| keep(k))
            .map(|(k, x)| (k.clone(), x.clone()))
            .collect();
        serialise(&kept)
    }
}

/// The records in `bytes` ([`crate::Build::export_pkgrec`]), for
/// inspection: per load key, the fields it defined and read.
#[doc(hidden)]
#[must_use]
pub fn summary(bytes: &[u8]) -> Vec<(String, Vec<String>, Vec<String>)> {
    let mut out: Vec<_> = parse(bytes)
        .into_iter()
        .map(|(k, r)| (k, r.writes, r.reads))
        .collect();
    out.sort();
    out
}

// ---------------------------------------------------------------------
// Bytes: a magic, then per record its key, files, writes, reads, flags;
// strings and counts length-prefixed (u32 little-endian).

const MAGIC: &[u8; 8] = b"phipkr02";

fn put(o: &mut Vec<u8>, b: &[u8]) {
    o.extend_from_slice(&u32::try_from(b.len()).unwrap_or(0).to_le_bytes());
    o.extend_from_slice(b);
}

fn put_n(o: &mut Vec<u8>, n: usize) {
    o.extend_from_slice(&u32::try_from(n).unwrap_or(0).to_le_bytes());
}

/// The records as bytes, in key order (equal records, equal bytes).
pub(crate) fn serialise(recs: &Recs) -> Vec<u8> {
    let mut keys: Vec<&String> = recs.keys().collect();
    keys.sort();
    let mut o = MAGIC.to_vec();
    put_n(&mut o, keys.len());
    for k in keys {
        let r = &recs[k];
        put(&mut o, k.as_bytes());
        put_n(&mut o, r.files.len());
        for (n, h) in &r.files {
            put(&mut o, n.as_bytes());
            o.extend_from_slice(&h.to_le_bytes());
        }
        for xs in [&r.writes, &r.reads] {
            put_n(&mut o, xs.len());
            for x in xs {
                put(&mut o, x.as_bytes());
            }
        }
        o.push(u8::from(r.no_scope) | (u8::from(r.claim0) << 1));
        put_n(&mut o, r.values.len());
        for (n, g, b) in &r.values {
            put(&mut o, n.as_bytes());
            o.push(u8::from(*g));
            put(&mut o, b);
        }
    }
    o
}

struct Rd<'a>(&'a [u8]);

impl Rd<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (a, b) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = b;
        Some(a)
    }
    fn n(&mut self) -> Option<usize> {
        let b = self.take(4)?;
        usize::try_from(u32::from_le_bytes(b.try_into().ok()?)).ok()
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn string(&mut self) -> Option<String> {
        let n = self.n()?;
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
    fn strings(&mut self) -> Option<Vec<String>> {
        let n = self.n()?;
        (0..n).map(|_| self.string()).collect()
    }
}

/// Records from bytes ([`serialise`]); none from anything else.
pub(crate) fn parse(b: &[u8]) -> Recs {
    fn go(b: &[u8]) -> Option<Recs> {
        let mut r = Rd(b.strip_prefix(MAGIC.as_slice())?);
        let n = r.n()?;
        let mut out = Recs::default();
        for _ in 0..n {
            let k = r.string()?;
            let nf = r.n()?;
            let mut files = Vec::with_capacity(nf);
            for _ in 0..nf {
                let name = r.string()?;
                files.push((name, r.u64()?));
            }
            let writes = r.strings()?;
            let reads = r.strings()?;
            let fl = r.take(1)?[0];
            let nv = r.n()?;
            let mut values = Vec::with_capacity(nv.min(1 << 16));
            for _ in 0..nv {
                let name = r.string()?;
                let g = r.take(1)?[0] != 0;
                let n = r.n()?;
                values.push((name, g, r.take(n)?.to_vec()));
            }
            out.insert(
                k,
                Rec {
                    files,
                    writes,
                    reads,
                    no_scope: fl & 1 != 0,
                    claim0: fl & 2 != 0,
                    values,
                },
            );
        }
        Some(out)
    }
    go(b).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The loads' keys told from the text before it is cut are those of its
    /// slices, options over several lines and comments included; none after
    /// the preamble.
    #[test]
    fn keys_told_before_the_cut() {
        let t = "% a paper\n\\documentclass[a,% one\n  b]{c}\n\n\\def\\x{\\usepackage{no}}\n  \\usepackage{d,\n  e}\n% \\usepackage{f}\n\\usepackage\n  [g]{h} \n\\usepackage{i}\n\\begin{document}\n\\usepackage{j}\n";
        let want = [
            "\\documentclass[a,b]{c}",
            "\\usepackage{d,e}",
            "\\usepackage[g]{h}",
            "\\usepackage{i}",
        ];
        assert_eq!(super::likely_keys(t), want);
        assert_eq!(
            super::load_key("\\usepackage{d,\n  e}\n").as_deref(),
            Some(want[1])
        );
        assert!(super::likely_keys("\\usepackage").len() <= 1);
        assert_eq!(super::likely_keys(""), Vec::<String>::new());
    }

    #[test]
    fn keys_of_loads_only() {
        assert_eq!(
            load_key("\\usepackage[utf8] {inputenc}\n\n").as_deref(),
            Some("\\usepackage[utf8]{inputenc}")
        );
        assert_eq!(
            load_key("% c\n\\documentclass{article}% x\n").as_deref(),
            Some("\\documentclass{article}")
        );
        assert_eq!(load_key("\\input foo\n"), None);
        assert_eq!(load_key("\\usepackageX{a}"), None);
        assert_eq!(load_key("Some text.\n"), None);
    }

    #[test]
    fn bytes_round_trip() {
        let mut recs = Recs::default();
        recs.insert(
            "\\usepackage{a}".to_owned(),
            Rec {
                files: vec![("a.sty".to_owned(), 7), ("a.cfg".to_owned(), 0)],
                writes: vec!["cs:a".to_owned()],
                reads: vec!["cs:b".to_owned(), "cat:64".to_owned()],
                no_scope: true,
                claim0: false,
                values: vec![("cs:a".to_owned(), true, vec![1, 2, 3])],
            },
        );
        assert_eq!(parse(&serialise(&recs)), recs);
        assert!(parse(b"junk").is_empty());
    }
}
