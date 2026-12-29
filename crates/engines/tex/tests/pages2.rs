//! The page glue rewritten (crates/engines/tex/src/pages: one page-builder
//! node with checkpoints, one finisher per page keyed by its page): the
//! structure these tests assert is the design (docs/spec-layers.md §2,
//! §4–§5), and the bytes are the oracles'. They are the spec of the
//! rewrite beside `pages/SPEC.md`; the old suites (`pages`, `page_steps`,
//! `plain`, `edits`, `pdftex`, `latex`) are its gate.

use crate::common;

use std::fmt::Write as _;

use phitex_tex::Options;

/// The runs of an operation in a build.
fn runs_of(b: &phitex_tex::Build, op: &str) -> u64 {
    b.stats
        .runs_by_op
        .iter()
        .find(|(o, _)| *o == op)
        .map_or(0, |(_, n)| *n)
}

/// The live nodes of an operation.
fn nodes_of(b: &phitex_tex::Build, op: &str) -> usize {
    b.nodes_by_op(op)
}

/// A plain document of `n` paragraphs over several pages (bench/para400's
/// shape, smaller).
fn paragraphs(n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        let _ = write!(
            s,
            "Paragraph {i} of the document, long enough to make a few lines when set in the plain format's ten point roman over a text width of six and a half inches, so that pages fill.\n\n"
        );
    }
    s.push_str("\\bye\n");
    s
}

/// The page loop's nodes since cf684671c (a node per stretch of pages,
/// `pages::fold_order_runs`): the main node, a rest per routine fire (one
/// per page here), and the last rest, which finds no start and stays
/// parked; and exactly one finisher per page shipped, at one and eight
/// threads: no loop node and no finisher made anew for a page that did
/// not move.
#[test]
fn one_loop_node_and_one_finisher_per_page() {
    let dir = common::scratch("pages2-one");
    let src = paragraphs(120);
    for threads in [1, 8] {
        let opts = Options {
            threads: Some(threads),
            ..common::options("./p.tex", "p", "", &dir)
        };
        let b = common::build(opts, Some(&common::plain()), &src);
        let pages = b.pages().len();
        assert!(pages >= 3, "a document of several pages: {pages}");
        assert_eq!(
            nodes_of(&b, "pages"),
            pages + 2,
            "-j{threads}: a loop node per page fire, the main node and the last rest: {:?}",
            b.stats.placed_by_op
        );
        assert_eq!(
            b.stats.placements_of("pages"),
            pages + 2,
            "-j{threads}: every loop node placed once, none made anew: {:?}",
            b.stats.placed_by_op
        );
        assert_eq!(
            nodes_of(&b, "finish"),
            pages,
            "-j{threads}: one finisher per page shipped"
        );
        assert_eq!(
            b.stats.placements_of("finish"),
            pages,
            "-j{threads}: every finisher placed once, none made anew: {:?}",
            b.stats.runs_by_op
        );
        assert!(
            runs_of(&b, "finish") <= 2 * pages as u64,
            "-j{threads}: a finisher runs on its prediction and at most once more: {:?}",
            b.stats.runs_by_op
        );
    }
}

/// The loop meets holes (pieces not yet committed at eight threads) and
/// parks: every run of a loop node after its first goes on from where it
/// parked (`Stats::resumptions`), none starts its stretch of pages again,
/// and no loop node is made anew (the main node, a rest per page and the
/// last rest, `pages::fold_order_runs`); and it never folds a
/// contributor twice (the engine's `park` test shape, on the document).
#[test]
fn the_loop_parks_at_holes_and_resumes() {
    let dir = common::scratch("pages2-park");
    let src = paragraphs(120);
    let opts = Options {
        threads: Some(8),
        ..common::options("./p.tex", "p", "", &dir)
    };
    let b = common::build(opts, Some(&common::plain()), &src);
    let pages = b.pages().len() as u64;
    let loop_runs = runs_of(&b, "pages");
    let nodes = b.stats.placements_of("pages") as u64;
    eprintln!(
        "loop runs {loop_runs}, resumptions {}, loop nodes {nodes}, pages {pages}: {:?}",
        b.stats.resumptions, b.stats.runs_by_op
    );
    assert_eq!(
        nodes,
        pages + 2,
        "loop nodes for {pages} pages: none made anew ({:?})",
        b.stats.placed_by_op
    );
    assert_eq!(
        loop_runs - b.stats.resumptions,
        nodes,
        "the loop ran {loop_runs} times, {} of them resumptions, in {nodes} nodes: it parks and resumes, it does not restart ({:?})",
        b.stats.resumptions,
        b.stats.runs_by_op
    );
    assert_eq!(
        b.stats.units_folded("pages"),
        b.units_contributed("vprof"),
        "every profile unit folded exactly once over all runs of the loop"
    );
}

