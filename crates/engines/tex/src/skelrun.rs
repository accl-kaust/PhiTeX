//! What the skeleton's runs ([`crate::skeleton`]) leave out of a piece:
//! characters, formulas, the noads of a display, and the calls of macros
//! seen to leave the state as they found it ([`Know`]). A shortcut may be
//! wrong: it costs a prediction, never output.

use std::cell::RefCell;

use phitex_defuse::{Field, FxHashMap, FxHashSet, ValueId};

use crate::input::{kind, ty};
use crate::run::{R, Run};
use crate::state::Entry;
use crate::val::{Mean, Tok, cmd, group, int_of};

/// What the characters left out of a paragraph measure.
#[derive(Clone, Default, Debug)]
pub(crate) struct Text {
    width: i64,
    /// Those that go below the line: where each ends, and its depth.
    deep: Vec<(i64, i32)>,
}

/// A font's characters below 128: width and depth.
pub(crate) type Dims = std::rc::Rc<[(i32, i32); 128]>;

/// How a macro reads its arguments, from the calls seen: a star, optional
/// arguments, braced ones.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Shape {
    star: bool,
    opts: bool,
    groups: u8,
}

/// A field a call leaves changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Leaves {
    /// The same value at each call.
    Value(Option<ValueId>, bool),
    /// An integer stepped by the same number.
    Step(i64, bool),
    /// Something else.
    Varies,
}

/// What is known of a macro called where a command begins.
#[derive(Clone, Debug)]
enum Know {
    /// Seen `n` times: what it left at the last, `None` before the first
    /// whose state before it was noted; the fields it defined.
    Learning {
        n: u8,
        misses: u8,
        shape: Option<Shape>,
        defs: Vec<Field>,
        left: Option<FxHashMap<Field, Leaves>>,
    },
    /// It leaves this and nothing else that is read later.
    Skip {
        shape: Shape,
        left: Vec<(Field, Leaves)>,
    },
    /// It begins a paragraph where it is called between two.
    Text,
    /// It is run as written.
    Run,
}

/// A macro's name, the mode it is called in and the font then.
type Key = (Tok, u8, i64);

#[derive(Default)]
struct Learned {
    know: FxHashMap<Key, Know>,
    /// Names whose calls are run as written, in some place.
    run: FxHashSet<Tok>,
    /// Names with a call known to be left out.
    skip: FxHashSet<Tok>,
    /// Whether a name is a document's (letters alone).
    names: FxHashMap<Tok, bool>,
    /// The fonts `\\verb` was run in.
    verb: FxHashSet<i64>,
    /// The fields a piece read that a piece before it defined.
    live: FxHashSet<Field>,
}

thread_local! {
    static LEARNED: RefCell<Learned> = RefCell::default();
}

/// The skeleton begins again, nothing learned.
pub(crate) fn forget() {
    LEARNED.take();
}

/// A run read `f`, which a run before it defined.
pub(crate) fn note_live(f: Field) {
    LEARNED.with_borrow_mut(|l| {
        l.live.insert(f);
    });
}

/// What was learned, for the report.
pub(crate) fn learned(v: &phitex_defuse::Values) -> Vec<String> {
    LEARNED.with_borrow(|l| {
        let mut out: Vec<String> = l
            .know
            .iter()
            .map(|((t, m, _), k)| {
                let (what, left): (&str, Vec<(Field, Leaves)>) = match k {
                    Know::Learning { left, .. } => (
                        "learning",
                        left.iter().flatten().map(|(f, x)| (*f, *x)).collect(),
                    ),
                    Know::Skip { left, .. } => ("skip", left.clone()),
                    Know::Text => ("text", Vec::new()),
                    Know::Run => ("run", Vec::new()),
                };
                let left: Vec<String> = left
                    .iter()
                    .map(|(f, x)| {
                        let live = if l.live.contains(f) { "!" } else { "" };
                        let how = match x {
                            Leaves::Value(..) => "=",
                            Leaves::Step(..) => "+",
                            Leaves::Varies => "~",
                        };
                        format!("{live}{}{how}", crate::val::field_name(v, *f))
                    })
                    .collect();
                format!("L\t{t:?}\t{m}\t{what}\t{}", left.join(" "))
            })
            .collect();
        out.sort();
        out.dedup();
        out
    })
}

/// A call being watched to its end.
pub(crate) struct Watch {
    key: Key,
    depth: usize,
    nest: usize,
    conds: usize,
    stamp: u64,
    /// Where the writes' log was.
    mark: usize,
    /// Where its arguments are read from: the level's index, its kind,
    /// what it stands on (a line's index, a list's end) and its place there.
    from: Option<(usize, u8, u32, usize)>,
    before: Vec<(Field, Option<ValueId>)>,
}

/// Commands whose names in an argument keep the call from being left out.
const EFFECTS: [&str; 16] = [
    "label",
    "footnote",
    "footnotetext",
    "footnotemark",
    "item",
    "begin",
    "caption",
    "addtocounter",
    "stepcounter",
    "refstepcounter",
    "setcounter",
    "gdef",
    "xdef",
    "global",
    "newcommand",
    "tag",
];

