//! A costly call as a child node of the run that makes it.
//!
//! A run is one node: where one of its reads moves, all of it runs again,
//! and a run may hold tens of milliseconds of work that the read has
//! nothing to do with. `\end{document}` sorts a list of names and then
//! reads the `.aux` back; the last page's routine makes the document's
//! metadata after it has set the page's head. Here a macro's call without
//! arguments that took much work ([`HEAVY`]) in a run before is placed as
//! a child of the run, the way a picture is (`crate::pic`, whose node,
//! view of its parent, output and refusals these are): its text is the
//! call's name, it reads what the parent had bound before the call from
//! the parent and all else before the parent, and all it did is its
//! output, made the parent's where the call stands. The parent, run again,
//! takes the output where every binding the child read of it is as it was;
//! the child runs only when one of its own reads moved.
//!
//! What is learned here (which calls are costly, which of them stood) is
//! only where the work is cut: a call read inline and one taken from its
//! child leave the same.
//!
//! - **Which calls** ([`Calls`]): at a run's ticks ([`Run::note_calls`])
//!   the macros being read, each with the work done since it was first
//!   seen. A call most of whose work is one costly call inside it is not
//!   placed: that one is.
//! - **Only runs again, in an edit's evaluation**: a clean build places
//!   none. The first run again reads the call inline and places the
//!   child, which does nothing while its output is not read
//!   ([`phitex_defuse::Ctx::output_wanted`]); the next run asks for it
//!   ([`Run::asks`]) and goes again once it has run. No call is read
//!   inline and run in its child for one edit. Where the child's view of
//!   its parent has moved the call is read inline too; one whose view
//!   does not stand is given up, and the costly ones inside it tried.
//! - **What refuses** (the parent reads the call inline, for good):
//!   everything a picture refuses, and what a call may do that a picture
//!   does not: read the list it stands on where that is the page's, ship
//!   a page, close a stream, read a file back ([`Run::call_shape`]).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};

use phitex_defuse::{Field, FxHashMap, FxHashSet, Locality, ValueId};

use crate::exec::LockWait as _;
use crate::input::{Lv, Seg, kind, ty};
use crate::run::{Halt, R, Run};
use crate::val::Tok;

/// The work (commands and expansions) from which a call is costly: a few
/// milliseconds, many times what a node costs.
const HEAVY: u64 = 20_000;

/// How often a call may be read inline with its child placed before one of
/// its outputs is taken, and the most a call that stands saves up.
const CREDIT: i8 = 2;
const CREDIT_MAX: i8 = 4;

/// What a call's child whose output its placer does not read gives
/// ([`phitex_defuse::Ctx::output_wanted`]): nothing made.
pub(crate) const NOT_MADE: i64 = 2;

/// What places a call's child: the field of its bindings, those, and its
/// arguments.
type Place = (Field, ValueId, Vec<ValueId>);

/// A costly call read inline, until it ends ([`Run::calls_end`]).
pub(crate) struct Reading {
    name: Tok,
    /// The input's levels, the nest's and the conditionals below it, and
    /// what the run had done ([`Run::call_marks`]).
    depth: usize,
    nest: usize,
    conds: usize,
    marks: [usize; 11],
    /// The work before it.
    work: u64,
    /// The contributions before it, on the main list.
    main: Option<usize>,
    /// Its child, to place if a child may do what the call did; none for
    /// one placed already.
    place: Option<Place>,
    /// Those of the costly calls inside it, to place if not.
    inner: Vec<Place>,
}

/// What is known of a call, by its name.
#[derive(Clone, Copy)]
struct Cost {
    /// The most work one was seen to take, and of that the most one
    /// costly call inside it took.
    work: u64,
    inner: u64,
    credit: i8,
}

/// The costly calls of a build's runs.
#[derive(Default)]
pub(crate) struct Calls {
    costs: Mutex<FxHashMap<u32, Cost>>,
    /// Those to place, by their names' raw tokens.
    placed: RwLock<Arc<FxHashSet<u32>>>,
    /// Outputs taken since asked ([`Calls::taken`]).
    taken: AtomicU64,
}

