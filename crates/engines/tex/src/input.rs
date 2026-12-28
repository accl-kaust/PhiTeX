//! The input stack of one run (§300–§325) over flat arrays: every token
//! list a run reads lives in one arena, a level is four words, and the
//! fast path of `get_next` is one bounds test and one load.
//!
//! The stack has the expansion levels on top (token lists, the lines of
//! files `\input` inline, and the rest of such a file, as TeX's
//! `input_stack`) and, below them, the node's own text: its segments and
//! the siblings it claims, read in order ([`Input::text`]). A token list
//! read to its end is popped before another is pushed (§325, "conserve
//! stack space"), so the stack stays flat under tail recursion and a
//! level at the top always has a token left or is a line or a file.

use crate::val::Tok;

/// A range of the arena: the tokens `arena[start..end]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct Range {
    pub start: u32,
    pub end: u32,
}

impl Range {
    #[inline]
    pub(crate) fn is_empty(self) -> bool {
        self.end == self.start
    }
}

/// The run's token arena: a bump allocator of token lists. A list is a
/// [`Range`]; nothing is freed until the run ends, except the scratch
/// region a macro call matches its arguments into ([`Arena::scratch`]).
#[derive(Default)]
pub(crate) struct Arena {
    toks: Vec<Tok>,
    /// The scratch region (spec-final §2.3): a macro call's arguments,
    /// one after another, and each argument's bounds in it; emptied to
    /// the call's start when the call is done ([`Arena::scratch_end`]).
    scratch: Vec<Tok>,
    sbounds: Vec<(u32, u32)>,
    /// The macro bodies copied in (§390: read in place), by their shared
    /// list: a range is only good in the arena that holds it, so the
    /// cache lives and dies with it.
    bodies: phitex_defuse::FxHashMap<usize, (std::rc::Rc<[Tok]>, Range)>,
}

thread_local! {
    /// The token vectors of the thread's arenas dropped (a run's, or
    /// the one a compaction leaves), emptied: the next arena takes one
    /// as large as it asks for instead of growing a new one again.
    static ARENAS: std::cell::RefCell<Vec<Vec<Tok>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A new arena identity ([`Input::arena_id`]): unique in the process.
fn next_arena_id() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The largest token vector [`ARENAS`] keeps (64 MB).
const ARENA_KEEP: usize = 1 << 24;

impl Drop for Arena {
    fn drop(&mut self) {
        let mut t = std::mem::take(&mut self.toks);
        if t.capacity() > 0 && t.capacity() <= ARENA_KEEP {
            t.clear();
            ARENAS.with(|p| {
                let mut p = p.borrow_mut();
                if p.len() < 2 {
                    p.push(t);
                }
            });
        }
    }
}

impl Arena {
    pub(crate) fn with_capacity(n: usize) -> Arena {
        let toks = ARENAS
            .with(|p| {
                let mut p = p.borrow_mut();
                let i = p.iter().position(|t| t.capacity() >= n)?;
                Some(p.swap_remove(i))
            })
            .unwrap_or_else(|| Vec::with_capacity(n));
        Arena {
            toks,
            scratch: Vec::with_capacity(256),
            sbounds: Vec::with_capacity(16),
            bodies: phitex_defuse::FxHashMap::default(),
        }
    }

    /// Tokens allocated so far.
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.toks.len()
    }

    /// The range of a macro body: copied in on its first call, found by
    /// its shared list after. Short bodies are copied every time (cheaper
    /// than the lookup).
    pub(crate) fn body(&mut self, body: &std::rc::Rc<[Tok]>) -> Range {
        if body.len() <= 8 {
            return self.alloc(body);
        }
        let key = std::rc::Rc::as_ptr(body).cast::<Tok>() as usize;
        if let Some((_, r)) = self.bodies.get(&key) {
            return *r;
        }
        let r = self.alloc(body);
        self.bodies.insert(key, (body.clone(), r));
        r
    }

    #[inline]
    pub(crate) fn get(&self, r: Range) -> &[Tok] {
        &self.toks[r.start as usize..r.end as usize]
    }

    #[inline]
    pub(crate) fn at(&self, i: u32) -> Tok {
        self.toks[i as usize]
    }

    #[inline]
    pub(crate) fn set(&mut self, i: u32, t: Tok) {
        self.toks[i as usize] = t;
    }

    /// The end of what is allocated: the start of the next list.
    #[inline]
    pub(crate) fn mark(&self) -> u32 {
        u32::try_from(self.toks.len()).unwrap_or(u32::MAX)
    }

    /// Copies `xs` in as one list.
    pub(crate) fn alloc(&mut self, xs: &[Tok]) -> Range {
        let start = self.mark();
        push_short(&mut self.toks, xs);
        Range {
            start,
            end: self.mark(),
        }
    }
}

/// Appends `xs` to `to`: a single token pushed, more copied.
#[inline]
fn push_short(to: &mut Vec<Tok>, xs: &[Tok]) {
    match xs {
        [] => {}
        [t] => to.push(*t),
        _ => to.extend_from_slice(xs),
    }
}

/// Where a macro call's part of the arena's scratch region begins
/// ([`Arena::scratch_begin`]): its tokens and its arguments' bounds.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Scratch {
    toks: u32,
    bounds: u32,
}

impl Arena {
    /// A macro call's scratch begins here.
    #[inline]
    pub(crate) fn scratch_begin(&self) -> Scratch {
        Scratch {
            toks: u32::try_from(self.scratch.len()).unwrap_or(u32::MAX),
            bounds: u32::try_from(self.sbounds.len()).unwrap_or(u32::MAX),
        }
    }

    /// The tokens matched so far since `b`.
    #[inline]
    pub(crate) fn scratch_len(&self, b: Scratch) -> usize {
        self.scratch.len() - b.toks as usize
    }

    #[inline]
    pub(crate) fn scratch_push(&mut self, t: Tok) {
        self.scratch.push(t);
    }

    /// The `i`-th token matched since `b`.
    #[inline]
    pub(crate) fn scratch_at(&self, b: Scratch, i: usize) -> Tok {
        self.scratch[b.toks as usize + i]
    }

    /// The next argument: tokens `lo..hi` since the call's start.
    #[inline]
    pub(crate) fn scratch_bound(&mut self, lo: usize, hi: usize) {
        self.sbounds.push((
            u32::try_from(lo).unwrap_or(u32::MAX),
            u32::try_from(hi).unwrap_or(u32::MAX),
        ));
    }

