//! The skeleton as one run over the document's whole body
//! (docs/spec-skeleton.md part A): the pieces' texts read one after another
//! into one state table, no piece's state loaded, published or carried to
//! the next. Where a piece begins ([`Expect`]) the state is what that piece
//! is predicted to read, and what changed since the piece before is given
//! ([`Boundary::delta`]).

use std::rc::Rc;

use phitex_defuse::{Field, FxHashMap, ValueId};

use crate::build::{MAIN_LAST, MAIN_PD, MAIN_SF, MAIN_SINCE, MainTail};
use crate::input::kind;
use crate::run::{Halt, R, Run};
use crate::skelrun::Place;

/// A text piece the document was cut into, in order.
pub(crate) struct Source {
    pub node: u64,
    pub args: Vec<ValueId>,
    /// Its place among the pieces that run ([`Feed::expect`]), if it does.
    pub at: Option<usize>,
}

/// Where a piece that runs begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Expect {
    /// With its text.
    Text,
    /// Where the piece before it ended: the rest of its input, that many
    /// groups open, the last so many the piece's own.
    Rest(Option<Place>, usize, usize),
}

/// The state where a piece begins.
#[derive(Default)]
pub(crate) struct Boundary {
    pub at: usize,
    /// The values of the fields asked for ([`Feed::want`]).
    pub values: Vec<Option<ValueId>>,
    /// The same inside the piece's own groups, where it has any.
    pub inner: Vec<Option<ValueId>>,
    /// The groups open, outermost first.
    pub groups: Vec<i64>,
    /// What changed since the boundary before.
    pub delta: Vec<(Field, Option<ValueId>)>,
    /// When, from the run's start.
    pub ns: u64,
}

/// A field's value.
type Told1 = (Field, Option<ValueId>);

/// What is told of a piece ([`Feed::tell`]).
pub(crate) enum Told {
    /// It begins, these fields changed since something was told.
    Begins(usize, Vec<Told1>),
    /// The piece before it reads its text.
    Taken(usize),
    /// At the place of that name: the fields changed since something was
    /// told, what a rest that begins there reads otherwise.
    Here(ValueId, Vec<Told1>, Vec<Told1>),
}

/// The skeleton's input and what it gives.
pub(crate) struct Feed<'a> {
    pub texts: Vec<Source>,
    pub next: usize,
    pub expect: Rc<Vec<Expect>>,
    /// The first piece not begun yet.
    pub due: usize,
    /// A piece whose text was read into while a command scanned.
    pending: Option<usize>,
    /// For the report: the fields each piece read.
    pub want: Option<Rc<Vec<Vec<Field>>>>,
    pub out: Vec<Boundary>,
    /// The pieces' nodes (a field may name the node it was defined by).
    nodes: Vec<u64>,
    /// The groups open since before the piece being run began.
    floor: usize,
    /// The last place told of.
    last: Option<ValueId>,
    /// Who is told of each piece as it begins, if anyone; then `out` is
    /// not kept.
    pub tell: Option<Box<dyn Fn(Told) + 'a>>,
    /// The main list as it stands.
    tail: MainTail,
    t0: std::time::Instant,
}

impl<'a> Feed<'a> {
    pub(crate) fn new(
        texts: Vec<Source>,
        expect: Rc<Vec<Expect>>,
        want: Option<Rc<Vec<Vec<Field>>>>,
        nodes: Vec<u64>,
    ) -> Feed<'a> {
        Feed {
            texts,
            next: 0,
            expect,
            due: 0,
            pending: None,
            want,
            out: Vec::new(),
            nodes,
            floor: 0,
            last: None,
            tell: None,
            tail: MainTail::START,
            t0: std::time::Instant::now(),
        }
    }

    /// The piece being run.
    pub(crate) fn node(&self) -> Option<u64> {
        self.nodes.get(self.due.checked_sub(1)?).copied()
    }
}