/// A one-word edit that moves no page break: the edited piece and the
/// writers. Its page's finisher reads the piece's lines sealed, by their
/// shape (`pages/seal.rs`): a word that keeps its line's dimensions
/// changes the page writer's input, not the finisher's, so no finisher
/// runs and none is made anew; the loop runs at most once, from the
/// checkpoint before the piece (the user's bar: a one-letter edit is
/// four runs).
#[test]
fn a_word_edit_reruns_the_piece_its_finisher_and_the_writers() {
    let dir = common::scratch("pages2-word");
    let src = paragraphs(120);
    let opts = Options {
        threads: Some(8),
        ..common::options("./p.tex", "p", "", &dir)
    };
    let mut b = common::build(opts, Some(&common::plain()), &src);
    let before = b.pages().clone();
    let edited = src.replacen("Paragraph 60 of", "Paragraph 60 OF", 1);
    let r = common::rebuild(&mut b, &edited);
    assert_eq!(
        runs_of_report(&r, "exec") + runs_of_report(&r, "resume"),
        1,
        "one piece: {r:?}"
    );
    assert_eq!(
        runs_of_report(&r, "finish"),
        0,
        "no finisher: the edited piece's lines are sealed on its page: {r:?}"
    );
    assert!(
        runs_of_report(&r, "pages") <= 1,
        "the loop at most once, from its checkpoint (none where the edited paragraph's profile is unchanged: exact reads wake nobody): {r:?}"
    );
    assert_eq!(
        r.placements_made("finish"),
        0,
        "no finisher made anew: {r:?}"
    );
    assert!(r.runs <= 5, "piece, finisher, loop, link, end: {r:?}");
    let after = b.pages();
    assert_eq!(before.len(), after.len());
    assert!(
        before
            .iter()
            .zip(after.iter())
            .enumerate()
            .all(|(i, (x, y))| x == y || i == page_of_paragraph(&b, 60)),
        "only the edited page's bytes moved"
    );
}

/// A paragraph inserted at the front moves every page break: every page
/// from the first is fired again, but a finisher whose page content is
/// unchanged in value is not re-asked (the loop's early stop never
/// triggers here, so this measures the fire-again cost alone): the
/// finishers run at most once each, each loop node (the main node and
/// its rests, `pages::fold_order_runs`) once from its start, its other
/// runs going on from where it parked, at most the new page's rest made
/// anew, and no page's key below the inserted piece changes (keys are
/// `(piece, nth)`).
#[test]
fn a_paragraph_insert_refires_the_pages_after_it_once() {
    let dir = common::scratch("pages2-insert");
    let src = paragraphs(120);
    let opts = Options {
        threads: Some(8),
        ..common::options("./p.tex", "p", "", &dir)
    };
    let mut b = common::build(opts, Some(&common::plain()), &src);
    let pages = b.pages().len() as u64;
    let edited = src.replacen("Paragraph 1 of", "An inserted paragraph that shifts every page break below it by a few lines.\n\nParagraph 1 of", 1);
    let r = common::rebuild(&mut b, &edited);
    // (the build's stats are the edit's)
    let fresh = runs_of_report(&r, "pages").saturating_sub(b.stats.resumptions);
    eprintln!(
        "edit: loop runs {}, resumptions {}, loop nodes {}: {r:?}",
        runs_of_report(&r, "pages"),
        b.stats.resumptions,
        nodes_of(&b, "pages")
    );
    assert!(
        fresh <= nodes_of(&b, "pages") as u64,
        "each loop node once from its start: {fresh} of {} nodes: {r:?}",
        nodes_of(&b, "pages")
    );
    assert!(
        r.placements_made("pages") <= 1,
        "at most the new page's rest made anew: {r:?}"
    );
    assert!(
        runs_of_report(&r, "finish") <= pages + 1,
        "each finisher at most once: {r:?}"
    );
    assert!(
        r.placements_made("finish") <= 1,
        "at most the one new page's finisher made anew; the others are kept by key: {r:?}"
    );
}