impl Calls {
    /// The calls to place now.
    pub(crate) fn placed(&self) -> Arc<FxHashSet<u32>> {
        self.placed
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn change(&self, name: u32, f: impl FnOnce(&mut Cost)) {
        let mut m = self.costs.locked();
        let c = m.entry(name).or_insert(Cost {
            work: 0,
            inner: 0,
            credit: CREDIT,
        });
        f(c);
        // (most of its work one call inside it: that one)
        let on = c.credit > 0 && c.work >= HEAVY && c.inner * 10 < c.work * 7;
        let mut p = self
            .placed
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if on != p.contains(&name) {
            let mut n = FxHashSet::clone(&p);
            if on {
                n.insert(name);
            } else {
                n.remove(&name);
            }
            *p = Arc::new(n);
        }
    }

    /// A call seen to have taken `work`, `inner` of it one costly call
    /// inside it.
    fn note(&self, name: u32, work: u64, inner: u64) {
        self.change(name, |c| {
            if work > c.work {
                c.work = work;
                c.inner = inner;
            }
        });
    }

    /// The outputs taken since this was asked last
    /// ([`crate::Stats::calls_taken`]).
    pub(crate) fn taken(&self) -> u64 {
        self.taken.swap(0, Relaxed)
    }

    /// (the persisted graph, `crate::api::Build::save`) What is known of
    /// each call, by its name, sorted: its work, the most of one inside it,
    /// its credit. A session that begins with a loaded graph has run nothing
    /// to learn them from.
    pub(crate) fn learned(&self) -> Vec<(String, u64, u64, i64)> {
        let mut out: Vec<_> = self
            .costs
            .locked()
            .iter()
            .filter_map(|(&t, c)| {
                let name = Tok::from_raw(t).as_cs()?.to_string();
                Some((name, c.work, c.inner, i64::from(c.credit)))
            })
            .collect();
        out.sort_unstable();
        out
    }

    /// (the persisted graph, `crate::api::Build::load`) [`Calls::learned`].
    pub(crate) fn learn(&self, calls: Vec<(String, u64, u64, i64)>) {
        for (name, work, inner, credit) in calls {
            self.change(Tok::cs(&name).raw(), |c| {
                c.work = work;
                c.inner = inner;
                c.credit = i8::try_from(credit).unwrap_or(0);
            });
        }
    }

    /// The most work a call was seen to take.
    fn work(&self, name: u32) -> u64 {
        self.costs.locked().get(&name).map_or(0, |c| c.work)
    }

    /// Its output taken.
    fn took(&self, name: u32) {
        self.taken.fetch_add(1, Relaxed);
        self.change(name, |c| c.credit = (c.credit + 1).min(CREDIT_MAX));
    }

    /// Read inline, its child placed: one time less.
    fn spend(&self, name: u32) {
        self.change(name, |c| c.credit = (c.credit - 1).max(c.credit.min(0)));
    }

    /// Never placed again: its child refused.
    fn refuse(&self, name: u32) {
        self.change(name, |c| c.credit = i8::MIN / 2);
    }
}

fn trace() -> bool {
    crate::exec::obs_flag!("PHITEX_CALL_TRACE")
}

/// `PHITEX_NO_CALLS=1`: no call placed (to measure what they give).
fn off() -> bool {
    crate::exec::env_flag!("PHITEX_NO_CALLS")
}

/// A call's child, as its parent says it in its arguments
/// ([`Run::pic_params`]).
#[derive(Clone, Copy, Default)]
pub(crate) struct CallChild {
    /// The call stands on the main vertical list, no list of the run's
    /// open: the child may not look at it nor add to it.
    pub main: bool,
    /// Its parent is a page's finisher, or stands past a read-back point
    /// (`point`): no register is a symbol there.
    pub routine: bool,
    /// Its parent is a written file's read-back point: what it defines
    /// keeps its value there for the lines written later
    /// ([`Run::note_pre`]), kept as the child's definitions are taken.
    pub point: bool,
}

impl CallChild {
    /// As an integer (0: a picture, no call).
    pub(crate) fn code(self) -> i64 {
        1 | (i64::from(self.main) << 1)
            | (i64::from(self.routine) << 2)
            | (i64::from(self.point) << 3)
    }

