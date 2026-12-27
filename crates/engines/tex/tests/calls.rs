//! A costly call placed as a child of the run that makes it
//! (`crate::call`), and a file's rest after a cut read a line at a time:
//! every edit's output a clean build's, the work not done again.

use crate::common;

use std::fmt::Write as _;
use std::time::Duration;

use phitex_tex::Options;

/// `\work`: tens of thousands of commands, nothing left of them.
const WORK: &str =
    "\\def\\work{\\count255=0 \\loop\\advance\\count255 by 1 \\ifnum\\count255<9000 \\repeat}\n";

fn opts(dir: &std::path::Path, threads: usize) -> Options {
    Options {
        threads: Some(threads),
        fixpoint: true,
        ..common::options("./d.tex", "d", "", dir)
    }
}

/// `b` edited to each of `texts` in turn, each output a clean build's;
/// the calls whose child's output was taken in each edit.
fn edits(dir: &std::path::Path, threads: usize, first: &str, texts: &[String]) -> Vec<u64> {
    let mut b = common::build(opts(dir, threads), Some(&common::plain()), first);
    // (as a front end sets it: an edit's evaluations from here on)
    b.set_stuck_after(Some(Duration::from_secs(120)));
    texts
        .iter()
        .enumerate()
        .map(|(k, t)| {
            common::rebuild(&mut b, t);
            let clean = common::build(opts(dir, 1), Some(&common::plain()), t);
            if let Some(d) = common::first_difference(&b.output().0, &clean.output().0) {
                panic!("-j{threads}, edit {k} differs from a clean build: {d}");
            }
            assert_eq!(
                b.files(),
                clean.files(),
                "-j{threads}, edit {k}: the files written"
            );
            b.stats.calls_taken
        })
        .collect()
}

fn sentences(n: usize) -> String {
    "One more sentence of this paragraph, long enough to move its lines. ".repeat(n)
}

/// A page's routine that makes a list up a part at a time, each part a
/// costly call that appends to it: the page's text edited, each part's
/// output is taken, and the list is whole. (The text sets the list too,
/// after the page's break as well: the routine begins with its value at the
/// break. Taken into a routine that had set the list, a part's append went
/// on from that value again: the parts before it were lost.)
#[test]
fn a_routines_costly_calls_are_taken_and_what_they_append_is_kept() {
    let doc = |n: usize| {
        format!(
            "{WORK}\\def\\first{{\\work\\xdef\\packet{{\\packet one of \\title, }}}}\n\
             \\def\\second{{\\work\\xdef\\packet{{\\packet two, }}}}\n\
             \\def\\third{{\\work\\xdef\\packet{{\\packet three.}}}}\n\
             \\output={{\\gdef\\packet{{all: }}\\first\\second\\third\n\
             \\shipout\\vbox{{\\hbox{{\\packet}}\\box255 }}\\global\\advance\\count0 by 1 }}\n\
             \\def\\title{{a title}}\\gdef\\packet{{the text's}}\n\
             A paragraph. {}\n\n\\vfill\\eject\n\\gdef\\packet{{after}}Last words.\\bye\n",
            sentences(n)
        )
    };
    let texts: Vec<String> = [9, 17, 25, 9, 3].iter().map(|&n| doc(n)).collect();
    for threads in [1, 4] {
        let dir = common::scratch(&format!("calls-routine-{threads}"));
        let taken = edits(&dir, threads, &doc(3), &texts);
        assert!(
            taken[2..].iter().all(|&t| t >= 3),
            "-j{threads}: the routine's calls taken in each edit: {taken:?}"
        );
    }
}

/// A costly call between paragraphs and one inside a paragraph, their
/// piece run again for a macro it reads after them; one that adds to the
/// page and one that looks at the page's last item, which a child cannot
/// stand for.
#[test]
fn a_pieces_costly_calls_leave_what_reading_them_leaves() {
    let doc = |x: &str, y: &str| {
        format!(
            "{WORK}\\def\\sets{{\\work\\xdef\\kept{{\\kept +\\y}}\\immediate\\write16{{\\y}}}}\n\
             \\def\\adds{{\\work\\hbox{{a line by itself}}}}\n\
             \\def\\looks{{\\work\\xdef\\seen{{\\the\\lastskip, \\the\\prevdepth}}}}\n\
             \\def\\text{{\\work words of the paragraph}}\n\
             \\def\\y{{{y}}}\\def\\x{{{x}}}\\def\\kept{{0}}\n\
             \\begingroup\\sets\\x\\sets\\endgroup\n\n\
             \\begingroup\\vskip 3pt \\looks\\x\\adds\\endgroup\n\n\
             The \\text, \\x, \\text, \\kept, \\seen.\n\n\
             {}\\bye\n",
            sentences(4)
        )
    };
    let texts: Vec<String> = [
        ("two", "a"),
        ("three", "a"),
        ("four", "a"),
        ("four", "b"),
        ("five", "b"),
        ("six", "b"),
    ]
    .iter()
    .map(|&(x, y)| doc(x, y))
    .collect();
    for threads in [1, 4] {
        let dir = common::scratch(&format!("calls-piece-{threads}"));
        let taken = edits(&dir, threads, &doc("one", "a"), &texts);
        assert!(
            taken.iter().sum::<u64>() >= 4,
            "-j{threads}: the pieces' calls taken in each edit: {taken:?}"
        );
    }
}

