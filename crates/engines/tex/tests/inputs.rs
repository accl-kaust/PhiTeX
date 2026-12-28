//! A document's `\input` files are sliced into paragraph regions like
//! the document's own text (`docs/TARGET_GRAPH.md`): the output equals
//! TeX's, each paragraph of an input file is about one node, and an
//! edit of one word in an input file reruns only that file's region.

use crate::common;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const PARAGRAPHS: u64 = 6;

fn fx() -> PathBuf {
    common::fixtures().join("inputs")
}

fn build(dir: &Path) -> phitex_tex::Build {
    let src = common::read(&fx().join("inputs.tex"));
    let want = std::fs::read(fx().join("inputs.dvi")).expect("inputs.dvi");
    let opts = common::options("./inputs.tex", "inputs", &common::dvi_comment(&want), dir);
    common::build(opts, Some(&common::plain()), &src)
}

fn stats(what: &str, b: &phitex_tex::Build) {
    let s = &b.stats;
    eprintln!(
        "{what}: {} nodes run, {} runs, {} text nodes, {} live, {} rounds, {} stops, wall {:?}",
        s.nodes_run, s.runs, s.nodes_text_frames, s.live, s.rounds, s.stops, s.wall
    );
}

/// `\input chap1 \input chap2`: TeX's DVI file, one node per paragraph
/// of the input files.
#[test]
fn inputs_sliced() {
    let t = std::time::Instant::now();
    let b = build(&fx());
    stats("cold", &b);
    eprintln!("cold: {:?}", t.elapsed());
    let want = std::fs::read(fx().join("inputs.dvi")).unwrap();
    if let Some(d) = common::first_difference(&b.output().0, &want) {
        panic!("differs from tex: {d}\n{}", b.output().1);
    }
    // the input files' paragraphs, each a node of its own (plus the
    // document's own slices: `\bye`)
    let text = b.stats.nodes_text_frames;
    assert!(
        (PARAGRAPHS..=PARAGRAPHS + 4).contains(&text),
        "{text} text nodes for {PARAGRAPHS} paragraphs"
    );
}

/// One word of chap2 edited: only its region reruns (with the page
/// builder, the page step and the writer), and the output equals a cold
/// build of the edited file.
#[test]
fn input_edit_reruns_one_region() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("inputs-edit");
    let _ = std::fs::create_dir_all(&dir);
    for f in ["chap1.tex", "chap2.tex"] {
        std::fs::copy(fx().join(f), dir.join(f)).unwrap();
    }
    let mut b = build(&dir);
    stats("first", &b);
    let old = common::read(&dir.join("chap2.tex"));
    let new = old.replace("some italic words", "some italic verbs");
    assert_ne!(old, new);
    let t = std::time::Instant::now();
    b.edit_file("chap2.tex", Some(new.as_bytes()));
    stats("edit", &b);
    eprintln!("edit: {:?}", t.elapsed());
    let run = b.stats.nodes_run;
    for (n, op, why) in &b.stats.reruns {
        eprintln!("  rerun {op} {n}: {why} [{}]", b.describe_node(*n));
    }
    std::fs::write(dir.join("chap2.tex"), &new).unwrap();
    let cold = build(&dir);
    if let Some(d) = common::first_difference(&b.output().0, &cold.output().0) {
        panic!("edit differs from cold: {d}");
    }
    // the region, `breaks`, the page step, the writer (and slack for a
    // loop-back node)
    assert!(run <= 6, "{run} nodes rerun for a one-word edit");
}

/// The same text inline (TeX's DVI file is the same): the regression
/// measure of the engine without `\input` (`{\bf ...}` opening a
/// paragraph).
#[test]
fn inline_equivalent() {
    let text = format!(
        "{}{}\\bye\n",
        common::read(&fx().join("chap1.tex")),
        common::read(&fx().join("chap2.tex"))
    );
    let want = std::fs::read(fx().join("inputs.dvi")).unwrap();
    let opts = common::options("./inputs.tex", "inputs", &common::dvi_comment(&want), &fx());
    let b = common::build(opts, Some(&common::plain()), &text);
    if let Some(d) = common::first_difference(&b.output().0, &want) {
        panic!("inline differs from tex: {d}");
    }
}

