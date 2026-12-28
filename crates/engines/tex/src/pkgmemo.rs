//! A package load applied from its record without running it.
//!
//! A run is a function of its operation, its arguments and its reads
//! (`phitex_defuse`'s own premise: a clean node is not run again). So a
//! load's run kept whole, every read with its answer and all it left,
//! stands for the run in any later build where every one of those reads
//! gives the same answer: the load costs its reads and what it defines,
//! not its commands. The reads are made through the run's own
//! [`Ctx`] and filed as any run's, so a definition that moves one later
//! asks the load again as it would have asked its run.
//!
//! What a record needs to stand for a run, and how it has it:
//!
//! - **The reads** ([`TraceRead`]): a field reaching the load, the
//!   environment's (files by their text, the job's name and date), a
//!   loop-back's (whether the job writes a file it looked for), the
//!   contributions before it, the siblings it looked at. An answer the
//!   format gives is kept as that (the records are the format's own, the
//!   host's key); any other by its content's digest.
//! - **The place**: what a load leaves names its node, and those of the
//!   siblings it took, in many places (a page candidate's key, a line's
//!   owner, a command's serial). None is translated: a record stands only
//!   where the load and the siblings have the nodes they had. (A load
//!   whose state is what it was has the same loads before it, so nearly
//!   always the same place.)
//! - **What the run tells the client's tables** outside the engine
//!   ([`Ops`]): the read-time PDF commands ([`CmdRec`]) and the counters'
//!   names, which the record holds. A run that did anything else there,
//!   opened a file to write, placed a node, met a deferred counter's
//!   symbol (numbered per build), or left a contribution of a kind not
//!   known here is not kept ([`make`] says why).
//!
//! One load has up to [`VARIANTS`] records, the latest first, as many as
//! [`VARIANTS_BYTES`] hold.

use std::sync::{Arc, OnceLock};

use phitex_defuse::{
    At, Ctx, Effect, Engine, Field, FieldAt, FxHashSet, Locality, NodeId, PathId, Rel, StepCode,
    Stop, TraceRead, ValueId, Values,
};

use crate::exec::LockWait as _;
use crate::fmtenv::{FormatEnv, Made, Writer};
use crate::pdfout::{Ans, CmdRec};
use crate::run::Ops;
use crate::val::{digest, int_of, list_of, str_of};

/// The records kept of one load: documents that load it after different
/// loads, each as it was.
const VARIANTS: usize = 4;

/// The bytes past which an older record of a load is not kept beside its
/// latest (acmart's class is 12.7 MB, amsmath 0.3).
const VARIANTS_BYTES: usize = 16 << 20;

const MAGIC: &[u8; 8] = b"phipkm04";

/// The contributions a load's record may hold: each is the engine's alone,
/// or its client table's part is in the record.
fn known_contribution(name: &str) -> bool {
    matches!(
        name,
        "lines" | "defs" | "fread" | "log" | "diags" | "items" | "pitems" | "pdf:items" | "vprof"
    ) || name == crate::pdfout::XPAGES
        || name.starts_with("frames:")
        || name.starts_with("hints:")
}

/// The answer a read of the run gave.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Seen {
    /// The format's (its binding, or its having none), the definitions on
    /// the line none.
    Format,
    None,
    Is(u64),
}

/// A read, its field and path by their places in the record's tables.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Read {
    kind: u8,
    f: u32,
    path: u32,
    seen: Seen,
}

const FIELD: u8 = 0;
const ENV: u8 = 1;
const BEFORE: u8 = 2;
const FINAL: u8 = 3;
const END: u8 = 4;

/// A sibling looked at: its place, whether only that no text is there was
/// asked, and which it was ([`sibling_key`]; none there).
struct Sibling {
    i: usize,
    ends: bool,
    key: Option<u64>,
}

enum Def {
    Is(u32),
    Add(i64),
    Append(u32),
}

/// One run of a load.
pub(crate) struct Memo {
    table: FormatEnv,
    made: Made,
    node: u64,
    /// The text it ran ([`sibling_key`] of its own arguments): its key
    /// ([`crate::pkgrec::load_key`]) drops blanks and comments, and the
    /// host names what it keeps by a hash of the key.
    text: u64,
    /// The run used where in its file its text is ([`text_digest`]).
    placed: bool,
    /// What ends a control word after it is nothing to it ([`looked_key`]).
    words_end: bool,
    claim: usize,
    effect: Effect,
    /// The rest it was cut before ([`make`]): its flags and its cut's
    /// number.
    rest: Option<(i64, i64)>,
    siblings: Vec<Sibling>,
    paths: Vec<Vec<(u8, u64, Option<u32>)>>,
    reads: Vec<Read>,
    defs: Vec<(u32, bool, Def)>,
    contribs: Vec<(u32, u32)>,
    counters: Vec<(u32, u32)>,
    cmds: Vec<Command>,
}

/// A read-time PDF command: its key on the line, the number read back for
/// it, and its record, the values of which are nodes: the two of
/// [`CmdRec::vals`], then its fonts' answers' (`rec` holds none).
struct Command {
    key: i64,
    num: Option<i64>,
    rec: CmdRec,
    nodes: Vec<Option<u32>>,
}

/// The digest of a node's text `fs`, a list of frames. A line's frame says
/// at which byte of its file it starts, an argument like its text: with it,
/// a definition added above a load, or a longer title, made its record one
/// of another text. It is in the digest where the record's run used it
/// (`placed`: [`crate::pkgrec::entry_placed`], [`frames_left`]); else only
/// whether it is the file's first byte, of a line that may begin with a byte
/// order mark there (XeTeX's, [`crate::xetex::decode_line`]).
fn text_digest(v: &Values, fs: ValueId, placed: bool) -> u64 {
    if placed {
        return digest(v, fs);
    }
    let words: Vec<u64> = list_of(v, fs)
        .into_iter()
        .map(|f| {
            let xs = list_of(v, f);
            if is_line(v, &xs) {
                phitex_defuse::hash_words(0x6c69_6e65, &line_words(v, &xs))
            } else {
                digest(v, f)
            }
        })
        .collect();
    phitex_defuse::hash_words(0x7465_7874, &words)
}

/// Whether frame `xs` is a line's (`["s", text, state, end character,
/// flags, file, byte, ...]`).
fn is_line(v: &Values, xs: &[ValueId]) -> bool {
    xs.first()
        .is_some_and(|&k| v.with_str(k, |k| k == "s") == Some(true))
}

/// A line's frame's parts, its place in its file only as whether it is the
/// first byte, where the line is not ASCII: any other line is read the same
/// there. (Told of every line, a comment above `\\documentclass` refused the
/// class's kept run of a document that begins with it.)
fn line_words(v: &Values, xs: &[ValueId]) -> Vec<u64> {
    let ascii = xs
        .get(1)
        .and_then(|&t| v.with_str(t, str::is_ascii))
        .unwrap_or(false);
    xs.iter()
        .enumerate()
        .map(|(i, &x)| match i {
            6 => u64::from(!ascii && int_of(v, x) == 0),
            _ => digest(v, x),
        })
        .collect()
}

/// Whether continuation `cont` leaves the rest a line of the document's, its
/// place in the file with it.
fn frames_left(v: &Values, cont: ValueId) -> bool {
    let frames = list_of(v, cont).first().map(|&f| list_of(v, f));
    frames.unwrap_or_default().into_iter().any(|f| {
        let xs = list_of(v, f);
        is_line(v, &xs)
            && xs
                .get(5)
                .is_some_and(|&n| v.with_str(n, |n| n == crate::api::DOC_NAME) == Some(true))
    })
}

/// A sibling by its node and the text it runs (its frames and whether it
/// is the document's), not its hint, which a record gives.
fn sibling_key(v: &Values, n: u64, args: &[ValueId], placed: bool) -> u64 {
    let text = args.first().map_or(0, |&x| text_digest(v, x, placed));
    let kind = args.get(1).map_or(0, |&x| digest(v, x));
    phitex_defuse::hash_words(0x7369_626c, &[n, text, kind])
}

/// The ids given a load and the slices after it, one block a load.
const BLOCK: usize = 4;

