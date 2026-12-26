//! `\write18` through the host ([`ShellHook`], docs/note-shell-hook.md):
//! which command runs and how it is quoted is decided here, the same for
//! every host (web2c's `runsystem` and `shell_cmd_is_allowed`,
//! texmfmp.c); the host only runs the command it is given over the files
//! it is given, and says what it wrote, removed and read.
//!
//! A command runs where it is in TeX's order, in the run that makes it
//! ([`Run::shell_run`]): it is handed the files the job wrote and closed
//! before it and the files earlier commands left ([`Run::shell_file`]),
//! and what it made of each name is the run's definition of
//! `toolout:<name>` (`crate::tools::out_field`), which a later read of
//! that name reads, in this run or after it; a name it removed is absent
//! there. The host's calls are memoised by the command and the files each
//! read ([`Memo`]): a change of another file runs nothing.
//!
//! The files commands make are no loop-back: the build keeps them in a
//! store across its evaluations, as `pdflatex`'s directory is kept across
//! its runs (`crate::api`, [`OUTS`], [`STORE`]).

use std::sync::Arc;

use phitex_defuse::{ValueId, Values};

use crate::run::{R, Run};
use crate::val::{list_of, str_of};

/// What a command did ([`ShellHook::run`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellRan {
    /// The wait status, as C's `system` returns it (`127 << 8`: not
    /// found).
    pub status: i32,
    /// The files it made or changed, by their names relative to the
    /// working directory (`/`-separated), with their bytes.
    pub wrote: Vec<(String, Vec<u8>)>,
    /// The names of the given files it removed.
    pub removed: Vec<String>,
    /// The names of the given files it read or looked at, if the host
    /// can tell; `None`: all of them.
    pub read: Option<Vec<String>>,
    /// What it wrote to its standard output: the text a piped input
    /// (`\\input|cmd`, web2c's `open_in_or_pipe`) reads.
    pub stdout: Vec<u8>,
    /// Why the host could not run it at all (empty: it ran, or the host
    /// does not say): a runner that failed to load, a program not found.
    /// With a failing status and nothing written, the engine says it
    /// plainly, once a call (`\\write18`, a piped input); TeX's log line
    /// stays web2c's.
    pub why: String,
}

/// Runs the commands `\write18` allows ([`crate::Options::shell_hook`]).
/// Called from any engine worker, possibly several at once, and only for
/// a node at the committed frontier (every node before it settled in its
/// pass, `phitex_defuse::Ctx::wait_settled`): a call leaves nothing behind
/// but its [`ShellRan`], and gives the same result for the same command
/// and files.
pub trait ShellHook: Send + Sync {
    /// Runs `command` (quoted by the engine) in a working directory
    /// holding exactly `files` (name relative to it, bytes).
    fn run(&self, command: &str, files: &[(String, Arc<[u8]>)]) -> ShellRan;

    /// A run met `command` (quoted) before the job's text before it had
    /// settled and went on without its result: the command is called
    /// (`run`) once that text settles, on the view TeX's order has
    /// there. A note only (a host may show the command as queued; a test
    /// orders its threads by it); the default does nothing.
    fn handed(&self, _command: &str) {}
}

/// TeX Live 2026's `shell_escape_commands` (texmf.cnf): what restricted
/// mode allows ([`crate::Options::shell_commands`]'s default).
pub const TEXLIVE_COMMANDS: &[&str] = &[
    "bibtex",
    "bibtex8",
    "extractbb",
    "gregorio",
    "kpsewhich",
    "l3sys-query",
    "latexminted",
    "makeindex",
    "memoize-extract.pl",
    "memoize-extract.py",
    "repstopdf",
    "r-mpost",
    "texosquery-jre8",
];

/// [`TEXLIVE_COMMANDS`] as owned names.
#[must_use]
pub fn texlive_commands() -> Vec<String> {
    TEXLIVE_COMMANDS.iter().map(|&s| s.to_owned()).collect()
}

