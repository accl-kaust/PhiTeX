//! Expansion (§366–§401, §465–§510): macro calls, conditionals,
//! `\expandafter`, `\noexpand`, `\csname`, `\the`, the conversions, marks
//! and `\input`, inside one run.

use std::rc::Rc;

use phitex_defuse::Value;

use crate::print;
use crate::run::{R, Run};
use crate::val::{MATCH_CAT, Macro, Mean, Tok, cmd, int_of, str_of};

// §489
pub(crate) const IF_CODE: u8 = 1;
pub(crate) const FI_CODE: i32 = 2;
pub(crate) const ELSE_CODE: i32 = 3;
pub(crate) const OR_CODE: i32 = 4;

/// A side of `\ifx` that is a macro ([`Run::ifx_side`]): none, a
/// decoded meaning of the run's table, or a meaning read whole.
enum IfxMacro {
    No,
    At(crate::state::Loc),
    Rc(Rc<Macro>),
}

/// A conditional begun before this run is in its taken branch (§510).
const OUTSIDE_LIMIT: u8 = 4;
/// TeX's `if_limit` outside every conditional (§489's `normal`).
const NORMAL_LIMIT: u8 = 0;

thread_local! {
    pub(crate) static NAME: std::cell::Cell<String> = std::cell::Cell::default();
}

/// A control sequence interned once a process.
macro_rules! cs_once {
    ($name:ident, $s:expr) => {
        pub(crate) fn $name() -> Tok {
            static C: std::sync::OnceLock<crate::val::CsId> = std::sync::OnceLock::new();
            Tok::of_cs(*C.get_or_init(|| crate::val::CsId::intern($s)))
        }
    };
}
pub(crate) use cs_once;
cs_once!(par_tok, "par");
cs_once!(relax_tok, "\u{10FFFE}relax");
cs_once!(frozen_fi_tok, "\u{10FFFE}fi");
cs_once!(notexpanded_tok, "\u{10FFFE}notexpanded");
cs_once!(halt_tok, "\u{10FFFE}halt");

/// TeX Live's `expand_depth` (texmf.cnf, 10000): how deep expansions
/// nest before the job ends with "TeX capacity exceeded".
pub(crate) const EXPAND_DEPTH: u32 = 10_000;

impl Run<'_, '_> {
    /// `expand` (§366): `cur` is expandable. A halt is raised, never
    /// returned (spec-final §2.2).
    pub(crate) fn expand(&mut self) {
        // (TeX Live's `expand_depth`, tex.ch §366: the expansions nested
        // in one another, each a frame of the run's stack; at 10000 the
        // job ends with pdfTeX's overflow, not the thread's stack)
        self.expand_depth += 1;
        if self.expand_depth >= EXPAND_DEPTH {
            self.expand_depth -= 1;
            return self.overflow_raise("expansion depth", EXPAND_DEPTH as usize);
        }
        self.expand_once();
        self.expand_depth -= 1;
    }

    fn expand_once(&mut self) {
        let c = self.cur.cmd;
        if (cmd::CALL..cmd::END_TEMPLATE).contains(&c) {
            // (the common case: no other state to keep)
            let saved = (self.rd.radix, self.rd.cur_order);
            self.macro_call();
            (self.rd.radix, self.rd.cur_order) = saved;
            return;
        }
        if let Err(h) = self.expand_other() {
            self.raise(h);
        }
    }

    /// `expand` of what is not a macro call.
    #[inline]
    #[allow(clippy::too_many_lines)]
    fn expand_other(&mut self) -> R<()> {
        let saved = (self.rd.radix, self.rd.cur_order);
        let c = self.cur.cmd;
        if crate::etex::expand(self)? {
            (self.rd.radix, self.rd.cur_order) = saved;
            return Ok(());
        }
        {
            match c {
                cmd::TOP_BOT_MARK => {
                    // §386
                    let name = ["top", "first", "bot", "splitfirst", "splitbot"]
                        [usize::try_from(self.cur.chr).unwrap_or(0).min(4)];
                    let m = crate::etex::mark_read(self, name, 0)?;
                    let toks = crate::val::toks_rc(self.v, m);
                    self.push_toks(toks);
                }
                cmd::EXPAND_AFTER => {
                    // §368 (the first token is stepped over: of its
                    // meaning only whether it is outer is read, §336)
                    self.outer_reads = true;
                    self.get_token();
                    self.outer_reads = false;
                    self.ck()?;
                    // (a digit of the job's date is one token, and a
                    // character, which nothing expands; of any other symbol,
                    // a register's of several digits, TeX has the first here
                    // and the next one after it, not what follows them)
                    if crate::defer::date_digit(self.cur.tok).is_none() {
                        self.unsym_cur()?;
                    }
                    let t = self.cur.tok;
                    self.get_token();
                    self.ck()?;
                    if self.cur.cmd > cmd::MAX_COMMAND
                        && crate::defer::date_digit(self.cur.tok).is_none()
                    {
                        self.expand();
                        self.ck()?;
                    } else {
                        let u = self.cur.tok;
                        self.back_input(u);
                    }
                    self.back_input(t);
                }
                cmd::NO_EXPAND => {
                    // §369: `scanner_status:=normal` while the token is
                    // read (`\everyeof{\noexpand}`: a file's end met here
                    // is no runaway, §336)
                    // (only the token is used: of its meaning, the class a
                    // stored token's fetch reads)
                    let was = self.rd.scanner.take();
                    self.get_token_stored();
                    self.rd.scanner = was;
                    self.ck()?;
                    self.unjob_cur()?;
                    let t = self.cur.tok;
                    let cs = t.is_cs_or_active();
                    self.back_input(t);
                    if cs {
                        self.back_input(notexpanded_tok());
                    }
                }
                cmd::CS_NAME => self.cs_name()?,
                cmd::CONVERT => self.conv_toks()?,
                cmd::SYM => {
                    // (a deferred read's symbol where its digits are
                    // needed: docs/spec-deferred-reads.md §2; a file
                    // size's, docs/spec-relative-counters.md §2.4)
                    let t = self.cur.tok;
                    crate::defer::expand_any(self, t)?;
                }
                cmd::THE => {
                    let toks = self.the_toks();
                    self.ck()?;
                    self.push_toks(toks);
                }
                cmd::IF_TEST => self.conditional()?,
                cmd::FI_OR_ELSE => self.fi_or_else()?,
                cmd::INPUT => {
                    if self.cur.chr > 0 {
                        self.end_input()?;
                    } else {
                        self.start_input()?;
                    }
                }
                _ => {
                    // §370: "Undefined control sequence" (dropped)
                    if crate::exec::obs_flag!("PHITEX_TEX_TRACE")
                        || crate::exec::obs_flag!("PHITEX_UNDEF_TRACE")
                    {
                        // (debug: what the engine has for the name where
                        // this node stands, and who defined it)
                        let t = format!("{:?}", self.cur.tok);
                        let at = t
                            .strip_prefix("S(\"")
                            .and_then(|x| x.strip_suffix("\")"))
                            .map(|n| {
                                let f = self.v.field(&format!("cs:{n}"));
                                {
                                    let l = self.loc_of(f);
                                    let here = self.cx.read(f);
                                    format!("here {here:?}, local {}", self.st.debug_slot(l))
                                }
                            })
                            .unwrap_or_default();
                        eprintln!(
                            "undefined {t} in node {} (op {:?}, page {}): engine {at}",
                            self.cx.node().raw(),
                            self.cx.op(),
                            self.page_nth()
                        );
                    }
                    // (where a node before this one has not run yet and
                    // its text may define the name, the name is not known
                    // undefined: the run waits for that node, nothing
                    // filed, and runs when it commits; at its first
                    // command a wait, not a run (`Ctx::wait_for_definer`).
                    // A document's macros defined in its first piece were
                    // read undefined by the pieces run beside it, each
                    // run again once it committed: plain's pages fixture,
                    // \para, 6 of 46 nodes at -j16)
                    if let Some(l) = self.mean_loc(self.cur.tok) {
                        let f = self.loc_field(l);
                        self.cx.wait_for_definer(&[f], self.cmds <= 1)?;
                    }
                    // §370
                    self.log_help("error", "Undefined control sequence", &UNDEFINED_HELP)?;
                }
            }
        }
        (self.rd.radix, self.rd.cur_order) = saved;
        crate::etex::after_expand(self, c);
        Ok(())
    }

    /// `insert_relax` (§379).
    pub(crate) fn insert_relax(&mut self) {
        let t = self.cur.tok;
        self.back_input(t);
        self.back_input(relax_tok());
    }

    /// §372–§374.
    fn cs_name(&mut self) -> R<()> {
        let _in_csname = crate::etex::InCsname::enter();
        let mut name = NAME.with(std::cell::Cell::take);
        name.clear();
        let r = crate::defer::name_chars(self, &mut name);
        let kept = match r {
            Ok(k) => k,
            Err(e) => {
                NAME.with(|c| c.set(name));
                return Err(e);
            }
        };
        // (a relative name, docs/spec-relative-counters.md §2.2: where the
        // derived read says it is defined, its symbol; undefined, TeX
        // defines it, so its name is made concrete)
        if let Some((at, s)) = kept {
            let (pre, suf) = (name[..at].to_owned(), name[at..].to_owned());
            NAME.with(|c| c.set(name));
            if self.cur.cmd != cmd::END_CS_NAME {
                let t = self.cur.tok;
                self.back_input(t);
            }
            let p = phitex_defuse::PathId::of_proj(self.ops.defined_proj);
            let d = crate::defer::DName {
                s,
                prefix: pre,
                suffix: suf,
            };
            if let Some(tok) = crate::defer::dname_tok(self.ops, &d)
                && let Some(crate::defer::Answer(x)) =
                    crate::defer::derived_read(self, s, &d.prefix, &d.suffix, p)?
                && x.is_some_and(|x| int_of(self.v, x) != 0)
            {
                self.back_input(tok);
                return Ok(());
            }
            let n = crate::defer::forced_name(self, s, &d.prefix, &d.suffix)?;
            let t = Tok::cs(&n);
            return self.cs_name_end(t);
        }
        let t = Tok::cs(&name);
        NAME.with(|c| c.set(name));
        if self.cur.cmd != cmd::END_CS_NAME {
            // §373: back_error
            let t = self.cur.tok;
            self.back_input(t);
        }
        self.cs_name_end(t)
    }

    /// §372's end: control sequence `t` made `\relax` where undefined,
    /// and put back.
    fn cs_name_end(&mut self, t: Tok) -> R<()> {
        if let Some(l) = self.csname_deferrable(t)? {
            if !self.csname_defer.iter().any(|d| d.0 == l) {
                self.csname_defer.push((l, t));
            }
            self.back_input(t);
            return Ok(());
        }
        self.csname_relax(t)?;
        self.back_input(t);
        Ok(())
    }

