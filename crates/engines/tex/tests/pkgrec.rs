//! Package loads' records (`crate::pkgrec`): a load's recorded
//! definition and read sets become its declared hint in a later build,
//! so independent loads run side by side; a changed file falls back to
//! the unrecorded hint, and a run that defines outside its record is
//! refuted by the engine and recorded anew. The output never changes.
//!
//! Plain TeX with a `\usepackage` that `\input`s `NAME.sty` (the loads
//! are sliced as LaTeX's are: one node each).

use crate::common;

use std::path::{Path, PathBuf};

use phitex_tex::{Build, Options, Speculation};

const DEF: &str = "\\def\\usepackage#1{\\input #1.sty }\n";

fn dir(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("pkgrec-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for (n, t) in files {
        std::fs::write(d.join(n), t).unwrap();
    }
    d
}

fn opts(d: &Path, spec: Speculation, recs: Vec<u8>) -> Options {
    Options {
        speculation: spec,
        pkgrec: recs,
        ..common::options("./doc.tex", "doc", " TeX output", d)
    }
}

fn build(d: &Path, doc: &str, spec: Speculation, recs: Vec<u8>) -> Build {
    common::build(opts(d, spec, recs), Some(&common::plain()), doc)
}

fn sequential(d: &Path, doc: &str) -> Vec<u8> {
    let o = Options {
        threads: Some(1),
        ..opts(d, Speculation::Off, Vec::new())
    };
    common::build(o, Some(&common::plain()), doc).output().0
}

fn note(what: &str, b: &Build) {
    let s = &b.stats;
    eprintln!(
        "{what}: critical path {:?}, loads {} (claimed {}, recorded {}, optimistic {}), load runs {}, at once {}, refuted by field {:?}, undeclared {}",
        s.critical_path,
        s.pkg_loads,
        s.pkg_claimed,
        s.pkg_recorded,
        s.pkg_optimistic,
        s.pkg_runs,
        s.pkg_max_concurrent,
        s.refuted_by_field,
        s.undeclared_definitions
    );
    for l in b.critical_chain_lines() {
        eprintln!("  {l}");
    }
    for l in b.chain_waits() {
        eprintln!("  wait {}", l.chars().take(400).collect::<String>());
    }
}

/// Whether the record of load `key` in `recs` defines `field`.
fn writes(recs: &[u8], key: &str, field: &str) -> bool {
    phitex_tex::pkgrec_summary(recs)
        .iter()
        .any(|(k, w, _)| k == key && w.iter().any(|f| f == field))
}

/// Whether the loads' records in `got` define what those in `want` do,
/// load by load: no load defined outside its record.
fn same_writes(got: &[u8], want: &[u8]) -> bool {
    let sets = |r: &[u8]| {
        let mut v: Vec<(String, Vec<String>)> = phitex_tex::pkgrec_summary(r)
            .into_iter()
            .map(|(k, mut w, _)| {
                w.sort();
                (k, w)
            })
            .collect();
        v.sort();
        v
    };
    sets(got) == sets(want)
}

/// Whether the record of load `key` reads `field`.
fn reads(recs: &[u8], key: &str, field: &str) -> bool {
    phitex_tex::pkgrec_summary(recs)
        .iter()
        .any(|(k, _, r)| k == key && r.iter().any(|f| f == field))
}

fn same(what: &str, got: &[u8], want: &[u8]) {
    if let Some(d) = common::first_difference(got, want) {
        panic!("{what}: {d}");
    }
}

/// Two packages that each define their own macros: on the second build
/// both carry their records and the second no longer waits for the
/// first (the critical path drops); the output equals a sequential
/// build's.
#[test]
fn independent_loads_run_side_by_side() {
    let d = dir(
        "indep",
        &[
            // (each busy for a while on its own register, so that two
            // runs side by side overlap)
            (
                "pa.sty",
                "\\def\\aa{A}\\def\\ab{a}\\countdef\\pacnt=100 \\def\\paloop{\\ifnum\\pacnt<100000 \\advance\\pacnt1 \\expandafter\\paloop\\fi}\\paloop\n",
            ),
            (
                "pb.sty",
                "\\def\\bb{B}\\def\\bc{b}\\countdef\\pbcnt=101 \\def\\pbloop{\\ifnum\\pbcnt<100000 \\advance\\pbcnt1 \\expandafter\\pbloop\\fi}\\pbloop\n",
            ),
        ],
    );
    let doc = format!("{DEF}\\usepackage{{pa}}\n\\usepackage{{pb}}\n\\aa\\bb\\ab\\bc\n\\bye\n");
    let want = sequential(&d, &doc);
    let first = build(&d, &doc, Speculation::Off, Vec::new());
    note("first", &first);
    same("first", &first.output().0, &want);
    assert_eq!(first.stats.pkg_loads, 2);
    assert_eq!(first.stats.pkg_recorded, 0);
    let recs = first.export_pkgrec();
    assert!(!recs.is_empty(), "no records");
    let second = build(&d, &doc, Speculation::Off, recs.clone());
    note("second", &second);
    same("second", &second.output().0, &want);
    assert_eq!(second.stats.pkg_recorded, 2);
    assert!(
        same_writes(&second.export_pkgrec(), &recs),
        "no load defined outside its record"
    );
    // (the two loads are independent: neither is run again, a park
    // woken or a read re-asked, for a field the other defines; whether
    // their runs overlap in time is the scheduler's, not the record's)
    eprintln!(
        "critical path {:?} -> {:?}",
        first.stats.critical_path, second.stats.critical_path
    );
    let load_of = |name: &str| -> Vec<u64> {
        second
            .node_spans()
            .into_iter()
            .filter(|(_, file, a, b)| {
                file.is_none() && doc.get(*a..*b).is_some_and(|t| t.contains(name))
            })
            .map(|x| x.0)
            .collect()
    };
    for (me, other) in [("pa", "pb"), ("pb", "pa")] {
        let nodes = load_of(&format!("\\usepackage{{{me}}}"));
        assert_eq!(nodes.len(), 1, "{me}'s load: {nodes:?}");
        let theirs: Vec<String> = phitex_tex::pkgrec_summary(&recs)
            .into_iter()
            .filter(|(k, _, _)| k.contains(&format!("{{{other}}}")))
            .flat_map(|(_, w, _)| w)
            .collect();
        let by_other: Vec<&(u64, &str, String)> = second
            .stats
            .reruns
            .iter()
            .filter(|r| {
                nodes.contains(&r.0)
                    && r.2
                        .rsplit(' ')
                        .next()
                        .is_some_and(|f| theirs.iter().any(|t| t == f))
            })
            .collect();
        assert!(
            by_other.is_empty(),
            "{me}'s load ran again for what {other} defines: {by_other:?}"
        );
    }
    // a new document loading the same packages: the records are the
    // loads', not the document's
    let other = format!("{DEF}Text.\n\n\\usepackage{{pb}}\n\\usepackage{{pa}}\n\\bc\\ab\n\\bye\n");
    let o = build(&d, &other, Speculation::Off, recs);
    note("other document", &o);
    assert_eq!(o.stats.pkg_recorded, 2);
    same("other document", &o.output().0, &sequential(&d, &other));
    // never seen, under speculation: the optimistic hint
    let spec = build(&d, &doc, Speculation::All, Vec::new());
    note("optimistic", &spec);
    assert_eq!(spec.stats.pkg_optimistic, 2);
    same("optimistic", &spec.output().0, &want);
}