/// What `runsystem` decided for a command (texmfmp.c's return values).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// -1: a quotation error (a `'`, or a `"` not closed or not followed
    /// by a space); nothing runs.
    QuotationError,
    /// 0: restricted, and the command's first word is not allowed (or
    /// its quoted form has a `|`).
    Restricted,
    /// 1: unrestricted: the command runs as written.
    Any(String),
    /// 2: restricted and allowed: the command runs as quoted here.
    Allowed(String),
}

/// texmfmp.c's `runpopen` (a piped input's command, `open_in_or_pipe`):
/// as [`runsystem`] decides, but a quoted command with a `|` is not
/// refused.
pub(crate) fn runpopen(cmd: &str, restricted: bool, allowed: &[String]) -> Decision {
    if !restricted {
        return Decision::Any(cmd.to_owned());
    }
    match shell_cmd_is_allowed(cmd, allowed) {
        Ok(Some(safe)) => Decision::Allowed(safe),
        Ok(None) => Decision::Restricted,
        Err(()) => Decision::QuotationError,
    }
}

/// C's `isspace` in the C locale.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// texmfmp.c's `runsystem`, with shell escape on: `restricted` is
/// web2c's `restrictedshell`, `allowed` its `shell_escape_commands`.
pub(crate) fn runsystem(cmd: &str, restricted: bool, allowed: &[String]) -> Decision {
    if !restricted {
        return Decision::Any(cmd.to_owned());
    }
    match shell_cmd_is_allowed(cmd, allowed) {
        // (a `|` in the quoted command is refused in restricted mode)
        Ok(Some(safe)) if safe.contains('|') => Decision::Restricted,
        Ok(Some(safe)) => Decision::Allowed(safe),
        Ok(None) => Decision::Restricted,
        Err(()) => Decision::QuotationError,
    }
}

/// texmfmp.c's `shell_cmd_is_allowed` (Unix): the command's first word
/// must be in `allowed`; then every argument is quoted with `'`, a
/// user's `"…"` becoming `'…'`. `Ok(None)`: not allowed; `Err`: a
/// quotation error.
fn shell_cmd_is_allowed(cmd: &str, allowed: &[String]) -> Result<Option<String>, ()> {
    const QUOTE: char = '\'';
    let c: Vec<char> = cmd.chars().collect();
    let start = c.iter().position(|&x| !is_space(x)).unwrap_or(c.len());
    let len = c[start..]
        .iter()
        .position(|&x| is_space(x))
        .unwrap_or(c.len() - start);
    let name: String = c[start..start + len].iter().collect();
    if !allowed.contains(&name) {
        return Ok(None);
    }
    let mut d = name;
    let mut s = start + len;
    let at = |s: usize| c.get(s).copied().unwrap_or('\0');
    let mut pre = true;
    while at(s) != '\0' {
        let x = at(s);
        if x == '\'' {
            return Err(());
        }
        if x == '"' {
            // (closing the argument begun before the quotation mark)
            if !pre {
                d.push(QUOTE);
            }
            pre = false;
            d.push(QUOTE);
            s += 1;
            while at(s) != '"' {
                if at(s) == '\'' || at(s) == '\0' {
                    return Err(());
                }
                d.push(at(s));
                s += 1;
            }
            s += 1;
            // (the character after the closing mark: a space or the end)
            if !is_space(at(s)) && at(s) != '\0' {
                return Err(());
            }
        } else if pre && !is_space(x) {
            pre = false;
            d.push(QUOTE);
            d.push(x);
            s += 1;
        } else if !pre && is_space(x) {
            pre = true;
            d.push(QUOTE);
            d.push(x);
            s += 1;
        } else {
            d.push(x);
            s += 1;
        }
    }
    if !pre {
        d.push(QUOTE);
    }
    Ok(Some(d))
}

/// The commands' results in TeX's order, each `[name, made]` (`made` as
/// `toolout:<name>` holds it): what the build folds into its store after
/// an evaluation (`crate::api`).
pub(crate) const OUTS: &str = "shellouts";

/// The names the commands made or removed, in TeX's order: what a later
/// command's view looks up ([`Run::shell_file`]).
pub(crate) const NAMES: &str = "shellnames";

/// The environment's list of the names in the build's store of command
/// files (each also `toolout:<name>` in the environment).
pub(crate) const STORE: &str = "shellstore";