/// `\endinput` in a file read by a file read by the document (§362):
/// only that file ends; the file that read it and the document go on.
/// (The LaTeX format read `omlenc.def`, the first nested file ending in
/// `\endinput`, and then nothing: a 20-file format in place of 79.)
#[test]
fn endinput_ends_only_the_nested_file() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("endinput-nested");
    let _ = std::fs::create_dir_all(&dir);
    // (the file is read from a macro, LaTeX's `\InputIfFileExists`:
    // its body's rest lies above the reading file's line)
    std::fs::write(
        dir.join("outer.tex"),
        "\\def\\inp#1{\\begingroup\\input #1 \\endgroup}A\\inp{inner}\\relax C\\par\n",
    )
    .unwrap();
    std::fs::write(dir.join("inner.tex"), "B\n\\endinput\nNEVER\n").unwrap();
    let opts = || common::options("./endinput.tex", "endinput", "", &dir);
    let b = common::build(opts(), Some(&common::plain()), "\\input outer D\\bye\n");
    let want = common::build(opts(), Some(&common::plain()), "AB \\relax C\\par D\\bye\n");
    if let Some(d) = common::first_difference(&b.output().0, &want.output().0) {
        panic!("differs from the inline text: {d}\n{}", b.output().1);
    }
    assert!(
        !b.output().1.contains("NEVER"),
        "the text after \\endinput was read:\n{}",
        b.output().1
    );
}

/// The rest of a file read inline (it has `\endinput`, so it is not cut
/// into regions) after a document file it `\input`s: what it puts on
/// the main list is the page's, as TeX has it. (The rest ran as a
/// format's node: the `\special` was lost, and the letter after it
/// ended the build with no DVI file; l3build's `regression-test.tex`,
/// which inputs `regression-test.cfg`, lost the page's first specials.)
#[test]
fn a_file_read_inline_goes_on_after_the_document_file_it_inputs() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("inline-after-input");
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("in1.tex"), "\\relax\n").unwrap();
    std::fs::write(
        dir.join("q.tex"),
        "\\input in1\n\\special{AAA}x\n\\endinput\nNEVER\n",
    )
    .unwrap();
    let opts = || common::options("./inline.tex", "inline", "", &dir);
    let b = common::build(opts(), Some(&common::plain()), "\\input q\nhello\\bye\n");
    let want = common::build(
        opts(),
        Some(&common::plain()),
        "\\relax\n\\special{AAA}x\nhello\\bye\n",
    );
    assert!(
        !b.output().0.is_empty() && b.output().0.windows(3).any(|w| w == b"AAA"),
        "no DVI file, or no special in it:\n{}",
        b.output().1
    );
    if let Some(d) = common::first_difference(&b.output().0, &want.output().0) {
        panic!("differs from the inline text: {d}\n{}", b.output().1);
    }
}

/// A file read by `\input` whose bytes are not UTF-8 (koi8-r, Latin-1:
/// ruhyphen's `catkoi.tex`) is read one byte per character (§31), as the
/// main file is: the catcode assignment to byte 0xC1 sets character 193's.
/// (Each byte past 127 was read as two characters, its UTF-8 encoding's:
/// an undefined control symbol, then typeset text, and a LaTeX format
/// built with the Russian patterns lost the kernel's last lines.)
#[test]
fn input_file_bytes_past_127_are_one_character_each() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("input-8bit");
    let _ = std::fs::create_dir_all(&dir);
    let mut inner: Vec<u8> = b"\\catcode`\\".to_vec();
    inner.extend([0xC1]);
    inner.extend(b"=12 \\lccode`\\");
    inner.extend([0xC1]);
    inner.extend(b"=224 \\message{[\\the\\catcode193][\\the\\lccode193]}\n");
    std::fs::write(dir.join("eightbit.tex"), &inner).unwrap();
    let opts = || common::options("./eightbit-main.tex", "eightbit", "", &dir);
    let b = common::build(opts(), Some(&common::plain()), "\\input eightbit \\bye\n");
    let log = b.output().1;
    assert!(
        log.contains("[12][224]"),
        "the byte was not one character:\n{log}"
    );
    assert!(!log.contains("Undefined control sequence"), "{log}");
}