/// `\pagegoal` and `\pagetotal` read in the text answer as TeX's (the
/// dvi/pagegoal and dvi/pagequant oracles), and a piece that reads them
/// is re-asked only when the page it is on moves, not when any page
/// does.
#[test]
fn page_dimensions_read_in_text_are_exact_and_fine() {
    for name in ["pagegoal", "pagequant"] {
        let dir = common::fixtures().join("dvi");
        let src = common::read(&dir.join(format!("{name}.tex")));
        let want = std::fs::read(dir.join(format!("{name}.dvi"))).expect("the oracle");
        let opts = common::options(
            &format!("./{name}.tex"),
            name,
            &common::dvi_comment(&want),
            &dir,
        );
        let b = common::build(opts, None, &src);
        let (dvi, log) = b.output();
        assert_eq!(
            dvi,
            want,
            "{name}: DVI differs; log tail:\n{}",
            common::log_excerpt(&log)
        );
        assert!(
            b.stats.refuted_by("pages:start") <= b.pages().len(),
            "{name}: a reader of the page is re-asked at most once per page: {:?}",
            b.stats.refuted_by_field
        );
    }
}

/// The page oracles the old glue carried, run as a gate: every page
/// fixture under oracle/fixtures/dvi and the pdf documents the spec
/// names; byte-identical.
#[test]
fn page_fixtures_are_byte_identical() {
    for name in [
        "pagegoal",
        "pagequant",
        "inserts",
        "outinserts",
        "vsplit",
        "outmarks",
        "outpen",
        "outroutine",
        "outsame",
        "endmid",
        "ship",
        "writes",
        "vsizeout",
        "errors100",
    ] {
        let dir = common::fixtures().join("dvi");
        let tex = dir.join(format!("{name}.tex"));
        if !tex.is_file() {
            continue;
        }
        let src = common::read(&tex);
        let want = std::fs::read(dir.join(format!("{name}.dvi"))).expect("the oracle");
        let opts = common::options(
            &format!("./{name}.tex"),
            name,
            &common::dvi_comment(&want),
            &dir,
        );
        let b = common::build(opts, None, &src);
        let (dvi, log) = b.output();
        assert_eq!(
            dvi,
            want,
            "{name}: DVI differs; log tail:\n{}",
            common::log_excerpt(&log)
        );
    }
}

/// A register the output routine sets, read in a run after a break point of
/// its own, on a page with an insertion whose class's `\count` the routine
/// sets too: whether a page fired at the break point is asked of the page
/// so far, and the class's register read for that fold asks nothing of the
/// kind again (it had no end: aastex's sample, a sentence added, the watch
/// gone by a stack overflow in 7 sessions of 10). In an edit: what the
/// routine sets is known from the build before (`crate::defer`). As the
/// same text built clean, and as it cut there, at one and four threads.
#[test]
fn an_insertion_folded_for_a_page_registers_read_asks_for_no_page() {
    let src = |open: &str, close: &str, word: &str| {
        let mut s = String::from(
            "\\output={\\shipout\\vbox{\\box255 \\ifvoid\\footins\\else\\unvbox\\footins\\fi}\\global\\advance\\count0 1 \\global\\count\\footins=1000 }\n",
        );
        for i in 0..40 {
            let _ = write!(
                s,
                "{open}Paragraph {i}, with a note\\insert\\footins{{\\hbox{{Note {i}.}}}} of its own, long enough to make a second \
                 {word} when it is set in ten point roman.\\par\\penalty0 On page \\the\\count0, {i}, at \\the\\count\\footins.\\par{close}\n\n"
            );
        }
        s.push_str("\\bye\n");
        s
    };
    let mut want = None;
    for threads in [1, 4] {
        for (open, close) in [("", ""), ("\\ifnum1=1 ", "\\fi")] {
            let dir = common::scratch(&format!("pages2-insfold-{threads}-{}", open.len()));
            let opts = Options {
                threads: Some(threads),
                ..common::options("./p.tex", "p", "", &dir)
            };
            let mut b = common::build(
                opts.clone(),
                Some(&common::plain()),
                &src(open, close, "line"),
            );
            common::rebuild(&mut b, &src(open, close, "line of it"));
            let dvi = b.output().0;
            let clean = common::build(
                opts,
                Some(&common::plain()),
                &src(open, close, "line of it"),
            );
            assert_eq!(
                dvi,
                clean.output().0,
                "-j{threads} {open:?}: the clean build's"
            );
            assert_eq!(
                &dvi,
                want.get_or_insert(dvi.clone()),
                "-j{threads} {open:?}"
            );
        }
    }
}

fn runs_of_report(r: &phitex_tex::Report, op: &str) -> u64 {
    r.runs_by_op
        .iter()
        .find(|(o, _)| *o == op)
        .map_or(0, |(_, n)| *n)
}

fn page_of_paragraph(b: &phitex_tex::Build, i: usize) -> usize {
    b.page_of_text(&format!("Paragraph {i} "))
}