/// TeX's characters as bytes (Latin-1; a character past 255 as `?`).
fn bytes(s: &str) -> Vec<u8> {
    s.chars().map(|c| u8::try_from(c).unwrap_or(b'?')).collect()
}

/// Bytes as TeX's characters (each byte one character).
fn chars(b: &[u8]) -> String {
    b.iter().map(|&c| char::from(c)).collect()
}

/// A command in TeX's characters as the host's string.
fn host_str(xe: bool, s: &str) -> String {
    crate::names::to_host(xe, s).into_owned()
}

/// A host's name in TeX's characters, `./` dropped.
fn tex_name(xe: bool, s: &str) -> String {
    crate::names::to_tex(xe, s.strip_prefix("./").unwrap_or(s)).into_owned()
}

/// What `toolout:<name>` holds for a file a command wrote: read inline
/// where it is opened (`[path, text, 0, said]`, `crate::tools::ToolRun`).
pub(crate) fn made_value(v: &Values, name: &str, text: ValueId) -> ValueId {
    v.list(vec![
        v.str(&format!("./{name}")),
        text,
        v.int(0),
        v.list(Vec::new()),
    ])
}

/// What `toolout:<name>` holds for a name a command removed: no file.
pub(crate) fn removed_value(v: &Values) -> ValueId {
    v.list(Vec::new())
}

/// A text's key in the [`Memo`].
fn text_key(t: &str) -> u64 {
    phitex_defuse::hash_bytes(0x7368_656c_6c00, t.as_bytes())
}

/// What a call gave, in TeX's characters, sorted by name.
#[derive(Debug)]
pub(crate) struct Made {
    status: i32,
    wrote: Vec<(String, String)>,
    removed: Vec<String>,
    stdout: String,
    /// [`ShellRan::why`].
    why: String,
}

/// The files a call read, each with its text's key (`None`: absent).
type Reads = Vec<(String, Option<u64>)>;

/// One call remembered: the files it read with their texts' keys (`None`:
/// absent), or all the files it was handed (`all`: the same names, the
/// same texts), and what it made.
#[derive(Debug)]
struct Call {
    all: bool,
    reads: Reads,
    made: Arc<Made>,
}

/// The calls of the hook made in this build, by command: a command whose
/// files it read are as one call found them is not run again, whichever
/// other file changed (the host's `read`). Results only, never state: a
/// command's result is a function of its command and the files it read
/// (docs/note-shell-hook.md, rule 2), so any call that matches gives the
/// same result.
#[derive(Debug, Default)]
pub struct Memo(crate::FxHashMap<String, Vec<Call>>);

/// The calls kept per command (the latest).
const MEMO_PER_COMMAND: usize = 64;

impl Memo {
    fn find(&self, cmd: &str, files: &[(String, String)]) -> Option<Arc<Made>> {
        let key = |n: &str| files.iter().find(|(m, _)| m == n).map(|(_, t)| text_key(t));
        self.0.get(cmd)?.iter().rev().find_map(|c| {
            let same = if c.all {
                c.reads.len() == files.len() && c.reads.iter().all(|(n, k)| key(n) == *k)
            } else {
                c.reads.iter().all(|(n, k)| key(n) == *k)
            };
            same.then(|| c.made.clone())
        })
    }

    /// The calls kept for `cmd`, latest last: each the files it read
    /// with their texts' keys, `None` where it read all it was handed.
    fn reads_of(&self, cmd: &str) -> Vec<(Option<Reads>, Arc<Made>)> {
        self.0.get(cmd).map_or_else(Vec::new, |cs| {
            cs.iter()
                .map(|c| ((!c.all).then(|| c.reads.clone()), c.made.clone()))
                .collect()
        })
    }

    fn add(&mut self, cmd: &str, call: Call) {
        let calls = self.0.entry(cmd.to_owned()).or_default();
        if calls.len() >= MEMO_PER_COMMAND {
            calls.remove(0);
        }
        calls.push(call);
    }
}