/// A file of the TeX distribution (under a texmf tree) is read as one
/// load however its text looks: glyphtounicode.tex, a 300000-line table
/// of `\pdfglyphtounicode` calls that acmart's microtype setup inputs,
/// looked like a document's text and was cut into 11000 pieces run side
/// by side (on a paper whose preamble then failed, each ran 60 times on
/// the broken state: 754035 runs, 9.6 GB resident); the document's own
/// `\input` files are still cut.
#[test]
fn a_distribution_file_is_not_cut_into_pieces() {
    for threads in [1, 8] {
        let dir = common::scratch(&format!("inputs-texmf-{threads}"));
        std::fs::create_dir_all(dir.join("texmf/tex/generic")).unwrap();
        let mut table = String::new();
        for i in 0..300 {
            let _ = write!(
                table,
                "Line {i} of the table, long enough to look like a paragraph of text when set in the plain format's ten point roman over a text width of six and a half inches.\n\n"
            );
        }
        std::fs::write(dir.join("texmf/tex/generic/table.tex"), &table).unwrap();
        std::fs::write(dir.join("body.tex"), &table).unwrap();
        let src = "\\input texmf/tex/generic/table\n\n\\input body\n\nThe last paragraph of the document, after both files.\n\n\\bye\n";
        let opts = phitex_tex::Options {
            threads: Some(threads),
            ..common::options("./d.tex", "d", "", &dir)
        };
        let b = common::build(opts, Some(&common::plain()), src);
        assert!(!b.fatal(), "-j{threads}: {:?}", b.stats.runs_by_op);
        let exec = b.nodes_by_op("exec");
        // (body.tex's 300 paragraphs are pieces; the distribution file's
        // are one load from the piece that inputs it)
        assert!(
            (300..400).contains(&exec),
            "-j{threads}: the document's own file in pieces, the distribution's as one load: {exec} exec nodes, {:?}",
            b.stats.runs_by_op
        );
    }
}

/// An `\input` file edited where two characters differ only in their
/// last UTF-8 byte (its bytes read as Latin-1 characters: `\xe9` and
/// `\xe8`, é and è, both 0xC3 first): the file cut again from the
/// character that differs, and the edited output a cold build's. Before,
/// the cut was asked to begin inside é and the engine stopped ("byte
/// index ... is not a char boundary"), the output left as it was: a
/// figure replaced by a JPG of its size, cut as a document's text, kept
/// its old picture in `phitex watch` (the browser test's `figjpg.jpg`).
#[test]
fn input_edit_inside_a_character() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("inputs-latin1");
    let _ = std::fs::create_dir_all(&dir);
    let (before, after) = (
        b"\\message{[\\number`\xe9]}Caf\xe9 one.\n\nTwo.\n",
        b"\\message{[\\number`\xe8]}Caf\xe8 one.\n\nTwo.\n",
    );
    std::fs::write(dir.join("lat.tex"), before).unwrap();
    let doc = "\\input lat\n\\bye\n";
    let build = || {
        common::build(
            common::options("./doc.tex", "doc", "", &dir),
            Some(&common::plain()),
            doc,
        )
    };
    let mut b = build();
    assert!(b.output().1.contains("[233]"), "{}", b.output().1);
    b.edit_file("lat.tex", Some(after));
    std::fs::write(dir.join("lat.tex"), after).unwrap();
    let cold = build();
    let (edited, log) = b.output();
    assert!(log.contains("[232]"), "the edit read: {log}");
    if let Some(d) = common::first_difference(&edited, &cold.output().0) {
        panic!("edit differs from cold: {d}");
    }
}