impl Run<'_, '_> {
    /// The body run from its first piece to its end.
    pub(crate) fn skel_all(&mut self) -> R<()> {
        self.top = true;
        self.doc = true;
        // (a text that may have pictures, a package of theirs loaded, has no
        // guide: it would end at the first (`Run::skel_pic`), and the text
        // held for it till then has lost more than it gains. Grail's, ended
        // at its 55th piece of 400, cost 0.7 s of 5.6)
        if self.feed.as_ref().is_some_and(|f| f.tell.is_some())
            && !crate::exec::env_flag!("PHITEX_GUIDE_PICS")
        {
            for p in crate::pic::PICS {
                if self.skel_meaning(p)?.is_some() {
                    return Err(Halt::Cut);
                }
            }
        }
        let v = self.v;
        // (the main list as the text before left it)
        let (last, since, _) = MainTail::of_last(
            v,
            self.cx.read(v.field(MAIN_LAST))?,
            self.cx.read(v.field(MAIN_SINCE))?,
        );
        let int = |x: Option<ValueId>, d: i32| {
            x.map_or(d, |x| i32::try_from(crate::val::int_of(v, x)).unwrap_or(d))
        };
        let pd = int(self.cx.read(v.field(MAIN_PD))?, MainTail::START.pd);
        let sf = int(self.cx.read(v.field(MAIN_SF))?, 1000);
        if let Some(f) = self.feed.as_mut() {
            f.tail = MainTail {
                last,
                since,
                sf,
                pd,
            };
        }
        loop {
            while self.has_input() {
                if self.input.arena.len() > self.input.compact_at.max(crate::input::ARENA_COMPACT) {
                    self.input.compact();
                    // (their places in the arena are gone)
                    self.sk_watch.clear();
                }
                if self.feed.as_ref().is_some_and(|f| f.pending.is_some()) {
                    self.skel_pending();
                }
                self.begin_command();
                let open = self.nest.len();
                if self.skel_line_due() {
                    self.skel_rest();
                }
                if self.skel_file_line() {
                    self.skel_here_told();
                }
                self.command()?;
                self.mark.active = false;
                if self.rd.claim_rest {
                    return Ok(());
                }
                if self.nest.len() < open {
                    if let Some(f) = self.feed.as_mut() {
                        let open = self.nest.iter().filter(|l| l.group != 0).count();
                        f.floor = f.floor.min(open);
                    }
                    self.skel_rest();
                    self.skel_here_told();
                }
            }
            self.csname_force()?;
            self.skel_rest();
            if !self.skel_pull(true)? {
                return Ok(());
            }
        }
    }

    /// The next piece's text put after the input; `bare`: nothing of the
    /// input is left.
    pub(crate) fn skel_pull(&mut self, bare: bool) -> R<bool> {
        let Some(f) = self.feed.as_mut() else {
            return Ok(false);
        };
        let Some(s) = f.texts.get(f.next) else {
            self.muts += 1;
            self.rd.eof = true;
            self.doc_ended = true;
            return Ok(false);
        };
        let (node, args, at) = (s.node, s.args.clone(), s.at);
        f.next += 1;
        self.sk_since = self.cmds + self.exps;
        if let Some(at) = at {
            // (the pieces before it not met: passed)
            f.due = f.due.max(at);
            f.pending = Some(at);
        }
        let args = self.resolve_units(&args)?;
        let mut segs = crate::run::decode_segs(self.v, &args);
        if let Some(st) = self.cut_state.take()
            && let Some(crate::input::Seg::Line(l)) = segs.first_mut()
            && !l.starts
        {
            l.state = st;
        }
        crate::run::own_lines(&mut segs, crate::run::lines_owner(self.v, node, &args));
        self.input.append_text(segs);
        if bare {
            self.skel_boundary_pending();
        }
        Ok(true)
    }