/// A stretch of pages one command makes inside a group of the text's own
/// (the shape of `\printindex`'s index in `multicols`) that reads
/// `\pagetotal` at its end, after pages fired at its candidates: the run
/// ends at the last of them, its rest one resume after that page's
/// finisher, not one rest per page each running on to the read
/// (circuitikz's index: 16 rests, 307 ms down to 69 ms one after
/// another). The value read and the pages are those of the same text
/// outside the group, which is cut at every candidate; at one and eight
/// threads.
#[test]
fn a_page_read_after_pages_fired_in_a_group_ends_the_run_at_the_last() {
    let dir = common::scratch("pages2-group-read");
    // (lines as boxes on the main vertical list: a candidate after each,
    // no paragraph to end at)
    let body = (0..400).fold(String::new(), |mut s, i| {
        let _ = writeln!(s, "\\hbox{{Line {i} of the stretch, a box of its own.}}");
        s
    });
    let doc = |group: bool| {
        let (open, close) = if group {
            ("\\begingroup ", "\\endgroup ")
        } else {
            ("", "")
        };
        format!(
            "\\long\\def\\stuff{{{open}{body}\\message{{PT=\\the\\pagetotal}}{close}}}\n\\stuff\n\\bye\n"
        )
    };
    let read = |log: &str| {
        log.split("PT=")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .map(str::to_owned)
    };
    for threads in [1, 8] {
        let opts = |name: &str| Options {
            threads: Some(threads),
            ..common::options(&format!("./{name}.tex"), name, "", &dir)
        };
        let flat = common::build(opts("flat"), Some(&common::plain()), &doc(false));
        let grouped = common::build(opts("grouped"), Some(&common::plain()), &doc(true));
        let pages = grouped.pages().len() as u64;
        assert!(pages >= 4, "-j{threads}: several pages: {pages}");
        let ((fd, fl), (gd, gl)) = (flat.output(), grouped.output());
        assert_eq!(gd, fd, "-j{threads}: the pages are the ungrouped text's");
        assert!(
            read(&fl).is_some(),
            "-j{threads}: the read is logged: {}",
            common::log_excerpt(&fl)
        );
        assert_eq!(
            read(&gl),
            read(&fl),
            "-j{threads}: \\pagetotal as the ungrouped text reads it"
        );
        // (the rests the group left: one per page fired in it, and the
        // closing ones, where each ran on to the read and was cut at its
        // first page: 10 for 8 pages; 4 now)
        let rests = nodes_of(&grouped, "resume");
        assert!(
            rests as u64 * 2 <= pages,
            "-j{threads}: one rest of the group, not one per page ({pages}): {:?}",
            grouped.stats.placed_by_op
        );
    }
}

/// `\end` comes round again after a routine that gives back what it
/// did not ship (§1054): each round contributes its box, `\vfill` and
/// penalty under the one source, and the page that fires at the second
/// round's penalty holds the first round's, which the fire before made
/// 10000 (§1013), as it holds the fresh one. The finisher's page part
/// fires where the page builder over the profiles fired it, at the fresh
/// penalty: no engine diagnostic (an observe build stops on it), at one
/// thread and eight; the same pages at both.
#[test]
fn end_comes_round_again_its_earlier_penalty_10000() {
    let dir = common::scratch("pages2-end-again");
    let mut src = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \\parindent=0pt \\baselineskip=12pt \\topskip=10pt \\maxdepth=2pt \\output={\\setbox0\\vsplit255 to 50pt \\shipout\\box0 \\unvbox255 }".to_owned();
    for i in 0..40 {
        let _ = write!(src, "\\vrule width {}pt height 5pt depth 1pt\\par ", 10 + i);
    }
    src.push_str("\\end\n");
    let mut pages = Vec::new();
    for threads in [1, 8] {
        let opts = Options {
            threads: Some(threads),
            ..common::options("./e.tex", "e", "", &dir)
        };
        let b = common::build(opts, None, &src);
        let ds: Vec<_> = b
            .diagnostics()
            .iter()
            .filter(|d| d.severity == phitex_tex::Severity::Diagnostic)
            .map(|d| d.message.clone())
            .collect();
        assert!(ds.is_empty(), "-j{threads}: {ds:#?}");
        pages.push(b.pages().len());
    }
    assert!(pages[0] > 4, "pages {pages:?}");
    assert_eq!(pages[0], pages[1], "the same pages at one thread and eight");
}