    /// Whether the look-up of `\\csname`'s `t` (§372) may wait for the
    /// command after it ([`Run::csname_defer`]): its location, where the
    /// run has not touched it and holds no pending append (a read-back's
    /// key is defined first where it is touched or bound, as any other
    /// touch, [`Run::rb_check`]), and no `\\tracingassigns` or `\\tracingrestores` would
    /// show the `\\relax` §372 makes (a global binding after it: the
    /// value it changes, the entry its group's end retains).
    fn csname_deferrable(&mut self, t: Tok) -> R<Option<crate::state::Loc>> {
        let Some(l) = self.mean_loc(t) else {
            return Ok(None);
        };
        if self.st.is_loaded(l)
            || self.interp.is_some()
            || self.rec_load
            || self.appending.iter().any(|x| x.0 == l)
            || self.appending_vals.iter().any(|x| x.0 == l)
            || self.lazy_pre(l)
        {
            return Ok(None);
        }
        if self.param("tracingassigns")? > 0 || self.param("tracingrestores")? > 0 {
            return Ok(None);
        }
        Ok(Some(l))
    }

    /// The look-ups [`Run::cs_name_end`] put off, made now
    /// ([`Run::csname_defer`]).
    pub(crate) fn csname_force(&mut self) -> R<()> {
        while let Some(&(l, _)) = self.csname_defer.first() {
            self.csname_force_at(l)?;
        }
        Ok(())
    }

    /// That of the name at `loc`, if it is one of them.
    pub(crate) fn csname_force_at(&mut self, loc: crate::state::Loc) -> R<()> {
        let Some(i) = self.csname_defer.iter().position(|d| d.0 == loc) else {
            return Ok(());
        };
        let (_, t) = self.csname_defer.remove(i);
        // (observe, `PHITEX_CSNAME_TRACE`: where a put-off look-up was made
        // after all)
        if crate::exec::obs_flag!("PHITEX_CSNAME_TRACE") {
            eprintln!(
                "csname-trace: node {} {t:?} made at {:?}: {}",
                self.cx.node().raw(),
                self.cur.tok,
                self.trace_context().chars().take(1500).collect::<String>()
            );
        }
        self.csname_relax(t)
    }

    /// §372: `t` made `\\relax` where undefined.
    fn csname_relax(&mut self, t: Tok) -> R<()> {
        // (§372: of the name's meaning only whether it is defined)
        let undefined = match self.defined_lookup(t)? {
            Some(d) => !d,
            None => self.mean_of(t)? == Mean::Undefined,
        };
        if undefined {
            let relax = Mean::Prim("relax", cmd::RELAX, 256).encode(self.v);
            let f = t.field_name().unwrap_or_default();
            self.set(&f, relax, false);
        }
        Ok(())
    }

    /// `macro_call` (§389–§400).
    /// §396: "Paragraph ended before \\x was complete".
    /// The list so far (`toks`, the argument) shown first (§306), and the
    /// `\par` backed up before the error (`back_error`), as its context
    /// shows it.
    fn runaway(&mut self, name: Tok, toks: &[Tok], par: Tok) -> R<()> {
        let mut s = String::from("Paragraph ended before ");
        // (`sprint_cs(warning_index)`, as §338's)
        let esc = i64::from(self.ipar(crate::fields::Par::escapechar)?);
        crate::print::sprint_cs(&mut s, name, esc);
        s.push_str(" was complete");
        self.log_runaway("argument", toks)?;
        self.back_input(par);
        self.log_help(
            "error",
            &s,
            &[
                "I suspect you've forgotten a `}', causing me to apply this",
                "control sequence to too much text. How can we recover?",
                "My plan is to forget the whole thing and hope for the best.",
            ],
        )
    }

    /// The argument matched so far since `start` (the call's scratch).
    fn arg_so_far(&self, base: crate::input::Scratch, start: usize) -> Vec<Tok> {
        (start..self.input.arena.scratch_len(base))
            .map(|i| self.input.arena.scratch_at(base, i))
            .collect()
    }

    /// §321 `push_input`'s check, made before any level goes on the
    /// input stack (a macro's body, inserted or backed-up tokens,
    /// XeTeX's inter-character tokens): on a full stack TeX's capacity
    /// is exceeded ([`Run::overflow_raise`]) and nothing is pushed. True
    /// where it was full.
    #[inline]
    pub(crate) fn input_full(&mut self) -> bool {
        if self.input.levels.len() < crate::input::STACK_SIZE {
            return false;
        }
        self.overflow_raise("input stack size", crate::input::STACK_SIZE);
        true
    }

    /// `overflow` (§94): TeX's capacity `what` (`n`) exceeded; the job
    /// ends there, the halt raised.
    #[cold]
    pub(crate) fn overflow_raise(&mut self, what: &str, n: usize) {
        if crate::exec::obs_flag!("PHITEX_OVERFLOW_TRACE") {
            let a: String = self
                .cx
                .args()
                .first()
                .map(|&x| self.v.render(x))
                .unwrap_or_default()
                .chars()
                .take(300)
                .collect();
            let lv: Vec<(u8, u32, u32, u32)> = self
                .input
                .levels
                .iter()
                .rev()
                .take(6)
                .map(|l| (l.kind, l.c, l.a, l.b))
                .collect();
            let mut top = Vec::new();
            for (k, c, _, b) in lv {
                let toks: Vec<Tok> = if k == crate::input::kind::TOKS && c < b {
                    self.input
                        .arena
                        .get(crate::input::Range {
                            start: c,
                            end: b.min(c + 12),
                        })
                        .to_vec()
                } else {
                    Vec::new()
                };
                let mut t = String::new();
                let _ = self.show_toks_into(&mut t, &toks);
                top.push(t);
            }
            eprintln!(
                "overflow: node {} {what}: levels {} arena {} text {a} top {top:?}",
                self.cx.node().raw(),
                self.input.levels.len(),
                self.input.arena.len()
            );
        }
        if let Err(h) = self.fatal::<()>(&format!("TeX capacity exceeded, sorry [{what}={n}]")) {
            self.raise(h);
        }
    }

    /// A macro without parameters expanded: its body read in place
    /// (§390), as [`Run::macro_call`] reads one.
    pub(crate) fn push_macro_body(&mut self, m: &Macro) {
        let r = self.body_range(&m.body);
        if self.rd.aopen != 0 {
            self.end_spent_lists();
        }
        self.push_range(r, crate::input::ty::MACRO);
    }

    /// `macro_call` (§389–§400) over the arena (spec-final §2.3): the
    /// arguments are matched straight into the arena's scratch region
    /// ([`crate::input::Arena::scratch`]), and the expansion is written
    /// in one pass (the body with the argument ranges copied in) and
    /// pushed as the macro's level. No list per argument, no buffer of
    /// the run's own. A halt is raised, never returned.
    /// Tokens written by macro calls a tick counts for
    /// ([`Run::tok_work`]): about the time of 4096 commands (8192 tokens
    /// took 1.8 ms in Grail's runaway resume, acclnode11).
    const TOK_WORK_TICK: u64 = 1 << 13;

    pub(crate) fn macro_call(&mut self) {
        let command = std::mem::take(&mut self.command_call);
        // (the engine bounds a run on a guess by its work: an expansion
        // that never ends, as `\edef` of a macro calling itself, makes
        // no command)
        self.exps += 1;
        if self.exps.trailing_zeros() >= 12
            && let Err(s) = self.cx.tick(0x1000)
        {
            self.raise(crate::run::Halt::Stop(s));
            return;
        }
        // (§321 `push_input`'s and §120 `get_avail`'s overflows: a
        // command whose expansion never ends fills them)
        if self.input_full() {
            return;
        }
        if self.input.arena.len() >= crate::input::ARENA_MAX {
            return self.overflow_raise("main memory size", crate::input::MAIN_MEMORY);
        }
        let name = self.cur.tok;
        if let Some(p) = self.mprof.as_mut() {
            *p.entry(name).or_default() += 1;
        }
        if let Some((tok, l, head, k)) = self.skel.take()
            && tok == name
        {
            if command && !self.st.is_loaded(l) && self.skeleton_call(head, k) {
                return;
            }
            // (read whole after all: the macro runs as written)
            if !self.st.is_loaded(l)
                && let Err(h) = self.load_slow(l)
            {
                return self.raise(h);
            }
        }
        let Some(m) = self.cur_macro() else {
            return;
        };
        if m.params.is_empty() {
            // (the passes of a loop that are plain arithmetic)
            if command
                && crate::countloop::has_loop_tail(&m.body, name)
                && let Err(h) = self.counted_loop(name, &m.body)
            {
                return self.raise(h);
            }
            // no arguments: the body is read in place (§390); a body
            // already in the arena is pushed by its range
            let r = self.body_range(&m.body);
            // §390: the lists read to their end popped (a u template's
            // end with them, §324)
            if self.rd.aopen != 0 {
                self.end_spent_lists();
            }
            self.input.push_macro(r, name, 0);
            return;
        }
        // §389: `scanner_status:=matching; warning_index:=warning_index`
        let was = self
            .rd
            .scanner
            .replace((crate::run::SCAN_MATCHING, self.cur.tok));
        let base = self.input.arena.scratch_begin();
        let ok = self.macro_args(&m, base);
        self.rd.scanner = was;
        if ok && self.rd.halt.is_none() && m.params.len() == 2 && self.clist_call(name, &m, base) {
            self.input.arena.scratch_end(base);
            return;
        }
        if ok && self.rd.halt.is_none() {
            // §400: the body with its arguments substituted, written
            // straight into the arena as the macro's level (§390: the
            // lists read to their end popped first, a u template's end
            // with them, §324)
            if self.rd.aopen != 0 {
                self.end_spent_lists();
            }
            self.input.pop_spent();
            let (range, nargs) = self.input.arena.expand_body(&m.body, &m.segs, base);
            self.input.push_macro(range, name, nargs);
            // (the engine bounds a run on a guess by its work: the tokens
            // written count too, [`Run::tok_work`])
            // (one a `TOK_WORK_TICK` written, the rest carried: a call
            // that writes more makes as many)
            self.tok_work += u64::from(range.end - range.start);
            while self.tok_work >= Self::TOK_WORK_TICK {
                self.tok_work -= Self::TOK_WORK_TICK;
                if let Err(s) = self.cx.tick(Self::TOK_WORK_TICK) {
                    self.input.arena.scratch_end(base);
                    return self.raise(crate::run::Halt::Stop(s));
                }
            }
        }
        self.input.arena.scratch_end(base);
    }