    /// A command begins after one that read into the next piece's text:
    /// the piece begins here where at most a token of it was looked at.
    fn skel_pending(&mut self) {
        // (the lists above the line: at most the token put back)
        let left = self
            .input
            .levels
            .iter()
            .rev()
            .take_while(|l| match l.kind {
                kind::TOKS => true,
                kind::LINE => !self.input.line(**l).has_more(),
                _ => false,
            })
            .filter(|l| l.kind == kind::TOKS && l.a < l.b)
            .count();
        if left <= 1 {
            self.skel_boundary_pending();
        } else if let Some(f) = self.feed.as_mut()
            && let Some(at) = f.pending.take()
            && let Some(t) = &f.tell
        {
            t(Told::Taken(at));
        }
    }

    fn skel_boundary_pending(&mut self) {
        if let Some(at) = self.feed.as_mut().and_then(|f| f.pending.take()) {
            self.skel_boundary(at);
        }
    }

    /// What a page's output routine leaves, as far as the text sees it.
    fn skel_fired(&mut self) {
        let v = self.v;
        for (name, empty) in [("@currlist", true), ("@freelist", false)] {
            let Some(l) = self.mean_loc(crate::val::Tok::cs(name)) else {
                continue;
            };
            if !self.st.defined_after(l, 0) {
                continue;
            }
            let f = self.loc_field(l);
            let x = if empty {
                self.mean_loc(crate::val::Tok::cs("@empty"))
                    .and_then(|e| self.get_loc(e).ok().flatten())
            } else {
                self.cx.read(f).ok().flatten()
            };
            if x.is_some() && self.st.id_of(l, v) != x {
                self.set_loc(l, crate::state::Entry::raw(x), true);
            }
        }
    }

    /// Whether the next piece may begin at any place in a line.
    fn skel_line_due(&self) -> bool {
        self.feed.as_ref().is_some_and(
            |f| matches!(f.expect.get(f.due), Some(Expect::Rest(Some(p), ..)) if p.toks == 0),
        ) && self
            .input
            .levels
            .last()
            .is_none_or(|l| l.kind != kind::TOKS || l.a >= l.b)
    }

    /// A file's `line` is read next: the piece that begins with it begins
    /// where the command reading it stops.
    pub(crate) fn skel_line(&mut self, line: &crate::input::Line) {
        let Some((file, at, _)) = line.origin else {
            return;
        };
        let Some(f) = self.feed.as_mut() else { return };
        if f.pending.is_some() {
            return;
        }
        let due = f.due;
        if let Some(i) = (due..due + 6).find(|&i| {
            matches!(f.expect.get(i), Some(&Expect::Rest(Some(p), ..)) if p.begins_line(file, at))
        }) {
            f.due = i;
            f.pending = Some(i);
        }
    }

    /// Whether a line of a file the text reads is read next.
    fn skel_file_line(&self) -> bool {
        self.feed.as_ref().is_some_and(|f| f.tell.is_some())
            && self.input.levels.last().is_some_and(|l| match l.kind {
                kind::TOKS => false,
                kind::LINE => {
                    let s = self.input.line(*l);
                    // (or this one has ended: the next is read by the
                    // command that begins it)
                    (s.loc == 0 || !s.has_more())
                        && self.input.levels.iter().any(|l| l.kind == kind::FILE)
                }
                _ => true,
            })
    }

    /// Whether the next piece's text was read into and it has not begun.
    pub(crate) fn skel_pulled(&self) -> bool {
        self.feed.as_ref().is_some_and(|f| f.pending.is_some())
    }