/// The order in which a document's slices, their texts given, are named
/// ([`phitex_defuse::Engine::push_named`]): the `k`-th package load of the
/// preamble the first of the `k`-th block of [`BLOCK`] ids, the slices after
/// it up to the next load the rest of its block, every other slice what is
/// left. A load's id is part of what its run leaves (the field its rest goes
/// on from, a file's line): named by its place among all the slices, a
/// comment line above `\documentclass` made every record of the document
/// one of other loads. Empty: in order, there is no load.
pub(crate) fn names<'a>(texts: impl ExactSizeIterator<Item = &'a str>) -> Vec<usize> {
    const NONE: usize = usize::MAX;
    let n = texts.len();
    let mut names = vec![NONE; n];
    let mut used = vec![false; n];
    let mut load = 0;
    let mut next = NONE;
    for (i, t) in texts.enumerate() {
        if t.trim_start().starts_with("\\begin{document}") {
            break;
        }
        if crate::pkgrec::load_key(t).is_some() {
            next = load * BLOCK;
            load += 1;
        }
        if next < n {
            names[i] = next;
            used[next] = true;
            next += 1;
            if next.is_multiple_of(BLOCK) {
                next = NONE;
            }
        }
    }
    if load == 0 {
        return Vec::new();
    }
    let mut left = (0..n).filter(|&k| !used[k]);
    for x in &mut names {
        if *x == NONE {
            *x = left.next().unwrap_or(0);
        }
    }
    names
}

/// The characters that may end a control word at the start of a text a load
/// looks at, for it to be known by the word ([`looked_key`]).
pub(crate) const ENDS: [u8; 5] = *b"{[ \\%";

/// A sibling the run did not take, only looked at: its node and what was
/// read of its text, its first token. A control word on the text's first
/// line, by its name and the character that ends it, one of [`ENDS`], or that
/// one of them does, where the run read that each would (`words_end`:
/// `\\usepackage[` is the token `\\usepackage{` is); else its whole text
/// ([`sibling_key`]); a blank line is one too. (`\\documentclass` looks for a date after its
/// class's name, `\\usepackage` too, and gives the line back,
/// `Run::give_back_peeked`: the token is read, put back and found the
/// same, the line at the same place after it, or the line is taken.)
fn looked_key(v: &Values, n: u64, args: &[ValueId], placed: bool, words_end: bool) -> u64 {
    let whole = || sibling_key(v, n, args, placed);
    let Some(first) = args
        .first()
        .and_then(|&a| list_of(v, a).first().map(|&f| list_of(v, f)))
    else {
        return whole();
    };
    let (Some(&kind), Some(&text)) = (first.first(), first.get(1)) else {
        return whole();
    };
    if str_of(v, kind) != "s" {
        return whole();
    }
    let text = str_of(v, text);
    let after = |f: &[ValueId]| -> Vec<u64> {
        let ws = if placed {
            f.iter().map(|&x| digest(v, x)).collect()
        } else {
            line_words(v, f)
        };
        ws[2..].to_vec()
    };
    // (a blank line: `\par`, whatever the lines after it)
    if text.trim_matches([' ', '\t']).is_empty() {
        let mut words = vec![n, 0];
        words.extend(after(&first));
        words.push(args.get(1).map_or(0, |&x| digest(v, x)));
        return phitex_defuse::hash_words(0x626c_6e6b, &words);
    }
    let Some(name) = text.strip_prefix('\\') else {
        return whole();
    };
    let k = name.bytes().take_while(u8::is_ascii_alphabetic).count();
    if k == 0 {
        return whole();
    }
    let end = match name.as_bytes().get(k) {
        None => 0,
        Some(c) if ENDS.contains(c) && words_end => 1,
        Some(c) if ENDS.contains(c) => u64::from(*c) + 1,
        Some(_) => return whole(),
    };
    let mut words = vec![
        n,
        phitex_defuse::hash_bytes(0x6c6f_6f6b, &name.as_bytes()[..k]),
        end,
    ];
    words.extend(after(&first));
    words.push(args.get(1).map_or(0, |&x| digest(v, x)));
    phitex_defuse::hash_words(0x6c6f_6f6b, &words)
}

// ---------------------------------------------------------------------
// Making one