    /// The command loop's macro read through the gobbled-call
    /// projection ([`Run::skeleton_lookup`]): its body is `head` followed
    /// by `k` groups of characters. Where `head`'s meaning is a macro of
    /// `k` undelimited parameters, not `\\outer`, whose body uses none of
    /// them, the call is the two expansions at once: the macro's body
    /// pushed, then `head` reading the groups as its arguments, §391-§399
    /// (the characters only scanned for braces), and its body put in
    /// their place, §400. True where done; false, nothing done, for any
    /// other head.
    fn skeleton_call(&mut self, head: Tok, k: u8) -> bool {
        let m = match self.mean_of(head) {
            Ok(Mean::Macro(m)) => m,
            Ok(_) => return false,
            Err(h) => {
                self.raise(h);
                return true;
            }
        };
        let is_match = |t: &Tok| t.raw() >> 21 == u32::from(MATCH_CAT);
        if m.flags & 2 != 0
            || m.params.len() != usize::from(k)
            || !m.params.iter().all(is_match)
            || m.segs.iter().any(|s| s.param != 0)
        {
            return false;
        }
        self.exps += 1;
        if self.rd.aopen != 0 {
            self.end_spent_lists();
        }
        self.input.pop_spent();
        let r = self.body_range(&m.body);
        self.input.push_macro(r, head, 0);
        true
    }