    /// Where a piece may have ended (a candidate, a group's close, the
    /// text's end): the next piece begins here where it is the rest of
    /// this input.
    pub(crate) fn skel_rest(&mut self) {
        if crate::exec::env_flag!("PHITEX_SKEL_TRACE")
            && let Some(f) = self.feed.as_ref()
            && let Some(&Expect::Rest(Some(p), groups, own)) = f.expect.get(f.due)
        {
            eprintln!(
                "skel-trace: due {} {p:?} groups {groups} own {own}; here {:?} groups {} lists {} conds {} | {}",
                f.due,
                self.skel_here(),
                self.nest.iter().filter(|l| l.group != 0).count(),
                self.nest.iter().filter(|l| l.owns).count(),
                self.conds.len(),
                self.trace_context().chars().take(200).collect::<String>()
            );
        }
        let open = self.nest.iter().filter(|l| l.group != 0).count();
        loop {
            let Some(f) = self.feed.as_ref() else { return };
            let due = f.due;
            // (the next, or one soon after it whose line is this one: those
            // between were not seen begin)
            let at = (due..due + 6).find(|&i| match f.expect.get(i) {
                Some(&Expect::Rest(Some(p), groups, _)) => {
                    groups == open && (i == due || p.on_a_line()) && self.skel_at(p)
                }
                _ => false,
            });
            let Some(at) = at else { return };
            self.skel_boundary(at);
        }
    }

    /// Piece `at` begins here.
    fn skel_boundary(&mut self, at: usize) {
        self.sk_since = self.cmds + self.exps;
        self.skel_fold();
        let Some(mut f) = self.feed.take() else {
            return;
        };
        f.due = at + 1;
        let mut delta = self.skel_delta();
        if f.tell.is_some() {
            let depth = self.nest.iter().filter(|l| l.group != 0).count();
            f.floor = depth;
            self.skel_kept(&f, &mut delta);
            if let Some(t) = &f.tell {
                t(Told::Begins(at, delta));
            }
            self.feed = Some(f);
            return;
        }
        // (its own groups' bindings are its own: it reads those outside)
        let own = match f.expect.get(at) {
            Some(&Expect::Rest(_, _, k)) => k,
            _ => 0,
        };
        let below = (own > 0)
            .then(|| {
                self.nest
                    .iter()
                    .filter(|l| l.group != 0)
                    .nth_back(own - 1)
                    .map(|l| l.save_base)
            })
            .flatten();
        let values = f
            .want
            .as_ref()
            .and_then(|w| w.get(at))
            .map(|fs| fs.iter().map(|&g| self.skel_value(&f, g, below)).collect())
            .unwrap_or_default();
        let inner = match f.want.as_ref().and_then(|w| w.get(at)) {
            Some(fs) if below.is_some() => {
                fs.iter().map(|&g| self.skel_value(&f, g, None)).collect()
            }
            _ => Vec::new(),
        };
        let mut groups: Vec<i64> = self
            .nest
            .iter()
            .filter(|l| l.group != 0)
            .map(|l| l.group)
            .collect();
        groups.truncate(groups.len() - own.min(groups.len()));
        f.out.push(Boundary {
            at,
            values,
            inner,
            groups,
            delta,
            ns: u64::try_from(f.t0.elapsed().as_nanos()).unwrap_or(u64::MAX),
        });
        self.feed = Some(f);
    }

    /// What changed since this was last asked: each location written since,
    /// its value now.
    fn skel_delta(&mut self) -> Vec<Told1> {
        let v = self.v;
        let written = self.st.take_written(!self.sk_watch.is_empty());
        let mut delta = Vec::with_capacity(written.len() + 8);
        for &l in &written {
            let g = self.loc_field(l);
            // (a group's close gave back what the run never read: as it
            // stood before the text)
            let x = if self.st.load_state(l) == 0 {
                self.cx.read(g).ok().flatten()
            } else {
                self.st.id_of(l, v)
            };
            // (cleared: what a field never defined reads as)
            delta.push((g, x.filter(|&x| x != ValueId::UNIT)));
        }
        delta
    }