/// A costly call past the point where a file the job writes is read back:
/// a line written later is read by the next round at that point, on the
/// meanings there, not those the call left. The file is one read back as
/// its text, a line of it doing more than define. (The call's child taken, its
/// definitions' values before it are kept as the run's own would be.)
#[test]
fn a_costly_call_past_a_read_back_point_keeps_the_values_there() {
    let doc = |x: &str, y: &str| {
        format!(
            "{WORK}\\def\\old{{old}}\\def\\mark{{old}}\\def\\got{{nothing}}\\def\\last{{none}}\n\
             \\def\\sets{{\\work\\gdef\\mark{{new}}\\xdef\\last{{\\last +\\y}}}}\n\
             \\def\\y{{{y}}}\\def\\x{{{x}}}\n\
             \\def\\start{{\\openin1=d.aux \\ifeof1 \\closein1 \\else\\closein1 \\input d.aux \\fi\n\
             \\immediate\\openout1=d.aux \\sets\\x}}\n\
             \\begingroup\\start\\endgroup\n\n\
             \\immediate\\write1{{\\string\\ifx\\string\\mark\\string\\old\\string\\gdef\\string\\got{{as at the point \\y}}\
             \\string\\else\\string\\gdef\\string\\got{{as after it \\y}}\\string\\fi}}\n\
             \\immediate\\write1{{\\string\\penalty0 }}\n\
             \\got, \\mark, \\last, \\x.\n\n\\immediate\\closeout1 {}\\bye\n",
            sentences(3)
        )
    };
    let texts: Vec<String> = [
        ("two", "a"),
        ("three", "a"),
        ("four", "b"),
        ("five", "b"),
        ("six", "b"),
    ]
    .iter()
    .map(|&(x, y)| doc(x, y))
    .collect();
    for threads in [1, 4] {
        let dir = common::scratch(&format!("calls-point-{threads}"));
        let taken = edits(&dir, threads, &doc("one", "a"), &texts);
        assert!(
            taken.iter().sum::<u64>() >= 2,
            "-j{threads}: the call taken past the point in each edit: {taken:?}"
        );
    }
}

/// A file the job wrote, read back a paragraph at a time: all of it is
/// read, as if its text stood where it is read, and, an entry near its end
/// changed, the paragraphs before it stand. One that is text alone is cut
/// into its paragraphs' pieces; one that ends itself (`\\endinput`), as a
/// tool's output, is read by one run, cut at its paragraphs' ends, the rest
/// a field of its lines (`Run::cut_files`).
#[test]
fn a_read_back_files_paragraphs_before_a_change_stand() {
    let entry = |i: usize, x: &str| {
        format!(
            "Entry {i}, {}, {}",
            if i == 55 { x } else { "the same" },
            "with words after it to fill a line or two of the page it stands on. ".repeat(3)
        )
    };
    for (name, last) in [
        ("part.tex", ""),
        ("part.tex", "\\endinput"),
        ("d.lst", ""),
        ("d.lst", "\\endinput"),
    ] {
        let doc = |x: &str, inline: bool| {
            let mut s = format!(
                "\\newwrite\\w \\newread\\r \\openin\\r={name} \\ifeof\\r\\def\\go{{}}\\else\\def\\go{{\\input {name} }}\\fi\\closein\\r\n\n"
            );
            if inline {
                for i in 0..60 {
                    let _ = write!(s, "{}\n\n", entry(i, x));
                }
            } else {
                s.push_str("\\go\n");
            }
            let _ = writeln!(s, "\\immediate\\openout\\w={name}");
            for i in 0..60 {
                let _ = writeln!(
                    s,
                    "\\immediate\\write\\w{{{}}}\\immediate\\write\\w{{}}",
                    entry(i, x)
                );
            }
            if !last.is_empty() {
                let _ = writeln!(s, "\\immediate\\write\\w{{\\string{last}}}");
            }
            s.push_str("\\immediate\\closeout\\w\n\nThe text.\\bye\n");
            s
        };
        let dir = common::scratch(&format!("calls-rest-{name}-{}", last.len()));
        let clean = |x: &str, inline: bool| {
            common::build(opts(&dir, 1), Some(&common::plain()), &doc(x, inline))
        };
        let mut b = clean("one", false);
        assert!(
            b.output().0.len() > 10_000,
            "{name} {last}: its entries are read"
        );
        for (k, x) in ["one", "two", "a longer one", "one"]
            .into_iter()
            .enumerate()
        {
            common::rebuild(&mut b, &doc(x, false));
            for inline in [false, true] {
                let c = clean(x, inline);
                if let Some(d) = common::first_difference(&b.output().0, &c.output().0) {
                    panic!(
                        "{name} {last}, edit {k} differs from a clean build (inline: {inline}): {d}"
                    );
                }
            }
            let n = common::runs_of(&b, "resume") + common::runs_of(&b, "exec");
            assert!(
                n < 30,
                "{name} {last}, edit {k}: {n} runs of the text for one entry of sixty: {:?}",
                b.stats.runs_by_op
            );
        }
    }
}