    /// §400: `body` with the call's arguments (since `b`) put in for its
    /// parameters, by its segments, written as one list. Before it, the
    /// arguments' lengths, a token each (what the context needs to show
    /// the call as TeX's levels, `crate::context`; [`Level::nargs`]).
    pub(crate) fn expand_body(
        &mut self,
        body: &[Tok],
        segs: &[crate::val::Seg],
        b: Scratch,
    ) -> (Range, u8) {
        let (t0, b0) = (b.toks as usize, b.bounds as usize);
        for &(lo, hi) in &self.sbounds[b0..] {
            self.toks.push(Tok::from_raw(hi - lo));
        }
        let nargs = u8::try_from(self.sbounds.len() - b0).unwrap_or(u8::MAX);
        let start = self.mark();
        // (the room made once for all the pieces)
        let arg = |sb: &[(u32, u32)], p: u8| {
            if p == 0 {
                return None;
            }
            sb.get(b0 + usize::from(p) - 1)
                .map(|&(lo, hi)| t0 + lo as usize..t0 + hi as usize)
        };
        let n: usize = segs
            .iter()
            .map(|s| (s.hi - s.lo) as usize + arg(&self.sbounds, s.param).map_or(0, |r| r.len()))
            .sum();
        self.toks.reserve(n);
        for s in segs {
            push_short(&mut self.toks, &body[s.lo as usize..s.hi as usize]);
            if let Some(r) = arg(&self.sbounds, s.param) {
                push_short(&mut self.toks, &self.scratch[r]);
            }
        }
        (
            Range {
                start,
                end: self.mark(),
            },
            nargs,
        )
    }

    /// Argument `i` (0-based) of the call begun at `b`, as matched.
    pub(crate) fn scratch_arg(&self, b: Scratch, i: usize) -> Option<&[Tok]> {
        let &(lo, hi) = self.sbounds.get(b.bounds as usize + i)?;
        let t0 = b.toks as usize;
        self.scratch.get(t0 + lo as usize..t0 + hi as usize)
    }

    /// The call begun at `b` is done: its scratch goes.
    #[inline]
    pub(crate) fn scratch_end(&mut self, b: Scratch) {
        self.scratch.truncate(b.toks as usize);
        self.sbounds.truncate(b.bounds as usize);
    }
}

/// The kinds of a level (§307's `token_type`s, and a line or a file).
pub(crate) mod kind {
    /// A token list: `a` is the position, `b` the end (arena indices),
    /// `c` the start (kept for a rewind, §325 `backed_up` and the
    /// macro's name for diagnostics are the run's).
    pub const TOKS: u8 = 0;
    /// The line of a file being scanned: `a` is its index in
    /// [`super::Input::lines`].
    pub const LINE: u8 = 1;
    /// The rest of a file `\input` inline: `a` is its index in
    /// [`super::Input::files`].
    pub const FILE: u8 = 2;
}

/// One level of the input stack: four words, copied freely.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Level {
    pub kind: u8,
    /// For a token list, §307's token type (what pushed it): a parameter,
    /// a template, backed-up tokens, inserted tokens, a macro, an
    /// `\output` or `\every…` or mark or `\write` text. Diagnostics only.
    pub ty: u8,
    /// For a macro's level ([`ty::MACRO`]), the number of its parameters:
    /// the lengths of the arguments it was called with are the `nargs`
    /// tokens before `c` ([`Arena::expand_body`]). Diagnostics only
    /// (`crate::context`).
    pub nargs: u8,
    pub a: u32,
    pub b: u32,
    pub c: u32,
    /// For a macro's level, the name it was called by (the token's raw
    /// bits; 0 for none: a level the context does not show as a macro's).
    /// Diagnostics only (`crate::context`): TeX's `name` of §302.
    pub name: u32,
    /// The macro that read a job-written file back ([`crate::run::Run::read_back_at`]):
    /// while this level is on the stack, the run's definitions keep their
    /// value at the read-back (a checkpoint's input carries it).
    pub rb: bool,
    /// A token list's number among the lists the input pushed, from 1
    /// (0: none): which expansion a group opened in, so its close can
    /// tell whether that expansion still goes on ([`Input::toks_open`]).
    pub serial: u32,
}

impl Level {
    #[inline]
    pub(crate) fn toks(r: Range, ty: u8) -> Level {
        Level {
            kind: kind::TOKS,
            ty,
            a: r.start,
            b: r.end,
            c: r.start,
            nargs: 0,
            name: 0,
            rb: false,
            serial: 0,
        }
    }

    #[inline]
    pub(crate) fn line(i: usize) -> Level {
        Level {
            kind: kind::LINE,
            ty: 0,
            a: u32::try_from(i).unwrap_or(u32::MAX),
            b: 0,
            c: 0,
            nargs: 0,
            name: 0,
            rb: false,
            serial: 0,
        }
    }

    #[inline]
    pub(crate) fn file(i: usize) -> Level {
        Level {
            kind: kind::FILE,
            ty: 0,
            a: u32::try_from(i).unwrap_or(u32::MAX),
            b: 0,
            c: 0,
            nargs: 0,
            name: 0,
            rb: false,
            serial: 0,
        }
    }

    /// How many tokens before `c` hold the arguments' lengths
    /// ([`Level::nargs`]).
    #[inline]
    pub(crate) fn lens_len(self) -> u32 {
        if self.nargs == REST_ONLY {
            0
        } else {
            u32::from(self.nargs)
        }
    }

    /// The tokens left of a token-list level.
    #[inline]
    pub(crate) fn rest(self) -> Range {
        Range {
            start: self.a,
            end: self.b,
        }
    }
}

/// §307 token types, for diagnostics and §325's rules (the ones in use).
pub(crate) mod ty {
    pub const BACKED_UP: u8 = 3;
    /// XeTeX's `backed_up_char`: a character put back before the
    /// `\XeTeXinterchartoks` inserted ahead of it.
    pub const BACKED_UP_CHAR: u8 = 4;
    /// XeTeX's `inter_char_text`.
    pub const INTER_CHAR: u8 = 18;
    pub const MACRO: u8 = 5;
    /// §307's `inserted`: what §339 inserts to end a runaway list
    /// (`ins_list`), shown as "<inserted text>" (`crate::context`).
    pub const INSERTED: u8 = 19;
    /// A list no diagnostic names (`\the`, `\csname`, conversions).
    pub const OTHER: u8 = 17;
}