/// The text of file `name` as the job wrote it, from its stream's entries
/// in TeX's order, if the job opened it and closed it since (a file still
/// open is not handed: pdfTeX's command sees what stdio flushed).
fn closed_text(v: &Values, entries: &[ValueId], name: &str) -> Option<String> {
    let mut state: Option<(String, bool)> = None;
    for e in crate::api::doc_order(v, entries) {
        if crate::api::is_cand_marker(v, e) {
            continue;
        }
        let xs = list_of(v, crate::api::stream_entry(v, e));
        if xs.first().is_none_or(|&n| str_of(v, n) != name) {
            continue;
        }
        if xs
            .get(2)
            .is_some_and(|&c| v.as_str(c).as_deref() == Some("close"))
        {
            if let Some(s) = state.as_mut() {
                s.1 = true;
            }
        } else if let Some(&t) = xs.get(1) {
            if let Some(s) = state.as_mut()
                && !s.1
            {
                s.0.push_str(&str_of(v, t));
            }
        } else {
            state = Some((String::new(), false));
        }
    }
    state.filter(|s| s.1).map(|s| s.0)
}

/// What the host's call is: the memo's answer for `cmd` over `files`
/// where a call before read the same, else the call to make; `None` with
/// no hook.
enum Lookup {
    Known(Arc<Made>),
    Call,
}

/// The memo's answer for `cmd` over `files` (TeX's characters), else
/// [`Lookup::Call`]; `None` with no hook.
fn lookup(ops: &crate::run::Ops, cmd: &str, files: &[(String, String)]) -> Option<Lookup> {
    let memo = {
        let o = ops
            .tool_opts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        o.shell_hook.as_ref()?;
        o.shell_memo.clone()
    };
    let m = memo
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .find(cmd, files);
    Some(m.map_or(Lookup::Call, Lookup::Known))
}

/// The host's call: its result for `cmd` over `files` (TeX's characters),
/// from the memo where a call before read the same; `None` with no hook.
/// No lock is held while the host runs.
fn call(ops: &crate::run::Ops, cmd: &str, files: &[(String, String)]) -> Option<Arc<Made>> {
    let (hook, memo) = {
        let o = ops
            .tool_opts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (o.shell_hook.clone()?, o.shell_memo.clone())
    };
    if let Some(m) = memo
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .find(cmd, files)
    {
        return Some(m);
    }
    let xe = ops.xe.get().is_some();
    let handed: Vec<(String, Arc<[u8]>)> = files
        .iter()
        .map(|(n, t)| (host_str(xe, n), Arc::from(bytes(t))))
        .collect();
    let r = hook.run(&host_str(xe, cmd), &handed);
    let mut wrote: Vec<(String, String)> = r
        .wrote
        .iter()
        .map(|(n, b)| (tex_name(xe, n), chars(b)))
        .collect();
    wrote.sort();
    wrote.dedup_by(|a, b| a.0 == b.0);
    let mut removed: Vec<String> = r.removed.iter().map(|n| tex_name(xe, n)).collect();
    removed.sort();
    removed.dedup();
    let key = |n: &str| files.iter().find(|(m, _)| m == n).map(|(_, t)| text_key(t));
    let (all, reads) = match &r.read {
        Some(ns) => (
            false,
            ns.iter()
                .map(|n| tex_name(xe, n))
                .map(|n| {
                    let k = key(&n);
                    (n, k)
                })
                .collect(),
        ),
        None => (
            true,
            files
                .iter()
                .map(|(n, t)| (n.clone(), Some(text_key(t))))
                .collect(),
        ),
    };
    if crate::exec::obs_flag!("PHITEX_AUX_TRACE") {
        eprintln!(
            "shell: {cmd:?} over {} files: status {}, wrote {:?}, removed {removed:?}, read {:?}",
            files.len(),
            r.status,
            wrote.iter().map(|w| &w.0).collect::<Vec<_>>(),
            r.read
        );
    }
    let made = Arc::new(Made {
        status: r.status,
        wrote,
        removed,
        stdout: chars(&r.stdout),
        why: r.why.clone(),
    });
    memo.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .add(
            cmd,
            Call {
                all,
                reads,
                made: made.clone(),
            },
        );
    Some(made)
}