/// Package B reads a macro package A defines: B's record reads it, so B
/// still follows A; the output equals a sequential build's.
#[test]
fn dependent_loads_keep_their_order() {
    let d = dir(
        "dep",
        &[
            ("pa.sty", "\\def\\aa{A}\n"),
            ("pb.sty", "\\edef\\bb{\\aa B}\n"),
        ],
    );
    let doc = format!("{DEF}\\usepackage{{pa}}\n\\usepackage{{pb}}\n\\bb\n\\bye\n");
    let want = sequential(&d, &doc);
    let first = build(&d, &doc, Speculation::Off, Vec::new());
    note("first", &first);
    same("first", &first.output().0, &want);
    let recs = first.export_pkgrec();
    assert!(
        reads(&recs, "\\usepackage{pb}", "cs:aa"),
        "B's record reads \\aa"
    );
    for spec in [Speculation::Off, Speculation::All] {
        let second = build(&d, &doc, spec, recs.clone());
        note("second", &second);
        assert_eq!(second.stats.pkg_recorded, 2);
        assert!(
            same_writes(&second.export_pkgrec(), &recs),
            "no load defined outside its record"
        );
        same("second", &second.output().0, &want);
    }
}

/// A package's file, or a file it reads, changed between builds: its
/// key no longer matches, it loads unbounded, and its record is
/// replaced; the other load keeps its record. In a session, the same
/// through `edit_file`.
#[test]
fn changed_file_falls_back() {
    let d = dir(
        "changed",
        &[
            ("pa.sty", "\\def\\aa{A}\\input pa.def \n"),
            ("pa.def", "\\def\\ac{C}\n"),
            ("pb.sty", "\\def\\bb{B}\n"),
        ],
    );
    let doc = format!("{DEF}\\usepackage{{pa}}\n\\usepackage{{pb}}\n\\aa\\bb\\ac\n\\bye\n");
    let first = build(&d, &doc, Speculation::Off, Vec::new());
    note("first", &first);
    let recs = first.export_pkgrec();
    // the package file
    std::fs::write(
        d.join("pa.sty"),
        "\\def\\aa{AA}\\def\\cc{}\\input pa.def \n",
    )
    .unwrap();
    let second = build(&d, &doc, Speculation::Off, recs.clone());
    note("package changed", &second);
    assert_eq!(
        second.stats.pkg_recorded, 1,
        "pa falls back, pb keeps its record"
    );
    same("package changed", &second.output().0, &sequential(&d, &doc));
    let again = second.export_pkgrec();
    assert!(
        writes(&again, "\\usepackage{pa}", "cs:cc"),
        "record replaced"
    );
    // a file the package reads
    let third = build(&d, &doc, Speculation::Off, again.clone());
    assert_eq!(third.stats.pkg_recorded, 2);
    std::fs::write(d.join("pa.def"), "\\def\\ac{CC}\\def\\cd{}\n").unwrap();
    let fourth = build(&d, &doc, Speculation::Off, again.clone());
    note("read file changed", &fourth);
    assert_eq!(fourth.stats.pkg_recorded, 1);
    same(
        "read file changed",
        &fourth.output().0,
        &sequential(&d, &doc),
    );
    assert!(writes(&fourth.export_pkgrec(), "\\usepackage{pa}", "cs:cd"));
    // in a session: the file edited, the load re-run unbounded
    let mut s = build(&d, &doc, Speculation::Off, fourth.export_pkgrec());
    assert_eq!(s.stats.pkg_recorded, 2);
    let cfg = "\\def\\ac{CCC}\\def\\ce{}\n";
    s.edit_file("pa.def", Some(cfg.as_bytes()));
    note("edited in session", &s);
    std::fs::write(d.join("pa.def"), cfg).unwrap();
    same("edited in session", &s.output().0, &sequential(&d, &doc));
    assert!(writes(&s.export_pkgrec(), "\\usepackage{pa}", "cs:ce"));
}