    /// A place where a piece may be cut and its rest begin, or where a
    /// file's piece begins: the state told under its name.
    fn skel_here_told(&mut self) {
        let Some(f) = self.feed.as_ref().filter(|f| f.tell.is_some()) else {
            return;
        };
        if self.nest.iter().any(|l| l.owns) {
            return;
        }
        let v = self.v;
        let next = f
            .texts
            .get(f.next)
            .and_then(|s| s.args.first())
            .and_then(|&a| crate::skelrun::place_of_text(v, a));
        let Some(key) = self.skel_here().and_then(|p| p.key(v, next)) else {
            return;
        };
        if f.last == Some(key) {
            return;
        }
        self.skel_fold();
        let Some(mut f) = self.feed.take() else {
            return;
        };
        f.last = Some(key);
        let open = self.nest.iter().filter(|l| l.group != 0).count();
        f.floor = f.floor.min(open);
        let delta = self.skel_delta();
        let mut over = Vec::new();
        self.skel_kept(&f, &mut over);
        let below = self
            .nest
            .iter()
            .filter(|l| l.group != 0)
            .nth(f.floor)
            .map(|l| l.save_base);
        if let Some(b) = below {
            let mut ls = self.st.saved_locs(b);
            ls.sort_unstable();
            ls.dedup();
            for l in ls {
                let g = self.loc_field(l);
                let x = self.skel_value(&f, g, below);
                over.push((g, x.filter(|&x| x != ValueId::UNIT)));
            }
        }
        if let Some(t) = &f.tell {
            t(Told::Here(key, delta, over));
        }
        self.feed = Some(f);
    }

    /// The main list's end, which the run holds as its own. (Not the
    /// innermost group and its `\\aftergroup` tokens: what a piece closes
    /// rests on them, and is the line's to say, `Trail::has`.)
    fn skel_kept(&self, f: &Feed<'_>, out: &mut Vec<Told1>) {
        for g in tail_fields(self.v) {
            out.push((g, tail_value(self.v, &f.tail, g).flatten()));
        }
    }

    /// Field `g` as it stands here, not recorded as read.
    fn skel_value(&mut self, f: &Feed<'_>, g: Field, below: Option<usize>) -> Option<ValueId> {
        let v = self.v;
        if let Some(x) = tail_value(v, &f.tail, g) {
            return x;
        }
        // (what the routine of a page inside the group left in it: a
        // `multicols`' `\vsize`)
        let vsize = self
            .ops
            .fields
            .get_at(v, self.cx.values_epoch(), "param:vsize");
        let below = below.filter(|_| g != vsize);
        // (a group's `\aftergroup` tokens: its level's, `Run::unsave_extras`)
        if g == self.ops.fields.get_at(v, self.cx.values_epoch(), "ag") {
            let groups: Vec<&crate::nest::Level> = self
                .nest
                .iter()
                .filter(|l| l.group != 0 && below.is_none_or(|b| l.save_base < b))
                .collect();
            if let Some((i, l)) = groups
                .iter()
                .enumerate()
                .rev()
                .find(|(_, l)| !l.ag.is_empty())
            {
                let mut xs = vec![v.int(i64::try_from(i + 1).unwrap_or(0))];
                xs.extend(l.ag.iter().map(|t| t.encode(v)));
                return Some(v.list(xs));
            }
        }
        let l = self.loc_of(g);
        if self.st.load_state(l) != 0 {
            if let Some(x) = below.and_then(|b| self.st.saved_value(l, b, v)) {
                return match x {
                    Some(x) => x,
                    None => self.cx.read(g).ok().flatten(),
                };
            }
            return self.st.id_of(l, v);
        }
        self.cx.read(g).ok().flatten()
    }

    /// The main list's end, for a read of it (`vlist:*`).
    #[allow(clippy::option_option)] // not the list's field; the field empty
    pub(crate) fn skel_tail(&self, g: Field) -> Option<Option<ValueId>> {
        tail_value(self.v, &self.feed.as_ref()?.tail, g)
    }