    pub(crate) fn of_code(c: i64) -> Option<CallChild> {
        (c & 1 != 0).then_some(CallChild {
            main: c & 2 != 0,
            routine: c & 4 != 0,
            point: c & 8 != 0,
        })
    }
}

impl Run<'_, '_> {
    /// The costly calls this run places as children, if it does: a run
    /// again, in an edit's evaluation, of a document's piece or a page's
    /// finisher.
    pub(crate) fn calls_armed(&self) -> Option<Arc<FxHashSet<u32>>> {
        let op = self.cx.op();
        if self.ops.edit_stall_ms.load(Relaxed) == 0
            || !((op == self.ops.exec || op == self.ops.resume) && self.doc
                || op == self.ops.finish)
            || self.rec_load
            || self.stop_at.is_some()
            || !self.cx.ran_before()
            || crate::boxscope::on()
            || off()
        {
            return None;
        }
        Some(self.ops.calls.placed()).filter(|c| !c.is_empty())
    }

    /// At a run's tick: the macros called without arguments that are being
    /// read, each with the work since the tick that first saw it, those
    /// that are costly noted ([`Calls::note`]).
    pub(crate) fn note_calls(&mut self) {
        let op = self.cx.op();
        if !(op == self.ops.exec || op == self.ops.resume || op == self.ops.finish)
            || self.rec_load
            || self.interp.is_some()
        {
            return;
        }
        let work = self.cmds + self.exps;
        let was = std::mem::take(&mut self.calls_open);
        let now: Vec<(u32, u32, u64)> = self
            .input
            .levels
            .iter()
            .filter(|l| {
                l.kind == kind::TOKS
                    && l.ty == ty::MACRO
                    && l.nargs == 0
                    && l.name != 0
                    && l.serial != 0
            })
            .map(|l| {
                let at = was.iter().find(|x| x.0 == l.serial).map_or(work, |x| x.2);
                (l.serial, l.name, at)
            })
            .collect();
        let mut inner = 0;
        for &(_, name, at) in now.iter().rev() {
            let w = work - at;
            if w >= HEAVY {
                self.ops.calls.note(name, w, inner);
                inner = inner.max(w);
            }
        }
        self.calls_open = now;
    }

    /// Whether `cur`, read by the command loop, is a call this run places.
    #[inline]
    pub(crate) fn call_here(&self) -> bool {
        self.calls
            .as_ref()
            .is_some_and(|c| c.contains(&self.cur.tok.raw()))
            && (crate::val::cmd::CALL..=crate::val::cmd::LONG_OUTER_CALL).contains(&self.cur.cmd)
    }

    /// Why a call is read inline here whatever it is: the state is one a
    /// child is not handed.
    fn call_not_here(&self) -> Option<&'static str> {
        let checks: [(bool, &'static str); 17] = [
            (self.pic_child.is_some(), "a child"),
            (self.interp.is_some(), "interpreting a line"),
            (self.in_skip || self.mode_zero, "a skip"),
            (!self.closed.is_empty(), "streams closed"),
            (
                self.read_back_done && !self.read_point_here,
                "past another node's read-back point",
            ),
            (
                self.read_point_pending.is_some() || !self.pending_pre.is_empty(),
                "a read-back point not known to be one",
            ),
            (self.rb.is_some() || !self.seeded.is_empty(), "a read-back"),
            (
                !self.lig_buf.is_empty() || self.rd.chars_live.is_some(),
                "a word in progress",
            ),
            (self.rd.scanner.is_some(), "a scan"),
            (!self.rd.incs.is_empty(), "an incomplete noad"),
            (
                self.defer_hit.is_some() || !self.csname_defer.is_empty(),
                "a look-up put off",
            ),
            (
                self.effect != phitex_defuse::Effect::None
                    || self.rd.claim_rest
                    || self.fatal_hit
                    || self.closed_scope(),
                "the scope closed",
            ),
            (
                self.cut.is_some() || self.close_cont.is_some() || self.tool_cut.is_some(),
                "a cut",
            ),
            (
                self.fin_scope_closer.is_some(),
                "a routine inside a scope closed",
            ),
            (self.lt.sink.is_some(), "a lines sink"),
            (
                self.rd.aopen != 0 || self.rd.astate.is_some(),
                "an alignment",
            ),
            (
                self.nest.iter().any(|l| !matches!(l.mode.abs(), 1 | 102)),
                "math",
            ),
        ];
        checks.iter().find(|c| c.0).map(|c| c.1)
    }