/// The record of load `n`'s last run, as bytes; `Err`: why it has none.
#[allow(clippy::too_many_lines)]
pub(crate) fn make(
    eng: &Engine,
    o: &Ops,
    base: &dyn Fn(&Values, Field) -> Option<ValueId>,
    n: NodeId,
) -> Result<Vec<u8>, String> {
    let v = eng.values();
    let t = eng.run_trace(n).ok_or("no run")?;
    let name = |f: Field| crate::val::field_name(v, f);
    // (a run cut where a page fires in it, a class's `\\onecolumn`: the
    // rest of the load is a node after it, `[flags, piece, k]`, and all it
    // goes on from a definition of the run's, `crate::pages::cont_field`)
    let rest = match &t.placed[..] {
        [p] if p.op == "resume" && p.follow => match p.args[..] {
            [flags, pid, k] if int_of(v, pid).cast_unsigned() == n.raw() => {
                Some((int_of(v, flags), int_of(v, k)))
            }
            _ => None,
        },
        _ => None,
    };
    if t.outside
        || (rest.is_none() && !t.placed.is_empty())
        || t.claim_all
        || t.output != ValueId::UNIT
    {
        return Err(format!(
            "its run placed {:?}, claimed the rest {}, outside {}",
            t.placed.iter().map(|p| p.op).collect::<Vec<_>>(),
            t.claim_all,
            t.outside
        ));
    }
    if t.effect == Effect::Pending {
        return Err("no effect".to_owned());
    }
    let args = eng.node_info(n).map(|i| i.args).ok_or("no node")?;
    // (whether the run used where in the file its text is: its record's
    // entry says so; no entry, it may have)
    let placed = t
        .contribs
        .iter()
        .filter(|&&(f, _)| name(f) == "pkgrecs")
        .flat_map(|&(_, x)| v.seq_to_vec(x))
        .find(|&e| crate::pkgrec::entry_head(v, e).is_some_and(|(id, _)| id == n.raw()))
        .is_none_or(|e| crate::pkgrec::entry_placed(v, e))
        || rest.is_some_and(|(_, k)| {
            let pid = v.int(n.raw().cast_signed());
            let f = crate::pages::cont_field(v, pid, u32::try_from(k).unwrap_or(0));
            t.defs.iter().any(|&(g, _, x, _)| {
                g == f && list_of(v, x).first().is_none_or(|&c| frames_left(v, c))
            })
        });
    let words_end = t
        .contribs
        .iter()
        .filter(|&&(f, _)| name(f) == "pkgrecs")
        .flat_map(|&(_, x)| v.seq_to_vec(x))
        .find(|&e| crate::pkgrec::entry_head(v, e).is_some_and(|(id, _)| id == n.raw()))
        .is_some_and(|e| crate::pkgrec::entry_words_end(v, e));
    let text = sibling_key(v, n.raw(), &args, placed);
    let mut w = Writer::default();
    let alias = |x: ValueId| phitex_defuse::alias_of(v, x).is_some();
    // the reads
    let mut paths: Vec<Vec<(u8, u64, Option<u32>)>> = vec![Vec::new()];
    let mut path_ix = phitex_defuse::FxHashMap::<PathId, u32>::default();
    path_ix.insert(PathId::WHOLE, 0);
    let mut siblings = Vec::new();
    let mut reads = Vec::with_capacity(t.reads.len());
    let mut had = FxHashSet::<Read>::default();
    for rd in &t.reads {
        let (kind, f, path, seen, own) = match *rd {
            TraceRead::Field { f, path, seen, by } => (FIELD, f, path, seen, by.is_none()),
            TraceRead::Env { f, path, seen } => (ENV, f, path, seen, false),
            TraceRead::Before { f, path, seen } => (BEFORE, f, path, seen, false),
            TraceRead::Final { f, path, seen } => (FINAL, f, path, seen, false),
            TraceRead::End { f, seen } => (END, f, PathId::WHOLE, seen, false),
            TraceRead::Following { i, ends, seen } => {
                let key = match seen {
                    None => None,
                    Some(_) if ends => Some(0),
                    Some(x) => {
                        let xs = list_of(v, x);
                        let id = xs.get(1).map_or(0, |&y| int_of(v, y)).cast_unsigned();
                        let args = xs.get(2).map(|&y| list_of(v, y)).unwrap_or_default();
                        let op = eng.node_info(NodeId::from_raw(id)).map(|i| i.op);
                        if op != Some("exec") {
                            return Err(format!("a sibling that is {op:?}"));
                        }
                        Some(if i < t.claim {
                            sibling_key(v, id, &args, placed)
                        } else {
                            looked_key(v, id, &args, placed, words_end)
                        })
                    }
                };
                siblings.push(Sibling { i, ends, key });
                continue;
            }
            TraceRead::Placed(f, k) => {
                return Err(format!("a read {k} {}", f.map(name).unwrap_or_default()));
            }
        };
        if seen.is_some_and(alias) {
            return Err(format!("an alias read of {}", name(f)));
        }
        let format = own && eng.value_reaching(n, f) == base(v, f);
        let p = if let Some(&p) = path_ix.get(&path) {
            p
        } else {
            let code = eng
                .path_code(path)
                .ok_or_else(|| format!("a read of {} through a place", name(f)))?;
            // (a derived read is filed on its base and on the field it
            // named: made again from its base)
            let steps = code
                .into_iter()
                .map(|(k, i, x)| (k, i, x.map(|x| w.node(v, x))))
                .collect();
            paths.push(steps);
            let p = u32::try_from(paths.len() - 1).map_err(|e| e.to_string())?;
            path_ix.insert(path, p);
            p
        };
        let derived = eng
            .path_code(path)
            .and_then(|c| c.first().copied())
            .and_then(|(k, _, x)| x.filter(|_| k == DERIVED));
        if let Some(spec) = derived
            && list_of(v, spec).first() != Some(&f.0)
        {
            continue;
        }
        let r = Read {
            kind,
            f: w.node(v, f.0),
            path: p,
            seen: match seen {
                _ if format && derived.is_none() => Seen::Format,
                None => Seen::None,
                Some(x) => Seen::Is(digest(v, x)),
            },
        };
        if had.insert(r) {
            reads.push(r);
        }
    }
    // (what differs between documents first: a record that is not this
    // place's is left after a few reads)
    reads.sort_by_key(|r| match (r.kind, r.seen) {
        (FIELD, Seen::Is(_) | Seen::None) => 0u8,
        (FIELD, Seen::Format) => 1,
        _ => 2,
    });
    // what it left
    let mut defs = Vec::with_capacity(t.defs.len());
    let mut counters = Vec::new();
    for &(f, loc, x, rel) in &t.defs {
        let k = w.node(v, f.0);
        let global = loc == Locality::Global;
        defs.push((
            k,
            global,
            match rel {
                None if alias(x) => return Err(format!("{} an alias", name(f))),
                None => Def::Is(w.node(v, x)),
                Some(Rel::Add(c)) => Def::Add(c),
                Some(Rel::Append(y)) => Def::Append(w.node(v, y)),
            },
        ));
        if let [a, b] = *list_of(v, x)
            && str_of(v, a) == "countdef"
            && let Some(cs) = name(f).strip_prefix("cs:")
        {
            let r = v.str(&format!("count:{}", int_of(v, b)));
            counters.push((w.node(v, v.str(cs)), w.node(v, r)));
        }
    }
    let mut contribs = Vec::with_capacity(t.contribs.len());
    let mut serials = Vec::new();
    for &(f, x) in &t.contribs {
        let k = name(f);
        if k == "pkgrecs" {
            continue;
        }
        if !known_contribution(&k) {
            return Err(format!("a contribution to {k}"));
        }
        if k == crate::pdfout::XPAGES {
            cmd_serials(v, x, &mut serials)?;
        }
        contribs.push((w.node(v, f.0), w.node(v, x)));
    }
    let mut cmds = Vec::with_capacity(serials.len());
    for (key, serial, num) in serials {
        let mut rec = crate::pdfout::cmd_rec(&o.pdf_cmds, serial)
            .map_err(|k| format!("a PDF command: {k}"))?;
        let mut nodes: Vec<Option<u32>> = rec
            .vals
            .iter_mut()
            .map(|x| x.take().map(|x| w.node(v, x)))
            .collect();
        nodes.extend(rec.ans.iter_mut().map(|a| match a {
            Ans::X(x) => x.take().map(|x| w.node(v, x)),
            Ans::Exp(_) | Ans::Pk(..) => None,
        }));
        cmds.push(Command {
            key,
            num,
            rec,
            nodes,
        });
    }
    let table = w.done();
    if table.any_str(|s| {
        (s.contains(crate::defer::SYM_PREFIX) && crate::defer::is_numbered(s))
            || s.contains(crate::defer::WSYM)
    }) {
        return Err("a deferred counter's symbol".to_owned());
    }
    let made = table.made();
    let m = Memo {
        table,
        made,
        node: n.raw(),
        text,
        placed,
        words_end,
        claim: t.claim,
        effect: t.effect,
        rest,
        siblings,
        paths,
        reads,
        defs,
        contribs,
        counters,
        cmds,
    };
    Ok(m.write())
}

/// [`Engine::path_code`]'s number of a derived read's step.
const DERIVED: u8 = 10;

/// The keys, serials and numbers of the read-time commands contribution `x` to
/// [`crate::pdfout::XPAGES`] holds; `Err` for a record of another kind.
fn cmd_serials(
    v: &Values,
    x: ValueId,
    out: &mut Vec<(i64, u64, Option<i64>)>,
) -> Result<(), String> {
    let mut todo = vec![x];
    while let Some(x) = todo.pop() {
        let xs = list_of(v, x);
        let head = xs.first().map(|&h| str_of(v, h)).unwrap_or_default();
        match head.as_str() {
            "cmd" => {
                let at = |i: usize| xs.get(i).map(|&s| int_of(v, s));
                out.push((
                    at(1).unwrap_or(0),
                    at(2).unwrap_or(0).cast_unsigned(),
                    at(3),
                ));
            }
            // (a font's load: its name, size and number)
            "cand" | "fontload" => {}
            crate::val::CAT => todo.extend(&xs[1..]),
            _ => return Err(format!("a PDF record of kind {head:?}")),
        }
    }
    Ok(())
}

/// `fresh`, with the other records of `kept` (the same load's bytes), as
/// the bytes to keep: the latest first, one a place and state.
pub(crate) fn joined(fresh: &[u8], kept: Option<&[u8]>) -> Vec<u8> {
    let mut all = vec![fresh];
    let old = kept.map(parts).unwrap_or_default();
    let head = Memo::read(fresh).map(|m| m.first_reads());
    for p in old {
        if all.len() == VARIANTS
            || all.iter().map(|p| p.len()).sum::<usize>() + p.len() > VARIANTS_BYTES
        {
            break;
        }
        // (one of the same place and state before it: the fresh one is it
        // now)
        if Memo::read(p).map(|m| m.first_reads()) != head {
            all.push(p);
        }
    }
    let mut o = MAGIC.to_vec();
    for p in all {
        o.extend_from_slice(&(p.len() as u64).to_le_bytes());
        o.extend_from_slice(p);
    }
    o
}

fn parts(b: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let Some(mut b) = b.strip_prefix(MAGIC.as_slice()) else {
        return out;
    };
    while let Some((n, rest)) = b.split_first_chunk::<8>() {
        let Some(p) = usize::try_from(u64::from_le_bytes(*n))
            .ok()
            .and_then(|n| rest.get(..n))
        else {
            break;
        };
        out.push(p);
        b = &rest[p.len()..];
    }
    out
}

/// Where `x` and `y` first differ, and how; none where they do not. (A
/// read-time command's serial, `["cmd", key, serial, ..]`, is a handle
/// each store makes its own.)
fn first_difference(v: &Values, x: ValueId, y: ValueId) -> Option<String> {
    if x == y {
        return None;
    }
    let show = |x: ValueId| v.render(x).chars().take(160).collect::<String>();
    let of = |x: ValueId| match &*v.get(x) {
        phitex_defuse::Value::Seq(_) => v.seq_to_vec(x),
        _ => list_of(v, x),
    };
    let (xs, ys) = (of(x), of(y));
    if xs.is_empty() || ys.is_empty() {
        return Some(format!("{} now {}", show(x), show(y)));
    }
    if xs.len() != ys.len() {
        return Some(format!(
            "{} elements now {}: {} now {}",
            xs.len(),
            ys.len(),
            show(x),
            show(y)
        ));
    }
    let cmd = xs[0] == v.str("cmd");
    xs.into_iter()
        .zip(ys)
        .enumerate()
        .filter(|&(i, _)| !(cmd && i == 2))
        .find_map(|(i, (x, y))| Some(format!("{i}.{}", first_difference(v, x, y)?)))
}