/// A place in the input: the tokens put back or left of the lists on the
/// line being read, and that line's file and place there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Place {
    pub toks: usize,
    line: Next,
}

/// What of the input's lines comes after the tokens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Next {
    End,
    /// Not said: the lines after are other pieces'.
    Any,
    /// The same with no tokens before them: a line's start.
    Start,
    /// A line's file and place there.
    Line(ValueId, usize),
    /// A file's lines: its name and, where known, the characters read.
    File(ValueId, Option<usize>),
}

impl Place {
    /// Whether it says which line comes after the tokens.
    pub(crate) fn on_a_line(self) -> bool {
        matches!(self.line, Next::Line(..))
    }

    /// Whether it says where in a file the lines after the tokens are.
    pub(crate) fn of_a_file(self) -> bool {
        matches!(self.line, Next::File(_, Some(_)))
    }

    /// Whether it is the start of the line at characters `at` of a file.
    pub(crate) fn begins_line(self, file: ValueId, at: usize) -> bool {
        self.toks == 0 && self.line == Next::Line(file, at)
    }

    /// A name for the place; `next`: where the text after the piece it is
    /// in begins.
    pub(crate) fn key(self, v: &phitex_defuse::Values, next: Option<Place>) -> Option<ValueId> {
        let (n, p, more) = match self.line {
            Next::Line(n, p) | Next::File(n, Some(p)) => (n, p, 0),
            Next::File(_, None) => return None,
            Next::End | Next::Any | Next::Start => match next?.line {
                Next::Line(n, p) | Next::File(n, Some(p)) => (n, p, next?.toks),
                _ => return None,
            },
        };
        let int = |x: usize| v.int(i64::try_from(x).unwrap_or(-1));
        Some(v.list(vec![int(self.toks + more), n, int(p)]))
    }

    /// What follows a piece's own tokens is not said.
    pub(crate) fn of_a_piece(mut self) -> Place {
        if self.line == Next::End {
            self.line = if self.toks > 0 {
                Next::Any
            } else {
                Next::Start
            };
        }
        self
    }
}

impl Next {
    fn is(self, o: Next) -> bool {
        match (self, o) {
            (Next::Any, _) | (Next::Start, Next::End | Next::File(..)) => true,
            (Next::Line(n, p), Next::File(m, Some(q))) => n == m && p == q,
            (Next::File(n, p), Next::File(m, q)) => {
                n == m && (p.is_none() || q.is_none() || p == q)
            }
            _ => self == o,
        }
    }
}

/// What the skeleton leaves out (`PHITEX_SKEL_MODE`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    /// Whatever it can.
    Least,
    /// As [`Mode::Least`], but registers' boxes are made whole.
    Boxes,
    /// Pictures alone (children of their own in a build): the text run
    /// straight through.
    Run,
    /// Nothing.
    All,
}

pub(crate) fn mode() -> Mode {
    static M: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *M.get_or_init(
        || match crate::exec::env_str!("PHITEX_SKEL_MODE").as_deref() {
            Some("all") => Mode::All,
            Some("least") => Mode::Least,
            Some("boxes") => Mode::Boxes,
            _ => Mode::Run,
        },
    )
}

thread_local! {
    static TARGET: std::cell::Cell<Option<Place>> = const { std::cell::Cell::new(None) };
}

/// Where the run about to begin on this thread is to be cut.
pub(crate) fn target() -> Option<Place> {
    TARGET.get()
}

pub(crate) fn set_target(p: Option<Place>) {
    TARGET.set(p);
}

/// The place a continuation (`cont:<piece>:<k>`'s value) goes on from.
pub(crate) fn place_of(v: &phitex_defuse::Values, cont: ValueId) -> Option<Place> {
    let xs = crate::val::list_of(v, cont);
    let ys = crate::val::list_of(v, *xs.first()?);
    place_of_frames(v, *ys.first()?)
}

/// [`place_of_frames`] of a piece's own text: what follows it is not said.
pub(crate) fn place_of_text(v: &phitex_defuse::Values, frames: ValueId) -> Option<Place> {
    place_of_frames(v, frames).map(Place::of_a_piece)
}

/// The place a list of frames begins at.
pub(crate) fn place_of_frames(v: &phitex_defuse::Values, frames: ValueId) -> Option<Place> {
    let mut toks = 0;
    for f in crate::val::list_of(v, frames) {
        let zs = crate::val::list_of(v, f);
        let is = |c: &str| {
            zs.first()
                .is_some_and(|&t| v.with_str(t, |s| s == c) == Some(true))
        };
        if is("t") {
            toks += zs
                .get(1)
                .map_or(0, |&t| crate::val::toks_of(v, Some(t)).len());
            continue;
        }
        if is("c") {
            continue;
        }
        let line = if is("s") {
            match (zs.get(5), zs.get(6)) {
                (Some(&n), Some(&p)) => Next::Line(n, usize::try_from(int_of(v, p)).unwrap_or(0)),
                _ => return None,
            }
        } else if is("f") {
            let off = usize::try_from(int_of(v, *zs.get(2)?)).unwrap_or(0);
            let f = crate::run::FileRest::new(v, *zs.get(1)?, off, *zs.get(3)?);
            Next::File(f.name, Some(f.pos_chars()))
        } else {
            Next::File(*zs.get(1)?, None)
        };
        return Some(Place { toks, line });
    }
    Some(Place {
        toks,
        line: Next::End,
    })
}