/// A load whose key matches but whose behaviour differs (it reads a
/// switch the document defines before it: the key is the load and its
/// files, not what it reads) defines outside its record: the record is
/// replaced by the run's own sets and the output equals a sequential
/// build's, with no undeclared definition; under each speculation mode,
/// every one checked. (This core runs no reader past a load on its
/// record's guess, so nothing is refuted for it: a reader past the load
/// runs ahead optimistically, with or without a record, and is re-asked
/// by what the load defines. The record's only use left is its values,
/// `Options::pkg_predict`.)
#[test]
fn defining_outside_the_record_replaces_it() {
    let d = dir(
        "refuted",
        &[
            ("pa.sty", "\\def\\aa{A}\\if1\\mode \\gdef\\extra{X}\\fi\n"),
            ("pb.sty", "\\def\\bb{B}\n"),
        ],
    );
    let doc = |m: u8| {
        format!(
            "{DEF}\\def\\mode{{{m}}}\n\\usepackage{{pa}}\n\\usepackage{{pb}}\n\\aa\\bb\\ifx\\extra\\undefined\\else\\extra\\fi\n\\bye\n"
        )
    };
    let first = build(&d, &doc(0), Speculation::Off, Vec::new());
    note("first", &first);
    let recs = first.export_pkgrec();
    assert!(writes(&recs, "\\usepackage{pa}", "cs:aa"));
    assert!(!writes(&recs, "\\usepackage{pa}", "cs:extra"));
    let want = sequential(&d, &doc(1));
    let mut failed = Vec::new();
    for spec in [Speculation::Off, Speculation::All] {
        let second = build(&d, &doc(1), spec, recs.clone());
        note("behaviour changed", &second);
        let mut check = |ok: bool, what: String| {
            if !ok {
                failed.push(format!("{spec:?}: {what}"));
            }
        };
        check(
            second.stats.pkg_recorded == 2,
            format!("records given {}", second.stats.pkg_recorded),
        );
        check(
            second.stats.undeclared_definitions == 0,
            "an undeclared definition".to_owned(),
        );
        check(
            writes(&second.export_pkgrec(), "\\usepackage{pa}", "cs:extra"),
            "the record not replaced".to_owned(),
        );
        check(
            common::first_difference(&second.output().0, &want).is_none(),
            "the output differs from a sequential build's".to_owned(),
        );
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// LaTeX: `\documentclass` and two `\usepackage` of toy packages are
/// three load runs (each load's `\@ifnextchar[` peeks at the next
/// load's first token, which is given back: no load takes the next),
/// each recorded; the second build gives all three their records and
/// the output is unchanged.
#[test]
#[ignore = "heavy: the LaTeX format"]
fn latex_loads_are_runs_of_their_own() {
    let d = dir(
        "latex",
        &[
            ("pa.sty", "\\ProvidesPackage{pa}\n\\def\\aa{A}\n"),
            ("pb.sty", "\\ProvidesPackage{pb}\n\\def\\bb{B}\n"),
        ],
    );
    let doc = "\\documentclass{article}\n\\usepackage{pa}\n\\usepackage{pb}\n\\begin{document}\n\\aa\\bb\n\\end{document}\n";
    let prelude = "\\input latex.ini\n";
    let latex = |bytes: Option<Vec<u8>>, recs: Vec<u8>, threads: Option<usize>| Options {
        prelude_jobname: "latex".to_owned(),
        epoch: Some(0),
        prelude_bytes: bytes,
        threads,
        time_limit: None,
        ..opts(&d, Speculation::Off, recs)
    };
    let first = common::build(latex(None, Vec::new(), None), Some(prelude), doc);
    note("latex first", &first);
    let fmt = first.export_prelude();
    assert_eq!(first.stats.pkg_loads, 3);
    assert_eq!(first.stats.pkg_claimed, 0, "a load took the next one");
    let recs = first.export_pkgrec();
    let keys: Vec<String> = phitex_tex::pkgrec_summary(&recs)
        .into_iter()
        .map(|(k, _, _)| k)
        .collect();
    eprintln!("recorded: {keys:?}");
    assert_eq!(keys.len(), 3, "each load recorded");
    let second = common::build(latex(fmt.clone(), recs, None), Some(prelude), doc);
    note("latex second", &second);
    assert_eq!(second.stats.pkg_recorded, 3);
    assert_eq!(second.stats.pkg_claimed, 0);
    let seq = common::build(latex(fmt, Vec::new(), Some(1)), Some(prelude), doc);
    same("latex second", &second.output().0, &seq.output().0);
    same("latex first", &first.output().0, &seq.output().0);
}

fn build_predicting(d: &Path, doc: &str, recs: Vec<u8>) -> Build {
    build_predicting_with(d, doc, recs, Speculation::Off)
}

fn build_predicting_with(d: &Path, doc: &str, recs: Vec<u8>, spec: Speculation) -> Build {
    let o = Options {
        pkg_predict: true,
        ..opts(d, spec, recs)
    };
    common::build(o, Some(&common::plain()), doc)
}

/// With predictions on, a record carries the values its load published;
/// on a later build a load whose key matches is given them, and its run
/// publishes exactly those (the prediction is right); the output equals
/// a sequential build's.
#[test]
fn prediction_is_right_when_nothing_changed() {
    let d = dir(
        "predict-right",
        &[
            (
                "pa.sty",
                "\\def\\aa{A}\\countdef\\pacnt=100 \\global\\pacnt=7\n",
            ),
            ("pb.sty", "\\edef\\bb{\\aa B}\n"),
        ],
    );
    let doc = format!("{DEF}\\usepackage{{pa}}\n\\usepackage{{pb}}\n\\aa\\bb\n\\bye\n");
    let want = sequential(&d, &doc);
    let first = build_predicting(&d, &doc, Vec::new());
    note("first", &first);
    same("first", &first.output().0, &want);
    assert_eq!(first.stats.pkg_predicted, 0);
    let recs = first.export_pkgrec();
    let second = build_predicting(&d, &doc, recs);
    note("second", &second);
    same("second", &second.output().0, &want);
    let p = second
        .pkg_prediction("\\usepackage{pb}\n")
        .expect("pb is predicted");
    eprintln!("prediction of pb: {p:?}");
    assert!(
        p.iter()
            .any(|(f, _, x)| f == "cs:bb" && x.starts_with("[\"macro\"")),
        "the prediction carries \\bb's value"
    );
    let pa = second
        .pkg_prediction("\\usepackage{pa}\n")
        .expect("pa is predicted");
    assert!(pa.iter().any(|(f, g, _)| f == "count:100" && *g), "{pa:?}");
    assert_eq!(second.stats.pkg_predicted, 2);
    assert_eq!(
        second.stats.pkg_predict_right, 2,
        "wrong: {:?}",
        second.stats.pkg_predict_wrong
    );
    // under speculation the engine runs readers on the predictions:
    // confirmed, none refuted, the same output
    let spec = build_predicting_with(&d, &doc, second.export_pkgrec(), Speculation::All);
    note("predicted, speculating", &spec);
    same("predicted, speculating", &spec.output().0, &want);
    eprintln!(
        "predictions confirmed {} refuted {}",
        spec.stats.predictions_confirmed, spec.stats.predictions_refuted
    );
    assert_eq!(spec.stats.predictions_refuted, 0);
}

/// An earlier load changed (its file did: its key no longer matches),
/// and a later load reads what it defines: the later load's key still
/// matches, so it is predicted, and the prediction is wrong exactly in
/// the value that depends on the earlier load; the output equals a
/// sequential build's.
#[test]
fn prediction_is_wrong_when_an_earlier_load_changed() {
    let d = dir(
        "predict-wrong",
        &[
            ("pa.sty", "\\def\\aa{A}\n"),
            ("pb.sty", "\\edef\\bb{\\aa B}\\def\\bc{C}\n"),
        ],
    );
    let doc = format!("{DEF}\\usepackage{{pa}}\n\\usepackage{{pb}}\n\\aa\\bb\\bc\n\\bye\n");
    let first = build_predicting(&d, &doc, Vec::new());
    note("first", &first);
    let recs = first.export_pkgrec();
    std::fs::write(d.join("pa.sty"), "\\def\\aa{Z}\n").unwrap();
    let second = build_predicting(&d, &doc, recs);
    note("earlier load changed", &second);
    same(
        "earlier load changed",
        &second.output().0,
        &sequential(&d, &doc),
    );
    // (pa's key no longer matched: pa was not predicted)
    assert_eq!(second.stats.pkg_predicted, 1, "pb only");
    assert_eq!(second.stats.pkg_predict_right, 0);
    assert_eq!(
        second.stats.pkg_predict_wrong,
        vec!["\\usepackage{pb}: cs:bb".to_owned()],
        "only \\bb, which reads \\aa, is predicted wrong"
    );
    // under speculation: the wrong prediction is refuted by value, the
    // output is the sequential build's
    std::fs::write(d.join("pa.sty"), "\\def\\aa{A}\n").unwrap();
    let first = build_predicting(&d, &doc, Vec::new());
    let recs = first.export_pkgrec();
    std::fs::write(d.join("pa.sty"), "\\def\\aa{Z}\n").unwrap();
    let spec = build_predicting_with(&d, &doc, recs, Speculation::All);
    note("predicted wrong, speculating", &spec);
    same(
        "predicted wrong, speculating",
        &spec.output().0,
        &sequential(&d, &doc),
    );
    eprintln!(
        "predictions confirmed {} refuted {}",
        spec.stats.predictions_confirmed, spec.stats.predictions_refuted
    );
}

/// A load that peeks at the next line (`\futurelet`, as `\@ifnextchar`
/// does) gives that line back to its own node; the line is counted once,
/// so `\inputlineno` after the loads is the line's own number.
#[test]
fn given_back_line_is_counted_once() {
    let d = dir(
        "lineno",
        &[("pa.sty", "\\def\\aa{A}\n"), ("pb.sty", "\\def\\bb{B}\n")],
    );
    let doc = "\\def\\usepackage#1{\\input #1.sty \\futurelet\\next\\relax}\n\\usepackage{pa}\n\\usepackage{pb}\n\\ifnum\\inputlineno=4 \\aa\\bb\\else\\errmessage{line \\the\\inputlineno}\\fi\n\\bye\n";
    for spec in [Speculation::Off, Speculation::All] {
        let b = build(&d, doc, spec, Vec::new());
        note("lineno", &b);
        let errs: Vec<String> = b
            .diagnostics()
            .into_iter()
            .filter(|x| x.message.contains("line "))
            .map(|x| x.message)
            .collect();
        assert!(errs.is_empty(), "{errs:?}");
        same("lineno", &b.output().0, &sequential(&d, doc));
    }
}

/// A text that defines at its base level and then opens a group it
/// leaves open (as `\begin{document}` does before the `\begin` its
/// `\ignorespaces` reads on into): the base-level definition outlives
/// the group, the one inside it does not.
#[test]
fn base_definition_outlives_a_group_left_open() {
    let d = dir("baselocal", &[]);
    let doc = "\\def\\begin#1{\\begingroup\\csname#1\\endcsname}\\def\\end#1{\\csname end#1\\endcsname\\endgroup}\n\\def\\document{\\endgroup\\def\\x{a}\\ignorespaces}\\def\\abs{\\def\\y{b}}\\def\\endabs{}\n\n\\begin{document}\n\\begin{abs}\n\\message{in}\n\\end{abs}\n\n\\def\\t{a}\\ifx\\x\\t \\else\\errmessage{lost x}\\fi\n\\ifx\\y\\undefined \\else\\errmessage{kept y}\\fi\n\\bye\n";
    for spec in [Speculation::Off, Speculation::All] {
        let b = build(&d, doc, spec, Vec::new());
        note("baselocal", &b);
        let errs: Vec<String> = b
            .diagnostics()
            .into_iter()
            .filter(|x| x.message.contains("lost x") || x.message.contains("kept y"))
            .map(|x| x.message)
            .collect();
        assert!(errs.is_empty(), "{errs:?}");
    }
}

/// The records kept one per load ([`Options::pkgrec_source`], as the
/// CLI's cache keeps them): a build asks only the loads it meets, once
/// each, never a record of another load; the records it is given are
/// the whole-set ones' (the same hints, the same output); a build that
/// learns nothing new changes none, and one whose load defines more
/// changes that load's alone.
#[test]
fn records_kept_one_per_load_are_asked_per_load() {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    let d = dir(
        "perload",
        &[("pa.sty", "\\def\\aa{A}\n"), ("pb.sty", "\\def\\bb{B}\n")],
    );
    let doc = format!("{DEF}\\usepackage{{pa}}\n\\usepackage{{pb}}\n\\aa\\bb\n\\bye\n");
    let want = sequential(&d, &doc);
    let first = build(&d, &doc, Speculation::Off, Vec::new());
    let made = first.changed_pkgrecs();
    let keys: Vec<&str> = made.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["\\usepackage{pa}", "\\usepackage{pb}"]);
    // (kept one per load, beside a record no load of this document has)
    let mut kept: HashMap<String, Vec<u8>> = made.into_iter().collect();
    kept.insert(
        "\\usepackage{other}".to_owned(),
        kept["\\usepackage{pa}"].clone(),
    );
    let kept = Arc::new(Mutex::new(kept));
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let source = |kept: &Arc<Mutex<HashMap<String, Vec<u8>>>>| {
        let (kept, asked) = (kept.clone(), asked.clone());
        Arc::new(move |k: &str| {
            asked.lock().unwrap().push(k.to_owned());
            kept.lock().unwrap().get(k).cloned()
        }) as phitex_tex::PkgrecSource
    };
    let o = Options {
        pkgrec_source: Some(source(&kept)),
        ..opts(&d, Speculation::Off, Vec::new())
    };
    let second = common::build(o, Some(&common::plain()), &doc);
    same("second", &second.output().0, &want);
    assert_eq!(second.stats.pkg_recorded, 2, "each load given its record");
    let mut a = asked.lock().unwrap().clone();
    a.sort();
    assert_eq!(
        a,
        ["\\usepackage{pa}", "\\usepackage{pb}"],
        "each load asked once"
    );
    assert!(second.changed_pkgrecs().is_empty(), "nothing new learned");
    assert!(same_writes(&second.export_pkgrec(), &first.export_pkgrec()));
    // (pb now defines more: its record alone changes)
    std::fs::write(d.join("pb.sty"), "\\def\\bb{B}\\def\\bc{C}\n").unwrap();
    asked.lock().unwrap().clear();
    let o = Options {
        pkgrec_source: Some(source(&kept)),
        ..opts(&d, Speculation::Off, Vec::new())
    };
    let third = common::build(o, Some(&common::plain()), &doc);
    same("third", &third.output().0, &sequential(&d, &doc));
    let changed = third.changed_pkgrecs();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].0, "\\usepackage{pb}");
    assert!(writes(&changed[0].1, "\\usepackage{pb}", "cs:bc"));
    // (handed over once: an edit after which one load ran gives that load's
    // record, not those given before)
    let mut edited = first;
    assert!(edited.changed_pkgrecs().is_empty(), "given already");
    std::fs::write(d.join("pc.sty"), "\\def\\cc{C}\n").unwrap();
    edited.edit(&doc.replace("\\usepackage{pb}\n", "\\usepackage{pb}\n\\usepackage{pc}\n"));
    let keys: Vec<String> = edited.changed_pkgrecs().into_iter().map(|x| x.0).collect();
    assert_eq!(keys, ["\\usepackage{pc}"]);
}