/// A record as kept, decoded when it is first asked: the latest is the one
/// nearly every build takes, and a large class's older ones are megabytes.
pub(crate) struct Record {
    bytes: Arc<Vec<u8>>,
    at: std::ops::Range<usize>,
    memo: OnceLock<Option<Arc<Memo>>>,
}

impl Record {
    pub(crate) fn memo(&self) -> Option<&Arc<Memo>> {
        self.memo
            .get_or_init(|| {
                let (table, rest) = FormatEnv::read_in(&self.bytes, self.at.clone())?;
                Memo::read_with(table, rest).map(Arc::new)
            })
            .as_ref()
    }
}

/// The records of one load from the bytes [`joined`] gave, the latest first.
pub(crate) fn read(b: Vec<u8>) -> Vec<Arc<Record>> {
    let start = b.as_ptr() as usize;
    let ats: Vec<std::ops::Range<usize>> = parts(&b)
        .into_iter()
        .map(|p| {
            let a = p.as_ptr() as usize - start;
            a..a + p.len()
        })
        .collect();
    let bytes = Arc::new(b);
    ats.into_iter()
        .map(|at| {
            Arc::new(Record {
                bytes: Arc::clone(&bytes),
                at,
                memo: OnceLock::new(),
            })
        })
        .collect()
}

// ---------------------------------------------------------------------
// Applying one

/// What became of a load that has records.
pub(crate) enum Applied {
    /// It is what a record says, all of it left.
    Yes,
    /// No record holds here; the first read that did not, of the last one
    /// tried (for the trace).
    No(Option<Field>),
    /// (`PHITEX_MEMO_CHECK`) One holds, and the load is to run all the
    /// same, for the two to be compared.
    Check(Arc<Memo>),
}

/// The load of `cx` applied from one of `memos`: its reads made again,
/// and where each gives what it gave, what it left left again. Where none
/// holds, nothing is left and no read stands.
pub(crate) fn apply(
    cx: &mut Ctx<'_>,
    o: &Ops,
    base: &(dyn Fn(&Values, Field) -> Option<ValueId> + Sync),
    memos: &[Arc<Record>],
) -> Result<Applied, Stop> {
    let mut last = None;
    let texts = [false, true].map(|p| sibling_key(cx.values(), cx.node().raw(), cx.args(), p));
    let why = crate::exec::obs_flag!("PHITEX_MEMO_WHY");
    for m in memos.iter().filter_map(|m| m.memo()) {
        let text = texts[usize::from(m.placed)];
        if m.node != cx.node().raw() || m.text != text {
            // (observe: what else would refuse it here)
            if why {
                eprintln!(
                    "memo-why: load {} a record of node {}, its text {}",
                    cx.node().raw(),
                    m.node,
                    if m.text == text {
                        "the same"
                    } else {
                        "another"
                    }
                );
                let _ = m.holds(cx, o, base)?;
                cx.begin_again(0);
            }
            continue;
        }
        let t0 = std::time::Instant::now();
        let held = m.holds(cx, o, base)?;
        let t1 = t0.elapsed();
        match held {
            Ok(()) if crate::exec::obs_flag!("PHITEX_MEMO_CHECK") => {
                cx.begin_again(0);
                return Ok(Applied::Check(Arc::clone(m)));
            }
            Ok(()) => {
                if m.leave(cx, o) {
                    if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
                        crate::exec::later(format!(
                            "pkgmemo: load {} applied: {} reads {:.1} ms; {} definitions, {} PDF commands {:.1} ms",
                            m.node,
                            m.reads.len(),
                            t1.as_secs_f64() * 1e3,
                            m.defs.len(),
                            m.cmds.len(),
                            t0.elapsed().saturating_sub(t1).as_secs_f64() * 1e3,
                        ));
                    }
                    return Ok(Applied::Yes);
                }
            }
            Err(f) => last = f,
        }
        cx.begin_again(0);
    }
    Ok(Applied::No(last))
}

impl Memo {
    fn field(&self, v: &Values, k: u32) -> Field {
        Field(self.table.value(v, k, &self.made))
    }

    /// What its load defines, by value, for readers after the load to run
    /// on before it has been applied (the values its application leaves:
    /// made once).
    fn predicted(&self, v: &Values) -> Vec<(Field, ValueId)> {
        self.defs
            .iter()
            .filter_map(|(f, _, d)| match d {
                Def::Is(x) => Some((self.field(v, *f), self.table.value(v, *x, &self.made))),
                Def::Add(_) | Def::Append(_) => None,
            })
            .collect()
    }

    /// The values of [`Memo::predicted`] made in `v` on `threads` threads,
    /// each made once whoever asks first (17,700 definitions of acmart's
    /// class, 49 ms on one). By the table's nodes in their order, a list's
    /// parts before it, up to the last a definition has: by definition, the
    /// threads met at the values many of them share, each making them all.
    pub(crate) fn warm(&self, v: &Values, threads: usize) {
        const PART: usize = 1024;
        let last = self.defs.iter().map(|(f, _, d)| match d {
            Def::Is(x) | Def::Append(x) => *f.max(x),
            Def::Add(_) => *f,
        });
        let n = last.max().map_or(0, |k| k as usize + 1);
        let t0 = std::time::Instant::now();
        crate::exec::Fan::for_each(&mut crate::exec::Inner(threads), n.div_ceil(PART), &|i| {
            for k in i * PART..((i + 1) * PART).min(n) {
                self.table
                    .value(v, u32::try_from(k).unwrap_or(0), &self.made);
            }
        });
        crate::timeline::note(
            &format!("a load's record warmed: {n} nodes in"),
            t0.elapsed(),
        );
    }

    /// The values made of it so far, for a collection.
    pub(crate) fn roots(&self, keep: &mut dyn FnMut(ValueId)) {
        self.made.roots(keep);
    }

    /// Its place and the answers that are neither the format's nor the
    /// environment's: what tells one record of a load from another.
    fn first_reads(&self) -> (u64, Vec<(Option<String>, u32, u64)>) {
        let xs = self
            .reads
            .iter()
            .take_while(|r| r.kind == FIELD && r.seen != Seen::Format)
            .map(|r| {
                let d = if let Seen::Is(d) = r.seen { d } else { 0 };
                (self.table.name(r.f).map(str::to_owned), r.path, d)
            })
            .collect();
        (self.text, xs)
    }

    /// By read of `reads`, the format's value (`base`) of the field where that
    /// was the answer, given to the environment too, whose provider asks the
    /// format first: made on the run's threads.
    fn formats(
        &self,
        reads: &[Read],
        cx: &Ctx<'_>,
        base: &(dyn Fn(&Values, Field) -> Option<ValueId> + Sync),
    ) -> Vec<Option<ValueId>> {
        const PART: usize = 1024;
        let v = cx.values();
        let mut ex = crate::exec::Inner(cx.threads().min(crate::pkgrec::WARM_THREADS));
        let parts = crate::exec::map_on(&mut ex, reads.len().div_ceil(PART), &|i| {
            reads[i * PART..]
                .iter()
                .take(PART)
                .map(|r| {
                    let of = r.kind == FIELD && r.seen == Seen::Format;
                    of.then(|| self.field(v, r.f)).map(|f| (f, base(v, f)))
                })
                .collect::<Vec<_>>()
        });
        let all = || parts.iter().flatten().copied();
        let answers: Vec<(Field, ValueId)> = all()
            .filter_map(|x| x.and_then(|(f, x)| Some((f, x?))))
            .collect();
        cx.provided(&answers);
        all().map(|x| x.and_then(|x| x.1)).collect()
    }