/// Costly calls no child can make: one that ends inside a number, which
/// the text after it goes on with (`\\first1`: 71, not 7), and one that ships
/// a page, in whose stead the costly call inside it is taken.
#[test]
fn a_costly_call_no_child_can_make_is_read_and_the_one_inside_it_taken() {
    let doc = |n: usize| {
        format!(
            "{WORK}\\def\\first{{\\work\\global\\count5=7}}\n\
             \\def\\inner{{\\work\\work\\work\\xdef\\packet{{\\packet an inner part}}}}\n\
             \\def\\ships{{\\inner\\work\\shipout\\vbox{{\\hbox{{\\packet, \\the\\count5}}\\box255 }}}}\n\
             \\output={{\\gdef\\packet{{all: }}\\begingroup\\first1\\endgroup\\ships\
             \\global\\advance\\count0 by 1 }}\n\
             A paragraph. {}\n\n\\vfill\\eject Last words.\\bye\n",
            sentences(n)
        )
    };
    let texts: Vec<String> = [9, 17, 25, 9].iter().map(|&n| doc(n)).collect();
    let dir = common::scratch("calls-end");
    let taken = edits(&dir, 1, &doc(3), &texts);
    assert!(
        taken[2..].iter().all(|&t| t >= 1),
        "the call inside the one that ships taken: {taken:?}"
    );
}

/// A saved graph has its costly calls and their children: loaded, the
/// edits' outputs are clean builds', and a call is taken in the first that
/// runs the routine.
#[test]
fn a_loaded_graphs_costly_calls_are_taken() {
    let doc = |n: usize| {
        format!(
            "{WORK}\\def\\first{{\\work\\work\\xdef\\packet{{\\packet one}}}}\n\
             \\output={{\\gdef\\packet{{all: }}\\first\\shipout\\vbox{{\\hbox{{\\packet}}\\box255 }}\
             \\global\\advance\\count0 by 1 }}\n\
             A paragraph. {}\n\n\\vfill\\eject Last words.\\bye\n",
            sentences(n)
        )
    };
    let dir = common::scratch("calls-loaded");
    let mut b = common::build(opts(&dir, 1), Some(&common::plain()), &doc(3));
    b.set_stuck_after(Some(Duration::from_secs(120)));
    for n in [9, 17] {
        common::rebuild(&mut b, &doc(n));
    }
    assert!(b.stats.calls_taken > 0, "taken before the save");
    let bytes = b.save();
    let (mut l, _) =
        phitex_tex::Build::load(opts(&dir, 1), Some(&common::plain()), &bytes).expect("loaded");
    l.reask_environment();
    for (k, n) in [25, 3, 9].into_iter().enumerate() {
        common::rebuild(&mut l, &doc(n));
        let clean = common::build(opts(&dir, 1), Some(&common::plain()), &doc(n));
        if let Some(d) = common::first_difference(&l.output().0, &clean.output().0) {
            panic!("edit {k} of the loaded graph differs from a clean build: {d}");
        }
        assert!(k > 0 || l.stats.calls_taken > 0, "taken in the first edit");
    }
}