/// The commands and expansions a run of the skeleton does at most: one on
/// a state gone wrong may loop where TeX's does not.
const BUDGET: u64 = 3_000_000;

/// [`BUDGET`], or `PHITEX_SKEL_BUDGET`.
pub(crate) fn budget() -> u64 {
    static B: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *B.get_or_init(|| {
        crate::exec::env_str!("PHITEX_SKEL_BUDGET")
            .and_then(|x| x.parse().ok())
            .unwrap_or(BUDGET)
    })
}

impl Run<'_, '_> {
    /// Before each command of a run of the skeleton.
    #[cold]
    pub(crate) fn skel_before(&mut self) -> R<()> {
        if self.cmds + self.exps - self.sk_since > budget() {
            return self.skel_give_up();
        }
        if !self.sk_watch.is_empty() {
            self.skel_ended();
        }
        Ok(())
    }

    /// A penalty of the text: under -10000 it is a word to the output routine
    /// (§1005: any such ends the page, its value the routine's to read), which
    /// answers in state the text goes on with, LaTeX's lists of floats.
    #[cold]
    pub(crate) fn skel_fire(&mut self, n: i32) -> R<()> {
        if n >= -10000 || self.feed.as_ref().is_none_or(|f| f.tell.is_none()) {
            return Ok(());
        }
        self.sk_fires += 1;
        if crate::exec::env_flag!("PHITEX_STARTS_REPORT") {
            eprintln!(
                "guide: fire {} at penalty {n}, {}",
                self.sk_fires,
                self.where_now()
            );
        }
        let most = crate::exec::env_str!("PHITEX_GUIDE_FIRES")
            .and_then(|x| x.parse().ok())
            .unwrap_or(4u32);
        if self.sk_fires >= most {
            return Err(crate::run::Halt::Cut);
        }
        Ok(())
    }

    /// The command just fetched, done the skeleton's way; false: run it.
    #[cold]
    pub(crate) fn skel_instead(&mut self) -> R<bool> {
        if self.feed.is_some() && mode() != Mode::All && self.skel_pic()? {
            return Ok(true);
        }
        self.skel_command()
    }

    /// The run went past its budget ([`BUDGET`]).
    #[cold]
    pub(crate) fn skel_give_up(&mut self) -> R<()> {
        self.sk_since = self.cmds + self.exps;
        let at = self.where_now();
        eprintln!(
            "skeleton: node {} given up at {at}: {}",
            self.cx.node().raw(),
            self.trace_context().chars().take(500).collect::<String>()
        );
        Err(crate::run::Halt::Stop(self.cx.stuck(at)))
    }

    /// Whether the input stands where the run is to be cut.
    pub(crate) fn skel_at_cut(&self) -> bool {
        self.sk_cut.is_some_and(|p| self.skel_at(p))
    }

    /// Whether the input stands at `p`.
    pub(crate) fn skel_at(&self, p: Place) -> bool {
        self.skel_place(p.toks)
            .is_some_and(|h| h.toks == p.toks && p.line.is(h.line))
    }

    /// Where the input stands, for a trace.
    pub(crate) fn skel_here(&self) -> Option<Place> {
        self.skel_place(usize::MAX)
    }

    /// Where the input stands; `None` past `most` tokens.
    fn skel_place(&self, most: usize) -> Option<Place> {
        let line_at = |s: &crate::input::Line| {
            s.origin.map(|o| {
                if s.loc == 0 {
                    Next::File(o.0, Some(o.1))
                } else {
                    Next::Line(o.0, o.1 + s.loc.min(s.buf.len()))
                }
            })
        };
        let file_at =
            |f: &crate::run::FileRest| Next::File(f.name, (!f.lazy()).then(|| f.pos_chars()));
        let mut toks = 0;
        for l in self.input.levels.iter().rev() {
            match l.kind {
                kind::TOKS => toks += (l.b - l.a) as usize,
                kind::LINE => {
                    let s = self.input.line(*l);
                    if s.has_more() {
                        return line_at(s).map(|line| Place { toks, line });
                    }
                }
                _ => {
                    let f = self.input.file(*l);
                    if f.has_lines() {
                        return Some(Place {
                            toks,
                            line: file_at(f),
                        });
                    }
                }
            }
            if toks > most {
                return None;
            }
        }
        for s in self.input.text_rest() {
            match s {
                crate::input::Seg::Toks(t, _) => toks += t.len(),
                crate::input::Seg::Line(s) if s.has_more() => {
                    return line_at(s).map(|line| Place { toks, line });
                }
                crate::input::Seg::File(f) if f.has_lines() => {
                    return Some(Place {
                        toks,
                        line: file_at(f),
                    });
                }
                crate::input::Seg::Line(_) | crate::input::Seg::File(_) => {}
                crate::input::Seg::Chunk(..) => return None,
            }
        }
        Some(Place {
            toks,
            line: Next::End,
        })
    }