    /// Whether every read gives what it gave, each made as the load's;
    /// `Err`: the field of the first that does not.
    #[allow(clippy::too_many_lines)]
    fn holds(
        &self,
        cx: &mut Ctx<'_>,
        o: &Ops,
        base: &(dyn Fn(&Values, Field) -> Option<ValueId> + Sync),
    ) -> Result<Result<(), Option<Field>>, Stop> {
        let v = cx.values();
        // (observe: every read that refuses the record, not the first alone)
        let why = crate::exec::obs_flag!("PHITEX_MEMO_WHY");
        let mut refused: Option<Option<Field>> = None;
        for s in &self.siblings {
            let ok = if s.ends {
                cx.ends_before(s.i, o.exec)
            } else {
                match cx.following(s.i) {
                    None => s.key.is_none(),
                    Some((op, args)) => {
                        let key = |n: u64| {
                            if s.i < self.claim {
                                sibling_key(v, n, &args, self.placed)
                            } else {
                                looked_key(v, n, &args, self.placed, self.words_end)
                            }
                        };
                        op == o.exec
                            && cx
                                .followed(s.i)
                                .is_some_and(|n| s.key == Some(key(n.raw())))
                    }
                }
            };
            if !ok {
                if why {
                    eprintln!(
                        "memo-why: load {} sibling {} (taken {}, the end {})",
                        cx.node().raw(),
                        s.i,
                        s.i < self.claim,
                        s.ends
                    );
                    refused = Some(None);
                    continue;
                }
                return Ok(Err(None));
            }
        }
        let code = |p: &[(u8, u64, Option<u32>)]| -> Vec<StepCode> {
            p.iter()
                .map(|&(k, i, x)| (k, i, x.map(|x| self.table.value(v, x, &self.made))))
                .collect()
        };
        let mut ids = Vec::with_capacity(self.paths.len());
        for p in &self.paths {
            let Some(id) = cx.path_of(&code(p)) else {
                return Ok(Err(None));
            };
            ids.push(id);
        }
        // (the format's values ahead of the reads, four times as many each
        // time: a record its first reads refuse made few for nothing)
        let (mut formats, mut room) = (Vec::new().into_iter(), 1024);
        for (i, r) in self.reads.iter().enumerate() {
            if formats.len() == 0 {
                let n = (self.reads.len() - i).min(room);
                formats = self.formats(&self.reads[i..i + n], cx, base).into_iter();
                room *= 4;
            }
            let format = formats.next().flatten();
            let f = self.field(v, r.f);
            let (steps, p) = (&self.paths[r.path as usize], ids[r.path as usize]);
            let x = match r.kind {
                FIELD if steps.first().is_some_and(|s| s.0 == DERIVED) => {
                    let spec = steps[0].2.map(|x| self.table.value(v, x, &self.made));
                    let xs = spec.map(|s| list_of(v, s)).unwrap_or_default();
                    let [_, pre, j, suf] = xs[..] else {
                        return Ok(Err(Some(f)));
                    };
                    let Some(then) = cx.path_of(&code(&steps[1..])) else {
                        return Ok(Err(Some(f)));
                    };
                    cx.read_derived(f, &str_of(v, pre), int_of(v, j), &str_of(v, suf), then)?
                        .0
                }
                FIELD => {
                    let (whole, env, x) = cx.read_again(f, p)?;
                    if r.seen == Seen::Format {
                        if !env || whole != format {
                            if why {
                                why_not(cx, f, "the format's", whole);
                                refused.get_or_insert(Some(f));
                                continue;
                            }
                            return Ok(Err(Some(f)));
                        }
                        continue;
                    }
                    x
                }
                ENV => cx.env_path(f, p)?,
                BEFORE => cx.fold_path(f, None, None, p)?,
                FINAL => cx.read_final_path(f, p)?,
                _ => match cx.read_at(f, At::End(cx.unit()))? {
                    FieldAt::Def(x, _) => Some(x),
                    FieldAt::Gone | FieldAt::Unset => None,
                },
            };
            let now = x.map_or(Seen::None, |x| Seen::Is(digest(v, x)));
            if now != r.seen {
                if why {
                    let kind = ["", "environment", "contributions before", "last", "end"];
                    why_not(cx, f, kind.get(r.kind as usize).unwrap_or(&""), x);
                    refused.get_or_insert(Some(f));
                    continue;
                }
                return Ok(Err(Some(f)));
            }
        }
        Ok(refused.map_or(Ok(()), Err))
    }

    /// What the run left, left again; `false` (nothing left) where a PDF
    /// command does not come out as it was.
    fn leave(&self, cx: &mut Ctx<'_>, o: &Ops) -> bool {
        let v = cx.values();
        let mut cmds = Vec::with_capacity(self.cmds.len());
        for c in &self.cmds {
            let mut rec = c.rec.clone();
            let val = |k: &Option<u32>| k.map(|k| self.table.value(v, k, &self.made));
            let (vals, ans) = c.nodes.split_at(rec.vals.len());
            for (x, k) in rec.vals.iter_mut().zip(vals) {
                *x = val(k);
            }
            for (a, k) in rec.ans.iter_mut().zip(ans) {
                if let Ans::X(x) = a {
                    *x = val(k);
                }
            }
            let Some(cmd) = crate::pdfout::cmd_again(v, &rec) else {
                return false;
            };
            cmds.push((c.key, c.num, rec.serial, cmd));
        }
        let stream = o
            .stream
            .load(std::sync::atomic::Ordering::Relaxed)
            .then_some(&*o.stream_objs);
        crate::pdfout::cmds_put(v, &o.pdf_cmds, stream, cmds);
        if !self.counters.is_empty() {
            let mut cs = o
                .counters
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for &(n, f) in &self.counters {
                if let Some(n) = self.table.name(n) {
                    cs.insert(crate::val::CsId::intern(n).name(), self.field(v, f));
                }
            }
        }
        for (f, global, d) in &self.defs {
            let f = self.field(v, *f);
            let loc = if *global {
                Locality::Global
            } else {
                Locality::Local
            };
            match d {
                Def::Is(x) => cx.define_with(f, self.table.value(v, *x, &self.made), loc),
                Def::Add(c) => cx.define_rel_with(f, *c, loc),
                Def::Append(x) => {
                    cx.define_append_with(f, self.table.value(v, *x, &self.made), loc);
                }
            }
        }
        for &(f, x) in &self.contribs {
            cx.contribute(self.field(v, f), self.table.value(v, x, &self.made));
        }
        if let Some((flags, k)) = self.rest {
            let pid = v.int(cx.node().raw().cast_signed());
            let i = cx.follow(o.resume, vec![v.int(flags), pid, v.int(k)]);
            // (its brackets until it runs, as the run foretold them,
            // `Run::fold_here`)
            let f = crate::pages::cont_field(v, pid, u32::try_from(k).unwrap_or(0));
            let cont = self
                .defs
                .iter()
                .find(|(g, ..)| self.field(v, *g) == f)
                .and_then(|(_, _, d)| match d {
                    Def::Is(x) => list_of(v, self.table.value(v, *x, &self.made))
                        .first()
                        .copied(),
                    _ => None,
                });
            if let Some(cont) = cont {
                let e = crate::ops::predicted_effect(o, v, &[cont], true);
                cx.predict_placed_effect(i, e);
            }
        }
        cx.claim(self.claim);
        cx.set_effect(self.effect);
        true
    }