    /// At a call this run places ([`Run::call_here`]): whether its child's
    /// output was taken in its place (true), or the run reads it (false).
    pub(crate) fn call_begin(&mut self) -> R<bool> {
        self.input.pop_spent();
        let depth = self.input.levels.len();
        let name = self.cur.tok.raw();
        let node = self.cx.node().raw();
        let say = |what: &str, tok: Tok| {
            if trace() {
                eprintln!("call: node {node} {tok:?}: {what}");
            }
        };
        if let Some(why) = self.call_not_here() {
            say(why, self.cur.tok);
            return Ok(false);
        }
        let main = !self.nest.iter().any(|l| l.owns);
        // (the main list's state is the engine's scope's: outer vertical
        // mode alone, a paragraph's or a box's left open is not)
        if main {
            let m = self.mode()?;
            if m.lid != 0 || m.m != 1 {
                return Ok(false);
            }
        }
        // (a routine's fields given where it reads them: the child, which
        // reads before the finisher, is handed them read)
        if self.fin.is_some() {
            for l in self.st.lazies() {
                self.load(l)?;
            }
        }
        let how = CallChild {
            main,
            routine: self.fin.is_some() || self.read_point_here,
            point: self.read_point_here,
        };
        let body = crate::pic::Body::call(self.cur.tok);
        let v = self.v;
        let k = self.pic_mark_k(body.hash);
        let field = v.field(&format!("pic:{:x}:{k}", body.hash));
        let locals = self.pic_locals();
        let args = vec![
            self.pic_frames(&body),
            field.0,
            self.pic_params(how.code()),
            v.int(i64::from_ne_bytes(body.hash.to_ne_bytes())),
        ];
        if !self.cx.placed_before_ran(self.ops.pic, &args) {
            // (read here; its child placed at its end, if it did nothing
            // a child may not, for the runs after)
            say("inline", self.cur.tok);
            self.call_reads(depth, main, Some((field, locals, args)));
            return Ok(false);
        }
        let view_held = self.cx.last_def(field) == Some(locals);
        let i = self.cx.child_once(self.ops.pic, args);
        let tag = self.cx.placed_output_peek(i).map_or(NOT_MADE, |x| {
            crate::val::list_of(v, x)
                .first()
                .map_or(1, |&t| crate::val::int_of(v, t))
        });
        // (one that made nothing has no reads yet to judge by: it is asked
        // on the bindings my last run handed it, and what it reads of them
        // says whether its output is this run's too. A routine's bindings
        // are never all the last ones, its page's box among them)
        let holds = tag == 0 && (view_held || self.cx.placed_reads_hold(i, field, locals));
        if holds && self.cx.placed_pending(i) || tag == NOT_MADE && self.asks(name) {
            // (its output of what it reads now: it runs first, and this run
            // goes again once it has)
            say("its child runs first", self.cur.tok);
            return Err(Halt::Stop(self.cx.ask_placed(i)));
        }
        self.cx.define_with(field, locals, Locality::Global);
        self.muts += 1;
        if holds {
            let x = self.cx.placed_output_or(i, ValueId::UNIT);
            self.pic_apply(&body, x);
            self.ops.calls.took(name);
            say("taken", self.cur.tok);
            return Ok(true);
        }
        if tag != 0 && tag != NOT_MADE {
            self.ops.calls.refuse(name);
            say("refused, inline from now on", self.cur.tok);
            return Ok(false);
        }
        // (read here: the child, whose output this run does not read, does
        // nothing until a run asks for it. One that ran for nothing, its
        // view moved, has one time less)
        if tag == 0 {
            self.ops.calls.spend(name);
        }
        say("inline, its view moved", self.cur.tok);
        self.call_reads(depth, main, None);
        Ok(false)
    }

    /// The call `cur` is read inline from here ([`Reading`]).
    fn call_reads(&mut self, depth: usize, main: bool, place: Option<Place>) {
        let r = Reading {
            name: self.cur.tok,
            depth,
            nest: self.nest.len(),
            conds: self.conds.len(),
            marks: self.call_marks(),
            work: self.cmds + self.exps,
            main: main.then_some(self.contribs.len()),
            place,
            inner: Vec::new(),
        };
        self.calls_reading.push(r);
    }