/// A line of a file or of the node's text (§300's `buffer`, `loc`,
/// `limit`, `state`): the characters, with `\endlinechar` appended once
/// its end is reached.
#[derive(Clone, Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Line {
    pub buf: Vec<u32>,
    pub loc: usize,
    /// 0 `mid_line`, 1 `skip_blanks`, 2 `new_line` (§303).
    pub state: u8,
    /// -2 until the segment is reached (`\endlinechar` not yet applied),
    /// -3 reached, the end not yet; -1 the rest of the line was
    /// discarded; else the `\endlinechar` appended (or none, >= 256).
    pub endch: i64,
    /// Whether the segment begins a line (it is counted) and whether it
    /// ends one (`\endlinechar` goes after it).
    pub starts: bool,
    pub ends: bool,
    /// Where `buf[0]` is in a file: the file's name (a string value),
    /// byte position, and the written file's unit it is in (`wunit:`
    /// field's name, its position then from the unit's start), else
    /// `UNIT`; for diagnostics.
    pub origin: Option<(phitex_defuse::ValueId, usize, phitex_defuse::ValueId)>,
    /// Its line number in its file (`line`, §304), where the node knows
    /// it: a line of a file read here (its text at hand) or a pseudo
    /// file's; 0 for a document's piece, whose number is the lines of
    /// its file before the node ([`crate::run::Run::input_line_no`]).
    pub lineno: u32,
    /// For a document's piece: the node whose text the line is of and the
    /// lines that text begins up to it, this one with them (a line it
    /// continues counted by the text before): its number is the lines of
    /// its file before that node's text, which the client gives
    /// ([`crate::run::dline_field`]), and these
    /// ([`crate::run::Run::input_line_no`]); `None` where no node's
    /// text holds it as the client cut it.
    pub owner: Option<(u64, u32)>,
    /// Text read under the catcodes in force when it is read, which no
    /// analysis of a file saw: a pseudo file's lines (pdfTeX §1766) and
    /// a `\read` line (§483).
    pub rescanned: bool,
    /// XeTeX: `buf` is characters already (the line was read, its bytes
    /// decoded in its file's mode), not a file's bytes.
    pub chars: bool,
    /// The frame value the line was decoded from (`run::decode_seg`): a
    /// continuation's rest names it again where the line is still what
    /// it decoded to (`pages::piece::line_frame`), not a copy of its
    /// text. Not part of the line's meaning.
    pub src: Option<phitex_defuse::ValueId>,
    /// A line of a format's text read from its chunks ([`Seg::Chunk`]):
    /// the chunk's name and the line's place in it. A continuation names
    /// the text from it on by these, not by the text
    /// (docs/spec-ini-chunks.md §2.2). Not part of the line's meaning.
    pub chunk: Option<(u64, u32)>,
}

pub(crate) const MID_LINE: u8 = 0;
pub(crate) const SKIP_BLANKS: u8 = 1;
pub(crate) const NEW_LINE: u8 = 2;

impl Line {
    /// Whether characters are left, or the line's end is still to come.
    #[inline]
    pub(crate) fn has_more(&self) -> bool {
        self.loc < self.buf.len() || (self.ends && self.endch < -1)
    }

    /// A line from `text` (one line of a file, as web2c's `input_line`
    /// reads it: its trailing spaces and line ends removed, tabs kept),
    /// its `\endlinechar` applied.
    pub(crate) fn of_str(line: &str, endlinechar: i64, rescanned: bool) -> Line {
        let bytes = line.as_bytes();
        let mut end = bytes.len();
        while end > 0 && matches!(bytes[end - 1], b' ' | b'\n' | b'\r') {
            end -= 1;
        }
        let mut buf: Vec<u32> = line[..end].chars().map(u32::from).collect();
        if (0..256).contains(&endlinechar) {
            buf.push(u32::try_from(endlinechar).unwrap_or(13));
        }
        Line {
            buf,
            loc: 0,
            state: NEW_LINE,
            endch: endlinechar,
            starts: true,
            ends: true,
            origin: None,
            lineno: 0,
            owner: None,
            src: None,
            chunk: None,
            rescanned,
            chars: false,
        }
    }
}

/// A segment of the node's own text, or a sibling's, not yet reached
/// (decoded from the node's arguments when it is reached).
#[derive(Clone, Debug)]
pub(crate) enum Seg {
    Line(Line),
    Toks(Vec<Tok>, Lv),
    File(crate::run::FileRest),
    /// A format's text from line `.1` of the chunk named `.0` on, through
    /// the chunks after it (docs/spec-ini-chunks.md): its lines not read
    /// yet, that line there when the segment was made. The run reads the
    /// line in its place before it reaches it (`Run::read_chunk`): the
    /// input never reaches one.
    Chunk(u64, u32),
}

/// What a token list of a node's text was as a level of the run that left
/// it (a continuation's rest, `crate::pages`' `cont_encode_with`): its
/// §307 type (0: not said, read as [`ty::OTHER`]) and, a macro's, the
/// name it was called by. The context shows the level as TeX's
/// (`crate::context`); nothing else reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Lv {
    pub ty: u8,
    pub name: u32,
}

impl Lv {
    /// What token list level `l` is, as a node's text keeps it: tokens
    /// put back or inserted, a macro's by its name; else nothing.
    pub(crate) fn of_level(l: &Level) -> Lv {
        match l.ty {
            ty::BACKED_UP | ty::BACKED_UP_CHAR | ty::INSERTED => Lv { ty: l.ty, name: 0 },
            ty::MACRO if l.name != 0 => Lv {
                ty: l.ty,
                name: l.name,
            },
            _ => Lv::default(),
        }
    }
}

/// [`Level::nargs`] of a macro's level that holds the rest of its
/// expansion alone, read from a node's text ([`Lv`]): the place read
/// is found from its end (`crate::context`).
pub(crate) const REST_ONLY: u8 = u8::MAX;

/// The input stack.
#[derive(Default)]
pub(crate) struct Input {
    pub arena: Arena,
    /// The levels, the top last.
    pub levels: Vec<Level>,
    /// The lines of [`kind::LINE`] levels, by index; a slot is reused
    /// once its level is popped ([`Input::free_lines`]).
    pub lines: Vec<Line>,
    free_lines: Vec<u32>,
    /// The file rests of [`kind::FILE`] levels.
    pub files: Vec<crate::run::FileRest>,
    free_files: Vec<u32>,
    /// Per line and file slot, the push that filled it last (a slot is
    /// reused once its level pops): a snapshot names its slots with
    /// these, so a restore after the slot took another line refuses
    /// instead of putting the old line's position on the new line.
    line_push: Vec<u64>,
    file_push: Vec<u64>,
    pushes: u64,
    /// The token lists pushed ([`Level::serial`]).
    serials: u32,
    /// The node's text below the levels: segments in order, `text_at`
    /// the next to reach.
    pub text: Vec<Seg>,
    pub text_at: usize,
    /// The arena's size, in tokens, past which the run compacts it
    /// between commands ([`Input::compact`]): four times what survived
    /// the last compaction, at least [`ARENA_COMPACT`].
    pub compact_at: usize,
    /// The arena's identity: a token list level's range names the same
    /// tokens while it stays (the arena only grows until it is replaced,
    /// by a compaction or another input).
    pub arena_id: u64,
    /// The levels as the command in progress found them, saved as they
    /// come on top ([`Input::snapshot`]).
    snap: Option<Snap>,
    /// The tokens last put back by stepping a token list's level back
    /// ([`Input::back`]), where TeX pushes a list of its own (§325).
    pub back_mark: BackMark,
}