/// The loads' runs a host keeps ([`Options::pkgmemo_source`]), by key.
type Kept = std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>>;

/// `doc` built on `threads`, the loads' kept runs given and what it ran
/// kept after it.
fn build_kept(d: &Path, doc: &str, kept: &Kept, threads: usize, spec: Speculation) -> Build {
    let k = kept.clone();
    let o = Options {
        pkgmemo_source: Some(std::sync::Arc::new(move |key: &str| {
            k.lock().unwrap().get(key).cloned()
        })),
        threads: Some(threads),
        ..opts(d, spec, Vec::new())
    };
    let b = common::build(o, Some(&common::plain()), doc);
    // (asked before the lock: the source, asked for the runs kept before,
    // takes it)
    let fresh = b.fresh_pkgmemos();
    kept.lock().unwrap().extend(fresh);
    b
}

/// A load whose run was kept is applied from it, not run, wherever every
/// read of it gives what it gave, and is run where one does not: another
/// load before it that defines what it reads, a file of its own changed,
/// its options written otherwise, another text after it for the token it
/// looked at. The output is always a sequential build's, and a load that
/// ran is applied by the build after.
#[test]
fn a_kept_load_is_applied_only_where_it_stands() {
    let d = dir(
        "kept",
        &[
            ("pa.sty", "\\def\\aa{A}\\newcount\\pacnt \\pacnt=3\n"),
            // (reads what pa defines, counts on, its macro of both)
            (
                "pb.sty",
                "\\newcount\\pbcnt \\pbcnt=\\pacnt \\advance\\pbcnt 4\n\\edef\\bb{\\aa\\number\\pbcnt}\n\\message{pb \\number\\count10}\n",
            ),
        ],
    );
    let def = "\\def\\usepackage{\\futurelet\\next\\up}\\def\\up{\\ifx\\next[\\let\\go\\upo\\else\\let\\go\\upn\\fi\\go}\\def\\upo[#1]{\\def\\opt{#1}\\upn}\\def\\upn#1{\\input #1.sty }\n";
    let doc =
        |a: &str, b: &str| format!("{def}\\usepackage{{{a}}}\n\\usepackage{b}\n\\bb x\n\\bye\n");
    for (threads, spec) in [
        (1, Speculation::Off),
        (1, Speculation::Predicted),
        (8, Speculation::Predicted),
        (8, Speculation::All),
    ] {
        let at = format!("{threads} threads, {spec:?}");
        std::fs::write(
            d.join("pa.sty"),
            "\\def\\aa{A}\\newcount\\pacnt \\pacnt=3\n",
        )
        .unwrap();
        let kept = Kept::default();
        let go = |what: &str, text: &str, applied: u64| {
            let b = build_kept(&d, text, &kept, threads, spec);
            same(
                &format!("{at}: {what}"),
                &b.output().0,
                &sequential(&d, text),
            );
            // (on threads an older run of a load may be kept beside its last,
            // the two having read otherwise: more applied, never fewer)
            let n = b.stats.pkg_applied;
            assert!(
                n == applied || threads > 1 && n > applied && n <= 2,
                "{at}: {what}: {n} loads applied, not {applied}"
            );
        };
        let base = doc("pa", "{pb}");
        go("first", &base, 0);
        go("the same", &base, 2);
        // (the body after the loads: not theirs)
        let body = base.replace("\\bb x", "\\bb y\\aa");
        go("another body", &body, 2);
        // pa defines another \aa, which pb reads
        std::fs::write(
            d.join("pa.sty"),
            "\\def\\aa{Z}\\newcount\\pacnt \\pacnt=3\n",
        )
        .unwrap();
        go("pa changed", &base, 0);
        go("pa changed, again", &base, 2);
        // (and back: of runs that differ in the load's own files the last is
        // kept, so pa runs; pb's before, on that \\aa, still stands)
        std::fs::write(
            d.join("pa.sty"),
            "\\def\\aa{A}\\newcount\\pacnt \\pacnt=3\n",
        )
        .unwrap();
        go("pa as it was", &base, 1);
        // the same key, other text: blanks in an option are the option's
        go("an option", &doc("pa", "[a b]{pb}"), 1);
        go("an option of the same key", &doc("pa", "[ab]{pb}"), 1);
        // the values a load reads, changed by the document before it
        let moved = base.replace("\\usepackage{pb}", "\\pacnt=9\n\\usepackage{pb}");
        go("a value it reads", &moved, 1);
    }
}