    /// The first thing `now`, a record of the load's run in this store,
    /// left that this one does not say, or does otherwise.
    fn differs(&self, now: &Memo, v: &Values) -> Option<String> {
        let val = |m: &Memo, k: u32| m.table.value(v, k, &m.made);
        let show = |x: ValueId| v.render(x).chars().take(160).collect::<String>();
        if (self.claim, self.effect, self.rest) != (now.claim, now.effect, now.rest) {
            return Some(format!(
                "claim {} effect {:?} rest {:?}, now {} {:?} {:?}",
                self.claim, self.effect, self.rest, now.claim, now.effect, now.rest
            ));
        }
        let defs = |m: &Memo| -> Vec<(ValueId, bool, u8, i64, ValueId)> {
            m.defs
                .iter()
                .map(|(f, g, d)| {
                    let (k, n, x) = match d {
                        Def::Is(x) => (0, 0, val(m, *x)),
                        Def::Add(c) => (1, *c, ValueId::UNIT),
                        Def::Append(x) => (2, 0, val(m, *x)),
                    };
                    (val(m, *f), *g, k, n, x)
                })
                .collect()
        };
        let pairs = |m: &Memo, xs: &[(u32, u32)]| -> Vec<(ValueId, ValueId)> {
            xs.iter().map(|&(f, x)| (val(m, f), val(m, x))).collect()
        };
        let (a, b) = (defs(self), defs(now));
        if let Some((x, y)) = a.iter().zip(&b).find(|(x, y)| x != y) {
            return Some(format!(
                "definition of {} {}, now of {} {}",
                show(x.0),
                show(x.4),
                show(y.0),
                show(y.4)
            ));
        }
        if a.len() != b.len() {
            return Some(format!("{} definitions, now {}", a.len(), b.len()));
        }
        // (how the hint bounded the run is the build's, counted for its
        // statistics)
        let kept = |xs: Vec<(ValueId, ValueId)>| -> Vec<(ValueId, ValueId)> {
            xs.into_iter()
                .filter(|x| !str_of(v, x.0).starts_with("hints:"))
                .collect()
        };
        let (a, b) = (
            kept(pairs(self, &self.contribs)),
            kept(pairs(now, &now.contribs)),
        );
        for (x, y) in a.iter().zip(&b) {
            if x.0 != y.0 {
                return Some(format!("contribution to {}, now {}", show(x.0), show(y.0)));
            }
            if let Some(d) = first_difference(v, x.1, y.1) {
                return Some(format!("contribution to {}: {d}", show(x.0)));
            }
        }
        if a.len() != b.len() {
            return Some(format!("{} contributions, now {}", a.len(), b.len()));
        }
        if pairs(self, &self.counters) != pairs(now, &now.counters) {
            return Some("the counters".to_owned());
        }
        let cmds = |m: &Memo| -> Vec<_> {
            m.cmds
                .iter()
                .map(|c| {
                    let xs: Vec<_> = c.nodes.iter().map(|k| k.map(|k| val(m, k))).collect();
                    (c.key, c.num, c.rec.step.clone(), c.rec.digest, xs)
                })
                .collect()
        };
        (cmds(self) != cmds(now)).then(|| "the PDF commands".to_owned())
    }

    // -----------------------------------------------------------------
    // Bytes: the values' table, then the rest as LEB128.

    #[allow(clippy::too_many_lines)]
    fn write(&self) -> Vec<u8> {
        let mut o = Vec::new();
        self.table.write(&mut o);
        let mut e = Out(&mut o);
        e.u(self.node);
        e.u(self.text);
        e.u(u64::from(self.placed) | (u64::from(self.words_end) << 1));
        e.n(self.claim);
        let (k, b) = match self.effect {
            Effect::None | Effect::Pending => (0, phitex_defuse::Brackets::default()),
            Effect::Open => (1, phitex_defuse::Brackets::default()),
            Effect::Close => (2, phitex_defuse::Brackets::default()),
            Effect::Scope(b) => (3, b),
        };
        for x in [k, b.closes, b.opens, u8::from(b.before)] {
            e.u(u64::from(x));
        }
        e.u(u64::from(self.rest.is_some()));
        if let Some((flags, k)) = self.rest {
            e.u(flags.cast_unsigned());
            e.u(k.cast_unsigned());
        }
        e.n(self.siblings.len());
        for s in &self.siblings {
            e.n(s.i);
            e.u(u64::from(s.ends));
            e.opt(s.key);
        }
        e.n(self.paths.len());
        for p in &self.paths {
            e.n(p.len());
            for &(k, i, x) in p {
                e.u(u64::from(k));
                e.u(i);
                e.opt(x.map(u64::from));
            }
        }
        e.n(self.reads.len());
        for r in &self.reads {
            e.u(u64::from(r.kind));
            e.u(u64::from(r.f));
            e.u(u64::from(r.path));
            match r.seen {
                Seen::Format => e.u(0),
                Seen::None => e.u(1),
                Seen::Is(d) => {
                    e.u(2);
                    e.0.extend_from_slice(&d.to_le_bytes());
                }
            }
        }
        e.n(self.defs.len());
        for (f, g, d) in &self.defs {
            e.u(u64::from(*f));
            e.u(u64::from(*g));
            let (k, x) = match d {
                Def::Is(x) => (0, u64::from(*x)),
                Def::Add(c) => (1, c.cast_unsigned()),
                Def::Append(x) => (2, u64::from(*x)),
            };
            e.u(k);
            e.u(x);
        }
        for xs in [&self.contribs, &self.counters] {
            e.n(xs.len());
            for &(f, x) in xs {
                e.u(u64::from(f));
                e.u(u64::from(x));
            }
        }
        e.n(self.cmds.len());
        for x in &self.cmds {
            let (c, nodes) = (&x.rec, &x.nodes);
            e.u(x.key.cast_unsigned());
            e.opt(x.num.map(i64::cast_unsigned));
            e.u(c.serial);
            e.n(c.words.len());
            for &x in &c.words {
                e.u(x);
            }
            for x in c.wparams {
                e.u(u64::from(x.cast_unsigned()));
            }
            e.u(u64::from(c.step.kind));
            e.u(u64::from(c.step.flags));
            e.u(c.step.n.cast_unsigned());
            e.bytes(&c.step.x);
            e.bytes(&c.step.y);
            e.n(c.ids.len());
            for &i in &c.ids {
                e.u(u64::from(i));
            }
            for b in [c.space, c.read_in, c.image] {
                e.u(u64::from(b));
            }
            e.n(c.ans.len());
            for a in &c.ans {
                match a {
                    Ans::X(_) => e.u(0),
                    Ans::Exp(None) => e.u(1),
                    Ans::Exp(Some((a, b, c, d))) => {
                        e.u(2);
                        for n in [a, b, c] {
                            e.u(u64::from(n.cast_unsigned()));
                        }
                        e.u(u64::from(*d));
                    }
                    Ans::Pk(a, b) => {
                        e.u(3);
                        e.bytes(a.as_bytes());
                        e.bytes(b.as_bytes());
                    }
                }
            }
            for x in nodes {
                e.opt(x.map(u64::from));
            }
            e.u(c.digest);
        }
        o
    }

    fn read(b: &[u8]) -> Option<Memo> {
        let (table, rest) = FormatEnv::read(b)?;
        Memo::read_with(table, rest)
    }

    #[allow(clippy::too_many_lines)]
    fn read_with(table: FormatEnv, rest: &[u8]) -> Option<Memo> {
        let mut d = In(rest);
        let node = d.u()?;
        let text = d.u()?;
        let flags = d.u()?;
        let (placed, words_end) = (flags & 1 != 0, flags & 2 != 0);
        let claim = d.n()?;
        let k = d.u()?;
        let b = phitex_defuse::Brackets {
            closes: u8::try_from(d.u()?).ok()?,
            opens: u8::try_from(d.u()?).ok()?,
            before: d.u()? != 0,
        };
        let effect = match k {
            0 => Effect::None,
            1 => Effect::Open,
            2 => Effect::Close,
            3 => Effect::Scope(b),
            _ => return None,
        };
        let rest = match d.u()? {
            0 => None,
            _ => Some((d.u()?.cast_signed(), d.u()?.cast_signed())),
        };
        let siblings = d.many(|d| {
            Some(Sibling {
                i: d.n()?,
                ends: d.u()? != 0,
                key: d.opt()?,
            })
        })?;
        let paths = d.many(|d| {
            d.many(|d| {
                let (k, i) = (u8::try_from(d.u()?).ok()?, d.u()?);
                Some((k, i, d.onode(&table)?))
            })
        })?;
        let reads = d.many(|d| {
            let (kind, f, path) = (u8::try_from(d.u()?).ok()?, d.node(&table)?, d.u()?);
            let seen = match d.u()? {
                0 => Seen::Format,
                1 => Seen::None,
                _ => Seen::Is(d.word()?),
            };
            let path = u32::try_from(path).ok()?;
            ((path as usize) < paths.len()).then_some(Read {
                kind,
                f,
                path,
                seen,
            })
        })?;
        let defs = d.many(|d| {
            let (f, g, k) = (d.node(&table)?, d.u()? != 0, d.u()?);
            let x = match k {
                0 => Def::Is(d.node(&table)?),
                1 => Def::Add(d.u()?.cast_signed()),
                _ => Def::Append(d.node(&table)?),
            };
            Some((f, g, x))
        })?;
        let contribs = d.many(|d| Some((d.node(&table)?, d.node(&table)?)))?;
        let counters = d.many(|d| Some((d.node(&table)?, d.node(&table)?)))?;
        let cmds = d.many(|d| {
            let key = d.u()?.cast_signed();
            let num = d.opt()?.map(u64::cast_signed);
            let serial = d.u()?;
            let words = d.many(In::u)?;
            let mut wparams = [0i32; 6];
            for x in &mut wparams {
                *x = u32::try_from(d.u()?).ok()?.cast_signed();
            }
            let step = crate::pdfout::StepRec {
                kind: u8::try_from(d.u()?).ok()?,
                flags: u8::try_from(d.u()?).ok()?,
                n: d.u()?.cast_signed(),
                x: d.bytes()?.to_vec(),
                y: d.bytes()?.to_vec(),
            };
            let ids = d.many(|d| u32::try_from(d.u()?).ok())?;
            let (space, read_in, image) = (d.u()? != 0, d.u()? != 0, d.u()? != 0);
            let ans = d.many(|d| {
                Some(match d.u()? {
                    0 => Ans::X(None),
                    1 => Ans::Exp(None),
                    2 => {
                        let mut n = [0i32; 3];
                        for n in &mut n {
                            *n = u32::try_from(d.u()?).ok()?.cast_signed();
                        }
                        Ans::Exp(Some((n[0], n[1], n[2], d.u()? != 0)))
                    }
                    _ => {
                        let mut s = || Some(std::str::from_utf8(d.bytes()?).ok()?.to_owned());
                        Ans::Pk(s()?, s()?)
                    }
                })
            })?;
            let nodes = (0..2 + ans.len())
                .map(|_| d.onode(&table))
                .collect::<Option<Vec<_>>>()?;
            Some(Command {
                key,
                num,
                rec: CmdRec {
                    serial,
                    words,
                    wparams,
                    step,
                    ids,
                    space,
                    read_in,
                    image,
                    ans,
                    digest: d.u()?,
                    vals: [None, None],
                },
                nodes,
            })
        })?;
        let made = table.made();
        d.0.is_empty().then_some(Memo {
            table,
            made,
            node,
            text,
            placed,
            words_end,
            claim,
            effect,
            rest,
            siblings,
            paths,
            reads,
            defs,
            contribs,
            counters,
            cmds,
        })
    }
}