/// The tokens a token list's level was stepped back over by
/// [`Input::back`] (TeX's `back_input` pushes each as a level of its own,
/// §325, which the context shows, `<to be read again>` and `<recently
/// read>`): the level's index and start, and the range `lo..hi` of it
/// put back, one token after another, the last first. A level pushed at
/// that index or below ends it (the level it names is gone). Diagnostics
/// only (`crate::context`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct BackMark {
    pub depth: u32,
    pub c: u32,
    pub lo: u32,
    pub hi: u32,
}

impl Default for BackMark {
    fn default() -> Self {
        BackMark {
            depth: u32::MAX,
            c: 0,
            lo: 0,
            hi: 0,
        }
    }
}

/// The levels a command found, saved lazily ([`Input::snapshot`]): a
/// level below the top is read only once it is on top again, so each is
/// saved when it comes on top (the top when the command began, then
/// each one a pop uncovers). The levels below `from` are as the command
/// found them; `saved[k]` is the one at index `len - 1 - k`.
struct Snap {
    len: usize,
    from: usize,
    saved: Vec<Saved>,
}

/// A level saved for a rewind ([`Snap`]): the level, its line's
/// `(loc, state, endch, len)` or its file's `(off, _, _, pos)`, and the
/// push that filled its slot.
type Saved = (Level, SavedPos, u64);

/// A saved line's `(loc, state, endch, len)` or file's `(off, _, _, pos)`.
type SavedPos = (usize, u8, i64, usize);

/// TeX's input stack's size (§30 `stack_size`, TeX Live's 10000).
pub(crate) const STACK_SIZE: usize = 10_000;

/// TeX's main memory (TeX Live's `main_memory`), in words.
pub(crate) const MAIN_MEMORY: usize = 5_000_000;

/// The arena's size, in tokens, past which one command's expansions
/// overflow the main memory: those it read are not freed before its
/// end ([`Input::compact`] runs between commands), and no command of a
/// document expands nearly so much.
pub(crate) const ARENA_MAX: usize = 1 << 27;

/// The least arena size, in tokens, at which a run compacts it.
pub(crate) const ARENA_COMPACT: usize = 1 << 22;

impl Input {
    /// Token `i` of the arena replaced in place: the arena's ranges no
    /// longer name what they named ([`Input::arena_id`]).
    pub(crate) fn set_tok(&mut self, i: u32, t: Tok) {
        self.arena.set(i, t);
        self.arena_id = next_arena_id();
    }

    pub(crate) fn new() -> Input {
        Input {
            arena: Arena::with_capacity(1 << 14),
            levels: Vec::with_capacity(64),
            lines: Vec::new(),
            free_lines: Vec::new(),
            files: Vec::new(),
            free_files: Vec::new(),
            line_push: Vec::new(),
            file_push: Vec::new(),
            pushes: 0,
            serials: 0,
            text: Vec::new(),
            text_at: 0,
            compact_at: ARENA_COMPACT,
            arena_id: next_arena_id(),
            snap: None,
            back_mark: BackMark::default(),
        }
    }

    /// Level `t` with its line's or file's position and the push that
    /// filled its slot, for [`Snap`].
    #[inline]
    fn saved(&self, t: usize) -> Saved {
        let l = self.levels[t];
        match l.kind {
            kind::LINE => {
                let x = &self.lines[l.a as usize];
                (
                    l,
                    (x.loc, x.state, x.endch, x.buf.len()),
                    self.line_push.get(l.a as usize).copied().unwrap_or(0),
                )
            }
            kind::FILE => {
                let f = &self.files[l.a as usize];
                (
                    l,
                    (f.off, 0, 0, f.pos_chars()),
                    self.file_push.get(l.a as usize).copied().unwrap_or(0),
                )
            }
            _ => (l, (0, 0, 0, 0), 0),
        }
    }

    /// After a pop: the level uncovered, saved for the command's rewind
    /// where it is one the command found and not saved yet.
    #[inline]
    fn uncovered(&mut self) {
        let Some(from) = self.snap.as_ref().map(|s| s.from) else {
            return;
        };
        let n = self.levels.len();
        if n > 0 && n - 1 < from {
            let e = self.saved(n - 1);
            if let Some(s) = self.snap.as_mut() {
                s.saved.push(e);
                s.from = n - 1;
            }
        }
    }

    #[inline]
    pub(crate) fn top(&self) -> Option<&Level> {
        self.levels.last()
    }

    #[inline]
    pub(crate) fn depth(&self) -> usize {
        self.levels.len()
    }

    /// Pushes a token list (§323 `begin_token_list`); an empty one is
    /// not pushed. Spent lists on top go first (§325).
    #[inline]
    pub(crate) fn push_toks(&mut self, r: Range, ty: u8) {
        if r.is_empty() {
            return;
        }
        self.pop_spent();
        self.mark_pushed();
        let l = self.numbered(Level::toks(r, ty));
        self.levels.push(l);
    }

    /// A token list's level numbered ([`Level::serial`]).
    #[inline]
    fn numbered(&mut self, mut l: Level) -> Level {
        self.serials = self.serials.wrapping_add(1).max(1);
        l.serial = self.serials;
        l
    }

    /// The macro's token list a group or a conditional opened now opens in
    /// ([`Level::serial`]): the innermost list with tokens left, if no
    /// line or file is above it and it is a macro's expansion; 0
    /// otherwise. A list read to its end is not it (the group cannot
    /// close in it): a brace a scan backed up and read again is read
    /// from a level of its own.
    pub(crate) fn toks_open(&self) -> u32 {
        for l in self.levels.iter().rev() {
            if l.kind != kind::TOKS {
                return 0;
            }
            if l.a < l.b {
                return if l.ty == ty::MACRO { l.serial } else { 0 };
            }
        }
        0
    }