impl Run<'_, '_> {
    /// The seq contributed to `f` before here, this run's own after it.
    fn fold_with_own(&mut self, f: phitex_defuse::Field) -> R<Vec<ValueId>> {
        let v = self.v;
        let before = self.cx.fold(f, None, None)?;
        let mut out = v.seq_to_vec(before);
        for &(g, s) in &self.contribs {
            if g == f {
                out.extend(v.seq_to_vec(s));
            }
        }
        Ok(out)
    }

    /// The names of the files a command here is handed
    /// ([`Run::shell_file`] each): the files the job wrote before here, the
    /// names the commands before here made or removed, the store's.
    fn shell_names(&mut self) -> R<std::collections::BTreeSet<String>> {
        let v = self.v;
        let mut names = std::collections::BTreeSet::new();
        for f in [crate::run::WNAMES, NAMES] {
            let xs = self.fold_with_own(v.field(f))?;
            names.extend(xs.into_iter().map(|n| str_of(v, n)));
        }
        if let Some(s) = self.cx.env(v.field(STORE))? {
            names.extend(list_of(v, s).into_iter().map(|n| str_of(v, n)));
        }
        Ok(names)
    }

    /// File `name` of a command's view (docs/note-shell-hook.md): as the job
    /// wrote it, closed before here, else what the commands before here
    /// (or the store) left of it; `None`: not handed. Reads that file's
    /// stream alone ([`crate::run::stream_bucket`]).
    fn shell_file(&mut self, name: &str) -> R<Option<String>> {
        let v = self.v;
        let entries = self.fold_with_own(crate::run::stream_bucket(v, name))?;
        if let Some(t) = closed_text(v, &entries, name) {
            return crate::defer::resolve_marked_run(self, &t).map(Some);
        }
        let made = self.get(&crate::tools::out_name(name))?;
        Ok(made
            .and_then(|x| list_of(v, x).get(1).copied())
            .map(|t| str_of(v, t)))
    }

    /// The memo's answer for `cmd` read file by file: a call kept that
    /// read some of the files, each as it is here, made what that call
    /// made; only the files the kept calls read are read here, so a
    /// change of a file no call read (the `.aux` a minted command never
    /// opens) runs nothing again, not even this run. `None`: no call
    /// kept matches (or one read all it was handed: the whole view then).
    fn shell_memo_lazy(
        &mut self,
        cmd: &str,
        names: &std::collections::BTreeSet<String>,
    ) -> R<Option<Arc<Made>>> {
        let memo = {
            let o = self
                .ops
                .tool_opts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if o.shell_hook.is_none() {
                return Ok(None);
            }
            o.shell_memo.clone()
        };
        let calls = memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reads_of(cmd);
        let mut keys: crate::FxHashMap<String, Option<u64>> = crate::FxHashMap::default();
        for (reads, made) in calls.into_iter().rev() {
            let Some(reads) = reads else {
                return Ok(None);
            };
            let mut same = true;
            for (n, k) in &reads {
                let got = if let Some(&g) = keys.get(n) {
                    g
                } else {
                    let g = if names.contains(n) {
                        self.shell_file(n)?.map(|t| text_key(&t))
                    } else {
                        None
                    };
                    keys.insert(n.clone(), g);
                    g
                };
                if got != *k {
                    same = false;
                    break;
                }
            }
            if same {
                return Ok(Some(made));
            }
        }
        Ok(None)
    }

    /// A `\write18` the host runs (`cmd` quoted, [`runsystem`]), here in
    /// this run, in TeX's order: handed the files as they are here
    /// ([`Run::shell_file`]), what it made is this run's definition of
    /// each name it wrote or removed (`toolout:<name>`, global, as a file
    /// on disk is), which the reads after it read (`Run::tool_output`),
    /// with the names ([`NAMES`]) and the results ([`OUTS`]) contributed.
    /// The host's call is memoised by the command and the files it read
    /// ([`Memo`]).
    pub(crate) fn shell_run(&mut self, cmd: &str) -> R<()> {
        self.shell_call(cmd).map(|_| ())
    }