    /// microtype's `\\MT@in@clist{x}\\list` (whether `x` is an item of the
    /// comma list `\\list` holds: `\\ifMT@inlist@`), its arguments
    /// matched since `base`: the list read as the item's membership
    /// ([`Run::clist_has`]), so a list grown by other items (a font
    /// another piece used first) leaves the run standing. Its body runs
    /// as written up to its `\\def\\MT@res@a…{…}`, then the switch its
    /// match would set (`\\MT@inlist@true` or `false`): the same
    /// definitions, the list's expansion and the match left out. False
    /// (the call runs whole) for any other macro, an item holding a comma,
    /// a brace or `\\@empty`/`\\@nnil`, a list that is not one
    /// ([`crate::val::clist_projection`]). (No macro is traced here:
    /// `\\tracingmacros` writes nothing in this engine.)
    fn clist_call(&mut self, name: Tok, m: &Macro, base: crate::input::Scratch) -> bool {
        const BODY: [&str; 14] = [
            "def",
            "MT@res@a",
            "@nnil",
            "ifx",
            "@empty",
            "MT@inlist@false",
            "else",
            "MT@inlist@true",
            "fi",
            "expandafter",
            "MT@res@a",
            "expandafter",
            "@empty",
            "@nnil",
        ];
        static CLIST: std::sync::OnceLock<Tok> = std::sync::OnceLock::new();
        if name != *CLIST.get_or_init(|| Tok::cs("MT@in@clist"))
            || !m
                .body
                .iter()
                .filter_map(|t| t.as_cs().map(crate::val::CsId::name))
                .eq(BODY)
        {
            return false;
        }
        let (Some(item), Some(list)) = (
            self.input.arena.scratch_arg(base, 0),
            self.input.arena.scratch_arg(base, 1),
        ) else {
            return false;
        };
        let (item, list) = (item.to_vec(), list.to_vec());
        let plain = |t: &Tok| match t.as_cs() {
            Some(c) => !matches!(c.name(), "@empty" | "@nnil"),
            None => {
                !matches!(t.cat(), Some(1 | 2))
                    && (t.cat() != Some(12) || t.chr() != u32::from(b','))
            }
        };
        if item.is_empty() || !item.iter().all(plain) || list.len() != 1 || !list[0].is_cs() {
            return false;
        }
        let has = match self.lift(|r| r.clist_has(list[0], &item)) {
            None => return true,
            Some(None) => return false,
            Some(Some(h)) => h,
        };
        // the body with its arguments, to the end of its `\def`
        let mut toks: Vec<Tok> = Vec::with_capacity(m.body.len() + item.len());
        for sg in &m.segs {
            toks.extend_from_slice(&m.body[sg.lo as usize..sg.hi as usize]);
            match sg.param {
                0 => {}
                1 => toks.extend_from_slice(&item),
                _ => toks.extend_from_slice(&list),
            }
        }
        let Some(open) = toks.iter().position(|t| t.cat() == Some(1)) else {
            return false;
        };
        let mut depth = 0i32;
        let mut close = None;
        for (i, t) in toks.iter().enumerate().skip(open) {
            match t.cat() {
                Some(1) => depth += 1,
                Some(2) => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let want = if has {
            "MT@inlist@true"
        } else {
            "MT@inlist@false"
        };
        let (Some(close), Some(&sw)) = (
            close,
            toks.iter()
                .find(|t| t.as_cs().is_some_and(|c| c.name() == want)),
        ) else {
            return false;
        };
        toks.truncate(close + 1);
        toks.push(sw);
        if self.rd.aopen != 0 {
            self.end_spent_lists();
        }
        self.input.pop_spent();
        let r = self.input.arena.alloc(&toks);
        self.push_range(r, crate::input::ty::MACRO);
        true
    }

    /// §391–§400: the arguments of `m` into the arena's scratch region
    /// (from `base`: its tokens, each argument's bounds); false when the
    /// call was abandoned or a halt raised.
    #[allow(clippy::too_many_lines)]
    fn macro_args(&mut self, m: &Macro, base: crate::input::Scratch) -> bool {
        let name = self.cur.tok;
        let p: &[Tok] = &m.params;
        let len = p.len();
        let is_match = |t: &Tok| t.raw() >> 21 == u32::from(MATCH_CAT);
        let mut long_state = m.flags & 1 != 0;
        let mut r = 0usize;
        let par = par_tok();
        let space = crate::val::space_tok();
        loop {
            // §391
            let s: Option<usize> = if is_match(&p[r]) {
                r += 1;
                Some(r)
            } else {
                None
            };
            let start = self.input.arena.scratch_len(base);
            let mut m_count = 0usize;
            let mut rbrace: Option<usize> = None;
            'cont: loop {
                // (an argument's tokens before the token that may end it, a
                // list's at once)
                if s == Some(r) && r < len && !is_match(&p[r]) && self.plain_tokens() {
                    let stop = (!long_state).then_some(par);
                    m_count += self.input.take_until(p[r], stop);
                }
                let tok = self.get_token_tok();
                if self.rd.halt.is_some() {
                    return false;
                }
                // (a deferred read's symbol outside braces: TeX matched
                // its digits one by one, docs/spec-deferred-reads.md §2)
                // (a file size's symbol taken whole as an undelimited
                // argument: TeX took its first digit and left the rest,
                // docs/spec-relative-counters.md §2.4, so the argument
                // is the first digit's symbol and the rest's goes back;
                // the first digit's symbol alone is one digit)
                let mut tok = tok;
                if crate::defer::is_sym(tok) {
                    let undelimited = s == Some(r) && (r >= len || is_match(&p[r]));
                    let delim = (r < len && !is_match(&p[r])).then(|| p[r]);
                    match self.sym_arg(tok, undelimited, delim) {
                        Some(Some(t)) => tok = t,
                        Some(None) => continue 'cont,
                        None => return false,
                    }
                }
                if r < len && !is_match(&p[r]) && tok == p[r] {
                    // §394
                    r += 1;
                    if r >= len || is_match(&p[r]) {
                        // §397: a delimiter ending `#{`: its brace is
                        // scanned again from the body, and counts in
                        // `align_state` once
                        if tok.raw() >> 21 == 1 {
                            let a = self.astate();
                            self.set_astate(a - 1);
                        }
                        break 'cont;
                    }
                    continue 'cont;
                }
                // §397
                if s != Some(r) {
                    let Some(s0) = s else {
                        // §398: "Use of \x doesn't match its definition"
                        let mut msg = String::from("Use of ");
                        crate::print::sprint_cs(&mut msg, name, i64::from(b'\\'));
                        msg.push_str(" doesn't match its definition");
                        if crate::exec::obs_flag!("PHITEX_MATCH_TRACE") {
                            let show = |t: &Tok| match t.as_cs() {
                                Some(c) => format!("cs {:?}", c.name()),
                                None => format!("chr {:#x} cat {}", t.chr(), t.raw() >> 21),
                            };
                            let want: Vec<String> = p.iter().take(8).map(show).collect();
                            eprintln!(
                                "match-trace: {msg}: got {} at {r}, params {want:?}",
                                show(&tok)
                            );
                        }
                        self.lift(|r| r.log("error", &msg));
                        return false;
                    };
                    let mut t = s0;
                    loop {
                        self.input.arena.scratch_push(p[t]);
                        m_count += 1;
                        let mut u = t + 1;
                        let mut v = s0;
                        let mut resumed = false;
                        loop {
                            if u == r {
                                if tok != p[v] {
                                    break;
                                }
                                r = v + 1;
                                resumed = true;
                                break;
                            }
                            if p[u] != p[v] {
                                break;
                            }
                            u += 1;
                            v += 1;
                        }
                        if resumed {
                            continue 'cont;
                        }
                        t += 1;
                        if t == r {
                            break;
                        }
                    }
                    r = s0;
                }
                if tok == par && (!long_state || self.rd.outer_call) {
                    // §392: the `\par` §338 inserted ends the call quietly
                    // (§338's error logged now, its runaway list this
                    // argument so far)
                    if std::mem::take(&mut self.rd.outer_call) {
                        let so_far = self.arg_so_far(base, start);
                        self.lift(|r| r.take_runaway(Some(&so_far)));
                        return false;
                    }
                    // §396: a runaway argument; the \par is read again
                    let so_far = self.arg_so_far(base, start);
                    self.lift(|r| r.runaway(name, &so_far, tok));
                    return false;
                }
                match tok {
                    x if x.raw() >> 21 == 1 => {
                        // §399
                        let mut unbalance = 1;
                        self.input.arena.scratch_push(tok);
                        loop {
                            // (a list's tokens at once, to the group's end
                            // where that is in it)
                            if self.plain_tokens()
                                && self
                                    .input
                                    .take_group(&mut unbalance, (!long_state).then_some(par))
                            {
                                rbrace = Some(self.input.arena.scratch_len(base) - start - 1);
                                break;
                            }
                            let t2 = self.get_token_tok();
                            if self.rd.halt.is_some() {
                                return false;
                            }
                            if t2 == par && (!long_state || self.rd.outer_call) {
                                let so_far = self.arg_so_far(base, start);
                                if std::mem::take(&mut self.rd.outer_call) {
                                    self.lift(|r| r.take_runaway(Some(&so_far)));
                                    return false;
                                }
                                self.lift(|r| r.runaway(name, &so_far, t2));
                                return false;
                            }
                            if let Some(y) = t2.as_char() {
                                match y >> 21 {
                                    1 => unbalance += 1,
                                    2 => {
                                        unbalance -= 1;
                                        if unbalance == 0 {
                                            rbrace =
                                                Some(self.input.arena.scratch_len(base) - start);
                                            self.input.arena.scratch_push(t2);
                                            break;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            self.input.arena.scratch_push(t2);
                        }
                    }
                    x if x.raw() >> 21 == 2 => {
                        // §395: an extra }, and a \par inserted
                        self.back_input(tok);
                        self.back_input(par);
                        long_state = false;
                        continue 'cont;
                    }
                    _ => {
                        // §393
                        if tok == space && (r >= len || is_match(&p[r])) {
                            continue 'cont;
                        }
                        self.input.arena.scratch_push(tok);
                    }
                }
                m_count += 1;
                if r < len && !is_match(&p[r]) {
                    continue 'cont;
                }
                break 'cont;
            }
            // found: §400
            if s.is_some() {
                let mut lo = start;
                let mut hi = self.input.arena.scratch_len(base);
                if m_count == 1
                    && let Some(rb) = rbrace
                    && hi > lo
                    && self.input.arena.scratch_at(base, hi - 1).raw() >> 21 == 2
                    && rb == hi - lo - 1
                {
                    lo += 1;
                    hi -= 1;
                }
                self.input.arena.scratch_bound(lo, hi);
            }
            if r >= len {
                break;
            }
        }
        true
    }

    /// A symbol met outside braces while a macro's arguments are matched
    /// ([`Run::macro_args`]): the token to take (an undelimited
    /// argument's file size digit, docs/spec-relative-counters.md §2.4:
    /// the first digit's symbol, the rest's put back), or its digits put
    /// on the input to be matched one by one (`Some(None)`); None: a halt.
    /// A derived name ([`crate::defer::DName`]) is one control sequence,
    /// as the `\csname` that made it gave TeX: taken whole, never
    /// expanded (`\expandafter\label@@hyperref\csname r@x\endcsname`,
    /// hyperref's `\hyperref[x]`, had the argument be `\r@x`'s body: at
    /// -j4 edichokey's links went to labels named by their page numbers),
    /// its concrete name where the delimiter `delim` it is matched
    /// against is a control sequence.
    #[cold]
    #[inline(never)]
    #[allow(clippy::option_option)]
    fn sym_arg(&mut self, tok: Tok, undelimited: bool, delim: Option<Tok>) -> Option<Option<Tok>> {
        use crate::defer::{Part, size_of, size_tok};
        if crate::defer::is_dname(tok) {
            if delim.is_some_and(Tok::is_cs) {
                return self
                    .lift(|r| crate::defer::dname_concrete(r, tok))
                    .map(Some);
            }
            return Some(Some(tok));
        }
        // (a digit of the job's date, one token, no other character)
        if crate::defer::date_digit(tok).is_some()
            && (undelimited
                || !delim.is_some_and(|d| {
                    d.cat() == Some(12) && (48..=57).contains(&d.chr()) || crate::defer::is_sym(d)
                }))
        {
            return Some(Some(tok));
        }
        // (a control sequence is none of the name's characters: they are all
        // the argument's)
        if crate::defer::is_job(tok) && delim.is_some_and(|d| d.as_cs().is_some()) {
            return Some(Some(tok));
        }
        match size_of(tok) {
            Some((Part::Head, _)) if undelimited => Some(Some(tok)),
            Some((Part::All, key)) if undelimited => {
                self.back_input(size_tok(Part::Tail, &key));
                Some(Some(size_tok(Part::Head, &key)))
            }
            _ => self
                .lift(|r| crate::defer::expand_any(r, tok))
                .map(|()| None),
        }
    }

    /// A step that may stop, on the token path: its halt raised
    /// ([`Run::raise`]), never returned.
    #[inline]
    pub(crate) fn lift<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> Option<T> {
        match f(self) {
            Ok(x) => Some(x),
            Err(h) => {
                self.raise(h);
                None
            }
        }
    }

    /// `pass_text` (§494): to the `\or`, `\else` or `\fi` at this level.
    /// A halt is raised, never returned.
    pub(crate) fn pass_text(&mut self) {
        self.in_skip = true;
        // (§494: `skip_line:=line`, for §336's message)
        self.skip_from = self.line_mark();
        let mut l = 0;
        let mut n = 0u64;
        let mut ended = false;
        loop {
            if !self.get_next() {
                // (the input ended inside the skipped text: TeX's skip
                // never meets an end, §362 checks a file's end and §336
                // puts a `\fi` there; returned as if at an `\else`, the
                // loops of §500 and §510 called this again for ever)
                if self.rd.halt.is_none() {
                    self.skip_ended(&mut ended);
                    if self.rd.halt.is_none() {
                        continue;
                    }
                }
                break;
            }
            if self.rd.halt.is_some() {
                break;
            }
            // (the command loop's checks, which a skip never reaches: a
            // run whose read moved stops, and one that skips for ever is
            // stuck, `Run::watchdog`)
            n += 1;
            if n.is_multiple_of(Self::HB_BATCH)
                && let Err(h) = self.skip_check()
            {
                self.raise(h);
                break;
            }
            if self.cur.cmd == cmd::FI_OR_ELSE {
                if l == 0 {
                    break;
                }
                if self.cur.chr == FI_CODE {
                    l -= 1;
                }
            } else if self.cur.cmd == cmd::IF_TEST {
                l += 1;
            }
        }
        self.in_skip = false;
    }

    /// [`Run::pass_text`] at the end of the run's input. At the end of all
    /// input (the job's text read to its end, `eof`), what TeX does at the
    /// end of the last file: §336's "Incomplete \if...; all text was
    /// ignored after line n" and a `\fi` inserted, once; at the end again
    /// (the `\fi` closed a conditional nested in the skipped text), §360's
    /// "*** (job aborted, no legal \end found)". At the end of a node's own
    /// input (an output routine's list, a text with no sibling to take),
    /// the text that follows is not the node's to read: it starves
    /// ([`Halt::Starve`]).
    #[cold]
    #[inline(never)]
    fn skip_ended(&mut self, ended: &mut bool) {
        if !self.rd.eof {
            return self.raise(crate::run::Halt::Starve);
        }
        if *ended {
            return self.raise(crate::run::Halt::Fatal);
        }
        *ended = true;
        if let Err(h) = self.incomplete_if(true) {
            self.raise(h);
        }
    }

    /// [`Run::pass_text`]'s check every [`Run::HB_BATCH`] tokens skipped.
    fn skip_check(&mut self) -> R<()> {
        self.cx.tick(Self::HB_BATCH)?;
        self.watchdog()
    }

    /// `get_x_token_or_active_char` (§506): `(cmd, chr)` for `\if`.
    fn x_char_or_active(&mut self) -> R<(u8, i32)> {
        self.get_x_token();
        self.ck()?;
        Ok(self.char_or_active())
    }

    /// The current token as `\if` and `\ifcat` compare it (§506).
    fn char_or_active(&self) -> (u8, i32) {
        // (XeTeX: every Unicode character, `too_big_usv` past them)
        let big = if self.xe { 0x10_FFFF } else { 255 };
        let (mut c, mut h) = (self.cur.cmd, self.cur.chr);
        if c == cmd::RELAX && h == crate::val::NO_EXPAND_FLAG {
            if self.cur.tok.cat() == Some(13) && !self.cur.tok.is_cs() {
                c = cmd::ACTIVE_CHAR;
                h = i32::try_from(self.cur.tok.chr()).unwrap_or(0);
            } else {
                c = cmd::ACTIVE_CHAR;
                h = big + 1;
            }
        }
        // (the codes past 255 of `\relax`, `\par`, `\span`, `\cr` and
        // `\crcr`: XeTeX's `too_big_usv` and kin, never a character)
        let special = self.xe
            && self.cur.tok.is_cs()
            && matches!(c, cmd::RELAX | cmd::TAB_MARK | cmd::CAR_RET | cmd::PAR_END)
            && (256..=258).contains(&h);
        if c > cmd::ACTIVE_CHAR || h > big || special {
            return (cmd::RELAX, big + 1);
        }
        (c, h)
    }

    /// One operand of `\if` or `\ifcat` (§506), where a file size's
    /// symbol is kept (docs/spec-relative-counters.md §2.4): all its
    /// digits taken there are the first digit's symbol taken and the
    /// rest's left on the input, as TeX takes one digit.
    fn if_operand(&mut self) -> R<IfOp> {
        use crate::defer::{Part, size_of, size_tok};
        let was = self.size_stop.replace(self.expand_depth);
        let got = self.x_char_or_active();
        self.size_stop = was;
        let (c, h) = got?;
        let t = self.cur.tok;
        if self.cur.cmd == cmd::SYM
            && let Some((part, key)) = size_of(t)
        {
            return Ok(match part {
                Part::All => {
                    self.back_input(size_tok(Part::Tail, &key));
                    IfOp::Digit(key)
                }
                Part::Head => IfOp::Digit(key),
                Part::Tail => IfOp::Tail(key),
            });
        }
        Ok(IfOp::Known(c, h))
    }

    /// A file size's first digit, read now (forced).
    fn size_head(&mut self, key: &str) -> R<(u8, i32)> {
        let d = crate::defer::size_digits(self, crate::defer::Part::Head, key)?;
        let c = d.chars().next().map_or(48, u32::from);
        Ok((cmd::OTHER_CHAR, i32::try_from(c).unwrap_or(48)))
    }

    /// `\if` (`cat` false) or `\ifcat` (§506). An operand that is a file
    /// size's digit (docs/spec-relative-counters.md §2.4: a non-empty
    /// digit string's first) is not read where the answer is the same
    /// for every digit: `\ifcat` against any token, `\if` against one
    /// whose character code is not a digit's (expl3's `\if:w
    /// \scan_stop: #1 \scan_stop:` on `\pdffilesize`). Elsewhere it is
    /// forced, an ordinary read of the size.
    fn if_char_cat(&mut self, cat: bool) -> R<bool> {
        let a = self.if_operand()?;
        if let IfOp::Known(m, n) = a {
            let b = self.if_operand()?;
            if let IfOp::Known(c, h) = b {
                return Ok(if cat { m == c } else { n == h });
            }
            return self.if_char_cat_sym(cat, a, Some(b));
        }
        self.if_char_cat_sym(cat, a, None)
    }

    /// [`Run::if_char_cat`] where an operand is a file size's digits:
    /// `a` the first operand, `b` the second where it was taken.
    #[cold]
    #[inline(never)]
    fn if_char_cat_sym(&mut self, cat: bool, a: IfOp, b: Option<IfOp>) -> R<bool> {
        let digit = |n: i32| (48..=57).contains(&n);
        let mut a = Some(a);
        let mut b = b;
        let a = loop {
            let x = match a.take() {
                Some(x) => x,
                None => self.if_operand()?,
            };
            match x {
                IfOp::Tail(key) => self.force_size(crate::defer::Part::Tail, &key)?,
                x => break x,
            }
        };
        let b = loop {
            let x = match b.take() {
                Some(x) => x,
                None => self.if_operand()?,
            };
            match x {
                IfOp::Tail(key) => {
                    if let IfOp::Known(m, n) = a
                        && self.tail_is_false(cat, m, n)?
                    {
                        return Ok(false);
                    }
                    self.force_size(crate::defer::Part::Tail, &key)?;
                }
                x => break x,
            }
        };
        let ((m, n), (c, h)) = match (a, b) {
            (IfOp::Known(m, n), IfOp::Known(c, h)) => ((m, n), (c, h)),
            (IfOp::Known(m, n), IfOp::Digit(key)) => {
                if cat {
                    return Ok(m == cmd::OTHER_CHAR);
                }
                if !digit(n) {
                    return Ok(false);
                }
                ((m, n), self.size_head(&key)?)
            }
            (IfOp::Digit(key), IfOp::Known(c, h)) => {
                if cat {
                    return Ok(c == cmd::OTHER_CHAR);
                }
                if !digit(h) {
                    return Ok(false);
                }
                (self.size_head(&key)?, (c, h))
            }
            (IfOp::Digit(k1), IfOp::Digit(k2)) => (self.size_head(&k1)?, self.size_head(&k2)?),
            (IfOp::Tail(_), _) | (_, IfOp::Tail(_)) => unreachable!("tails forced above"),
        };
        Ok(if cat { m == c } else { n == h })
    }

    /// A size symbol's digits forced onto the input, where TeX had them.
    fn force_size(&mut self, part: crate::defer::Part, key: &str) -> R<()> {
        let d = crate::defer::size_digits(self, part, key)?;
        self.push_toks(str_toks(&d));
        Ok(())
    }

    /// `\if`/`\ifcat`'s second operand the rest of a file size's digits
    /// (`Part::Tail`, possibly none) against a first operand (`m`, `n`):
    /// false, and that rest and the token after it taken, where it is
    /// false both ways: against the rest's first digit, and against the
    /// token after it (unexpandable, taken as it is), which TeX's
    /// operand is where the rest is empty. A false `\if` skips to its
    /// `\else` or `\fi`, and neither the digits nor an unexpandable
    /// token is one, so both ways skip the same. Else nothing taken.
    fn tail_is_false(&mut self, cat: bool, m: u8, n: i32) -> R<bool> {
        let on_digit = if cat {
            m == cmd::OTHER_CHAR
        } else if (48..=57).contains(&n) {
            return Ok(false);
        } else {
            false
        };
        if on_digit {
            return Ok(false);
        }
        self.get_token();
        self.ck()?;
        let t = self.cur.tok;
        if self.cur.cmd > cmd::MAX_COMMAND {
            self.back_input(t);
            return Ok(false);
        }
        let (c, h) = self.char_or_active();
        let same = if cat { m == c } else { n == h };
        if same {
            self.back_input(t);
            return Ok(false);
        }
        Ok(true)
    }

    /// §507: `\ifx`'s two tokens compared.
    fn if_x(&mut self) -> R<bool> {
        if !self.ifx_next()? {
            return Ok(false);
        }
        let (d1, one) = self.ifx_operand()?;
        if !self.ifx_next()? {
            return Ok(false);
        }
        let (d2, two) = self.ifx_operand()?;
        // (a digit of the job's date: read only against what may be one)
        if d1.is_some() && d1 == d2 {
            return Ok(true);
        }
        let other = |x: &Option<(u8, i32, IfxMacro)>| {
            x.as_ref()
                .is_some_and(|x| x.0 != cmd::OTHER_CHAR || (x.1 >= 0 && !(48..=57).contains(&x.1)))
        };
        if (d1.is_some() && other(&two)) || (d2.is_some() && other(&one)) {
            return Ok(false);
        }
        let (p, h1, m1) = self.ifx_known(d1, one)?;
        let (c2, h2, m2) = self.ifx_known(d2, two)?;
        if c2 != p {
            return Ok(false);
        }
        if c2 < cmd::CALL {
            let job = |h: i32| c2 == cmd::OTHER_CHAR && h == crate::val::JOB_FIRST;
            return match (job(h1), job(h2)) {
                (true, false) => self.job_first_is(h2),
                (false, true) => self.job_first_is(h1),
                _ => Ok(h2 == h1),
            };
        }
        let fast = if let (IfxMacro::At(a), IfxMacro::At(b)) = (&m1, &m2) {
            self.st.same_macro(*a, *b)
        } else {
            None
        };
        if fast == Some(true) {
            return Ok(true);
        }
        let get = |r: &Self, m: IfxMacro| match m {
            IfxMacro::No => None,
            IfxMacro::At(l) => r.st.macro_at(l),
            IfxMacro::Rc(x) => Some(x),
        };
        let (Some(a), Some(b)) = (get(self, m1), get(self, m2)) else {
            return Ok(false);
        };
        if fast.is_none() && (Rc::ptr_eq(&a, &b) || (a.params == b.params && a.body == b.body)) {
            return Ok(true);
        }
        // (bodies holding deferred reads' symbols: equal where TeX's
        // digits are, docs/spec-deferred-reads.md §2)
        let syms = |m: &Macro| {
            m.params
                .iter()
                .chain(m.body.iter())
                .any(|&t| crate::defer::is_sym(t))
        };
        if !syms(&a) && !syms(&b) {
            return Ok(false);
        }
        // (nor where they cannot be, whatever the symbols stand for: expl3
        // compares its stack of files, the job's name in it, with the
        // empty one at every file's end)
        if crate::defer::never_equal(&a.params, &b.params)
            || crate::defer::never_equal(&a.body, &b.body)
        {
            return Ok(false);
        }
        let d = |r: &mut Self, xs: &[Tok]| -> R<Vec<Tok>> {
            Ok(crate::defer::digits_of(r, xs)?.unwrap_or_else(|| xs.to_vec()))
        };
        let (pa, pb) = (d(self, &a.params)?, d(self, &b.params)?);
        let (ba, bb) = (d(self, &a.body)?, d(self, &b.body)?);
        Ok(pa == pb && ba == bb)
    }

    /// One side of `\ifx` (§507): the current token's command code, its
    /// modifier (0 for a macro), and its macro if it is one: a decoded
    /// meaning of the run's table by its location, read in place.
    /// `\\ifx`'s operand fetched: a derived name's symbol kept
    /// ([`Run::d_ok`]), its meaning read through the derived read.
    fn ifx_next(&mut self) -> R<bool> {
        (self.d_ok, self.job_ok) = (true, true);
        let b = self.get_next();
        (self.d_ok, self.job_ok) = (false, false);
        self.ck()?;
        Ok(b)
    }

    /// `\\ifx`'s operand just fetched: a digit of the job's date by its
    /// token, unread, else its side. (Any other deferred read's symbol: TeX
    /// compared its first digit.)
    #[allow(clippy::type_complexity)]
    fn ifx_operand(&mut self) -> R<(Option<Tok>, Option<(u8, i32, IfxMacro)>)> {
        let t = self.cur.tok;
        if self.cur.cmd == cmd::SYM && crate::defer::date_digit(t).is_some() {
            return Ok((Some(t), None));
        }
        self.unsym_cur()?;
        Ok((None, Some(self.ifx_side()?)))
    }

    /// The side of an operand of [`Run::ifx_operand`], a digit read.
    fn ifx_known(
        &mut self,
        t: Option<Tok>,
        x: Option<(u8, i32, IfxMacro)>,
    ) -> R<(u8, i32, IfxMacro)> {
        if let Some(x) = x {
            return Ok(x);
        }
        let d = match t {
            Some(t) => crate::defer::digits_str(self, t)?.unwrap_or_default(),
            None => String::new(),
        };
        let c = d.bytes().next().map_or(48, i32::from);
        Ok((cmd::OTHER_CHAR, c, IfxMacro::No))
    }

    fn ifx_side(&mut self) -> R<(u8, i32, IfxMacro)> {
        if self.cur.cmd == cmd::SYM && crate::defer::is_dname(self.cur.tok) {
            let t = self.cur.tok;
            let m = crate::defer::dname_meaning(self, t)?;
            let (c, h) = m.cmd_chr();
            return Ok(match m {
                Mean::Macro(x) => (c, 0, IfxMacro::Rc(x)),
                _ => (c, h, IfxMacro::No),
            });
        }
        let (c, h) = (self.cur.cmd, self.cur.chr);
        if self.interp.is_none()
            && !(c == cmd::RELAX && h == crate::val::NO_EXPAND_FLAG)
            && !self.cur.tok.is_frozen_cs()
            && let Some(i) = self.cur.tok.cs_index()
        {
            let l = crate::state::Loc::try_from(crate::fields::MEAN_BASE + i).unwrap_or(u32::MAX);
            if let Some(e) = self.st.meaning_entry(l) {
                return Ok(if crate::state::State::entry_is_macro(&e) {
                    (c, 0, IfxMacro::At(l))
                } else {
                    (c, h, IfxMacro::No)
                });
            }
        }
        let t = self.cur.tok;
        let m = self.cur_mean()?;
        let (c, h) = self.cur_cmd_chr_for_ifx(t, &m);
        Ok(match m {
            Mean::Macro(x) => (c, h, IfxMacro::Rc(x)),
            _ => (c, h, IfxMacro::No),
        })
    }

    /// `\fi`, `\else`, `\or` (§510), a conditional begun before this
    /// node ended from the stack it left ([`Run::load_cond_stack`]).
    fn fi_or_else(&mut self) -> R<()> {
        if self.conds.is_empty() {
            self.load_cond_stack()?;
        }
        // (outside every conditional TeX's limit is `normal`, and a `\fi`,
        // `\else` or `\or` there is extra; that is known where the run
        // read the conditionals the nodes before it left, a document's
        // node, [`Run::load_cond_stack`]; another takes them as open)
        let outside = if self.cond_loaded {
            NORMAL_LIMIT
        } else {
            OUTSIDE_LIMIT
        };
        let limit = self.conds.last().copied().unwrap_or(outside);
        if self.cur.chr > i32::from(limit) {
            if limit == IF_CODE {
                self.insert_relax();
            } else {
                // §510: "Extra \or", "\else", "\fi", ignored
                let what = match self.cur.chr {
                    FI_CODE => "\\fi",
                    ELSE_CODE => "\\else",
                    _ => "\\or",
                };
                self.log("error", &format!("Extra {what}"))?;
            }
        } else {
            while self.cur.chr != FI_CODE {
                self.pass_text();
                self.ck()?;
            }
            self.muts += 1;
            self.conds.pop();
            self.if_codes.truncate(self.conds.len());
        }
        Ok(())
    }

    /// `conditional` (§498–§509).
    #[allow(clippy::too_many_lines)]
    pub(crate) fn conditional(&mut self) -> R<()> {
        self.muts += 1;
        self.conds.push(IF_CODE);
        let save = self.conds.len();
        crate::etex::if_begin(self, self.cur.chr);
        let negate = self.cur.chr >= crate::etex::UNLESS_CODE;
        let this_if = self.cur.chr % crate::etex::UNLESS_CODE;
        let b = match this_if {
            0 | 1 => self.if_char_cat(this_if == 1)?,
            2 => {
                // (`\ifnum`: an operand that is a macro's number is read as
                // the comparison's outcome alone, `crate::scan::Num`)
                use crate::scan::Num;
                let a = self.scan_int_num()?;
                self.skip_blanks_x()?;
                let rel = match self.cur.tok {
                    _ if self.cur.tok.cat() == Some(12)
                        && (60..=62).contains(&self.cur.tok.chr()) =>
                    {
                        self.cur.tok.chr()
                    }
                    _ => {
                        let t = self.cur.tok;
                        self.back_input(t);
                        61
                    }
                };
                let b = self.scan_int_num()?;
                // (the order of the first operand against the second)
                let o = match (a, b) {
                    (Num::Int(n), Num::Int(x)) => order(n, x),
                    (Num::Macro(t, neg), Num::Int(x)) => {
                        // (-m against x is m against -x, reversed)
                        if neg {
                            -self.num_order(t, -i64::from(x))?
                        } else {
                            self.num_order(t, i64::from(x))?
                        }
                    }
                    (Num::Int(n), Num::Macro(t, neg)) => {
                        if neg {
                            self.num_order(t, -i64::from(n))?
                        } else {
                            -self.num_order(t, i64::from(n))?
                        }
                    }
                    (Num::Reg(l, j), Num::Int(x)) => self.reg_order(l, j, x)?,
                    (Num::Int(n), Num::Reg(l, j)) => -self.reg_order(l, j, n)?,
                    (a, b) => {
                        let (n, x) = (self.num_int(a)?, self.num_int(b)?);
                        order(n, x)
                    }
                };
                match rel {
                    60 => o < 0,
                    61 => o == 0,
                    _ => o > 0,
                }
            }
            3 => {
                let n = self.scan_normal_dimen()?;
                self.skip_blanks_x()?;
                let rel = match self.cur.tok {
                    _ if self.cur.tok.cat() == Some(12)
                        && (60..=62).contains(&self.cur.tok.chr()) =>
                    {
                        self.cur.tok.chr()
                    }
                    _ => {
                        let t = self.cur.tok;
                        self.back_input(t);
                        61
                    }
                };
                let x = self.scan_normal_dimen()?;
                match rel {
                    60 => n < x,
                    61 => n == x,
                    _ => n > x,
                }
            }
            4 => self.scan_int()? % 2 != 0,
            5..=8 => {
                // (§1370: `mode:=0` while a `\write` is expanded, no test true)
                let m = if self.mode_zero { 0 } else { self.mode()?.m };
                match this_if {
                    5 => m.abs() == 1,
                    6 => m.abs() == 102,
                    7 => m.abs() == 203,
                    _ => m < 0,
                }
            }
            9..=11 => {
                let n = self.scan_eight_bit_int()?;
                let bx = self.box_reg(n)?;
                match bx {
                    None => this_if == 9,
                    Some(b) => {
                        let hl = crate::nodes::box_is_h(self.v, b);
                        match this_if {
                            9 => false,
                            10 => hl,
                            _ => !hl,
                        }
                    }
                }
            }
            12 => {
                // §507: `scanner_status:=normal` while the two tokens are
                // read (a file's end between them is no runaway, §336)
                let was = self.rd.scanner.take();
                let r = self.if_x();
                self.rd.scanner = was;
                r?
            }
            13 => {
                let n = self.scan_four_bit_int()?;
                let st = self.get(&format!("read:{n}"))?;
                st.is_none_or(|x| self.v.with(x, |y| matches!(y, Value::Unit)))
            }
            14 => true,
            15 => false,
            17.. => crate::etex::if_test(self, this_if)?,
            _ => {
                // §509
                let mut n = self.scan_int()?;
                while n != 0 {
                    self.pass_text();
                    self.ck()?;
                    if self.conds.len() == save {
                        if self.cur.chr == OR_CODE {
                            n -= 1;
                        } else {
                            self.common_ending(save);
                            return Ok(());
                        }
                    } else if self.cur.chr == FI_CODE {
                        self.muts += 1;
                        self.conds.pop();
                        self.if_codes.truncate(self.conds.len());
                    }
                }
                self.change_if_limit(OR_CODE, save);
                return Ok(());
            }
        };
        if b != negate {
            self.change_if_limit(ELSE_CODE, save);
            return Ok(());
        }
        // §500
        loop {
            self.pass_text();
            self.ck()?;
            if !self.has_cur_cond(save) {
                // the input ended
                break;
            }
            if self.conds.len() == save {
                if self.cur.chr != OR_CODE {
                    break;
                }
                // (§500: an `\or` of this conditional, not an `\ifcase`)
                self.log("error", "Extra \\or")?;
            } else if self.cur.chr == FI_CODE {
                self.muts += 1;
                self.conds.pop();
                self.if_codes.truncate(self.conds.len());
            }
        }
        self.common_ending(save);
        Ok(())
    }

    fn has_cur_cond(&self, save: usize) -> bool {
        self.conds.len() >= save
    }

    fn cur_cmd_chr_for_ifx(&self, _t: Tok, m: &Mean) -> (u8, i32) {
        (
            self.cur.cmd,
            if matches!(m, Mean::Macro(_)) {
                0
            } else {
                self.cur.chr
            },
        )
    }

    fn common_ending(&mut self, save: usize) {
        if self.cur.chr == FI_CODE {
            self.muts += 1;
            self.conds.truncate(save - 1);
            self.if_codes.truncate(self.conds.len());
        } else {
            self.change_if_limit(FI_CODE, save);
        }
    }

    fn change_if_limit(&mut self, l: i32, save: usize) {
        if let Some(x) = self.conds.get_mut(save - 1) {
            *x = u8::try_from(l).unwrap_or(4);
        }
    }

    /// `the_toks` (§465–§466): a halt is raised, never returned (the
    /// list is then empty).
    pub(crate) fn the_toks(&mut self) -> Vec<Tok> {
        self.lift(Self::the_toks_r).unwrap_or_default()
    }

    fn the_toks_r(&mut self) -> R<Vec<Tok>> {
        if self.cur.cmd == cmd::THE && self.cur.chr != 0 {
            return crate::etex::the_toks(self);
        }
        let in_text = std::mem::take(&mut self.the_in_text);
        self.get_x_token();
        self.ck()?;
        // (`\inputlineno` into the text of a line for the log: its number
        // made when the log is laid out, [`crate::log::LINE_MARK`])
        if in_text && self.cur.cmd == cmd::LAST_ITEM && self.cur.chr == 3 {
            let m = self.line_mark();
            let mut marks = self.log_marks.take().unwrap_or_default();
            let s = self.line_for_log(m, &mut marks);
            self.log_marks = Some(marks);
            let s = s?;
            return Ok(if s == crate::log::LINE_MARK.to_string() {
                vec![Tok::ch(12, u32::from(crate::log::LINE_MARK))]
            } else {
                str_toks(&s)
            });
        }
        // (a page-layer register alone, unread, in a piece: its symbol,
        // docs/spec-deferred-reads.md §2)
        self.defer_ok = self.defer_allowed();
        let val = self.scan_something_internal(5, false);
        self.defer_ok = false;
        let val = val?;
        if let Some((loc, j)) = self.defer_sym.take() {
            return Ok(vec![crate::defer::symbol_with(self, loc, j)]);
        }
        if let Some(loc) = self.defer_hit.take() {
            return Ok(vec![crate::defer::symbol_for(self, loc)]);
        }
        Ok(match val {
            crate::scan::IVal::Toks(t) => t,
            crate::scan::IVal::Ident(f) => vec![self.font_id_tok(f)?],
            other => {
                let mut s = String::new();
                other.print(&mut s);
                str_toks(&s)
            }
        })
    }

    /// The font identifier token of font `f` (§1257: `font_id_text`).
    pub(crate) fn font_id_tok(&mut self, f: i64) -> R<Tok> {
        let x = self.font_get(f, crate::fields::FontCell::Id)?;
        let name = x.map_or_else(|| "nullfont".to_owned(), |x| str_of(self.v, x));
        Ok(Tok::cs(&format!("\u{10FFFE}F{f}\u{2}{name}")))
    }

    /// `conv_toks` (§470–§472).
    fn conv_toks(&mut self) -> R<()> {
        let c = self.cur.chr;
        if c == 0 {
            // (`\number`: its digits onto the input, §465, no string made;
            // a page-layer register alone, unread, in a piece: its symbol,
            // docs/spec-deferred-reads.md §2)
            let n = self.scan_int_deferring()?;
            if let Some((loc, j)) = self.defer_sym.take() {
                let t = crate::defer::symbol_with(self, loc, j);
                self.push_toks([t]);
                return Ok(());
            }
            if let Some(loc) = self.defer_hit.take() {
                let t = crate::defer::symbol_for(self, loc);
                self.push_toks([t]);
                return Ok(());
            }
            self.push_number(n);
            return Ok(());
        }
        let mut s = String::new();
        match c {
            1 => {
                let n = self.scan_int()?;
                print::print_roman_int(&mut s, i64::from(n));
            }
            2 => {
                self.get_token();
                self.ck()?;
                self.unsym_cur()?;
                let esc = i64::from(self.ipar(crate::fields::Par::escapechar)?);
                if self.cur.is_cs() {
                    print::sprint_cs(&mut s, self.cur.tok, esc);
                } else {
                    print::push_code(&mut s, self.cur.tok.chr());
                }
            }
            3 => {
                self.get_token();
                self.ck()?;
                self.unsym_cur()?;
                let (t, m) = (self.cur.tok, self.cur_mean()?);
                let (c, h) = (self.cur.cmd, self.cur.chr);
                let _ = t;
                self.print_meaning(&mut s, &m, c, h)?;
            }
            4 => {
                let f = self.scan_font_ident()?;
                self.print_font_name(&mut s, f)?;
            }
            _ => {
                if let Some(t) = crate::defer::job_symbol(self) {
                    self.push_toks([t]);
                    return Ok(());
                }
                s = self.job_name()?;
            }
        }
        self.push_toks(str_toks(&s));
        Ok(())
    }

    /// `\jobname`'s characters (§472).
    pub(crate) fn job_name(&mut self) -> R<String> {
        // (observe: what in a load looks at the name, so that its kept run
        // serves no document of another)
        if self.rec_load && crate::exec::obs_flag!("PHITEX_MEMO_WHY") {
            eprintln!(
                "memo-why: load {} looks at the job's name at {} in {}",
                self.cx.node().raw(),
                self.trace_line(),
                self.trace_macros()
            );
        }
        let j = self.get_loc(crate::fields::cell::JOBNAME)?;
        let j = j.map_or_else(|| "texput".to_owned(), |x| str_of(self.v, x));
        Ok(print_file_name(&j))
    }

    /// The first character of `\jobname`'s (§472).
    pub(crate) fn job_first(&mut self) -> R<u32> {
        Ok(self.job_name()?.chars().next().map_or(0, u32::from))
    }

    /// Whether `\jobname`'s first character is `c`: asked of what that
    /// character is ([`crate::val::job_first_projection`]) where it can tell.
    pub(crate) fn job_first_is(&mut self, c: i32) -> R<bool> {
        use crate::val::{JOB_ALNUM, job_first_class};
        let l = crate::fields::cell::JOBNAME;
        let is = if self.st.is_loaded(l) || self.lazy_pre(l) {
            None
        } else {
            let f = self.loc_field(l);
            let p = phitex_defuse::PathId::of_proj(self.ops.job_first_proj);
            let x = self.cx.read_path(f, p)?;
            let is = x.map_or_else(|| job_first_class("texput"), |x| int_of(self.v, x));
            let alnum = u8::try_from(c).is_ok_and(|c| c.is_ascii_alphanumeric());
            match is {
                JOB_ALNUM => (!alnum).then_some(false),
                x => Some(x == i64::from(c)),
            }
        };
        match is {
            Some(is) => Ok(is),
            None => Ok(self.job_first()? == c.cast_unsigned()),
        }
    }

    /// The job name's symbol, or its date's digit's, as the current token
    /// where TeX takes one token, not a list ([`crate::defer::job_symbol`]):
    /// its first character instead, the rest on the input.
    #[inline]
    pub(crate) fn unjob_cur(&mut self) -> R<()> {
        if self.cur.cmd == cmd::SYM
            && (crate::defer::is_job(self.cur.tok)
                || crate::defer::date_digit(self.cur.tok).is_some())
        {
            self.unsym_cur()?;
        }
        Ok(())
    }

    /// `n`'s digits onto the input, as `\number` gives them (§465).
    pub(crate) fn push_number(&mut self, n: i32) {
        let mut buf = [Tok::c(0); 11];
        let mut k = buf.len();
        let mut x = n.unsigned_abs();
        loop {
            k -= 1;
            buf[k] = Tok::ch(12, u32::from(b'0') + x % 10);
            x /= 10;
            if x == 0 {
                break;
            }
        }
        if n < 0 {
            k -= 1;
            buf[k] = Tok::ch(12, u32::from(b'-'));
        }
        self.push_toks(&buf[k..]);
    }

    /// A deferred read's symbol as the current token where a command
    /// takes the token unexpanded (`\string`, `\meaning`, `\ifx`): TeX
    /// had its digits there, so they are put on the input and the first
    /// taken instead.
    pub(crate) fn unsym_cur(&mut self) -> R<()> {
        while self.cur.cmd == cmd::SYM {
            let t = self.cur.tok;
            let Some(d) = crate::defer::digits_str(self, t)? else {
                break;
            };
            self.push_toks(str_toks(&d));
            self.get_token();
            self.ck()?;
        }
        Ok(())
    }

    pub(crate) fn print_font_name(&mut self, s: &mut String, f: i64) -> R<()> {
        let info = self.font_get(f, crate::fields::FontCell::Info)?;
        if let Some(info) = info {
            let xs = crate::val::list_of(self.v, info);
            let name = xs.first().map(|&x| str_of(self.v, x)).unwrap_or_default();
            // (XeTeX: a native font's name quoted, with `'` where it
            // holds `"`)
            let native = self.xe
                && xs
                    .get(3)
                    .is_some_and(|&x| crate::native::native_spec(self.v, x).is_some());
            let quote = if name.contains('"') { '\'' } else { '"' };
            if native {
                s.push(quote);
            }
            s.push_str(&name);
            if native {
                s.push(quote);
            }
            let size = xs.get(1).map_or(0, |&x| int_of(self.v, x));
            let dsize = xs.get(2).map_or(0, |&x| int_of(self.v, x));
            if size != dsize {
                s.push_str(" at ");
                print::print_scaled(s, i32::try_from(size).unwrap_or(0));
                s.push_str("pt");
            }
        } else {
            s.push_str("nullfont");
        }
        Ok(())
    }

    /// `print_meaning` (§296) with `print_cmd_chr` (§298 and the others).
    pub(crate) fn print_meaning(&mut self, s: &mut String, m: &Mean, c: u8, h: i32) -> R<()> {
        let esc = i64::from(self.ipar(crate::fields::Par::escapechar)?);
        match m {
            Mean::Macro(mac) => {
                if mac.flags & crate::etex::PROTECTED != 0 {
                    print::print_esc(s, "protected", esc);
                    if mac.flags.trailing_zeros() >= 2 {
                        s.push(' ');
                    }
                }
                match mac.flags & 3 {
                    0 => s.push_str("macro"),
                    1 => print::print_esc(s, "long macro", esc),
                    2 => print::print_esc(s, "outer macro", esc),
                    _ => {
                        print::print_esc(s, "long", esc);
                        print::print_esc(s, "outer macro", esc);
                    }
                }
                s.push(':');
                self.show_macro(s, mac, esc)?;
            }
            Mean::Undefined => s.push_str("undefined"),
            Mean::JobFirst => {
                let m = Mean::Char(cmd::OTHER_CHAR, self.job_first()?);
                self.print_meaning(s, &m, c, h)?;
            }
            Mean::Char(cat, ch) => {
                if let Some(n) = print::chr_cmd_name(*cat) {
                    s.push_str(n);
                    print::push_code(s, *ch);
                }
            }
            Mean::CharDef(n) => {
                print::print_esc(s, "char", esc);
                print::print_hex(s, *n);
            }
            Mean::MathCharDef(n) if *n >= crate::xetex::U_MATH => {
                // (XeTeX's `XeTeX_math_given`)
                #[allow(clippy::cast_possible_truncation)]
                let (class, fam, ch) = crate::xetex::math_fields(*n as i32);
                print::print_esc(s, "Umathchar", esc);
                print::print_hex(s, i64::from(class));
                print::print_hex(s, i64::from(fam));
                print::print_hex(s, i64::from(ch));
            }
            Mean::MathCharDef(n) => {
                print::print_esc(s, "mathchar", esc);
                print::print_hex(s, *n);
            }
            Mean::Font(f) => {
                s.push_str("select font ");
                self.print_font_name(s, *f)?;
            }
            Mean::Reg(rc, loc) => {
                let (name, base) = match *rc {
                    cmd::ASSIGN_INT => ("count", crate::val::COUNT_BASE),
                    cmd::ASSIGN_DIMEN => ("dimen", crate::val::SCALED_BASE),
                    cmd::ASSIGN_GLUE => ("skip", crate::val::SKIP_BASE),
                    cmd::ASSIGN_MU_GLUE => ("muskip", crate::val::MU_SKIP_BASE),
                    _ => ("toks", crate::val::TOKS_BASE),
                };
                print::print_esc(s, name, esc);
                print::print_int(s, i64::from(loc - base));
            }
            Mean::NotExpanded => print::print_esc(s, "relax", esc),
            Mean::Prim(name, pc, _) => {
                if *pc == cmd::SET_FONT {
                    s.push_str("select font ");
                    self.print_font_name(s, 0)?;
                } else {
                    print::print_esc(s, name, esc);
                }
                if c == cmd::TOP_BOT_MARK && h < crate::etex::MARKS_CODE {
                    s.push(':');
                    let name = ["top", "first", "bot", "splitfirst", "splitbot"]
                        [usize::try_from(h).unwrap_or(0).min(4)];
                    let mk = crate::etex::mark_read(self, name, 0)?;
                    let toks = crate::val::toks_of(self.v, mk);
                    self.show_toks_into(s, &toks)?;
                }
            }
        }
        Ok(())
    }

    fn show_macro(&mut self, s: &mut String, m: &Macro, _esc: i64) -> R<()> {
        let mut all = m.params.clone();
        all.push(crate::val::end_match());
        all.extend(m.body.iter().copied());
        self.show_toks_into(s, &all)
    }

    /// [`Run::show_toks_into`] of `toks` as two parts: before token `at`
    /// and from it (§319's pseudoprint: one list, its `#` kept across).
    pub(crate) fn show_toks_split(&mut self, toks: &[Tok], at: usize) -> R<(String, String)> {
        let mut s = String::new();
        let k = self.show_toks_at(&mut s, toks, at)?;
        let b = s.split_off(k);
        Ok((s, b))
    }

    /// `show_token_list` with the current `\escapechar` and category codes.
    pub(crate) fn show_toks_into(&mut self, s: &mut String, toks: &[Tok]) -> R<()> {
        self.show_toks_at(s, toks, usize::MAX).map(|_| ())
    }

    /// [`Run::show_toks_into`], the length of what it printed before token
    /// `at` returned (the whole where `at` is past the end).
    fn show_toks_at(&mut self, s: &mut String, toks: &[Tok], at: usize) -> R<usize> {
        // (a deferred read's symbol prints its digits: forced in a piece,
        // resolved in a finisher, docs/spec-deferred-reads.md §2)
        let digits = crate::defer::digits_of(self, toks)?;
        // (the place read, in the list with the digits in)
        let at = match (&digits, toks.get(..at)) {
            (Some(_), Some(before)) => {
                crate::defer::digits_of(self, before)?.map_or(at, |d| d.len())
            }
            _ => at,
        };
        let toks = digits.as_deref().unwrap_or(toks);
        let esc = i64::from(self.ipar(crate::fields::Par::escapechar)?);
        // single-character names: their current category code (§262)
        let mut cats: crate::FxHashMap<u32, i64> = crate::FxHashMap::default();
        for t in toks {
            if let Some(n) = t.as_cs() {
                let mut cs = n.chars();
                if let (Some(c), None) = (cs.next(), cs.next()) {
                    let k = u32::from(c);
                    if let std::collections::hash_map::Entry::Vacant(e) = cats.entry(k) {
                        e.insert(i64::from(self.cat(k)?));
                    }
                }
            }
        }
        Ok(print::show_toks_split(s, toks, at, esc, &mut |c| {
            cats.get(&c).copied().unwrap_or(12)
        }))
    }

    /// `\endinput` (§362): the rest of the current file is skipped once
    /// its current line is done. The rest may be in the siblings that
    /// follow (a run's leftover input becomes children): they are pulled
    /// in until the file's end marker is reached.
    // (out of line: its pruning's locals are no frame of `expand_other`,
    // which every nested expansion holds, `phitex_defuse::WORKER_STACK`)
    #[inline(never)]
    fn end_input(&mut self) -> R<()> {
        loop {
            if self.end_input_prune() || !self.pull()? {
                break;
            }
        }
        crate::etex::force_eof(self);
        Ok(())
    }

    /// `start_input` (§537): the file's lines are read next; a marker
    /// prints its `)` when it ends.
    fn start_input(&mut self) -> R<()> {
        let name = self.scan_file_name()?;
        // (a pipe, with shell escape on: the command's output read as the
        // file, its name the whole `|cmd`, tex.ch's `open_in_or_pipe`)
        if let Some(cmd) = name.strip_prefix('|')
            && self.int32("shellescape")? != 0
        {
            let Some(text) = self.pipe_text(cmd)? else {
                self.log_bare("I can't find file")?;
                return self.fatal("*** (job aborted, file error in nonstop mode)");
            };
            self.log("open", &name)?;
            self.push_toks([Tok::cs("\u{10FFFE}eof")]);
            let f = crate::run::FileRest::new(self.v, self.v.str(&text), 0, self.v.str(&name));
            self.input.push_file(f);
            return Ok(());
        }
        // (kpathsea's `tex` format: `name.tex` first unless the name has
        // one of its suffixes, then `name`, [`Run::tex_key`]: the name
        // found is the key its read-back and its cut are read by)
        let key = self.tex_key(&name)?;
        // (a file the job writes whose text the client gave, not read
        // back yet: read back from that text here, its read-back point,
        // `Run::seed_written`)
        self.seed_written(&key)?;
        // (a document's `\input`: a file the client cut, its text not
        // read, `Run::read_cut`; else its text)
        let cut = if self.doc { self.read_cut(&key)? } else { None };
        if let Some(x) = cut {
            // (a document's `\input` of a file the client cut places the
            // file's text as the nodes after this one, so the name it was
            // given decides which nodes those are. Where a node before this
            // one has not run yet and may define what this run read (its
            // name's macros among it), the name may be a guess that text
            // changes: the run waits for it, as a read-on waits for the
            // text before it (`Run::pull`), and that node's commit runs it
            // again. ltnews's `\input{ltnews\theissue}` run while
            // `\theissue` was not yet defined opened `ltnews.tex` itself, 82
            // times at -j4, its 101 pieces placed, run and removed each
            // time, accl 24936; a wait for every node before (csquotes)
            // never ended, accl 24991.)
            let read: Vec<phitex_defuse::Field> = {
                let mut fs: Vec<phitex_defuse::Field> =
                    self.cx.fields_read_since(0).map(|(_, f)| f).collect();
                fs.sort_unstable_by_key(|f| f.0.raw());
                fs.dedup();
                fs
            };
            let h = self.cx.hole_before_defining(&read)?;
            if crate::exec::obs_flag!("PHITEX_INPUT_TRACE") {
                eprintln!(
                    "input-wait: node {} file {key} read {} hole {:?}",
                    self.cx.node().raw(),
                    read.len(),
                    h.map(phitex_defuse::NodeId::raw)
                );
            }
            if h.is_some() {
                return Err(crate::run::Halt::Hole);
            }
            let path = crate::val::list_of(self.v, x)[0];
            self.log("open", &str_of(self.v, path))?;
            self.push_toks([Tok::cs("\u{10FFFE}eof")]);
            let f = crate::run::FileRest::cut(self.v, self.v.str(&key), path);
            self.input.push_file(f);
            return Ok(());
        }
        let Some(x) = self.read_file_lazy(&key)? else {
            // §530: in the nonstop modes (a build's, [`Run::fatal`]) the
            // job ends
            self.log_bare("I can't find file")?;
            return self.fatal("*** (job aborted, file error in nonstop mode)");
        };
        let xs = crate::val::list_of(self.v, x);
        if xs.len() < 2 {
            self.log_bare("I can't find file")?;
            return self.fatal("*** (job aborted, file error in nonstop mode)");
        }
        // (a job-written file whose read-back only defines: its
        // definitions from the per-field loop-backs; the text, when this
        // run wrote it, is read as TeX reads it, `\enddocument`'s `.aux`
        // with its `\@writefile` lines and the errors its end gives where
        // it is read)
        self.read_back(&key)?;
        let text = xs[1];
        let path = str_of(self.v, xs[0]);
        self.log("open", &path)?;
        self.push_toks([Tok::cs("\u{10FFFE}eof")]);
        // (a file the job writes: its units, read where a run reads its
        // lines, a piece each where it slices, `Run::doc_file_regions`)
        let f = match xs.get(2) {
            Some(&order) if text == phitex_defuse::ValueId::UNIT => {
                // (a file the job writes read back as its text: its lines
                // are read under the state here too, [`Run::pre_value`])
                self.mark_read_point(&key)?;
                self.note_read_back(&key)?;
                crate::run::FileRest::written(self.v, order, xs[0])
            }
            // (a tool's output, `crate::tools::ToolRun`: read inline, what
            // the tool said reported here, where its output is read)
            Some(&m) if self.v.as_int(m).is_some() => {
                if let Some(&said) = xs.get(3) {
                    for s in crate::val::list_of(self.v, said) {
                        let e = crate::val::list_of(self.v, s);
                        // (a warning either way: the tool's errors are
                        // not TeX's, and pdflatex's run does not fail on
                        // them)
                        if let [_, msg] = e[..] {
                            self.diag(false, &str_of(self.v, msg));
                        }
                    }
                }
                crate::run::FileRest::inline(self.v, text, xs[0])
            }
            _ => crate::run::FileRest::new(self.v, text, 0, xs[0]),
        };
        if crate::exec::obs_flag!("PHITEX_WFILE_TRACE") && f.units.is_some() {
            // (whether the run stops at the file, its units the region
            // children, `Run::has_input`, or reads it inline: and why)
            eprintln!(
                "wfile: {key} opened in node {}: units {}, sliceable {}, document run {}, own groups open {}, levels {:?}",
                self.cx.node().raw(),
                f.units.as_ref().map_or(0, |u| u.len()),
                f.sliceable,
                self.doc,
                self.nest.len(),
                self.input.levels.iter().map(|l| l.kind).collect::<Vec<_>>()
            );
        }
        self.input.push_file(f);
        Ok(())
    }

    /// `scan_file_name` (§526).
    pub(crate) fn scan_file_name(&mut self) -> R<String> {
        Ok(self.scan_file_name_q()?.0)
    }

    /// [`Run::scan_file_name`], and whether a `\"` was in it (XeTeX's
    /// `quoted_filename`).
    pub(crate) fn scan_file_name_q(&mut self) -> R<(String, bool)> {
        let mut was_quoted = false;
        // (tex.ch's scan_file_name since TeX Live 2020: the next
        // non-blank non-relax non-call token; a left brace begins a name
        // in braces, `scan_file_name_braced`: the balanced text expanded
        // as `\edef` expands, printed as `show_token_list` prints it,
        // spaces kept, a `"` toggling quoting as `more_name` does)
        self.skip_blanks_relax_x()?;
        let mut name = String::new();
        if self.cur.cmd == cmd::LEFT_BRACE {
            let t = self.cur.tok;
            self.back_input(t);
            let (_, body) = self.scan_toks(false, true);
            self.ck()?;
            let mut s = String::new();
            self.show_toks_into(&mut s, &body)?;
            for c in s.chars() {
                if c == '"' {
                    was_quoted = true;
                } else {
                    name.push(c);
                }
            }
            return Ok((name, was_quoted));
        }
        let mut quoted = false;
        loop {
            if self.cur.cmd > cmd::OTHER_CHAR
                || (self.cur.chr > 255 && !self.xe)
                || self.cur.is_cs() && !matches!(self.cur_mean()?, Mean::Char(..))
            {
                let t = self.cur.tok;
                self.back_input(t);
                break;
            }
            // web2c's more_name (tex.ch, §516): a `"` toggles quoting
            // and is not part of the name; a space ends it unquoted
            if self.cur.chr == 32 && !quoted {
                break;
            }
            if self.cur.chr == 34 {
                quoted = !quoted;
                was_quoted = true;
            } else {
                print::push_code(&mut name, u32::try_from(self.cur.chr).unwrap_or(0));
            }
            self.get_x_token();
            self.ck()?;
        }
        if crate::exec::obs_flag!("PHITEX_CMD_TRACE") && self.cmd_traced() {
            eprintln!(
                "cmd-trace {} file name {name:?} ended by {:?} cmd {} chr {}",
                self.cx.node().raw(),
                self.cur.tok,
                self.cur.cmd,
                self.cur.chr
            );
        }
        Ok((name, was_quoted))
    }
}

/// A file name as web2c's `print_file_name` prints it (tex.ch): in
/// quotes when it holds a space (its own quotes left out), else as it
/// is. `\jobname` of `pdflatex "my paper.tex"` is `"my paper"`, so that
/// LaTeX's `\jobname.aux` is one file name, not `my` and some text.
pub(crate) fn print_file_name(name: &str) -> String {
    if name.contains(' ') {
        format!("\"{}\"", name.replace('"', ""))
    } else {
        name.to_owned()
    }
}

/// The lines of a file's text, each with its end of line.
pub(crate) fn split_lines(text: &str) -> Vec<String> {
    let crs = cr_lines(text);
    let text = crs.as_deref().unwrap_or(text);
    let mut out: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
    if out.last().is_some_and(std::string::String::is_empty) {
        out.pop();
    }
    out
}

/// `text` with each carriage return that no line feed follows made a
/// line feed, `None` if it has none: web2c's `input_line` ends a line at
/// either (a CR LF is one end, its CR trimmed with the line's trailing
/// blanks). The same length, so places in it stay.
pub(crate) fn cr_lines(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let lone = |i: usize| b[i] == b'\r' && b.get(i + 1) != Some(&b'\n');
    if !b.contains(&b'\r') || !(0..b.len()).any(lone) {
        return None;
    }
    let out: Vec<u8> = (0..b.len())
        .map(|i| if lone(i) { b'\n' } else { b[i] })
        .collect();
    String::from_utf8(out).ok()
}

/// `str_toks` (§464).
pub(crate) fn str_toks(s: &str) -> Vec<Tok> {
    let mut v = Vec::with_capacity(s.len());
    v.extend(s.chars().map(char_tok));
    v
}

fn char_tok(c: char) -> Tok {
    if c == ' ' {
        crate::val::space_tok()
    } else {
        Tok::ch(12, u32::from(c))
    }
}

/// The order of `a` against `b`: -1, 0 or 1.
fn order(a: i32, b: i32) -> i64 {
    match a.cmp(&b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// One operand of `\if` or `\ifcat` ([`Run::if_operand`]).
enum IfOp {
    /// A token's (command, character) pair, §506.
    Known(u8, i32),
    /// The first digit of file `key`'s size, not read.
    Digit(String),
    /// The rest of file `key`'s size after its first digit, possibly
    /// none, not read.
    Tail(String),
}

/// §370's help.
const UNDEFINED_HELP: [&str; 5] = [
    "The control sequence at the end of the top line",
    "of your error message was never \\def'ed. If you have",
    "misspelled it (e.g., `\\hobx'), type `I' and the correct",
    "spelling (e.g., `I\\hbox'). Otherwise just continue,",
    "and I'll forget about whatever was undefined.",
];

#[cfg(test)]
mod tests {
    /// A line ends at LF, CR or CR LF, as web2c's `input_line` reads.
    #[test]
    fn a_carriage_return_alone_ends_a_line() {
        assert_eq!(super::cr_lines("a\nb\r\nc"), None);
        assert_eq!(super::cr_lines("%a\r\\x\r").as_deref(), Some("%a\n\\x\n"));
        assert_eq!(super::cr_lines("x\r\r\ny").as_deref(), Some("x\n\r\ny"));
        assert_eq!(super::split_lines("%a\r\\x"), ["%a\n", "\\x"]);
    }
}