    /// Whether what is typeset here is not part of the state: no box being
    /// made for a register (its content, the register's value).
    fn skel_quiet(&self) -> bool {
        let boxes = mode() == Mode::Boxes;
        !self.nest.iter().any(|l| {
            l.owns
                && (matches!(l.group, group::HBOX | group::ADJUSTED_HBOX)
                    || boxes && matches!(l.group, group::VBOX | group::VTOP))
                && l.extra.first().is_some_and(|&c| {
                    let c = int_of(self.v, c);
                    c >= crate::control::BOX_FLAG
                })
        })
    }

    /// The command just fetched, left out or done the short way; false:
    /// run as written.
    pub(crate) fn skel_command(&mut self) -> R<bool> {
        if matches!(mode(), Mode::Run | Mode::All) {
            return Ok(false);
        }
        let c = self.cur.cmd;
        if c > cmd::MAX_COMMAND {
            if (cmd::CALL..cmd::END_TEMPLATE).contains(&c) {
                return self.skel_call();
            }
            return Ok(false);
        }
        if (cmd::TOKS_REGISTER..=cmd::SET_INTERACTION).contains(&c) || c == cmd::RELAX {
            return Ok(false);
        }
        let m = self.mode_m()?.abs();
        if m == 1 || !self.skel_quiet() {
            return Ok(false);
        }
        if m == 203 {
            return self.skel_math_command();
        }
        match c {
            cmd::LETTER | cmd::OTHER_CHAR | cmd::SPACER => {
                let font = self.cint(crate::fields::cell::FONT)?;
                self.skel_char(self.cur.chr.cast_unsigned(), font)?;
                self.skel_text()?;
                Ok(true)
            }
            cmd::CHAR_GIVEN | cmd::EX_SPACE | cmd::NO_BOUNDARY | cmd::ITAL_CORR => {
                self.skel_text()?;
                Ok(true)
            }
            cmd::CHAR_NUM => {
                self.scan_char_num()?;
                self.skel_text()?;
                Ok(true)
            }
            cmd::MATH_SHIFT if self.rd.aopen == 0 => self.skel_formula(),
            _ => Ok(false),
        }
    }

    /// Character `c` of the font in force left out: its width and, where it
    /// goes below the line, its depth noted on the paragraph.
    fn skel_char(&mut self, c: u32, font: i64) -> R<()> {
        if c >= 128 {
            return Ok(());
        }
        if self.sk_font.as_ref().is_none_or(|f| f.0 != font) {
            let known = self.sk_fonts.get(&font).cloned();
            let t = if let Some(t) = known {
                t
            } else {
                {
                    let mut t = [(0i32, 0i32); 128];
                    if let Ok(f) = u32::try_from(font) {
                        let mut view = crate::fonts::View::default();
                        self.add_font_metrics(&mut view, f)?;
                        for (c, x) in (0u32..).zip(t.iter_mut()) {
                            if let Some(d) = view.char_dims(f, c) {
                                *x = (d.width, d.depth);
                            }
                        }
                        // (a space, as wide as most)
                        t[32] = (t[usize::from(b'i')].0 + t[usize::from(b'i')].0 / 5, 0);
                    }
                    let t = std::rc::Rc::new(t);
                    self.sk_fonts.insert(font, t.clone());
                    t
                }
            };
            self.sk_font = Some((font, t));
        }
        let Some((_, t)) = self.sk_font.as_ref() else {
            return Ok(());
        };
        let (w, d) = t[c as usize];
        if let Some(l) = self.nest.iter_mut().rev().find(|l| l.owns)
            && l.mode == 102
        {
            let x = l.sk.get_or_insert_default();
            x.width += i64::from(w);
            if d > 0 {
                x.deep.push((x.width, d));
            }
        }
        Ok(())
    }

    /// The paragraph on top ends: a box as deep as its last line is likely
    /// to be, for the line made of what it holds.
    pub(crate) fn skel_par_end(&mut self) -> R<()> {
        let Some(t) = self
            .nest
            .iter_mut()
            .rev()
            .find(|l| l.owns)
            .filter(|l| l.mode == 102)
            .and_then(|l| l.sk.take())
        else {
            return Ok(());
        };
        let line = i64::from(self.ipar(crate::fields::Par::hsize)?).max(1);
        let from = (t.width - 1).max(0) / line * line;
        let depth = t
            .deep
            .iter()
            .rev()
            .take_while(|d| d.0 >= from)
            .map(|d| d.1)
            .max()
            .unwrap_or(0);
        let b = phitex_typeset::node::BoxNode {
            depth,
            ..Default::default()
        };
        let b = crate::nodes::encode_box(self.v, &b, &crate::nodes::Side::default());
        if let Some(lid) = self.nest.iter().rev().find(|l| l.owns).map(|l| l.lid) {
            self.append(lid, b);
        }
        Ok(())
    }