    /// [`Run::shell_run`]'s call, what it made given back; `None` with
    /// no hook.
    fn shell_call(&mut self, cmd: &str) -> R<Option<Arc<Made>>> {
        let v = self.v;
        let names = self.shell_names()?;
        let lazy = self.shell_memo_lazy(cmd, &names)?;
        let made = if let Some(m) = lazy {
            m
        } else {
            let mut files = Vec::new();
            for n in names {
                if let Some(t) = self.shell_file(&n)? {
                    files.push((n, t));
                }
            }
            match lookup(self.ops, cmd, &files) {
                None => return Ok(None),
                Some(Lookup::Known(m)) => m,
                // (the skeleton runs no command: nothing made yet)
                Some(Lookup::Call) if self.sk => return Ok(None),
                Some(Lookup::Call) => {
                    // (the host runs a command only at the committed
                    // frontier, every node before this one settled in this
                    // pass and no page left to fire before it
                    // (`Ctx::wait_settled`): a command acts outside the
                    // engine, so it never runs on a view of the job's files
                    // that TeX's own order never had, though the run on it
                    // would be thrown away (shell's
                    // a_command_reads_what_the_job_wrote at -j8: `fakecmd up
                    // inb.txt` called on an inb.txt opened and closed with
                    // its line not yet written). A view the memo answers
                    // calls nothing: answered at once)
                    if let Some(m) = self.shell_child(cmd, &files) {
                        m
                    } else {
                        self.cx.wait_settled()?;
                        let Some(m) = call(self.ops, cmd, &files) else {
                            return Ok(None);
                        };
                        m
                    }
                }
            }
        };
        // (the host could not run the command at all and said why: one
        // plain diagnostic, the program's own errors after it being only
        // what follows from nothing made; a command that ran and failed,
        // no why, keeps its own. TeX's log line stays web2c's
        // `executed safely (allowed)`, which web2c writes too)
        if made.status != 0 && made.wrote.is_empty() && !made.why.is_empty() {
            let name = cmd.split_whitespace().next().unwrap_or_default();
            self.diag(true, &format!("`{name}' could not run here: {}", made.why));
        }
        if made.status != 0 && crate::exec::obs_flag!("PHITEX_AUX_TRACE") {
            eprintln!("shell: {cmd:?} returned {}", made.status);
        }
        let mut out: Vec<(&str, ValueId)> = Vec::new();
        for (n, t) in &made.wrote {
            out.push((n, made_value(v, n, v.str(t))));
        }
        for n in &made.removed {
            out.push((n, removed_value(v)));
        }
        for (n, x) in out {
            self.set(&crate::tools::out_name(n), x, true);
            let name = v.str(n);
            self.contribute(NAMES, v.seq_unit(name));
            self.contribute(OUTS, v.seq_unit(v.list(vec![name, x])));
        }
        Ok(Some(made))
    }

    /// [`Run::shell_call`]'s call where the prefix before this run has not
    /// settled: handed to a child ([`ShellChild`], arguments the command
    /// and the view, `[cmd, [[name, text]…]]`) that waits for the settled
    /// prefix and calls the host there, while this run goes on, on the
    /// child's output if it has run, else on the guess that the command
    /// made nothing yet (`ValueId::UNIT`). A child's output that is not
    /// what the run went on re-asks the run (`commit::reask_parent`), and
    /// the run again takes it. Stopped here instead (`Ctx::wait_settled`)
    /// the run was a hole until every node before it settled, and the
    /// text after it that reads on waited with it: Grail's
    /// `\mintinline` paragraphs held `\input{evaluation}` and its
    /// pictures behind every picture before them (n11, -j8, 3.9 s of
    /// 11.6). The host is still called only on the settled view, by the
    /// child, and once a view (the memo): a run whose view moved places
    /// another child, and the one it no longer places is gone before
    /// its prefix settles. `None`: the call is made here, as before
    /// (one thread; a run that is no document piece; the prefix settled
    /// already, where a child would only add a run of mine).
    fn shell_child(&mut self, cmd: &str, files: &[(String, String)]) -> Option<Arc<Made>> {
        let v = self.v;
        let op = self.cx.op();
        if !self.cx.has_other_threads()
            || !((op == self.ops.exec || op == self.ops.resume) && self.doc)
            || self.interp.is_some()
            || self.rec_load
            || self.pic_child.is_some()
        {
            return None;
        }
        let args = vec![
            v.str(cmd),
            v.list(
                files
                    .iter()
                    .map(|(n, t)| v.list(vec![v.str(n), v.str(t)]))
                    .collect(),
            ),
        ];
        if !self.cx.placed_before_ran(self.ops.shell, &args) && self.cx.settled_here() {
            return None;
        }
        let i = self.cx.child_once(self.ops.shell, args);
        let ran = self.cx.placed_output_peek(i).is_some();
        let x = self.cx.placed_output_or(i, ValueId::UNIT);
        if !ran
            && let Some(h) = self
                .ops
                .tool_opts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .shell_hook
                .clone()
        {
            h.handed(&host_str(self.xe, cmd));
        }
        if crate::exec::obs_flag!("PHITEX_AUX_TRACE") {
            eprintln!(
                "shell: node {} hands {cmd:?} to a child: {}",
                self.cx.node().raw(),
                if ran {
                    "its output"
                } else {
                    "nothing made yet"
                }
            );
        }
        Some(Arc::new(made_of(v, x)))
    }