    /// Whether the token list numbered `serial` ([`Input::toks_open`])
    /// has tokens left to read: on the stack, not read to its end.
    pub(crate) fn toks_left(&self, serial: u32) -> bool {
        serial != 0
            && self
                .levels
                .iter()
                .rev()
                .any(|l| l.kind == kind::TOKS && l.serial == serial && l.a < l.b)
    }

    /// Whether the token list numbered `serial` ([`Input::toks_open`])
    /// is still being read at a group's close: on the stack with tokens
    /// left, or on top read to its end (the close was its last token).
    pub(crate) fn toks_going_on(&self, serial: u32) -> bool {
        if serial == 0 {
            return false;
        }
        let top = self.levels.len().wrapping_sub(1);
        self.levels
            .iter()
            .enumerate()
            .rev()
            .any(|(i, l)| l.kind == kind::TOKS && l.serial == serial && (l.a < l.b || i == top))
    }

    /// Pushes a macro's level ([`Input::push_toks`]): its expansion `r`,
    /// the name it was called by and its number of parameters (the
    /// arguments' lengths before `r`, [`Arena::expand_body`]).
    #[inline]
    pub(crate) fn push_macro(&mut self, r: Range, name: Tok, nargs: u8) {
        if r.is_empty() {
            return;
        }
        self.pop_spent();
        self.mark_pushed();
        let mut l = Level::toks(r, ty::MACRO);
        l.name = name.raw();
        l.nargs = nargs;
        let l = self.numbered(l);
        self.levels.push(l);
    }

    /// A level is pushed at the top: the tokens put back at that index
    /// or above are no more; pushed just above them, the ones read again
    /// are gone (§390's and §325's `end_token_list` of the lists read to
    /// their end, [`BackMark`]).
    #[inline]
    fn mark_pushed(&mut self) {
        let (n, d) = (self.levels.len(), self.back_mark.depth as usize);
        if n <= d {
            self.back_mark.depth = u32::MAX;
        } else if n == d + 1 {
            let a = self.levels[d].a;
            let m = &mut self.back_mark;
            if a > m.lo {
                m.lo = a.min(m.hi);
            }
        }
    }

    /// Pops the token-list levels on top that are read to their end.
    #[inline]
    pub(crate) fn pop_spent(&mut self) {
        if let Some(l) = self.levels.last()
            && l.kind == kind::TOKS
            && l.a >= l.b
        {
            self.pop_spent_slow();
        }
    }

    #[inline(never)]
    fn pop_spent_slow(&mut self) {
        while let Some(l) = self.levels.last() {
            if l.kind == kind::TOKS && l.a >= l.b {
                self.levels.pop();
                self.uncovered();
            } else {
                break;
            }
        }
    }

    /// Pops the level on top if it is a token list read to its end
    /// (§324); whether it did.
    #[inline]
    pub(crate) fn pop_spent_top(&mut self) -> bool {
        if let Some(l) = self.levels.last()
            && l.kind == kind::TOKS
            && l.a >= l.b
        {
            self.levels.pop();
            if self.snap.is_some() {
                self.uncovered();
            }
            return true;
        }
        false
    }

    /// Pushes a line on top.
    pub(crate) fn push_line(&mut self, line: Line) -> usize {
        let i = if let Some(i) = self.free_lines.pop() {
            self.lines[i as usize] = line;
            i as usize
        } else {
            self.lines.push(line);
            self.lines.len() - 1
        };
        self.pushes += 1;
        self.line_push.resize(self.lines.len(), 0);
        self.line_push[i] = self.pushes;
        self.mark_pushed();
        self.levels.push(Level::line(i));
        i
    }

    /// Pushes a file's rest on top.
    pub(crate) fn push_file(&mut self, f: crate::run::FileRest) -> usize {
        let i = if let Some(i) = self.free_files.pop() {
            self.files[i as usize] = f;
            i as usize
        } else {
            self.files.push(f);
            self.files.len() - 1
        };
        self.pushes += 1;
        self.file_push.resize(self.files.len(), 0);
        self.file_push[i] = self.pushes;
        self.mark_pushed();
        self.levels.push(Level::file(i));
        i
    }

    /// Pops the top level (§324 `end_token_list`, §329 `end_file_reading`).
    pub(crate) fn pop(&mut self) -> Option<Level> {
        let l = self.levels.pop()?;
        match l.kind {
            kind::LINE => self.free_lines.push(l.a),
            kind::FILE => self.free_files.push(l.a),
            _ => {}
        }
        self.uncovered();
        Some(l)
    }

    /// The line of a [`kind::LINE`] level.
    #[inline]
    pub(crate) fn line(&self, l: Level) -> &Line {
        &self.lines[l.a as usize]
    }

    #[inline]
    pub(crate) fn line_mut(&mut self, l: Level) -> &mut Line {
        &mut self.lines[l.a as usize]
    }