    /// Characters: something on the list, the ones after them read past.
    fn skel_text(&mut self) -> R<()> {
        let v = self.v;
        if let Some(l) = self.nest.last()
            && l.owns
            && l.list.is_empty()
        {
            let lid = l.lid;
            self.append(lid, crate::build::null_box(v, 0));
        }
        let font = self.cint(crate::fields::cell::FONT)?;
        while self.fast_char() {
            self.skel_char(self.cur.chr.cast_unsigned(), font)?;
        }
        // (a macro's text: its characters)
        while let Some(l) = self.input.levels.last_mut()
            && l.kind == kind::TOKS
            && l.a < l.b
            && let t = self.input.arena.at(l.a)
            && matches!(t.cat(), Some(cmd::LETTER | cmd::OTHER_CHAR | cmd::SPACER))
        {
            l.a += 1;
            self.skel_char(t.chr(), font)?;
        }
        Ok(())
    }

    /// `$` in a paragraph: the formula left out, where the math fonts of
    /// the size in force are the ones set and nothing in it has an effect.
    fn skel_formula(&mut self) -> R<bool> {
        let (a, b) = (
            self.skel_meaning("glb@currsize")?,
            self.skel_meaning("f@size")?,
        );
        if a.is_none() || a != b {
            return Ok(false);
        }
        let first = self.cur.tok;
        let mut got: Vec<Tok> = Vec::new();
        let mut depth = 0i32;
        loop {
            let t = self.get_token_tok();
            self.ck()?;
            got.push(t);
            match t.cat() {
                Some(1) => depth += 1,
                Some(2) => depth -= 1,
                Some(3) if depth <= 0 => {
                    // (`$$`: a display)
                    if got.len() == 1 {
                        break;
                    }
                    self.skel_text()?;
                    return Ok(true);
                }
                _ => {}
            }
            if got.len() > 4000 || depth < 0 || !Self::skel_harmless(t) {
                break;
            }
        }
        self.skel_put_back(&got);
        self.set_cur(first)?;
        Ok(false)
    }

    pub(crate) fn skel_meaning(&mut self, name: &str) -> R<Option<ValueId>> {
        match self.mean_loc(Tok::cs(name)) {
            Some(l) => self.get_loc(l),
            None => Ok(None),
        }
    }

    fn skel_put_back(&mut self, got: &[Tok]) {
        if !got.is_empty() {
            let r = self.input.arena.alloc(got);
            self.input.push_toks(r, ty::BACKED_UP);
        }
    }

    /// Whether leaving `t` out with the text around it loses nothing
    /// known: no command known to have an effect, no macro not seen yet.
    fn skel_harmless(t: Tok) -> bool {
        let Some(n) = t.as_cs() else {
            return true;
        };
        if EFFECTS.contains(&n.name()) {
            return false;
        }
        let seen = LEARNED.with_borrow(|l| {
            if l.run.contains(&t) {
                Some(false)
            } else if l.skip.contains(&t) {
                Some(true)
            } else {
                None
            }
        });
        if let Some(x) = seen {
            return x;
        }
        // (in a formula a macro is its symbols; a document's own command
        // seen nowhere else is run once)
        true
    }