    /// A piped input's text (`\\input|cmd`, `\\openin`'s, web2c's
    /// `open_in_or_pipe` with shell escape on): `cmd` as [`runpopen`]
    /// allows it, run through the host as a `\\write18` is, here in TeX's
    /// order, its standard output read as the file's text; `None` where
    /// the pipe does not open (the command refused, or no host to run
    /// it), said.
    pub(crate) fn pipe_text(&mut self, cmd: &str) -> R<Option<String>> {
        let restricted = self.int32("shellescape")? == 2;
        let allowed = self
            .ops
            .tool_opts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shell_commands
            .clone();
        let name = cmd.split_whitespace().next().unwrap_or_default().to_owned();
        let quoted = match runpopen(cmd, restricted, &allowed) {
            Decision::Any(c) | Decision::Allowed(c) => c,
            Decision::QuotationError => {
                self.diag(
                    true,
                    &format!("runpopen quotation error in command line: {cmd}"),
                );
                return Ok(None);
            }
            Decision::Restricted => {
                self.diag(
                    true,
                    &format!("the piped input |{cmd}: `{name}' needs shell escape, so it was not run; to run it, build with the command-line phitex --shell-escape (never in the browser)"),
                );
                return Ok(None);
            }
        };
        let Some(made) = self.shell_call(&quoted)? else {
            self.diag(
                true,
                &format!("the piped input |{cmd}: `{name}' is a program, and this build runs none (the browser and the editors' built-in engine never run programs); to run it, build with the command-line phitex"),
            );
            return Ok(None);
        };
        Ok(Some(made.stdout.clone()))
    }
}

/// A [`Made`] as a child's output (`[status, [[name, text]…], [name…],
/// stdout, why]`).
/// A call that made nothing and said nothing is the guess itself
/// (`ValueId::UNIT`): its placer, gone on as if nothing was made, stands.
fn made_value_of(v: &Values, m: &Made) -> ValueId {
    if m.status == 0
        && m.wrote.is_empty()
        && m.removed.is_empty()
        && m.stdout.is_empty()
        && m.why.is_empty()
    {
        return ValueId::UNIT;
    }
    v.list(vec![
        v.int(i64::from(m.status)),
        v.list(
            m.wrote
                .iter()
                .map(|(n, t)| v.list(vec![v.str(n), v.str(t)]))
                .collect(),
        ),
        v.list(m.removed.iter().map(|n| v.str(n)).collect()),
        v.str(&m.stdout),
        v.str(&m.why),
    ])
}