    /// The line on top, if the top level is one.
    #[inline]
    pub(crate) fn top_line_mut(&mut self) -> Option<&mut Line> {
        match self.levels.last() {
            Some(l) if l.kind == kind::LINE => Some(&mut self.lines[l.a as usize]),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn top_line(&self) -> Option<&Line> {
        match self.levels.last() {
            Some(l) if l.kind == kind::LINE => Some(&self.lines[l.a as usize]),
            _ => None,
        }
    }

    /// The file in slot `i` (a file level's `a`).
    pub(crate) fn file_at(&self, i: usize) -> &crate::run::FileRest {
        &self.files[i]
    }

    /// [`Input::file_at`].
    pub(crate) fn file_at_mut(&mut self, i: usize) -> &mut crate::run::FileRest {
        &mut self.files[i]
    }

    #[inline]
    pub(crate) fn file_mut(&mut self, l: Level) -> &mut crate::run::FileRest {
        &mut self.files[l.a as usize]
    }

    /// The file of a [`kind::FILE`] level.
    #[inline]
    pub(crate) fn file(&self, l: Level) -> &crate::run::FileRest {
        &self.files[l.a as usize]
    }

    /// The next token of the list on top, if the top level is a list
    /// with a token left (the fast path of `get_next`).
    #[inline]
    pub(crate) fn next_of_top(&mut self) -> Option<Tok> {
        let l = self.levels.last_mut()?;
        if l.kind == kind::TOKS && l.a < l.b {
            let t = self.arena.at(l.a);
            l.a += 1;
            Some(t)
        } else {
            None
        }
    }

    /// [`Input::next_of_top`] for a token that is not a frozen control
    /// sequence: a frozen one is left in place (the slow path handles it).
    #[inline]
    pub(crate) fn next_plain_of_top(&mut self) -> Option<Tok> {
        let l = self.levels.last_mut()?;
        if l.kind == kind::TOKS && l.a < l.b {
            let t = self.arena.at(l.a);
            if t.is_frozen_cs() {
                return None;
            }
            l.a += 1;
            Some(t)
        } else {
            None
        }
    }

    /// The tokens of the list on top up to the `}` that brings `depth` to 0,
    /// that one with them, put after a macro call's arguments so far
    /// ([`Arena::scratch_push`]), as [`Input::next_plain_of_top`] gives them
    /// one by one; short of it at a `stop` (`\\par` in the argument of a
    /// macro not `\\long`, §396), a frozen control sequence or the list's
    /// end. Whether it got there.
    pub(crate) fn take_group(&mut self, depth: &mut i32, stop: Option<Tok>) -> bool {
        let Some(l) = self.levels.last_mut().filter(|l| l.kind == kind::TOKS) else {
            return false;
        };
        let xs = &self.arena.toks[l.a as usize..l.b.max(l.a) as usize];
        let (mut n, mut d, mut ended) = (xs.len(), *depth, false);
        for (i, &t) in xs.iter().enumerate() {
            if t.is_cs() {
                if t.is_frozen_cs() || Some(t) == stop {
                    n = i;
                    break;
                }
            } else if t.raw() >> 21 == 1 {
                d += 1;
            } else if t.raw() >> 21 == 2 {
                d -= 1;
                if d == 0 {
                    (n, ended) = (i + 1, true);
                    break;
                }
            }
        }
        *depth = d;
        let xs = &xs[..n];
        self.arena.scratch.extend_from_slice(xs);
        l.a += u32::try_from(xs.len()).unwrap_or(0);
        ended
    }

    /// The tokens of the list on top up to the first that is `delim`, `stop`,
    /// a brace or a frozen control sequence, put after a macro call's
    /// arguments so far, that one left; how many (§393, an argument's tokens
    /// before its delimiter).
    pub(crate) fn take_until(&mut self, delim: Tok, stop: Option<Tok>) -> usize {
        let Some(l) = self.levels.last_mut().filter(|l| l.kind == kind::TOKS) else {
            return 0;
        };
        let xs = &self.arena.toks[l.a as usize..l.b.max(l.a) as usize];
        let n = xs.iter().position(|&t| {
            t == delim
                || match t.as_char() {
                    None => t.is_frozen_cs() || Some(t) == stop,
                    Some(c) => matches!(c >> 21, 1 | 2),
                }
        });
        let xs = &xs[..n.unwrap_or(xs.len())];
        self.arena.scratch.extend_from_slice(xs);
        l.a += u32::try_from(xs.len()).unwrap_or(0);
        xs.len()
    }

    /// The letters, others and spaces that come next in the list on top, up to
    /// the first token that is none, their characters into `name`: §372's
    /// loop, which only adds each to the name (nothing expands them, and no
    /// scanner looks at them).
    pub(crate) fn take_chars(&mut self, name: &mut String, code: impl Fn(u32) -> u32) {
        let Some(l) = self.levels.last_mut().filter(|l| l.kind == kind::TOKS) else {
            return;
        };
        for &t in &self.arena.toks[l.a as usize..l.b.max(l.a) as usize] {
            let Some(c) = t.as_char().filter(|c| matches!(c >> 21, 10..=12)) else {
                break;
            };
            crate::print::push_code(name, code(c & 0x1F_FFFF));
            l.a += 1;
        }
    }

    /// `back_input` (§325): the token goes on top as a backed-up list,
    /// or, when it is the token just read from the list on top, that
    /// list steps back (no allocation).
    #[inline]
    pub(crate) fn back(&mut self, t: Tok) {
        if let Some(l) = self.levels.last_mut()
            && l.kind == kind::TOKS
            && l.a > l.c
            && self.arena.at(l.a - 1) == t
        {
            l.a -= 1;
            // (TeX's list of its own for it, §325: the context's)
            let (c, a) = (l.c, l.a);
            let d = u32::try_from(self.levels.len() - 1).unwrap_or(u32::MAX);
            let m = &mut self.back_mark;
            // (put back again where it stood: a token of it read again
            // and put back, or the one before its first)
            if m.depth == d && m.c == c && a + 1 >= m.lo && a < m.hi {
                m.lo = a;
            } else {
                *m = BackMark {
                    depth: d,
                    c,
                    lo: a,
                    hi: a + 1,
                };
            }
            return;
        }
        self.pop_spent();
        self.mark_pushed();
        let r = self.arena.alloc(&[t]);
        let l = self.numbered(Level::toks(r, ty::BACKED_UP));
        self.levels.push(l);
    }

    /// Reaches the next segment of the text: pushed as a level (a line,
    /// a list or a file). False when the text is exhausted.
    pub(crate) fn reach_text(&mut self) -> bool {
        if self.text_at >= self.text.len() {
            return false;
        }
        // (the segment stays in the text: a rewind after a halt inside
        // the reached line puts `text_at` back and reaches it again)
        let seg = self.text[self.text_at].clone();
        self.text_at += 1;
        match seg {
            Seg::Line(l) => {
                self.push_line(l);
            }
            Seg::Toks(t, lv) => {
                let r = self.arena.alloc(&t);
                self.mark_pushed();
                // (as the level it was where it was left, for the context)
                let mut l = Level::toks(r, if lv.ty == 0 { ty::OTHER } else { lv.ty });
                if lv.ty == ty::MACRO && lv.name != 0 {
                    l.name = lv.name;
                    l.nargs = REST_ONLY;
                }
                let l = self.numbered(l);
                self.levels.push(l);
            }
            Seg::File(f) => {
                self.push_file(f);
            }
            Seg::Chunk(..) => debug_assert!(false, "a chunk reached before its lines were read"),
        }
        true
    }

    /// Whether the text's next segment is a chunk's, not read yet
    /// ([`Seg::Chunk`]).
    #[inline]
    pub(crate) fn chunk_due(&self) -> bool {
        matches!(self.text.get(self.text_at), Some(Seg::Chunk(..)))
    }

    /// The segments of the text not reached yet.
    pub(crate) fn text_rest(&self) -> &[Seg] {
        &self.text[self.text_at.min(self.text.len())..]
    }

    /// Appends segments to the text; a line segment continuing the line
    /// of the last one joins it (a control sequence's name may run across
    /// nodes).
    pub(crate) fn append_text(&mut self, segs: Vec<Seg>) {
        for s in segs {
            // (a reached segment stays in the text as a copy; a
            // continuation of the line on top joins that line instead,
            // `Run::join_continuation`; so does one of a line reached
            // already that waits in the text as a level a parked run
            // had, its `\endlinechar` not applied as it did not end: a
            // segment of its own after it, as after the line on top)
            if self.text.len() > self.text_at
                && let (Some(Seg::Line(last)), Seg::Line(next)) = (self.text.last_mut(), &s)
                && !last.ends
                && last.endch == -2
                && !next.starts
            {
                last.buf.extend_from_slice(&next.buf);
                last.ends = next.ends;
                continue;
            }
            self.text.push(s);
        }
    }

    /// Where the levels stand, for a rewind: the top level saved now
    /// (with its line's or file's position), each level below it when a
    /// pop uncovers it ([`Snap`]): a command reads the levels below the
    /// top only once they are on top, so no copy of the whole stack.
    pub(crate) fn snapshot(&mut self, into: &mut Snapshot) {
        let len = self.levels.len();
        let top = len.checked_sub(1).map(|t| self.saved(t));
        // (the last snapshot's vector reused, in place)
        let sn = self.snap.get_or_insert_with(|| Snap {
            len: 0,
            from: 0,
            saved: Vec::new(),
        });
        sn.len = len;
        sn.from = len.saturating_sub(1);
        sn.saved.clear();
        sn.saved.extend(top);
        into.text_at = self.text_at;
        into.arena = self.arena.mark();
    }

    /// Copies what the token-list levels still hold (each from its
    /// origin, for a step back, §325) into a fresh arena and drops the
    /// rest: lists read to their end, finished macro calls, bodies cached
    /// for calls to come (copied in again on their next call). Nothing
    /// else holds a place in the arena between commands, so a long run
    /// (a format's preamble of a million commands) stays as large as what
    /// its input stack holds.
    pub(crate) fn compact(&mut self) {
        // (a macro's level kept whole, read to its end or not, with its
        // arguments' lengths before it: the context shows it, §312)
        let kept = |l: &Level| l.kind == kind::TOKS && (l.a < l.b || l.name != 0);
        let live: usize = self
            .levels
            .iter()
            .filter(|l| kept(l))
            .map(|l| (l.b - l.c + l.lens_len()) as usize)
            .sum();
        let mut fresh = Arena::with_capacity((live * 2).max(1 << 14));
        let mark = self.back_mark;
        for (i, l) in self.levels.iter_mut().enumerate() {
            if l.kind != kind::TOKS {
                continue;
            }
            if !kept(l) {
                let rb = l.rb;
                *l = Level::toks(Range { start: 0, end: 0 }, l.ty);
                l.rb = rb;
                continue;
            }
            let from = l.c - l.lens_len();
            let r = fresh.alloc(&self.arena.toks[from as usize..l.b as usize]);
            let moved = |x: u32| r.start + (x - from);
            if mark.depth as usize == i && mark.c == l.c {
                self.back_mark.c = moved(mark.c);
                self.back_mark.lo = moved(mark.lo);
                self.back_mark.hi = moved(mark.hi);
            }
            l.a = moved(l.a);
            l.c = moved(l.c);
            l.b = r.end;
        }
        self.compact_at = (fresh.len() * 4).max(ARENA_COMPACT);
        self.arena = fresh;
        self.arena_id = next_arena_id();
    }
}

/// Where the input stood when a command began ([`Input::snapshot`]).
#[derive(Default)]
pub(crate) struct Snapshot {
    pub text_at: usize,
    pub arena: u32,
}

#[cfg(test)]
impl Input {
    /// Puts the levels back as [`Input::snapshot`] found them. False if
    /// a line was reduced in place beyond what can be restored.
    pub(crate) fn restore(&mut self, s: &Snapshot) -> bool {
        let Some(sn) = self.snap.take() else {
            return false;
        };
        // levels pushed since are dropped (their lines/files freed), and
        // those the command found above `from`, saved
        while self.levels.len() > sn.from {
            self.pop();
        }
        // (each line or file slot must still hold the line or file it
        // held then: one spent since and refilled holds another)
        for (l, _, push) in &sn.saved {
            let now = match l.kind {
                kind::LINE => self.line_push.get(l.a as usize),
                kind::FILE => self.file_push.get(l.a as usize),
                _ => continue,
            };
            if now.copied() != Some(*push) {
                return false;
            }
        }
        debug_assert_eq!(sn.from + sn.saved.len(), sn.len);
        for &(l, (loc, state, endch, len), _) in sn.saved.iter().rev() {
            self.levels.push(l);
            match l.kind {
                kind::LINE => {
                    let Some(x) = self.lines.get_mut(l.a as usize) else {
                        return false;
                    };
                    if x.buf.len() < len {
                        return false;
                    }
                    x.buf.truncate(len);
                    x.loc = loc;
                    x.state = state;
                    x.endch = endch;
                }
                kind::FILE => {
                    let Some(f) = self.files.get_mut(l.a as usize) else {
                        return false;
                    };
                    f.off = loc;
                    f.set_pos_chars(len);
                }
                _ => {}
            }
        }
        self.text_at = s.text_at;
        // (the arena is not truncated: lists allocated by the abandoned
        // command are unreachable and the run ends soon after a park)
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_lists_and_levels() {
        let mut inp = Input::new();
        let r = inp.arena.alloc(&[Tok::c(1), Tok::c(2), Tok::c(3)]);
        inp.push_toks(r, ty::MACRO);
        assert_eq!(inp.next_of_top(), Some(Tok::c(1)));
        assert_eq!(inp.next_of_top(), Some(Tok::c(2)));
        inp.back(Tok::c(2));
        assert_eq!(inp.depth(), 1);
        assert_eq!(inp.next_of_top(), Some(Tok::c(2)));
        assert_eq!(inp.next_of_top(), Some(Tok::c(3)));
        assert_eq!(inp.next_of_top(), None);
        // a spent list goes before another is pushed (§325)
        let r2 = inp.arena.alloc(&[Tok::c(9)]);
        inp.push_toks(r2, ty::MACRO);
        assert_eq!(inp.depth(), 1);
        assert_eq!(inp.next_of_top(), Some(Tok::c(9)));
        // a token backed up that is not the one just read allocates
        inp.back(Tok::c(7));
        assert_eq!(inp.depth(), 1);
        assert_eq!(inp.next_of_top(), Some(Tok::c(7)));
    }

    /// A name's characters taken from a list at once: up to the first token
    /// that is no letter, other or space, which is left.
    #[test]
    fn a_name_is_taken_from_a_list_at_once() {
        let (a, sp, one) = (Tok::ch(11, 97), Tok::ch(10, 32), Tok::ch(12, 49));
        for end in [
            Tok::cs("endcsname"),
            Tok::ch(1, 123),
            Tok::ch(4, 38),
            Tok::ch(13, 126),
        ] {
            let mut inp = Input::new();
            let r = inp.arena.alloc(&[a, sp, one, Tok::ch(11, 0x141), end, a]);
            inp.push_toks(r, ty::MACRO);
            let mut name = String::from("x");
            inp.take_chars(&mut name, |c| c & 0xFF);
            assert_eq!(name, "xa 1A");
            assert_eq!(inp.next_of_top(), Some(end));
            inp.take_chars(&mut name, |c| c);
            assert_eq!(name, "xa 1Aa");
            assert_eq!(inp.next_of_top(), None);
        }
    }

    /// A macro's argument taken from a list at once is what it is taken token
    /// by token, and stops at every token that is looked at.
    #[test]
    fn an_argument_is_taken_from_a_list_at_once() {
        let (open, close) = (Tok::ch(1, 123), Tok::ch(2, 125));
        let (x, y, par) = (Tok::ch(11, 120), Tok::cs("y"), Tok::cs("par"));
        let end = Tok::cs("\u{10FFFE}eof");
        // (tokens, depth before, stop, tokens taken, depth after)
        let cases = [
            (vec![x, open, y, close, close, x], 1, Some(par), 5, 0),
            (vec![x, open, y], 1, Some(par), 3, 2),
            (vec![x, par, close], 1, Some(par), 1, 1),
            (vec![x, par, close], 1, None, 3, 0),
            (vec![x, end, close], 1, None, 1, 1),
            (vec![close, close], 1, None, 1, 0),
            (vec![], 1, None, 0, 1),
        ];
        for (toks, mut depth, stop, n, after) in cases {
            let mut inp = Input::new();
            let base = inp.arena.scratch_begin();
            let r = inp.arena.alloc(&toks);
            inp.push_toks(r, ty::MACRO);
            assert_eq!(inp.take_group(&mut depth, stop), after == 0, "{toks:?}");
            assert_eq!(depth, after, "{toks:?}");
            inp.arena.scratch_bound(0, inp.arena.scratch_len(base));
            assert_eq!(inp.arena.scratch_arg(base, 0), Some(&toks[..n]));
            assert_eq!(inp.next_of_top(), toks.get(n).copied());
        }
        for (toks, stop, n) in [
            (vec![x, x, y, x], None, 2),
            (vec![x, open, y, close, y], None, 1),
            (vec![par, y], Some(par), 0),
            (vec![par, y], None, 1),
            (vec![x, end, y], None, 1),
            (vec![x, x], None, 2),
        ] {
            let mut inp = Input::new();
            let base = inp.arena.scratch_begin();
            let r = inp.arena.alloc(&toks);
            inp.push_toks(r, ty::MACRO);
            assert_eq!(inp.take_until(y, stop), n, "{toks:?}");
            assert_eq!(inp.arena.scratch_len(base), n);
            assert_eq!(inp.next_of_top(), toks.get(n).copied());
        }
    }

    #[test]
    fn snapshot_restores_levels() {
        let mut inp = Input::new();
        let r = inp.arena.alloc(&[Tok::c(1), Tok::c(2)]);
        inp.push_toks(r, ty::MACRO);
        let mut s = Snapshot::default();
        inp.snapshot(&mut s);
        assert_eq!(inp.next_of_top(), Some(Tok::c(1)));
        let r2 = inp.arena.alloc(&[Tok::c(5)]);
        inp.push_toks(r2, ty::MACRO);
        assert!(inp.restore(&s));
        assert_eq!(inp.depth(), 1);
        assert_eq!(inp.next_of_top(), Some(Tok::c(1)));
    }

    /// A snapshot taken on a line that is then spent, its slot refilled
    /// by the next line, must not restore: the slot index no longer names
    /// the line it was taken on (the old line's position and state would
    /// land on the new line's text).
    #[test]
    fn snapshot_refuses_a_refilled_line_slot() {
        let mut inp = Input::new();
        let a = inp.push_line(Line::of_str("ab", 13, false));
        let top = *inp.top().unwrap();
        inp.line_mut(top).loc = 1;
        let mut s = Snapshot::default();
        inp.snapshot(&mut s);
        // the line read to its end and popped; the next line takes its slot
        inp.pop();
        let b = inp.push_line(Line::of_str("wxyz", 13, false));
        assert_eq!(a, b, "the spent line's slot is reused");
        assert!(!inp.restore(&s), "a refilled slot holds another line");

        // the slot still holding its line restores
        let mut inp = Input::new();
        inp.push_line(Line::of_str("ab", 13, false));
        inp.snapshot(&mut s);
        let top = *inp.top().unwrap();
        inp.line_mut(top).loc = 2;
        assert!(inp.restore(&s));
        assert_eq!(inp.top_line().map(|l| l.loc), Some(0));
    }

    /// A line's continuation (a sibling's first segment, cut mid-line)
    /// joins the last text segment only while that segment has not been
    /// reached: a line reached already, as not ending (no
    /// `\endlinechar` after it), and waiting in the text as a level a
    /// parked run had, gets its continuation as a segment of its own,
    /// which takes the `\endlinechar` when it is reached, as after the
    /// line on top. (Joined, the line's end took none: a resumed run lost
    /// the space at the end of a line its node boundary cut.)
    #[test]
    fn a_continuation_does_not_join_a_reached_line() {
        let cut = |text: &str, starts: bool, ends: bool, endch: i64| {
            let mut l = Line::of_str(text, -1, false);
            l.starts = starts;
            l.ends = ends;
            l.endch = endch;
            l
        };
        // (reached: the parked run's line level, read to its cut)
        let mut inp = Input::new();
        let mut reached = cut("\\x{ab}", true, false, -1);
        reached.loc = reached.buf.len();
        inp.text.push(Seg::Line(reached));
        inp.append_text(vec![Seg::Line(cut(", and integral", false, true, -2))]);
        assert_eq!(inp.text.len(), 2, "a segment of its own");
        // (not reached: one line, its end still to come)
        let mut inp = Input::new();
        inp.text.push(Seg::Line(cut("\\x{ab}", true, false, -2)));
        inp.append_text(vec![Seg::Line(cut(", and integral", false, true, -2))]);
        assert_eq!(inp.text.len(), 1, "joined");
        let Some(Seg::Line(l)) = inp.text.first() else {
            panic!("a line")
        };
        assert!(l.ends);
    }
}