    /// Counts of what a child may not do ([`Run::call_shape`],
    /// [`Run::pic_shape`]): moved over a call, its child would refuse.
    fn call_marks(&self) -> [usize; 11] {
        let n = |x: i64| usize::try_from(x).unwrap_or(0);
        [
            n(i64::from(self.shipped)),
            self.pdf_occ,
            n(self.rt_cells),
            n(self.rt_rels),
            n(self.rt_made),
            self.closed.len(),
            self.ins_pending.len(),
            self.uread.len(),
            self.tool_failures.len(),
            self.kids.len(),
            usize::from(
                self.closed_scope()
                    || self.rd.claim_rest
                    || self.read_back_done
                    || self.rb.is_some(),
            ),
        ]
    }

    /// Call `name` placed no more by this run.
    fn call_dropped(&mut self, name: Tok) {
        if let Some(c) = &mut self.calls
            && c.contains(&name.raw())
        {
            Arc::make_mut(c).remove(&name.raw());
        }
    }

    /// Why call `c`, ended (`over`: its text is), is none a child can
    /// make: what it left or did that its child would refuse at.
    fn call_unfit(&self, c: &Reading, over: bool) -> Option<String> {
        const MARKS: [&str; 11] = [
            "a page shipped",
            "a PDF object's place",
            "read-time cells",
            "read-time relations",
            "read-time objects",
            "streams closed",
            "insertions",
            "a file of the document",
            "a tool's failure",
            "children of its own",
            "the scope closed or a read-back",
        ];
        if !over {
            return Some("not at its end".to_owned());
        }
        if self.nest.len() != c.nest {
            return Some(format!(
                "{} levels open, {} before",
                self.nest.len(),
                c.nest
            ));
        }
        if self.conds.len() != c.conds {
            return Some("a conditional opened or closed".to_owned());
        }
        if c.main.is_some_and(|n| self.main_items_since(n)) {
            return Some("items for the page".to_owned());
        }
        let now = self.call_marks();
        (0..MARKS.len())
            .find(|&i| now[i] != c.marks[i])
            .map(|i| MARKS[i].to_owned())
    }

    /// Between two commands: the costly calls read inline that ended (all
    /// of them at the input's end, `end`). One that did what a child may
    /// not is refused, with no run of a child to find it out, and the
    /// costly calls inside it are placed in its stead; else its child is.
    pub(crate) fn calls_end(&mut self, end: bool) {
        // (a written line read as its reader will, `Run::interpret_line`, is
        // on an input of its own, inside the call: an empty one there was
        // the call's end)
        if self.calls_reading.is_empty() || self.interp.is_some() {
            return;
        }
        // (a list read to its end is still there until the next token is
        // read, §325: left, that token's command, a group's end after the
        // call, was the call's)
        self.input.pop_spent();
        while let Some(c) = self.calls_reading.last() {
            // (a token put back above it alone, its groups and conditionals
            // closed: the last command of the call, an assignment, looked
            // for an optional space or `=` and met the token after the call,
            // §325. Waited for, that token's command was the call's)
            let n = self
                .input
                .levels
                .iter()
                .rposition(|l| l.kind != kind::TOKS || l.ty != ty::BACKED_UP)
                .map_or(0, |i| i + 1);
            let over = self.input.levels.len() <= c.depth
                || n <= c.depth && self.nest.len() == c.nest && self.conds.len() == c.conds;
            if !over && !end {
                return;
            }
            let c = self.calls_reading.pop().expect("a call");
            let why = self.call_unfit(&c, over);
            let fit = why.is_none();
            let cheap = self.cmds + self.exps - c.work < HEAVY / 4;
            let places = if fit && cheap {
                // (costly in another place alone, a font's set-up the first
                // time it is met: a child here would cost what it saves)
                self.ops.calls.spend(c.name.raw());
                self.call_dropped(c.name);
                c.inner
            } else if fit {
                c.place.into_iter().collect()
            } else {
                self.ops.calls.refuse(c.name.raw());
                self.call_dropped(c.name);
                c.inner
            };
            if trace() {
                eprintln!(
                    "call: node {} {:?}: ended after {} of work, {} (input levels {} of {}, end {end}, before {:?})",
                    self.cx.node().raw(),
                    c.name,
                    self.cmds + self.exps - c.work,
                    match (&why, cheap) {
                        (Some(w), _) => format!("no child can do it: {w}"),
                        (None, true) => "cheap here".to_owned(),
                        (None, false) => "its child may stand".to_owned(),
                    },
                    self.input.levels.len(),
                    c.depth,
                    self.trace_context().chars().take(160).collect::<String>()
                );
            }
            if let Some(o) = self.calls_reading.last_mut() {
                o.inner.extend(places);
                continue;
            }
            for (field, locals, args) in places {
                self.cx.define_with(field, locals, Locality::Global);
                self.cx.child_once(self.ops.pic, args);
                self.muts += 1;
            }
        }
    }