    /// A page-builder candidate: the main list's items folded into its end,
    /// and a piece that begins here.
    pub(crate) fn skel_candidate(&mut self) -> R<()> {
        if !self.at_outer()? {
            return Ok(());
        }
        let v = self.v;
        self.ins_pending.clear();
        self.st.take_page_params();
        // (the builder takes what was contributed)
        let m = v.list(vec![v.int(crate::nodes::T_BUILD_PAGE), v.int(0)]);
        self.contribute("items", v.seq_unit(v.list(vec![v.int(0), m])));
        self.skel_rest();
        self.skel_fold();
        self.skel_here_told();
        Ok(())
    }

    /// The run's contributions so far let go, the main list's end kept.
    fn skel_fold(&mut self) {
        if self.contribs.is_empty() {
            return;
        }
        let raw = self.own_outer_items();
        // (a penalty that makes the page builder fire: LaTeX's routine
        // takes the floats waiting, and gives their boxes back in time)
        if raw.iter().any(|&x| {
            crate::nodes::tag(self.v, x) == crate::nodes::T_PENALTY
                && crate::val::list_of(self.v, x)
                    .get(1)
                    .is_some_and(|&p| crate::val::int_of(self.v, p) <= -10_000)
        }) {
            self.skel_fired();
        }
        if let Some(f) = self.feed.as_mut() {
            f.tail = f.tail.after(self.v, &raw);
        }
        self.contribs.clear();
        self.kids.clear();
        self.line_fonts.clear();
    }
}

fn tail_fields(v: &phitex_defuse::Values) -> [Field; 4] {
    thread_local! {
        static NAMES: std::cell::RefCell<FxHashMap<u64, [Field; 4]>> = std::cell::RefCell::default();
    }
    NAMES.with_borrow_mut(|n| {
        *n.entry(v.instance())
            .or_insert_with(|| [MAIN_LAST, MAIN_SINCE, MAIN_PD, MAIN_SF].map(|x| v.field(x)))
    })
}

#[allow(clippy::option_option)]
fn tail_value(v: &phitex_defuse::Values, t: &MainTail, g: Field) -> Option<Option<ValueId>> {
    let [last, since, pd, sf] = tail_fields(v);
    if g == last {
        Some(Some(t.last_value()))
    } else if g == since {
        Some(Some(t.since_value(v)))
    } else if g == pd {
        Some(Some(v.int(i64::from(t.pd))))
    } else if g == sf {
        Some(Some(v.int(i64::from(t.sf))))
    } else {
        None
    }
}

/// The skeleton over `feed`, in the context of the body's first piece:
/// what it gave, and why it stopped early if it did.
pub(crate) fn run<'a>(
    cx: &mut phitex_defuse::Ctx<'a>,
    ops: &crate::run::Ops,
    feed: Feed<'a>,
) -> (Vec<Boundary>, u64, Option<String>) {
    let t0 = std::time::Instant::now();
    let mut r = Run::new(cx, ops);
    r.sk = true;
    r.st.log_writes();
    r.feed = Some(Box::new(feed));
    let res = r.skel_all();
    let ns = u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let why = match res {
        Ok(()) => None,
        Err(h) => Some(format!(
            "{} at {}: {}",
            match h {
                Halt::Stop(_) => "stop",
                Halt::Starve => "starve",
                Halt::Hole => "hole",
                Halt::Fatal => "fatal",
                Halt::Cut => "cut",
                Halt::Recut(_) => "recut",
            },
            r.where_now(),
            r.trace_context().chars().take(300).collect::<String>()
        )),
    };
    let out = r.feed.take().map(|f| f.out).unwrap_or_default();
    (out, ns, why)
}