struct Out<'a>(&'a mut Vec<u8>);

impl Out<'_> {
    fn u(&mut self, mut x: u64) {
        while x >= 0x80 {
            self.0.push(u8::try_from(x & 0x7f).unwrap_or(0) | 0x80);
            x >>= 7;
        }
        self.0.push(u8::try_from(x).unwrap_or(0));
    }
    fn n(&mut self, x: usize) {
        self.u(x as u64);
    }
    fn bytes(&mut self, b: &[u8]) {
        self.n(b.len());
        self.0.extend_from_slice(b);
    }
    fn opt(&mut self, x: Option<u64>) {
        self.u(u64::from(x.is_some()));
        if let Some(x) = x {
            self.u(x);
        }
    }
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn u(&mut self) -> Option<u64> {
        let (mut x, mut k) = (0u64, 0u32);
        loop {
            let (&b, rest) = self.0.split_first()?;
            self.0 = rest;
            x |= u64::from(b & 0x7f).checked_shl(k)?;
            if b < 0x80 {
                return Some(x);
            }
            k += 7;
        }
    }
    fn n(&mut self) -> Option<usize> {
        usize::try_from(self.u()?).ok()
    }
    fn word(&mut self) -> Option<u64> {
        let (a, rest) = self.0.split_first_chunk::<8>()?;
        self.0 = rest;
        Some(u64::from_le_bytes(*a))
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.n()?;
        let (a, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(a)
    }
    #[allow(clippy::option_option)]
    fn opt(&mut self) -> Option<Option<u64>> {
        Some(if self.u()? == 0 {
            None
        } else {
            Some(self.u()?)
        })
    }
    fn node(&mut self, t: &FormatEnv) -> Option<u32> {
        let k = u32::try_from(self.u()?).ok()?;
        t.has(k).then_some(k)
    }
    #[allow(clippy::option_option)]
    fn onode(&mut self, t: &FormatEnv) -> Option<Option<u32>> {
        Some(if self.u()? == 0 {
            None
        } else {
            Some(self.node(t)?)
        })
    }
    fn many<T>(&mut self, mut f: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let n = self.n()?;
        let mut out = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            out.push(f(self)?);
        }
        Some(out)
    }
}

/// The records a build has of its loads, each asked of the host's store
/// once, and the loads that ran their commands since the records were last
/// stored.
#[derive(Default)]
pub(crate) struct Memos {
    by_key: std::sync::Mutex<phitex_defuse::FxHashMap<String, Kept>>,
    /// The format's bindings, once the job's environment is made.
    pub base: OnceLock<BaseEnv>,
    fresh: std::sync::Mutex<FxHashSet<u64>>,
    /// The loads with records, by node: whether the last run applied one
    /// (else none held).
    ended: std::sync::Mutex<phitex_defuse::FxHashMap<u64, bool>>,
    /// (`PHITEX_MEMO_CHECK`) The loads whose last run was made though a record
    /// held, with it. A load run again on another state, which refused it, has
    /// none: its run is not the one the record stood for.
    checks: std::sync::Mutex<std::collections::BTreeMap<u64, Arc<Memo>>>,
}

/// The format's bindings by field.
pub(crate) type BaseEnv = Arc<dyn Fn(&Values, Field) -> Option<ValueId> + Send + Sync>;

type Kept = Arc<OnceLock<Vec<Arc<Record>>>>;

impl Memos {
    /// The records of load `key`, asked of `source` the first time.
    pub(crate) fn of(
        &self,
        key: &str,
        source: Option<&crate::api::PkgrecSource>,
    ) -> Vec<Arc<Record>> {
        let Some(source) = source else {
            return Vec::new();
        };
        let cell = Arc::clone(self.by_key.locked().entry(key.to_owned()).or_default());
        cell.get_or_init(|| {
            let t0 = std::time::Instant::now();
            let b = source(key).unwrap_or_default();
            let t1 = t0.elapsed();
            crate::timeline::note(&format!("a load's records, {} bytes: read", b.len()), t1);
            let ms = read(b);
            // (the latest here: whoever reads the records ahead of the
            // build, `LoadHints::read_ahead`, decodes it there)
            let _ = ms.first().map(|m| m.memo());
            crate::timeline::note("a load's records: decoded", t0.elapsed().saturating_sub(t1));
            ms
        })
        .clone()
    }

    /// The loads applied, and those with records none of which held.
    pub(crate) fn counts(&self) -> (u64, u64) {
        let m = self.ended.locked();
        let yes = m.values().filter(|&&x| x).count() as u64;
        (yes, m.len() as u64 - yes)
    }

    /// Load `n` ended applied from a record, or by its commands though it
    /// has some.
    fn end(&self, n: u64, applied: bool) {
        if applied {
            self.fresh.locked().remove(&n);
        }
        self.ended.locked().insert(n, applied);
    }

    /// Load `n` is run by its commands.
    pub(crate) fn runs(&self, n: u64) {
        self.fresh.locked().insert(n);
    }

    /// The loads run by their commands since this was last asked, in
    /// order.
    pub(crate) fn take_fresh(&self) -> Vec<u64> {
        let mut xs: Vec<u64> = std::mem::take(&mut *self.fresh.locked())
            .into_iter()
            .collect();
        xs.sort_unstable();
        xs
    }

    /// The values the records made, for a collection.
    pub(crate) fn roots(&self, keep: &mut dyn FnMut(ValueId)) {
        for ms in self.by_key.locked().values().filter_map(|c| c.get()) {
            for m in ms.iter().filter_map(|m| m.memo.get()?.as_ref()) {
                m.roots(keep);
            }
        }
    }

    /// (`PHITEX_MEMO_CHECK`) What each load run though a record held left
    /// that the record does not say, a line a load.
    pub(crate) fn check(
        &self,
        eng: &Engine,
        o: &Ops,
        base: &dyn Fn(&Values, Field) -> Option<ValueId>,
    ) -> Vec<String> {
        let v = eng.values();
        let xs = std::mem::take(&mut *self.checks.locked());
        xs.into_iter()
            .map(|(n, m)| {
                let now = make(eng, o, base, NodeId::from_raw(n))
                    .and_then(|b| Memo::read(&b).ok_or_else(|| "unreadable".to_owned()));
                let r = now.map(|now| m.differs(&now, v));
                match r {
                    Ok(None) => format!("memo-check: load {n} same"),
                    Ok(Some(d)) => format!("memo-check: load {n} DIFFERS: {d}"),
                    Err(e) => format!("memo-check: load {n} DIFFERS: no record of its run: {e}"),
                }
            })
            .collect()
    }
}