/// Pieces cut where a picture closes inside a group of their own that hides a macro of the group
/// around, which a piece before them opened: LaTeX's `\begin` notes its
/// line there (`\@currenvline`), and lines inserted above change it. The
/// inner groups' closes put it back and nothing looks at it, so neither a
/// piece nor its rest runs. The text after the outer note is typeset last,
/// which reads it: as a clean build has it, at one and four threads; and a
/// page's routine that sets the macro between a cut and its rest is seen.
#[test]
fn an_outer_groups_value_a_cut_passes_on_is_no_read() {
    let src = |above: &str, routine: &str| {
        let mut s = format!(
            "\\vsize=50pt \\catcode`\\@=11 \\def\\@cel{{none}}\\output={{\\shipout\\box255\\global\\advance\\count0 1 {routine}}}\n\
             \\def\\Inner{{\\begingroup\\def\\@cel{{inner}}}}\n\
             \\def\\Work{{\\count200=0 \\loop\\ifnum\\count200<12000 \\advance\\count200 1 \\repeat}}\\def\\Pic{{\\setbox1\\hbox{{\\Work A picture}}\\relax\\leavevmode\\box1 }}\n{above}First.\n\n\
             \\begingroup\\edef\\@cel{{ on input line \\the\\inputlineno}}\n\n"
        );
        for i in 0..20 {
            let _ = write!(
                s,
                "\\Inner\\Pic, number {i}, and text after it.\n\nThe second one, {i}.\n\nThe third.\n\nThe last.\\endgroup\n\n"
            );
        }
        s.push_str("The last, begun\\@cel.\\endgroup\n\n\\bye\n");
        s
    };
    let more = "% a line\n% and another\n";
    for threads in [1, 4] {
        for routine in ["", "\\gdef\\@cel{routine}"] {
            let dir = common::scratch(&format!("pages2-envline-{threads}-{}", routine.len()));
            let opts = Options {
                threads: Some(threads),
                ..common::options("./p.tex", "p", "", &dir)
            };
            let mut b = common::build(opts.clone(), Some(&common::plain()), &src("", routine));
            let r = common::rebuild(&mut b, &src(more, routine));
            let clean = common::build(opts, Some(&common::plain()), &src(more, routine));
            assert_eq!(b.output().0, clean.output().0, "-j{threads} {routine:?}");
            if routine.is_empty() {
                let runs = runs_of_report(&r, "exec") + runs_of_report(&r, "resume");
                assert!(runs <= 6, "-j{threads}: {runs} pieces ran: {r:?}");
            }
        }
    }
}

/// What a group hides across a cut, its definition the same and its value
/// moved: a counter each piece steps, published as a relation (one node's
/// definition, whose value follows the counter's start), and a macro made
/// an alias of another by `\let`. The rest does not run for them, and what
/// it reads after the group's close is what they are now: as a clean build
/// has it, the start and the macro edited, at one and four threads.
#[test]
fn what_a_cut_group_hides_is_read_as_it_is_after_the_close() {
    let src = |start: i32, word: &str| {
        let mut s = format!(
            "\\count201={start} \\def\\Word{{{word}}}\\let\\Same=\\Word\n\
             \\def\\Work{{\\count200=0 \\loop\\ifnum\\count200<12000 \\advance\\count200 1 \\repeat}}\
             \\def\\Pic{{\\setbox1\\hbox{{\\Work A picture}}\\relax\\leavevmode\\box1 }}\nFirst.\n\n"
        );
        for i in 0..12 {
            let _ = write!(
                s,
                "\\advance\\count201 1 Step {i}.\n\n\
                 \\begingroup\\count201=7 \\def\\Same{{inner}}\\Pic, number {i}: \\the\\count201, \\Same.\\endgroup{{}} \
                 And now \\the\\count201, \\Same.\n\n"
            );
        }
        s.push_str("\\bye\n");
        s
    };
    for threads in [1, 4] {
        let dir = common::scratch(&format!("pages2-hidden-{threads}"));
        let opts = Options {
            threads: Some(threads),
            ..common::options("./p.tex", "p", "", &dir)
        };
        let mut b = common::build(opts.clone(), Some(&common::plain()), &src(0, "one"));
        let first = b.output().0;
        for (start, word) in [(5, "one"), (5, "two"), (0, "one")] {
            common::rebuild(&mut b, &src(start, word));
            let clean = common::build(opts.clone(), Some(&common::plain()), &src(start, word));
            assert_eq!(
                b.output().0,
                clean.output().0,
                "-j{threads}: {start} {word}"
            );
        }
        assert_eq!(b.output().0, first, "-j{threads}: taken back");
    }
}