/// A kept run is refused only by reads made once the text before its load
/// has run: a piece right before the loads, still at work as they are first
/// tried, defines what each reads (nothing predicts it: it is counted up to),
/// and all are applied in every build, whenever it ends. (Grail's class ran
/// its 2.2 M commands in some builds: the piece above it had committed
/// between the read that refused its record and the question whether any
/// text was still to run.)
#[test]
fn a_kept_load_is_judged_once_the_text_before_it_has_run() {
    let names = ["qa", "qb", "qc", "qd", "qe", "qf"];
    let files: Vec<(String, String)> = names
        .iter()
        .map(|n| {
            let body = format!("\\edef\\{n}{{{n}\\number\\zcnt}}\\global\\advance\\tally 1\n");
            (format!("{n}.sty"), body)
        })
        .collect();
    let refs: Vec<(&str, &str)> = files.iter().map(|(n, b)| (&**n, &**b)).collect();
    let d = dir("keptwaits", &refs);
    let loads: String = names.map(|n| format!("\\usepackage{{{n}}}\n")).concat();
    let uses: String = names.map(|n| format!("\\{n}\\ ")).concat();
    // (the runs past each node's first: a load that ended with nothing
    // where its text had to be waited for took back what it was predicted
    // to define, and ran again. 12 a build then, 6 now, the page loop's)
    let mut again = 0;
    for turns in [1, 40, 400, 100_000] {
        let doc = format!(
            "{DEF}\\newcount\\zcnt \\newcount\\tally\n\\loop \\advance\\zcnt 1 \\ifnum\\zcnt<{turns} \\repeat\n{loads}\n{uses}\\number\\tally\n\n\\bye\n"
        );
        let want = sequential(&d, &doc);
        let kept = Kept::default();
        build_kept(&d, &doc, &kept, 1, Speculation::Predicted);
        for i in 0..40 {
            let b = build_kept(&d, &doc, &kept, 8, Speculation::Predicted);
            same(&format!("{turns} turns, build {i}"), &b.output().0, &want);
            assert_eq!(
                b.stats.pkg_applied,
                names.len() as u64,
                "{turns} turns, build {i}: loads applied"
            );
            again += b.stats.runs - b.stats.nodes_run;
        }
    }
    assert!(again < 160 * 9, "{again} runs again in 160 builds");
}

/// A load that opens a file to write, or whose run is not its own alone,
/// is not kept; the build after runs it.
#[test]
fn a_load_that_writes_is_not_kept() {
    let d = dir(
        "keptwrite",
        &[(
            "pw.sty",
            "\\newwrite\\pw \\immediate\\openout\\pw=pw.out \\immediate\\write\\pw{hello}\\immediate\\closeout\\pw \\def\\ww{W}\n",
        )],
    );
    let doc = format!("{DEF}\\usepackage{{pw}}\n\\ww\n\\bye\n");
    let kept = Kept::default();
    for i in 0..2 {
        let b = build_kept(&d, &doc, &kept, 1, Speculation::Predicted);
        same(&format!("build {i}"), &b.output().0, &sequential(&d, &doc));
        assert_eq!(b.stats.pkg_applied, 0);
        assert!(kept.lock().unwrap().is_empty(), "nothing kept");
        assert!(
            b.files().iter().any(|f| f.0 == "pw.out"),
            "the file is written"
        );
    }
}