    /// A command of a formula that only makes noads.
    fn skel_math_command(&mut self) -> R<bool> {
        if self.xe {
            return Ok(false);
        }
        match self.cur.cmd {
            cmd::LETTER
            | cmd::OTHER_CHAR
            | cmd::SPACER
            | cmd::CHAR_GIVEN
            | cmd::MATH_GIVEN
            | cmd::LIMIT_SWITCH
            | cmd::SUB_MARK
            | cmd::SUP_MARK
            | cmd::MATH_STYLE
            | cmd::NON_SCRIPT
            | cmd::MATH_COMP
            | cmd::NO_BOUNDARY
            | cmd::EX_SPACE => Ok(true),
            cmd::LEFT_BRACE => {
                let md = self.mode()?;
                self.open_group(&md, group::SIMPLE, Vec::new())?;
                Ok(true)
            }
            cmd::CHAR_NUM => {
                self.scan_char_num()?;
                Ok(true)
            }
            cmd::MATH_CHAR_NUM if self.cur.chr == 0 => {
                self.scan_fifteen_bit_int()?;
                Ok(true)
            }
            cmd::DELIM_NUM if self.cur.chr == 0 => {
                self.scan_twenty_seven_bit_int()?;
                Ok(true)
            }
            cmd::MATH_ACCENT => {
                self.scan_fifteen_bit_int()?;
                Ok(true)
            }
            cmd::RADICAL => {
                self.scan_delimiter(true)?;
                Ok(true)
            }
            cmd::LEFT_RIGHT => {
                self.scan_delimiter(false)?;
                Ok(true)
            }
            cmd::MATH_CHOICE => {
                // (the four, balanced, unread)
                for _ in 0..4 {
                    self.scan_left_brace()?;
                    let mut depth = 1;
                    while depth > 0 && self.rd.halt.is_none() && !self.rd.eof {
                        let t = self.get_token_tok();
                        self.ck()?;
                        match t.cat() {
                            Some(1) => depth += 1,
                            Some(2) => depth -= 1,
                            _ => {}
                        }
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    // ---------------------------------------------------- macros learned

    /// A macro called where a command begins.
    fn skel_call(&mut self) -> R<bool> {
        let t = self.cur.tok;
        let own = LEARNED.with_borrow_mut(|l| {
            *l.names.entry(t).or_insert_with(|| {
                t.as_cs().is_some_and(|n| {
                    !n.name().is_empty() && n.name().chars().all(|c| c.is_ascii_alphabetic())
                })
            })
        });
        if !own || self.in_skip || self.interp.is_some() || self.rd.aopen != 0 {
            return Ok(false);
        }
        let m = self.mode_m()?.abs();
        let place = match m {
            1 => 1,
            203 => 3,
            _ => 2 + 2 * u8::from(!self.skel_quiet()),
        };
        if place == 4 {
            return Ok(false);
        }
        let font = if place == 1 {
            0
        } else {
            self.cint(crate::fields::cell::FONT)?
        };
        let key = (t, place, font);
        if t.as_cs().is_some_and(|n| n.name() == "verb") {
            // (once as written in each font: the font it takes)
            if place == 1 || !LEARNED.with_borrow_mut(|l| l.verb.insert(font)) {
                return self.skel_verb(place);
            }
            return Ok(false);
        }
        let know = LEARNED.with_borrow(|l| l.know.get(&key).cloned());
        if matches!(know, None | Some(Know::Learning { .. })) && !self.skel_source_level() {
            return Ok(false);
        }
        match know {
            Some(Know::Run) => Ok(false),
            Some(Know::Text) => {
                self.back_cur();
                let md = self.mode()?;
                self.new_graf(&md, true)?;
                Ok(true)
            }
            Some(Know::Skip { shape, left }) => self.skel_skip(key, shape, &left),
            Some(Know::Learning { defs, .. }) => {
                let mut before = Vec::with_capacity(defs.len());
                for f in defs {
                    let l = self.loc_of(f);
                    before.push((f, self.get_loc(l)?));
                }
                self.skel_watch(key, before);
                Ok(false)
            }
            None => {
                self.skel_watch(key, Vec::new());
                Ok(false)
            }
        }
    }

    fn skel_watch(&mut self, key: Key, before: Vec<(Field, Option<ValueId>)>) {
        self.input.pop_spent();
        let from = self.input.levels.last().map(|l| {
            let i = self.input.levels.len() - 1;
            if l.kind == kind::LINE {
                (i, l.kind, l.a, self.input.line(*l).loc)
            } else {
                (i, l.kind, l.b, l.a as usize)
            }
        });
        self.sk_watch.push(Watch {
            key,
            depth: self.input.levels.len(),
            nest: self.nest.len(),
            conds: self.conds.len(),
            stamp: self.st.stamp(),
            mark: self.st.write_mark(),
            from,
            before,
        });
    }

    /// Where a command begins: the calls whose expansion is read to its
    /// end, looked at.
    pub(crate) fn skel_ended(&mut self) {
        while let Some(w) = self.sk_watch.last() {
            self.input.pop_spent();
            let n = self.input.levels.len();
            let peeked =
                self.input.levels.last().is_some_and(|l| {
                    l.kind == kind::TOKS && l.ty == ty::BACKED_UP && l.b - l.a == 1
                });
            let over = n < w.depth || n == w.depth && !peeked || peeked && n <= w.depth + 1;
            // (a call that ended a group or a list it did not begin is
            // over too)
            if !over && self.nest.len() >= w.nest {
                return;
            }
            let w = self.sk_watch.pop().expect("a watch");
            self.skel_verdict(&w, peeked);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn skel_verdict(&mut self, w: &Watch, peeked: bool) {
        let v = self.v;
        let began = self.nest.len() == w.nest + 1
            && w.key.1 == 1
            && self
                .nest
                .last()
                .is_some_and(|l| l.group == 0 && l.mode == 102);
        let set = |k: Know| {
            LEARNED.with_borrow_mut(|l| {
                match &k {
                    Know::Run => {
                        l.run.insert(w.key.0);
                    }
                    Know::Skip { .. } => {
                        l.skip.insert(w.key.0);
                    }
                    _ => {}
                }
                l.know.insert(w.key, k);
            });
        };
        if began {
            set(Know::Text);
            return;
        }
        if self.nest.len() != w.nest || self.conds.len() != w.conds || w.key.1 == 1 {
            set(Know::Run);
            return;
        }
        let shape = self.skel_shape(w, peeked);
        let defs = self.st.written_since(w.mark, w.stamp);
        let mut fields = Vec::with_capacity(defs.len());
        let mut left: FxHashMap<Field, Leaves> = FxHashMap::default();
        for (loc, local) in defs {
            let x = self.st.id_of(loc, v);
            let f = self.loc_field(loc);
            fields.push(f);
            let global = !local;
            match w.before.iter().find(|b| b.0 == f) {
                Some(&(_, y)) if x == y => {}
                Some(&(_, y)) => {
                    let int = |z: Option<ValueId>| z.and_then(|z| v.as_int(z));
                    left.insert(
                        f,
                        match (int(y), int(x)) {
                            (Some(a), Some(b)) => Leaves::Step(b - a, global),
                            _ => Leaves::Value(x, global),
                        },
                    );
                }
                // (defined for the first time seen: taken as a value left)
                None => {
                    left.insert(f, Leaves::Value(x, global));
                }
            }
        }
        LEARNED.with_borrow_mut(|l| {
            let e = l.know.entry(w.key).or_insert(Know::Learning {
                n: 0,
                misses: 0,
                shape: None,
                defs: Vec::new(),
                left: None,
            });
            let Know::Learning {
                n,
                misses,
                shape: s0,
                defs: d0,
                left: l0,
            } = e
            else {
                return;
            };
            let Some(shape) = shape else {
                *misses += 1;
                if *misses > 4 {
                    *e = Know::Run;
                    l.run.insert(w.key.0);
                }
                return;
            };
            let shape = match *s0 {
                Some(s) if s.groups != shape.groups => {
                    *e = Know::Run;
                    l.run.insert(w.key.0);
                    return;
                }
                Some(s) => Shape {
                    star: s.star || shape.star,
                    opts: s.opts || shape.opts,
                    groups: s.groups,
                },
                None => shape,
            };
            *s0 = Some(shape);
            *n += 1;
            // (the first call seen says what to note before the next)
            let known = !w.before.is_empty() || (*n > 1 && d0.is_empty());
            for f in fields {
                if !d0.contains(&f) {
                    d0.push(f);
                }
            }
            if d0.is_empty() {
                let k = Know::Skip {
                    shape,
                    left: Vec::new(),
                };
                *e = k;
                l.skip.insert(w.key.0);
                return;
            }
            if !known {
                return;
            }
            let Some(old) = l0.replace(left.clone()) else {
                // (every field it defined left as it was)
                if left.is_empty() {
                    *e = Know::Skip {
                        shape,
                        left: Vec::new(),
                    };
                    l.skip.insert(w.key.0);
                }
                return;
            };
            let mut out: Vec<(Field, Leaves)> = Vec::new();
            for (f, x) in &left {
                match old.get(f) {
                    Some(y) if y == x => out.push((*f, *x)),
                    _ => out.push((*f, Leaves::Varies)),
                }
            }
            for f in old.keys() {
                if !left.contains_key(f) {
                    out.push((*f, Leaves::Varies));
                }
            }
            // (a value of its arguments' or of the calls before: run)
            if out.iter().any(|x| x.1 == Leaves::Varies) {
                *e = Know::Run;
                l.run.insert(w.key.0);
                l.skip.remove(&w.key.0);
                return;
            }
            *e = Know::Skip { shape, left: out };
            l.skip.insert(w.key.0);
        });
    }

    /// The arguments a watched call read, from where it stood to here.
    fn skel_shape(&mut self, w: &Watch, peeked: bool) -> Option<Shape> {
        let (i, k, a, from) = w.from?;
        let n = self.input.levels.len();
        // (its list read to its end is gone: it took all of it)
        let chars: Vec<char> = if k == kind::LINE {
            let l = *self.input.levels.get(i)?;
            if l.kind != kind::LINE || l.a != a {
                return None;
            }
            let line = self.input.line(l);
            let mut out = Vec::new();
            let mut j = from;
            let end = line.loc.min(line.buf.len());
            while j < end {
                let c = char::from_u32(line.buf[j]).unwrap_or('?');
                if c == '\\' {
                    j += 2;
                    out.push('\u{1}');
                    continue;
                }
                out.push(c);
                j += 1;
            }
            out
        } else if k == kind::TOKS {
            let to = match self.input.levels.get(i) {
                Some(l) if l.kind == kind::TOKS && l.b == a => l.a,
                Some(_) if n > w.depth => return None,
                _ => a,
            };
            // (its tokens may be gone from the arena)
            if to as usize > self.input.arena.len() || from > to as usize {
                return None;
            }
            (u32::try_from(from).ok()?..to)
                .map(|j| {
                    let t = self.input.arena.at(j);
                    match t.cat() {
                        Some(1) => '{',
                        Some(2) => '}',
                        Some(_) => char::from_u32(t.chr()).unwrap_or('?'),
                        None => '\u{1}',
                    }
                })
                .collect()
        } else {
            return None;
        };
        let mut s = Shape::default();
        let mut j = 0;
        let skip = |j: &mut usize| {
            while chars.get(*j).is_some_and(|c| c.is_whitespace()) {
                *j += 1;
            }
        };
        let last = chars.len().saturating_sub(usize::from(peeked));
        skip(&mut j);
        if j < last && chars.get(j) == Some(&'*') {
            s.star = true;
            j += 1;
        }
        loop {
            skip(&mut j);
            let close = match chars.get(j) {
                Some('[') if s.groups == 0 && j < last => ']',
                Some('{') if j < last => '}',
                _ => break,
            };
            let mut depth = 0i32;
            loop {
                let c = *chars.get(j)?;
                j += 1;
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
                if c == close && depth == 0 {
                    break;
                }
            }
            if close == ']' {
                s.opts = true;
            } else {
                s.groups += 1;
            }
        }
        skip(&mut j);
        // (all of it understood)
        (j >= last).then_some(s)
    }

    /// A call left out: its arguments read past, what it leaves put.
    fn skel_skip(&mut self, key: Key, shape: Shape, left: &[(Field, Leaves)]) -> R<bool> {
        let bad = LEARNED.with_borrow(|l| {
            left.iter()
                .any(|(f, x)| *x == Leaves::Varies && l.live.contains(f))
        });
        if bad {
            LEARNED.with_borrow_mut(|l| {
                l.know.insert(key, Know::Run);
                l.run.insert(key.0);
                l.skip.remove(&key.0);
            });
            return Ok(false);
        }
        let first = self.cur.tok;
        let mut got: Vec<Tok> = Vec::new();
        let mut groups = shape.groups;
        let mut star = shape.star;
        let mut ok = true;
        while groups > 0 || star || shape.opts {
            let t = self.get_token_tok();
            self.ck()?;
            got.push(t);
            if t.cat() == Some(cmd::SPACER) {
                continue;
            }
            let ch = |c: char| t.cat() == Some(12) && t.chr() == u32::from(c);
            if star && ch('*') {
                star = false;
                continue;
            }
            let opt = shape.opts && groups == shape.groups && ch('[');
            if !opt && groups == 0 {
                // (what is after the call)
                let k = got
                    .iter()
                    .rposition(|t| t.cat() != Some(cmd::SPACER))
                    .unwrap_or(0);
                let from = got[..k]
                    .iter()
                    .rposition(|t| t.cat() != Some(cmd::SPACER))
                    .map_or(0, |i| i + 1);
                let rest = got.split_off(from);
                self.skel_put_back(&rest);
                break;
            }
            star = false;
            if t.cat() == Some(1) || opt {
                let mut depth = i32::from(!opt);
                loop {
                    let t = self.get_token_tok();
                    self.ck()?;
                    got.push(t);
                    match t.cat() {
                        Some(1) => depth += 1,
                        Some(2) => depth -= 1,
                        _ => {}
                    }
                    if depth < 0 || got.len() > 20_000 || !self.skel_known(t)? {
                        ok = false;
                        break;
                    }
                    if depth == 0 && (!opt || t.cat() == Some(12) && t.chr() == u32::from(']')) {
                        break;
                    }
                }
                if !ok {
                    break;
                }
            }
            if !opt {
                groups -= 1;
            }
        }
        if !ok {
            self.skel_put_back(&got);
            self.set_cur(first)?;
            return Ok(false);
        }
        let v = self.v;
        for &(f, x) in left {
            let loc = self.loc_of(f);
            match x {
                Leaves::Value(x, global) => self.set_loc(loc, Entry::raw(x), global),
                Leaves::Step(d, global) => {
                    let y = self.get_loc(loc)?.map_or(0, |y| int_of(v, y));
                    self.set_loc(loc, Entry::raw(Some(v.int(y + d))), global);
                }
                Leaves::Varies => {}
            }
        }
        if key.1 == 2 {
            let font = self.cint(crate::fields::cell::FONT)?;
            for t in got {
                if matches!(t.cat(), Some(cmd::LETTER | cmd::OTHER_CHAR | cmd::SPACER)) {
                    self.skel_char(t.chr(), font)?;
                }
            }
            self.skel_text()?;
        }
        Ok(true)
    }

    /// As [`Run::skel_harmless`], for an argument: a macro not seen yet
    /// is not left out.
    fn skel_known(&mut self, t: Tok) -> R<bool> {
        if !Self::skel_harmless(t) {
            return Ok(false);
        }
        let Some(n) = t.as_cs() else {
            return Ok(true);
        };
        let seen = LEARNED.with_borrow(|l| l.skip.contains(&t));
        if seen || !n.name().chars().all(|c| c.is_ascii_alphabetic()) {
            return Ok(true);
        }
        Ok(!matches!(self.mean_of(t)?, Mean::Macro(_)))
    }

    /// `\verb` and its text.
    fn skel_verb(&mut self, place: u8) -> R<bool> {
        let Some(l) = self.input.levels.last().copied() else {
            return Ok(false);
        };
        if l.kind != kind::LINE {
            return Ok(false);
        }
        let line = self.input.line(l);
        let mut i = line.loc;
        if line.buf.get(i) == Some(&u32::from(b'*')) {
            i += 1;
        }
        let Some(&d) = line.buf.get(i) else {
            return Ok(false);
        };
        let Some(k) = line.buf[i + 1..].iter().position(|&c| c == d) else {
            return Ok(false);
        };
        if place == 1 {
            self.back_cur();
            let md = self.mode()?;
            self.new_graf(&md, true)?;
            return Ok(true);
        }
        let line = self.input.line_mut(l);
        line.loc = i + k + 2;
        line.state = crate::input::MID_LINE;
        self.skel_text()?;
        Ok(true)
    }
}
