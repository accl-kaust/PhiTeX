//! An object's number read by TeX is a read of how many objects were made
//! before it, not of which (`crate::pdfout::allocs_projection`).

use crate::common;

use phitex_tex::{Build, Options};

fn opts(dir: &std::path::Path, threads: usize) -> Options {
    Options {
        threads: Some(threads),
        fixpoint: true,
        ..common::options("./d.tex", "d", "", dir)
    }
}

/// The text's and the pages' nodes the pages' allocations made to run
/// again in the last edit.
fn by_allocs(b: &Build) -> usize {
    b.stats
        .reruns
        .iter()
        .filter(|(_, op, why)| {
            ["exec", "resume", "finish"].contains(op) && why.contains("pdf:alloc")
        })
        .count()
}

/// A page before an `\immediate\pdfobj` edited: where it names other fonts
/// but makes as many objects, what stands on the number does not run again;
/// where it makes one more, or one fewer again, the number typeset is a
/// clean build's.
#[test]
fn an_object_number_reads_how_many_objects_come_before_it() {
    let doc = |first: &str| {
        format!(
            "\\pdfoutput=1 \\pdfcompresslevel=0 \\pdfobjcompresslevel=0\n\
             \\font\\other=cmr7 \\relax\n\
             {first} on the first page.\\vfill\\eject\n\
             {{\\bf Bold}} and {{\\it italic}} on the second.\\vfill\\eject\n\
             The third page.\n\n\
             \\immediate\\pdfobj{{[1 2]}}\\xdef\\n{{\\the\\pdflastobj}}%\n\
             The object \\n\\ is \\ifodd\\n odd\\else even\\fi.\n\n\
             \\pdfobj reserveobjnum \\immediate\\pdfobj useobjnum\\pdflastobj{{[3]}}%\n\
             Another, \\the\\pdflastobj.\\vfill\\eject\n\
             The last page.\\bye\n"
        )
    };
    // (the text, and whether as many objects stand before the third page
    // as in the one before: the second page's fonts made on the first are
    // no more)
    let texts = [
        ("Words in {\\bf bold}", true),
        ("Words in {\\it italic}", true),
        ("Words in {\\other another font}", false),
        ("Words", false),
    ];
    for threads in [1, 4] {
        let dir = common::scratch(&format!("objnums-{threads}"));
        let mut b = common::build(opts(&dir, threads), Some(&common::plain()), &doc("Words"));
        for (first, same) in texts {
            let t = doc(first);
            common::rebuild(&mut b, &t);
            let clean = common::build(opts(&dir, 1), Some(&common::plain()), &t);
            if let Some(d) = common::first_difference(&b.output().0, &clean.output().0) {
                panic!("-j{threads}, {first}: differs from a clean build: {d}");
            }
            let n = by_allocs(&b);
            eprintln!("-j{threads}, {first}: {n} runs by the pages' allocations");
            assert_eq!(n == 0, same, "-j{threads}, {first}: {:?}", b.stats.reruns);
        }
    }
}