/// `\pdffilemoddate` of a file is a read the run records (the
/// environment's `fdate:<path>`): the file touched, its bytes the same,
/// and staged again, the date the log shows is its new one. Read from the
/// disk by the run, it was no read of the build's: a watch, or a graph
/// loaded in a later process (docs/spec-persisted-graph.md §3.3), kept
/// the old date where a clean build shows the new.
#[test]
fn a_touched_files_date_is_read_again() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("inputs-fdate");
    let _ = std::fs::create_dir_all(&dir);
    let f = dir.join("dated.tex");
    std::fs::write(&f, "\\relax\n").unwrap();
    let at = |secs: u64| {
        std::fs::File::options()
            .write(true)
            .open(&f)
            .and_then(|h| {
                h.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            })
            .expect("the file's time set");
    };
    // (2001-09-09 and 2004-01-10, UTC)
    at(1_000_000_000);
    let src = "\\immediate\\write16{[\\pdffilemoddate{dated.tex}]}\\input dated \\bye\n";
    // (the file at its whole path: the test finder's `./dated.tex` is
    // the folder's, and this process's working folder is another)
    let opts = {
        let inner = common::finder(&dir);
        let whole = f.display().to_string();
        let finder: phitex_tex::Finder = std::sync::Arc::new(move |key: &str| {
            if key == "dated.tex" || key == "dated" {
                return Some((whole.clone(), std::fs::read(&whole).ok()?));
            }
            inner(key)
        });
        phitex_tex::Options {
            finder,
            ..common::options("./dated-doc.tex", "dated-doc", "", &dir)
        }
    };
    let mut b = common::build(opts, Some(&common::plain()), src);
    let log = b.output().1;
    assert!(log.contains("[D:20010909"), "{log}");
    at(1_073_700_000);
    b.edit_file("dated.tex", None);
    let log = b.output().1;
    assert!(log.contains("[D:20040110"), "the date read again: {log}");
}

/// `\pdfcreationdate` and the date of the job's own files are the job's
/// clock, in its zone (`makepdftime`, texmfmp.c), as the PDF's
/// `/CreationDate`; a file's own date is in its zone at that date.
/// (`1970-01-01` where the process had no `SOURCE_DATE_EPOCH`, issue #91,
/// and `Z` after a local time.)
#[test]
fn the_jobs_date_is_its_clock_in_its_zone() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("inputs-jobdate");
    let _ = std::fs::create_dir_all(&dir);
    let f = dir.join("aged.tex");
    std::fs::write(&f, "\\relax\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&f)
        .and_then(|h| {
            h.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_782_907_200))
        })
        .expect("the file's time set");
    let whole = f.display().to_string();
    let src = "\\pdfoutput=1 \\immediate\\openout3=mine.txt \
               \\immediate\\write16{[\\pdfcreationdate]}\
               \\immediate\\write16{[\\pdffilemoddate{\\jobname.log}]}\
               \\immediate\\write16{[\\pdffilemoddate{mine.txt}]}\
               \\immediate\\write16{[\\pdffilemoddate{aged.tex}]}\
               \\shipout\\hbox{}\\end\n";
    let go = |epoch_zone: i32, file_zone: Option<phitex_tex::FileZone>| {
        let (inner, whole) = (common::finder(&dir), whole.clone());
        let finder: phitex_tex::Finder = std::sync::Arc::new(move |key: &str| {
            if key == "aged.tex" {
                return Some((whole.clone(), std::fs::read(&whole).ok()?));
            }
            inner(key)
        });
        let o = phitex_tex::Options {
            finder,
            epoch: Some(1_798_461_153),
            epoch_zone,
            file_zone,
            ..common::options("./clock.tex", "clock", "", &dir)
        };
        common::build(o, Some(&common::plain()), src).output()
    };
    // (Paris: an hour east in winter, two on 2026-07-01, the file's day)
    let paris = |t: i64| if t < 1_792_000_000 { 120 } else { 60 };
    for (zone, file, now, aged) in [
        (0, None, "D:20261228123233Z", "D:20260701120000Z"),
        (
            60,
            Some(std::sync::Arc::new(paris) as phitex_tex::FileZone),
            "D:20261228123233+01'00'",
            "D:20260701140000+02'00'",
        ),
        (-210, None, "D:20261228123233-03'30'", "D:20260701120000Z"),
    ] {
        let (pdf, log) = go(zone, file);
        let said: Vec<&str> = log.lines().filter(|l| l.starts_with("[D:")).collect();
        let want = [now, now, now, aged].map(|d| format!("[{d}]"));
        assert_eq!(said, want, "{log}");
        let info = format!("/CreationDate ({now})");
        assert!(
            pdf.windows(info.len()).any(|w| w == info.as_bytes()),
            "no {info} in the PDF"
        );
    }
}