/// [`made_value_of`] read back; `ValueId::UNIT` (no output yet): nothing
/// made, status 0.
fn made_of(v: &Values, x: ValueId) -> Made {
    let xs = list_of(v, x);
    let s = |i: usize| xs.get(i).map(|&y| str_of(v, y)).unwrap_or_default();
    Made {
        status: xs
            .first()
            .and_then(|&y| v.as_int(y))
            .and_then(|n| i32::try_from(n).ok())
            .unwrap_or(0),
        wrote: xs
            .get(1)
            .map(|&w| {
                list_of(v, w)
                    .into_iter()
                    .map(|p| {
                        let p = list_of(v, p);
                        let g = |i: usize| p.get(i).map(|&y| str_of(v, y)).unwrap_or_default();
                        (g(0), g(1))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        removed: xs
            .get(2)
            .map(|&r| list_of(v, r).into_iter().map(|n| str_of(v, n)).collect())
            .unwrap_or_default(),
        stdout: s(3),
        why: s(4),
    }
}

/// A `\write18` handed to a child by a run whose prefix had not settled
/// ([`Run::shell_child`]): arguments `[cmd, [[name, text]…]]`, the command
/// and the files it is handed as that run saw them. It waits for every
/// node before it to settle (its placer among them: so the view in its
/// arguments is TeX's own), then calls the host (memoised, [`call`]); its
/// output is what the call made. It defines and contributes nothing: its
/// placer makes the call's results its own where the command stands.
pub(crate) struct ShellChild(pub crate::ops::Shared);

impl phitex_defuse::Operation for ShellChild {
    fn name(&self) -> &'static str {
        "shell"
    }
    fn alike(&self) -> bool {
        false
    }
    fn may_define(&self, _: &[ValueId], _: &Values) -> phitex_defuse::MayDefine {
        phitex_defuse::MayDefine::Nothing
    }
    fn contributes(&self, _: &[ValueId], _: &Values, _: phitex_defuse::Field) -> bool {
        false
    }
    fn run(&self, cx: &mut phitex_defuse::Ctx<'_>) -> Result<ValueId, phitex_defuse::Stop> {
        let v = cx.values();
        let args = cx.args().to_vec();
        let cmd = args.first().map(|&c| str_of(v, c)).unwrap_or_default();
        let files: Vec<(String, String)> = args
            .get(1)
            .map(|&l| {
                list_of(v, l)
                    .into_iter()
                    .map(|p| {
                        let p = list_of(v, p);
                        let g = |i: usize| p.get(i).map(|&y| str_of(v, y)).unwrap_or_default();
                        (g(0), g(1))
                    })
                    .collect()
            })
            .unwrap_or_default();
        cx.wait_settled()?;
        let o = crate::ops::ops(&self.0);
        let made = call(o, &cmd, &files).unwrap_or_else(|| {
            Arc::new(Made {
                status: 0,
                wrote: Vec::new(),
                removed: Vec::new(),
                stdout: String::new(),
                why: String::new(),
            })
        });
        if crate::exec::obs_flag!("PHITEX_AUX_TRACE") {
            eprintln!(
                "shell: child {} called {cmd:?}: status {}",
                cx.node().raw(),
                made.status
            );
        }
        Ok(made_value_of(v, &made))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Vec<String> {
        ["bibtex", "kpsewhich", "latexminted", "makeindex"]
            .map(str::to_owned)
            .to_vec()
    }

    #[test]
    fn quoting() {
        let r = |c: &str| runsystem(c, true, &list());
        assert_eq!(
            r("latexminted config  --timestamp 2026 4B2C"),
            Decision::Allowed("latexminted 'config'  '--timestamp' '2026' '4B2C'".to_owned())
        );
        assert_eq!(
            r(r#"kpsewhich --format="other text files" config"#),
            Decision::Allowed("kpsewhich '--format=''other text files' 'config'".to_owned())
        );
        assert_eq!(r("  kpsewhich"), Decision::Allowed("kpsewhich".to_owned()));
        assert_eq!(
            r("kpsewhich x "),
            Decision::Allowed("kpsewhich 'x' ".to_owned())
        );
        assert_eq!(r("ls -l"), Decision::Restricted);
        assert_eq!(r("kpsewhich 'x'"), Decision::QuotationError);
        assert_eq!(r(r#"kpsewhich "x"y"#), Decision::QuotationError);
        assert_eq!(r(r#"kpsewhich "x"#), Decision::QuotationError);
        assert_eq!(r("kpsewhich a|b"), Decision::Restricted);
        assert_eq!(
            runsystem("ls -l", false, &[]),
            Decision::Any("ls -l".to_owned())
        );
    }
}