/// `\jobname` in a load is one token until its characters are looked at
/// (`crate::defer::job_symbol`): the same text as where it is read as its
/// characters (the same file read by a macro that is no loader), whatever
/// looks at it, in the load and after it.
#[test]
fn the_jobs_name_in_a_load_is_its_characters() {
    let d = dir(
        "jobname",
        &[(
            "pj.sty",
            r#"\edef\ja{\jobname}\edef\jb{<\jobname.\jobname>}\edef\jc{{x}{\jobname}{y}}
\def\three#1#2#3{\def\jd{#2}\def\je{#1#3}}\expandafter\three\jc
\def\first#1#2\end{[#1|#2]}\edef\jf{\expandafter\first\jobname\end}
\edef\jg{\expandafter\first\ja\end}
\lowercase\expandafter{\expandafter\def\expandafter\jh\expandafter{\ja}}
\uppercase\expandafter{\expandafter\def\expandafter\ji\expandafter{\ja}}
\edef\jj{\expandafter\string\jobname}\edef\jk{\expandafter\noexpand\jobname}
\expandafter\let\expandafter\jl\ja
\def\peek{\ifx\next o\def\jm{o}\else\def\jm{not o}\fi}\expandafter\futurelet\expandafter\next\expandafter\peek\ja
\edef\jn{\expandafter\meaning\jobname}
\expandafter\def\csname n\jobname\endcsname{named}
\edef\jo{\expandafter\if\jobname yes\else no\fi}
\edef\jp{\ifcat\jobname yes\else no\fi}
\def\plainjob{My}\edef\jq{\ifx\ja\plainjob same\else other\fi}
\toks0=\expandafter{\ja}\edef\jr{\the\toks0}
\def\til#1o#2\end{(#1)(#2)}\edef\js{\expandafter\til\ja oo\end}
\expandafter\afterassignment\ja\count30=5
\def\ask{\edef\jt{\ifx\nexta"q\fi\ifx\nexta dd\fi\ifx\nexta Nn\fi\ifx\nexta11\fi\ifx"\nexta Q\fi\ifx\nexta\bgroup b\fi\ifx\nexta\nexta s\fi}}
\expandafter\futurelet\expandafter\nexta\expandafter\ask\ja
\let\nextb=\nexta \edef\ju{\meaning\nexta}\edef\jv{\ifx\nexta\nextb s\else o\fi\if\nextb dd\else o\fi\ifcat\nextb1c\else o\fi}
\def\rel#1\relax{\def\jx{#1}}\expandafter\rel\ja\relax
\def\rel#1#2\relax{\def\jy{#1/#2}}\expandafter\rel\ja\relax
\def\rel#1o\relax{\def\jz{#1}}\expandafter\rel\ja oo\relax\relax
\edef\kb{\number\expandafter`\ja}\count30=\expandafter`\jobname
"#,
        )],
    );
    let doc = |load: &str| {
        format!(
            "\\def\\usepackage#1{{\\input #1.sty }}\\def\\readit#1{{\\input #1.sty }}\n\\{load}{{pj}}\n\n\\catcode`\\^=12 \\catcode`\\_=12 \
             \\def\\show#1{{\\par\\tt\\string#1: #1.}}\\show\\ja\\show\\jb\\show\\jd\\show\\je\\show\\jf\\show\\jg\\show\\jh\\show\\ji\\show\\jj\\show\\jk\
             \\show\\jl\\show\\jm\\show\\jn\\show\\jo\\show\\jp\\show\\jq\\show\\jr\\show\\js\n\n\
             \\show\\jt\\show\\ju\\show\\jv\\show\\jx\\show\\jy\\show\\jz\\show\\kb \\number\\count30 \\number\\expandafter`\\ja\\par\\nexta\\nextb\\meaning\\nextb \\ifx\\nextb\\nexta s\\fi \\if\\nexta\\nextb s\\fi\n\n\
             \\lowercase\\expandafter{{\\expandafter\\def\\expandafter\\ka\\expandafter{{\\ja}}}}\\show\\ka\n\n\
             \\expandafter\\til\\jd oo\\end \\csname n\\ja\\endcsname\\ \\meaning\\jc\n\n\\bye\n"
        )
    };
    for job in ["doc", "Notes_o2", "my job"] {
        for spec in [Speculation::Off, Speculation::All] {
            let o = || Options {
                jobname: job.to_owned(),
                ..opts(&d, spec, Vec::new())
            };
            let a = common::build(o(), Some(&common::plain()), &doc("usepackage"));
            let b = common::build(o(), Some(&common::plain()), &doc("readit"));
            assert_eq!(a.stats.pkg_loads, 1);
            assert_eq!(b.stats.pkg_loads, 0);
            assert!(b.output().0.len() > 500);
            same(&format!("{job}, {spec:?}"), &a.output().0, &b.output().0);
        }
    }
}

/// A load that looks at the token after it (`\usepackage` at a date's `[`)
/// keeps a run that serves a document whose next line is `\usepackage[`
/// where it was `\usepackage{`: the same token, by the category codes the run
/// read. Not one where `[` is a letter, and the word another.
#[test]
fn a_kept_load_before_another_words_end_is_applied() {
    let d = dir(
        "wordend",
        &[("pw.sty", "\\def\\nn{N}\n"), ("px.sty", "\\def\\xx{X}\n")],
    );
    let doc = |before: &str, next: &str| {
        format!(
            "\\def\\:{{\\let\\spa= }}\\:  \\def\\:{{\\skipone}}\\expandafter\\def\\: {{\\look}}\
             \\def\\look{{\\futurelet\\next\\chk}}\\def\\chk{{\\ifx\\next\\spa\\expandafter\\skipone\\fi}}\
             \\def\\take[#1]#2{{\\input #2.sty \\def\\opt{{#1}}}}\
             \\def\\usepackage{{\\futurelet\\next\\up}}\\def\\up{{\\ifx\\next[\\expandafter\\take\\else\\expandafter\\upn\\fi}}\
             \\def\\upn#1{{\\input #1.sty \\look}}\\def\\opt{{}}\n\
             \\def\\show#1{{<#1>}}\\expandafter\\def\\csname show[a]\\endcsname#1{{(#1)}}{before}\n\
             \\usepackage{{pw}}\n{next}\n\\hskip 1pt \\nn\\opt\\meaning\\next\n\n\\bye\n"
        )
    };
    let kept = Kept::default();
    let go = |text: &str| {
        let b = build_kept(&d, text, &kept, 1, Speculation::Predicted);
        same(text, &b.output().0, &sequential(&d, text));
        b.stats.pkg_applied
    };
    assert_eq!(go(&doc("", "\\show{b}")), 0);
    assert_eq!(go(&doc("", "\\show {b}")), 1);
    assert_eq!(go(&doc("", "\\show[c]")), 1);
    assert_eq!(
        go(&doc("", "\\shown{b}").replace("\\def\\show#1", "\\def\\shown#1{}\\def\\show#1")),
        0
    );
    // (`[` and `]` letters: the word is `\show[a]`)
    let letters = "\\catcode`\\[=11 \\catcode`\\]=11 ";
    assert_eq!(go(&doc(letters, "\\show[a]{b}")), 0);
    assert_eq!(go(&doc("", "\\show[a]{b}")), 1);
}

/// The clocks the tests of a load's date take: `Options::epoch` and its zone.
const CLOCKS: [(i64, i32); 3] = [
    (1_700_000_000, 0),
    (1_798_461_153, 180),
    (946_684_799, -210),
];

/// `\pdfcreationdate` in a package load is `D:`, a symbol for each digit and
/// its zone (`crate::defer::date_symbols`): the same text as where it is read
/// as its characters (the same file read by a macro that is no loader),
/// whatever looks at it, in the load and after it.
#[test]
fn the_jobs_date_in_a_load_is_its_characters() {
    let d = dir(
        "jobdate",
        &[(
            "pd.sty",
            r"\edef\ja{\pdfcreationdate}\edef\jb{\pdffilemoddate{\jobname.log}}
\def\four#1:#2#3#4#5#6\end{\def\jc{#5#4#3#2}\def\jd{#6}\let\three=#3\def\asked{#4}\def\last{#5}}\expandafter\four\ja\end
\edef\je{\expandafter\string\last}\edef\jf{\expandafter\noexpand\last}\edef\jg{\expandafter\meaning\last}
\edef\jh{\ifx\three0z\else o\fi\expandafter\ifx\last-m\else n\fi\expandafter\ifx\last7s\else o\fi\expandafter\ifx\last\last s\else o\fi}
\def\two#1#2\end{\edef\ji{\ifx#1#1s\fi\ifx#1#2s\else o\fi\ifx#2#1s\else o\fi\ifx-#1m\else n\fi\ifx0#1z\else n\fi\ifx#1\bgroup b\else n\fi}}
\edef\pair{\asked\last}\expandafter\two\pair\end
\lowercase\expandafter{\expandafter\def\expandafter\jj\expandafter{\ja}}
\edef\jk{\expandafter\if\last7y\else n\fi\ifcat\last1y\else n\fi\ifnum\last<5 l\else g\fi}
\count30=1\last \edef\jl{\the\count30}
\def\peek{\edef\jm{\meaning\next}}\expandafter\futurelet\expandafter\next\expandafter\peek\last
\expandafter\def\csname y\last\endcsname{named}\edef\jn{\csname y\last\endcsname}
\def\til#1:#2\end{(#1)(#2)}\edef\jo{\expandafter\til\ja\end}\def\til#1Q{(#1)}\edef\jp{\expandafter\til\last Q}
\def\at#1#2\end{\def\til##1#1##2\end{(##1/##2)}\edef\jq{\til20#1\end}}\at0\end \edef\jr{\expandafter\til\last0\end}
\edef\js{\detokenize\expandafter{\ja}}\toks0=\expandafter{\ja}\edef\jt{\the\toks0}
\expandafter\afterassignment\last\count31=5
\edef\ke{\number\expandafter`\last}\def\bq#1{\number`#1.}\edef\kb{\expandafter\bq\last}
\def\hexd#1{\expandafter\string\ifcase#1 0\or 1\or 2\or 3\or 4\or 5\or 6\or 7\or 8\or 9\or A\or B\or C\or D\or E\or F\fi}
\def\hexc#1{\hexd{\numexpr\dimexpr.0625\dimexpr`#1sp\relax\relax\relax}\hexd{\numexpr`#1-16*\dimexpr.0625\dimexpr`#1sp\relax\relax\relax}}
\def\tohex#1{\ifx\relax#1\else\hexc{#1}\expandafter\tohex\fi}
\edef\kc{\expandafter\tohex\ja\relax}
\expandafter\def\csname z\expandafter\tohex\ja\relax\endcsname{named}\edef\kd{\csname z\kc\endcsname}
",
        )],
    );
    let doc = |load: &str| {
        let shows = |cs: std::ops::RangeInclusive<char>| {
            cs.map(|c| ["\\show\\j", &c.to_string()].concat())
                .collect::<Vec<_>>()
                .concat()
        };
        let (first, rest) = (shows('a'..='j'), shows('k'..='t'));
        format!(
            "\\def\\usepackage#1{{\\input #1.sty }}\\def\\readit#1{{\\input #1.sty }}\n\\{load}{{pd}}\n\n\
             \\def\\show#1{{\\par\\tt\\string#1: #1.}}{first}\n\n{rest}\n\n\
             \\show\\kb\\show\\kc\\show\\kd\\show\\ke\\par\\number\\expandafter`\\last.\\expandafter\\bq\\last\\expandafter\\tohex\\ja\\relax\\csname z\\expandafter\\tohex\\ja\\relax\\endcsname\n\n\\edef\\ka{{\\ja\\last}}\\show\\ka\\ \\ifx\\last\\three s\\else o\\fi\n\n\\meaning\\js \\par\\meaning\\ja\n\n\\bye\n"
        )
    };
    for (epoch, epoch_zone) in CLOCKS {
        for spec in [Speculation::Off, Speculation::All] {
            let o = || Options {
                epoch: Some(epoch),
                epoch_zone,
                ..opts(&d, spec, Vec::new())
            };
            let a = common::build(o(), Some(&common::plain()), &doc("usepackage"));
            let b = common::build(o(), Some(&common::plain()), &doc("readit"));
            assert_eq!(a.stats.pkg_loads, 1);
            assert_eq!(b.stats.pkg_loads, 0);
            assert!(b.output().0.len() > 500);
            same(&format!("{epoch}, {spec:?}"), &a.output().0, &b.output().0);
        }
    }
}

/// A load that puts the date together in another form, as hyperxmp's
/// macros do, keeps a run that serves a build at another time, each build
/// with its own date; not one in another zone, whose sign it looks at, nor
/// is a run kept past the date where it looks at a digit.
#[test]
fn a_kept_load_that_passes_the_date_on_serves_another_time() {
    let form = r"\def\pdfxmp#1:#2#3#4#5#6#7#8#9{#2#3#4#5-#6#7-#8#9\ptime}
\def\ptime#1#2#3#4#5#6{T#1#2:#3#4:#5#6\pzone}
\def\pzone#1{#1\ifx#1-\expandafter\ptz\else\ifx#1+\expandafter\ptz\fi\fi}
\def\ptz#1'#2'{#1:#2}
\def\ident#1#2#3#4#5#6{#1#2#3#4\ifx#5-\expandafter\identm\expandafter#6\fi}
\def\identm#1#2#3#4{/#1#2\ifx#3-\expandafter\identd\expandafter#4\fi}
\def\identd#1#2#3#4{/#1#2\ifx#3T\expandafter\skipto\expandafter#4\fi}
\def\skipto#1\relax{ #1}
\edef\today{\expandafter\pdfxmp\pdfcreationdate}
\edef\again{\expandafter\ident\today\relax}
";
    let digit = format!(
        "{form}\\def\\y#1:#2#3#4#5#6\\end{{\\ifnum#5>4 \\def\\late{{late}}\\else\\def\\late{{early}}\\fi}}\\expandafter\\y\\pdfcreationdate\\end\n"
    );
    let d = dir("dated", &[("pq.sty", form), ("pr.sty", &digit)]);
    let go = |kept: &Kept, sty: &str, show: &str, (epoch, epoch_zone): (i64, i32)| {
        let doc =
            format!("{DEF}\\usepackage{{{sty}}}\n\\hskip 1pt [\\today] [\\again]{show}\n\n\\bye\n");
        let k = kept.clone();
        let o = Options {
            epoch: Some(epoch),
            epoch_zone,
            pkgmemo_source: Some(std::sync::Arc::new(move |key: &str| {
                k.lock().unwrap().get(key).cloned()
            })),
            ..opts(&d, Speculation::Predicted, Vec::new())
        };
        let b = common::build(o, Some(&common::plain()), &doc);
        let fresh = b.fresh_pkgmemos();
        kept.lock().unwrap().extend(fresh);
        // (the same text with the form's macros defined by the document)
        let own = std::fs::read_to_string(d.join(format!("{sty}.sty"))).unwrap();
        let o = Options {
            epoch: Some(epoch),
            epoch_zone,
            threads: Some(1),
            ..opts(&d, Speculation::Off, Vec::new())
        };
        let want = common::build(
            o,
            Some(&common::plain()),
            &doc.replace(&format!("\\usepackage{{{sty}}}\n"), &own),
        );
        same(
            &format!("{sty} at {epoch}"),
            &b.output().0,
            &want.output().0,
        );
        b.stats.pkg_applied
    };
    let kept = Kept::default();
    assert_eq!(go(&kept, "pq", "", (1_798_461_153, 180)), 0);
    assert_eq!(go(&kept, "pq", "", (1_798_547_999, 180)), 1);
    assert_eq!(go(&kept, "pq", "", (946_684_799, 180)), 1);
    assert_eq!(go(&kept, "pq", "", (1_798_461_153, -210)), 0);
    let kept = Kept::default();
    assert_eq!(go(&kept, "pr", "\\late", (1_798_461_153, 180)), 0);
    assert_eq!(go(&kept, "pr", "\\late", (946_684_799, 180)), 0);
}

/// A load's kept run serves a document of another name and text after it,
/// where nothing looked at the name.
#[test]
fn a_kept_load_serves_another_document() {
    let d = dir(
        "another",
        &[(
            "pn.sty",
            "\\let\\was\\jobname \\edef\\stack{{a}{\\was}{b}}\\def\\pop#1#2#3{\\def\\was{#2}}\\expandafter\\pop\\stack \\def\\nn{N}\n",
        )],
    );
    let doc =
        |rest: &str| format!("{DEF}\\usepackage{{pn}}\n\\hskip {rest}\\nn\\ \\was\n\n\\bye\n");
    let kept = Kept::default();
    let go = |job: &str, text: &str| {
        let k = kept.clone();
        let o = Options {
            jobname: job.to_owned(),
            pkgmemo_source: Some(std::sync::Arc::new(move |key: &str| {
                k.lock().unwrap().get(key).cloned()
            })),
            ..opts(&d, Speculation::Predicted, Vec::new())
        };
        let b = common::build(o, Some(&common::plain()), text);
        let fresh = b.fresh_pkgmemos();
        kept.lock().unwrap().extend(fresh);
        let o = Options {
            jobname: job.to_owned(),
            threads: Some(1),
            ..opts(&d, Speculation::Off, Vec::new())
        };
        let want = common::build(o, Some(&common::plain()), text).output().0;
        same(job, &b.output().0, &want);
        b.stats.pkg_applied
    };
    assert_eq!(go("first", &doc("1pt first ")), 0);
    assert_eq!(go("second", &doc("2pt another text ")), 1);
    // (more text above it: its number among the loads is the same, the byte
    // it starts at is not)
    let above = doc("2pt x ").replace(
        "\\usepackage{pn}",
        "\\def\\za{1}\n\\def\\zb{22}\n\n\\usepackage{pn}",
    );
    assert_eq!(go("third", &above), 1);
}

/// A document that begins with a load, its kept run serving one with comments
/// above it.
#[test]
fn a_kept_load_at_the_files_first_byte_serves_a_document_with_a_header() {
    let d = dir("header", &[("ph.sty", "\\def\\hh{H}\n")]);
    let format = format!("{}{DEF}", common::plain());
    let kept = Kept::default();
    let go = |above: &str| {
        let text = format!("{above}\\usepackage{{ph}}\n\nWords \\hh.\n\n\\bye\n");
        let k = kept.clone();
        let o = Options {
            pkgmemo_source: Some(std::sync::Arc::new(move |key: &str| {
                k.lock().unwrap().get(key).cloned()
            })),
            ..opts(&d, Speculation::Predicted, Vec::new())
        };
        let b = common::build(o, Some(&format), &text);
        let fresh = b.fresh_pkgmemos();
        kept.lock().unwrap().extend(fresh);
        let o = opts(&d, Speculation::Off, Vec::new());
        let want = common::build(o, Some(&format), &text).output().0;
        same(above, &b.output().0, &want);
        b.stats.pkg_applied
    };
    assert_eq!(go(""), 0);
    assert_eq!(go("% a header\n%\n"), 1);
    assert_eq!(go(""), 1);
}

/// A load that asks how the job's name begins (`\@ifnextchar"`: hyperxmp, in
/// acmart's class) serves every document whose name answers the same.
#[test]
fn a_kept_load_that_asks_how_the_jobs_name_begins_serves_another_document() {
    let d = dir(
        "asks",
        &[(
            "pq.sty",
            r##"\def\quoted"#1"\relax{\xdef\nm{#1}\def\how{q}}\def\plainly#1\relax{\xdef\nm{#1}\def\how{p}}
\def\setjob#1\relax{\def\pick{\ifx\next"\let\go\quoted\else\let\go\plainly\fi\go}\futurelet\next\pick#1\relax}
\expandafter\setjob\jobname\relax
\edef\when{\pdffilemoddate{\nm.log}}
"##,
        )],
    );
    let doc =
        format!("{DEF}\\usepackage{{pq}}\n\\how: \\nm. (\\when) \\next\\meaning\\next\n\n\\bye\n");
    let kept = Kept::default();
    let go = |job: &str| {
        let k = kept.clone();
        let o = Options {
            jobname: job.to_owned(),
            pkgmemo_source: Some(std::sync::Arc::new(move |key: &str| {
                k.lock().unwrap().get(key).cloned()
            })),
            ..opts(&d, Speculation::Predicted, Vec::new())
        };
        let b = common::build(o, Some(&common::plain()), &doc);
        let o = Options {
            jobname: job.to_owned(),
            threads: Some(1),
            ..opts(&d, Speculation::Off, Vec::new())
        };
        let want = common::build(o, Some(&common::plain()), &doc);
        same(job, &b.output().0, &want.output().0);
        b
    };
    let first = go("paper");
    assert_eq!(first.stats.pkg_applied, 0);
    let fresh = first.fresh_pkgmemos();
    kept.lock().unwrap().extend(fresh);
    for (job, applied) in [
        ("notes", 1),
        ("7th", 1),
        ("my job", 0),
        ("_x", 0),
        ("paper", 1),
    ] {
        assert_eq!(go(job).stats.pkg_applied, applied, "{job}");
    }
}

/// A load that gives an error on its own line in the document names the
/// place: its kept run serves no document where the line is elsewhere.
#[test]
fn a_kept_load_that_names_its_place_stays_there() {
    let d = dir("place", &[("pe.sty", "\\def\\ee{E}\n")]);
    // (the error after the file has ended, on the document's line)
    let def = "\\def\\usepackage#1{\\input #1.sty \\relax\\nosuchcommand}\n";
    let doc = |above: &str| {
        format!("{def}{above}\\usepackage{{pe}}\n\nWords \\ee, enough of them.\n\n\\bye\n")
    };
    let kept = Kept::default();
    let mut places = Vec::new();
    for above in ["\\def\\a{1}\n", "\\def\\a{1}\n\\def\\bcd{2}\n\n"] {
        let b = build_kept(&d, &doc(above), &kept, 1, Speculation::Off);
        let fresh = common::build(
            opts(&d, Speculation::Off, Vec::new()),
            Some(&common::plain()),
            &doc(above),
        );
        same("place", &b.output().0, &fresh.output().0);
        let told = |b: &Build| format!("{:?}", b.diagnostics());
        assert!(told(&fresh).contains("Undefined control sequence"));
        assert_eq!(told(&b), told(&fresh));
        places.push(told(&b));
    }
    assert_ne!(places[0], places[1]);
}