    /// Whether the run stops for the child of a call that has made nothing
    /// yet: where the call costs more than what the run did before it,
    /// which it does again.
    fn asks(&self, name: u32) -> bool {
        self.cmds + self.exps <= self.ops.calls.work(name)
    }

    /// A call's child looked at the main list its parent stands on, or
    /// did what only a run on that list can: it refuses at its end.
    pub(crate) fn call_looks(&mut self, lid: Option<i64>) {
        if let Some(p) = self.pic_child.as_mut()
            && p.call.is_some_and(|c| c.main)
            && lid.is_none_or(|l| l == p.lid)
        {
            p.looked = true;
        }
    }

    /// Why the child's run of a call cannot stand for it, beside what a
    /// picture's cannot ([`Run::pic_shape`]): what it did that its output
    /// does not carry.
    pub(crate) fn call_shape(&self, call: CallChild, looked: bool) -> Option<String> {
        let base = self.nest.first();
        let lines = self
            .pic_child
            .as_ref()
            .is_some_and(|p| !p.streams.is_empty());
        let checks: [(bool, &'static str); 10] = [
            (looked, "it looked at the page's list"),
            // (a line it writes is read as its reader will read it, on the
            // values at the point, which its parent holds)
            (call.point && lines, "a line written past a read-back point"),
            (
                call.main && (self.nest.len() != 1 || base.is_some_and(|l| !l.list.is_empty())),
                "items for the page",
            ),
            (
                base.is_some_and(|l| !l.ag.is_empty()),
                "tokens for after its group",
            ),
            (self.shipped != 0, "a page shipped"),
            (!self.closed.is_empty(), "streams closed"),
            (
                self.rb.is_some()
                    || self.read_back_done
                    || self.read_point_here
                    || self.read_back_at.is_some()
                    || self.read_point_pending.is_some()
                    || !self.pending_pre.is_empty()
                    || !self.seeded.is_empty()
                    || !self.vain_after_point.is_empty(),
                "a read-back",
            ),
            (!self.ins_pending.is_empty(), "insertions"),
            (
                self.pdf_occ != 0 || self.rt_cells != 0 || self.rt_rels != 0,
                "read-time objects",
            ),
            (
                !self.uread.is_empty() || !self.tool_failures.is_empty(),
                "a file of the document",
            ),
        ];
        checks.iter().find(|c| c.0).map(|c| c.1.to_owned())
    }
}

/// The body of a call: its name alone.
pub(crate) fn call_text(tok: Tok) -> Vec<Seg> {
    vec![Seg::Toks(vec![tok], Lv::default())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_is_placed_where_its_work_is_its_own_and_given_up_where_it_does_not_stand() {
        let c = Calls::default();
        c.note(1, HEAVY - 1, 0);
        assert!(c.placed().is_empty(), "not costly");
        // (2 is nearly all 3, 3 a part of 4)
        c.note(2, 90_000, 85_000);
        c.note(3, 85_000, 0);
        c.note(4, 200_000, 90_000);
        let p = c.placed();
        assert!(!p.contains(&2) && p.contains(&3) && p.contains(&4));
        // (read twice CREDIT times, never taken: given up)
        for _ in 0..CREDIT {
            assert!(c.placed().contains(&4));
            c.spend(4);
        }
        assert!(!c.placed().contains(&4));
        // (one taken in between goes on)
        c.spend(3);
        c.took(3);
        c.spend(3);
        assert!(c.placed().contains(&3));
        c.refuse(3);
        c.took(3);
        assert!(!c.placed().contains(&3));
    }

    #[test]
    fn what_is_known_of_the_calls_is_the_saved_graphs() {
        let (c, d) = (Calls::default(), Calls::default());
        let [good, bad, part] = ["good call", "bad", "part"].map(|n| Tok::cs(n).raw());
        c.note(good, 90_000, 20_000);
        c.note(bad, 50_000, 0);
        c.note(part, 90_000, 89_000);
        c.refuse(bad);
        d.learn(c.learned());
        assert_eq!(d.learned(), c.learned());
        assert_eq!(*d.placed(), [good].into_iter().collect());
    }
}