/// The definitions predicted of a load that has records: those of the one
/// of its text, the latest. (Its place, its node, is not known where a node
/// is made: a record of another place gives a guess as good.)
pub(crate) fn predicted(
    v: &Values,
    memos: &[Arc<Record>],
    args: &[ValueId],
) -> Option<Vec<(Field, ValueId)>> {
    let m = memos
        .iter()
        .filter_map(|m| m.memo())
        .find(|m| m.text == sibling_key(v, m.node, args, m.placed))?;
    let t0 = std::time::Instant::now();
    let ds = m.predicted(v);
    crate::timeline::note(
        &format!("a load's record: {} definitions predicted", ds.len()),
        t0.elapsed(),
    );
    Some(ds)
}

/// (observe) Field `f`, whose answer refuses a record: the answer now.
fn why_not(cx: &Ctx<'_>, f: Field, kind: &str, now: Option<ValueId>) {
    let v = cx.values();
    eprintln!(
        "memo-why: load {} {kind} {}: now {}",
        cx.node().raw(),
        crate::val::field_name(v, f),
        now.map_or_else(
            || "none".to_owned(),
            |x| v.render(x).chars().take(120).collect()
        )
    );
}

/// The load of `cx` applied from a record of it, if one holds
/// ([`Applied::Yes`]: the run is over). Whether none holds is judged only by
/// reads made once all the text before the load has run: read before that, a
/// record is judged on what is still to come, and a load run for nothing
/// costs what the record saves (Grail's class: 1.3 s, a piece two lines
/// above it committing between the read that refused its record and the
/// question whether any text was still to run). Where some has not run, the
/// load stops until it has, what it is predicted to define left standing:
/// the loads after it apply their records on that.
pub(crate) fn load(
    cx: &mut Ctx<'_>,
    o: &Ops,
    l: &crate::pkgrec::LoadHints,
    key: &str,
) -> Result<Applied, Stop> {
    let n = cx.node().raw();
    let memos = l.memos(key);
    let Some(base) = l.memos.base.get().filter(|_| !memos.is_empty()) else {
        l.memos.runs(n);
        return Ok(Applied::No(None));
    };
    let got = loop {
        // (asked before the reads: what they find is final only then. The
        // question is no read of the load's, should a record hold)
        let ran = cx.hole_before()?.is_none();
        if !ran {
            cx.begin_again(0);
        }
        let got = apply(cx, o, &**base, &memos)?;
        if ran || !matches!(got, Applied::No(_)) {
            break got;
        }
        if let Some(h) = cx.hole_before()? {
            return Err(cx.wait_for_hole(h, true));
        }
    };
    match got {
        Applied::Yes => {
            l.memos.end(cx.node().raw(), true);
        }
        Applied::Check(ref m) => {
            if crate::exec::obs_flag!("PHITEX_PKG_TRACE") {
                eprintln!("pkgmemo: load {n} {key}: holds, run to be checked");
            }
            l.memos.checks.locked().insert(n, Arc::clone(m));
            l.memos.runs(n);
        }
        Applied::No(f) => {
            l.memos.checks.locked().remove(&n);
            // (the text asked to run again since)
            cx.wait_text_before()?;
            l.memos.end(cx.node().raw(), false);
            l.memos.runs(n);
            if crate::exec::obs_flag!("PHITEX_PKG_TRACE") {
                eprintln!(
                    "pkgmemo: load {n} {key}: none of {} records holds: {}",
                    memos.len(),
                    f.map_or_else(
                        || "another place or sibling".to_owned(),
                        |f| crate::val::field_name(cx.values(), f)
                    )
                );
            }
        }
    }
    Ok(got)
}

#[cfg(test)]
mod tests {
    use super::{looked_key, names};
    use phitex_defuse::Engine;

    /// Loads are named by their number among the loads, whatever stands
    /// between them, and every slice has a name of its own.
    #[test]
    fn loads_are_named_by_their_number() {
        let (c, u, b) = (
            "\\documentclass{a}\n",
            "\\usepackage{b}\n",
            "\\begin{document}\n",
        );
        let plain = [
            c,
            u,
            u,
            "\\title{x}\n",
            b,
            "x\n",
            "y\n",
            "z\n",
            u,
            "w\n",
            "v\n",
            "\\end{document}\n",
        ];
        let other = [
            "% one\n",
            c,
            "\n",
            "% two\n",
            u,
            "% 3\n",
            u,
            "%\n",
            "%\n",
            "%\n",
            "%\n",
            b,
            "x\n",
            "\\end{document}\n",
        ];
        for (xs, loads) in [(&plain[..], [0, 1, 2]), (&other[..], [1, 4, 6])] {
            let got = names(xs.iter().copied());
            let mut all = got.clone();
            all.sort_unstable();
            assert_eq!(all, (0..xs.len()).collect::<Vec<_>>());
            assert_eq!(loads.map(|k| got[k]), [0, 4, 8]);
        }
        assert_eq!(names(["x\n", b].into_iter()), [0usize; 0]);
        let mut few = names([c, u, u].into_iter());
        few.sort_unstable();
        assert_eq!(few, [0, 1, 2]);
    }

    /// A line only looked at is another where its first token is, or may be
    /// (a letter's code changed), and the same whatever follows that.
    #[test]
    fn a_line_looked_at_is_its_first_token() {
        let eng = Engine::new();
        let v = eng.values();
        let key = |n: u64, text: &str| {
            let seg = v.list(vec![v.str("s"), v.str(text), v.int(7)]);
            looked_key(v, n, &[v.list(vec![seg]), v.int(1)], true, false)
        };
        let k = key(3, "\\title{One}\n");
        assert_eq!(k, key(3, "\\title{Two, longer}\nmore\n"));
        for (n, other) in [
            (4, "\\title{One}\n"),
            (3, "\\titlex{One}\n"),
            (3, "\\title [One]\n"),
            (3, "\\title@{One}\n"),
            (3, "title{One}\n"),
        ] {
            assert_ne!(k, key(n, other), "{n} {other}");
        }
        // (what ends the word, where the run read that each of them does; no
        // other character, nor the line's end)
        let ended = |text: &str| {
            let seg = v.list(vec![v.str("s"), v.str(text), v.int(7)]);
            looked_key(v, 3, &[v.list(vec![seg]), v.int(1)], true, true)
        };
        let k = ended("\\title{One}\n");
        for same in [
            "\\title[One]\n",
            "\\title %\n",
            "\\title\\x\n",
            "\\title%\n",
        ] {
            assert_eq!(k, ended(same), "{same}");
        }
        for other in [
            "\\title",
            "\\title@{One}\n",
            "\\titlex{One}\n",
            "\\title^^41\n",
        ] {
            assert_ne!(k, ended(other), "{other}");
        }
        // (its place in the file, where the run did not use it)
        let line_at = |text: &str, at: i64, placed: bool| {
            let seg = v.list(vec![
                v.str("s"),
                v.str(text),
                v.int(2),
                v.int(-2),
                v.int(3),
                v.str("f"),
                v.int(at),
            ]);
            looked_key(v, 3, &[v.list(vec![seg]), v.int(1)], placed, false)
        };
        let at = |n: i64, placed: bool| line_at("% c", n, placed);
        assert_eq!(at(10, false), at(20, false));
        assert_ne!(at(10, true), at(20, true));
        // (the file's first line is another only where it may begin with a
        // byte order mark, which no line of ASCII does)
        assert_eq!(at(0, false), at(20, false));
        let bom = |n: i64| line_at("\u{feff}% c", n, false);
        assert_ne!(bom(0), bom(20));
        assert_eq!(bom(10), bom(20));
        assert_ne!(key(3, "\\a@b\n"), key(3, "\\a@c\n"));
        assert_ne!(key(3, "% one\n"), key(3, "% two\n"));
    }
}