/// The document's text run ahead of its pieces' own runs, what each will
/// begin with told to the evaluation (`Engine::set_guide`).
pub(crate) fn guide(
    g: &phitex_defuse::GuideCx<'_>,
    ops: &crate::run::Ops,
    pieces: &[phitex_defuse::NodeId],
) {
    crate::skelrun::forget();
    let texts = pieces
        .iter()
        .enumerate()
        .filter_map(|(at, n)| {
            Some(Source {
                node: n.raw(),
                args: g.eng.node_info(*n)?.args,
                at: Some(at),
            })
        })
        .collect();
    let expect = Rc::new(vec![Expect::Text; pieces.len()]);
    let nodes = pieces.iter().map(|n| n.raw()).collect();
    let mut feed = Feed::new(texts, expect, None, nodes);
    feed.tell = Some(Box::new(|t| {
        let n = |k: usize| u32::try_from(k).unwrap_or(u32::MAX);
        match t {
            Told::Begins(at, delta) => g.piece(n(at), &delta),
            Told::Taken(at) => g.claimed(n(at)),
            Told::Here(key, delta, over) => g.place(key, &delta, over),
        }
    }));
    let (_, ns, why) = g.with_ctx(|cx| run(cx, ops, feed));
    if crate::exec::env_flag!("PHITEX_STARTS_REPORT") {
        eprintln!(
            "guide: {:.1} ms{}",
            std::time::Duration::from_nanos(ns).as_secs_f64() * 1e3,
            why.map_or_else(String::new, |w| format!(", stopped: {w}"))
        );
    }
}

/// The name of the place a node placed by a piece begins at: a rest's, by
/// its continuation; a file's piece's, by its text.
#[allow(clippy::type_complexity)]
pub(crate) fn place_key(
    pieces: &[phitex_defuse::NodeId],
) -> Box<
    dyn Fn(&phitex_defuse::Engine, phitex_defuse::NodeId) -> Option<phitex_defuse::PlaceOf>
        + Send
        + Sync,
> {
    let at: FxHashMap<phitex_defuse::NodeId, usize> =
        pieces.iter().enumerate().map(|(i, &n)| (n, i)).collect();
    let pieces = pieces.to_vec();
    Box::new(move |eng, n| {
        let v = eng.values();
        let i = eng.node_info(n)?;
        // (`PHITEX_GUIDE_ONLY=pieces`: no start for one placed on the way;
        // `=text`: none for a picture, a measure)
        match crate::exec::env_str!("PHITEX_GUIDE_ONLY").as_deref() {
            Some("pieces") => return None,
            Some("text") if i.op == "pic" => return None,
            _ => {}
        }
        let p = match i.op {
            // (a picture reads what its parent does, `crate::pic`)
            "pic" => return Some(phitex_defuse::PlaceOf::Parent),
            "exec" => crate::skelrun::place_of_text(v, *i.args.first()?)?,
            "resume" => {
                let k = u32::try_from(crate::val::int_of(v, *i.args.get(2)?)).ok()?;
                let f = crate::pages::cont_field(v, *i.args.get(1)?, k);
                crate::skelrun::place_of(v, eng.value_reaching(n, f)?)?
            }
            _ => return None,
        };
        // (the text after the one it is in: the next its placer placed, of a
        // file read line by line, else the document's next)
        let next = || {
            let mut up = n;
            loop {
                if let Some(&k) = at.get(&up) {
                    let a = eng.node_info(*pieces.get(k + 1)?)?.args;
                    return crate::skelrun::place_of_text(v, *a.first()?);
                }
                let parent = eng.node_info(up)?.parent?;
                let after = eng
                    .placed_by(parent)
                    .into_iter()
                    .skip_while(|&x| x != up)
                    .skip(1)
                    .filter_map(|x| eng.node_info(x).filter(|x| x.op == "exec"))
                    .find_map(|x| crate::skelrun::place_of_text(v, *x.args.first()?));
                if let Some(p) = after.filter(|p| p.on_a_line() || p.of_a_file()) {
                    return Some(p);
                }
                up = parent;
            }
        };
        p.key(v, next()).map(phitex_defuse::PlaceOf::Key)
    })
}
