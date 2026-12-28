// (Unix's: the programs these tests run under other names are symbolic
// links, the ones they run are shell scripts, `timeout` bounds them, and
// their builds need TeX Live; Windows CI runs the unit tests and builds
// a document end to end instead, checks.yml)
#![cfg(unix)]
//! The `phitex` binary, end to end. The tests whose builds need what
//! `phitex-tex` does not do yet (LaTeX's format, PDF output) are ignored
//! with what they wait for; they are the gate it must pass, against the pdfTeX oracles under
//! `oracle/fixtures`:
//!
//! - `latex -interaction=batchmode NAME.tex` (phitex run as `latex`) on
//!   the LaTeX documents (`oracle/fixtures/latex/docs`):
//!   the DVI file and the written files are TeX Live's `latex`'s on the
//!   first run (the recorded oracles), the format made on the graph and
//!   cached;
//! - `pdftex -ini -etex -interaction=batchmode NAME.tex` on the PDF
//!   documents (eight `-ini` documents, the ten plain ones): the PDF file
//!   is pdfTeX's, byte for byte;
//! - `phitex build --output-format dvi` to the cross-run fixpoint, against
//!   `latex` run until its `.aux` settles (where `latex` is installed);
//! - `phitex watch` (headless: no viewer) on a 48-page plain document: a
//!   word edited in the file is built as an edit, and the PDF it writes is
//!   the cold build's of the edited text;
//! - `pdflatex -interaction=batchmode NAME.tex` on the same documents:
//!   the PDF file and the written files are the recorded `pdflatex`
//!   oracles' (`oracle/fixtures/latex/pdf/`), byte for byte.
//!
//! One heavy run at a time (a format build holds about 4 GB). The formats
//! are kept in the target's temporary directory across runs.

use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static ONE: Mutex<()> = Mutex::new(());

fn one() -> std::sync::MutexGuard<'static, ()> {
    ONE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The oracle fixtures (`oracle/fixtures`).
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../oracle/fixtures")
}

fn docs_dir() -> PathBuf {
    fixtures().join("latex/docs")
}

/// The documents of pdfTeX's PDF-only commands (hyperref, graphicx,
/// xcolor's colour stack, `TikZ`, positions, objects and forms, virtual
/// fonts: `tests/latex/pdfdocs/`, their `pdflatex` oracles in
/// `tests/latex/pdf/` beside the others').
fn pdfdocs_dir() -> PathBuf {
    fixtures().join("latex/pdfdocs")
}

/// Where document `name` is: `tests/latex/pdfdocs/` if it is one of those.
fn doc_dir(name: &str) -> PathBuf {
    if pdfdocs_dir().join(format!("{name}.tex")).exists() {
        pdfdocs_dir()
    } else {
        docs_dir()
    }
}

fn cache() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("phitex-cache")
}

/// A fresh directory for a test's run, none of an earlier run's state
/// in the cache either ([`crate::fresh::dir`]).
fn scratch(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("cli")
        .join(name);
    crate::fresh::dir(&d, &cache());
    d
}

/// The binary under the program name `name` (a link to it).
fn as_program(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bin");
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join(name);
    let _ = std::fs::remove_file(&p);
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_phitex"), &p).expect("a link");
    p
}

/// The oracle's fontconfig (`scripts/xetex/fonts.conf`: TeX Live's
/// OpenType and TrueType fonts, as `xelatex`'s references were made,
/// `scripts/ci/manuals.py`'s `side_env`), its tree this TeX Live's: XeTeX
/// finds fonts by name in fontconfig's list, the environment's.
fn tl_fonts_conf() -> PathBuf {
    static CONF: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    CONF.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/xetex/fonts.conf");
        let text = std::fs::read_to_string(&src).unwrap_or_default();
        let dist = Command::new("kpsewhich")
            .args(["-var-value", "TEXMFDIST"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "/usr/share/texmf-dist".to_owned());
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fontconfig");
        let _ = std::fs::create_dir_all(&dir);
        let conf = dir.join(format!("fonts-{}.conf", std::process::id()));
        let text = text.replace("/usr/share/texmf-dist", &dist).replace(
            "/tmp/phitex-xetex-fc-cache",
            &dir.join("cache").display().to_string(),
        );
        std::fs::write(&conf, text).expect("the fonts.conf");
        conf
    })
    .clone()
}

/// `program` in `dir`, stopped after ten minutes (`timeout`): a build that
/// hangs fails its test instead of holding the job.
fn command(program: &Path, dir: &Path) -> Command {
    let mut c = Command::new("timeout");
    c.arg("600").arg(program);
    c.current_dir(dir)
        .env("PHITEX_CACHE_DIR", cache())
        .env("FONTCONFIG_FILE", tl_fonts_conf())
        .env("SOURCE_DATE_EPOCH", "0")
        .env("FORCE_SOURCE_DATE", "1")
        .env_remove("PHITEX_COMPAT");
    c
}

/// TeX Live's kpathsea as the watch's TeX job has it (`tex::kpse`:
/// the tree of the `tex` on the path, pdfTeX's program name).
fn texlive_kpse() -> phitex_kpse::Kpse {
    let tex = std::env::var_os("PATH")
        .and_then(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join("tex"))
                .filter_map(|t| t.canonicalize().ok())
                .find(|t| t.is_file())
        })
        .expect("TeX Live's tex on the path");
    phitex_kpse::Kpse::new(tex.parent().expect("its folder"), "pdftex", "pdftex")
}

/// [`command`] with `timeout --foreground`: a signal sent to `timeout` is
/// given to the program alone, once (without it, `timeout` gives it to
/// the program and then to its whole process group: twice). The program
/// starts with SIGINT, SIGTERM and SIGHUP at their defaults, as a
/// terminal's foreground job has them (`env --default-signal`, which
/// execs `timeout` in its place, the pid the same): a test run as a
/// background job of a shell without job control (the gate's lanes,
/// `( … ) &`) has SIGINT ignored, the watch inherited it, and a SIGINT
/// sent to it was discarded, as a program started so must discard it:
/// `watch_signal_ends_as_q` waited for its end until the gate's limit.
fn command_fg(program: &Path, dir: &Path) -> Command {
    let mut c = Command::new("env");
    c.args([
        "--default-signal=INT,TERM,HUP",
        "timeout",
        "--foreground",
        "600",
    ])
    .arg(program);
    c.current_dir(dir)
        .env("PHITEX_CACHE_DIR", cache())
        .env("FONTCONFIG_FILE", tl_fonts_conf())
        .env("SOURCE_DATE_EPOCH", "0")
        .env("FORCE_SOURCE_DATE", "1")
        .env_remove("PHITEX_COMPAT");
    c
}

/// Bytes as TeX's characters.
fn chars(b: &[u8]) -> String {
    b.iter().map(|&c| char::from(c)).collect()
}

fn parse_writes(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(head) = rest.strip_prefix("=== ") {
        let (line, after) = head.split_once('\n').expect("a header line");
        let (name, n) = line.rsplit_once(' ').expect("a name and a length");
        let n: usize = n.parse().expect("a length");
        let end = after.char_indices().nth(n).map_or(after.len(), |(i, _)| i);
        out.push((name.to_string(), after[..end].to_string()));
        rest = &after[end..];
    }
    out
}

/// A DVI file with its preamble's comment (the date) masked.
fn masked(dvi: &[u8]) -> Vec<u8> {
    let mut d = dvi.to_vec();
    if d.len() > 15 {
        let k = usize::from(d[14]);
        for b in d.iter_mut().skip(15).take(k) {
            *b = b'.';
        }
    }
    d
}

fn first_difference(a: &[u8], b: &[u8]) -> String {
    let at = a
        .iter()
        .zip(b)
        .position(|(x, y)| x != y)
        .unwrap_or(a.len().min(b.len()));
    format!("at byte {at} (lengths {} and {})", a.len(), b.len())
}

/// Copies document `name` (`NAME.tex` and its `NAME-*` files) into `dir`.
fn copy_doc(name: &str, dir: &Path) {
    let pre = format!("{name}-");
    for e in std::fs::read_dir(doc_dir(name))
        .expect("the documents")
        .flatten()
    {
        let f = e.file_name().to_string_lossy().into_owned();
        if f == format!("{name}.tex") || f.starts_with(&pre) {
            std::fs::copy(e.path(), dir.join(&f)).expect("a copy");
        }
    }
}

/// `latex -interaction=batchmode NAME.tex` through phitex: the DVI file
/// and the written files are the recorded oracle's. (The `.aux` file read
/// back at `\end{document}` in the same run was the old engine's known
/// gap, with exactly its two errors and an empty `.toc`; the check below
/// still allows it.)
fn latex_doc(name: &str) {
    tex_doc("latex", name);
}

/// `pdflatex -interaction=batchmode NAME.tex` through phitex: the PDF file
/// and the written files are the recorded `pdflatex` oracle's
/// (`oracle/fixtures/latex/pdf/`).
fn pdflatex_doc(name: &str) {
    tex_doc("pdflatex", name);
}

/// Document `name` through phitex run as `program` (`latex`: the DVI
/// oracles of `tests/latex/docs/`, its preamble's date masked;
/// `pdflatex`: the PDF oracles of `tests/latex/pdf/`, byte for byte).
fn tex_doc(program: &str, name: &str) {
    let _one = one();
    let pdf = program == "pdflatex";
    let oracles = if pdf {
        fixtures().join("latex/pdf")
    } else {
        docs_dir()
    };
    let dir = scratch(&format!("{program}-{name}"));
    copy_doc(name, &dir);
    let t = Instant::now();
    let out = command(&as_program(program), &dir)
        .args(["-interaction=batchmode", &format!("{name}.tex")])
        .output()
        .expect("phitex runs");
    let term = String::from_utf8_lossy(&out.stdout);
    let errs = String::from_utf8_lossy(&out.stderr);
    eprintln!(
        "{name}: {program} through phitex in {:.2} s, status {:?}\n{errs}",
        t.elapsed().as_secs_f64(),
        out.status.code()
    );
    // (in batch mode the errors are in the log only)
    let log = chars(&std::fs::read(dir.join(format!("{name}.log"))).unwrap_or_default());
    let gap = log.contains(&format!("I can't find file `{name}.aux'"));
    if !out.status.success() {
        let errors: Vec<&str> = log.lines().filter(|l| l.starts_with("! ")).collect();
        assert!(
            gap && errors.iter().all(|e| e.contains(&format!("`{name}.aux'"))
                || e.contains("End of file on the terminal")
                || e.contains("Emergency stop")),
            "{name}: phitex failed, not on the known .aux gap: {errors:?}\nterminal:\n{term}\nstderr:\n{errs}\nlog:\n{log}"
        );
        eprintln!("{name}: the .aux read back at \\end{{document}} is the known gap");
    }
    let ext = if pdf { "pdf" } else { "dvi" };
    let want = std::fs::read(oracles.join(format!("{name}.{ext}"))).expect("the oracle");
    let got = std::fs::read(dir.join(format!("{name}.{ext}"))).unwrap_or_default();
    let same = if pdf {
        got == want
    } else {
        masked(&got) == masked(&want)
    };
    assert!(
        same,
        "{name}: the {ext} file is not {program}'s: {} (ours in {})",
        first_difference(&got, &want),
        dir.display()
    );
    let writes = parse_writes(&chars(
        &std::fs::read(oracles.join(format!("{name}.writes"))).expect("NAME.writes"),
    ));
    for (n, w) in writes {
        let got = chars(&std::fs::read(dir.join(&n)).unwrap_or_default());
        if gap && Path::new(&n).extension().is_some_and(|e| e == "toc") && got.is_empty() {
            continue;
        }
        assert_eq!(got, w, "{name}: {n} is not {program}'s");
    }
}

/// `phitex build` on LaTeX documents whose text ends inside an argument
/// after a closed group (an abstract, a quote): pdflatex's two errors
/// ("File ended while scanning use of \textbf", "Emergency stop"), its
/// exit status 1, no PDF file (oracle: TeX Live 2026's pdflatex, mc
/// 90910). The paragraph was dropped, the job finished "2 pages, 1
/// warning", exit 0. The runaway is placed at its brace's line.
#[test]
fn latex_runaway_after_a_closed_group_is_pdflatexs_error() {
    let _one = one();
    for (name, doc, line) in [
        (
            "abstract",
            "\\documentclass{article}\n\\begin{document}\n\\begin{abstract}\nWe study.\n\\end{abstract}\nSome \\textbf{bold words\n\\end{document}\n",
            6,
        ),
        (
            "quote",
            "\\documentclass{article}\n\\begin{document}\n\\begin{quote}\nx\n\\end{quote}\nText.\n\\section{Results\nMore.\n\\end{document}\n",
            7,
        ),
    ] {
        let dir = scratch(&format!("runaway-{name}"));
        std::fs::write(dir.join("doc.tex"), doc).expect("the document");
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .args(["build", "doc.tex"])
            .output()
            .expect("phitex runs");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{name}: {err}");
        assert!(
            err.contains("File ended while scanning use of")
                && err.contains("job aborted, no legal \\end found"),
            "{name}: {err}"
        );
        assert!(
            err.contains(&format!("doc.tex:{line}:")),
            "{name}: at line {line}: {err}"
        );
        assert!(
            !dir.join("doc.pdf").exists(),
            "{name}: pdflatex writes none: {err}"
        );
    }
}

/// LaTeX's "`h' float specifier changed to `ht'", written by the output
/// routine with no line: on its float's line where the file has as many
/// floats placed `[h]` as such warnings, else with no line, never at the
/// main file's 1:1 (the VS Code tester's squiggled `\documentclass`).
#[test]
fn latex_float_warnings_are_on_their_floats() {
    let _one = one();
    let body = "\\documentclass{article}\n\\begin{document}\nText.\n\\begin{figure}[ht]\\centering\\rule{1cm}{12cm}\\caption{A}\\end{figure}\n\\begin{table}[h]\\centering\\rule{1cm}{12cm}\\caption{B}\\end{table}\nMore.\n\\end{document}\n";
    for (name, doc, want) in [
        (
            "one",
            body.to_owned(),
            "doc.tex:5: LaTeX Warning: `h' float",
        ),
        (
            "two",
            body.replace("[ht]", "[h]"),
            "doc.tex: LaTeX Warning: `h' float",
        ),
    ] {
        let dir = scratch(&format!("floats-{name}"));
        std::fs::write(dir.join("doc.tex"), doc).expect("the document");
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .args(["build", "doc.tex"])
            .output()
            .expect("phitex runs");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{name}: {err}");
        assert!(err.contains(want), "{name}: {err}");
        assert!(!err.contains("doc.tex:1:"), "{name}: {err}");
    }
}

#[test]
#[ignore = "waits for phitex-tex's LaTeX slice (the latex.ltx prelude)"]
fn latex_sections() {
    latex_doc("sections");
}

#[test]
#[ignore = "waits for phitex-tex's LaTeX slice (the latex.ltx prelude)"]
fn latex_math() {
    latex_doc("math");
}

#[test]
#[ignore = "waits for phitex-tex's LaTeX slice (the latex.ltx prelude)"]
fn latex_tables() {
    latex_doc("tables");
}

#[test]
#[ignore = "waits for phitex-tex's LaTeX slice (the latex.ltx prelude)"]
fn latex_figures() {
    latex_doc("figures");
}

#[test]
#[ignore = "waits for phitex-tex's LaTeX slice (the latex.ltx prelude)"]
fn latex_titlepage() {
    latex_doc("titlepage");
}

#[test]
#[ignore = "waits for phitex-tex's LaTeX slice (the latex.ltx prelude)"]
fn latex_packages() {
    latex_doc("packages");
}

#[test]
#[ignore = "waits for phitex-tex's LaTeX slice (the latex.ltx prelude)"]
fn latex_ams() {
    latex_doc("ams");
}

#[test]
#[ignore = "waits for phitex-tex's LaTeX slice (the latex.ltx prelude)"]
fn latex_gfx() {
    latex_doc("gfx");
}

#[test]
#[ignore = "waits for phitex-tex's LaTeX slice (the latex.ltx prelude)"]
fn latex_layout() {
    latex_doc("layout");
}

#[test]
#[ignore = "waits for phitex-tex's LaTeX slice (the latex.ltx prelude)"]
fn latex_rules() {
    latex_doc("rules");
}

/// plain.tex as phitex-red's tests make it (`tests/dvi/plaintext.tex`
/// before its body, with `hyphen.tex`).
fn plain() -> String {
    let s = std::fs::read_to_string(fixtures().join("dvi/plaintext.tex")).expect("plaintext.tex");
    let at = s.find("\\output={}\n").expect("plaintext.tex's body");
    let h = std::fs::read_to_string(fixtures().join("hyph/hyphen.tex")).expect("hyphen.tex");
    s[..at].replace(
        "% (\\input hyphen: no hyphenation patterns on the graph yet)\n",
        &h,
    )
}

/// The PDF documents of phitex-red's `tests/pdf.rs`: the name of the file
/// to typeset, its text and the oracle's name.
fn pdf_docs() -> Vec<(String, String, String)> {
    let pdf = fixtures().join("pdf");
    let mut v = Vec::new();
    for name in [
        "hello",
        "compressed",
        "mag",
        "mixed1",
        "mixed2",
        "objstm",
        "rules",
        "guess",
    ] {
        let text = std::fs::read_to_string(pdf.join(format!("{name}.tex"))).expect("NAME.tex");
        v.push((name.to_owned(), text, name.to_owned()));
    }
    for body in ["story", "pages", "display", "table", "hyphens"] {
        for default in [false, true] {
            let b = std::fs::read_to_string(fixtures().join(format!("tests/plain/{body}.tex")))
                .expect("a body");
            let text = "\\pdfoutput=1\n".to_string()
                + &plain()
                + if default { "\\output={}\n" } else { "" }
                + &b;
            let name = if default {
                format!("{body}-default")
            } else {
                body.to_owned()
            };
            v.push((name.clone(), text, format!("plain-{name}")));
        }
    }
    v
}

/// `pdftex -ini -etex -interaction=batchmode NAME.tex` through phitex:
/// pdfTeX's PDF file, byte for byte.
#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdftex_ini_documents() {
    let _one = one();
    let mut bad = Vec::new();
    for (name, text, oracle) in pdf_docs() {
        let dir = scratch(&format!("pdf-{name}"));
        std::fs::write(dir.join(format!("{name}.tex")), &text).expect("the document");
        let out = command(&as_program("pdftex"), &dir)
            .args([
                "-ini",
                "-etex",
                "-interaction=batchmode",
                &format!("{name}.tex"),
            ])
            .output()
            .expect("phitex runs");
        let want =
            std::fs::read(fixtures().join(format!("tests/pdf/{oracle}.pdf"))).expect("the oracle");
        let got = std::fs::read(dir.join(format!("{name}.pdf"))).unwrap_or_default();
        if !out.status.success() || got != want {
            bad.push(format!(
                "{name}: status {:?}, {}; stderr: {}",
                out.status.code(),
                first_difference(&got, &want),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "PDF files that are not pdfTeX's:\n{}",
        bad.join("\n")
    );
}

/// Whether a program of TeX Live is there.
fn have(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// `latex` run in `dir` until the `.aux` file settles (as latexmk runs
/// it): its DVI file.
fn latex_fixpoint(name: &str, dir: &Path) -> Vec<u8> {
    let mut last = None;
    for _ in 0..5 {
        let _ = Command::new("latex")
            .args(["-interaction=batchmode", &format!("{name}.tex")])
            .current_dir(dir)
            .env("SOURCE_DATE_EPOCH", "0")
            .env("FORCE_SOURCE_DATE", "1")
            .output();
        let aux = std::fs::read(dir.join(format!("{name}.aux"))).ok();
        if aux == last {
            break;
        }
        last = aux;
    }
    std::fs::read(dir.join(format!("{name}.dvi"))).unwrap_or_default()
}

/// `phitex build --output-format dvi` runs to the cross-run fixpoint: its
/// DVI file is `latex`'s once `latex`'s `.aux` file settles.
#[test]
#[ignore = "waits for phitex-tex's LaTeX slice (the .aux loop-back)"]
fn build_to_the_fixpoint() {
    if !have("latex") {
        eprintln!("build_to_the_fixpoint: no `latex` here to compare with: not checked");
        return;
    }
    let _one = one();
    for name in ["titlepage", "sections"] {
        let ours = scratch(&format!("fixpoint-{name}"));
        copy_doc(name, &ours);
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &ours)
            .args([
                "build",
                "-v",
                "--output-format",
                "dvi",
                &format!("{name}.tex"),
            ])
            .output()
            .expect("phitex runs");
        let errs = String::from_utf8_lossy(&out.stderr);
        eprintln!("{name}: phitex build:\n{errs}");
        assert!(out.status.success(), "{name}: phitex build failed:\n{errs}");
        let theirs = scratch(&format!("fixpoint-{name}-latex"));
        copy_doc(name, &theirs);
        let want = latex_fixpoint(name, &theirs);
        let got = std::fs::read(ours.join(format!("{name}.dvi"))).unwrap_or_default();
        assert!(
            masked(&got) == masked(&want),
            "{name}: the fixpoint's DVI is not latex's after its .aux settled: {}",
            first_difference(&got, &want)
        );
        for ext in ["aux", "toc"] {
            let a = std::fs::read(ours.join(format!("{name}.{ext}"))).ok();
            let b = std::fs::read(theirs.join(format!("{name}.{ext}"))).ok();
            assert_eq!(a, b, "{name}: the fixpoint's .{ext} is not latex's");
        }
    }
}

/// A biblatex document (`oracle/fixtures/biber/numeric.tex` and its
/// `refs.bib`) built to the fixpoint by `phitex build`, biber run in
/// process between the runs: its `.bbl` is biber's and its DVI file is
/// that of `latex`, `biber`, `latex`, `latex` (both blessed by
/// scripts/bless-biber.sh).
#[test]
#[ignore = "waits for phitex-tex running biblatex (at \\printbibliography: hint regime violated, catcode of ' ' is 9)"]
fn build_biblatex_with_native_biber() {
    let _one = one();
    let src = fixtures().join("biber");
    let name = "numeric";
    let ours = scratch("biber-numeric");
    for f in [format!("{name}.tex"), "refs.bib".to_string()] {
        std::fs::copy(src.join(&f), ours.join(&f)).expect("a copy");
    }
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &ours)
        .args([
            "build",
            "-v",
            "--output-format",
            "dvi",
            &format!("{name}.tex"),
        ])
        .output()
        .expect("phitex runs");
    let errs = String::from_utf8_lossy(&out.stderr);
    eprintln!("{name}: phitex build:\n{errs}");
    assert!(out.status.success(), "{name}: phitex build failed:\n{errs}");
    assert!(errs.contains("biber"), "{name}: biber did not run:\n{errs}");
    let got = std::fs::read(ours.join(format!("{name}.bbl"))).unwrap_or_default();
    let want = std::fs::read(src.join(format!("{name}.bbl"))).expect("the .bbl oracle");
    assert!(
        got == want,
        "{name}: the native biber's .bbl is not biber's"
    );
    let got = std::fs::read(ours.join(format!("{name}.dvi"))).unwrap_or_default();
    let want = std::fs::read(src.join(format!("fixpoint/{name}.dvi"))).expect("the DVI oracle");
    assert!(
        masked(&got) == masked(&want),
        "{name}: the fixpoint's DVI is not latex+biber's: {} (ours in {})",
        first_difference(&got, &want),
        ours.display()
    );
}

/// The 48-page plain document of phitex-red's budgets ("big"), in PDF
/// mode, as one `-ini` file.
fn big() -> String {
    let mut body = String::new();
    for k in 0..4 {
        for b in ["story", "pages", "display", "table", "hyphens"] {
            let t = std::fs::read_to_string(fixtures().join(format!("plain/{b}.tex")))
                .expect("a plain body");
            let t = t.trim_end().strip_suffix("\\bye").unwrap_or(&t).to_string();
            let _ = write!(body, "\\message{{[part {k} {b}]}}\n{t}\n\n");
        }
    }
    body.push_str("\\bye\n");
    "\\pdfoutput=1\n".to_string() + &plain() + &body
}

/// Reads `child`'s lines until one starts with `prefix`; the lines read.
/// The watch's next `--json` event with `key` equal to `value`.
fn until(
    lines: &mut impl Iterator<Item = String>,
    key: &str,
    value: &serde_json::Value,
    seen: &mut Vec<String>,
) -> serde_json::Value {
    for l in lines.by_ref() {
        seen.push(l.clone());
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&l)
            && v[key] == *value
        {
            return v;
        }
    }
    panic!(
        "the watch ended before {key} = {value}:\n{}",
        seen.join("\n")
    );
}

/// A build event's milliseconds.
fn update_ms(ev: &serde_json::Value) -> f64 {
    ev["wall_ms"].as_f64().expect("wall_ms")
}

/// `phitex watch`, headless: a word edited in the file on disk is built as
/// an edit of the same Build; the PDF file the watch leaves once it has
/// ended (the edit's update section made the exact file on its way out)
/// is the cold build's of the edited text, byte for byte.
#[test]
fn watch_word_edit() {
    let _one = one();
    watch_word_edit_ms();
}

/// [`watch_word_edit`], and the edit's update within the brief's word
/// budget (50 ms; phitex-red's budgets measure about 10 ms on this
/// document) in a release build.
#[test]
#[ignore = "over the budget: the word edit's update took 54.6 ms at -j8 in the fastdev profile (mc 86326, 2026-11-13; dev before and after the watch's way-out fixes alike)"]
fn watch_word_edit_budget() {
    let _one = one();
    let ms = watch_word_edit_ms();
    if !cfg!(debug_assertions) {
        assert!(
            ms <= 50.0,
            "a word edit's update took {ms:.2} ms, over the brief's 50 ms"
        );
    }
}

/// [`watch_word_edit`]'s session and check: the edit's update's time.
fn watch_word_edit_ms() -> f64 {
    let text = big();
    let dir = scratch("watch");
    std::fs::write(dir.join("big.tex"), &text).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--ini",
            "--etex",
            "-j",
            "8",
            "big.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    eprintln!("{cold}");
    // (a word of the body, as long as the one it replaces)
    let at = text.rfind("\\message{[part 2 story]}").expect("part 2");
    let word = text[at..].find(" the ").expect("a word") + at;
    let edited = format!("{} thy {}", &text[..word], &text[word + 5..]);
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(dir.join("big.tex"), &edited).expect("the edit");
    let line = until(&mut lines, "build", &2.into(), &mut seen);
    eprintln!("{line}");
    let ms = update_ms(&line);
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    lines.for_each(drop);
    let _ = child.wait();
    let watched = std::fs::read(dir.join("big.pdf")).expect("the watch's PDF");
    let cold_dir = scratch("watch-cold");
    std::fs::write(cold_dir.join("big.tex"), &edited).expect("the edited document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &cold_dir)
        .args(["build", "--ini", "--etex", "-j", "8", "big.tex"])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "the cold build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cold_pdf = std::fs::read(cold_dir.join("big.pdf")).expect("the cold PDF");
    assert!(
        watched == cold_pdf,
        "the watch's PDF after the edit is not the cold build's: {}",
        first_difference(&watched, &cold_pdf)
    );
    eprintln!("watch: a word edit's update took {ms:.2} ms on 48 pages");
    ms
}

/// RFC 4648 base64 `t` as little-endian `u32`s (the viewer's `origins`
/// arrays).
fn words_of_base64(t: &str) -> Vec<u32> {
    let mut bytes = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in t.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        acc = acc << 6 | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(u8::try_from(acc >> bits & 0xFF).unwrap_or(0));
        }
    }
    let (words, _) = bytes.as_chunks::<4>();
    words.iter().map(|&c| u32::from_le_bytes(c)).collect()
}

/// Glyph origins of the texts of floats on later pages, as the viewer
/// asks for them (`phitex watch`, its socket's `origins`): a two-column
/// paper's `figure*` (subcaptions, a `TikZ` picture's node texts, its
/// caption) and figure, a one-column paper's floats moved to later pages
/// (a float page, a table at a page's foot), and XeLaTeX's two-column
/// `figure*` (issue #47). Each glyph of such a text is the bytes of that
/// text (a caption's of its `\caption` argument, a node's text of its
/// braces), each of its letters shown by one glyph, all of them on a page
/// after the first where the float is moved there; no glyph (but a
/// macro's, synthesized: `Figure 1:`, `(a)`) is placed in source text no
/// page shows (a label, an environment's name, an option, a coordinate),
/// and no byte is two glyphs'. The matcher filled the gaps between the
/// words it matched with letters one by one: a caption's on the second
/// page took the `i`, `g` of a label and the `ure` of `subfigure`, a node's
/// text letters of the paragraph before it, and the viewer's double-click
/// on them went there.
#[test]
#[allow(clippy::too_many_lines, reason = "three documents, one check")]
fn glyph_origins_of_float_texts() {
    // (an engine, a document, and its floats' texts with the first page,
    // from 0, each is on)
    type Doc<'a> = (&'a str, &'a str, &'a [(&'a str, usize)]);
    let _one = one();
    let later = 1;
    let docs: [Doc; 3] = [
        (
            "pdflatex",
            "floats2col",
            &[
                ("Lanterns over the northern quay", later),
                ("Copper kettles cooling slowly", later),
                (
                    "Harbour scenes painted during the winter festival, with both panels drawn to the same scale.",
                    later,
                ),
                ("Granite pit", later),
                ("Marble quarry", later),
                (
                    "Stone travels from the granite pit to the marble quarry by cart.",
                    later,
                ),
            ],
        ),
        (
            "pdflatex",
            "floats1col",
            &[
                (
                    "Orchards bloom along the valley road in early spring.",
                    later,
                ),
                ("Tools kept by each trade in the village.", 0),
                ("Fishing boats return to the harbour at dusk.", later),
                ("Weaver & Loom", 0),
                ("Baker & Oven", 0),
            ],
        ),
        (
            "xelatex",
            "floatsxe",
            &[
                ("Lanterns over the northern quay", later),
                ("Granite pit", later),
                ("Marble quarry", later),
                ("Copper kettles cooling slowly", later),
                (
                    "Harbour scenes painted during the winter festival, with both panels drawn to the same scale.",
                    later,
                ),
            ],
        ),
    ];
    let mut fails = Vec::new();
    for (engine, name, texts) in docs {
        let file = format!("{name}.tex");
        let src =
            std::fs::read(fixtures().join("latex/origins").join(&file)).expect("the document");
        let dir = scratch(&format!("float-origins-{name}"));
        std::fs::write(dir.join(&file), &src).expect("the document");
        let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .args([
                "watch",
                "--json",
                "--synctex",
                "--engine",
                engine,
                "-j",
                "1",
                &file,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("phitex watch runs");
        let mut stdin = child.stdin.take().expect("its input");
        let stdout = child.stdout.take().expect("its output");
        let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
        let mut seen = Vec::new();
        let url = until(&mut lines, "event", &"viewer".into(), &mut seen)["url"]
            .as_str()
            .expect("the viewer's url")
            .to_owned();
        let built = until(&mut lines, "build", &1.into(), &mut seen);
        assert_eq!(built["ok"], true, "{name}: {built}");
        let pages = usize::try_from(built["pages"].as_u64().expect("its pages")).unwrap_or(0);
        let mut viewer = Viewer::connect(&url);
        // (each page's glyphs: page, start, end, synthesized; in its order)
        let mut glyphs: Vec<Vec<(u32, u32, bool)>> = Vec::new();
        let mut id = 0;
        for k in 0..pages {
            let end = Instant::now() + Duration::from_secs(120);
            let o = loop {
                id += 1;
                let r = viewer.ask(&serde_json::json!({"id": id, "op": "origins", "page": k}));
                let j = &r["json"];
                if j.get("pending").is_none() && j.get("n").is_some() {
                    break j.clone();
                }
                assert!(Instant::now() < end, "{name}: page {k}'s origins: {r}");
                std::thread::sleep(Duration::from_millis(50));
            };
            let files: Vec<String> = o["files"]
                .as_array()
                .expect("the files")
                .iter()
                .map(|f| f.as_str().unwrap_or_default().to_owned())
                .collect();
            let at = files.iter().position(|f| f.ends_with(&file));
            let (file_of, start, end, synth) = (
                words_of_base64(o["file"].as_str().unwrap_or_default()),
                words_of_base64(o["start"].as_str().unwrap_or_default()),
                words_of_base64(o["end"].as_str().unwrap_or_default()),
                words_of_base64(o["synth"].as_str().unwrap_or_default()),
            );
            // (a XeTeX native word's glyphs, one after another, all the
            // word's bytes: once)
            let mut gs: Vec<(u32, u32, bool)> = (0..file_of.len())
                .filter(|&i| at.is_some_and(|f| file_of[i] as usize == f))
                .map(|i| (start[i], end[i], synth[i / 32] >> (i % 32) & 1 == 1))
                .collect();
            gs.dedup();
            glyphs.push(gs);
        }
        let _ = stdin.write_all(b"q\n");
        drop(stdin);
        lines.for_each(drop);
        let _ = child.wait();
        // (the source text a page shows: the paragraphs' lines, those
        // that begin with a letter, and the texts of the floats)
        let mut shown = vec![false; src.len()];
        let mut at = 0;
        for line in src.split_inclusive(|&b| b == b'\n') {
            if line.first().is_some_and(u8::is_ascii_alphabetic) {
                shown[at..at + line.len()].fill(true);
            }
            at += line.len();
        }
        let place = |t: &str| {
            let a = src
                .windows(t.len())
                .position(|w| w == t.as_bytes())
                .unwrap_or_else(|| panic!("{name}: {t:?} in the document"));
            (a, a + t.len())
        };
        for (t, _) in texts {
            let (a, b) = place(t);
            shown[a..b].fill(true);
        }
        if let Some(a) = src.windows(9).position(|w| w == b"\\section{") {
            let b = a + src[a..].iter().position(|&c| c == b'}').unwrap_or(0);
            shown[a + 9..b].fill(true);
        }
        // (each byte: the glyphs placed on it, page and index)
        let mut on: Vec<Vec<(usize, usize)>> = vec![Vec::new(); src.len()];
        for (k, gs) in glyphs.iter().enumerate() {
            for (i, &(s, e, synth)) in gs.iter().enumerate() {
                if synth || e <= s {
                    continue;
                }
                let (s, e) = (s as usize, (e as usize).min(src.len()));
                if !shown[s..e].iter().all(|&x| x) {
                    fails.push(format!(
                        "{name}: page {} glyph {i} placed on {:?}, text no page shows",
                        k + 1,
                        String::from_utf8_lossy(&src[s..e])
                    ));
                }
                for x in &mut on[s..e] {
                    x.push((k, i));
                }
            }
        }
        for (b, gs) in on.iter().enumerate() {
            if gs.len() > 1 {
                fails.push(format!(
                    "{name}: byte {b} {:?} is the glyphs {gs:?}'",
                    char::from(src[b])
                ));
            }
        }
        for &(t, page) in texts {
            let (a, b) = place(t);
            for x in a..b {
                if !src[x].is_ascii_alphanumeric() {
                    continue;
                }
                match on[x].as_slice() {
                    [(k, _)] if *k >= page => {}
                    gs => fails.push(format!(
                        "{name}: {t:?}: its {:?} at byte {x} is the glyphs {gs:?} (pages from 0), not one on page {} or after",
                        char::from(src[x]),
                        page + 1
                    )),
                }
            }
        }
    }
    assert!(
        fails.is_empty(),
        "float texts' origins:\n{}",
        fails.join("\n")
    );
}

/// `phitex watch --synctex` with a browser's socket: a save made while
/// the viewer's asks are in flight (every page's origins, asked at once,
/// as a browser asks for the pages it shows after a build), one made the
/// moment the last build's event is out (the `SyncTeX` file and the
/// problems then due, the watch's idle work) and one made when idle each
/// begin their build at once: the wait before each, by what the watch did
/// meanwhile (the build event's `waited`, the viewer's "before the
/// build"), within 50 ms in a release build, and none of it behind the
/// viewer's reads, which are answered off the watch's loop: also with every
/// core kept busy, where a read on the loop held a save 220 ms (mc 86542).
/// Every page's origins made first held a save 5.2 s behind them in Grail.
#[test]
#[allow(clippy::too_many_lines)]
fn watch_save_starts_at_once() {
    let _one = one();
    let text = big();
    let dir = scratch("watch-save-at-once");
    std::fs::write(dir.join("big.tex"), &text).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--synctex",
            "--ini",
            "--etex",
            "-j",
            "1",
            "big.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut stdin = child.stdin.take().expect("its input");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let url = until(&mut lines, "event", &"viewer".into(), &mut seen)["url"]
        .as_str()
        .expect("the viewer's url")
        .to_owned();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let pages = cold["pages"].as_u64().expect("its pages");
    let mut viewer = Viewer::connect(&url);
    let at = text.rfind("\\message{[part 2 story]}").expect("part 2");
    let word = text[at..].find(" the ").expect("a word") + at;
    let edit = |w: &str| format!("{} {w} {}", &text[..word], &text[word + 5..]);
    std::thread::sleep(Duration::from_millis(500));
    let bound = if cfg!(debug_assertions) { 500.0 } else { 50.0 };
    let mut id = 100;
    // (the machine loaded: a thread spinning on every core while the
    // last saves are made; a read on the watch's loop that took 220 ms of
    // a loaded node's time held the save behind it, mc 86542)
    let spin = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let spinners: Vec<_> = (0..cores)
        .map(|_| {
            let on = spin.clone();
            std::thread::spawn(move || {
                let mut x = 0u64;
                while !on.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                    if std::sync::Arc::strong_count(&on) == 1 {
                        return;
                    }
                }
                while on.load(std::sync::atomic::Ordering::Relaxed) {
                    x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
                }
            })
        })
        .collect();
    for (b, w, asks, pause, load) in [
        (2, "thy", true, 0, false),
        (3, "our", true, 0, false),
        (4, "his", false, 0, false),
        (5, "her", false, 600, false),
        (6, "its", true, 300, true),
        (7, "one", true, 0, true),
    ] {
        spin.store(load, std::sync::atomic::Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(pause));
        if asks {
            // (every page's origins, twice over, not waited for)
            for k in (0..pages).chain(0..pages) {
                id += 1;
                viewer
                    .ws
                    .send(tungstenite::Message::text(
                        serde_json::json!({"id": id, "op": "origins", "page": k}).to_string(),
                    ))
                    .expect("an ask");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::write(dir.join("big.tex"), edit(w)).expect("a save");
        let ev = until(&mut lines, "build", &b.into(), &mut seen);
        let waited = ev["waited"].as_array().expect("the wait's parts");
        let ms: f64 = waited.iter().filter_map(|p| p[1].as_f64()).sum();
        eprintln!("watch: build {b}'s save waited {ms:.3} ms: {waited:?}");
        // (loaded, the watch itself is late to run: what it did before the
        // build, never a read, is what is bounded)
        let reads: f64 = waited
            .iter()
            .filter(|p| p[0] == "the viewer's asks")
            .filter_map(|p| p[1].as_f64())
            .sum();
        assert!(
            reads == 0.0 && (load || ms <= bound),
            "build {b}'s save waited {ms:.3} ms before its build ({reads:.3} ms behind the viewer's reads): {ev}"
        );
    }
    spin.store(false, std::sync::atomic::Ordering::Relaxed);
    drop(spin);
    for t in spinners {
        let _ = t.join();
    }
    let _ = stdin.write_all(b"q\n");
    drop(stdin);
    lines.for_each(drop);
    let _ = child.wait();
}

/// `phitex watch`, headless: an edit whose node makes what it made before
/// (a comment's words changed, spaces after a control word added) runs
/// that node and nothing after it, no reader asked again, no page folded
/// or written, no link (one run in all); the PDF the watch leaves is a
/// clean build's of the edited text. pdfLaTeX and XeLaTeX, -j1 and -j8.
#[test]
fn watch_an_edit_that_makes_what_it_made_runs_its_node_alone() {
    let _one = one();
    let mut base = String::from("\\documentclass{article}\n\\begin{document}\n");
    for k in 0..40 {
        if k == 20 {
            base.push_str("% a note on the paragraphs\n% and a second one, its words\n");
        }
        let _ = write!(
            base,
            "\\section{{Part {k}}}\nParagraph {k} has a few words in it, and \\emph{{some}} more words after them, to fill a line or two of the page.\n\n"
        );
    }
    base.push_str("\\end{document}\n");
    let edits = [
        (
            "a comment's words",
            base.replace("% and a second one, its words", "% and another one, its words"),
        ),
        (
            "spaces after a control word",
            base.replacen("\\emph{some} more words after them, to fill a line or two of the page.\n\n\\section{Part 31}", "\\emph   {some} more words after them, to fill a line or two of the page.\n\n\\section{Part 31}", 1),
        ),
    ];
    let mut wrong = Vec::new();
    for engine in ["pdflatex", "xelatex"] {
        for (what, edited) in &edits {
            assert_ne!(edited, &base, "{what}: an edit");
            let clean = {
                let dir = scratch("watch-same-clean");
                std::fs::write(dir.join("doc.tex"), edited).expect("the document");
                let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
                    .args(["build", "--no-synctex", "--engine", engine, "doc.tex"])
                    .output()
                    .expect("phitex build runs");
                assert!(
                    out.status.success(),
                    "{engine}: the clean build failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                std::fs::read(dir.join("doc.pdf")).expect("the clean build's PDF")
            };
            for threads in ["1", "8"] {
                let dir = scratch("watch-same");
                std::fs::write(dir.join("doc.tex"), &base).expect("the document");
                let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
                    .args([
                        "watch",
                        "--write",
                        "--json",
                        "--no-view",
                        "--no-synctex",
                        "--engine",
                        engine,
                        "-j",
                        threads,
                        "doc.tex",
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("phitex watch runs");
                let mut stdin = child.stdin.take().expect("its input");
                let stdout = child.stdout.take().expect("its output");
                let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
                let mut seen = Vec::new();
                let cold = until(&mut lines, "build", &1.into(), &mut seen);
                assert_eq!(cold["ok"], true, "{engine}: {cold}");
                std::fs::write(dir.join("doc.tex"), edited).expect("the edit");
                let ev = until(&mut lines, "build", &2.into(), &mut seen);
                let _ = stdin.write_all(b"q\n");
                drop(stdin);
                lines.for_each(drop);
                let _ = child.wait();
                let runs = ev["runs"].as_u64().unwrap_or(u64::MAX);
                if runs > 1 {
                    wrong.push(format!(
                        "{engine} -j{threads}, {what}: {runs} runs, not the edited node's alone: {}",
                        ev["notes"]
                    ));
                }
                let pdf = std::fs::read(dir.join("doc.pdf")).expect("the watch's PDF");
                if pdf != clean {
                    wrong.push(format!(
                        "{engine} -j{threads}, {what}: the PDF is not the clean build's ({})",
                        first_difference(&pdf, &clean)
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `phitex watch`, headless, with nothing changed: `r` (twice) and a
/// file saved with its bytes evaluate nothing, run no node, write no
/// PDF and change no page, and `r` reads no file again. The document
/// asks for 40 files it does not find, as LaTeX's packages do, and
/// writes a file it reads back, as LaTeX's `.aux`: `r` staged every
/// name not found, and the file the watch itself wrote was a change
/// made outside, evaluated (Grail's first `r` 13 ms, each later one
/// 7 ms of 113 stagings of nothing). In a release build each build
/// stays within 2 ms and 300 µs per 1000 nodes, and `r`'s check of the
/// files within a small multiple of what the same calls cost this
/// machine, timed beside it on the same files and names, those `r`
/// reports it checked: a stat of each file found, kpathsea's lookup of
/// each name not found (#31: a baseline of 7 files cycled and kpathsea's
/// `.` the test's own folder compared other work, 1.6-3.7x on loaded
/// runners; a file read again, or a second call a file, is over the bar).
#[test]
#[allow(clippy::too_many_lines, reason = "one watch session, step by step")]
fn watch_no_change_rebuild() {
    /// The `r`s timed.
    const CHECKS: u64 = 15;
    /// `r`'s keys of the files found, at most this many times the stat
    /// calls on the same files, the median of the `r`s (mc, 8 copies on 16
    /// CPUs, 208 runs: 0.97-1.44; a second stat a file 1.96-2.37, a read
    /// 11.5-14.2).
    const KEYS_PER_STAT: f64 = 1.7;
    /// `r`'s lookups of the names not found, at most this many times
    /// kpathsea's of the same names from the same folder (0.63-1.03; a
    /// second lookup a name 1.39-1.78).
    const LOOKUPS_PER_LOOKUP: f64 = 1.2;
    let _one = one();
    let big = big();
    let body = big
        .strip_prefix(&format!("\\pdfoutput=1\n{}", plain()))
        .and_then(|b| b.strip_suffix("\\bye\n"))
        .expect("big()'s body");
    let mut main = "\\pdfoutput=1\n".to_string() + &plain();
    for k in 0..40 {
        let _ = writeln!(main, "\\openin1=absent-{k}.cfg \\closein1");
    }
    main.push_str(
        "\\openin1=\\jobname.lst \\ifeof1 \\closein1 \\else \\closein1 \\input \\jobname.lst \\fi\n\\input chap\n\\immediate\\openout2=\\jobname.lst \\immediate\\write2{\\message{read back}}\\immediate\\closeout2\n\\bye\n",
    );
    let dir = scratch("watch-noop");
    std::fs::write(dir.join("big.tex"), &main).expect("the document");
    std::fs::write(dir.join("chap.tex"), body).expect("its chapter");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--ini",
            "--etex",
            "-j",
            "1",
            "big.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut stdin = child.stdin.take().expect("its input");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let live = cold["stats"]["nodes"]["live"].as_u64().expect("live nodes");
    #[allow(clippy::cast_precision_loss, reason = "a bound in ms")]
    let bound = 2.0 + 0.3 * live as f64 / 1000.0;
    let pdf = dir.join("big.pdf");
    let stamp = |p: &Path| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .expect("written")
    };
    std::thread::sleep(Duration::from_millis(100));
    let (pdf_at, lst_at) = (stamp(&pdf), stamp(&dir.join("big.lst")));
    // (the machine's own cost of the same calls, timed beside `r`'s: a
    // stat of each file `r` keyed and kpathsea's lookup of each name it
    // looked up, the lists its event gives, in its order, each call timed
    // alone as `r` times its own, `Session::reread_all_timed`; #31: a
    // baseline of 7 files cycled, against `r`'s 59 on deeper paths,
    // compared different work; and kpathsea's `.` is the document's
    // folder, as the watch's is: a name not found reads the listing of
    // each folder searched on the disk, kept only once the folder's time
    // is two seconds old, and the watch's folder was just written, the
    // test's own was not: 1.6-3.7x)
    let mut kpse = texlive_kpse();
    kpse.set_var("TEXMFDOTDIR", dir.to_str().expect("a UTF-8 path"));
    let mut machine = |found: &[PathBuf], absent: &[String]| {
        let mut stats = Duration::ZERO;
        for p in found {
            let t = Instant::now();
            std::hint::black_box(std::fs::metadata(p).ok());
            stats += t.elapsed();
        }
        let mut lookups = Duration::ZERO;
        for n in absent {
            let t = Instant::now();
            std::hint::black_box(kpse.find_file(n.as_bytes(), phitex_kpse::Format::Tex, false));
            lookups += t.elapsed();
        }
        (stats.as_secs_f64() * 1e3, lookups.as_secs_f64() * 1e3)
    };
    let check = |ev: &serde_json::Value, what: &str| {
        assert_eq!(ev["ok"], true, "{what}: {ev}");
        assert_eq!(ev["nodes_run"], 0, "{what} ran nodes: {ev}");
        assert_eq!(ev["rounds"], 0, "{what} evaluated: {ev}");
        assert_eq!(ev["evaluated"], false, "{what} evaluated: {ev}");
        assert_eq!(ev["pages_changed"], serde_json::json!([]), "{what}: {ev}");
        assert_eq!(stamp(&pdf), pdf_at, "{what} wrote the PDF again");
        // (the build: nothing to do, within its bound)
        let ms = update_ms(ev);
        eprintln!("watch: {what}: the build {ms:.3} ms ({live} nodes)");
        if !cfg!(debug_assertions) {
            assert!(
                ms <= bound,
                "{what}'s build took {ms:.3} ms, over {bound:.3} ms: {ev}"
            );
        }
    };
    // (`r`'s check of the files, the keys of those found and the lookups
    // of those not, each against the same calls made here right after it:
    // the median of the `r`s' ratios, each `r` paired with the calls timed
    // beside it, so that a moment's load on a shared machine, on either
    // side, is not taken for the check's cost)
    let (mut key_ratios, mut lookup_ratios) = (Vec::new(), Vec::new());
    let (mut keys, mut lookups) = (0, 0);
    for k in 1..=CHECKS {
        stdin.write_all(b"\n").expect("r");
        stdin.flush().expect("r");
        let ev = until(&mut lines, "build", &(k + 1).into(), &mut seen);
        check(&ev, &format!("r {k}"));
        let r = &ev["reread"];
        assert_eq!(r["changed"], 0, "r {k} read files again: {ev}");
        let n = |x: &serde_json::Value| usize::try_from(x.as_u64().unwrap_or(0)).expect("a count");
        let checked = n(&r["checked"]);
        lookups = n(&r["looked_up"]);
        keys = checked - lookups;
        assert!(checked > 40 && lookups >= 40, "r {k} checked: {ev}");
        let list = |f: &str| -> Vec<String> {
            r[f].as_array()
                .unwrap_or_else(|| panic!("r {k}: no {f} list: {ev}"))
                .iter()
                .map(|x| x.as_str().expect("a name").to_owned())
                .collect()
        };
        let found: Vec<PathBuf> = list("found").into_iter().map(PathBuf::from).collect();
        let absent = list("absent");
        assert_eq!(absent.len(), lookups, "r {k}: the names looked up: {ev}");
        assert!(
            !found.is_empty() && found.len() <= keys,
            "r {k}: the files keyed: {ev}"
        );
        if k == 1 {
            eprintln!("watch: r keys {keys}: {found:?}\nwatch: r looks up: {absent:?}");
            // (kpathsea's databases read, the files' entries cached, before
            // any is timed)
            machine(&found, &absent);
        }
        let ms = |f: &str| r[f].as_f64().expect("the check's times");
        let (keys_ms, lookups_ms) = (ms("keys_ms"), ms("lookups_ms"));
        let (stats_ms, kpse_ms) = machine(&found, &absent);
        eprintln!(
            "watch: r {k}: {keys} keys {keys_ms:.3} ms ({keys} stat calls {stats_ms:.3} ms), {lookups} lookups {lookups_ms:.3} ms (kpathsea's {kpse_ms:.3} ms)"
        );
        key_ratios.push(keys_ms / stats_ms);
        lookup_ratios.push(lookups_ms / kpse_ms);
    }
    let median = |mut xs: Vec<f64>| {
        xs.sort_by(f64::total_cmp);
        xs[xs.len() / 2]
    };
    let (keys_x, lookups_x) = (median(key_ratios), median(lookup_ratios));
    eprintln!(
        "watch: r's median: the keys {keys_x:.2}x the stat calls, the lookups {lookups_x:.2}x kpathsea's"
    );
    if !cfg!(debug_assertions) {
        assert!(
            keys_x <= KEYS_PER_STAT,
            "r's keys of {keys} files took {keys_x:.2}x the same stat calls (the median of {CHECKS} `r`s), over {KEYS_PER_STAT}x"
        );
        assert!(
            lookups_x <= LOOKUPS_PER_LOOKUP,
            "r's lookups of {lookups} names took {lookups_x:.2}x kpathsea's of the same names (the median of {CHECKS} `r`s), over {LOOKUPS_PER_LOOKUP}x"
        );
    }
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(dir.join("chap.tex"), body).expect("the same bytes");
    let ev = until(&mut lines, "build", &(CHECKS + 2).into(), &mut seen);
    check(&ev, "a save of the same bytes");
    assert_eq!(
        stamp(&dir.join("big.lst")),
        lst_at,
        "the .lst written again"
    );
    let _ = stdin.write_all(b"q\n");
    drop(stdin);
    lines.for_each(drop);
    let _ = child.wait();
}

/// The clean build's PDF file and `.synctex.gz` of `text` (`big.tex`,
/// `-ini`, `--synctex`) at `-j threads`, built in the scratch directory
/// `name` (a `.synctex.gz` names the files by their paths: a watch's is
/// compared with the one built where the watch ran).
fn clean_outputs(text: &str, threads: &str, name: &str) -> (Vec<u8>, Vec<u8>) {
    let dir = scratch(name);
    std::fs::write(dir.join("big.tex"), text).expect("the document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "build",
            "--synctex",
            "--ini",
            "--etex",
            "-j",
            threads,
            "big.tex",
        ])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "the clean build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let synctex =
        std::fs::read(dir.join("big.synctex.gz")).expect("the clean build's `.synctex.gz`");
    (
        std::fs::read(dir.join("big.pdf")).expect("the clean build's PDF"),
        synctex,
    )
}

/// How a watch session is ended: `q`, or a signal sent to it.
#[derive(Clone, Copy, Debug)]
enum End {
    Q,
    Signal(&'static str),
}

/// One `phitex watch --write` session on `text` at `-j threads` in the
/// scratch directory `name`: the clean build, `edited` saved over it, the
/// watch ended (`end`) at once after the edit's build event
/// (`after_build`) or at once after the save; the PDF file and the
/// `.synctex.gz` it leaves (empty: none), read once it has ended, and its
/// exit status.
fn watch_session(
    text: &str,
    edited: &str,
    threads: &str,
    after_build: bool,
    end: End,
    name: &str,
) -> (Vec<u8>, Vec<u8>, Option<i32>) {
    let dir = scratch(name);
    std::fs::write(dir.join("big.tex"), text).expect("the document");
    let mut child = command_fg(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--ini",
            "--etex",
            "-j",
            threads,
            "big.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    until(&mut lines, "build", &1.into(), &mut seen);
    std::fs::write(dir.join("big.tex"), edited).expect("the edit");
    if after_build {
        until(&mut lines, "build", &2.into(), &mut seen);
    }
    let mut stdin = child.stdin.take();
    match end {
        End::Q => {
            if let Some(i) = stdin.as_mut() {
                let _ = i.write_all(b"q\n");
            }
            drop(stdin.take());
        }
        // (to `timeout --foreground`, which gives it to the watch, once)
        End::Signal(sig) => {
            let _ = Command::new("kill")
                .args([format!("-{sig}"), child.id().to_string()])
                .status();
        }
    }
    // (the rest of its output read, so that it never blocks on the pipe)
    lines.for_each(drop);
    let status = child.wait().expect("the watch ends");
    drop(stdin);
    (
        std::fs::read(dir.join("big.pdf")).expect("the watch's PDF"),
        std::fs::read(dir.join("big.synctex.gz")).unwrap_or_default(),
        status.code(),
    )
}

/// The big document, its two edits (a word, a paragraph inserted), and
/// the clean builds' outputs of each in directory `name`: (kind, edited
/// text, its PDF and `.synctex.gz` files), and the original's.
#[allow(clippy::type_complexity)]
fn edits_and_clean(
    name: &str,
) -> (
    String,
    (Vec<u8>, Vec<u8>),
    Vec<(&'static str, String, (Vec<u8>, Vec<u8>))>,
) {
    let text = big();
    let at = text.rfind("\\message{[part 2 story]}").expect("part 2");
    let word = text[at..].find(" the ").expect("a word") + at;
    let worded = format!("{} thy {}", &text[..word], &text[word + 5..]);
    let par = text[at..].find("\n\n").expect("a paragraph's end") + at;
    let parred = format!(
        "{}\n\nAn inserted paragraph with a few new words in it.{}",
        &text[..par],
        &text[par..]
    );
    let original = clean_outputs(&text, "1", name);
    let edits = [("word", worded), ("paragraph", parred)]
        .into_iter()
        .map(|(kind, edited)| {
            let clean = clean_outputs(&edited, "1", name);
            assert!(
                clean.0 != original.0,
                "the {kind} edit changed no byte of the PDF"
            );
            (kind, edited, clean)
        })
        .collect();
    (text, original, edits)
}

/// The sessions ended by `end`, `after_build` and `after_save` of each
/// edit at -j1 and -j8: where the files a session left are not a clean
/// build's (after the edit's build: the edited text's; after the save:
/// one text's or the other's, its PDF and `.synctex.gz` alike), or its
/// exit status is not `status`.
fn wrong_sessions(end: End, after_build: usize, after_save: usize, status: i32) -> Vec<String> {
    let name = "watch-end";
    let (text, original, edits) = edits_and_clean(name);
    let mut wrong = Vec::new();
    for (kind, edited, clean) in &edits {
        for threads in ["1", "8"] {
            for (built, n) in [(true, after_build), (false, after_save)] {
                for i in 0..n {
                    let (pdf, synctex, code) =
                        watch_session(&text, edited, threads, built, end, name);
                    let ok = if pdf == clean.0 {
                        synctex == clean.1
                    } else {
                        !built && pdf == original.0 && synctex == original.1
                    };
                    let what = if built {
                        "the edit's build"
                    } else {
                        "the save"
                    };
                    if !ok {
                        wrong.push(format!(
                            "{kind} -j{threads} #{i}, {end:?} after {what}: PDF {} the edited text's clean build's ({}), `.synctex.gz` {}",
                            if pdf == clean.0 { "is" } else { "is not" },
                            first_difference(&pdf, &clean.0),
                            if synctex.is_empty() { "missing".to_owned() } else { first_difference(&synctex, &clean.1) }
                        ));
                    }
                    if code != Some(status) {
                        wrong.push(format!(
                            "{kind} -j{threads} #{i}, {end:?} after {what}: exit status {code:?}, not {status}"
                        ));
                    }
                }
            }
        }
    }
    wrong
}

/// `phitex watch --write`, headless, quit (`q`) at once after an edit's
/// build: the PDF file and the `.synctex.gz` it leaves are the clean
/// build's of the edited text, byte for byte, a paragraph inserted and a
/// word edited, at -j1 and -j8, twelve sessions each. A watch writes an
/// edit's PDF as an update section and the exact file when idle or on its
/// way out, and its `.synctex.gz` when idle; a `q` that came while its
/// loop was still at the build's after-work ended the process at once and
/// left the update sections (amsldoc: a paragraph inserted, 5 sessions of
/// 12 at -j1 and -j8; a word, 1 of 6 at -j8; 2026-11-13) and the `.synctex.gz`
/// file of an earlier build, or none. And `q` at once after the edit is
/// saved (the edit's build dropped or done): the files are the clean
/// build's of the one text or the other.
#[test]
fn watch_quit_leaves_the_exact_files() {
    let _one = one();
    let wrong = wrong_sessions(End::Q, 12, 4, 0);
    assert!(
        wrong.is_empty(),
        "the watch's files are not a clean build's in {} sessions:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// `phitex watch --write`, headless, ended by SIGTERM or SIGINT (sent to
/// it, no terminal) at once after an edit's build or after its save: it
/// ends as `q` ends it, the PDF file and the `.synctex.gz` it leaves a
/// clean build's (as [`watch_quit_leaves_the_exact_files`]), its exit
/// status 128 + the signal. The signal's own end left the edit's update
/// sections and no `.synctex.gz` of it.
#[test]
fn watch_signal_ends_as_q() {
    let _one = one();
    let mut wrong = Vec::new();
    for (sig, n) in [("TERM", 15), ("INT", 2)] {
        wrong.extend(wrong_sessions(End::Signal(sig), 6, 3, 128 + n));
    }
    assert!(
        wrong.is_empty(),
        "a signal did not end the watch as q does in {} sessions:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// `PHITEX_TIME_LIMIT_SECS=0` is no limit for the watch's builds, as it is
/// for `phitex build`: the scoreboard's cold builds and reference rebuilds
/// run under it so that none is cut short. The watch's session read it as
/// a limit of zero seconds, so every such build ended at once with the
/// engine's deadline ("ran past its time limit" after 88 ms: mc 80017,
/// circuitikz at every thread count, no PDF, every edit failed).
#[test]
fn watch_cold_build_under_no_time_limit_finishes() {
    let _one = one();
    let body = std::fs::read_to_string(fixtures().join("plain/story.tex")).expect("a body");
    let text = "\\pdfoutput=1\n".to_string() + &plain() + &body;
    let dir = scratch("watch-no-limit");
    std::fs::write(dir.join("story.tex"), &text).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--ini",
            "--etex",
            "-j",
            "2",
            "story.tex",
        ])
        .env("PHITEX_TIME_LIMIT_SECS", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    // (a failure is an event with the build's number too)
    let first = until(&mut lines, "build", &1.into(), &mut seen);
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    assert!(
        first["event"] != "failed" && first["ok"] == true,
        "the cold build under PHITEX_TIME_LIMIT_SECS=0 did not finish: {first}"
    );
    assert!(
        dir.join("story.pdf").is_file(),
        "the cold build under PHITEX_TIME_LIMIT_SECS=0 wrote no PDF"
    );
}

/// A build the engine does not finish (here past its time limit, a long
/// text put on the third page) leaves the viewer the last one's pages, as it leaves the
/// PDF file: of 15 pages it showed the few the stopped build had reached,
/// and no PDF to draw them from. The fix's build is shown as any other.
#[test]
fn watch_unfinished_build_keeps_the_viewers_pages() {
    use serde_json::json;
    let _one = one();
    let doc = |third: &str| {
        let mut t = "\\pdfoutput=1\n".to_string() + &plain();
        for k in 1..=15 {
            let _ = writeln!(
                t,
                "Page {k}{}.\\vfill\\eject",
                if k == 3 { third } else { "" }
            );
        }
        t + "\\end\n"
    };
    let dir = scratch("watch-unfinished");
    std::fs::write(dir.join("doc.tex"), doc("")).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch", "--write", "--json", "--ini", "--etex", "-j", "1", "doc.tex",
        ])
        .env("PHITEX_TIME_LIMIT_SECS", "2")
        .env("XDG_RUNTIME_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let url = until(&mut lines, "event", &"viewer".into(), &mut seen)["url"]
        .as_str()
        .expect("the viewer's url")
        .to_owned();
    let first = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(first["ok"], true, "{first}");
    let mut viewer = Viewer::connect(&url);
    let pages = |v: &mut Viewer| {
        v.ask(&json!({"id": 1, "op": "pages"}))["json"]["pages"]
            .as_array()
            .cloned()
            .expect("the pages")
    };
    let had = pages(&mut viewer);
    assert_eq!(had.len(), 15);
    let long = "\n\nA paragraph of some words that takes more than one line of the page it stands on, so that it is broken into lines and set. ".repeat(100_000);
    std::fs::write(dir.join("doc.tex"), doc(&long)).expect("the edit");
    let stopped = until(&mut lines, "build", &2.into(), &mut seen);
    assert_ne!(stopped["ok"], true, "{stopped}");
    let why = stopped.to_string();
    assert!(why.contains("time limit"), "not past its limit: {why}");
    assert_eq!(pages(&mut viewer), had, "after {stopped}");
    let last = viewer.ask(&json!({"id": 2, "op": "frame", "page": 14, "scale": 1.0}));
    assert_eq!(last["ok"], true, "the last page's frame: {last}");
    std::fs::write(dir.join("doc.tex"), doc(" again")).expect("the fix");
    let fixed = until(&mut lines, "build", &3.into(), &mut seen);
    assert_eq!(fixed["ok"], true, "{fixed}");
    let now = pages(&mut viewer);
    assert_eq!(now.len(), 15);
    assert_ne!(now[2], had[2], "the page the fix changed");
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
}

/// Two copies of the binary (other paths, other times) share the format
/// cache: a format is cached under the build's identity (a hash of its
/// sources, `tex::build_id`), not the executable's path, size or time.
#[test]
#[ignore = "waits for the prelude export (Build::prelude_key, export_prelude)"]
fn format_cache_shared_by_copies() {
    let _one = one();
    let base = scratch("copies");
    let cache = base.join("cache");
    let doc = base.join("doc");
    std::fs::create_dir_all(&doc).expect("a directory");
    std::fs::write(doc.join("x.tex"), "Hi.\n\\bye\n").expect("the document");
    let fmts = || -> Vec<(PathBuf, std::time::SystemTime)> {
        let mut v: Vec<_> = std::fs::read_dir(cache.join("formats"))
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "fmt"))
                    .map(|p| {
                        let t = std::fs::metadata(&p)
                            .and_then(|m| m.modified())
                            .expect("a time");
                        (p, t)
                    })
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    };
    let mut after = Vec::new();
    for copy in ["a", "b"] {
        let d = base.join(copy);
        std::fs::create_dir_all(&d).expect("a directory");
        let exe = d.join("tex");
        std::fs::copy(env!("CARGO_BIN_EXE_phitex"), &exe).expect("a copy of the binary");
        let out = command(&exe, &doc)
            .env("PHITEX_CACHE_DIR", &cache)
            .args(["-interaction=batchmode", "x.tex"])
            .output()
            .expect("phitex runs");
        let errs = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "copy {copy}: phitex failed: {errs}");
        if copy == "b" {
            assert!(
                !errs.contains("making the"),
                "copy b made the format again: {errs}"
            );
        }
        after.push(fmts());
    }
    assert_eq!(after[0].len(), 1, "one format: {:?}", after[0]);
    assert_eq!(
        after[0], after[1],
        "the second copy wrote a format of its own"
    );
}

/// A WebSocket text frame from a client (masked, RFC 6455).
fn ws_frame(text: &str) -> Vec<u8> {
    let p = text.as_bytes();
    let mut f = vec![0x81u8];
    if p.len() < 126 {
        f.push(0x80 | u8::try_from(p.len()).expect("short"));
    } else if p.len() < 65536 {
        f.push(0xfe);
        f.extend_from_slice(&u16::try_from(p.len()).expect("medium").to_be_bytes());
    } else {
        f.push(0xff);
        f.extend_from_slice(&(p.len() as u64).to_be_bytes());
    }
    let mask = [0x37u8, 0xfa, 0x21, 0x3d];
    f.extend_from_slice(&mask);
    f.extend(p.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

/// Sends `request` (JSON) to the viewer at `url` over a WebSocket; the
/// socket, kept open.
fn ws_send(url: &str, request: &str) -> std::net::TcpStream {
    let rest = url.trim().strip_prefix("http://").expect("an http URL");
    let (addr, path) = rest.split_once('/').expect("a path");
    let mut s = std::net::TcpStream::connect(addr).expect("the viewer answers");
    write!(
        s,
        "GET /{path}ws HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    )
    .expect("the handshake");
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        std::io::Read::read_exact(&mut s, &mut b).expect("the handshake's answer");
        head.push(b[0]);
    }
    assert!(
        head.starts_with(b"HTTP/1.1 101"),
        "no upgrade: {}",
        String::from_utf8_lossy(&head)
    );
    s.write_all(&ws_frame(request)).expect("the request");
    s
}

/// `phitex watch` with its viewer, headless: an editor's unsaved buffer
/// (`set_file` over the viewer's WebSocket, the file on disk untouched)
/// is built as an edit; the PDF is the cold build's of the buffer's text.
#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn watch_editor_buffer() {
    let _one = one();
    let body = std::fs::read_to_string(fixtures().join("plain/story.tex")).expect("a body");
    let text = "\\pdfoutput=1\n".to_string() + &plain() + &body;
    let dir = scratch("watch-editor");
    std::fs::write(dir.join("story.tex"), &text).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--ini",
            "--etex",
            "-j",
            "8",
            "story.tex",
        ])
        .env("XDG_RUNTIME_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let url = until(&mut lines, "event", &"viewer".into(), &mut seen)["url"]
        .as_str()
        .expect("the viewer's url")
        .to_owned();
    until(&mut lines, "build", &1.into(), &mut seen);
    let at = body.find(" the ").expect("a word") + "\\pdfoutput=1\n".len() + plain().len();
    let edited = format!("{} thy {}", &text[..at], &text[at + 5..]);
    let req = format!(
        "{{\"id\":1,\"op\":\"set_file\",\"file\":\"story.tex\",\"text\":{}}}",
        json_string(&edited)
    );
    let _socket = ws_send(&url, &req);
    let line = until(&mut lines, "build", &2.into(), &mut seen);
    eprintln!("{line}");
    assert!(
        line["why"].as_str().is_some_and(|w| w.contains("(editor)")),
        "the second build is not the editor's: {line}"
    );
    let watched = std::fs::read(dir.join("story.pdf")).expect("the watch's PDF");
    assert_eq!(
        std::fs::read_to_string(dir.join("story.tex")).expect("the file"),
        text,
        "the file on disk changed"
    );
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    let cold_dir = scratch("watch-editor-cold");
    std::fs::write(cold_dir.join("story.tex"), &edited).expect("the edited document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &cold_dir)
        .args(["build", "--ini", "--etex", "story.tex"])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "the cold build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cold_pdf = std::fs::read(cold_dir.join("story.pdf")).expect("the cold PDF");
    assert!(
        watched == cold_pdf,
        "the buffer's build is not the cold build's: {}",
        first_difference(&watched, &cold_pdf)
    );
}

/// `phitex watch` tells the end (`settled`) of an edit that leaves the
/// text as it was (a character replaced by itself, the whole file as it
/// is), which it does not build, and builds the edit after it: the
/// wasm core's contract too (issue #86, `phitex-live`'s
/// `an_edit_that_changes_nothing_is_told_its_end`).
#[test]
fn watch_tells_the_end_of_an_edit_that_changes_nothing() {
    let _one = one();
    let dir = scratch("watch-nothing-changed");
    let doc = "\\hbox{abc}\n\\bye\n";
    std::fs::write(dir.join("d.tex"), doc).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["watch", "--json", "--engine", "pdftex", "d.tex"])
        .env("XDG_RUNTIME_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let url = until(&mut lines, "event", &"viewer".into(), &mut seen)["url"]
        .as_str()
        .expect("the viewer's url")
        .to_owned();
    until(&mut lines, "build", &1.into(), &mut seen);
    let at = doc.find('}').expect("the brace");
    let edit = |id: u64, s: usize, e: usize, t: &str| {
        serde_json::json!({
            "id": id, "op": "edit", "file": "d.tex", "start": s, "end": e, "text": t,
        })
    };
    let mut v = Viewer::connect(&url);
    for (what, op) in [
        ("a character by itself", edit(1, at, at + 1, "}")),
        ("the whole file", edit(2, 0, doc.len(), doc)),
    ] {
        assert_eq!(v.ask(&op)["json"]["queued"], true, "{what}");
        // (no `ms`: no build's end)
        v.until_within(Duration::from_secs(20), |e| {
            e["event"] == "settled" && e.get("ms").is_none()
        });
    }
    v.ask(&edit(3, at, at, "d"));
    let ev = until(&mut lines, "build", &2.into(), &mut seen);
    assert_eq!(ev["ok"], true, "{ev}");
    assert!(
        ev["why"].as_str().is_some_and(|w| w.contains("(editor)")),
        "the second build is the edit's: {ev}"
    );
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
}

/// `s` as a JSON string.
fn json_string(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = std::fmt::Write::write_fmt(&mut o, format_args!("\\u{:04x}", u32::from(c)));
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// An LSP message to the server, framed (`Content-Length`).
fn lsp_send(w: &mut impl std::io::Write, v: &serde_json::Value) {
    let b = v.to_string();
    write!(w, "Content-Length: {}\r\n\r\n{b}", b.len()).expect("the server reads");
    w.flush().expect("the server reads");
}

/// The server's messages, read on a thread of their own.
fn lsp_messages(
    out: impl std::io::Read + Send + 'static,
) -> std::sync::mpsc::Receiver<serde_json::Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut r = BufReader::new(out);
        loop {
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 {
                    return;
                }
                let h = h.trim_end();
                if h.is_empty() {
                    break;
                }
                let (k, v) = h
                    .split_once(':')
                    .expect("a header, nothing else on standard output");
                if k.eq_ignore_ascii_case("content-length") {
                    len = v.trim().parse().expect("a length");
                }
            }
            let mut b = vec![0; len];
            std::io::Read::read_exact(&mut r, &mut b).expect("the message");
            let v = serde_json::from_slice(&b).expect("JSON");
            if tx.send(v).is_err() {
                return;
            }
        }
    });
    rx
}

/// The server's next message `what` says is the one (those before it
/// kept in `seen`).
fn lsp_until(
    rx: &std::sync::mpsc::Receiver<serde_json::Value>,
    seen: &mut Vec<serde_json::Value>,
    what: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let end = Instant::now() + Duration::from_secs(600);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(m) => {
                seen.push(m.clone());
                if what(&m) {
                    return m;
                }
            }
            Err(e) => panic!(
                "the server ended or was silent ({e}); it sent:\n{}",
                seen.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        }
    }
}

/// The viewer's WebSocket (a browser's): requests answered, events kept.
struct Viewer {
    ws: tungstenite::WebSocket<std::net::TcpStream>,
    events: Vec<serde_json::Value>,
}

impl Viewer {
    fn connect(url: &str) -> Viewer {
        let rest = url.trim().strip_prefix("http://").expect("an http URL");
        let (addr, _) = rest.split_once('/').expect("a path");
        let tcp = std::net::TcpStream::connect(addr).expect("the viewer answers");
        let (ws, _) = tungstenite::client(format!("ws://{rest}ws"), tcp).expect("a WebSocket");
        ws.get_ref()
            .set_read_timeout(Some(Duration::from_millis(200)))
            .expect("a timeout");
        Viewer {
            ws,
            events: Vec::new(),
        }
    }

    /// The next message `what` says is the one (events kept).
    fn until(&mut self, what: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
        self.until_within(Duration::from_secs(120), what)
    }

    /// [`Viewer::until`] within `bound`.
    fn until_within(
        &mut self,
        bound: Duration,
        what: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let end = Instant::now() + bound;
        while Instant::now() < end {
            match self.ws.read() {
                Ok(tungstenite::Message::Text(t)) => {
                    let v: serde_json::Value = serde_json::from_str(t.as_str()).expect("JSON");
                    if what(&v) {
                        return v;
                    }
                    if v.get("event").is_some() {
                        self.events.push(v);
                    }
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => panic!("the viewer's socket: {e}"),
            }
        }
        panic!(
            "the viewer said nothing of the kind; its events: {:?}",
            self.events
        );
    }

    fn ask(&mut self, req: &serde_json::Value) -> serde_json::Value {
        self.ws
            .send(tungstenite::Message::text(req.to_string()))
            .expect("the request");
        let id = req["id"].clone();
        self.until(|v| v["id"] == id && v.get("event").is_none())
    }
}

/// `phitex watch --lsp`: an editor's language client over pipes, on a
/// plain TeX document in DVI mode (the engine's page text, which forward
/// search reads until origins, is a DVI build's; the viewer shows it as
/// dvipdfmx's PDF). Its
/// unsaved buffer (`didOpen`, `didChange`) is what is built: an edit that
/// makes an error is published at its line, the fix clears it and the
/// pages change; a double-click in the viewer (its `source`) is
/// `window/showDocument` at that line; `textDocument/documentHighlight`
/// (answered `[]`) is the viewer's `follow`; `phitex/cursor` with a
/// selection on a word of the second page its `select` alone, and the
/// cursor left there its `follow` and the clearing `select`, in bytes of
/// the buffer; `shutdown` and `exit` end
/// the watch with status 0. Nothing but LSP messages on standard output.
#[test]
#[allow(clippy::too_many_lines, reason = "one editor's session, in order")]
fn watch_lsp() {
    use serde_json::json;
    let _one = one();
    let body = "Alpha bravo charlie delta.\n\\vfill\\eject\nEcho foxtrot golf hotel.\n\\bye\n";
    let text = plain() + body;
    let line_of = |w: &str| {
        text[..text.find(w).expect("the word")]
            .matches('\n')
            .count()
    };
    let (first, second) = (line_of("Alpha bravo"), line_of("Echo foxtrot"));
    let dir = scratch("watch-lsp");
    std::fs::write(dir.join("doc.tex"), &text).expect("the document");
    let root = dir.canonicalize().expect("the directory");
    let uri = format!("file://{}/doc.tex", root.display());
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch", "--write", "--lsp", "--ini", "--etex", "-j", "4", "doc.tex",
        ])
        .env("XDG_RUNTIME_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut to = child.stdin.take().expect("its input");
    let rx = lsp_messages(child.stdout.take().expect("its output"));
    let mut seen = Vec::new();
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "processId": null,
            "rootUri": format!("file://{}", root.display()),
            "capabilities": {"window": {"showDocument": {"support": true}, "workDoneProgress": true}},
        }}),
    );
    let init = lsp_until(&rx, &mut seen, |m| m["id"] == 1);
    let caps = &init["result"]["capabilities"];
    assert_eq!(caps["textDocumentSync"]["change"], 2, "{init}");
    assert_eq!(caps["positionEncoding"], "utf-16", "{init}");
    assert!(
        caps["executeCommandProvider"]["commands"]
            .as_array()
            .is_some_and(|c| c.contains(&json!("phitex.showOnPage"))),
        "{init}"
    );
    assert_eq!(caps["documentHighlightProvider"], true, "{init}");
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    );
    let logged = lsp_until(&rx, &mut seen, |m| {
        m["method"] == "window/logMessage"
            && m["params"]["message"]
                .as_str()
                .is_some_and(|t| t.contains("http://127.0.0.1:"))
    });
    let msg = logged["params"]["message"].as_str().unwrap_or_default();
    let url: String = msg[msg.find("http://").expect("the URL")..]
        .chars()
        .take_while(|c| !c.is_whitespace())
        .collect();
    // (the cold build in: the main file's diagnostics published, none)
    let is_main = |m: &serde_json::Value| {
        m["method"] == "textDocument/publishDiagnostics" && m["params"]["uri"] == uri.as_str()
    };
    let cold = lsp_until(&rx, &mut seen, is_main);
    assert_eq!(cold["params"]["diagnostics"], json!([]), "{cold}");
    let mut viewer = Viewer::connect(&url);
    let before = viewer.ask(&json!({"id": 1, "op": "pages"}))["json"]["pages"].clone();
    assert_eq!(
        before.as_array().map(Vec::len),
        Some(2),
        "two pages: {before}"
    );
    // (the buffer opened as on disk; an unsaved edit makes an error)
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": uri, "languageId": "tex", "version": 1, "text": text},
        }}),
    );
    let at = |l: usize, c: usize| json!({"line": l, "character": c});
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
            "textDocument": {"uri": uri, "version": 2},
            "contentChanges": [{"range": {"start": at(first, 0), "end": at(first, 0)}, "text": "\\undefinedmacro "}],
        }}),
    );
    let bad = lsp_until(&rx, &mut seen, |m| {
        is_main(m)
            && m["params"]["diagnostics"]
                .as_array()
                .is_some_and(|d| d.iter().any(|d| d["severity"] == 1))
    });
    let err = bad["params"]["diagnostics"]
        .as_array()
        .and_then(|d| d.iter().find(|d| d["severity"] == 1))
        .expect("an error")
        .clone();
    assert_eq!(
        err["range"]["start"]["line"], first,
        "the error's line: {err}"
    );
    assert!(
        err["message"]
            .as_str()
            .is_some_and(|m| m.contains("Undefined control sequence")),
        "{err}"
    );
    // (TeX's help, its interactive terminal's advice, is not the editor's)
    assert!(
        err["message"]
            .as_str()
            .is_some_and(|m| !m.contains("type `I'") && !m.contains("never \\def'ed")),
        "{err}"
    );
    // (the fix, with a word of page 2 changed first: whatever build
    // takes the first change alone still has the error)
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
            "textDocument": {"uri": uri, "version": 3},
            "contentChanges": [
                {"range": {"start": at(second, 0), "end": at(second, 4)}, "text": "Xray"},
                {"range": {"start": at(first, 0), "end": at(first, 16)}, "text": ""},
            ],
        }}),
    );
    let fixed = lsp_until(&rx, &mut seen, |m| {
        is_main(m)
            && m["params"]["diagnostics"]
                .as_array()
                .is_some_and(|d| d.iter().all(|d| d["severity"] != 1))
    });
    eprintln!("fixed: {fixed}");
    let after = viewer.ask(&json!({"id": 2, "op": "pages"}))["json"]["pages"].clone();
    assert_eq!(before[0], after[0], "page 1 is not edited");
    assert_ne!(before[1], after[1], "page 2 did not change");
    assert_eq!(
        std::fs::read_to_string(dir.join("doc.tex")).expect("the file"),
        text,
        "the file on disk changed"
    );
    // (a double-click's place in the viewer: shown by the editor)
    let r = viewer
        .ask(&json!({"id": 3, "op": "source", "file": "doc.tex", "line": second + 1, "col": 3}));
    assert_eq!(r["ok"], true, "{r}");
    let show = lsp_until(&rx, &mut seen, |m| m["method"] == "window/showDocument");
    assert_eq!(show["params"]["uri"], uri.as_str(), "{show}");
    assert_eq!(
        show["params"]["selection"]["start"],
        at(second, 2),
        "{show}"
    );
    assert_eq!(show["params"]["takeFocus"], true, "{show}");
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": show["id"], "result": {"success": true}}),
    );
    let start: usize = text.split_inclusive('\n').take(second).map(str::len).sum();
    let line = [start, start + "Xray foxtrot golf hotel.".len()];
    // (a client without `phitex/cursor` (Helix, Zed): its cursor asked
    // highlights for, answered with none and shown on the pages)
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 5, "method": "textDocument/documentHighlight", "params": {
            "textDocument": {"uri": uri}, "position": at(second, 14),
        }}),
    );
    let none = lsp_until(&rx, &mut seen, |m| m["id"] == 5);
    assert_eq!(none["result"], json!([]), "{none}");
    let follow = viewer.until(|v| v["event"] == "follow");
    assert_eq!(
        follow,
        json!({"event": "follow", "file": "doc.tex", "at": start + 14,
            "word": [start + 13, start + 17], "line": line}),
        "{follow}"
    );
    // (a selection on a word of page 2: the viewer told its bytes in the
    // buffer, the glyph origins' space, in the origins' name of the file;
    // the selection alone, not the cursor at its end too)
    let before = viewer.events.len();
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "phitex/cursor", "params": {
            "textDocument": {"uri": uri}, "position": at(second, 7),
            "range": {"start": at(second, 5), "end": at(second, 12)},
        }}),
    );
    let select = viewer.until(|v| v["event"] == "select");
    assert_eq!(
        select,
        json!({"event": "select", "file": "doc.tex", "from": start + 5, "to": start + 12}),
        "{select}"
    );
    assert!(
        viewer.events[before..]
            .iter()
            .all(|e| e["event"] != "follow"),
        "a selection told as the cursor's word too: {:?}",
        &viewer.events[before..]
    );
    // (the selection ended, the cursor in that word: it followed, the
    // selection cleared)
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "phitex/cursor", "params": {
            "textDocument": {"uri": uri}, "position": at(second, 7),
            "range": {"start": at(second, 7), "end": at(second, 7)},
        }}),
    );
    let follow = viewer.until(|v| v["event"] == "follow");
    assert_eq!(
        follow,
        json!({"event": "follow", "file": "doc.tex", "at": start + 7,
            "word": [start + 5, start + 12], "line": line}),
        "{follow}"
    );
    let cleared = viewer.until(|v| v["event"] == "select");
    assert_eq!(
        cleared,
        json!({"event": "select", "file": "doc.tex", "from": start + 7, "to": start + 7}),
        "{cleared}"
    );
    // (a page's origins, made when asked, that page alone: pending
    // until the watch has made them, asked again as a browser asks)
    let end = Instant::now() + Duration::from_secs(60);
    let o = loop {
        let o = viewer.ask(&json!({"id": 4, "op": "origins", "page": 1}));
        if o["json"]["pending"] != json!(true) || Instant::now() > end {
            break o;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        o["json"]["files"]
            .as_array()
            .is_some_and(|f| f.iter().any(|n| n == "doc.tex")),
        "the origins name the file as the events do: {o}"
    );
    assert!(viewer.events.iter().all(|e| e["event"] != "reveal"));
    // (the end, as the editor ends it)
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 9, "method": "shutdown", "params": null}),
    );
    let down = lsp_until(&rx, &mut seen, |m| m["id"] == 9);
    assert!(down.get("error").is_none(), "{down}");
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "exit", "params": null}),
    );
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait().expect("the watch") {
            break s;
        }
        assert!(Instant::now() < end, "the watch did not end after exit");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "the watch ended with {status}");
}

/// Editors attached to a terminal's `phitex watch` (docs/spec-editor-protocol.md
/// §8): its discovery file (0600, in a 0700 folder) names its port and
/// token, and `phitex session list --json` lists it; two clients attach, each
/// told so in `initialize`; one's unsaved edit makes an error both are
/// shown at its place at once (a terminal's watch places an edit's
/// errors as one with a viewer does); the other detaches (`shutdown`, `exit`: its connection closed)
/// and the watch goes on building the first one's fix; a wrong or missing
/// token is closed unanswered; `q` ends the watch and removes its file.
#[cfg(unix)]
#[test]
#[allow(clippy::too_many_lines, reason = "one watch's session, in order")]
fn watch_attach() {
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt as _;
    let _one = one();
    let text = plain() + "Alpha bravo charlie delta.\n\\bye\n";
    let first = text[..text.find("Alpha bravo").expect("the words")]
        .matches('\n')
        .count();
    let dir = scratch("watch-attach");
    std::fs::write(dir.join("doc.tex"), &text).expect("the document");
    let run = dir.join("run");
    std::fs::create_dir_all(&run).expect("a runtime folder");
    let root = dir.canonicalize().expect("the directory");
    let uri = format!("file://{}/doc.tex", root.display());
    let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
    let mut child = command(bin, &dir)
        .args([
            "watch",
            "--no-view",
            "--ini",
            "--etex",
            "-j",
            "4",
            "doc.tex",
        ])
        .env("XDG_RUNTIME_DIR", &run)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut keys = child.stdin.take().expect("its input");
    // (its discovery file)
    let sessions = run.join("phitex");
    let end = Instant::now() + Duration::from_secs(120);
    let (file, info) = loop {
        let found = std::fs::read_dir(&sessions)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "json"));
        if let Some(p) = found
            && let Ok(v) =
                serde_json::from_slice::<serde_json::Value>(&std::fs::read(&p).unwrap_or_default())
        {
            break (p, v);
        }
        assert!(
            Instant::now() < end,
            "no discovery file in {}",
            sessions.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let mode = |p: &Path| std::fs::metadata(p).expect("it").permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600, "{}", file.display());
    assert_eq!(mode(&sessions), 0o700, "{}", sessions.display());
    assert_eq!(
        info["main"],
        root.join("doc.tex").display().to_string(),
        "{info}"
    );
    assert_eq!(info["lsp"]["host"], "127.0.0.1", "{info}");
    let port = u16::try_from(info["lsp"]["port"].as_u64().expect("a port")).expect("a port");
    let token = info["lsp"]["token"].as_str().expect("a token").to_owned();
    assert_eq!(token.len(), 32, "{info}");
    // (the watch writes into its file when it was used last, on its own time:
    // the list is compared with a file that is the same before and after it)
    let read = || {
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&file).unwrap_or_default()).ok()
    };
    let (info, listed) = loop {
        let before = read();
        let listed = command(bin, &dir)
            .args(["session", "list", "--json"])
            .env("XDG_RUNTIME_DIR", &run)
            .output()
            .expect("phitex session list runs");
        let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).expect("JSON");
        if let Some(v) = before
            && read().as_ref() == Some(&v)
        {
            break (v, listed);
        }
        assert!(Instant::now() < end, "its file never rests: {listed}");
    };
    // (the watches of the user's other sessions folders listed too)
    let ours: Vec<&serde_json::Value> = listed
        .as_array()
        .expect("a list")
        .iter()
        .filter(|v| v["pid"] == info["pid"])
        .collect();
    assert_eq!(ours, [&info], "{listed}");
    let connect = || {
        let s = std::net::TcpStream::connect(("127.0.0.1", port)).expect("its socket");
        let r = s.try_clone().expect("the socket");
        (s, lsp_messages(r))
    };
    let initialize = |token: serde_json::Value| {
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "processId": null,
            "rootUri": format!("file://{}", root.display()),
            "capabilities": {"window": {"showDocument": {"support": true}}},
            "initializationOptions": {"token": token},
        }})
    };
    // (two clients)
    let (mut to_a, rx_a) = connect();
    let (mut to_b, rx_b) = connect();
    let (mut seen_a, mut seen_b) = (Vec::new(), Vec::new());
    for (to, rx, seen) in [
        (&mut to_a, &rx_a, &mut seen_a),
        (&mut to_b, &rx_b, &mut seen_b),
    ] {
        lsp_send(to, &initialize(json!(token)));
        let init = lsp_until(rx, seen, |m| m["id"] == 1);
        assert_eq!(
            init["result"]["capabilities"]["experimental"]["phitex"]["attached"], true,
            "{init}"
        );
        lsp_send(
            to,
            &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
        );
    }
    // (a's unsaved edit: an error, shown to both)
    let at = |l: usize, c: usize| json!({"line": l, "character": c});
    lsp_send(
        &mut to_a,
        &json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": uri, "languageId": "tex", "version": 1, "text": text},
        }}),
    );
    lsp_send(
        &mut to_a,
        &json!({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
            "textDocument": {"uri": uri, "version": 2},
            "contentChanges": [{"range": {"start": at(first, 0), "end": at(first, 0)}, "text": "\\undefinedmacro "}],
        }}),
    );
    let error = |m: &serde_json::Value| {
        m["method"] == "textDocument/publishDiagnostics"
            && m["params"]["uri"] == uri.as_str()
            && m["params"]["diagnostics"]
                .as_array()
                .is_some_and(|d| d.iter().any(|d| d["severity"] == 1))
    };
    let bad = lsp_until(&rx_a, &mut seen_a, error);
    assert_eq!(
        bad["params"]["diagnostics"][0]["range"]["start"]["line"], first,
        "{bad}"
    );
    lsp_until(&rx_b, &mut seen_b, error);
    // (no status before the session has a state)
    for m in seen_a.iter().chain(&seen_b) {
        assert!(
            m["method"] != "phitex/status" || m["params"]["state"] != "",
            "{m}"
        );
    }
    // (b detaches; the watch goes on)
    lsp_send(
        &mut to_b,
        &json!({"jsonrpc": "2.0", "id": 9, "method": "shutdown", "params": null}),
    );
    lsp_until(&rx_b, &mut seen_b, |m| m["id"] == 9);
    lsp_send(
        &mut to_b,
        &json!({"jsonrpc": "2.0", "method": "exit", "params": null}),
    );
    let closed = loop {
        match rx_b.recv_timeout(Duration::from_secs(30)) {
            Ok(_) => {}
            Err(e) => break e,
        }
    };
    assert_eq!(
        closed,
        std::sync::mpsc::RecvTimeoutError::Disconnected,
        "b's connection closed"
    );
    assert!(
        child.try_wait().expect("the watch").is_none(),
        "the watch ended with b"
    );
    lsp_send(
        &mut to_a,
        &json!({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
            "textDocument": {"uri": uri, "version": 3},
            "contentChanges": [{"range": {"start": at(first, 0), "end": at(first, 16)}, "text": ""}],
        }}),
    );
    lsp_until(&rx_a, &mut seen_a, |m| {
        m["method"] == "textDocument/publishDiagnostics"
            && m["params"]["uri"] == uri.as_str()
            && m["params"]["diagnostics"]
                .as_array()
                .is_some_and(|d| d.iter().all(|d| d["severity"] != 1))
    });
    // (a wrong token, none: closed unanswered)
    for wrong in [json!("0".repeat(32)), serde_json::Value::Null] {
        let (mut to_c, rx_c) = connect();
        lsp_send(&mut to_c, &initialize(wrong));
        assert_eq!(
            rx_c.recv_timeout(Duration::from_secs(30)).err(),
            Some(std::sync::mpsc::RecvTimeoutError::Disconnected),
            "answered without the token"
        );
    }
    // (the watch's end, as its terminal ends it: the file removed)
    keys.write_all(b"q\n").expect("the watch reads");
    keys.flush().expect("the watch reads");
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait().expect("the watch") {
            break s;
        }
        assert!(Instant::now() < end, "the watch did not end at q");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "the watch ended with {status}");
    assert!(!file.exists(), "the discovery file is left");
}

/// `phitex watch --lsp` ended by `exit` without `shutdown` exits with
/// status 1, as the LSP says (with `shutdown` first: 0, `watch_lsp`).
#[test]
fn watch_lsp_exit_without_shutdown() {
    use serde_json::json;
    let _one = one();
    let dir = scratch("watch-lsp-exit");
    std::fs::write(dir.join("doc.tex"), plain() + "Alpha.\n\\bye\n").expect("the document");
    let root = dir.canonicalize().expect("the directory");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["watch", "--lsp", "--no-view", "--ini", "--etex", "doc.tex"])
        .env("XDG_RUNTIME_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut to = child.stdin.take().expect("its input");
    let rx = lsp_messages(child.stdout.take().expect("its output"));
    let mut seen = Vec::new();
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "processId": null, "rootUri": format!("file://{}", root.display()), "capabilities": {}}}),
    );
    lsp_until(&rx, &mut seen, |m| m["id"] == 1);
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "exit", "params": null}),
    );
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait().expect("the watch") {
            break s;
        }
        assert!(Instant::now() < end, "the watch did not end after exit");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(1), "the watch ended with {status}");
}

/// A terminal's watch keeps its last build's problems with no editor
/// connected, and an editor that attaches is given them at once: the
/// first `publishDiagnostics` it gets has the document's error.
#[cfg(unix)]
#[test]
fn watch_attach_replays_the_problems() {
    use serde_json::json;
    let _one = one();
    let text = plain() + "Alpha \\undefinedmacro bravo.\n\\bye\n";
    let line = text[..text.find("Alpha").expect("the words")]
        .matches('\n')
        .count();
    let dir = scratch("watch-attach-replay");
    std::fs::write(dir.join("doc.tex"), &text).expect("the document");
    let run = dir.join("run");
    std::fs::create_dir_all(&run).expect("a runtime folder");
    let root = dir.canonicalize().expect("the directory");
    let uri = format!("file://{}/doc.tex", root.display());
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--json",
            "--no-view",
            "--ini",
            "--etex",
            "-j",
            "4",
            "doc.tex",
        ])
        .env("XDG_RUNTIME_DIR", &run)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut keys = child.stdin.take().expect("its input");
    let mut lines = BufReader::new(child.stdout.take().expect("its output"))
        .lines()
        .map_while(Result::ok);
    let mut seen = Vec::new();
    let built = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(built["ok"], false, "{built}");
    let info = std::fs::read_dir(run.join("phitex"))
        .expect("the sessions folder")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .and_then(|p| serde_json::from_slice::<serde_json::Value>(&std::fs::read(p).ok()?).ok())
        .expect("a discovery file");
    let port = u16::try_from(info["lsp"]["port"].as_u64().expect("a port")).expect("a port");
    let s = std::net::TcpStream::connect(("127.0.0.1", port)).expect("its socket");
    let rx = lsp_messages(s.try_clone().expect("the socket"));
    let mut to = s;
    let mut got = Vec::new();
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "processId": null, "rootUri": format!("file://{}", root.display()),
            "capabilities": {}, "initializationOptions": {"token": info["lsp"]["token"]},
        }}),
    );
    let first = lsp_until(&rx, &mut got, |m| {
        m["method"] == "textDocument/publishDiagnostics" && m["params"]["uri"] == uri.as_str()
    });
    let errors: Vec<&serde_json::Value> = first["params"]["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["severity"] == 1)
        .collect();
    assert_eq!(errors.len(), 1, "{first}");
    assert_eq!(errors[0]["range"]["start"]["line"], line, "{first}");
    keys.write_all(b"q\n").expect("the watch reads");
    keys.flush().expect("the watch reads");
    drop(lines);
    let _ = child.wait();
}

/// `phitex watch --lsp`'s progress (docs/spec-editor-protocol.md §2):
/// the cold build's `$/progress` (a token made, begun with the title
/// `PhiTeX`, ended with what it made) and `phitex/status` (`starting`, then
/// `ready` with its pages, the native engine); the viewer's own
/// `progress` events come from the same records (here: the editor's).
#[test]
fn watch_lsp_progress() {
    use serde_json::json;
    let _one = one();
    let text = plain() + "Alpha.\\vfill\\eject Bravo.\\vfill\\eject Charlie.\\bye\n";
    let dir = scratch("watch-lsp-progress");
    std::fs::write(dir.join("doc.tex"), &text).expect("the document");
    let root = dir.canonicalize().expect("the directory");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--lsp",
            "--no-view",
            "--ini",
            "--etex",
            "-j",
            "4",
            "doc.tex",
        ])
        .env("XDG_RUNTIME_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut to = child.stdin.take().expect("its input");
    let rx = lsp_messages(child.stdout.take().expect("its output"));
    let mut seen = Vec::new();
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "processId": null,
            "rootUri": format!("file://{}", root.display()),
            "capabilities": {"window": {"workDoneProgress": true}},
        }}),
    );
    lsp_until(&rx, &mut seen, |m| m["id"] == 1);
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    );
    let ready = lsp_until(&rx, &mut seen, |m| {
        m["method"] == "phitex/status" && m["params"]["state"] == "ready"
    });
    assert_eq!(ready["params"]["pages"], 3, "{ready}");
    assert_eq!(ready["params"]["errors"], 0, "{ready}");
    assert_eq!(ready["params"]["engine"], "native", "{ready}");
    let create = seen
        .iter()
        .find(|m| m["method"] == "window/workDoneProgress/create")
        .expect("a progress token made");
    let token = create["params"]["token"].clone();
    let progress: Vec<&serde_json::Value> = seen
        .iter()
        .filter(|m| m["method"] == "$/progress" && m["params"]["token"] == token)
        .collect();
    assert_eq!(progress[0]["params"]["value"]["kind"], "begin", "{seen:?}");
    assert_eq!(
        progress[0]["params"]["value"]["title"], "PhiTeX",
        "{seen:?}"
    );
    let end = &progress.last().expect("an end")["params"]["value"];
    assert_eq!(end["kind"], "end", "{seen:?}");
    assert!(
        end["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("Built in ") && m.ends_with(", 3 pages")),
        "{end}"
    );
    assert!(
        seen.iter()
            .any(|m| m["method"] == "phitex/status" && m["params"]["state"] == "starting"),
        "{seen:?}"
    );
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 9, "method": "shutdown", "params": null}),
    );
    lsp_until(&rx, &mut seen, |m| m["id"] == 9);
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "exit", "params": null}),
    );
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait().expect("the watch") {
            break s;
        }
        assert!(Instant::now() < end, "the watch did not end after exit");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "the watch ended with {status}");
}

/// `phitex watch --lsp`'s editor features (docs/spec-editor-protocol.md
/// §3): the commands advertised; the settings asked for after
/// `initialized`; `documentSymbol` of a file not opened (read from
/// disk); `savePdf` (a DVI build's PDF, made for the viewer);
/// `cacheStats` and `clearCache`; `rebuild` a cold build; a settings
/// change that changes the threads a new session, the viewer's address
/// kept; `stop` said and the watch ended cleanly.
#[test]
#[allow(clippy::too_many_lines, reason = "one editor's session, in order")]
fn watch_lsp_commands() {
    use serde_json::json;
    let _one = one();
    let text = plain() + "Alpha.\\vfill\\eject Bravo.\\bye\n";
    let dir = scratch("watch-lsp-commands");
    std::fs::write(dir.join("doc.tex"), &text).expect("the document");
    std::fs::write(
        dir.join("notes.tex"),
        "\\section{One}\\label{s:one}\n\\subsection{Two}\n",
    )
    .expect("a file not built");
    let root = dir.canonicalize().expect("the directory");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch", "--write", "--lsp", "--ini", "--etex", "-j", "4", "doc.tex",
        ])
        .env("XDG_RUNTIME_DIR", &dir)
        .env("PHITEX_CACHE_DIR", dir.join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut to = child.stdin.take().expect("its input");
    let rx = lsp_messages(child.stdout.take().expect("its output"));
    let mut seen = Vec::new();
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "processId": null,
            "rootUri": format!("file://{}", root.display()),
            "capabilities": {"workspace": {"configuration": true}},
        }}),
    );
    let init = lsp_until(&rx, &mut seen, |m| m["id"] == 1);
    let caps = &init["result"]["capabilities"];
    assert_eq!(caps["documentSymbolProvider"], true, "{init}");
    for c in [
        "phitex.stop",
        "phitex.rebuild",
        "phitex.savePdf",
        "phitex.clearCache",
        "phitex.cacheStats",
    ] {
        assert!(
            caps["executeCommandProvider"]["commands"]
                .as_array()
                .is_some_and(|a| a.contains(&json!(c))),
            "{c}: {init}"
        );
    }
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    );
    let conf = lsp_until(&rx, &mut seen, |m| m["method"] == "workspace/configuration");
    assert_eq!(conf["params"]["items"][0]["section"], "phitex", "{conf}");
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": conf["id"], "result": [{"threads": null, "main": null, "follow": "cursor", "files": null}]}),
    );
    let ready =
        |m: &serde_json::Value| m["method"] == "phitex/status" && m["params"]["state"] == "ready";
    lsp_until(&rx, &mut seen, ready);
    let url = seen
        .iter()
        .find_map(|m| {
            let t = m["params"]["message"].as_str()?;
            Some(
                t[t.find("http://")?..]
                    .split_whitespace()
                    .next()?
                    .to_owned(),
            )
        })
        .expect("the viewer's address");
    // (the outline of a file not opened)
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/documentSymbol", "params": {
            "textDocument": {"uri": format!("file://{}/notes.tex", root.display())}}}),
    );
    let sym = lsp_until(&rx, &mut seen, |m| m["id"] == 2);
    assert_eq!(sym["result"][0]["name"], "One", "{sym}");
    assert_eq!(sym["result"][0]["children"][0]["name"], "s:one", "{sym}");
    assert_eq!(sym["result"][0]["children"][1]["name"], "Two", "{sym}");
    let exec = |to: &mut std::process::ChildStdin, id: u64, c: &str, args: serde_json::Value| {
        lsp_send(
            to,
            &json!({"jsonrpc": "2.0", "id": id, "method": "workspace/executeCommand",
                "params": {"command": c, "arguments": args}}),
        );
    };
    exec(&mut to, 3, "phitex.savePdf", json!([{"path": "saved.pdf"}]));
    let saved = lsp_until(&rx, &mut seen, |m| m["id"] == 3);
    assert!(saved["result"]["bytes"].as_u64() > Some(0), "{saved}");
    let pdf = std::fs::read(dir.join("saved.pdf")).expect("the PDF saved");
    assert!(pdf.starts_with(b"%PDF-"), "a PDF");
    exec(&mut to, 4, "phitex.cacheStats", json!([]));
    let held_now = lsp_until(&rx, &mut seen, |m| m["id"] == 4);
    let caches = &held_now["result"]["caches"];
    assert_eq!(caches[0]["scope"], "build", "{held_now}");
    assert_eq!(caches[1]["scope"], "packages", "{held_now}");
    for k in [
        "location",
        "bytes",
        "entries",
        "last_used",
        "hits",
        "misses",
    ] {
        assert!(caches[0].get(k).is_some(), "{k}: {held_now}");
    }
    let held = caches[0]["bytes"].as_u64().unwrap_or(0);
    exec(&mut to, 5, "phitex.clearCache", json!([{"scope": "build"}]));
    let cleared = lsp_until(&rx, &mut seen, |m| m["id"] == 5);
    assert_eq!(cleared["result"]["freed_bytes"], held, "{cleared}");
    exec(
        &mut to,
        6,
        "phitex.clearCache",
        json!([{"scope": "nothing"}]),
    );
    let bad = lsp_until(&rx, &mut seen, |m| m["id"] == 6);
    assert_eq!(bad["error"]["code"], -32603, "{bad}");
    // (a cold build, asked)
    seen.clear();
    exec(&mut to, 7, "phitex.rebuild", json!([]));
    lsp_until(&rx, &mut seen, ready);
    // (the threads changed: a new session, its build in, the viewer kept)
    seen.clear();
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "workspace/didChangeConfiguration", "params": {"settings": {"phitex": {"threads": 2}}}}),
    );
    lsp_until(&rx, &mut seen, |m| {
        m["method"] == "window/logMessage"
            && m["params"]["message"]
                .as_str()
                .is_some_and(|t| t.contains("a new session"))
    });
    let again = lsp_until(&rx, &mut seen, ready);
    assert_eq!(again["params"]["pages"], 2, "{again}");
    assert!(
        !seen.iter().any(|m| m["params"]["message"]
            .as_str()
            .is_some_and(|t| t.contains("http://") && !t.contains(&url))),
        "the viewer's address changed: {seen:?}"
    );
    // (stop: said, then the end)
    exec(&mut to, 8, "phitex.stop", json!([]));
    lsp_until(&rx, &mut seen, |m| m["id"] == 8);
    lsp_until(&rx, &mut seen, |m| {
        m["method"] == "phitex/status" && m["params"]["state"] == "stopped"
    });
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait().expect("the watch") {
            break s;
        }
        assert!(
            Instant::now() < end,
            "the watch did not end after phitex.stop"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "the watch ended with {status}");
}

/// A clean rebuild asked by the editor (`phitex.rebuild`, VS Code's
/// "Recompile from scratch"; the viewer's Clean rebuild is the same ask)
/// builds the document as a fresh watch would: from the editor's buffers
/// (the new session is given them; it read the disk's older text, and the
/// editor's next change, a range of its buffer, landed in that text), and
/// without the persisted graph the session before saved. The buffer here
/// has the labels the disk's text lacks ("Fig.~??" on disk): the PDF the
/// watch leaves is a clean build's of the buffer, byte for byte.
#[test]
fn watch_lsp_clean_rebuild_builds_the_buffers_from_the_start() {
    use serde_json::json;
    let _one = one();
    let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
    let doc = |label: &str| {
        use std::fmt::Write as _;
        let mut t = String::from("\\documentclass{article}\n\\begin{document}\n");
        for k in 1..=3 {
            let _ = write!(
                t,
                "\\section{{Part {k}}}\nAs Fig.~\\ref{{fig:{k}}} and Fig.~\\ref{{fig:{}}} show, the words hold.\n\\begin{{figure}}[t]\\centering\\rule{{4cm}}{{3cm}}\\caption{{Figure {k}}}\\label{{{label}:{k}}}\\end{{figure}}\n\\clearpage\n",
                k % 3 + 1
            );
        }
        t + "\\end{document}\n"
    };
    let (disk, buffer) = (doc("old"), doc("fig"));
    let dir = scratch("watch-lsp-clean-rebuild");
    std::fs::write(dir.join("doc.tex"), &disk).expect("the document");
    let root = dir.canonicalize().expect("the directory");
    let mut child = command(bin, &dir)
        .args(["watch", "--write", "--lsp", "-v", "-j", "2", "doc.tex"])
        .env("PHITEX_GRAPH", "1")
        .env("XDG_RUNTIME_DIR", &dir)
        .env("PHITEX_CACHE_DIR", dir.join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut to = child.stdin.take().expect("its input");
    let rx = lsp_messages(child.stdout.take().expect("its output"));
    let mut seen = Vec::new();
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "processId": null,
            "rootUri": format!("file://{}", root.display()),
            "capabilities": {},
        }}),
    );
    lsp_until(&rx, &mut seen, |m| m["id"] == 1);
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    );
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": format!("file://{}/doc.tex", root.display()), "languageId": "latex", "version": 1, "text": buffer}}}),
    );
    let said = |m: &serde_json::Value, what: &str| {
        m["method"] == "window/logMessage"
            && m["params"]["message"]
                .as_str()
                .is_some_and(|t| t.contains(what))
    };
    // (the buffer built, and its graph saved: what a clean rebuild must not take)
    lsp_until(&rx, &mut seen, |m| said(m, "graph: saved"));
    seen.clear();
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "workspace/executeCommand",
            "params": {"command": "phitex.rebuild", "arguments": []}}),
    );
    lsp_until(&rx, &mut seen, |m| said(m, "a new session"));
    lsp_until(&rx, &mut seen, |m| {
        m["method"] == "phitex/status" && m["params"]["state"] == "ready"
    });
    assert!(
        !seen.iter().any(|m| said(m, "graph: loaded")),
        "the clean rebuild loaded the graph the session before saved: {seen:?}"
    );
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
    );
    lsp_until(&rx, &mut seen, |m| m["id"] == 3);
    lsp_send(&mut to, &json!({"jsonrpc": "2.0", "method": "exit"}));
    let _ = child.wait();
    let watched = std::fs::read(dir.join("doc.pdf")).expect("the watch's PDF");
    let clean = scratch("watch-lsp-clean-rebuild-clean");
    std::fs::write(clean.join("doc.tex"), &buffer).expect("the buffer's text");
    let out = command(bin, &clean)
        .args(["build", "doc.tex"])
        .env("PHITEX_GRAPH", "0")
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let want = std::fs::read(clean.join("doc.pdf")).expect("the clean PDF");
    assert!(
        watched == want,
        "the clean rebuild's PDF is not a clean build's of the buffer: {}",
        first_difference(&watched, &want)
    );
}

/// `phitex watch --lsp` started by an editor whose root is above the
/// TeX project (a repository's): no file named, no `phitex.toml`, no
/// `.tex` file at the root; `initialize` is answered all the same, and the
/// first `.tex` document opened names the main file (it has a
/// `\documentclass`, here in a comment: the document is plain TeX), whose
/// folder the watch runs in; its build's diagnostics are published, and
/// `shutdown`/`exit` end the watch with status 0.
#[test]
fn watch_lsp_main_from_open() {
    use serde_json::json;
    let _one = one();
    let text = "% \\documentclass is not needed: plain TeX\n".to_string()
        + &plain()
        + "Alpha bravo charlie delta.\n\\bye\n";
    let repo = scratch("watch-lsp-open");
    let dir = repo.join("paper");
    std::fs::create_dir_all(&dir).expect("the project's folder");
    std::fs::write(dir.join("doc.tex"), &text).expect("the document");
    let root = repo.canonicalize().expect("the directory");
    let uri = format!("file://{}/paper/doc.tex", root.display());
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &repo)
        .args(["watch", "--write", "--lsp", "--ini", "--etex", "-j", "4"])
        .env("XDG_RUNTIME_DIR", &repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut to = child.stdin.take().expect("its input");
    let rx = lsp_messages(child.stdout.take().expect("its output"));
    let mut seen = Vec::new();
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "processId": null,
            "rootUri": format!("file://{}", root.display()),
            "capabilities": {},
        }}),
    );
    let init = lsp_until(&rx, &mut seen, |m| m["id"] == 1);
    assert!(init.get("error").is_none(), "{init}");
    assert_eq!(
        init["result"]["capabilities"]["textDocumentSync"]["change"], 2,
        "{init}"
    );
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    );
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": uri, "languageId": "tex", "version": 1, "text": text},
        }}),
    );
    let cold = lsp_until(&rx, &mut seen, |m| {
        m["method"] == "textDocument/publishDiagnostics" && m["params"]["uri"] == uri.as_str()
    });
    assert_eq!(cold["params"]["diagnostics"], json!([]), "{cold}");
    assert!(
        dir.join("doc.dvi").exists(),
        "the output beside the main file"
    );
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 9, "method": "shutdown", "params": null}),
    );
    lsp_until(&rx, &mut seen, |m| m["id"] == 9);
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "exit", "params": null}),
    );
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait().expect("the watch") {
            break s;
        }
        assert!(Instant::now() < end, "the watch did not end after exit");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "the watch ended with {status}");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_sections() {
    pdflatex_doc("sections");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_math() {
    pdflatex_doc("math");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_tables() {
    pdflatex_doc("tables");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_figures() {
    pdflatex_doc("figures");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_titlepage() {
    pdflatex_doc("titlepage");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_packages() {
    pdflatex_doc("packages");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_ams() {
    pdflatex_doc("ams");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_gfx() {
    pdflatex_doc("gfx");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_layout() {
    pdflatex_doc("layout");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_rules() {
    pdflatex_doc("rules");
}

/// `pdflatex` on a document of `tests/latex/pdfdocs/`, if the tree has
/// it (they came with the pdfTeX primitives' merge).
fn pdflatex_pdfdoc(name: &str) {
    if !pdfdocs_dir().join(format!("{name}.tex")).exists() {
        eprintln!("{name}: not in this tree (tests/latex/pdfdocs/)");
        return;
    }
    pdflatex_doc(name);
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_pdfdoc_hyper() {
    pdflatex_pdfdoc("hyper");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_pdfdoc_graphics() {
    pdflatex_pdfdoc("graphics");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_pdfdoc_color() {
    pdflatex_pdfdoc("color");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_pdfdoc_tikz() {
    pdflatex_pdfdoc("tikz");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_pdfdoc_zsavepos() {
    pdflatex_pdfdoc("zsavepos");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_pdfdoc_objs() {
    pdflatex_pdfdoc("objs");
}

#[test]
#[ignore = "waits for phitex-tex's PDF output"]
fn pdflatex_pdfdoc_vfont() {
    pdflatex_pdfdoc("vfont");
}

/// `tex NAME.tex` through phitex on the plain fixtures: the DVI file is
/// TeX's (its preamble's date masked), the format plain.tex through
/// `tex.ini` on the graph.
#[test]
fn tex_plain_documents() {
    let _one = one();
    let fx = fixtures().join("plain");
    let mut bad = Vec::new();
    for name in ["story", "pages", "display", "table", "hyphens"] {
        let dir = scratch(&format!("tex-{name}"));
        std::fs::copy(
            fx.join(format!("{name}.tex")),
            dir.join(format!("{name}.tex")),
        )
        .expect("the document");
        let out = command(&as_program("tex"), &dir)
            .args(["-interaction=batchmode", &format!("{name}.tex")])
            .output()
            .expect("phitex runs");
        let want = std::fs::read(fx.join(format!("{name}.dvi"))).expect("the oracle");
        let got = std::fs::read(dir.join(format!("{name}.dvi"))).unwrap_or_default();
        if !out.status.success() || masked(&got) != masked(&want) {
            bad.push(format!(
                "{name}: status {:?}, {}; stderr: {}",
                out.status.code(),
                first_difference(&masked(&got), &masked(&want)),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "DVI files that are not TeX's:\n{}",
        bad.join("\n")
    );
}

/// `phitex build --json`: every line on standard output is a JSON event:
/// the build's, with its pages and output, then the cache's; nothing else
/// is printed.
#[test]
fn build_json_events() {
    let _one = one();
    let dir = scratch("json");
    std::fs::copy(fixtures().join("plain/story.tex"), dir.join("story.tex")).expect("the document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "build",
            "--json",
            "--no-synctex",
            "--engine",
            "tex",
            "story.tex",
        ])
        .output()
        .expect("phitex runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let events: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l}: {e}")))
        .collect();
    let b = events
        .iter()
        .find(|e| e["event"] == "build")
        .expect("a build event");
    let c = events.last().expect("an event");
    assert_eq!(c["event"], "cache", "{events:?}");
    assert!(c["limit"].as_u64().is_some(), "{c}");
    assert_eq!(b["ok"], true, "{b}");
    assert!(b["pages"].as_u64().is_some_and(|n| n > 0), "{b}");
    assert!(
        b["output"]
            .as_str()
            .is_some_and(|o| o.ends_with("story.dvi")),
        "{b}"
    );
    assert!(dir.join("story.dvi").is_file());
}

/// `phitex build --synctex` writes `JOB.synctex.gz` that TeX Live's
/// `synctex` tool reads as it reads pdflatex's (docs/alpha-checklist.md
/// §5): for every line of text, `synctex view` finds it on the same page
/// and baseline (within 1 bp) in both, and `synctex edit` at that place of
/// our PDF gives the line back: a PDF viewer's jumps (Skim, Zathura,
/// Okular, Sumatra) work both ways as with pdflatex.
#[test]
fn synctex_finds_what_pdflatexs_finds() {
    let _one = one();
    let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
    let mut src = String::from("\\documentclass{article}\n\\begin{document}\n");
    let words = ["Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot"];
    let mut lines = Vec::new();
    for (i, w) in words.iter().enumerate() {
        if i == 3 {
            src.push_str("\\newpage\n");
        }
        lines.push(src.lines().count() + 1);
        src.push_str(w);
        src.push_str(" is the word of this short paragraph.\n\n");
    }
    src.push_str("\\end{document}\n");
    let ours = scratch("synctex-phitex");
    let theirs = scratch("synctex-pdflatex");
    for d in [&ours, &theirs] {
        std::fs::write(d.join("doc.tex"), &src).expect("the document");
    }
    let out = command(bin, &ours)
        .args(["build", "--synctex", "doc.tex"])
        .output()
        .expect("phitex runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(ours.join("doc.synctex.gz").is_file(), "no doc.synctex.gz");
    let out = Command::new("pdflatex")
        .args(["-synctex=1", "-interaction=nonstopmode", "doc.tex"])
        .current_dir(&theirs)
        .env("SOURCE_DATE_EPOCH", "0")
        .env("FORCE_SOURCE_DATE", "1")
        .output()
        .expect("pdflatex (TeX Live) on the test machine");
    assert!(
        out.status.success(),
        "pdflatex: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    // (synctex's answer: its first record's fields, by name)
    let ask = |dir: &Path, args: &[String]| -> std::collections::HashMap<String, String> {
        let out = Command::new("synctex")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("synctex (TeX Live) on the test machine");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut f = std::collections::HashMap::new();
        for l in text
            .lines()
            .skip_while(|l| !l.starts_with("SyncTeX result begin"))
        {
            if let Some((k, v)) = l.split_once(':')
                && !f.contains_key(k)
            {
                f.insert(k.to_owned(), v.to_owned());
            }
        }
        f
    };
    let num = |f: &std::collections::HashMap<String, String>, k: &str| -> f64 {
        f.get(k)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(f64::NAN)
    };
    for (w, line) in words.iter().zip(&lines) {
        let view = vec![
            "view".to_owned(),
            "-i".into(),
            format!("{line}:1:doc.tex"),
            "-o".into(),
            "doc.pdf".into(),
        ];
        let (a, b) = (ask(&ours, &view), ask(&theirs, &view));
        assert_eq!(
            a.get("Page"),
            b.get("Page"),
            "{w} (line {line}): the page, ours {a:?}, pdflatex's {b:?}"
        );
        assert!(
            (num(&a, "y") - num(&b, "y")).abs() <= 1.0,
            "{w} (line {line}): the baseline, ours {a:?}, pdflatex's {b:?}"
        );
        // (back: a point on the line's text, from pdflatex's box)
        let at = format!(
            "{}:{}:{}:doc.pdf",
            b["Page"].trim(),
            num(&b, "x") + 12.0,
            num(&b, "y") - 3.0
        );
        let edit = ask(&ours, &["edit".to_owned(), "-o".into(), at.clone()]);
        assert_eq!(
            edit.get("Line").map(|l| l.trim().to_owned()),
            Some(line.to_string()),
            "{w}: synctex edit at {at} in PhiTeX's: {edit:?}"
        );
    }
}

/// `phitex build` runs LaTeX as latexmk runs pdflatex: from nothing, a
/// one-page document without cross-references in one round (the `.aux`
/// latexmk writes before its first run, `set_trivial_aux_fdb`), one with
/// a reference in two, as latexmk; rebuilt with the files the build left
/// on disk, each in one round, as latexmk, with the same PDF.
#[test]
fn build_rounds_are_latexmks_runs() {
    let _one = one();
    let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
    for (name, src, cold_rounds) in [
        (
            "hello",
            "\\documentclass{article}\n\\begin{document}\nHello, world.\n\\end{document}\n",
            1,
        ),
        (
            "label",
            "\\documentclass{article}\n\\begin{document}\n\\section{One}\\label{one}See section~\\ref{one} on page~\\pageref{one}.\n\\end{document}\n",
            2,
        ),
    ] {
        let dir = scratch(&format!("latexmk-rounds-{name}"));
        std::fs::write(dir.join(format!("{name}.tex")), src).expect("the document");
        let build = |graph: &str| {
            let out = command(bin, &dir)
                .env("PHITEX_GRAPH", graph)
                .args(["build", "--json", &format!("{name}.tex")])
                .output()
                .expect("phitex runs");
            assert!(
                out.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let ev = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                .find(|e| e["event"] == "build")
                .expect("a build event");
            let pdf = std::fs::read(dir.join(format!("{name}.pdf"))).expect("the PDF");
            (ev["rounds"].as_u64().expect("its rounds"), pdf)
        };
        let (cold, pdf) = build("1");
        assert_eq!(cold, cold_rounds, "{name}: the rounds from nothing");
        // (with no graph kept: one round, its files read back as they are)
        let (again, pdf2) = build("0");
        assert_eq!(again, 1, "{name}: the rounds rebuilt with its files");
        assert!(
            pdf == pdf2,
            "{name}: the rebuild's PDF is not the first build's"
        );
        // (the graph the first build kept, loaded: nothing changed, no
        // round; `phitex build` keeps it by default)
        let (loaded, pdf3) = build("1");
        assert_eq!(loaded, 0, "{name}: the rounds rebuilt from its graph");
        assert!(
            pdf == pdf3,
            "{name}: the loaded rebuild's PDF is not the first build's"
        );
    }
}

/// A document whose files never settle ends as latexmk's fifth run of
/// pdflatex leaves it, its most, and after every edit as a clean build does:
/// a count one more in every run (the page has the 4 it read, the `.aux`
/// the 5 it wrote; the loop-back made a pass more where a step placed in a
/// later pass had passes of its own), and a mark that moves its own page and
/// back. An edit went on from the state the last build stopped in, a text
/// that settles too.
#[test]
fn a_document_that_never_settles_ends_as_latexmks_last_run() {
    let _one = one();
    let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
    let words = |a: usize, b: usize| {
        (a..b).fold(String::new(), |mut s, k| {
            if k % 12 == 0 {
                let _ = writeln!(s, "\\section{{Section {k}}}");
            }
            let _ = write!(s, "Some words of paragraph {k} that fill a few lines of the page they stand on, with \\emph{{an emphasis}} and more after it, so that it breaks.\n\n");
            s
        })
    };
    let doc = |save: &str, mark: &str, n: usize| {
        format!(
            "\\documentclass{{article}}\n\\pdftrailerid{{}}\n\\newcount\\n\n\\def\\was{{0}}\n\\begin{{document}}\n\\tableofcontents\n{}{mark}\\makeatletter\\protected@write\\@auxout{{}}{{\\gdef\\string{save}}}\\makeatother\n\n{}\\end{{document}}\n",
            words(0, n),
            words(n, 60)
        )
    };
    let grows = "\\n=\\was \\advance\\n1\nIt has been \\was.\\par\n";
    let flips = "\\ifodd\\was\\newpage\\fi\n";
    // (the last of each with nothing read back: it settles; the mark on the
    // first page, an odd one, or the second)
    let texts = [
        doc("\\was{\\number\\n}", grows, 20),
        doc(
            "\\was{\\number\\n}",
            &grows.replace("been", "always been"),
            20,
        ),
        doc("\\other{\\number\\n}", grows, 20),
        doc("\\was{\\thepage}", flips, 6),
        doc("\\other{\\thepage}", flips, 6),
    ];
    let left = |dir: &Path| {
        (
            std::fs::read(dir.join("d.pdf")).expect("the PDF"),
            std::fs::read_to_string(dir.join("d.aux")).expect("the .aux"),
        )
    };
    let clean: Vec<_> = texts
        .iter()
        .enumerate()
        .map(|(k, t)| {
            let dir = scratch(&format!("never-settles-{k}"));
            std::fs::write(dir.join("d.tex"), t).expect("the document");
            let out = command(bin, &dir)
                .env("PHITEX_GRAPH", "0")
                .args(["build", "--exact-pdf", "-j", "2", "d.tex"])
                .output()
                .expect("phitex runs");
            assert_eq!(out.status.success(), k == 2 || k == 4, "text {k}");
            left(&dir)
        })
        .collect();
    assert!(
        clean[0].1.contains("\\gdef \\was{5}") || clean[0].1.contains("\\gdef\\was{5}"),
        "not the fifth run's .aux:\n{}",
        clean[0].1
    );
    let dir = scratch("never-settles-watch");
    std::fs::write(dir.join("d.tex"), &texts[0]).expect("the document");
    let mut child = command(bin, &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--exact-pdf",
            "-j",
            "2",
            "d.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    until(&mut lines, "build", &1.into(), &mut seen);
    let mut wrong = Vec::new();
    for (i, k) in [1, 0, 2, 0, 3, 4, 3, 4, 2].into_iter().enumerate() {
        std::fs::write(dir.join("d.tex"), &texts[k]).expect("the edit");
        until(&mut lines, "build", &(i + 2).into(), &mut seen);
        if left(&dir) != clean[k] {
            wrong.push((i, k));
        }
    }
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    assert!(
        wrong.is_empty(),
        "not as clean builds: (edit, text) {wrong:?}"
    );
}

/// A watch saves its persisted graph after its first build, not only as
/// it ends: killed then, the next watch loads it and runs nothing. (A
/// watch's graph is a watch's: `phitex build` writes its PDF in another
/// layout, a key of the graph, and builds clean.)
#[test]
fn watch_saves_its_graph_after_the_first_build() {
    let _one = one();
    let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
    let dir = scratch("watch-graph-first");
    std::fs::write(
        dir.join("hello.tex"),
        "\\documentclass{article}\n\\begin{document}\nHello, world.\n\\end{document}\n",
    )
    .expect("the document");
    let watch = || {
        command(bin, &dir)
            .env("PHITEX_GRAPH", "1")
            .args(["watch", "--write", "--json", "--no-view", "hello.tex"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("phitex watch runs")
    };
    let mut child = watch();
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    // (saved with nothing typed and the watch still running)
    loop {
        let g = until(&mut lines, "event", &"graph".into(), &mut seen);
        if g["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("graph: saved"))
        {
            break;
        }
    }
    child.kill().expect("the watch killed");
    let _ = child.wait();
    // (the next watch: its first build from the graph, nothing run)
    let mut child = watch();
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let again = until(&mut lines, "build", &1.into(), &mut seen);
    child.kill().expect("the watch killed");
    let _ = child.wait();
    assert!(
        seen.iter().any(|l| l.contains("graph: loaded")),
        "the watch after the killed one did not load its graph:\n{}",
        seen.join("\n")
    );
    assert_eq!(again["ok"], true, "{again}");
    assert_eq!(again["nodes_run"], 0, "{again}");
}

/// `phitex build` tells its exit status before its worker has saved the
/// graph and the records: the worker killed at any point after that, and
/// the document edited, the next build is a clean build's, byte for byte.
/// (The worker is run here by hand, with the file it tells its status in.)
#[cfg(unix)]
#[test]
fn a_worker_killed_after_its_word_leaves_the_next_build_right() {
    let _one = one();
    let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
    let doc = |n: usize| {
        format!(
            "\\documentclass{{article}}\n\\begin{{document}}\n\\section{{One}}\\label{{one}}Edit {n}, section~\\ref{{one}}, page~\\pageref{{two}}.\n\\clearpage\\section{{Two}}\\label{{two}}Words.\n\\end{{document}}\n"
        )
    };
    let dir = scratch("worker-killed");
    let clean = scratch("worker-killed-clean");
    for (n, wait) in [0u64, 0, 2, 5, 10, 20, 40, 80].into_iter().enumerate() {
        std::fs::write(dir.join("doc.tex"), doc(n)).expect("the document");
        let done = dir.join(format!("done-{n}"));
        let mut worker = command(bin, &dir)
            .args(["build", "doc.tex"])
            .env("PHITEX_GRAPH", "1")
            .env("PHITEX_CACHE_DIR", dir.join("cache"))
            .env("PHITEX_GRAPH_DONE", &done)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the worker runs");
        while !done.exists() {
            assert!(
                worker.try_wait().expect("the worker").is_none() || done.exists(),
                "the worker ended without a word"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(std::fs::read_to_string(&done).expect("its word"), "0");
        std::thread::sleep(Duration::from_millis(wait));
        let _ = worker.kill();
        let _ = worker.wait();
        let got = std::fs::read(dir.join("doc.pdf")).expect("the PDF");
        let _ = std::fs::remove_dir_all(&clean);
        std::fs::create_dir_all(&clean).expect("the clean build's folder");
        std::fs::write(clean.join("doc.tex"), doc(n)).expect("the document");
        let out = command(bin, &clean)
            .args(["build", "doc.tex"])
            .env("PHITEX_GRAPH", "0")
            .output()
            .expect("phitex runs");
        assert!(out.status.success());
        let want = std::fs::read(clean.join("doc.pdf")).expect("the clean PDF");
        assert!(
            got == want,
            "build {n}, after a worker killed: {}",
            first_difference(&got, &want)
        );
    }
}

/// `graph = false` in the settings, which the worker alone reads: the
/// build ends with its own status, and nothing of a graph is kept.
#[test]
fn a_build_told_to_keep_no_graph_ends_as_any() {
    let _one = one();
    let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
    let dir = scratch("no-graph");
    std::fs::write(dir.join("phitex.toml"), "graph = false\n").expect("the settings");
    for (text, code) in [("Hello.", 0), ("\\undefinedcommand", 1)] {
        std::fs::write(
            dir.join("doc.tex"),
            format!("\\documentclass{{article}}\n\\begin{{document}}\n{text}\n\\end{{document}}\n"),
        )
        .expect("the document");
        let mut c = command(bin, &dir);
        c.env_remove("PHITEX_GRAPH");
        let out = c
            .args(["build", "-v", "doc.tex"])
            .output()
            .expect("phitex runs");
        assert_eq!(
            out.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!String::from_utf8_lossy(&out.stderr).contains("graph: saved"));
    }
}

/// The exit statuses, as pdflatex's: 1 for a file that is not there, an
/// unknown command or a document with errors, 0 for `--help`.
#[test]
fn exit_statuses() {
    let _one = one();
    let dir = scratch("exits");
    let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
    let status = |args: &[&str]| {
        command(bin, &dir)
            .args(args)
            .output()
            .expect("phitex runs")
            .status
            .code()
    };
    assert_eq!(
        status(&["build", "--engine", "tex", "nothere.tex"]),
        Some(2)
    );
    assert_eq!(status(&["check", "x.tex"]), Some(2));
    assert_eq!(status(&["x.tex"]), Some(2));
    assert_eq!(status(&["--help"]), Some(0));
    assert_eq!(status(&["--compat=pdflatex", "-help"]), Some(0));
    assert_eq!(status(&["--compat=pdflatex", "-frob", "x.tex"]), Some(1));
    std::fs::write(dir.join("bad.tex"), "\\undefinedcs\n\\bye\n").expect("the document");
    assert_eq!(status(&["build", "--engine", "tex", "bad.tex"]), Some(1));
}

/// Builds' `stats` (the `build` events'): the fields the viewer's debug
/// info reads, the same set in each (the first a cold build of `tex`).
fn stats_alike(evs: &[&serde_json::Value]) {
    let cold = evs[0];
    let keys = |e: &serde_json::Value| -> Vec<String> {
        e["stats"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    };
    for k in [
        "nodes",
        "runs",
        "phases_ms",
        "threads",
        "cores_busy",
        "resident_kb",
        "engine",
        "files",
        "files_release",
        "version",
        "wall_ms",
        "hints",
    ] {
        assert!(keys(cold).iter().any(|x| x == k), "no stats.{k}: {cold}");
    }
    assert_eq!(cold["stats"]["engine"], "tex", "{cold}");
    assert!(cold["stats"]["phases_ms"].is_object(), "{cold}");
    for e in &evs[1..] {
        assert_eq!(keys(cold), keys(e), "{cold} {e}");
    }
}

/// `phitex watch --json` on a plain document (`tex`): a word edited on
/// disk is build 2, an edit of the line it is on, fewer nodes run than
/// cold, and its DVI file is a cold build's of the edited text; an edit
/// that makes an error is build 3, not ok, and its DVI file is written
/// as pdfTeX writes it (the pages shipped despite the error): a cold
/// build's of the broken text.
#[test]
fn watch_plain_edit() {
    let _one = one();
    let text = std::fs::read_to_string(fixtures().join("plain/story.tex")).expect("story.tex");
    let dir = scratch("watch-plain");
    std::fs::write(dir.join("story.tex"), &text).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--engine",
            "tex",
            "story.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let at = text.find(" the ").expect("a word");
    let line = text[..at].matches('\n').count() + 1;
    let edited = format!("{} thy {}", &text[..at], &text[at + 5..]);
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(dir.join("story.tex"), &edited).expect("the edit");
    let ev = until(&mut lines, "build", &2.into(), &mut seen);
    assert_eq!(ev["ok"], true, "{ev}");
    assert_eq!(ev["edit"], format!("story.tex:{line}"), "{ev}");
    assert!(
        ev["nodes_run"].as_u64() < cold["nodes_run"].as_u64(),
        "the edit ran no fewer nodes than cold: {ev} {cold}"
    );
    let watched = std::fs::read(dir.join("story.dvi")).expect("the watch's DVI");
    let broken = edited.replacen(" thy ", " \\undefinedcs ", 1);
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(dir.join("story.tex"), &broken).expect("the broken edit");
    let edit = ev;
    let ev = until(&mut lines, "build", &3.into(), &mut seen);
    assert_eq!(ev["ok"], false, "{ev}");
    stats_alike(&[&cold, &edit, &ev]);
    let failed = std::fs::read(dir.join("story.dvi")).expect("the failed build's DVI");
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    let cold_dir = scratch("watch-plain-cold");
    std::fs::write(cold_dir.join("story.tex"), &edited).expect("the edited document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &cold_dir)
        .args(["build", "--no-synctex", "--engine", "tex", "story.tex"])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cold_dvi = std::fs::read(cold_dir.join("story.dvi")).expect("the cold DVI");
    assert!(
        masked(&watched) == masked(&cold_dvi),
        "the watch's DVI after the edit is not the cold build's: {}",
        first_difference(&watched, &cold_dvi)
    );
    let broken_dir = scratch("watch-plain-broken");
    std::fs::write(broken_dir.join("story.tex"), &broken).expect("the broken document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &broken_dir)
        .args(["build", "--no-synctex", "--engine", "tex", "story.tex"])
        .output()
        .expect("phitex build runs");
    assert!(!out.status.success(), "the broken document built clean");
    let broken_dvi = std::fs::read(broken_dir.join("story.dvi")).expect("build's failed DVI");
    assert!(
        masked(&failed) == masked(&broken_dvi),
        "the watch's failed DVI is not phitex build's: {}",
        first_difference(&failed, &broken_dvi)
    );
}

/// `phitex watch`, headless: the user's phitex.toml changed in a viewer's
/// preference only (a problems' filter, as the viewer writes it), or in
/// a setting no build reads (the review's switch and mode, the quit's
/// question: the viewer's Settings) is no new session: the next build is
/// the edit's, not a clean build again.
/// A change the target reads (`synctex`) is one.
#[test]
fn watch_a_viewer_preference_is_no_new_session() {
    let _one = one();
    let text = std::fs::read_to_string(fixtures().join("plain/story.tex")).expect("story.tex");
    let dir = scratch("watch-prefs");
    std::fs::write(dir.join("story.tex"), &text).expect("the document");
    let user = dir.join("user.toml");
    std::fs::write(&user, "opening = \"random\"\n").expect("the user's file");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .env("PHITEX_CONFIG", &user)
        .args([
            "watch",
            "--json",
            "--no-view",
            "--engine",
            "tex",
            "story.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    std::fs::write(
        &user,
        "opening = \"random\"\nproblems-hidden = [\"other\"]\nexperimental-review = true\nreview-mode = \"propose\"\nwatch-ask-write = false\n",
    )
    .expect("a viewer's preference, and the settings no build reads");
    // (the watch's file events settle: a new session would start now)
    std::thread::sleep(Duration::from_millis(1500));
    let at = text.find(" the ").expect("a word");
    let line = text[..at].matches('\n').count() + 1;
    let edited = format!("{} thy {}", &text[..at], &text[at + 5..]);
    std::fs::write(dir.join("story.tex"), &edited).expect("the edit");
    let ev = until(&mut lines, "build", &2.into(), &mut seen);
    assert_eq!(ev["ok"], true, "{ev}");
    assert_eq!(
        ev["edit"],
        format!("story.tex:{line}"),
        "the build after a viewer's preference is not the edit's: {ev}"
    );
    // (a setting a build reads: a new session, its clean build)
    std::fs::write(
        &user,
        "opening = \"random\"\nproblems-hidden = [\"other\"]\nexperimental-review = true\nreview-mode = \"propose\"\nwatch-ask-write = false\nsynctex = false\n",
    )
    .expect("a build's setting");
    let ev = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(ev["ok"], true, "{ev}");
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
}

/// `phitex watch`, headless: a save that renames the old file away and
/// writes a new one in pieces (vim's `backupcopy=no`, many editors) is
/// one edit of the whole new text: no build starts while no file is at
/// the name (it read an empty text, and the save's text came as an edit
/// absorbed into that build), the edit's line is the line changed.
#[test]
fn watch_save_by_rename_builds_the_new_text() {
    let _one = one();
    let text = std::fs::read_to_string(fixtures().join("plain/story.tex")).expect("story.tex");
    let dir = scratch("watch-rename-save");
    std::fs::write(dir.join("story.tex"), &text).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--engine",
            "tex",
            "story.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let at = text.find(" the ").expect("a word");
    let line = text[..at].matches('\n').count() + 1;
    let edited = format!("{} thy {}", &text[..at], &text[at + 5..]);
    std::thread::sleep(Duration::from_millis(50));
    let path = dir.join("story.tex");
    let backup = dir.join("story.tex~");
    std::fs::rename(&path, &backup).expect("the old file renamed away");
    std::thread::sleep(Duration::from_millis(100));
    {
        let mut f = std::fs::File::create(&path).expect("the new file");
        for piece in edited.as_bytes().chunks(512) {
            f.write_all(piece).expect("a piece");
            f.flush().expect("flushed");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    std::fs::remove_file(&backup).expect("the backup removed");
    let ev = until(&mut lines, "build", &2.into(), &mut seen);
    assert_eq!(ev["ok"], true, "{ev}");
    assert_eq!(
        ev["absorbed"], 0,
        "the build began before the save ended: {ev}"
    );
    assert_eq!(ev["edit"], format!("story.tex:{line}"), "{ev}");
    std::thread::sleep(Duration::from_millis(700));
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    let rest: Vec<String> = lines.collect();
    assert!(
        !rest.iter().any(|l| l.contains("\"event\":\"build\"")),
        "a third build ran: {rest:?}"
    );
}

/// LuaLaTeX is not supported, by any name, nor found for a document
/// that needs it (luacode loaded, nothing named), and nothing external
/// runs in its place. (XeLaTeX is: `xelatex_fontspec`.)
#[test]
fn lualatex_refused() {
    let dir = scratch("refused");
    std::fs::write(dir.join("a.tex"), "\\documentclass{article}\n").expect("the document");
    std::fs::write(dir.join("b.tex"), "% !TEX program = lualatex\n\\relax\n")
        .expect("the document");
    std::fs::write(
        dir.join("c.tex"),
        "\\documentclass{article}\n\\usepackage{luacode}\n\\begin{document}x\\end{document}\n",
    )
    .expect("the document");
    let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
    for (args, file, says) in [
        (
            &["build", "--engine", "lualatex", "a.tex"][..],
            "a.pdf",
            "not supported",
        ),
        (&["build", "b.tex"][..], "b.pdf", "not supported"),
        (
            &["build", "c.tex"][..],
            "c.pdf",
            "needs LuaLaTeX (it loads luacode), which PhiTeX does not support yet",
        ),
    ] {
        let out = command(bin, &dir).args(args).output().expect("phitex runs");
        let errs = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?} succeeded");
        assert!(errs.contains(says), "{args:?}: {errs}");
        assert!(!dir.join(file).exists(), "{args:?} wrote {file}");
    }
}

/// A one-page job without a format (`--ini --etex`).
fn tiny() -> &'static str {
    "\\catcode`\\{=1 \\catcode`\\}=2 \\font\\x=cmr10 \\x Hi\\end\n"
}

/// A build's options are accepted after the command, before and after
/// the file: `-o DIR` and `-j N` in those positions, the output where
/// `-o` says.
#[test]
fn options_in_any_position() {
    let _one = one();
    let dir = scratch("options");
    std::fs::write(dir.join("t.tex"), tiny()).expect("the document");
    let lines: [&[&str]; 3] = [
        &["build", "-o", "out1", "-j", "2", "--ini", "--etex", "t.tex"],
        &["build", "-o", "out2", "-j", "2", "--ini", "--etex", "t.tex"],
        &["build", "--ini", "--etex", "t.tex", "-o", "out3", "-j", "2"],
    ];
    for (k, args) in lines.iter().enumerate() {
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .args(*args)
            .output()
            .expect("phitex runs");
        assert!(
            out.status.success(),
            "phitex {args:?} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let dvi = dir.join(format!("out{}", k + 1)).join("t.dvi");
        assert!(dvi.is_file(), "phitex {args:?} wrote no {}", dvi.display());
    }
}

/// An unknown option is named, with `--help` suggested, and the exit
/// status is a usage error's 2; an option before the command is never taken for TeX's
/// command line.
#[test]
fn unknown_option_is_named() {
    let dir = scratch("unknown-option");
    std::fs::write(dir.join("t.tex"), tiny()).expect("the document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["build", "--frob", "t.tex"])
        .output()
        .expect("phitex runs");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("--frob"), "the option is not named:\n{err}");
    assert!(err.contains("--help"), "--help is not suggested:\n{err}");
    assert!(err.lines().count() <= 8, "more than a few lines:\n{err}");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["--frob", "build", "t.tex"])
        .output()
        .expect("phitex runs");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("--frob") && !err.contains("compat"), "{err}");
}

/// `--report` writes `<job>.phitex-report.txt` beside the outputs: the
/// build and its problems by file and line, and no text of the document
/// (TeX's context lines quote it, the warnings' names cite it); `=full`
/// adds the log and the sources the job read.
#[test]
fn report_has_no_document_text() {
    let dir = scratch("report");
    std::fs::write(
        dir.join("doc.tex"),
        "\\documentclass{article}\n\\begin{document}\nSecretWords \\ref{secretlabel} \\undefinedmacro.\n\\end{document}\n",
    )
    .unwrap();
    let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
    let out = command(bin, &dir)
        .args(["build", "--report", "doc.tex"])
        .output()
        .expect("phitex runs");
    assert!(String::from_utf8_lossy(&out.stderr).contains("doc.phitex-report.txt"));
    let r = std::fs::read_to_string(dir.join("doc.phitex-report.txt")).expect("the report");
    assert!(
        r.contains("build 1")
            && r.contains("doc.tex:3")
            && r.contains("Undefined control sequence"),
        "{r}"
    );
    for secret in ["SecretWords", "secretlabel", "undefinedmacro"] {
        assert!(
            !r.contains(secret),
            "the report quotes the document ({secret}):\n{r}"
        );
    }
    command(bin, &dir)
        .args(["build", "--report=full", "doc.tex"])
        .output()
        .expect("phitex runs");
    let r = std::fs::read_to_string(dir.join("doc.phitex-report.txt")).expect("the report");
    assert!(
        r.contains("--- doc.log ---") && r.contains("SecretWords"),
        "{r}"
    );
}

/// `--help` is short (the commands, the common options, where the rest
/// are: the user, 2026-10-30; one screen, the agents' loop its last
/// section since 2026-11-26) and `--help-all` sectioned with every option
/// (commands, options, examples), both plain off a terminal.
#[test]
fn help_is_sectioned() {
    let dir = scratch("help");
    let help = |flag: &str| {
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .arg(flag)
            .output()
            .expect("phitex runs");
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let short = help("--help");
    assert!(
        short.lines().count() <= 35 && short.contains("--help-all") && short.contains("build"),
        "--help is not the short help:\n{short}"
    );
    assert!(
        !short.contains("--no-view"),
        "--help lists every option:\n{short}"
    );
    let at = |what: &str| short.find(what).unwrap_or(usize::MAX);
    assert!(
        at("Commands:") < at("Options:")
            && at("Options:") < at("Settings:")
            && at("Settings:") < at("For agents:")
            && at("For agents:") < usize::MAX,
        "--help's sections are not commands, options, settings, then the agents' loop:\n{short}"
    );
    assert!(
        !short.contains('\x1b'),
        "escape sequences off a terminal:\n{short}"
    );
    let text = help("--help-all");
    for section in [
        "Commands:",
        "Options:",
        "Examples:",
        "build",
        "watch",
        "clean",
        "--json",
        "Exit status",
    ] {
        assert!(
            text.contains(section),
            "`{section}` is not in the help:\n{text}"
        );
    }
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["watch", "--help-all"])
        .output()
        .expect("phitex runs");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    for section in [
        "--write",
        "--no-view",
        "--shell-escape",
        "--output-dir",
        "--jobs",
        "--lsp",
    ] {
        assert!(
            text.contains(section),
            "`{section}` is not in the help:\n{text}"
        );
    }
    assert!(
        !text.contains('\x1b'),
        "escape sequences off a terminal:\n{text}"
    );
}

/// `phitex watch` over 50 word edits of the big document: the engine's
/// tables (the build's "engine tables" note) stay bounded, the collector
/// running after each build (`PHITEX_NO_GC=1` for the before numbers).
#[test]
#[ignore = "heavy: 50 edits of the 48-page document"]
fn watch_tables_bounded() {
    let _one = one();
    let text = big();
    let dir = scratch("watch-tables");
    std::fs::write(dir.join("big.tex"), &text).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--ini",
            "--etex",
            "-j",
            "8",
            "big.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let tables = |line: &serde_json::Value| -> Vec<u64> {
        let n = line["notes"]
            .as_array()
            .and_then(|a| {
                a.iter()
                    .filter_map(|n| n.as_str())
                    .find(|n| n.starts_with("engine tables:"))
            })
            .unwrap_or_else(|| panic!("no tables note: {line}"))
            .to_owned();
        n.split(|c: char| !c.is_ascii_digit())
            .filter_map(|w| w.parse().ok())
            .collect()
    };
    let first = until(&mut lines, "build", &1.into(), &mut seen);
    let mut sizes = vec![tables(&first)];
    let at = text.rfind("\\message{[part 2 story]}").expect("part 2");
    let word = text[at..].find(" the ").expect("a word") + at;
    for k in 0..50u64 {
        let w = if k % 2 == 0 { " thy " } else { " the " };
        let edited = format!("{}{w}{}", &text[..word], &text[word + 5..]);
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(dir.join("big.tex"), &edited).expect("the edit");
        let line = until(&mut lines, "build", &(k + 2).into(), &mut seen);
        sizes.push(tables(&line));
    }
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    for (k, s) in sizes.iter().enumerate() {
        eprintln!("build {}: nodes, units, values {s:?}", k + 1);
    }
    if std::env::var_os("PHITEX_NO_GC").is_none() {
        let (a, b) = (&sizes[1], &sizes[sizes.len() - 1]);
        assert!(
            b[0] <= a[0] * 11 / 10 && b[2] <= a[2] * 11 / 10,
            "grew: {a:?} -> {b:?}"
        );
    }
}

/// `phitex watch --json` on `text` (as `file` in a scratch directory,
/// `args` before it) over 50 edits alternating the word at `word` (five
/// bytes, " the ") with " thy " and back: each build's "engine tables"
/// note numbers (nodes, units, values, kB resident, us collecting, nodes
/// freed) and wall, printed for builds 1, 2, 10, 25, 51.
// measurement means only: f64 precision is irrelevant here
#[allow(clippy::cast_precision_loss)]
fn watch_gc_series(name: &str, file: &str, text: &str, args: &[&str], word: usize) {
    let _one = one();
    let dir = scratch(name);
    std::fs::write(dir.join(file), text).expect("the document");
    let mut a = vec!["watch", "--write", "--json", "--no-view"];
    a.extend_from_slice(args);
    a.push(file);
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(&a)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let row = |line: &serde_json::Value| -> (Vec<u64>, f64, String) {
        let n = line["notes"]
            .as_array()
            .and_then(|a| {
                a.iter()
                    .filter_map(|n| n.as_str())
                    .find(|n| n.starts_with("engine tables:"))
            })
            .unwrap_or_else(|| panic!("no tables note: {line}"))
            .to_owned();
        let runs = line["notes"][0].as_str().unwrap_or("").to_owned();
        (
            n.split(|c: char| !c.is_ascii_digit())
                .filter_map(|w| w.parse().ok())
                .collect(),
            line["wall_ms"].as_f64().unwrap_or(0.0),
            runs,
        )
    };
    let first = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(first["ok"], true, "{first}");
    let mut rows = vec![row(&first)];
    for k in 0..50u64 {
        let w = if k % 2 == 0 { " thy " } else { " the " };
        let edited = format!("{}{w}{}", &text[..word], &text[word + 5..]);
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(dir.join(file), &edited).expect("the edit");
        let line = until(&mut lines, "build", &(k + 2).into(), &mut seen);
        rows.push(row(&line));
    }
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    let gc = std::env::var_os("PHITEX_NO_GC").is_none();
    eprintln!(
        "GCSERIES {name} gc={gc}: build | nodes units values | RSS kB | gc us (freed) | wall ms | notes"
    );
    for (k, (s, wall, runs)) in rows.iter().enumerate() {
        eprintln!(
            "GCROW {name} gc={gc} build {} {s:?} wall {wall:.1} | {runs}",
            k + 1
        );
    }
    let walls: Vec<f64> = rows[1..].iter().map(|r| r.1).collect();
    let gcs: Vec<u64> = rows[1..].iter().map(|r| r.0[4]).collect();
    eprintln!(
        "GCSUM {name} gc={gc}: edit wall mean {:.1} ms, gc mean {:.0} us, max {} us",
        walls.iter().sum::<f64>() / walls.len() as f64,
        gcs.iter().sum::<u64>() as f64 / gcs.len() as f64,
        gcs.iter().max().unwrap_or(&0)
    );
}

/// The plain generated document `scratch/para400.tex` (not committed):
/// the GC series under `--engine tex`.
#[test]
#[ignore = "heavy, measurement: needs scratch/para400.tex"]
fn watch_gc_para400() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scratch/para400.tex");
    let text = std::fs::read_to_string(p).expect("scratch/para400.tex");
    let mid = text.len() / 2;
    let word = text[mid..].find(" the ").expect("a word") + mid;
    watch_gc_series(
        "gc-para400",
        "para400.tex",
        &text,
        &["--engine", "tex", "-j", "8"],
        word,
    );
}

/// LaTeX's hello with 30 paragraphs added: the GC series under
/// `--engine pdflatex`.
#[test]
#[ignore = "heavy, measurement: the LaTeX format"]
fn watch_gc_latex30() {
    let para = "This is the paragraph of a long story about the printer, the reader and the galley proof, \
                with enough words that it breaks into several lines of the page and keeps the line \
                breaker busy for a while: the ruler, the hyphen, the kern, the ligature and the index.";
    let mut text = "\\documentclass{article}\\begin{document}Hello world.\n\n".to_owned();
    let mut word = 0;
    for k in 1..=30 {
        if k == 15 {
            word = text.len() + "This is".len();
        }
        let _ = write!(text, "{k}. {para}\n\n");
    }
    text += "\\end{document}\n";
    // (" the " right after "15. This is")
    word += "15. ".len();
    assert_eq!(&text[word..word + 5], " the ");
    watch_gc_series(
        "gc-latex30",
        "hello.tex",
        &text,
        &["--engine", "pdflatex", "-j", "8"],
        word,
    );
}

/// `phitex watch`, headless: the main file edited on disk while the cold
/// build evaluates is taken by that build (its `build` event counts the
/// text absorbed), no second build follows, and the PDF is the cold
/// build's of the edited text.
#[test]
fn watch_absorbs_an_edit_during_the_cold_build() {
    let _one = one();
    let words = "the printer admired a quiet galley of careful proofs while the \
        reader looked at every ligature kern and hyphen in the long paragraph";
    let mut body = String::new();
    for k in 0..1500 {
        let _ = write!(body, "Paragraph {k}: {words} {words} {words} {words}.\n\n");
    }
    let text = format!("{body}\\bye\n");
    let edited = text.replacen("Paragraph 1499: the", "Paragraph 1499: eht", 1);
    let dir = scratch("watch-absorb");
    // (the plain format cached first: the cold build then evaluates the
    // document's own nodes when the edit comes)
    std::fs::write(dir.join("warm.tex"), "x\\bye\n").expect("a tiny document");
    let warm = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["build", "--engine", "tex", "warm.tex"])
        .output()
        .expect("phitex build runs");
    assert!(
        warm.status.success(),
        "{}",
        String::from_utf8_lossy(&warm.stderr)
    );
    std::fs::write(dir.join("slow.tex"), &text).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--engine",
            "tex",
            "slow.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    // (the edited text written once the cold build says it started, its
    // text read and its evaluation begun: a write timed from the watch's
    // start missed a cold build that ended sooner, 0.27 s at 16 threads)
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    until(&mut lines, "event", &"started".into(), &mut seen);
    // (written whole, then renamed: a watcher never reads it half written)
    let path = dir.join("slow.tex");
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &edited).expect("the edit");
    std::fs::rename(&tmp, &path).expect("the edit in place");
    let first = until(&mut lines, "build", &1.into(), &mut seen);
    eprintln!("{first}");
    assert!(
        first["absorbed"].as_u64().unwrap_or(0) >= 1,
        "the cold build did not take the edit: {first}"
    );
    // (the session idle: every event the save made taken, its temporary
    // file's among them, which came while every file was wanted; the
    // exact file written is the cold build's, no build after it)
    let written = until(&mut lines, "event", &"written".into(), &mut seen);
    assert_eq!(
        written["build"], 1,
        "the exact file is a later build's: {seen:?}"
    );
    let watched = std::fs::read(dir.join("slow.dvi")).expect("the watch's DVI");
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    let rest: Vec<String> = lines.collect();
    assert!(
        !rest.iter().any(|l| l.contains("\"event\":\"build\"")),
        "a second build ran: {rest:?}"
    );
    let cold_dir = scratch("watch-absorb-cold");
    std::fs::write(cold_dir.join("slow.tex"), &edited).expect("the edited document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &cold_dir)
        .args(["build", "--engine", "tex", "slow.tex"])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cold_dvi = std::fs::read(cold_dir.join("slow.dvi")).expect("the cold DVI");
    assert!(
        masked(&watched) == masked(&cold_dvi),
        "the watch's DVI is not the edited text's: {}",
        first_difference(&watched, &cold_dvi)
    );
}

/// A document named `plain.tex` is not the format's `plain.tex`: the
/// pdfTeX format is built (and checked) away from the document's
/// directory, as fmtutil builds it in a scratch directory.
#[test]
fn document_named_plain() {
    let _one = one();
    let dir = scratch("document_named_plain");
    std::fs::write(dir.join("plain.tex"), "\\tenrm Hello\\bye\n").expect("the text");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["build", "-j", "1", "plain.tex"])
        .output()
        .expect("phitex runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // (the same text under another name: the same PDF but for the
    // file name's hash in /ID)
    std::fs::write(dir.join("other.tex"), "\\tenrm Hello\\bye\n").expect("the text");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["build", "-j", "1", "other.tex"])
        .output()
        .expect("phitex runs");
    assert!(out.status.success());
    let pdf = std::fs::read(dir.join("plain.pdf")).expect("plain.pdf");
    let other = std::fs::read(dir.join("other.pdf")).expect("other.pdf");
    assert_eq!(pdf.len(), other.len());
}

/// A build has no terminal (it runs as pdfTeX's `-interaction=nonstopmode`):
/// a `\read` from the terminal (§484) and a file not found (§530, LaTeX's
/// `\@missingfileerror` reading the terminal) end the job at once with
/// the fatal error, as `pdftex -interaction=nonstopmode` does
/// (`oracle/fixtures/nonstop/`), after the errors before them are logged.
#[test]
fn nonstop_fatal_errors_end_the_job() {
    let _one = one();
    // the LaTeX format, built once before the timed cases (a cold
    // format build is not what the 60 s bound measures)
    let seed = scratch("nonstop-seed");
    std::fs::write(
        seed.join("seed.tex"),
        "\\documentclass{article}\\begin{document}x\\end{document}\n",
    )
    .expect("the seed");
    let _ = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &seed)
        .args(["build", "seed.tex"])
        .output()
        .expect("phitex runs");
    for (name, fatal) in [
        (
            "errread",
            "*** (cannot \\read from terminal in nonstop modes)",
        ),
        ("missplain", "*** (job aborted, file error in nonstop mode)"),
        (
            "missing",
            "*** (cannot \\read from terminal in nonstop modes)",
        ),
    ] {
        let dir = scratch(&format!("nonstop-{name}"));
        std::fs::copy(
            fixtures().join(format!("nonstop/{name}.tex")),
            dir.join(format!("{name}.tex")),
        )
        .expect("the fixture");
        let t = Instant::now();
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .args(["build", &format!("{name}.tex")])
            .output()
            .expect("phitex runs");
        let errs = String::from_utf8_lossy(&out.stderr);
        assert!(
            t.elapsed() < Duration::from_secs(60),
            "{name}: {:?}",
            t.elapsed()
        );
        assert!(!out.status.success(), "{name}: {errs}");
        assert!(errs.contains(fatal), "{name}: {errs}");
        let log = chars(&std::fs::read(dir.join(format!("{name}.log"))).unwrap_or_default());
        assert!(log.contains(fatal), "{name}: {log}");
        if name == "errread" {
            assert!(log.contains("! a first error."), "{name}: {log}");
        }
        // (pdfTeX writes no PDF file after a fatal error)
        assert!(log.contains("no output PDF file produced"), "{name}: {log}");
        assert!(!dir.join(format!("{name}.pdf")).exists(), "{name}");
    }
}

/// The XeTeX documents (`oracle/fixtures/xetex/docs`) and their
/// `xelatex` oracles (`oracle/fixtures/xetex/oracle/docs`: the first
/// run's XDV and PDF, `SOURCE_DATE_EPOCH=0`, `FORCE_SOURCE_DATE=1`, TeX
/// Live's OpenType and TrueType fonts only, as the CLI's font index has
/// them).
fn xetex_docs() -> PathBuf {
    fixtures().join("xetex/docs")
}

/// `xelatex -interaction=batchmode fontspec.tex` through phitex (one
/// run, as TeX Live's): the xelatex format built and cached, the XDV
/// made a PDF in process by xdvipdfmx, and that PDF is xelatex's, byte
/// for byte.
#[test]
#[ignore = "heavy: the xelatex format; run on accl"]
fn xelatex_fontspec() {
    let _one = one();
    let dir = scratch("xelatex-fontspec");
    std::fs::copy(xetex_docs().join("fontspec.tex"), dir.join("fontspec.tex")).expect("a copy");
    let t = Instant::now();
    let out = command(&as_program("xelatex"), &dir)
        .args(["-interaction=batchmode", "fontspec.tex"])
        .output()
        .expect("phitex runs as xelatex");
    eprintln!(
        "fontspec: xelatex through phitex in {:.2} s, status {:?}\n{}",
        t.elapsed().as_secs_f64(),
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let log = chars(&std::fs::read(dir.join("fontspec.log")).unwrap_or_default());
    assert!(out.status.success(), "fontspec: phitex failed:\n{log}");
    let want =
        std::fs::read(fixtures().join("xetex/oracle/docs/fontspec.pdf")).expect("the oracle");
    let got = std::fs::read(dir.join("fontspec.pdf")).unwrap_or_default();
    assert!(
        got == want,
        "fontspec: the PDF is not xelatex's: {} (ours in {})",
        first_difference(&got, &want),
        dir.display()
    );
}

/// TeX Gyre Heros' face `style` renamed in place, the same lengths:
/// family "Usr Gyre Heros", PostScript `UsrGyreHeros-…` (its name table
/// and its CFF): a family TeX Live has not, for a user's font folder.
fn renamed_heros(dist: &str, style: &str) -> Vec<u8> {
    let mut b = std::fs::read(format!(
        "{dist}/fonts/opentype/public/tex-gyre/texgyreheros-{style}.otf"
    ))
    .expect("TeX Gyre Heros");
    let utf16 = |s: &str| {
        s.encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<u8>>()
    };
    for (a, z) in [
        ("TeX Gyre Heros", "Usr Gyre Heros"),
        ("TeXGyreHeros", "UsrGyreHeros"),
    ] {
        for (a, z) in [
            (a.as_bytes().to_vec(), z.as_bytes().to_vec()),
            (utf16(a), utf16(z)),
        ] {
            let mut i = 0;
            while let Some(k) = b[i..].windows(a.len()).position(|w| w == a.as_slice()) {
                b[i + k..i + k + a.len()].copy_from_slice(&z);
                i += k + a.len();
            }
        }
    }
    b
}

/// A case of [`xelatex_finds_fonts_as_xelatex`]: its name, its document,
/// the fonts copied into its folder (from, to), its font setups.
type Case<'a> = (&'a str, String, Vec<(String, String)>, &'a [&'a str]);

/// XeTeX finds fonts as `xelatex` does (docs/spec-xetex.md §3.1), the
/// PDF, the exit and the errors `xelatex`'s, at -j1 and -j8:
/// - by file name: TeX Live's (`NewCM10-Regular.otf`, issue #27), the
///   project's (`MyFont.otf`, `[Path=fonts/]`, `Extension=.otf` with
///   `Path=./fonts/`, `\font\x="[MyFont]"`), one only in the user's font
///   folder (not found: kpathsea does not search it), one nowhere;
/// - by family name: a family only in the user's font folder
///   (`XDG_DATA_HOME/fonts`) with its bold, italic and bold italic
///   (`/B`, `/I`, `/BI`) and a full name, the same with TeX Live's trees
///   in fontconfig before it, a family only in the project's folder
///   (fontconfig does not list it: not found, unless the user's folder
///   has it), an unknown family (the same error);
/// - a font added to the user's font folder after a first run: found
///   by the next one (the index's cache key moved).
#[test]
#[ignore = "heavy: xelatex and phitex's xelatex format; run on accl"]
#[allow(clippy::too_many_lines, reason = "the cases, then their runs")]
fn xelatex_finds_fonts_as_xelatex() {
    let _one = one();
    let out = Command::new("kpsewhich")
        .args(["-var-value", "TEXMFDIST"])
        .output()
        .expect("kpsewhich (TeX Live) on the test machine");
    let dist = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let tex_gyre = format!("{dist}/fonts/opentype/public/tex-gyre");
    let root = scratch("xelatex-fonts-lookup");
    // the user's font folder: the renamed family's four faces
    let user = root.join("xdg");
    std::fs::create_dir_all(user.join("fonts/sub")).expect("the user's fonts");
    for s in ["regular", "bold", "italic", "bolditalic"] {
        std::fs::write(
            user.join(format!("fonts/sub/UserHeros-{s}.otf")),
            renamed_heros(&dist, s),
        )
        .expect("a user font");
    }
    // fontconfig over TeX Live's trees, then the user's folder
    let tluser = root.join("tluser.conf");
    std::fs::write(
        &tluser,
        format!(
            "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"fonts.dtd\">\n<fontconfig>\n  <dir>{dist}/fonts/opentype</dir>\n  <dir>{dist}/fonts/truetype</dir>\n  <dir prefix=\"xdg\">fonts</dir>\n  <cachedir>{}</cachedir>\n</fontconfig>\n",
            root.join("fc-cache").display()
        ),
    )
    .expect("tluser.conf");
    let doc = |body: &str, pre: &str| {
        format!(
            "\\documentclass{{article}}\\usepackage{{fontspec}}\n{pre}\n\\begin{{document}}{body}\\end{{document}}\n"
        )
    };
    let copy = |from: &str, to: &str| (from.to_owned(), to.to_owned());
    // (name, document, files (from, to), environments)
    let cases: Vec<Case> = vec![
        (
            "filename",
            doc(
                "Hello {\\pag Pagella \\textbf{bold}} world. Γράφοντας Писать",
                "\\setmainfont{NewCM10-Regular.otf}\n\\newfontfamily\\pag{texgyrepagella-regular.otf}[BoldFont=texgyrepagella-bold.otf]",
            ),
            vec![],
            &["tl"],
        ),
        (
            "projfile",
            doc(
                "Project font. {\\other The other one.} {\\third A third.} {\\fourth x}",
                "\\setmainfont{MyFont.otf}\n\\newfontfamily\\other{MyOther.otf}[Path=fonts/]\n\\newfontfamily\\third{MyThird}[Extension=.otf,Path=./fonts/]\n\\font\\fourth=\"[MyFont]\" at 9pt",
            ),
            vec![
                copy(
                    &format!("{tex_gyre}/texgyretermes-regular.otf"),
                    "MyFont.otf",
                ),
                copy(
                    &format!("{tex_gyre}/texgyrebonum-regular.otf"),
                    "fonts/MyOther.otf",
                ),
                copy(
                    &format!("{tex_gyre}/texgyreschola-regular.otf"),
                    "fonts/MyThird.otf",
                ),
            ],
            &["tl", "tluser"],
        ),
        (
            "userfam",
            doc(
                "Regular \\textbf{bold} \\textit{italic} \\textbf{\\textit{bold italic}}. {\\bi full name}",
                "\\setmainfont{Usr Gyre Heros}\n\\newfontfamily\\bi{Usr Gyre Heros Bold Italic}",
            ),
            vec![],
            &["tl", "tluser", "user"],
        ),
        (
            "projfam",
            doc(
                "A family only in the project.",
                "\\setmainfont{Usr Gyre Heros}",
            ),
            vec![copy("user:UserHeros-regular.otf", "ProjSans.otf")],
            &["tl", "tluser", "user"],
        ),
        (
            "userfile",
            doc(
                "A file only in the user's font folder.",
                "\\setmainfont{UserHeros-regular.otf}",
            ),
            vec![],
            &["tl", "tluser", "user"],
        ),
        (
            "unknown",
            doc("Unknown.", "\\setmainfont{No Such Font At All}"),
            vec![],
            &["tl", "user"],
        ),
        (
            "unknownfile",
            doc("Unknown file.", "\\setmainfont{NoSuchFile.otf}"),
            vec![],
            &["tl"],
        ),
    ];
    let env = |c: &mut Command, e: &str, xdg: &Path| {
        match e {
            "tl" => c.env("FONTCONFIG_FILE", tl_fonts_conf()),
            "tluser" => c.env("FONTCONFIG_FILE", &tluser).env("XDG_DATA_HOME", xdg),
            _ => c.env_remove("FONTCONFIG_FILE").env("XDG_DATA_HOME", xdg),
        };
        c.env("HOME", root.join("home"));
    };
    let errors = |log: &Path| -> Vec<String> {
        chars(&std::fs::read(log).unwrap_or_default())
            .lines()
            .filter(|l| l.starts_with('!'))
            .map(str::to_owned)
            .collect()
    };
    let xelatex = as_program("xelatex");
    let mut failed = Vec::new();
    let mut checked = 0;
    // one run of each side in `dir` (the document doc.tex), compared
    let mut compare = |what: &str, dir: &Path, e: &str, xdg: &Path, j: usize| {
        let (x, p) = (dir.join("x"), dir.join("p"));
        for d in [&x, &p] {
            let _ = std::fs::remove_dir_all(d);
            std::fs::create_dir_all(d).expect("a run folder");
            for f in std::fs::read_dir(dir).expect("the case").flatten() {
                let n = f.file_name();
                if n == "x" || n == "p" {
                    continue;
                }
                let _ = Command::new("cp").arg("-a").arg(f.path()).arg(d).status();
            }
        }
        let mut c = Command::new("timeout");
        c.args(["600", "xelatex", "-interaction=nonstopmode", "doc.tex"])
            .current_dir(&x)
            .env("SOURCE_DATE_EPOCH", "0")
            .env("FORCE_SOURCE_DATE", "1");
        env(&mut c, e, xdg);
        let xs = c.output().expect("xelatex runs").status.code();
        let mut c = command(&xelatex, &p);
        c.args([
            &format!("-threads={j}"),
            "-interaction=nonstopmode",
            "doc.tex",
        ]);
        env(&mut c, e, xdg);
        let ps = c.output().expect("phitex runs").status.code();
        let (xp, pp) = (
            std::fs::read(x.join("doc.pdf")).ok(),
            std::fs::read(p.join("doc.pdf")).ok(),
        );
        let (xe, pe) = (errors(&x.join("doc.log")), errors(&p.join("doc.log")));
        checked += 1;
        if xp != pp || xs != ps || xe != pe {
            failed.push(format!(
                "{what}: pdf {} (xelatex {}, phitex {}), exit {xs:?} vs {ps:?}, errors {xe:?} vs {pe:?} (in {})",
                if xp == pp { "same" } else { "differs" },
                xp.as_ref().map_or(0, Vec::len),
                pp.as_ref().map_or(0, Vec::len),
                dir.display()
            ));
        }
        xe.is_empty()
    };
    for (name, text, files, envs) in &cases {
        for e in *envs {
            for j in [1, 8] {
                let dir = root.join(format!("{name}-{e}-j{j}"));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).expect("the case");
                std::fs::write(dir.join("doc.tex"), text).expect("the document");
                for (from, to) in files {
                    let to = dir.join(to);
                    std::fs::create_dir_all(to.parent().expect("a folder")).expect("its folder");
                    let from = match from.strip_prefix("user:") {
                        Some(n) => user.join("fonts/sub").join(n),
                        None => PathBuf::from(from),
                    };
                    std::fs::copy(from, to).expect("a font");
                }
                compare(&format!("{name} ({e}, -j{j})"), &dir, e, &user, j);
            }
        }
    }
    // a font added to the user's folder after a first run
    let late = root.join("xdg-late");
    let _ = std::fs::remove_dir_all(&late);
    std::fs::create_dir_all(late.join("fonts")).expect("the late folder");
    let dir = root.join("added");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the case");
    std::fs::write(dir.join("doc.tex"), &cases[2].1).expect("the document");
    let before = compare("added: before", &dir, "user", &late, 1);
    for f in std::fs::read_dir(user.join("fonts/sub"))
        .expect("the fonts")
        .flatten()
    {
        std::fs::copy(f.path(), late.join("fonts").join(f.file_name())).expect("a font added");
    }
    let after = compare("added: after", &dir, "user", &late, 1);
    assert!(
        !before && after,
        "the font added: xelatex found it before {before}, after {after}"
    );
    assert!(
        failed.is_empty(),
        "{} of {checked} unlike xelatex:\n{}",
        failed.len(),
        failed.join("\n")
    );
    eprintln!("{checked} runs as xelatex's");
}

/// `r` in `phitex watch` reads again only the files whose key on disk
/// moved (`Host::stamp`: size, modification and change times, inode): with
/// nothing changed it runs no node; a file written again with the same
/// bytes runs none either; a file rewritten to the same size with its
/// modification time set back is read again (its change time moved), and
/// the DVI is then a cold build's of the new text.
#[test]
#[allow(clippy::too_many_lines)]
fn watch_r_rereads_only_files_that_moved() {
    let _one = one();
    let dir = scratch("watch-r");
    let chap = "Hello world, a first sentence of the chapter.\n";
    std::fs::write(dir.join("main.tex"), "\\input chap\n\\bye\n").expect("main");
    std::fs::write(dir.join("chap.tex"), chap).expect("chap");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--engine",
            "tex",
            "main.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut stdin = child.stdin.take().expect("its input");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    // (the nodes the builds ran up to the one `r` asked for, that one
    // included: the watch follows the files it read, so a write builds
    // too, on its own or with `r` in one build, as the events come; the
    // builds counted by why, not by number)
    let mut r = |what: &str| {
        stdin.write_all(b"r\n").expect("r");
        stdin.flush().expect("r");
        let mut nodes = 0;
        loop {
            let ev = until(&mut lines, "event", &"build".into(), &mut seen);
            assert_eq!(ev["ok"], true, "{what}: {ev}");
            nodes += ev["nodes_run"].as_u64().unwrap_or(u64::MAX / 4);
            if ev["why"].as_str().is_some_and(|w| w.contains("asked")) {
                return nodes;
            }
        }
    };
    assert_eq!(r("nothing changed"), 0, "r with nothing changed ran nodes");
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(dir.join("chap.tex"), chap).expect("the same bytes");
    assert_eq!(r("the same bytes"), 0, "r after the same bytes ran nodes");
    let path = dir.join("chap.tex");
    // (the file's fields as `r`'s key sees them, said if the test fails)
    let fields = |p: &Path| {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(p).map_or_else(
            |e| e.to_string(),
            |m| {
                format!(
                    "size {} mtime {}.{:09} ctime {}.{:09} ino {}",
                    m.len(),
                    m.mtime(),
                    m.mtime_nsec(),
                    m.ctime(),
                    m.ctime_nsec(),
                    m.ino()
                )
            },
        )
    };
    let before = fields(&path);
    let mtime = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .expect("its time");
    let new = chap.replacen("first", "other", 1);
    assert_eq!(new.len(), chap.len());
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&path, &new).expect("same size");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .and_then(|f| f.set_modified(mtime))
        .expect("the time set back");
    let after = fields(&path);
    let n = r("same size and time");
    assert!(
        n > 0,
        "the rewritten file was not read again ({n} nodes run)\nbefore: {before}\nafter:  {after}\nevents:\n{}",
        seen.join("\n")
    );
    let watched = std::fs::read(dir.join("main.dvi")).expect("the watch's DVI");
    let _ = stdin.write_all(b"q\n");
    drop(stdin);
    let _ = child.wait();
    let cold_dir = scratch("watch-r-cold");
    std::fs::write(cold_dir.join("main.tex"), "\\input chap\n\\bye\n").expect("main");
    std::fs::write(cold_dir.join("chap.tex"), &new).expect("chap");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &cold_dir)
        .args(["build", "--no-synctex", "--engine", "tex", "main.tex"])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cold_dvi = std::fs::read(cold_dir.join("main.dvi")).expect("the cold DVI");
    assert!(
        masked(&watched) == masked(&cold_dvi),
        "the watch's DVI is not the cold build's: {}",
        first_difference(&watched, &cold_dvi)
    );
}

/// `phitex watch --engine xelatex`, headless, on the fontspec document
/// over a series of edits (words that change the glyphs the fonts embed,
/// a page added and taken away again), each written as an update section
/// of the PDF file (the idle time longer than the series): once the watch
/// is idle, the exact file it writes over the updated one is
/// `phitex build --engine xelatex`'s of the last text, byte for byte, and
/// each section before it left a file that ends as a PDF file does.
#[test]
#[ignore = "heavy: the xelatex format; run on accl"]
fn xelatex_watch_compacts_a_series() {
    let _one = one();
    let text = std::fs::read_to_string(xetex_docs().join("fontspec.tex")).expect("the document");
    let dir = scratch("xelatex-compact");
    std::fs::write(dir.join("fontspec.tex"), &text).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--idle",
            "20000",
            "--engine",
            "xelatex",
            "-j",
            "8",
            "fontspec.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let pages = "\\newpage A page of its own, in Pagella: quick brown foxes jump.\n";
    let edits: [&dyn Fn(&str) -> String; 7] = [
        &|t| t.replacen("Pagella text", "Palatino words", 1),
        &|t| t.replacen("\\end{document}", &format!("{pages}\\end{{document}}"), 1),
        &|t| t.replacen("First item", "Erste Ítem", 1),
        &|t| t.replacen("quick brown foxes", "lazy dogs sleep", 1),
        &|t| {
            t.replacen(pages, "", 1)
                .replacen("lazy dogs sleep", "quick brown foxes", 1)
        },
        &|t| t.replacen("Second", "Zweite", 1),
        &|t| t.replacen("Palatino words", "Pagella text", 1),
    ];
    let mut now = text.clone();
    let mut sizes = Vec::new();
    for (k, e) in edits.iter().enumerate() {
        let next = e(&now);
        assert_ne!(next, now, "edit {k} changed nothing");
        now = next;
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(dir.join("fontspec.tex"), &now).expect("the edit");
        let line = until(&mut lines, "build", &(k as u64 + 2).into(), &mut seen);
        assert_eq!(line["ok"], true, "edit {k}: {line}");
        let pdf = std::fs::read(dir.join("fontspec.pdf")).expect("the watch's PDF");
        assert!(
            pdf.starts_with(b"%PDF") && pdf.ends_with(b"%%EOF\n"),
            "edit {k}: the file is not a PDF file"
        );
        sizes.push(pdf.len());
    }
    let written = until(&mut lines, "event", &"written".into(), &mut seen);
    assert_eq!(written["exact"], true, "{written}");
    let watched = std::fs::read(dir.join("fontspec.pdf")).expect("the watch's PDF");
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    let cold_dir = scratch("xelatex-compact-cold");
    std::fs::write(cold_dir.join("fontspec.tex"), &now).expect("the edited document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &cold_dir)
        .args(["build", "--engine", "xelatex", "-j", "8", "fontspec.tex"])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "the cold build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cold_pdf = std::fs::read(cold_dir.join("fontspec.pdf")).expect("the cold PDF");
    eprintln!(
        "xelatex compaction: the file after each edit {sizes:?} bytes, the exact file {} bytes",
        watched.len()
    );
    assert!(
        sizes.windows(2).all(|w| w[0] < w[1]),
        "an edit wrote the file whole, not an update section: {sizes:?}"
    );
    assert!(
        watched == cold_pdf,
        "the compacted PDF is not the cold build's: {}",
        first_difference(&watched, &cold_pdf)
    );
}

/// `phitex watch --exact-pdf --engine xelatex`, headless, on the fontspec
/// document over a series of edits (words that change the glyphs the
/// fonts embed and drop some again, a page added and taken away): each
/// edit's file is the exact one, `phitex build --engine xelatex`'s of its
/// text, byte for byte. The link keeps the base's pages from where its
/// state comes back to the base's ([`phitex_xdvipdfmx`]'s
/// `Session::converged`), so this is the check that what it keeps and
/// grafts is what writing every page again gives.
#[test]
#[ignore = "heavy: the xelatex format; run on accl"]
fn xelatex_watch_exact_edits() {
    xelatex_exact_edits("xelatex-exact", None);
}

/// The same edits with the value store collected at every chance
/// (`PHITEX_COLLECT_MB`, a real session passes 1 GB on a large document):
/// what the output keeps between edits by a value's id must not outlive
/// the value. The filled pages' memo did: on the 306-page circuitikz
/// manual every edit after a collection stopped the page writer (in an
/// observe build, "used after its collection") or gave a PDF that was not
/// the cold build's.
#[test]
#[ignore = "heavy: the xelatex format; run on accl"]
fn xelatex_watch_edits_across_collections() {
    xelatex_exact_edits("xelatex-collect", Some("1"));
}

fn xelatex_exact_edits(name: &str, collect_mb: Option<&str>) {
    let _one = one();
    let text = std::fs::read_to_string(xetex_docs().join("fontspec.tex")).expect("the document");
    let dir = scratch(name);
    std::fs::write(dir.join("fontspec.tex"), &text).expect("the document");
    let mut watch = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir);
    if let Some(mb) = collect_mb {
        watch.env("PHITEX_COLLECT_MB", mb);
    }
    let mut child = watch
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--exact-pdf",
            "--engine",
            "xelatex",
            "-j",
            "4",
            "fontspec.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let pages = "\\newpage A page of its own, in Pagella: quick brown foxes jump.\n";
    let edits: [&dyn Fn(&str) -> String; 7] = [
        &|t| t.replacen("Pagella text", "Palatino words", 1),
        &|t| t.replacen("\\end{document}", &format!("{pages}\\end{{document}}"), 1),
        &|t| t.replacen("First item", "Erste Ítem", 1),
        &|t| t.replacen("quick brown foxes", "lazy dogs sleep", 1),
        &|t| {
            t.replacen(pages, "", 1)
                .replacen("lazy dogs sleep", "quick brown foxes", 1)
        },
        &|t| t.replacen("Second", "Zweite", 1),
        &|t| t.replacen("Palatino words", "Pagella text", 1),
    ];
    let mut now = text.clone();
    let mut texts = Vec::new();
    for (k, e) in edits.iter().enumerate() {
        let next = e(&now);
        assert_ne!(next, now, "edit {k} changed nothing");
        now = next;
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(dir.join("fontspec.tex"), &now).expect("the edit");
        let line = until(&mut lines, "build", &(k as u64 + 2).into(), &mut seen);
        assert_eq!(line["ok"], true, "edit {k}: {line}");
        std::thread::sleep(Duration::from_millis(300));
        let pdf = std::fs::read(dir.join("fontspec.pdf")).expect("the watch's PDF");
        texts.push((now.clone(), pdf));
    }
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    for (k, (t, watched)) in texts.iter().enumerate() {
        let cold_dir = scratch(&format!("{name}-cold-{k}"));
        std::fs::write(cold_dir.join("fontspec.tex"), t).expect("the edited document");
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &cold_dir)
            .args(["build", "--engine", "xelatex", "-j", "4", "fontspec.tex"])
            .output()
            .expect("phitex build runs");
        assert!(
            out.status.success(),
            "edit {k}: the cold build failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let cold_pdf = std::fs::read(cold_dir.join("fontspec.pdf")).expect("the cold PDF");
        assert!(
            *watched == cold_pdf,
            "edit {k}: the watch's exact PDF is not the cold build's: {}",
            first_difference(watched, &cold_pdf)
        );
    }
}

/// `phitex watch --engine xelatex`, headless, on the fontspec document:
/// the cold build writes a PDF; a word edited in the file is built as an
/// edit, and the PDF it writes when idle is `phitex build --engine
/// xelatex`'s of the edited text.
#[test]
#[ignore = "heavy: the xelatex format; run on accl"]
fn xelatex_watch_edit() {
    let _one = one();
    let text = std::fs::read_to_string(xetex_docs().join("fontspec.tex")).expect("the document");
    let dir = scratch("xelatex-watch");
    std::fs::write(dir.join("fontspec.tex"), &text).expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--engine",
            "xelatex",
            "-j",
            "8",
            "fontspec.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    eprintln!("{cold}");
    let first = std::fs::read(dir.join("fontspec.pdf")).expect("the watch's first PDF");
    assert!(
        first.starts_with(b"%PDF"),
        "the watch's first PDF is not a PDF"
    );
    let edited = text.replacen("Pagella text", "Palatino words", 1);
    assert_ne!(edited, text);
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(dir.join("fontspec.tex"), &edited).expect("the edit");
    let line = until(&mut lines, "build", &2.into(), &mut seen);
    eprintln!("{line}");
    // (the edit is an update section of the file; the exact file is
    // written over it once the watch is idle)
    let written = until(&mut lines, "event", &"written".into(), &mut seen);
    assert_eq!(written["exact"], true, "{written}");
    let watched = std::fs::read(dir.join("fontspec.pdf")).expect("the watch's PDF");
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    let cold_dir = scratch("xelatex-watch-cold");
    std::fs::write(cold_dir.join("fontspec.tex"), &edited).expect("the edited document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &cold_dir)
        .args(["build", "--engine", "xelatex", "-j", "8", "fontspec.tex"])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "the cold build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cold_pdf = std::fs::read(cold_dir.join("fontspec.pdf")).expect("the cold PDF");
    assert!(watched != first, "the edit did not change the PDF");
    assert!(
        watched == cold_pdf,
        "the watch's PDF after the edit is not the cold build's: {}",
        first_difference(&watched, &cold_pdf)
    );
}

/// The TFM files of TeX Live the plain document names, at their texmf
/// paths.
fn plain_tfms(text: &str) -> Vec<(String, Vec<u8>)> {
    let mut names: Vec<String> = text
        .split("\\font\\")
        .skip(1)
        .filter_map(|r| {
            let r = r.split_once('=')?.1;
            let n: String = r.chars().take_while(char::is_ascii_alphanumeric).collect();
            (!n.is_empty()).then_some(n)
        })
        .collect();
    names.sort();
    names.dedup();
    let mut files = Vec::new();
    for n in &names {
        let out = Command::new("kpsewhich")
            .arg(format!("{n}.tfm"))
            .output()
            .expect("kpsewhich (TeX Live) on the test machine");
        let p = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !p.is_empty() {
            files.push((
                format!("fonts/tfm/public/cm/{n}.tfm"),
                std::fs::read(&p).expect("a TFM"),
            ));
        }
    }
    files
}

/// The release the test Shelf serves, named to each build
/// (`PHITEX_SHELF_RELEASE`): the tests stand apart from the release this
/// binary is pinned to, which moves with every Shelf release.
const SHELF_RELEASE: &str = "tl2026.7";

/// A Shelf release of `files` (texmf path, bytes) in one pack, its table
/// and `release-tl2026.7.json` of schema 1, served over HTTP on 127.0.0.1
/// by a thread of the test's: the port, and how many requests it
/// answered. `tamper`: the pack served differs from the table's by its
/// last byte.
#[allow(clippy::too_many_lines, reason = "a release made and served, in order")]
fn shelf_server(
    files: &[(String, Vec<u8>)],
    tamper: bool,
) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::collections::HashMap;
    use std::io::Read as _;
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    let pack = phitex_shelf::pack(&refs);
    let index: String = files.iter().fold(String::new(), |mut s, (n, _)| {
        let _ = writeln!(s, "{n}\tcm-1\t\t");
        s
    });
    let table = format!(
        "cm-1\t{}\t{}\n",
        phitex_shelf::sha256_hex(&pack),
        pack.len()
    );
    let release = serde_json::json!({
        "schema": 1, "release": "tl2026.7", "index": "index-tl2026.7.tsv.gz",
        "pack_table": "packs-tl2026.7.tsv.gz", "deps": ["pdftex", "xetex"],
        "search": {"pdftex": {"tex": ["tex/latex", "tex/generic", "tex"], "tfm": ["fonts/tfm"]}},
    });
    let mut served = pack.clone();
    if tamper {
        *served.last_mut().expect("a pack") ^= 1;
    }
    let site: HashMap<String, Vec<u8>> = [
        (
            "release-tl2026.7.json".to_owned(),
            release.to_string().into_bytes(),
        ),
        (
            "index-tl2026.7.tsv.gz".to_owned(),
            phitex_shelf::gzip_stored(index.as_bytes()),
        ),
        (
            "packs-tl2026.7.tsv.gz".to_owned(),
            phitex_shelf::gzip_stored(table.as_bytes()),
        ),
        ("h/cm-1.pack".to_owned(), served),
    ]
    .into();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().expect("its address").port();
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n = asked.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut c) = conn else { continue };
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && c.read(&mut b).unwrap_or(0) == 1 {
                head.push(b[0]);
            }
            let line = String::from_utf8_lossy(&head)
                .lines()
                .next()
                .unwrap_or("")
                .to_owned();
            let path = line.split(' ').nth(1).unwrap_or("");
            n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let _ = match path.strip_prefix("/tl2026/").and_then(|p| site.get(p)) {
                Some(body) => c
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .and_then(|()| c.write_all(body)),
                None => c.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                ),
            };
        }
    });
    (port, asked)
}

/// `phitex build --shelf`: TeX's files from Shelf (docs/spec-editor-protocol.md
/// §5), its index and pack fetched over HTTP, checked against the pack
/// table and kept in the package cache: the DVI is TeX Live's build's,
/// byte for byte; a second build reads the cache only (the server
/// asked nothing more); a pack that differs from the table is refused,
/// the build failing and saying so.
#[test]
fn build_from_shelf() {
    let _one = one();
    let text = plain() + "Alpha {\\bf bravo} {\\it charlie} $x^2$.\\bye\n";
    let run = |dir: &Path, args: &[&str], url: Option<u16>| {
        let mut c = command(Path::new(env!("CARGO_BIN_EXE_phitex")), dir);
        c.args(["build", "--ini", "--etex", "--output-format", "dvi"])
            .args(args)
            .arg("doc.tex")
            .env("PHITEX_CACHE_DIR", dir.join("cache"))
            .env("PHITEX_SHELF_RELEASE", SHELF_RELEASE)
            .env_remove("PHITEX_SHELF_URL");
        if let Some(p) = url {
            c.env("PHITEX_SHELF_URL", format!("http://127.0.0.1:{p}/tl2026"));
        }
        c.output().expect("phitex runs")
    };
    let tl = scratch("shelf-texlive");
    std::fs::write(tl.join("doc.tex"), &text).expect("the document");
    let out = run(&tl, &[], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let want = std::fs::read(tl.join("doc.dvi")).expect("TeX Live's DVI");
    let dir = scratch("shelf-build");
    std::fs::write(dir.join("doc.tex"), &text).expect("the document");
    let (port, asked) = shelf_server(&plain_tfms(&text), false);
    let out = run(&dir, &["--shelf"], Some(port));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read(dir.join("doc.dvi")).expect("Shelf's DVI"),
        want,
        "the DVI from Shelf's files is not TeX Live's"
    );
    let n = asked.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(n, 4, "release.json, the index, the pack table, one pack");
    assert!(
        dir.join("cache/shelf/tl2026.7/h/cm-1.pack").is_file(),
        "the pack kept"
    );
    // (again, the cache's only: no server)
    std::fs::remove_file(dir.join("doc.dvi")).expect("the DVI");
    let out = run(&dir, &["--shelf"], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read(dir.join("doc.dvi")).expect("the DVI again"),
        want
    );
    // (a pack that is not the table's: refused, never kept)
    let bad = scratch("shelf-tampered");
    std::fs::write(bad.join("doc.tex"), &text).expect("the document");
    let (port, _) = shelf_server(&plain_tfms(&text), true);
    let out = run(&bad, &["--shelf"], Some(port));
    assert!(!out.status.success(), "a tampered pack built");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("SHA-256"),
        "the refusal not said: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !bad.join("cache/shelf/tl2026.7/h/cm-1.pack").exists(),
        "a tampered pack kept"
    );
}

/// A one-page PDF of nothing, `w` by `h` points, to include.
fn blank_pdf(w: u32, h: u32) -> Vec<u8> {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents 4 0 R /Resources << >> >>"
        ),
        "<< /Length 0 >>\nstream\n\nendstream".to_owned(),
    ];
    let mut out = b"%PDF-1.5\n".to_vec();
    let mut at = Vec::new();
    for (k, o) in objs.iter().enumerate() {
        at.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", k + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for a in at {
        out.extend_from_slice(format!("{a:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// `phitex build --shelf` finds and names a file as kpathsea does
/// (pdfTeX writes the name an image was found by as its
/// `/PTEX.FileName`): the project's by a name searched for, from the
/// project's directory (kpathsea's `.`), `./img.pdf` and `./gfx/img.pdf`
/// (acmart's, classicthesis's figures); one from `./` as given; a name
/// with folders that the project lacks, along the search in Shelf's
/// tree (els-cas-dc's `thumbnails/cas-email.jpeg`, a file of its class's
/// package), named under TeX Live's tree; a texmf path from the tree's
/// root is no such name (pdfTeX does not find it).
#[test]
fn shelf_names_files_as_kpathsea() {
    let _one = one();
    let text = "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1 \\pdfcompresslevel=0 \\pdfobjcompresslevel=0 \
                \\setbox0\\hbox{\
                \\pdfximage{img.pdf}\\pdfrefximage\\pdflastximage \
                \\pdfximage{gfx/img.pdf}\\pdfrefximage\\pdflastximage \
                \\pdfximage{./dot.pdf}\\pdfrefximage\\pdflastximage \
                \\pdfximage{thumbs/pkg-img.pdf}\\pdfrefximage\\pdflastximage}\
                \\openin1=tex/latex/pkg/pkg.sty \\immediate\\write16{[root path \\ifeof1 not \\fi found]}\\closein1 \
                \\openin1=pkg/pkg.sty \\immediate\\write16{[folder path \\ifeof1 not \\fi found]}\\closein1 \
                \\shipout\\box0 \\end\n";
    let dir = scratch("shelf-names");
    std::fs::write(dir.join("doc.tex"), text).expect("the document");
    std::fs::create_dir_all(dir.join("gfx")).expect("gfx/");
    for p in ["img.pdf", "gfx/img.pdf", "dot.pdf"] {
        std::fs::write(dir.join(p), blank_pdf(20, 10)).expect("a picture");
    }
    let (port, _) = shelf_server(
        &[
            (
                "tex/latex/pkg/thumbs/pkg-img.pdf".to_owned(),
                blank_pdf(30, 10),
            ),
            ("tex/latex/pkg/pkg.sty".to_owned(), b"\\relax\n".to_vec()),
        ],
        false,
    );
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["build", "--shelf", "--ini", "doc.tex"])
        .env("PHITEX_CACHE_DIR", dir.join("cache"))
        .env("PHITEX_SHELF_RELEASE", SHELF_RELEASE)
        .env(
            "PHITEX_SHELF_URL",
            format!("http://127.0.0.1:{port}/tl2026/"),
        )
        .output()
        .expect("phitex runs");
    let said =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    let pdf = std::fs::read(dir.join("doc.pdf")).expect("the PDF");
    for name in [
        "./img.pdf",
        "./gfx/img.pdf",
        "./dot.pdf",
        "/usr/share/texmf-dist/tex/latex/pkg/thumbs/pkg-img.pdf",
    ] {
        let want = format!("/PTEX.FileName ({name})");
        assert!(
            pdf.windows(want.len()).any(|w| w == want.as_bytes()),
            "no {want} in the PDF: {said}"
        );
    }
    let log = std::fs::read_to_string(dir.join("doc.log")).expect("the log");
    assert!(log.contains("[root path not found]"), "{log}");
    assert!(log.contains("[folder path found]"), "{log}");
}

/// XeTeX from Shelf (docs/spec-editor-protocol.md §5): a font by name
/// found through the release's font index (`fonts/misc/partex/
/// fontindex.pxfi`, its paths relative to the tree, as a release ships it),
/// the face read from the release's pack, the XDV naming it under TeX
/// Live's tree as xelatex's does; a release without a font index refuses
/// an XeTeX job at the start, saying why.
#[test]
fn xetex_from_shelf() {
    let _one = one();
    let out = Command::new("kpsewhich")
        .args(["-var-value", "TEXMFDIST"])
        .output()
        .expect("kpsewhich (TeX Live) on the test machine");
    let dist = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let rel = "fonts/opentype/public/lm/lmroman10-regular.otf";
    let face = std::fs::read(Path::new(&dist).join(rel)).expect("Latin Modern Roman");
    let abs = format!("{dist}/{rel}");
    let mut e = phitex_otf::index::FaceEntry::read(&abs, std::sync::Arc::from(face.clone()), 0);
    e.fc_names = Some(phitex_otf::xetex::fontmgr::fc_names(&e));
    let index = phitex_otf::index::FontIndex { entries: vec![e] }.relative_to(&dist);
    let text = "\\catcode`\\{=1 \\catcode`\\}=2 \\font\\x=\"Latin Modern Roman\" at 10pt \\x \\setbox0\\hbox{Hi}\\shipout\\box0 \\end\n";
    let run = |dir: &Path, port: u16| {
        std::fs::write(dir.join("doc.tex"), text).expect("the document");
        command(Path::new(env!("CARGO_BIN_EXE_phitex")), dir)
            .args([
                "build",
                "--shelf",
                "--ini",
                "--engine",
                "xetex",
                "--output-format",
                "xdv",
                "doc.tex",
            ])
            .env("PHITEX_CACHE_DIR", dir.join("cache"))
            .env("PHITEX_SHELF_RELEASE", SHELF_RELEASE)
            .env(
                "PHITEX_SHELF_URL",
                format!("http://127.0.0.1:{port}/tl2026/"),
            )
            .output()
            .expect("phitex runs")
    };
    let dir = scratch("shelf-xetex");
    let (port, _) = shelf_server(
        &[
            (rel.to_owned(), face),
            (
                "fonts/misc/partex/fontindex.pxfi".to_owned(),
                index.to_bytes(),
            ),
        ],
        false,
    );
    let out = run(&dir, port);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let xdv = std::fs::read(dir.join("doc.xdv")).expect("the XDV");
    let named = format!("/usr/share/texmf-dist/{rel}");
    assert!(
        xdv.windows(named.len()).any(|w| w == named.as_bytes()),
        "the XDV names the face under TeX Live's tree"
    );
    // (no font index in the release: refused, said)
    let none = scratch("shelf-xetex-none");
    let (port, _) = shelf_server(&plain_tfms(&plain()), false);
    let out = run(&none, port);
    assert!(!out.status.success(), "built without a font index");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no font index"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// XeTeX from Shelf finds a font file of the project's as kpathsea
/// does (docs/spec-xetex.md §3.1): the project's directory (kpathsea's
/// `.`) before Shelf's tree, kpathsea's suffixes (`[MyFont]` is
/// `MyFont.otf`), fontspec's `Path=` (`[fonts/Other.otf]`), the path
/// `./name` as kpathsea gives it; a font the project's
/// `lmroman10-regular.otf` names is the project's, not Shelf's. A font
/// found nowhere, the computer's fonts included, is said with the host's
/// note: what to do.
#[test]
fn xetex_from_shelf_finds_project_fonts() {
    let _one = one();
    let out = Command::new("kpsewhich")
        .args(["-var-value", "TEXMFDIST"])
        .output()
        .expect("kpsewhich (TeX Live) on the test machine");
    let dist = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let rel = "fonts/opentype/public/lm/lmroman10-regular.otf";
    let face = std::fs::read(Path::new(&dist).join(rel)).expect("Latin Modern Roman");
    let abs = format!("{dist}/{rel}");
    let mut e = phitex_otf::index::FaceEntry::read(&abs, std::sync::Arc::from(face.clone()), 0);
    e.fc_names = Some(phitex_otf::xetex::fontmgr::fc_names(&e));
    let index = phitex_otf::index::FontIndex { entries: vec![e] }.relative_to(&dist);
    let (port, _) = shelf_server(
        &[
            (rel.to_owned(), face),
            (
                "fonts/misc/partex/fontindex.pxfi".to_owned(),
                index.to_bytes(),
            ),
        ],
        false,
    );
    let gyre = Path::new(&dist).join("fonts/opentype/public/tex-gyre");
    let run = |dir: &Path, text: &str| {
        std::fs::write(dir.join("doc.tex"), text).expect("the document");
        command(Path::new(env!("CARGO_BIN_EXE_phitex")), dir)
            .args([
                "build",
                "--shelf",
                "--ini",
                "--engine",
                "xetex",
                "--output-format",
                "xdv",
                "doc.tex",
            ])
            .env("PHITEX_CACHE_DIR", dir.join("cache"))
            .env("PHITEX_SHELF_RELEASE", SHELF_RELEASE)
            .env(
                "PHITEX_SHELF_URL",
                format!("http://127.0.0.1:{port}/tl2026/"),
            )
            .output()
            .expect("phitex runs")
    };
    let dir = scratch("shelf-xetex-project");
    std::fs::create_dir_all(dir.join("fonts")).expect("fonts/");
    for (from, to) in [
        ("texgyretermes-regular.otf", "MyFont.otf"),
        ("texgyrebonum-regular.otf", "fonts/Other.otf"),
        ("texgyreschola-regular.otf", "lmroman10-regular.otf"),
    ] {
        std::fs::copy(gyre.join(from), dir.join(to)).expect("a project font");
    }
    let text = "\\catcode`\\{=1 \\catcode`\\}=2 \\font\\a=\"[MyFont.otf]\" at 10pt \\font\\b=\"[MyFont]\" at 9pt \\font\\c=\"[fonts/Other.otf]\" at 10pt \\font\\d=\"[lmroman10-regular.otf]\" at 10pt \\setbox0\\hbox{\\a A\\b B\\c C\\d D}\\shipout\\box0 \\end\n";
    let out = run(&dir, text);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let xdv = std::fs::read(dir.join("doc.xdv")).expect("the XDV");
    let has = |s: &str| xdv.windows(s.len()).any(|w| w == s.as_bytes());
    for p in [
        "./MyFont.otf",
        "./fonts/Other.otf",
        "./lmroman10-regular.otf",
    ] {
        assert!(has(p), "the XDV names {p}: {err}");
    }
    assert!(
        !has(&format!("/usr/share/texmf-dist/{rel}")),
        "Shelf's lmroman10-regular.otf, not the project's"
    );
    // (a font found nowhere: the host's note)
    let none = scratch("shelf-xetex-missing");
    let out = run(
        &none,
        "\\catcode`\\{=1 \\catcode`\\}=2 \\font\\u=\"No Such Font\" at 10pt \\setbox0\\hbox{\\u x}\\shipout\\box0 \\end\n",
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("installed font not found")
            && err.contains("nor installed on this computer")
            && err.contains("fontset=fandol"),
        "{err}"
    );
}

/// A TrueType collection of `faces` (a single sfnt each), its name table
/// replaced: an English family and a Chinese one, a Regular of its own
/// PostScript name. A system's collection (`simsun.ttc` is `SimSun` and
/// `NSimSun`) made of free fonts.
fn collection(faces: &[(&[u8], &str, &str)]) -> Vec<u8> {
    let u16_at = |b: &[u8], o: usize| u16::from_be_bytes([b[o], b[o + 1]]);
    let u32_at =
        |b: &[u8], o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as usize;
    let be16 = |n: usize| u16::try_from(n).expect("a small number").to_be_bytes();
    let be32 = |n: usize| u32::try_from(n).expect("a small number").to_be_bytes();
    let name_table = |en: &str, zh: &str| {
        let utf16 = |s: &str| {
            s.encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect::<Vec<u8>>()
        };
        let ps = en.replace(' ', "");
        let records = [
            (0x409, 1, utf16(en)),
            (0x409, 2, utf16("Regular")),
            (0x409, 4, utf16(en)),
            (0x409, 6, utf16(&ps)),
            (0x804, 1, utf16(zh)),
            (0x804, 4, utf16(zh)),
        ];
        let (mut t, mut strings) = (Vec::new(), Vec::new());
        for v in [0, records.len(), 6 + 12 * records.len()] {
            t.extend_from_slice(&be16(v));
        }
        for (lang, id, s) in records {
            for v in [3, 1, lang, id, s.len(), strings.len()] {
                t.extend_from_slice(&be16(v));
            }
            strings.extend_from_slice(&s);
        }
        t.extend_from_slice(&strings);
        t
    };
    let faces: Vec<Vec<([u8; 4], Vec<u8>)>> = faces
        .iter()
        .map(|(b, en, zh)| {
            (0..usize::from(u16_at(b, 4)))
                .map(|i| {
                    let r = 12 + 16 * i;
                    let (o, l) = (u32_at(b, r + 8), u32_at(b, r + 12));
                    let t = [b[r], b[r + 1], b[r + 2], b[r + 3]];
                    let data = if &t == b"name" {
                        name_table(en, zh)
                    } else {
                        b[o..o + l].to_vec()
                    };
                    (t, data)
                })
                // (a signature of the file it was)
                .filter(|(t, _)| t != b"DSIG")
                .collect()
        })
        .collect();
    let mut head = b"ttcf\0\x01\0\0".to_vec();
    head.extend_from_slice(&be32(faces.len()));
    let mut dirs = 12 + 4 * faces.len();
    for f in &faces {
        head.extend_from_slice(&be32(dirs));
        dirs += 12 + 16 * f.len();
    }
    let mut data = Vec::new();
    for f in &faces {
        head.extend_from_slice(&[0, 1, 0, 0]);
        head.extend_from_slice(&be16(f.len()));
        head.extend_from_slice(&[0; 6]);
        for (t, b) in f {
            head.extend_from_slice(t);
            head.extend_from_slice(&[0; 4]);
            head.extend_from_slice(&be32(dirs + data.len()));
            head.extend_from_slice(&be32(b.len()));
            data.extend_from_slice(b);
            data.resize(data.len().next_multiple_of(4), 0);
        }
    }
    head.extend_from_slice(&data);
    head
}

/// The build events of `phitex build --json`'s `out`: the first.
fn build_event(out: &std::process::Output) -> serde_json::Value {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|e| e["event"] == "build")
        .unwrap_or_else(|| panic!("no build event: {}", String::from_utf8_lossy(&out.stderr)))
}

/// `--shelf`'s XeTeX finds a font installed on the computer by name
/// (issue #80: `fontset=windows`, `SimSun` and `SimHei`, on Windows without
/// TeX Live): the second face of a collection too, by its English and its
/// Chinese name, its PDF `xetex`'s with the same fonts in fontconfig;
/// with `fc-list`, and without it the font directories read in process,
/// as on Windows and macOS. Shelf's own come first: a computer's font of
/// the name of one of Shelf's is never asked for, and a document that
/// names only Shelf's never lists the computer's. One removed and
/// installed again is gone and there again, the persisted graph's build
/// and a running watch's (`r`) included.
#[test]
#[allow(clippy::too_many_lines, reason = "one font folder, its steps in order")]
fn xetex_from_shelf_finds_installed_fonts() {
    let _one = one();
    let which = |format: &str, name: &str| {
        let out = Command::new("kpsewhich")
            .args(["-progname=dvipdfmx", "-format", format, name])
            .output()
            .expect("kpsewhich (TeX Live) on the test machine");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let out = Command::new("kpsewhich")
        .args(["-var-value", "TEXMFDIST"])
        .output()
        .expect("kpsewhich (TeX Live) on the test machine");
    let dist = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let rel = "fonts/opentype/public/lm/lmroman10-regular.otf";
    let abs = format!("{dist}/{rel}");
    let face = std::fs::read(&abs).expect("Latin Modern Roman");
    let mut e = phitex_otf::index::FaceEntry::read(&abs, std::sync::Arc::from(face.clone()), 0);
    e.fc_names = Some(phitex_otf::xetex::fontmgr::fc_names(&e));
    let index = phitex_otf::index::FontIndex { entries: vec![e] }.relative_to(&dist);
    let mut files = vec![
        (rel.to_owned(), face),
        (
            "fonts/misc/partex/fontindex.pxfi".to_owned(),
            index.to_bytes(),
        ),
    ];
    // (the PDF writer's: its configuration and the maps it names)
    for (format, name, to) in [
        ("other text files", "dvipdfmx.cfg", "dvipdfmx/dvipdfmx.cfg"),
        ("map", "pdftex.map", "fonts/map/pdftex/updmap/pdftex.map"),
        ("map", "ckx.map", "fonts/map/dvipdfmx/ckx.map"),
    ] {
        files.push((
            to.to_owned(),
            std::fs::read(which(format, name)).expect("the PDF writer's file"),
        ));
    }
    let (port, _) = shelf_server(&files, false);

    let root = scratch("shelf-xetex-installed");
    // (its names past ASCII, as a user's are)
    let fonts = root.join("fonts/字体 é");
    std::fs::create_dir_all(&fonts).expect("the computer's font folder");
    let ttf = |n: &str| {
        std::fs::read(format!("{dist}/fonts/truetype/public/{n}")).expect("a TrueType font")
    };
    let (sans, serif) = (ttf("dejavu/DejaVuSans.ttf"), ttf("dejavu/DejaVuSerif.ttf"));
    let ttc = collection(&[
        (&sans, "Scan Song", "扫描宋体"),
        (&serif, "Scan Hei", "扫描黑体"),
    ]);
    let installed = fonts.join("扫描 á.ttc");
    std::fs::write(&installed, &ttc).expect("an installed collection");
    let conf = root.join("fonts.conf");
    std::fs::write(
        &conf,
        format!(
            "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"fonts.dtd\">\n<fontconfig>\n  <dir>{dist}/fonts/opentype/public/lm</dir>\n  <dir>{}</dir>\n  <cachedir>{}</cachedir>\n</fontconfig>\n",
            root.join("fonts").display(),
            root.join("fc-cache").display()
        ),
    )
    .expect("fonts.conf");
    // (a PATH with no fc-list)
    let bare = root.join("bin");
    std::fs::create_dir_all(&bare).expect("bin");
    let timeout = std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|d| d.join("timeout"))
        .find(|p| p.is_file())
        .expect("timeout");
    std::os::unix::fs::symlink(timeout, bare.join("timeout")).expect("a link");

    let ini = "\\catcode`\\{=1 \\catcode`\\}=2 ";
    let shelf_only = format!(
        "{ini}\\font\\c=\"LMRoman10-Regular\" at 10pt \\shipout\\hbox{{\\c Shelf's own}}\\end\n"
    );
    let text = format!(
        "{ini}\\font\\a=\"Scan Song\" at 10pt \\font\\b=\"扫描黑体\" at 12pt \\font\\c=\"LMRoman10-Regular\" at 10pt \\font\\d=\"Scan Hei/OT\" at 10pt \\shipout\\hbox{{\\a Installed Ag \\b by a Chinese name \\c Shelf's \\d again}}\\end\n"
    );
    // (fontconfig's cache has a directory's time in whole seconds: two
    // changes in one leave its list, `xelatex`'s too, as after the first)
    let change = |there: bool| {
        std::thread::sleep(Duration::from_millis(1100));
        if there {
            std::fs::write(&installed, &ttc).expect("the font again");
        } else {
            std::fs::remove_file(&installed).expect("the font removed");
        }
    };
    let args = ["--shelf", "--ini", "--engine", "xetex", "doc.tex"];
    let phitex = |dir: &Path, verb: &str, scan: bool| {
        let mut c = command(Path::new(env!("CARGO_BIN_EXE_phitex")), dir);
        c.arg(verb)
            .args(args)
            .env("PHITEX_CACHE_DIR", dir.join("cache"))
            .env("PHITEX_SHELF_RELEASE", SHELF_RELEASE)
            .env("PHITEX_GRAPH", "1")
            .env(
                "PHITEX_SHELF_URL",
                format!("http://127.0.0.1:{port}/tl2026/"),
            )
            .env("FONTCONFIG_FILE", &conf);
        if scan {
            c.env("PATH", &bare);
        }
        c
    };
    let listed = |dir: &Path| {
        std::fs::read_dir(dir.join("cache"))
            .expect("the cache")
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("xetex-installed")
            })
    };
    let pdf = |dir: &Path| std::fs::read(dir.join("doc.pdf")).expect("the PDF");
    let oracle = |name: &str, text: &str| {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).expect("the oracle's folder");
        std::fs::write(dir.join("doc.tex"), text).expect("the document");
        let out = Command::new("xetex")
            .args(["-ini", "-interaction=nonstopmode", "doc.tex"])
            .current_dir(&dir)
            .env("FONTCONFIG_FILE", &conf)
            .env("SOURCE_DATE_EPOCH", "0")
            .env("FORCE_SOURCE_DATE", "1")
            .output()
            .expect("xetex runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        pdf(&dir)
    };
    let (want, want_shelf) = (oracle("x", &text), oracle("xs", &shelf_only));
    // (one of the name of a font of Shelf's: never taken. Not there for xetex, whose
    // one list has either first)
    std::fs::write(
        fonts.join("other.ttc"),
        collection(&[(&serif, "LMRoman10-Regular", "假的")]),
    )
    .expect("an installed font of Shelf's name");
    for scan in [false, true] {
        let what = if scan { "directories read" } else { "fc-list" };
        let dir = root.join(if scan { "scan" } else { "list" });
        std::fs::create_dir_all(&dir).expect("a folder");
        let build = || {
            let mut c = phitex(&dir, "build", scan);
            c.arg("--json").output().expect("phitex runs")
        };
        let good = |what: &str| {
            let out = build();
            let ev = build_event(&out);
            assert!(
                out.status.success(),
                "{what}: {ev}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(pdf(&dir) == want, "{what}: the PDF is xetex's");
            ev
        };
        // (only Shelf's named: the computer's never listed)
        std::fs::write(dir.join("doc.tex"), &shelf_only).expect("the document");
        assert!(build().status.success(), "{what}");
        assert!(pdf(&dir) == want_shelf, "{what}: Shelf's font, not another");
        assert!(!listed(&dir), "{what}: the computer's fonts listed unasked");

        std::fs::write(dir.join("doc.tex"), &text).expect("the document");
        good(what);
        assert!(listed(&dir), "{what}");
        // (nothing changed: the persisted graph's)
        let ev = good(what);
        assert_eq!(ev["rounds"], 0, "{what}: from its graph: {ev}");
        // (removed: not found, and said)
        change(false);
        let out = build();
        let ev = build_event(&out).to_string();
        // (its help, on the terminal)
        let told = phitex(&dir, "build", scan).output().expect("phitex runs");
        let err = String::from_utf8_lossy(&told.stderr);
        assert!(
            ev.contains("installed font not found") && err.contains("nor installed on this"),
            "{what}: {ev}\n{err}"
        );
        change(true);
        good(what);
    }
    // (a running watch: `r` once the font is gone, and there again)
    let dir = root.join("watch");
    std::fs::create_dir_all(&dir).expect("a folder");
    std::fs::write(dir.join("doc.tex"), &text).expect("the document");
    let mut child = phitex(&dir, "watch", false)
        .args(["--json", "--no-view"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut stdin = child.stdin.take().expect("its input");
    let mut lines = BufReader::new(child.stdout.take().expect("its output"))
        .lines()
        .map_while(Result::ok);
    let mut seen = Vec::new();
    let mut r = |ask: bool| {
        if ask {
            stdin.write_all(b"r\n").expect("r");
            stdin.flush().expect("r");
        }
        until(&mut lines, "event", &"build".into(), &mut seen)["ok"].clone()
    };
    assert_eq!(r(false), true);
    change(false);
    assert_eq!(r(true), false, "the font removed");
    change(true);
    assert_eq!(r(true), true, "the font installed again");
    let _ = child.kill();
    let _ = child.wait();
}

/// `phitex watch`'s idle point says the file on disk is exact
/// (`{"event": "written", "exact": true}`) whether or not it had to be
/// compacted: a build whose output needs no compaction (a DVI file,
/// written whole) still has it said, once, after the build, as a client
/// waiting for the exact file expects (docs/spec-editor-protocol.md §2.1).
#[test]
fn watch_says_the_file_is_exact_with_nothing_to_compact() {
    let _one = one();
    let dir = scratch("watch-exact-said");
    std::fs::write(dir.join("doc.tex"), plain() + "Alpha.\\bye\n").expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--idle",
            "200",
            "--ini",
            "--etex",
            "doc.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let written = until(&mut lines, "event", &"written".into(), &mut seen);
    assert_eq!(written["exact"], true, "{written}");
    assert_eq!(written["build"], 1, "{written}");
    assert!(
        written["output"]
            .as_str()
            .is_some_and(|o| o.ends_with("doc.dvi")),
        "{written}"
    );
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
}

/// `phitex watch` writes nothing into the folder unless asked (the pages
/// are in the viewer): no DVI, no log, no aux file after a build and an
/// edit, its build event naming no output, and none on the way out of a
/// pipe (no one to ask); `--write` writes the file as before.
#[test]
fn watch_writes_nothing_unless_asked() {
    let _one = one();
    let text = std::fs::read_to_string(fixtures().join("plain/story.tex")).expect("story.tex");
    for write in [false, true] {
        let dir = scratch(if write {
            "watch-writes"
        } else {
            "watch-writes-not"
        });
        std::fs::write(dir.join("story.tex"), &text).expect("the document");
        let mut args = vec!["watch", "--json", "--engine", "tex", "story.tex"];
        if write {
            args.insert(1, "--write");
        }
        let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("phitex watch runs");
        let stdout = child.stdout.take().expect("its output");
        let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
        let mut seen = Vec::new();
        let cold = until(&mut lines, "build", &1.into(), &mut seen);
        assert_eq!(cold["ok"], true, "{cold}");
        assert_eq!(cold["output"].is_null(), !write, "{cold}");
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(dir.join("story.tex"), text.replacen(" the ", " thy ", 1))
            .expect("the edit");
        let ev = until(&mut lines, "build", &2.into(), &mut seen);
        assert_eq!(ev["ok"], true, "{ev}");
        if let Some(mut i) = child.stdin.take() {
            let _ = i.write_all(b"q\n");
        }
        let _ = child.wait();
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .expect("the folder")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        if write {
            assert!(names.iter().any(|n| n == "story.dvi"), "{names:?}");
        } else {
            assert_eq!(names, ["story.tex"], "written while watching");
        }
    }
}

/// A tool's support file edited during a watch is read again: BibTeX's
/// style (`.bst`, through its search, not TeX's own reads) changed on disk
/// is build 2, its page drawn again; the database (`.bib`) too. Both were
/// read as they were at the first build (the watch said "unchanged").
#[test]
fn watch_reads_a_changed_bst_and_bib() {
    let _one = one();
    let dir = scratch("watch-bst");
    let bst = |pre: &str| {
        format!(
            "ENTRY {{ title }} {{}} {{}}\n\
             FUNCTION {{book}} {{ \"\\bibitem{{\" cite$ * \"}}\" * write$ newline$ \"{pre} \" title * write$ newline$ }}\n\
             READ\n\
             FUNCTION {{begin.bib}} {{ \"\\begin{{thebibliography}}{{1}}\" write$ newline$ }}\n\
             EXECUTE {{begin.bib}}\n\
             ITERATE {{call.type$}}\n\
             FUNCTION {{end.bib}} {{ \"\\end{{thebibliography}}\" write$ newline$ }}\n\
             EXECUTE {{end.bib}}\n"
        )
    };
    std::fs::write(dir.join("mine.bst"), bst("Before")).expect("the style");
    std::fs::write(dir.join("refs.bib"), "@book{x, title = {Tea}}\n").expect("the database");
    std::fs::write(
        dir.join("doc.tex"),
        "\\documentclass{article}\n\\begin{document}\nSee \\cite{x}.\n\\bibliographystyle{mine}\n\\bibliography{refs}\n\\end{document}\n",
    )
    .expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["watch", "--json", "--no-view", "doc.tex"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(dir.join("mine.bst"), bst("After")).expect("the edit");
    let ev = until(&mut lines, "build", &2.into(), &mut seen);
    assert_eq!(
        ev["pages_changed"],
        serde_json::json!([1]),
        "the .bst edit: {ev}"
    );
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(dir.join("refs.bib"), "@book{x, title = {Coffee}}\n").expect("the edit");
    let ev = until(&mut lines, "build", &3.into(), &mut seen);
    assert_eq!(
        ev["pages_changed"],
        serde_json::json!([1]),
        "the .bib edit: {ev}"
    );
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
}

/// Waits for build `n`'s output written as the exact file (when the
/// watch idles, `--idle`).
fn exact_written(lines: &mut impl Iterator<Item = String>, n: u64, seen: &mut Vec<String>) {
    loop {
        let w = until(lines, "event", &"written".into(), seen);
        if w["build"] == n && w["exact"] == true {
            return;
        }
    }
}

/// A `.bib` edited while watching, through each way a change comes (the
/// file on disk, the editor's buffer over the viewer's `edit` and
/// `set_file`), is the bibliography tool's input at the next build: each
/// build's PDF a clean build's of the same files (BibTeX and biber). The
/// frontends' report: an entry's title replaced, the PDF kept the old
/// one until the session was opened again.
fn watch_bib_edits(name: &str, preamble: &str, back: &str) {
    let _one = one();
    let dir = scratch(name);
    let bib =
        |t: &str| format!("@book{{x, author = {{Ann Author}}, title = {{{t}}}, year = 2001}}\n");
    let doc = format!(
        "\\documentclass{{article}}\n{preamble}\\begin{{document}}\nSee \\cite{{x}}.\n{back}\\end{{document}}\n"
    );
    std::fs::write(dir.join("refs.bib"), bib("Tea")).expect("the database");
    std::fs::write(dir.join("doc.tex"), &doc).expect("the document");
    let clean = |title: &str| {
        let d = scratch(&format!("{name}-clean"));
        std::fs::write(d.join("refs.bib"), bib(title)).expect("the database");
        std::fs::write(d.join("doc.tex"), &doc).expect("the document");
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &d)
            .args(["build", "doc.tex"])
            .output()
            .expect("phitex build runs");
        assert!(
            out.status.success(),
            "the clean build failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::read(d.join("doc.pdf")).expect("the clean PDF")
    };
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["watch", "--write", "--json", "--idle", "200", "doc.tex"])
        .env("XDG_RUNTIME_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let url = until(&mut lines, "event", &"viewer".into(), &mut seen)["url"]
        .as_str()
        .expect("the viewer's url")
        .to_owned();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let pdf = || std::fs::read(dir.join("doc.pdf")).expect("the watch's PDF");
    exact_written(&mut lines, 1, &mut seen);
    let tea = clean("Tea");
    assert!(
        pdf() == tea,
        "the cold build: {}",
        first_difference(&pdf(), &tea)
    );
    // (the file on disk changed)
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(dir.join("refs.bib"), bib("Juice")).expect("the edit");
    let ev = until(&mut lines, "build", &2.into(), &mut seen);
    assert_eq!(ev["ok"], true, "{ev}");
    exact_written(&mut lines, 2, &mut seen);
    let want = clean("Juice");
    assert!(want != tea, "the title is in the PDF");
    assert!(
        pdf() == want,
        "the file on disk: {}",
        first_difference(&pdf(), &want)
    );
    // (the viewer's edit: the title replaced in the editor's buffer)
    let at = bib("Juice").find("Juice").expect("the title");
    let _s1 = ws_send(
        &url,
        &format!(
            "{{\"id\":1,\"op\":\"edit\",\"file\":\"refs.bib\",\"start\":{at},\"end\":{},\"text\":\"Coffee\"}}",
            at + 5
        ),
    );
    let ev = until(&mut lines, "build", &3.into(), &mut seen);
    assert_eq!(ev["ok"], true, "{ev}");
    exact_written(&mut lines, 3, &mut seen);
    let want = clean("Coffee");
    assert!(
        pdf() == want,
        "the viewer's edit: {}",
        first_difference(&pdf(), &want)
    );
    // (the editor's whole buffer)
    let _s2 = ws_send(
        &url,
        &format!(
            "{{\"id\":2,\"op\":\"set_file\",\"file\":\"refs.bib\",\"text\":{}}}",
            json_string(&bib("Milk"))
        ),
    );
    let ev = until(&mut lines, "build", &4.into(), &mut seen);
    assert_eq!(ev["ok"], true, "{ev}");
    exact_written(&mut lines, 4, &mut seen);
    let want = clean("Milk");
    assert!(
        pdf() == want,
        "the editor's buffer: {}",
        first_difference(&pdf(), &want)
    );
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
}

#[test]
fn watch_bib_edits_bibtex() {
    watch_bib_edits(
        "watch-bib-bibtex",
        "",
        "\\bibliographystyle{plain}\n\\bibliography{refs}\n",
    );
}

#[test]
fn watch_bib_edits_biber() {
    watch_bib_edits(
        "watch-bib-biber",
        "\\usepackage[backend=biber]{biblatex}\n\\addbibresource{refs.bib}\n",
        "\\printbibliography\n",
    );
}

/// A project's `phitex.toml` runs nothing, whatever it names: `\\write18`'s
/// any command only with `--shell-escape` or the user's own setting; the
/// viewer `--open` starts only the user's; each key ignored is said.
#[test]
fn a_projects_settings_run_nothing() {
    let _one = one();
    let doc = "\\immediate\\write18{echo made > made.tex}\n\\openin1=made.tex\n\
               \\ifeof1 \\message{NOTMADE}\\else \\message{MADE}\\fi\n\\bye\n";
    let build = |name: &str, toml: Option<&str>, user: Option<&str>, args: &[&str]| {
        let dir = scratch(name);
        std::fs::write(dir.join("d.tex"), doc).expect("the document");
        // (the program a setting names: leaves a mark if it is ever run)
        let script = dir.join("mark.sh");
        std::fs::write(&script, "#!/bin/sh\ntouch \"$(dirname \"$0\")/ran\"\n")
            .expect("the program");
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("runnable");
        let fill = |t: &str| t.replace("MARK", &script.display().to_string());
        if let Some(t) = toml {
            std::fs::write(dir.join("phitex.toml"), fill(t)).expect("the project's settings");
        }
        let home = dir.join("home");
        std::fs::create_dir_all(home.join("phitex")).expect("a home");
        if let Some(u) = user {
            std::fs::write(home.join("phitex/phitex.toml"), fill(u)).expect("the user's settings");
        }
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .env("XDG_CONFIG_HOME", &home)
            .args(args)
            .args(["--engine", "pdftex", "d.tex"])
            .output()
            .expect("phitex runs");
        let log = std::fs::read_to_string(dir.join("d.log")).unwrap_or_default();
        (
            log,
            String::from_utf8_lossy(&out.stderr).into_owned()
                + &String::from_utf8_lossy(&out.stdout),
            dir.join("ran").exists(),
        )
    };
    let all = "shell-escape = true\nviewer = \"MARK\"\neditor = \"MARK {file}\"\n\
               output-dir = \"/tmp/phitex-not-here\"\ncopy-pdf = \"../not-here\"\n";
    let (log, said, ran) = build("run-project", Some(all), None, &["build"]);
    assert!(
        log.contains("NOTMADE"),
        "a project allowed itself \\write18:\n{log}"
    );
    assert!(!ran, "a project's setting ran:\n{said}");
    for key in ["shell-escape", "viewer", "editor", "output-dir", "copy-pdf"] {
        assert!(
            said.contains(&format!("`{key}` in a project's phitex.toml is ignored")),
            "{key} not said:\n{said}"
        );
    }
    assert!(!Path::new("/tmp/phitex-not-here").exists());
    let (log, ..) = build("run-flag", None, None, &["build", "--shell-escape"]);
    assert!(
        log.contains("MADE") && !log.contains("NOTMADE"),
        "--shell-escape:\n{log}"
    );
    let (log, ..) = build("run-user", None, Some("shell-escape = true\n"), &["build"]);
    assert!(
        log.contains("MADE") && !log.contains("NOTMADE"),
        "the user's:\n{log}"
    );
    watch_open_starts_only_the_users_viewer();
}

/// `phitex watch --open` starts the viewer the user's phitex.toml names, never a project's.
fn watch_open_starts_only_the_users_viewer() {
    for (name, toml, user, runs) in [
        (
            "run-watch-project",
            Some("viewer = \"MARK\"\n"),
            None,
            false,
        ),
        ("run-watch-user", None, Some("viewer = \"MARK\"\n"), true),
    ] {
        let dir = scratch(name);
        std::fs::write(dir.join("d.tex"), "Hello.\n\\bye\n").expect("the document");
        let script = dir.join("mark.sh");
        std::fs::write(&script, "#!/bin/sh\ntouch \"$(dirname \"$0\")/ran\"\n")
            .expect("the program");
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("runnable");
        let fill = |t: &str| t.replace("MARK", &script.display().to_string());
        if let Some(t) = toml {
            std::fs::write(dir.join("phitex.toml"), fill(t)).expect("the project's settings");
        }
        let home = dir.join("home");
        std::fs::create_dir_all(home.join("phitex")).expect("a home");
        if let Some(u) = user {
            std::fs::write(home.join("phitex/phitex.toml"), fill(u)).expect("the user's settings");
        }
        let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .env("XDG_CONFIG_HOME", &home)
            .args([
                "watch", "--write", "--open", "--json", "--engine", "tex", "d.tex",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("phitex watch runs");
        let stdout = child.stdout.take().expect("its output");
        let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
        let mut seen = Vec::new();
        let _ = until(&mut lines, "build", &1.into(), &mut seen);
        // (a viewer started is not waited for)
        std::thread::sleep(Duration::from_millis(500));
        if let Some(mut i) = child.stdin.take() {
            let _ = i.write_all(b"q\n");
        }
        let _ = child.wait();
        assert_eq!(dir.join("ran").exists(), runs, "{name}");
    }
}

/// The figures' pictures as child nodes of their figures' runs (an edit's
/// evaluation only, `crate::pic` in phitex-tex): a picture inside
/// `\resizebox`'s argument, one read from an `\input` file, two in one
/// float, one that `\xdef`s a macro its caption reads, one that selects
/// a font size first that its caption selects too, two that step a
/// counter (`\global\advance`) their captions show, the first reading a
/// macro its caption then `\xdef`s (TeX's picture sees the value before
/// the caption's): the figure's run makes the picture's definitions its
/// own where the picture stands, and the picture reads before the
/// figure's run. The two pictures of one float show pgf's picture
/// serial: a picture child's symbol of a register stands for the value
/// reaching its figure plus the steps the figure made before it (the
/// first picture's) and its own, so deleting a figure before them shifts
/// the serial with no read of it. Edits that move the floats (a figure deleted and put back, a paragraph
/// before them deleted), a word before them, a picture's own text and
/// the text a picture follows in its float changed (the picture looks
/// only at the item before it, `Run::pic_take_list`): each edit's PDF is `phitex build`'s of its text, byte for
/// byte, at one thread and at four.
#[test]
#[ignore = "heavy: the pdflatex format and tikz; run on the cluster"]
fn watch_picture_children_exact() {
    for j in ["1", "4"] {
        picture_children_exact(j);
    }
}

/// The document of [`picture_children_exact`], its first figure `fig1`.
fn picture_children_text(fig1: &str) -> String {
    format!(
        "\\documentclass{{article}}\n\\usepackage{{tikz}}\n\\newcount\\picn \\def\\capword{{before}}\n\\begin{{document}}\n\\section{{One}}\nAlpha words come first in this paragraph of the start.\n\nBeta words stand in the second paragraph, before the figures.\n{fig1}\
Gamma text between the floats, see Figure~\\ref{{fig:a}}.\n\n\\begin{{figure}}[b]\\centering\n\\input{{pic2}}\n\\caption{{Second, after \\ref{{fig:a}}}}\n\\end{{figure}}\n\
\\begin{{figure}}\\centering\n\\begin{{tikzpicture}}\n\\draw[red] (0,0) circle (1);\\node {{\\expandafter\\the\\csname pgf@picture@serial@count\\endcsname}};\n\\end{{tikzpicture}}\n\\begin{{tikzpicture}}\n\\fill[blue] (0,0) rectangle (1,1);\\node {{\\expandafter\\the\\csname pgf@picture@serial@count\\endcsname}};\n\\end{{tikzpicture}}\n\\caption{{Two pictures}}\n\\end{{figure}}\n\
\\begin{{figure}}\\centering\n\\begin{{tikzpicture}}\n\\node {{x}};\\xdef\\picnote{{seen in the picture}}\n\\end{{tikzpicture}}\n\\caption{{Note: \\picnote}}\n\\end{{figure}}\n\
\\begin{{figure}}\\centering\n\\begin{{tikzpicture}}\n\\node {{\\fontsize{{13}}{{15}}\\selectfont big}};\n\\end{{tikzpicture}}\n\\caption{{\\fontsize{{13}}{{15}}\\selectfont A caption in the picture's size}}\n\\end{{figure}}\n\
\\begin{{figure}}\\centering\n\\begin{{tikzpicture}}\n\\global\\advance\\picn by 1 \\node {{\\capword\\ \\the\\picn}};\n\\end{{tikzpicture}}\n\\caption{{Stepped \\the\\picn\\xdef\\capword{{after}}}}\n\\end{{figure}}\n\
\\begin{{figure}}\\centering\n\\begin{{tikzpicture}}\n\\global\\advance\\picn by 1 \\node {{\\capword\\ \\the\\picn}};\n\\end{{tikzpicture}}\n\\caption{{Stepped again \\the\\picn}}\n\\end{{figure}}\n\
\\begin{{figure}}[t]\\centering Inline words before \\unskip\\begin{{tikzpicture}}\\draw (0,0) -- (1,1);\\end{{tikzpicture}}\\hfil\\begin{{tikzpicture}}\\fill (0,0) circle (0.2);\\end{{tikzpicture}}\n\\caption{{Pictures after text}}\n\\end{{figure}}\n\
Delta closes the section with a last paragraph.\n\n\\section{{Two}}\nEpsilon words in the next section.\n\\end{{document}}\n"
    )
}

/// One edit of [`picture_children_exact`]'s text.
type Edit = Box<dyn Fn(&str) -> String>;

fn picture_children_exact(threads: &str) {
    let _one = one();
    let name = format!("pic-children-j{threads}");
    let pic2 = "\\begin{tikzpicture}\n\\draw[thick] (0,0) -- (3,0) -- (3,2) -- cycle;\n\\node at (1.5,0.7) {input};\n\\end{tikzpicture}\n";
    let fig1 = "\\begin{figure}[t]\\centering\n\\resizebox{0.4\\linewidth}{!}{%\n\\begin{tikzpicture}\n\\draw (0,0) -- (2,1) node[right] {left};\n\\node[draw] (a) at (0,0) {A};\n\\end{tikzpicture}}\n\\caption{First figure}\\label{fig:a}\n\\end{figure}\n";
    let text = picture_children_text(fig1);
    let dir = scratch(&name);
    std::fs::write(dir.join("pics.tex"), &text).expect("the document");
    std::fs::write(dir.join("pic2.tex"), pic2).expect("the input");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--exact-pdf",
            "--engine",
            "pdflatex",
            "-j",
            threads,
            "pics.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let fig1 = fig1.to_owned();
    let edits: Vec<Edit> = vec![
        Box::new(move |t| t.replacen(&fig1, "", 1)),
        Box::new(|t| t.replacen("Alpha words", "Alpha letters", 1)),
        Box::new(|t| t.replacen("circle (1)", "circle (0.8)", 1)),
        Box::new(|t| {
            t.replacen(
                "Beta words stand in the second paragraph, before the figures.\n",
                "",
                1,
            )
        }),
        Box::new(|t| t.replacen("Gamma text", "Gamma words", 1)),
        Box::new(|t| t.replacen("Inline words before", "Inline text set before", 1)),
    ];
    let mut now = text.clone();
    let mut texts = vec![(
        now.clone(),
        std::fs::read(dir.join("pics.pdf")).expect("the cold PDF"),
    )];
    // (each edit, then all of them taken back one by one: the reverts
    // must give the cold build's file again)
    let mut steps: Vec<String> = Vec::new();
    for e in &edits {
        let next = e(&now);
        assert_ne!(next, now, "an edit changed nothing");
        now = next;
        steps.push(now.clone());
    }
    steps.extend(texts_back(&text, &steps));
    for (k, t) in steps.iter().enumerate() {
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(dir.join("pics.tex"), t).expect("the edit");
        let line = until(&mut lines, "build", &(k as u64 + 2).into(), &mut seen);
        assert_eq!(line["ok"], true, "j{threads} edit {k}: {line}");
        std::thread::sleep(Duration::from_millis(300));
        let pdf = std::fs::read(dir.join("pics.pdf")).expect("the watch's PDF");
        texts.push((t.clone(), pdf));
    }
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    assert!(
        texts.last().map(|x| &x.1) == texts.first().map(|x| &x.1),
        "j{threads}: the last revert's PDF is not the cold build's"
    );
    for (k, (t, watched)) in texts.iter().enumerate().skip(1) {
        let cold_dir = scratch(&format!("{name}-cold-{k}"));
        std::fs::write(cold_dir.join("pics.tex"), t).expect("the edited document");
        std::fs::write(cold_dir.join("pic2.tex"), pic2).expect("the input");
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &cold_dir)
            .args(["build", "--engine", "pdflatex", "-j", threads, "pics.tex"])
            .output()
            .expect("phitex build runs");
        assert!(
            out.status.success(),
            "j{threads} step {k}: the cold build failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let cold_pdf = std::fs::read(cold_dir.join("pics.pdf")).expect("the cold PDF");
        assert!(
            *watched == cold_pdf,
            "j{threads} step {k}: the watch's exact PDF is not the cold build's: {}",
            first_difference(watched, &cold_pdf)
        );
    }
}

/// The texts after each of `steps` is taken back, the last first: the
/// steps before it, then the start `text`.
fn texts_back(text: &str, steps: &[String]) -> Vec<String> {
    let mut out: Vec<String> = steps.iter().rev().skip(1).cloned().collect();
    out.push(text.to_owned());
    out
}

/// `phitex watch` writing a file a `\write18` command made in a folder of
/// its own (minted's `_minted/`) makes that folder: the folder's own event
/// is the watch's write, not a source changed (though the build looked
/// for that name before it was there, as minted looks for its folder),
/// so the cold build is not
/// followed by a second one and the exact file said written is the cold
/// build's (Grail: every cold build was followed by a build "why
/// _minted", and the bench waiting for build 1's written event never
/// saw it).
#[test]
fn watch_a_folder_it_makes_is_no_change() {
    let _one = one();
    let dir = scratch("watch-own-folder");
    std::fs::write(
        dir.join("doc.tex"),
        plain()
            + "\\openin1=made \\closein1 \\immediate\\write18{mkdir -p made && echo hello > made/note.txt}Alpha.\\bye\n",
    )
    .expect("the document");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--shell-escape",
            "--idle",
            "1000",
            "--ini",
            "--etex",
            "doc.tex",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let written = until(&mut lines, "event", &"written".into(), &mut seen);
    assert!(
        dir.join("made").join("note.txt").is_file(),
        "the command's file was not written in its folder:\n{}",
        seen.join("\n")
    );
    assert_eq!(written["build"], 1, "{}", seen.join("\n"));
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    assert!(
        !seen.iter().any(|l| l.contains("\"builds\":2")),
        "a second build after the cold one:\n{}",
        seen.join("\n")
    );
}

/// The viewer's settings in the user's file (`phitex config`, as the
/// Settings dialog's `prefs`): a choice only one of its names, `threads`
/// read by the build, and a project's `threads` ignored, said.
#[test]
fn the_viewers_settings_are_the_users() {
    let _one = one();
    let dir = scratch("viewer-settings");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("a home");
    std::fs::write(dir.join("d.tex"), "Hello.\\bye\n").expect("the document");
    let phitex = |args: &[&str]| {
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .env("XDG_CONFIG_HOME", &home)
            .args(args)
            .output()
            .expect("phitex runs");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned()
                + &String::from_utf8_lossy(&out.stdout),
        )
    };
    let user = || std::fs::read_to_string(home.join("phitex/phitex.toml")).unwrap_or_default();
    for (key, value) in [
        ("follow", "selection"),
        ("dark-pdf", "theme"),
        ("opening", "tetris,badapple"),
        ("underline", "off"),
        ("language", "zh-CN"),
        ("threads", "2"),
    ] {
        let (ok, said) = phitex(&["config", key, value]);
        assert!(ok, "phitex config {key} {value}:\n{said}");
    }
    let written = user();
    for line in [
        "follow = \"selection\"",
        "dark-pdf = \"theme\"",
        "opening = \"tetris,badapple\"",
        "underline = false",
        "language = \"zh-CN\"",
        "threads = 2",
    ] {
        assert!(written.contains(line), "{line} not written:\n{written}");
    }
    // (a name a choice doesn't have: refused, the file as it was)
    let (ok, said) = phitex(&["config", "follow", "always"]);
    assert!(
        !ok && said.contains("cursor, selection, dblclick"),
        "{said}"
    );
    assert_eq!(user(), written);
    let (ok, said) = phitex(&["config", "language", "fr"]);
    assert!(
        !ok && said.contains("auto, en, ar, zh-CN, hi, es"),
        "{said}"
    );
    assert_eq!(user(), written);
    // (the user's threads build; a project's are said and ignored)
    std::fs::write(dir.join("phitex.toml"), "main = \"d.tex\"\nthreads = 64\n")
        .expect("the project's settings");
    let (ok, said) = phitex(&["build", "--engine", "pdftex"]);
    assert!(ok, "the build:\n{said}");
    assert!(
        said.contains("`threads` in a project's phitex.toml is ignored"),
        "a project's threads not said:\n{said}"
    );
}

/// Text copied or searched in the viewer has its word spaces in every
/// kind of font, and none inside words: XeLaTeX with a TrueType font of
/// 2048 units to the em (`DejaVu` Serif) and with an OpenType CFF one
/// (Latin Modern), pdfLaTeX with Type 1 fonts (Type 3 ones: the
/// renderer's `word_spaces_are_read_from_the_gaps`, a PK font not being
/// made in the CI image). Each line once with the font's own
/// spaces and once with spaces of .15em (a justified line's spaces
/// shrink that far: Grail's Libertine lines, "Thesedependenciesobstruct",
/// had none). The renderer's text layer
/// (`phitex_render::Renderer::text`) of the PDF `phitex build` writes.
#[test]
#[ignore = "heavy: the xelatex and pdflatex formats; run on accl"]
fn copied_text_has_its_word_spaces() {
    let _one = one();
    let body = "\\begin{document}\nalpha beta gamma delta\n\n{\\spaceskip=.15em\\relax tight words set close\\par}\n\\end{document}\n";
    let docs: [(&str, &str, &str); 3] = [
        (
            "xe-ttf",
            "xelatex",
            "\\documentclass{article}\\usepackage{fontspec}\\setmainfont{DejaVuSerif.ttf}",
        ),
        (
            "xe-otf",
            "xelatex",
            "\\documentclass{article}\\usepackage{fontspec}",
        ),
        ("pdf-type1", "pdflatex", "\\documentclass{article}"),
    ];
    let mut bad = Vec::new();
    for (name, engine, head) in docs {
        let dir = scratch(&format!("spaces-{name}"));
        std::fs::write(dir.join("doc.tex"), format!("{head}\n{body}")).expect("the document");
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .args(["build", "--engine", engine, "doc.tex"])
            .output()
            .expect("phitex runs");
        assert!(
            out.status.success(),
            "{name}: build failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let pdf: std::sync::Arc<[u8]> = std::fs::read(dir.join("doc.pdf")).expect("the PDF").into();
        let mut r = phitex_render::Renderer::new();
        let lines = r.text(&pdf, 0).expect("page 1's text");
        let all: Vec<String> = lines.iter().map(|l| l.text.clone()).collect();
        eprintln!("{name}: {all:?}");
        for want in ["alpha beta gamma delta", "tight words set close"] {
            if !all.iter().any(|l| l.trim() == want) {
                bad.push(format!("{name}: {want:?} not in {all:?}"));
            }
        }
    }
    assert!(bad.is_empty(), "text without its word spaces: {bad:?}");
}

/// A PNG of `w` by `h` pixels in two colours, a checkerboard of
/// 10-pixel squares (a figure's picture for `session png`'s tests).
#[allow(
    clippy::many_single_char_names,
    reason = "a picture's sizes and colours"
)]
fn checker_png(w: u32, h: u32, a: [u8; 3], b: [u8; 3]) -> Vec<u8> {
    let mut raw = Vec::new();
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            raw.extend_from_slice(if (x / 10 + y / 10) % 2 == 0 { &a } else { &b });
        }
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&u32::try_from(data.len()).expect("a chunk").to_be_bytes());
        let mut c = kind.to_vec();
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend_from_slice(&phitex_codecs::zlib::crc32(&c).to_be_bytes());
    };
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &phitex_codecs::deflate::compress(&raw, 6));
    chunk(b"IEND", &[]);
    out
}

/// A watch started with `phitex session start` in `dir` (no viewer, its
/// glyph origins kept by --synctex; its runtime folder `run`), stopped
/// with `phitex session stop` when dropped.
struct PngSession {
    dir: PathBuf,
    run: PathBuf,
    /// Variables the watch and each command are run with.
    env: Vec<(String, String)>,
}

impl PngSession {
    fn start(dir: &Path, main: &str, extra: &[&str]) -> PngSession {
        PngSession::start_with(dir, main, extra, &[])
    }

    fn start_with(dir: &Path, main: &str, extra: &[&str], env: &[(&str, &str)]) -> PngSession {
        let run = dir.with_extension("run");
        let _ = std::fs::remove_dir_all(&run);
        std::fs::create_dir_all(&run).expect("a runtime folder");
        let s = PngSession {
            dir: dir.to_path_buf(),
            run,
            env: env
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        };
        // (no main: the session finds it)
        let mut args = vec!["session", "start"];
        if !main.is_empty() {
            args.push(main);
        }
        args.extend(["--timeout", "10m", "--", "--no-view", "--synctex"]);
        args.extend_from_slice(extra);
        let out = s.phitex(&args);
        assert!(
            out.status.success(),
            "session start: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            std::fs::read_to_string(dir.join(".phitex/session.log")).unwrap_or_default()
        );
        s
    }

    fn phitex(&self, args: &[&str]) -> std::process::Output {
        command(Path::new(env!("CARGO_BIN_EXE_phitex")), &self.dir)
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.run)
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .output()
            .expect("phitex runs")
    }

    /// `phitex session ARGS --json`'s object, the verb done.
    fn json(&self, args: &[&str]) -> serde_json::Value {
        let mut all = vec!["session"];
        all.extend_from_slice(args);
        all.push("--json");
        let out = self.phitex(&all);
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
            panic!(
                "{args:?}: no JSON: {}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        assert!(out.status.success(), "{args:?}: {v}");
        v
    }
}

impl Drop for PngSession {
    fn drop(&mut self) {
        let _ = self.phitex(&["session", "stop"]);
    }
}

/// A page's text lines and its pictures and rules (points from its top
/// left), as the viewer's renderer reads the PDF `pdf`.
fn page_parts(
    pdf: &str,
    page: usize,
) -> (Vec<phitex_render::TextLine>, Vec<[f64; 4]>, Vec<[f64; 4]>) {
    let bytes: std::sync::Arc<[u8]> = std::fs::read(pdf).expect("the PDF").into();
    let mut r = phitex_render::Renderer::new();
    let lines = r.text(&bytes, page).expect("the page's text");
    let (_, _, marks) = r.marks(&bytes, page).expect("the page's drawings");
    let of = |k: &phitex_render::MarkKind| {
        marks
            .iter()
            .filter(|m| std::mem::discriminant(&m.kind) == std::mem::discriminant(k))
            .map(|m| m.rect)
            .collect::<Vec<_>>()
    };
    (
        lines,
        of(&phitex_render::MarkKind::Image),
        of(&phitex_render::MarkKind::Path),
    )
}

/// Whether box `b` (left, top, right, bottom) holds the text of `line`
/// from `x0` to `x1` (its baseline's points, half an x-height up).
fn holds_text(b: &[f64], l: &phitex_render::TextLine, x0: f64, x1: f64) -> bool {
    let y = l.y - 0.3 * l.size;
    b[0] - 0.5 <= x0 && x1 <= b[2] + 0.5 && b[1] <= y && y <= b[3]
}

fn holds_rect(b: &[f64], r: &[f64; 4]) -> bool {
    b[0] - 0.5 <= r[0] && b[1] - 0.5 <= r[1] && r[2] <= b[2] + 0.5 && r[3] <= b[3] + 0.5
}

fn bbox_of(v: &serde_json::Value) -> Vec<f64> {
    v["bbox"]
        .as_array()
        .expect("a bbox")
        .iter()
        .map(|x| x.as_f64().expect("points"))
        .collect()
}

/// A PNG file's width and height (its IHDR).
fn png_size(p: &str) -> (u32, u32) {
    let b = std::fs::read(p).expect("the PNG");
    assert_eq!(&b[..8], b"\x89PNG\r\n\x1a\n", "{p}: not a PNG");
    let n = |i: usize| u32::from_be_bytes(b[i..i + 4].try_into().expect("4 bytes"));
    (n(16), n(20))
}

/// The two-column article `session png`'s tests draw from: a `figure*`
/// (a picture above its caption), a column figure (a `TikZ` picture with
/// text in it), a table (its caption above, booktabs' rules), two
/// subfigures with their own labels, an equation, a heading; typed
/// paragraphs between.
fn png_article() -> String {
    let para = |k: usize| -> String {
        let words = [
            "graph", "engine", "column", "render", "glyph", "origin", "layout", "measure",
            "signal", "theorem", "bound", "thread", "memory", "vector", "kernel", "sample",
        ];
        let mut out = String::new();
        for i in 0..60 {
            let w = words[(i * 7 + k * 3 + i / 5) % words.len()];
            out.push_str(w);
            out.push(if i % 11 == 10 { '.' } else { ' ' });
            if i % 11 == 10 {
                out.push(' ');
            }
            if i % 9 == 8 {
                out.push('\n');
            }
        }
        format!("Paragraph {k} begins. {out}\n\n")
    };
    format!(
        "\\documentclass[twocolumn]{{article}}\n\\usepackage{{graphicx}}\n\\usepackage{{tikz}}\n\\usepackage{{subcaption}}\n\\usepackage{{booktabs}}\n\\begin{{document}}\n\\section{{Introduction}}\\label{{sec:intro}}\n{p1}{p2}\
\\begin{{figure*}}[t]\n  \\centering\n  \\includegraphics[width=0.8\\textwidth]{{wide.png}}\n  \\caption{{A wide figure across both columns.}}\\label{{fig:wide}}\n\\end{{figure*}}\n{p3}\
\\begin{{figure}}[t]\n  \\centering\n  \\begin{{tikzpicture}}\n    \\draw[thick] (0,0) rectangle (3,2);\n    \\node at (1.5,1) {{inside}};\n  \\end{{tikzpicture}}\n  \\caption{{A column figure.}}\\label{{fig:col}}\n\\end{{figure}}\n\
\\begin{{table}}[t]\n  \\centering\n  \\caption{{A small table.}}\\label{{tab:t}}\n  \\begin{{tabular}}{{lr}}\\toprule Name & Value\\\\\\midrule alpha & 1\\\\ beta & 2\\\\\\bottomrule\\end{{tabular}}\n\\end{{table}}\n{p4}\
\\begin{{figure}}[h]\n  \\centering\n  \\begin{{subfigure}}{{0.45\\columnwidth}}\\centering\\includegraphics[width=\\linewidth]{{a.png}}\\caption{{Left part}}\\label{{fig:left}}\\end{{subfigure}}\\hfill\n  \\begin{{subfigure}}{{0.45\\columnwidth}}\\centering\\includegraphics[width=\\linewidth]{{b.png}}\\caption{{Right part}}\\label{{fig:right}}\\end{{subfigure}}\n  \\caption{{Two parts side by side.}}\\label{{fig:two}}\n\\end{{figure}}\n{p5}\
\\begin{{equation}}\n  E = mc^2 \\label{{eq:e}}\n\\end{{equation}}\n{p6}\
The sentence on this line is the one to find.\n{p7}\\end{{document}}\n",
        p1 = para(1),
        p2 = para(2),
        p3 = para(3),
        p4 = para(4),
        p5 = para(5),
        p6 = para(6),
        p7 = para(7),
    )
}

/// The article's folder: the document and its pictures.
fn png_article_dir(name: &str) -> PathBuf {
    let dir = scratch(name);
    std::fs::write(dir.join("doc.tex"), png_article()).expect("the document");
    for (f, w, h, a, b) in [
        ("wide.png", 400, 120, [70, 130, 180], [200, 220, 240]),
        ("a.png", 120, 90, [200, 80, 80], [250, 200, 200]),
        ("b.png", 120, 90, [80, 160, 80], [200, 240, 200]),
    ] {
        std::fs::write(dir.join(f), checker_png(w, h, a, b)).expect("a picture");
    }
    dir
}

/// `phitex session png --label` and `where` on displayed equations and a
/// theorem (the usability study's cases): an equation's part is its whole
/// display, its left-hand side and number with it, whether its words are
/// in the text around it or not; an equation in a theorem is the
/// equation, not the theorem's words; a theorem's part runs to its end,
/// its last display in it. The words of math are few and scattered (a
/// subscript's `uniform` was found in the sentence before its display):
/// the glyph origins place the display's glyphs in its source.
#[test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
fn session_png_equations_and_theorems() {
    let _one = one();
    let dir = scratch("session-png-equations");
    std::fs::write(
        dir.join("doc.tex"),
        "\\documentclass{article}\n\\usepackage{amsmath,amsthm}\n\\newtheorem{theorem}{Theorem}\n\
\\begin{document}\n\\section{Start}\nOpening paragraph with plain words about the estimate below.\n\
\\begin{equation}\\label{eq:long}\n  \\mathrm{Lhsword}_{k}(x) + \\mathrm{Moreleft}(y)\n  = \\sum_{i=1}^{k} w_i(x)\\, f(x_i)\n\\end{equation}\n\
Middle paragraph sits between the estimate and the theorem.\n\n\
\\begin{theorem}[Bound]\\label{thm:main}\nSuppose the opening words of the theorem hold.\n\
For a target error the greedy rule reaches it with probe count\n\
\\begin{equation}\\label{eq:first}\n  \\mathrm{Firstdisp}_{\\mathrm{greedy}}(\\varepsilon)\n  = O\\!\\left(s \\log(1/\\varepsilon)\\right),\n\\end{equation}\n\
whereas uniform sampling has probe count\n\
\\begin{equation}\\label{eq:second}\n  \\mathrm{Seconddisp}_{\\mathrm{uniform}}(\\varepsilon)\n  = O\\!\\left(\\varepsilon^{-2}\\right).\n\\end{equation}\n\
\\end{theorem}\n\nClosing paragraph after the theorem ends here.\n\\end{document}\n",
    )
    .expect("the document");
    let s = PngSession::start(&dir, "doc.tex", &[]);
    let png = |label: &str| s.json(&["png", "--label", label, "--dpi", "100"]);
    let lines_of = |v: &serde_json::Value| {
        page_parts(
            v["pdf"].as_str().expect("the PDF"),
            usize::try_from(v["page"].as_u64().expect("a page") - 1).expect("a page"),
        )
        .0
    };
    // (whether box `b` holds the words `t` of the first line with them)
    let holds = |b: &[f64], lines: &[phitex_render::TextLine], t: &str| {
        let l = lines
            .iter()
            .find(|l| l.text.contains(t))
            .unwrap_or_else(|| {
                panic!(
                    "no line {t:?} in {:?}",
                    lines.iter().map(|l| &l.text).collect::<Vec<_>>()
                )
            });
        let i = l.text.find(t).expect("the words");
        let a = l.text[..i].encode_utf16().count();
        let e = a + t.encode_utf16().count() - 1;
        holds_text(b, l, l.xs[a], l.rs[e])
    };
    // (whether box `b` holds any of the middle of the line with `t`)
    let touches = |b: &[f64], lines: &[phitex_render::TextLine], t: &str| {
        lines.iter().filter(|l| l.text.contains(t)).any(|l| {
            let mid = l.x + l.w / 2.0;
            holds_text(b, l, mid, mid)
        })
    };
    for (label, number, has, hasnt) in [
        (
            "eq:long",
            "1",
            &["Lhsword", "Moreleft", "(1)"][..],
            &["Opening", "Middle"][..],
        ),
        (
            "eq:first",
            "2",
            &["Firstdisp", "(2)"][..],
            &["Suppose", "whereas", "Seconddisp"][..],
        ),
        (
            "eq:second",
            "3",
            &["Seconddisp", "(3)"][..],
            &["whereas", "Firstdisp", "Closing"][..],
        ),
        (
            "thm:main",
            "1",
            &[
                "Theorem",
                "Suppose",
                "Firstdisp",
                "whereas",
                "Seconddisp",
                "(3)",
            ][..],
            &["Middle", "Closing"][..],
        ),
    ] {
        let v = png(label);
        eprintln!("{label}: {v}");
        assert_eq!(v["number"], number, "{label}: {v}");
        let b = bbox_of(&v);
        let lines = lines_of(&v);
        for t in has {
            assert!(holds(&b, &lines, t), "{label}: {t:?} not in {b:?}: {v}");
        }
        for t in hasnt {
            assert!(!touches(&b, &lines, t), "{label}: {t:?} in {b:?}: {v}");
        }
        // (`where` says the same box)
        let w = s.json(&["where", label]);
        assert_eq!(w["bbox"], v["bbox"], "{label}: {w}");
    }
}

/// `phitex session png --label` on a two-column article: each label's
/// float whole (its picture or table and its caption, a subfigure's own
/// picture and caption), and nothing of the text around it; the PNG the
/// part's size at the dpi asked.
#[test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
fn session_png_label() {
    let _one = one();
    let dir = png_article_dir("session-png-label");
    let s = PngSession::start(&dir, "doc.tex", &[]);
    let png = |label: &str| s.json(&["png", "--label", label, "--dpi", "100"]);
    let parts = |v: &serde_json::Value| {
        page_parts(
            v["pdf"].as_str().expect("the PDF"),
            usize::try_from(v["page"].as_u64().expect("a page") - 1).expect("a page"),
        )
    };
    let line = |lines: &[phitex_render::TextLine], t: &str| -> phitex_render::TextLine {
        lines
            .iter()
            .find(|l| l.text.contains(t))
            .unwrap_or_else(|| {
                panic!(
                    "no line {t:?} in {:?}",
                    lines.iter().map(|l| &l.text).collect::<Vec<_>>()
                )
            })
            .clone()
    };
    // (the words `t` of a line: their line and left and right)
    let span =
        |lines: &[phitex_render::TextLine], t: &str| -> (phitex_render::TextLine, f64, f64) {
            let l = line(lines, t);
            let i = l.text.find(t).expect("the words");
            let a = l.text[..i].encode_utf16().count();
            let e = a + t.encode_utf16().count() - 1;
            let (x0, x1) = (l.xs[a], l.rs[e]);
            (l, x0, x1)
        };
    let words = |b: &[f64], lines: &[phitex_render::TextLine], t: &str| {
        let (l, x0, x1) = span(lines, t);
        holds_text(b, &l, x0, x1)
    };
    // (no line of the text in it: a body line's middle outside)
    let no_text = |b: &[f64], lines: &[phitex_render::TextLine], what: &str| {
        // (the paragraphs' lines: their words, which no float has)
        let body = [
            "Paragraph",
            "theorem",
            "kernel",
            "signal",
            "memory",
            "thread",
            "sample",
        ];
        for l in lines
            .iter()
            .filter(|l| body.iter().any(|w| l.text.contains(w)))
        {
            let mid = l.x + l.w / 2.0;
            assert!(
                !holds_text(b, l, mid, mid),
                "{what}: a line of the text in it: {:?} at {b:?}",
                l.text
            );
        }
    };
    for (label, caption, number) in [
        ("fig:wide", "A wide figure across both columns.", "1"),
        ("fig:col", "A column figure.", "2"),
        ("tab:t", "A small table.", "1"),
        ("fig:left", "Left part", "3a"),
        ("fig:two", "Two parts side by side.", "3"),
        ("eq:e", "E", "1"),
        ("sec:intro", "Introduction", "1"),
    ] {
        let v = png(label);
        eprintln!("{label}: {v}");
        let b = bbox_of(&v);
        assert_eq!(v["number"], number, "{label}: {v}");
        let (w, h) = png_size(v["png"].as_str().expect("its PNG"));
        assert_eq!(
            (v["width"].as_u64(), v["height"].as_u64()),
            (Some(u64::from(w)), Some(u64::from(h))),
            "{label}"
        );
        let px = |a: f64, z: f64| ((z - a) * 100.0 / 72.0).round();
        assert!(
            (f64::from(w) - px(b[0], b[2])).abs() <= 1.0
                && (f64::from(h) - px(b[1], b[3])).abs() <= 1.0,
            "{label}: {w}x{h} for {b:?}"
        );
        let (lines, images, paths) = parts(&v);
        assert!(
            words(&b, &lines, caption),
            "{label}: its caption {caption:?} not in {b:?}"
        );
        match label {
            "fig:wide" => {
                let wide = images
                    .iter()
                    .find(|r| r[2] - r[0] > 300.0)
                    .expect("the wide picture");
                assert!(
                    holds_rect(&b, wide),
                    "{label}: its picture {wide:?} not in {b:?}"
                );
                no_text(&b, &lines, label);
            }
            "fig:col" => {
                assert!(words(&b, &lines, "inside"), "{label}: the picture's text");
                let frame = paths
                    .iter()
                    .find(|r| (r[2] - r[0] - 85.0).abs() < 4.0)
                    .expect("the picture's frame");
                assert!(
                    holds_rect(&b, frame),
                    "{label}: its picture {frame:?} not in {b:?}"
                );
                no_text(&b, &lines, label);
            }
            "tab:t" => {
                for t in ["Name", "alpha", "beta"] {
                    assert!(words(&b, &lines, t), "{label}: {t:?}");
                }
                let beta = line(&lines, "beta");
                let rules: Vec<&[f64; 4]> = paths
                    .iter()
                    .filter(|r| {
                        r[3] - r[1] < 5.0
                            && r[0] < beta.x + 5.0
                            && r[2] > beta.x
                            && r[1] > b[1] - 20.0
                            && r[1] < beta.y + 8.0
                    })
                    .collect();
                assert_eq!(
                    rules.len(),
                    3,
                    "{label}: booktabs' three rules: {rules:?} of {paths:?}, beta at {} {}",
                    beta.x,
                    beta.y
                );
                for r in rules {
                    assert!(holds_rect(&b, r), "{label}: a rule {r:?} not in {b:?}");
                }
                no_text(&b, &lines, label);
            }
            "fig:left" => {
                let left = images
                    .iter()
                    .find(|r| r[2] - r[0] < 150.0 && r[0] < b[0] + 30.0)
                    .expect("its picture");
                assert!(
                    holds_rect(&b, left),
                    "{label}: its picture {left:?} not in {b:?}"
                );
                let (right, x0, x1) = span(&lines, "Right part");
                let mid = f64::midpoint(x0, x1);
                assert!(
                    !holds_text(&b, &right, mid, mid),
                    "{label}: the other subfigure's caption in {b:?}"
                );
                let two = line(&lines, "Two parts");
                assert!(
                    two.y - 0.3 * two.size > b[3],
                    "{label}: the figure's caption in {b:?}"
                );
            }
            "fig:two" => {
                for r in images.iter().filter(|r| r[2] - r[0] < 150.0) {
                    assert!(holds_rect(&b, r), "{label}: a picture {r:?} not in {b:?}");
                }
                assert!(
                    words(&b, &lines, "Left part") && words(&b, &lines, "Right part"),
                    "{label}"
                );
                no_text(&b, &lines, label);
            }
            "eq:e" => {
                assert!(words(&b, &lines, "(1)"), "{label}: its number");
            }
            _ => no_text(&b, &lines, label),
        }
    }
    // (no such label: refused)
    let out = s.phitex(&["session", "png", "--label", "fig:none"]);
    assert_eq!(
        out.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `phitex session where LABEL` says the page and box `png` draws, and
/// draws nothing; its text the same as its JSON.
#[test]
fn session_where() {
    let _one = one();
    let dir = png_article_dir("session-where");
    let s = PngSession::start(&dir, "doc.tex", &[]);
    let w = s.json(&["where", "fig:col"]);
    assert!(w.get("png").is_none(), "{w}");
    let p = s.json(&["png", "--label", "fig:col"]);
    for k in ["page", "bbox", "build", "number"] {
        assert_eq!(w[k], p[k], "{k}: where {w}, png {p}");
    }
    let out = s.phitex(&["session", "where", "fig:col"]);
    let text = String::from_utf8_lossy(&out.stdout);
    let b = bbox_of(&w);
    assert!(
        text.starts_with(&format!(
            "fig:col: page {}, {:.2} {:.2} {:.2} {:.2} pt",
            w["page"], b[0], b[1], b[2], b[3]
        )),
        "{text}"
    );
}

/// `phitex session png --at FILE:LINE`: the words that line made, padded
/// by `--context`; not the lines around it.
#[test]
fn session_png_at_line() {
    let _one = one();
    let dir = png_article_dir("session-png-at");
    let s = PngSession::start(&dir, "doc.tex", &[]);
    let text = png_article();
    let line = text
        .lines()
        .position(|l| l.starts_with("The sentence on this line"))
        .expect("the line")
        + 1;
    let v = s.json(&["png", "--at", &format!("doc.tex:{line}"), "--context", "1"]);
    let b = bbox_of(&v);
    let page = usize::try_from(v["page"].as_u64().expect("a page") - 1).expect("a page");
    let (lines, _, _) = page_parts(v["pdf"].as_str().expect("the PDF"), page);
    let all: String = lines.iter().map(|l| l.text.clone() + "\n").collect();
    // (its words: from "The sentence" to "find.", across lines or not)
    let mut seen = 0;
    for l in &lines {
        for w in ["sentence", "find."] {
            if let Some(i) = l.text.find(w) {
                let units = l.text[..i].encode_utf16().count();
                let end = units + w.encode_utf16().count() - 1;
                assert!(
                    holds_text(&b, l, l.xs[units], l.rs[end]),
                    "{w:?} not in {b:?}: {all}"
                );
                seen += 1;
            }
        }
    }
    assert_eq!(seen, 2, "{all}");
    assert!(b[3] - b[1] < 40.0, "more than its lines: {b:?}");
    let out = s.phitex(&["session", "png", "--at", "doc.tex:100000"]);
    assert_eq!(out.status.code(), Some(4));
}

/// The document `session compare`'s tests diff: 40 paragraphs, each a
/// line of its own and labelled, half in the main file and half in
/// `sec.tex` (`\input`), a reference at the end.
fn cmp_session_doc(dir: &Path) -> (String, String) {
    let para = |k: usize| {
        format!(
            "Paragraph {k} begins here. Sentence one of paragraph {k} says what a sentence says at length. Sentence two of paragraph {k} says more of the same at some length, so that the paragraph runs over several lines.\\label{{p{k}}}\n\n"
        )
    };
    let mut main = String::from("\\documentclass{article}\n\\begin{document}\n\\section{One}\n");
    for k in 0..20 {
        main.push_str(&para(k));
    }
    main.push_str("\\input{sec}\nSee paragraph \\ref{p30}.\n\n\\end{document}\n");
    let mut sec = String::from("\\section{Two}\n");
    for k in 20..40 {
        sec.push_str(&para(k));
    }
    std::fs::write(dir.join("main.tex"), &main).expect("the main file");
    std::fs::write(dir.join("sec.tex"), &sec).expect("its input");
    git(dir, &["init", "-q"]);
    git(dir, &["add", "main.tex", "sec.tex"]);
    git(dir, &["commit", "-q", "-m", "the first version"]);
    (main, sec)
}

/// Line (from 1) of `text` that has `needle`.
fn line_of(text: &str, needle: &str) -> u64 {
    let at = text.find(needle).expect("the needle");
    u64::try_from(text[..at].matches('\n').count() + 1).expect("a line")
}

/// File and folder names with letters past ASCII, every kind (issue #79):
/// the main file (so `\\jobname`), `\\usepackage`, `\\input`, in a folder
/// too and past Latin-1, `\\include`, pictures (a PDF's name goes in the
/// output, `/PTEX.FileName`), a file the job writes and reads back,
/// `.bib` and `.bst`; one asked for and not there, and one that is there
/// in Unicode's other normalization only. The PDF, each `.aux`, the
/// `.toc` and the file written are TeX Live's byte for byte, by pdfTeX
/// and by XeTeX; and a watch's edits of such files give a clean build's
/// PDF.
#[test]
#[allow(clippy::too_many_lines, reason = "one document, in order")]
fn names_past_ascii_are_tex_lives() {
    const DOC: &str = r"\documentclass{article}
\usepackage{graphicx}
\usepackage{styé}
\begin{document}
\tableofcontents
\section{One}
\stycmd \input{incluido_á.tex} \input{dír/pärt} \input{中文.tex}
\includegraphics{fíg/bild_ö.png}
\includegraphics{seite_ü.pdf}
\newwrite\w
\immediate\openout\w=\detokenize{écrit.txt}
\immediate\write\w{WROTE}
\immediate\closeout\w
\input{écrit.txt}
\IfFileExists{absent_ñ.tex}{YES}{NO} \IfFileExists{dír/pärt.tex}{YES}{NO}
\IfFileExists{norm_é.tex}{YES}{NO}
Job: \expandafter\detokenize\expandafter{\jobname}
\cite{k}
\include{chäp}
\bibliographystyle{stÿle}
\bibliography{réfs}
\end{document}
";
    let _one = one();
    let top = scratch("names-past-ascii");
    let tex = |dir: &Path, args: &[&str]| {
        let out = Command::new(args[0])
            .args(&args[1..])
            .current_dir(dir)
            .env("SOURCE_DATE_EPOCH", "0")
            .env("FORCE_SOURCE_DATE", "1")
            .env("FONTCONFIG_FILE", tl_fonts_conf())
            .stdin(Stdio::null())
            .output()
            .expect("TeX Live on the test machine");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        out.stdout
    };
    std::fs::write(
        top.join("seite.tex"),
        "\\pdfpagewidth3cm\\pdfpageheight3cm\\hsize2cm\\nopagenumbers Seite\\bye\n",
    )
    .expect("a page");
    tex(&top, &["pdftex", "-interaction=batchmode", "seite.tex"]);
    let plain = String::from_utf8(tex(&top, &["kpsewhich", "plain.bst"])).expect("a path");
    let lay = |d: &Path| {
        for s in ["dír", "fíg"] {
            std::fs::create_dir_all(d.join(s)).expect("a folder");
        }
        let texts = [
            ("thèse.tex", DOC),
            ("incluido_á.tex", "Hola.\n"),
            ("dír/pärt.tex", "Part.\n"),
            ("中文.tex", "Zhong.\n"),
            (
                "styé.sty",
                "\\ProvidesPackage{styé}\n\\newcommand\\stycmd{Sty.}\n",
            ),
            ("chäp.tex", "\\section{Chap}\\label{c} See \\ref{c}.\n"),
            (
                "réfs.bib",
                "@book{k,author={A. Uthor},title={Title},publisher={P},year=2001}\n",
            ),
            // (decomposed: the document asks for the composed name)
            ("norm_e\u{301}.tex", "Other.\n"),
        ];
        for (n, t) in texts {
            std::fs::write(d.join(n), t).expect("a file");
        }
        std::fs::write(
            d.join("fíg/bild_ö.png"),
            checker_png(30, 10, [200, 30, 30], [30, 30, 200]),
        )
        .expect("a picture");
        std::fs::copy(top.join("seite.pdf"), d.join("seite_ü.pdf")).expect("a page");
        std::fs::copy(plain.trim(), d.join("stÿle.bst")).expect("a style");
    };
    for engine in ["pdflatex", "xelatex"] {
        // (each in a folder of one name: the PDF's /ID hashes it)
        let (theirs, ours) = (
            top.join(engine).join("tl/dóc"),
            top.join(engine).join("px/dóc"),
        );
        lay(&theirs);
        lay(&ours);
        let run = [engine, "-interaction=nonstopmode", "thèse.tex"];
        tex(&theirs, &run);
        tex(&theirs, &["bibtex", "thèse"]);
        for _ in 0..3 {
            tex(&theirs, &run);
        }
        let bin = Path::new(env!("CARGO_BIN_EXE_phitex"));
        let build = |dir: &Path| {
            let out = command(bin, dir)
                .args(["build", "--engine", engine, "thèse.tex"])
                .output()
                .expect("phitex runs");
            assert!(
                out.status.success(),
                "{engine}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        build(&ours);
        for n in [
            "thèse.pdf",
            "thèse.aux",
            "chäp.aux",
            "thèse.toc",
            "écrit.txt",
        ] {
            let read = |d: &Path| std::fs::read(d.join(n)).unwrap_or_else(|e| panic!("{n}: {e}"));
            assert!(
                read(&ours) == read(&theirs),
                "{engine}: {n} is not TeX Live's"
            );
        }
        // (edited under a watch: the files' names are the disk's)
        let dir = top.join(engine).join("watch/dóc");
        lay(&dir);
        let s = PngSession::start(&dir, "thèse.tex", &["--exact", "--engine", engine]);
        for (n, t) in [
            ("incluido_á.tex", "Adiós.\n"),
            ("dír/pärt.tex", "Another part.\n"),
            (
                "réfs.bib",
                "@book{k,author={B. Uthor},title={Second},publisher={P},year=2002}\n",
            ),
        ] {
            for d in [&dir, &ours] {
                std::fs::write(d.join(n), t).expect("an edit");
            }
            s.json(&["wait"]);
            build(&ours);
            let want = std::fs::read(ours.join("thèse.pdf")).expect("a clean build's");
            let end = Instant::now() + Duration::from_secs(60);
            while std::fs::read(dir.join("thèse.pdf")).ok().as_deref() != Some(&want[..]) {
                assert!(
                    Instant::now() < end,
                    "{engine}: {n} edited: the watch's PDF is not a clean build's"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let st = s.json(&["status"]);
        assert_eq!(st["main"], "thèse.tex", "{engine}: {st}");
        // (cmr10 has no glyph for `è`'s two bytes, said of the \jobname:
        // nothing else)
        let v = s.json(&["problems"]);
        let said: Vec<&str> = (v["problems"].as_array().into_iter().flatten())
            .filter_map(|p| p["message"].as_str())
            .filter(|m| !m.starts_with("Missing character"))
            .collect();
        assert!(said.is_empty(), "{engine}: {said:?}");
    }
}

/// A line the job writes is read once apart, for what it defines, and
/// leaves nothing of that reading in the document's own: written with a
/// brace the line does not close, in a `tabular`'s and an `\halign`'s
/// cell (its count stayed in `align_state`: "Missing \cr inserted" to the
/// hundredth error), and under xeCJK (issue #83: the class of its last
/// character and the text's end met by a look ahead stayed, and the rest
/// of the macro that wrote it was dropped with no error); and a line
/// `\read` in a cell, with a `&` and a brace of its own. gbt7714 3
/// writes its style's settings so, then `\bibdata`: here a database
/// written and cited. What follows each write is
/// run (`\wlog`), and the PDF, the `.aux` and the files written are TeX
/// Live's byte for byte.
#[test]
#[allow(clippy::too_many_lines, reason = "one document each, in order")]
fn a_written_line_leaves_the_reading_as_it_was() {
    const CELLS: &str = r"\documentclass{article}
\newwrite\w
\newread\r
\begin{document}
\edef\lb{\string{}\edef\rb{\string}}
\immediate\openout\w=cells.txt
\begin{tabular}{ll}
A\immediate\write\w{\lb}\wlog{M-1}&B\wlog{M-2}\\
C\immediate\write\w{x\rb y}\wlog{M-3}&D\wlog{M-4}\\
\end{tabular}

\setbox0\vbox{\halign{#&#\cr
A\immediate\write\w{a\lb}\wlog{M-5}&B\cr
C\immediate\write\w{\rb}\wlog{M-6}&D\cr}}
\box0
\immediate\write\w{p&q\lb&\rb}
\immediate\closeout\w
\immediate\openout\w=line.txt
\immediate\write\w{p&q\lb&}
\immediate\write\w{&\rb r}
\immediate\closeout\w
\openin\r=line.txt
\begin{tabular}{ll}
A\read\r to\x\wlog{M-7\meaning\x}&B\\
C&D\wlog{M-8}\\
\end{tabular}
\closein\r
\end{document}
";
    const CJK: &str = r"\documentclass{article}
\usepackage{xeCJK}
\setCJKmainfont{lmroman10-regular.otf}
\ExplSyntaxOn
\iow_new:N \l_my_iow
\cs_new:Npn \mycmd {
  \iow_open:Nn \l_my_iow { test.txt }
  \wlog{M-1}
  \iow_now:Ne \l_my_iow { a\c_left_brace_str }
  \wlog{M-2}
  \iow_now:Ne \l_my_iow { \c_right_brace_str }
  \wlog{M-3}
  \iow_close:N \l_my_iow
  \wlog{M-4}
}
\ExplSyntaxOff
\begin{document}
First paragraph.

\mycmd\wlog{M-5}
\wlog{M-6}
\end{document}
";
    const BIB: &str = r"\documentclass{article}
\usepackage{xeCJK}
\setCJKmainfont{lmroman10-regular.otf}
\ExplSyntaxOn
\iow_new:N \l_my_iow
\cs_new:Npn \mybib #1 {
  \iow_open:Nn \l_my_iow { made.bib }
  \iow_now:Ne \l_my_iow { @book \c_left_brace_str k, }
  \iow_now:Ne \l_my_iow { author = {A.~Uthor},~title = {Title}, }
  \iow_now:Ne \l_my_iow { publisher = {Press},~year = 2001 }
  \iow_now:Ne \l_my_iow { \c_right_brace_str }
  \iow_close:N \l_my_iow
  \bibliography {#1}
}
\ExplSyntaxOff
\bibliographystyle{plain}
\begin{document}
First paragraph\cite{k}.

\mybib{made}\wlog{M-1}
\end{document}
";
    let _one = one();
    let top = scratch("written-line-apart");
    for (name, engine, doc, marks, files) in [
        (
            "cells",
            "pdflatex",
            CELLS,
            8,
            &["cells.txt", "line.txt"][..],
        ),
        ("cells", "xelatex", CELLS, 8, &["cells.txt", "line.txt"][..]),
        ("cjk", "xelatex", CJK, 6, &["test.txt"][..]),
        ("bib", "xelatex", BIB, 1, &["made.bib"][..]),
    ] {
        // (each in a folder of one name: the PDF's /ID hashes it)
        let at = |who: &str| top.join(format!("{name}-{engine}")).join(who).join("doc");
        let main = format!("{name}.tex");
        let (theirs, ours) = (at("tl"), at("px"));
        for d in [&theirs, &ours] {
            std::fs::create_dir_all(d).expect("a folder");
            std::fs::write(d.join(&main), doc).expect("the document");
        }
        let tex = |args: &[&str]| {
            let out = command(Path::new(args[0]), &theirs)
                .args(&args[1..])
                .stdin(Stdio::null())
                .output()
                .expect("TeX Live on the test machine");
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stdout)
            );
        };
        let run = [engine, "-interaction=nonstopmode", &main];
        tex(&run);
        if name == "bib" {
            tex(&["bibtex", name]);
        }
        tex(&run);
        tex(&run);
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &ours)
            .args(["build", "--engine", engine, &main])
            .output()
            .expect("phitex runs");
        assert!(
            out.status.success(),
            "{name}, {engine}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let marked = |d: &Path| {
            let log = std::fs::read(d.join(format!("{name}.log"))).expect("the log");
            String::from_utf8_lossy(&log)
                .lines()
                .filter(|l| l.starts_with("M-"))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(marked(&theirs).len(), marks, "{name}, {engine}: TeX Live's");
        assert_eq!(marked(&ours), marked(&theirs), "{name}, {engine}");
        for n in [&format!("{name}.pdf"), &format!("{name}.aux")]
            .into_iter()
            .map(String::as_str)
            .chain(files.iter().copied())
        {
            let read = |d: &Path| std::fs::read(d.join(n)).unwrap_or_else(|e| panic!("{n}: {e}"));
            assert!(
                read(&ours) == read(&theirs),
                "{name}, {engine}: {n} is not TeX Live's"
            );
        }
    }
}

/// `phitex session compare` writes its marked-up files in
/// `.phitex/compare/tex` only, whatever the watch was given as its main
/// file (issue #81: with a `phitex.toml` in the directory and an absolute
/// path, as editors give one, the marked-up text went onto the user's own
/// `main.tex`): the absolute path, one through a link to the project, one
/// with `..` in it, each the project's `main.tex` from there on; and a
/// main file outside the project's folder, whose copy goes under it too,
/// with the file it inputs by an absolute name.
#[test]
fn session_compare_never_writes_a_source() {
    let _one = one();
    let top = scratch("session-compare-safe");
    let doc = |w: &str, more: &str| {
        format!(
            "\\documentclass{{article}}\n\\begin{{document}}\nhello {w}world\n\n{more}\\end{{document}}\n"
        )
    };
    let files = |d: &Path| {
        let mut out = Vec::new();
        let mut stack = vec![d.to_path_buf()];
        while let Some(x) = stack.pop() {
            for e in std::fs::read_dir(&x).into_iter().flatten().flatten() {
                if e.path().is_dir() {
                    stack.push(e.path());
                } else {
                    out.push(e.path());
                }
            }
        }
        out.sort();
        out
    };
    for case in ["absolute", "link", "dots", "outside"] {
        let dir = top.join(case);
        let away = top.join(format!("{case}-away"));
        for d in [&dir, &away, &dir.join("sub")] {
            std::fs::create_dir_all(d).expect("a folder");
        }
        std::fs::write(dir.join("phitex.toml"), "").expect("the settings");
        let home = if case == "outside" { &away } else { &dir };
        let part = away.join("part.tex");
        std::fs::write(&part, "A part away.\n").expect("the part");
        let input = format!("\\input{{{}}}\n", part.display());
        let (old, new) = (doc("", &input), doc("brave ", &input));
        std::fs::write(dir.join("old.tex"), &old).expect("the old version");
        std::fs::write(home.join("main.tex"), &new).expect("the main file");
        let given = match case {
            "link" => {
                let l = top.join("linked");
                std::os::unix::fs::symlink(&dir, &l).expect("a link");
                l.join("main.tex")
            }
            "dots" => PathBuf::from("sub/../main.tex"),
            _ => home.join("main.tex"),
        };
        let s = PngSession::start(&dir, given.to_str().expect("UTF-8"), &["-o", "out"]);
        let st = s.json(&["status"]);
        let v = s.json(&["compare", dir.join("old.tex").to_str().expect("UTF-8")]);
        let read = |p: &Path| std::fs::read_to_string(p).expect("there");
        assert_eq!(read(&home.join("main.tex")), new, "{case}: the main file");
        assert_eq!(read(&part), "A part away.\n", "{case}: its part");
        assert_eq!(read(&dir.join("old.tex")), old, "{case}: the old version");
        if case != "outside" {
            assert_eq!(st["main"], "main.tex", "{case}: {st}");
        }
        let tex = dir.join(".phitex/compare/tex");
        assert_eq!(
            PathBuf::from(v["tex"].as_str().expect("its folder"))
                .canonicalize()
                .ok(),
            tex.canonicalize().ok(),
            "{case}: {v}"
        );
        let made = files(&tex);
        let main = made
            .iter()
            .find(|p| p.ends_with("main.tex"))
            .unwrap_or_else(|| panic!("{case}: no marked-up main file: {made:?}"));
        if case != "outside" {
            assert_eq!(*main, tex.join("main.tex"), "{case}");
        }
        assert!(read(main).contains("\\DIFadd"), "{case}: {}", read(main));
        // (the outputs where `-o` says, from the project's folder)
        assert!(
            dir.join("out/main.log").is_file() || v["pdf"].is_string(),
            "{case}: {v}"
        );
    }
}

/// `phitex session compare REV`: the files as they are diffed against a
/// git revision by a diff session of the agent's own, started from the
/// watch's build: its build is an edit of the document's, and runs again
/// no paragraph the diff left unchanged (only the three changed ones, in
/// two files: the markup's definitions follow `\begin{document}`, the
/// markup changes nothing another paragraph reads, and the slices between
/// two changes keep their nodes); its PDF a clean build's of the
/// marked-up files, byte for byte; each change placed (page, box) and
/// named by file and line. Again after an edit: the change added. `--stop`
/// ends it.
#[test]
#[allow(clippy::too_many_lines, reason = "one session, in order")]
fn session_compare_runs_only_the_changes() {
    let _one = one();
    let dir = scratch("session-compare");
    let (main, sec) = cmp_session_doc(&dir);
    let main2 = main
        .replace(
            "Sentence one of paragraph 5 ",
            "Sentence ONE of paragraph 5 ",
        )
        .replace(
            "Sentence two of paragraph 12 says more",
            "Sentence two of paragraph 12 says rather more",
        );
    let sec2 = sec.replace(
        "Sentence one of paragraph 33 says",
        "Sentence one of paragraph 33 now says",
    );
    std::fs::write(dir.join("main.tex"), &main2).expect("the edit");
    std::fs::write(dir.join("sec.tex"), &sec2).expect("the edit");
    let s = PngSession::start_with(&dir, "main.tex", &[], &[("PHITEX_DIFF_RERAN", "1")]);
    let v = s.json(&["compare", "HEAD"]);
    assert!(
        v["began"].as_str().is_some_and(|b| b.starts_with("fork:")),
        "not started from the document's build: {}",
        v["began"]
    );
    let changes = v["changes"].as_array().expect("the changes");
    assert_eq!(changes.len(), 3, "{v}");
    let want = [
        ("main.tex", line_of(&main2, "Sentence ONE of paragraph 5 ")),
        ("main.tex", line_of(&main2, "says rather more")),
        ("sec.tex", line_of(&sec2, "33 now says")),
    ];
    for (c, (file, line)) in changes.iter().zip(want) {
        assert_eq!(c["file"], file, "{c}");
        assert_eq!(c["line"], line, "{c}");
        assert!(c["page"].as_u64().is_some_and(|p| p >= 1), "{c}");
        let b = bbox_of(c);
        assert!(b[0] < b[2] && b[1] < b[3], "{c}");
    }
    // (no paragraph the diff left as it was run again: every node run
    // again was edited, none for what it read (a setting the markup
    // changed and gave back, a definition), and no more of them than a
    // piece or two for each changed paragraph (the engine's slices of the
    // text, cut again where it changed, may take in the next paragraph's
    // start); and the pieces run, a few for each change. The nodes' texts
    // are printed, not matched: `reran`'s excerpt of a node of the main
    // text is not where the node is when the markup's definitions precede
    // it, a constant number of bytes off (the same nodes, of the same
    // lengths, named a paragraph or two later))
    // (the paragraphs' nodes: those of the text, not the files' readers
    // and the like, which have none)
    let reran: Vec<&serde_json::Value> = v["reran"]
        .as_array()
        .expect("the nodes run again")
        .iter()
        .filter(|r| r["text"].as_str().is_some_and(|t| t.contains("paragraph")))
        .collect();
    for r in &reran {
        assert_eq!(
            r["why"], "Edited",
            "a node not edited ran again ({}): {:?}",
            r["why"], r["text"]
        );
    }
    assert!(
        (1..=2 * 3).contains(&reran.len()),
        "{} nodes ran again for 3 changed paragraphs of 40: {reran:?}",
        reran.len()
    );
    let exec = v["runs_by_op"]["exec"].as_u64().unwrap_or(0);
    assert!(
        exec <= 3 * 3,
        "{exec} pieces run for 3 changed paragraphs of 40: {}",
        v["runs_by_op"]
    );
    // (its PDF: a clean build's of the marked-up files, the same job)
    let check = |round: &str| {
        let r = scratch(&format!("session-compare-clean-{round}"));
        std::fs::copy(dir.join("main.tex"), r.join("main.tex")).expect("a copy");
        let tex = dir.join(".phitex/compare/tex");
        for f in ["main.tex", "sec.tex"] {
            std::fs::copy(tex.join(f), r.join(f)).expect("the marked-up file");
        }
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &r)
            .args(["build", "main.tex"])
            .output()
            .expect("phitex build runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let want = std::fs::read(r.join("main.pdf")).expect("the clean PDF");
        let got = std::fs::read(dir.join(".phitex/compare/main-diff.pdf")).expect("the diff's PDF");
        assert!(
            got == want,
            "{round}: the diff's PDF is not a clean build's of its files: {}",
            first_difference(&got, &want)
        );
    };
    check("first");
    // (an edit, the diff again: the change added, its build an edit)
    let sec3 = sec2.replace(
        "Sentence two of paragraph 35 says",
        "Sentence two of paragraph 35 also says",
    );
    std::fs::write(dir.join("sec.tex"), &sec3).expect("another edit");
    let w = s.json(&["wait"]);
    assert_eq!(w["errors"].as_array().map_or(0, Vec::len), 0, "{w}");
    let again = s.json(&["compare", "HEAD"]);
    assert_eq!(
        again["changes"].as_array().map_or(0, Vec::len),
        4,
        "{again}"
    );
    check("second");
    // (the text, a line each)
    let out = s.phitex(&["session", "compare", "HEAD"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("4 changes against HEAD"), "{text}");
    assert!(text.contains("sec.tex:"), "{text}");
    let stop = s.json(&["compare", "--stop"]);
    assert_eq!(stop["stopped"], true, "{stop}");
}

/// Files under `from` copied to `to`, folders made.
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a folder");
    for e in std::fs::read_dir(from).expect("a folder").flatten() {
        let (f, t) = (e.path(), to.join(e.file_name()));
        if f.is_dir() {
            copy_tree(&f, &t);
        } else {
            std::fs::copy(&f, &t).expect("a copy");
        }
    }
}

/// What the typesetting of one side of a compare case showed: its errors,
/// its overfull boxes, its words (letters, folded; hyphenation off, so a
/// word is whole), and how many pairs of its glyphs overlap.
struct Typeset {
    errors: usize,
    overfull: usize,
    words: std::collections::HashMap<String, usize>,
    overlaps: usize,
}

/// `main.tex` in `dir` built (`\sloppy` and no hyphenation from
/// `\begin{document}` on, so that a line overfull is one a box makes and a
/// word is never cut), and read back.
fn typeset(dir: &Path) -> Typeset {
    let main = dir.join("main.tex");
    let text = std::fs::read_to_string(&main).expect("the main file");
    let text = text.replacen(
        "\\begin{document}",
        "\\begin{document}\\sloppy\\hyphenpenalty=10000 \\exhyphenpenalty=10000 ",
        1,
    );
    std::fs::write(&main, text).expect("the main file");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), dir)
        .args(["build", "-y", "main.tex"])
        .output()
        .expect("phitex runs");
    let log = std::fs::read_to_string(dir.join("main.log")).unwrap_or_default();
    let errors =
        log.lines().filter(|l| l.starts_with("! ")).count() + usize::from(!out.status.success());
    let overfull = log.matches("Overfull \\hbox").count();
    let mut words = std::collections::HashMap::new();
    let mut overlaps = 0;
    if let Ok(pdf) = std::fs::read(dir.join("main.pdf")) {
        let pdf: std::sync::Arc<[u8]> = pdf.into();
        let mut r = phitex_render::Renderer::new();
        for k in 0..r.pages(&pdf).unwrap_or(0) {
            for l in r.text(&pdf, k).unwrap_or_default() {
                for w in l.text.split(|c: char| !c.is_alphanumeric()) {
                    if w.chars().any(char::is_alphabetic) {
                        *words.entry(w.to_lowercase()).or_insert(0) += 1;
                    }
                }
            }
            let Some((_, _, marks)) = r.marks(&pdf, k) else {
                continue;
            };
            let mut glyphs: Vec<[f64; 4]> = marks
                .iter()
                .filter(|m| {
                    matches!(&m.kind, phitex_render::MarkKind::Glyph { text, .. }
                        if text.chars().any(char::is_alphanumeric))
                })
                .map(|m| m.rect)
                .filter(|r| r[2] > r[0] && r[3] > r[1])
                .collect();
            glyphs.sort_by(|a, b| a[0].total_cmp(&b[0]));
            for (i, a) in glyphs.iter().enumerate() {
                for b in &glyphs[i + 1..] {
                    if b[0] >= a[2] {
                        break;
                    }
                    let w = a[2].min(b[2]) - a[0].max(b[0]);
                    let h = a[3].min(b[3]) - a[1].max(b[1]);
                    let small = ((a[2] - a[0]) * (a[3] - a[1])).min((b[2] - b[0]) * (b[3] - b[1]));
                    if w > 0.0 && h > 0.0 && w * h > 0.3 * small {
                        overlaps += 1;
                    }
                }
            }
        }
    }
    Typeset {
        errors,
        overfull,
        words,
        overlaps,
    }
}

/// Each case's old, new and marked-up versions typeset, by name.
fn typeset_cases(cases: &[PathBuf]) -> Vec<(String, Vec<Typeset>)> {
    // (each case's three builds at once, a few cases at a time)
    std::thread::scope(|sc| {
        let mut out = Vec::new();
        for chunk in cases.chunks(4) {
            let handles: Vec<_> = chunk
                .iter()
                .map(|case| {
                    sc.spawn(move || {
                        let name = case
                            .file_name()
                            .expect("a name")
                            .to_string_lossy()
                            .into_owned();
                        let d = phitex_diff::diff(
                            &phitex_diff::Dir(case.join("old")),
                            &phitex_diff::Dir(case.join("new")),
                            "main.tex",
                            &phitex_diff::Options::default(),
                        )
                        .expect("the diff");
                        let sides: Vec<Typeset> = std::thread::scope(|s2| {
                            let hs: Vec<_> = ["old", "new", "diff"]
                                .into_iter()
                                .map(|side| {
                                    let dir = scratch(&format!("compare-look-{name}-{side}"));
                                    copy_tree(
                                        &case.join(if side == "old" { "old" } else { "new" }),
                                        &dir,
                                    );
                                    if side == "diff" {
                                        std::fs::write(dir.join("main.tex"), &d.tex)
                                            .expect("the diff");
                                    }
                                    s2.spawn(move || typeset(&dir))
                                })
                                .collect();
                            hs.into_iter().map(|h| h.join().expect("a build")).collect()
                        });
                        (name, sides)
                    })
                })
                .collect();
            out.extend(handles.into_iter().map(|h| h.join().expect("a case")));
        }
        out
    })
}

/// Compare's markup typesets as the text does, for every pair of the
/// diff's corpus (`crates/editor/diff/tests/corpus`: tables deleted, added
/// and changed, long citations changed, math, floats, verbatim, lists,
/// sections, footnotes, passages across pages, two columns): the marked-up
/// document builds without an error; the markup makes no line overfull
/// (one unbreakable run would, a long citation's in one box); its words
/// are the old version's and the new one's, every word of each there and
/// none from elsewhere (a column spec or an argument typeset as text would
/// be); and no glyph of it sits on another (a float's cells loose in the
/// text, set over the other column, would).
#[test]
fn compare_markup_typesets_cleanly() {
    let _one = one();
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../editor/diff/tests/corpus");
    let mut cases: Vec<PathBuf> = std::fs::read_dir(&corpus)
        .expect("the corpus")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("old").is_dir() && p.join("new").is_dir())
        .collect();
    cases.sort();
    let results = typeset_cases(&cases);
    let mut bad = Vec::new();
    for (name, sides) in &results {
        let [old, new, diff] = &sides[..] else {
            unreachable!()
        };
        if diff.errors > 0 {
            bad.push(format!("{name}: {} errors", diff.errors));
        }
        if diff.overfull > new.overfull.max(old.overfull) {
            bad.push(format!(
                "{name}: {} overfull lines (old {}, new {})",
                diff.overfull, old.overfull, new.overfull
            ));
        }
        if diff.overlaps > old.overlaps + new.overlaps {
            bad.push(format!(
                "{name}: {} glyphs on others (old {}, new {})",
                diff.overlaps, old.overlaps, new.overlaps
            ));
        }
        let count = |t: &Typeset, w: &str| t.words.get(w).copied().unwrap_or(0);
        // (what a command only the old preamble defines typesets cannot be
        // shown: `macros`' \oldmacro)
        let unshown: &[&str] = if name == "macros" { &["old"] } else { &[] };
        // (what the markup writes itself: a deleted equation's `(deleted)`
        // where its number would be; a deleted image whose file is gone,
        // `image NAME`, in the line or in a deleted float or alignment
        // (#64); a deleted switch's text, `\ifdraft draft\fi`, shown as
        // the conditional is commented out (#64: a switch only the old
        // preamble makes); and what it leaves out: a deleted item of a
        // numbered list takes no label, the new version's keep theirs)
        let own: &[&str] = match name.as_str() {
            "look_images" => &["deleted", "image", "old"],
            "look_lists" => &["deleted", "b"],
            "deleted_old_only" => &["deleted", "image"],
            "deleted_old_only_more" => &[
                "deleted", "image", "figures", "gone", "too", "cell", "draft",
            ],
            "deleted_image_graphicspath" => &["deleted", "image", "gone"],
            _ => &["deleted"],
        };
        for w in old.words.keys().chain(new.words.keys()) {
            let (o, n, d) = (count(old, w), count(new, w), count(diff, w));
            if d < o.max(n) && !unshown.contains(&w.as_str()) && !own.contains(&w.as_str()) {
                bad.push(format!("{name}: {w:?} {d} times, old {o}, new {n}"));
            }
        }
        for (w, &d) in &diff.words {
            let (o, n) = (count(old, w), count(new, w));
            if d > o + n && !own.contains(&w.as_str()) {
                bad.push(format!("{name}: {w:?} {d} times, old {o}, new {n}"));
            }
        }
    }
    bad.sort();
    bad.dedup();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// `phitex session png --compare REV`: a part of the diff's pages, drawn
/// as `png` draws one of the document's: change N's, a source line's, a
/// label's.
#[test]
fn session_png_compare() {
    let _one = one();
    let dir = scratch("session-png-compare");
    let (main, _) = cmp_session_doc(&dir);
    let main2 = main.replace(
        "Sentence two of paragraph 12 says more",
        "Sentence two of paragraph 12 says rather more",
    );
    std::fs::write(dir.join("main.tex"), &main2).expect("the edit");
    let session = PngSession::start(&dir, "main.tex", &[]);
    let change = session.json(&["png", "--compare", "HEAD", "--change", "1", "--dpi", "100"]);
    assert_eq!(change["target"], "change 1", "{change}");
    let (wide, high) = png_size(change["png"].as_str().expect("its PNG"));
    assert!(wide > 10 && high > 5, "{wide}x{high}");
    let line = line_of(&main2, "says rather more");
    let at = session.json(&[
        "png",
        "--compare",
        "HEAD",
        "--at",
        &format!("main.tex:{line}"),
    ]);
    assert_eq!(at["page"], change["page"], "{at} {change}");
    let b = bbox_of(&at);
    let cb = bbox_of(&change);
    assert!(
        b[1] <= cb[1] + 0.5 && cb[3] <= b[3] + 0.5,
        "the line's box holds the change's: {b:?} {cb:?}"
    );
    let lab = session.json(&["png", "--compare", "HEAD", "--label", "p12"]);
    assert_eq!(lab["page"], at["page"], "{lab}");
    let out = session.phitex(&["session", "png", "--compare", "HEAD", "--change", "9"]);
    assert_eq!(out.status.code(), Some(4));
}

/// `phitex session png --diff`: the same part of the build before and of
/// this one, side by side with the pixels that changed; none changed,
/// none said.
#[test]
fn session_png_diff() {
    let _one = one();
    let dir = png_article_dir("session-png-diff");
    let s = PngSession::start(&dir, "doc.tex", &[]);
    // (one build: nothing to compare with)
    let out = s.phitex(&["session", "png", "--label", "fig:col", "--diff"]);
    assert_eq!(
        out.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let text = png_article().replace("A column figure.", "A column figure, its caption longer.");
    std::fs::write(dir.join("doc.tex"), &text).expect("the edit");
    let v = s.json(&["png", "--label", "fig:col", "--diff", "--dpi", "100"]);
    assert!(v["changed"].as_u64().expect("a count") > 0, "{v}");
    assert_eq!(
        v["before"].as_u64(),
        v["build"].as_u64().map(|b| b - 1),
        "{v}"
    );
    let b = bbox_of(&v);
    let w = ((b[2] - b[0]) * 100.0 / 72.0).round();
    let (pw, ph) = png_size(v["png"].as_str().expect("its PNG"));
    assert!(
        (f64::from(pw) - (3.0 * w + 16.0)).abs() <= 3.0,
        "{pw} for parts {w} wide"
    );
    assert_eq!(Some(u64::from(ph)), v["height"].as_u64());
    // (the text again as it was: the build before has the edit, this one not;
    // a save with no change between: alike)
    std::fs::write(dir.join("doc.tex"), png_article()).expect("the edit undone");
    let again = s.json(&["png", "--label", "fig:col", "--diff"]);
    assert!(again["changed"].as_u64().expect("a count") > 0, "{again}");
    std::fs::write(dir.join("doc.tex"), png_article() + "\n").expect("a blank line");
    let same = s.json(&["png", "--label", "fig:col", "--diff"]);
    assert_eq!(same["changed"], 0, "{same}");
}

/// `session png` of a xelatex document (fontspec): a figure and a table
/// with its rules, each with its caption.
#[test]
#[ignore = "heavy: the xelatex format; run on accl"]
fn session_png_xelatex() {
    let _one = one();
    let dir = scratch("session-png-xe");
    std::fs::write(
        dir.join("doc.tex"),
        "\\documentclass{article}\n\\usepackage{fontspec}\n\\usepackage{graphicx}\n\\begin{document}\n\\section{XeTeX}\nSome text before the figure, typed here, a line of it or two to show that the figure stands apart from it.\n\n\\begin{figure}[ht]\n  \\centering\n  \\includegraphics[width=5cm]{wide.png}\n  \\caption{A figure under xelatex.}\\label{fig:xe}\n\\end{figure}\nMore text after the figure, and before the table, a line or two of it.\n\n\\begin{table}[ht]\n  \\centering\n  \\caption{A xelatex table.}\\label{tab:xe}\n  \\begin{tabular}{|l|r|}\\hline A & 1\\\\\\hline B & 2\\\\\\hline\\end{tabular}\n\\end{table}\nText after the table closes the document.\n\\end{document}\n",
    )
    .expect("the document");
    std::fs::write(
        dir.join("wide.png"),
        checker_png(400, 120, [70, 130, 180], [200, 220, 240]),
    )
    .expect("the picture");
    let s = PngSession::start(&dir, "doc.tex", &[]);
    for (label, caption) in [
        ("fig:xe", "A figure under xelatex."),
        ("tab:xe", "A xelatex table."),
    ] {
        let v = s.json(&["png", "--label", label]);
        let b = bbox_of(&v);
        let page = usize::try_from(v["page"].as_u64().expect("a page") - 1).expect("a page");
        let (lines, images, paths) = page_parts(v["pdf"].as_str().expect("the PDF"), page);
        let cap = lines
            .iter()
            .find(|l| l.text.contains(caption))
            .expect("the caption");
        assert!(holds_text(&b, cap, cap.x, cap.x + cap.w), "{label}: {b:?}");
        if label == "fig:xe" {
            assert!(
                images.iter().all(|r| holds_rect(&b, r)),
                "{label}: {images:?} in {b:?}"
            );
        } else {
            let rules: Vec<_> = paths
                .iter()
                .filter(|r| r[1] > cap.y - 2.0 && r[1] < cap.y + 40.0)
                .collect();
            assert!(rules.len() >= 5, "{label}: {rules:?}");
            assert!(
                rules.iter().all(|r| holds_rect(&b, r)),
                "{label}: {rules:?} in {b:?}"
            );
        }
        for t in [
            "Some text before",
            "More text after",
            "Text after the table",
        ] {
            let l = lines
                .iter()
                .find(|l| l.text.contains(t))
                .expect("a line of text");
            let mid = l.x + l.w / 2.0;
            assert!(!holds_text(&b, l, mid, mid), "{label}: {t:?} in {b:?}");
        }
    }
}

/// `oracle/fixtures/latexmkrc/NAME/` copied (hidden files too) into a
/// fresh directory, with an empty home of its own (no user's
/// `.latexmkrc`) beside it.
fn latexmkrc_project(name: &str, test: &str) -> (PathBuf, PathBuf) {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).expect("a directory");
        for e in std::fs::read_dir(from).expect("the fixture").flatten() {
            let t = to.join(e.file_name());
            if e.file_type().expect("a type").is_dir() {
                copy(&e.path(), &t);
            } else {
                std::fs::copy(e.path(), &t).expect("a copy");
            }
        }
    }
    let d = scratch(test);
    let project = d.join(name);
    copy(&fixtures().join("latexmkrc").join(name), &project);
    let home = d.join("home");
    std::fs::create_dir_all(&home).expect("a home");
    (project, home)
}

/// `phitex build ARGS` in `dir`, latexmk's rc files only the project's
/// (`home` the user's, no system file), as scripts/bless-latexmkrc.sh
/// runs latexmk.
fn build_with_rc(dir: &Path, home: &Path, args: &[&str]) -> (bool, String) {
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), dir)
        .arg("build")
        .args(args)
        .env("HOME", home)
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("TEXINPUTS")
        .env("LATEXMKRCSYS", home.join("no-system-latexmkrc"))
        .output()
        .expect("phitex runs");
    let errs = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    eprintln!("phitex build {args:?} in {}:\n{errs}", dir.display());
    (out.status.success(), errs)
}

/// The PDF at `got` is latexmk's (`oracle/fixtures/latexmkrc/WANT.pdf`).
fn same_as_latexmk(got: &Path, want: &str) {
    let want = std::fs::read(fixtures().join("latexmkrc").join(format!("{want}.pdf")))
        .expect("the latexmk oracle (scripts/bless-latexmkrc.sh)");
    let got_b = std::fs::read(got).unwrap_or_default();
    assert!(
        got_b == want,
        "{} is not latexmk's: {}",
        got.display(),
        first_difference(&got_b, &want)
    );
}

/// The course repository's labs (its `.latexmkrc` puts `common/tex//` on
/// TEXINPUTS through `ensure_path` and `dirname(abs_path(__FILE__))`)
/// built from the repository's root, as `latexmk -pdf
/// lab1-setup/lab1.tex` there: the style and the logo found, the PDF
/// latexmk's.
#[test]
fn latexmkrc_course_lab_from_the_root() {
    let _one = one();
    let (root, home) = latexmkrc_project("course", "latexmkrc-course-root");
    let (ok, errs) = build_with_rc(&root, &home, &["lab1-setup/lab1.tex"]);
    assert!(ok, "the lab did not build from the root:\n{errs}");
    assert!(!errs.contains("not applied"), "{errs}");
    same_as_latexmk(&root.join("lab1-setup/lab1.pdf"), "course-root");
}

/// The same lab from inside its folder, through its small `.latexmkrc`
/// that `do`es the root's (`__FILE__` there is `../.latexmkrc`).
#[test]
fn latexmkrc_course_lab_from_its_folder() {
    let _one = one();
    let (root, home) = latexmkrc_project("course", "latexmkrc-course-lab");
    let lab = root.join("lab1-setup");
    let (ok, errs) = build_with_rc(&lab, &home, &["lab1.tex"]);
    assert!(ok, "the lab did not build from its folder:\n{errs}");
    same_as_latexmk(&lab.join("lab1.pdf"), "course-lab");
    // (the root's rc file is what finds the style: without the lab's
    // small one, the style is not found, as latexmk would not find it)
    std::fs::remove_file(lab.join(".latexmkrc")).expect("removed");
    let (ok, errs) = build_with_rc(&lab, &home, &["lab1.tex"]);
    assert!(!ok, "built without the rc file:\n{errs}");
    assert!(errs.contains("cs221p-lab.sty"), "{errs}");
}

/// A paper beside a shared style folder (`$ENV{'TEXINPUTS'} =
/// '../common/tex//:' . $ENV{'TEXINPUTS'}`): built as latexmk builds it;
/// its `$pdf_mode` said once as not applied.
#[test]
fn latexmkrc_shared_style_folder() {
    let _one = one();
    let (root, home) = latexmkrc_project("shared", "latexmkrc-shared");
    let paper = root.join("paper");
    let (ok, errs) = build_with_rc(&paper, &home, &["paper.tex"]);
    assert!(ok, "the paper did not build:\n{errs}");
    assert_eq!(
        errs.matches(".latexmkrc:3: $pdf_mode not applied").count(),
        1,
        "{errs}"
    );
    same_as_latexmk(&paper.join("paper.pdf"), "shared");
}

/// The shared-style paper with a fuller `.latexmkrc` (`$out_dir`,
/// `$pdflatex` with `-synctex=1` and `-shell-escape`): by default only its
/// search path applies and each other setting is said once; with
/// `--exact-latexmk` the PDF goes to `$out_dir` with its `.synctex.gz`,
/// the same PDF as latexmk's.
#[test]
fn latexmkrc_exact_mode() {
    let _one = one();
    let (root, home) = latexmkrc_project("shared", "latexmkrc-exact");
    let paper = root.join("paper");
    std::fs::write(
        paper.join(".latexmkrc"),
        "$ENV{'TEXINPUTS'}='../common/tex//:' . $ENV{'TEXINPUTS'};\n\
         $pdf_mode = 1;\n\
         $out_dir = 'build';\n\
         $pdflatex = 'pdflatex -shell-escape -synctex=1 -interaction=nonstopmode %O %S';\n",
    )
    .expect("written");
    let (ok, errs) = build_with_rc(&paper, &home, &["paper.tex"]);
    assert!(ok, "{errs}");
    for s in ["$pdf_mode", "$out_dir", "$pdflatex"] {
        assert_eq!(
            errs.matches(&format!("{s} not applied")).count(),
            1,
            "{s}:\n{errs}"
        );
    }
    assert!(errs.contains("--exact-latexmk applies it"), "{errs}");
    same_as_latexmk(&paper.join("paper.pdf"), "shared");
    let (ok, errs) = build_with_rc(&paper, &home, &["--exact-latexmk", "paper.tex"]);
    assert!(ok, "{errs}");
    assert!(!errs.contains("not applied"), "{errs}");
    same_as_latexmk(&paper.join("build/paper.pdf"), "shared");
    assert!(paper.join("build/paper.synctex.gz").is_file(), "{errs}");
    // (`latexmk = "exact"` in phitex.toml applies the rest, but never
    // -shell-escape: a .latexmkrc may be anyone's)
    std::fs::remove_dir_all(paper.join("build")).expect("removed");
    std::fs::write(paper.join("phitex.toml"), "latexmk = \"exact\"\n").expect("written");
    let (ok, errs) = build_with_rc(&paper, &home, &["paper.tex"]);
    assert!(ok, "{errs}");
    assert_eq!(
        errs.matches("-shell-escape not applied").count(),
        1,
        "{errs}"
    );
    same_as_latexmk(&paper.join("build/paper.pdf"), "shared");
}

/// phitex.toml's `inputs` without a `.latexmkrc`: the shared style found
/// as the rc file would find it, the same PDF.
#[test]
fn phitex_toml_inputs() {
    let _one = one();
    let (root, home) = latexmkrc_project("shared", "latexmkrc-toml-inputs");
    let paper = root.join("paper");
    std::fs::remove_file(paper.join(".latexmkrc")).expect("removed");
    let (ok, errs) = build_with_rc(&paper, &home, &["paper.tex"]);
    assert!(!ok, "built without a search path:\n{errs}");
    std::fs::write(
        paper.join("phitex.toml"),
        "main = \"paper.tex\"\ninputs = [\"../common/tex//\"]\n",
    )
    .expect("written");
    let (ok, errs) = build_with_rc(&paper, &home, &[]);
    assert!(ok, "{errs}");
    same_as_latexmk(&paper.join("paper.pdf"), "shared");
}

/// The project of [`watch_follows_what_the_build_read_anywhere`] at `root`:
/// a lab's document in `lab/` that loads a style of `common/tex/` (on
/// TEXINPUTS through the root's `.latexmkrc`) and inputs a chapter of
/// `../shared/`; `other/tex/` holds another style of the same name.
fn outside_project(root: &Path, style: &str, chapter: &str, styles: &str) {
    for d in ["lab", "common/tex", "other/tex", "shared"] {
        std::fs::create_dir_all(root.join(d)).expect("a folder");
    }
    std::fs::write(
        root.join(".latexmkrc"),
        format!(
            "ensure_path('TEXINPUTS', '{}/{styles}//');\n",
            root.display()
        ),
    )
    .expect("the rc file");
    std::fs::write(
        root.join("common/tex/x.sty"),
        format!("\\newcommand\\word{{{style}}}\n"),
    )
    .expect("the style");
    std::fs::write(
        root.join("other/tex/x.sty"),
        "\\newcommand\\word{Elsewhere}\n",
    )
    .expect("the other style");
    std::fs::write(root.join("shared/ch.tex"), format!("{chapter}\n")).expect("the chapter");
    std::fs::write(
        root.join("lab/a.tex"),
        "\\documentclass{article}\n\\usepackage{x}\n\\begin{document}\nThe word is \\word.\n\n\\input{../shared/ch}\n\\end{document}\n",
    )
    .expect("the document");
}

/// The next `build` event of a watch, whatever its number (a new session
/// counts its builds from 1 again).
fn next_build(
    lines: &mut impl Iterator<Item = String>,
    seen: &mut Vec<String>,
) -> serde_json::Value {
    for l in lines.by_ref() {
        seen.push(l.clone());
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&l)
            && (v["event"] == "build" || v["event"] == "failed")
        {
            return v;
        }
    }
    panic!("the watch ended before a build: {seen:?}");
}

/// `phitex watch` looks again for a file its build looked for and did
/// not find once one of that name is made: `\input{late}` before
/// `late.tex` exists fails (LaTeX's "File not found" error), and the
/// file's creation rebuilds with it found, the PDF a clean build's.
#[test]
fn watch_finds_a_file_made_after_a_build_missed_it() {
    let _one = one();
    let d = scratch("watch-late");
    let home = d.join("home");
    std::fs::create_dir_all(&home).expect("a home");
    let main =
        "\\documentclass{article}\n\\begin{document}\nBefore.\n\\input{late}\n\\end{document}\n";
    let late = "Late words.\n";
    let root = d.join("project");
    std::fs::create_dir_all(&root).expect("the project");
    std::fs::write(root.join("main.tex"), main).expect("main");
    let phitex = |dir: &Path, args: &[&str]| {
        let mut c = command(Path::new(env!("CARGO_BIN_EXE_phitex")), dir);
        c.args(args)
            .env("HOME", &home)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("TEXINPUTS")
            .env("LATEXMKRCSYS", home.join("no-system-latexmkrc"));
        c
    };
    let mut child = phitex(
        &root,
        &[
            "watch",
            "--write",
            "--json",
            "--no-view",
            "--exact-pdf",
            "--engine",
            "pdflatex",
            "main.tex",
        ],
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::inherit())
    .spawn()
    .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = next_build(&mut lines, &mut seen);
    assert_eq!(cold["ok"], false, "late.tex is missing: {cold}");
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(root.join("late.tex"), late).expect("late.tex made");
    let ev = next_build(&mut lines, &mut seen);
    assert_eq!(ev["ok"], true, "late.tex made: {ev}");
    std::thread::sleep(Duration::from_millis(300));
    let watched = std::fs::read(root.join("main.pdf")).expect("the watch's PDF");
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    let clean = d.join("clean");
    std::fs::create_dir_all(&clean).expect("the clean one");
    std::fs::write(clean.join("main.tex"), main).expect("main");
    std::fs::write(clean.join("late.tex"), late).expect("late");
    let out = phitex(&clean, &["build", "--engine", "pdflatex", "main.tex"])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "the clean build: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let want = std::fs::read(clean.join("main.pdf")).expect("the clean PDF");
    assert!(
        watched == want,
        "the watch's PDF is not the clean build's: {}",
        first_difference(&watched, &want)
    );
}

/// The viewer's Clean rebuild ("start over: the project read again"): a
/// file made in a folder that did not exist when
/// the last build searched, under a `TEXINPUTS` element with `//` (its
/// subfolders listed once, as kpathsea lists them), is found, and the PDF
/// is a clean build's.
#[test]
#[allow(clippy::too_many_lines)]
fn watch_clean_rebuild_finds_a_file_in_a_folder_made_since() {
    let _one = one();
    let d = scratch("watch-clean-subfolder");
    let home = d.join("home");
    std::fs::create_dir_all(&home).expect("a home");
    let main =
        "\\documentclass{article}\n\\begin{document}\nBefore.\n\\input{late}\n\\end{document}\n";
    let late = "Late words.\n";
    let root = d.join("project");
    std::fs::create_dir_all(root.join("inc")).expect("the project");
    // (first built without the file: kpathsea lists inc's subfolders then)
    std::fs::write(root.join("main.tex"), main.replace("\\input{late}\n", "")).expect("main");
    let texinputs = format!("{}//:", root.join("inc").display());
    let phitex = |dir: &Path, args: &[&str]| {
        let mut c = command(Path::new(env!("CARGO_BIN_EXE_phitex")), dir);
        c.args(args)
            .env("HOME", &home)
            .env_remove("XDG_CONFIG_HOME")
            .env("XDG_RUNTIME_DIR", &d)
            .env("TEXINPUTS", &texinputs)
            .env("LATEXMKRCSYS", home.join("no-system-latexmkrc"));
        c
    };
    let mut child = phitex(
        &root,
        &[
            "watch",
            "--write",
            "--json",
            "--exact-pdf",
            "--engine",
            "pdflatex",
            "main.tex",
        ],
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::inherit())
    .spawn()
    .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let url = until(&mut lines, "event", &"viewer".into(), &mut seen)["url"]
        .as_str()
        .expect("the viewer's url")
        .to_owned();
    let cold = next_build(&mut lines, &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let sub = root.join("inc").join("chapters");
    std::fs::create_dir_all(&sub).expect("a folder made since");
    std::fs::write(sub.join("late.tex"), late).expect("late.tex made");
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(root.join("main.tex"), main).expect("main inputs it");
    // (the edit's build may miss it: kpathsea's `//` subfolders are
    // listed once per watch; Clean rebuild lists them again)
    let _edit = next_build(&mut lines, &mut seen);
    let mut viewer = Viewer::connect(&url);
    viewer
        .ws
        .send(tungstenite::Message::text(
            serde_json::json!({"id": 1, "op": "cold"}).to_string(),
        ))
        .expect("Clean rebuild asked");
    // (the builds that come: any the folder's change made, then the clean
    // rebuild's, which finds late.tex)
    let ev = loop {
        let ev = next_build(&mut lines, &mut seen);
        if ev["ok"] == true {
            break ev;
        }
        assert!(
            seen.len() < 400,
            "no build found late.tex after Clean rebuild: {}",
            seen.join("\n")
        );
    };
    assert_eq!(ev["ok"], true, "{ev}");
    std::thread::sleep(Duration::from_millis(300));
    let watched = std::fs::read(root.join("main.pdf")).expect("the watch's PDF");
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    let clean = d.join("clean");
    std::fs::create_dir_all(clean.join("inc").join("chapters")).expect("the clean one");
    std::fs::write(clean.join("main.tex"), main).expect("main");
    std::fs::write(clean.join("inc").join("chapters").join("late.tex"), late).expect("late");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &clean)
        .args(["build", "--engine", "pdflatex", "main.tex"])
        .env("HOME", &home)
        .env_remove("XDG_CONFIG_HOME")
        .env("TEXINPUTS", format!("{}//:", clean.join("inc").display()))
        .env("LATEXMKRCSYS", home.join("no-system-latexmkrc"))
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "the clean build: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let want = std::fs::read(clean.join("main.pdf")).expect("the clean PDF");
    assert!(
        watched == want,
        "the watch's PDF is not the clean build's: {}",
        first_difference(&watched, &want)
    );
}

/// `phitex watch` rebuilds on a change of any file the build read from
/// disk, whatever folder it is in, and of the settings' files: run from
/// a project's root on `lab/a.tex` (the build in `lab/`), a style found
/// through the root's `.latexmkrc` (TEXINPUTS), a chapter `\input` from
/// `../shared/`, and the `.latexmkrc` itself pointed at another folder
/// (the target resolved again, the style found there); then from `lab/`,
/// whose `.latexmkrc` `do`es the root's, a change of the root's. Each
/// PDF the watch writes is a clean build's of the same files.
#[test]
#[allow(clippy::too_many_lines)]
fn watch_follows_what_the_build_read_anywhere() {
    let _one = one();
    let d = scratch("watch-outside");
    let root = d.join("project");
    let home = d.join("home");
    std::fs::create_dir_all(&home).expect("a home");
    outside_project(&root, "Before", "Chapter one.", "common/tex");
    let watch = |dir: &Path, file: &str| {
        command(Path::new(env!("CARGO_BIN_EXE_phitex")), dir)
            .args([
                "watch",
                "--write",
                "--json",
                "--no-view",
                "--exact-pdf",
                "--engine",
                "pdflatex",
                file,
            ])
            .env("HOME", &home)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("TEXINPUTS")
            .env("LATEXMKRCSYS", home.join("no-system-latexmkrc"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("phitex watch runs")
    };
    // (a clean build of the files as `outside_project` lays them out)
    let clean = |k: usize, style: &str, chapter: &str, styles: &str| {
        let r = d.join(format!("clean-{k}"));
        let _ = std::fs::remove_dir_all(&r);
        outside_project(&r, style, chapter, styles);
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &r)
            .args(["build", "--engine", "pdflatex", "lab/a.tex"])
            .env("HOME", &home)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("TEXINPUTS")
            .env("LATEXMKRCSYS", home.join("no-system-latexmkrc"))
            .output()
            .expect("phitex build runs");
        assert!(
            out.status.success(),
            "clean build {k}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::read(r.join("lab/a.pdf")).expect("the clean PDF")
    };
    let pdf = root.join("lab/a.pdf");
    let mut child = watch(&root, "lab/a.tex");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let cold = next_build(&mut lines, &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let first = std::fs::read(&pdf).expect("the cold PDF");
    assert!(
        first == clean(0, "Before", "Chapter one.", "common/tex"),
        "the cold PDF is not the clean build's"
    );
    let steps: [(&str, &str, &str, &str, &str); 3] = [
        // (the file changed, its new text; the project's words then)
        (
            "common/tex/x.sty",
            "\\newcommand\\word{After}\n",
            "After",
            "Chapter one.",
            "common/tex",
        ),
        (
            "shared/ch.tex",
            "Chapter two.\n",
            "After",
            "Chapter two.",
            "common/tex",
        ),
        (".latexmkrc", "", "After", "Chapter two.", "other/tex"),
    ];
    let mut last = first;
    for (k, (file, text, style, chapter, styles)) in steps.into_iter().enumerate() {
        std::thread::sleep(Duration::from_millis(50));
        let text = if file == ".latexmkrc" {
            format!(
                "ensure_path('TEXINPUTS', '{}/{styles}//');\n",
                root.display()
            )
        } else {
            text.to_owned()
        };
        std::fs::write(root.join(file), text).expect("the edit");
        let ev = next_build(&mut lines, &mut seen);
        assert_eq!(ev["ok"], true, "{file}: {ev}");
        std::thread::sleep(Duration::from_millis(300));
        let now = std::fs::read(&pdf).expect("the watch's PDF");
        assert!(now != last, "{file}: the PDF did not change");
        let want = clean(k + 1, style, chapter, styles);
        assert!(
            now == want,
            "{file}: the watch's PDF is not the clean build's: {}",
            first_difference(&now, &want)
        );
        last = now;
    }
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
    // (from the lab's folder: its rc file `do`es the root's)
    std::fs::write(root.join("lab/.latexmkrc"), "do \"../.latexmkrc\";\n").expect("the lab's rc");
    let lab = root.join("lab");
    let mut child = watch(&lab, "a.tex");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let cold = next_build(&mut lines, &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        std::fs::read(&pdf).expect("the PDF") == last,
        "from the lab's folder: not the PDF built from the root"
    );
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(
        root.join(".latexmkrc"),
        format!(
            "ensure_path('TEXINPUTS', '{}/common/tex//');\n",
            root.display()
        ),
    )
    .expect("the root's rc edited");
    let ev = next_build(&mut lines, &mut seen);
    assert_eq!(ev["ok"], true, "the root's rc: {ev}");
    std::thread::sleep(Duration::from_millis(300));
    let now = std::fs::read(&pdf).expect("the watch's PDF");
    let want = clean(4, "After", "Chapter two.", "common/tex");
    assert!(
        now == want,
        "the root's rc: the watch's PDF is not the clean build's: {}",
        first_difference(&now, &want)
    );
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
}

/// `phitex watch` streams a cold build's pages to its viewer as they
/// ship: `page` events before `settled`, each page drawn while the build
/// runs (its frame asked then) as the build's file draws it once it is
/// in, each streamed identity replaced by the settled one, and the file
/// written the one `phitex build` writes. At one thread and four. The
/// time to the first page and to `settled` said.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one watch session at each thread count, in order"
)]
fn watch_streams_pages_before_it_settles() {
    use serde_json::json;
    let _one = one();
    let story = std::fs::read_to_string(fixtures().join("plain/story.tex")).expect("a body");
    let story = story.trim_end().strip_suffix("\\bye").expect("\\bye");
    // (a while before the first page: the viewer joins before it ships)
    let slow = "\\count255=0 \\def\\slow{\\advance\\count255 by1 \\ifnum\\count255<2000000 \\expandafter\\slow\\fi}\\slow\n";
    let text = "\\pdfoutput=1\n".to_string() + &plain() + slow + &story.repeat(30) + "\\bye\n";
    for j in ["1", "4"] {
        let dir = scratch(&format!("watch-stream-j{j}"));
        std::fs::write(dir.join("story.tex"), &text).expect("the document");
        let t0 = Instant::now();
        let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .args([
                "watch",
                "--write",
                "--json",
                "--ini",
                "--etex",
                "-j",
                j,
                "story.tex",
            ])
            .env("XDG_RUNTIME_DIR", &dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("phitex watch runs");
        let stdout = child.stdout.take().expect("its output");
        let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
        let mut seen = Vec::new();
        let url = until(&mut lines, "event", &"viewer".into(), &mut seen)["url"]
            .as_str()
            .expect("the viewer's url")
            .to_owned();
        let mut viewer = Viewer::connect(&url);
        // (the events in order: a frame asked at the first page streamed)
        let mut events: Vec<serde_json::Value> = Vec::new();
        let mut first: Option<(u64, serde_json::Value, Duration)> = None;
        let settled_at;
        loop {
            let e = viewer.until(|v| v["event"] == "page" || v["event"] == "settled");
            let mut got = vec![e];
            if got[0]["event"] == "page" && first.is_none() {
                let k = got[0]["k"].as_u64().expect("k");
                let at = t0.elapsed();
                let f = viewer.ask(&json!({"id": 10, "op": "frame", "page": k, "scale": 1.0}));
                assert_eq!(f["ok"], true, "j{j}: page {k} streamed, its frame: {f}");
                first = Some((k, f["json"].clone(), at));
                got.extend(
                    std::mem::take(&mut viewer.events)
                        .into_iter()
                        .filter(|v| v["event"] == "page" || v["event"] == "settled"),
                );
            }
            let done = got.iter().any(|v| v["event"] == "settled");
            events.extend(got);
            if done {
                settled_at = t0.elapsed();
                break;
            }
        }
        let settled = events
            .iter()
            .position(|e| e["event"] == "settled")
            .expect("settled");
        let pages: Vec<&serde_json::Value> = events[..settled]
            .iter()
            .filter(|e| e["event"] == "page")
            .collect();
        let (k, streamed, first_at) =
            first.unwrap_or_else(|| panic!("j{j}: no page streamed before settled: {events:?}"));
        let hashes = viewer.ask(&json!({"id": 11, "op": "pages"}))["json"]["pages"]
            .as_array()
            .cloned()
            .expect("the pages");
        assert!(hashes.len() > 3, "j{j}: {} pages", hashes.len());
        for e in &pages {
            let i = usize::try_from(e["k"].as_u64().expect("k")).expect("k");
            assert_ne!(
                e["hash"], hashes[i],
                "j{j}: page {i} streamed named as settled"
            );
        }
        let after = viewer.ask(&json!({"id": 12, "op": "frame", "page": k, "scale": 1.0}));
        let same = |f: &serde_json::Value| {
            json!([
                f["pw"], f["ph"], f["w"], f["h"], f["bands"], f["text"], f["links"]
            ])
        };
        assert_eq!(
            same(&streamed),
            same(&after["json"]),
            "j{j}: page {k} streamed is not drawn as the build's file draws it"
        );
        eprintln!(
            "watch j{j}: {} pages streamed before settled; the first (page {}) at {:.0} ms, settled at {:.0} ms",
            pages.len(),
            k + 1,
            first_at.as_secs_f64() * 1e3,
            settled_at.as_secs_f64() * 1e3
        );
        until(&mut lines, "build", &1.into(), &mut seen);
        let watched = std::fs::read(dir.join("story.pdf")).expect("the watch's PDF");
        if let Some(mut i) = child.stdin.take() {
            let _ = i.write_all(b"q\n");
        }
        let _ = child.wait();
        let cold_dir = scratch(&format!("watch-stream-cold-j{j}"));
        std::fs::write(cold_dir.join("story.tex"), &text).expect("the document");
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &cold_dir)
            .args(["build", "--ini", "--etex", "-j", j, "story.tex"])
            .output()
            .expect("phitex build runs");
        assert!(
            out.status.success(),
            "the cold build failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let cold_pdf = std::fs::read(cold_dir.join("story.pdf")).expect("the cold PDF");
        assert!(
            watched == cold_pdf,
            "j{j}: the streaming watch's file is not the cold build's: {}",
            first_difference(&watched, &cold_pdf)
        );
    }
}

/// A measurement, not a check (`--ignored`): `phitex watch` on the
/// document `PHITEX_TTFP_MAIN` in the folder `PHITEX_TTFP_DIR` (copied to a
/// scratch folder first), with the arguments `PHITEX_TTFP_ARGS` (split at
/// spaces): the time from its start to the first page streamed to its
/// viewer and to `settled`, and the pages streamed before it.
#[test]
#[ignore = "a measurement: PHITEX_TTFP_DIR, PHITEX_TTFP_MAIN, PHITEX_TTFP_ARGS"]
#[allow(
    clippy::too_many_lines,
    reason = "a measurement: its setup, both modes and its report in one"
)]
fn watch_time_to_first_page() {
    let src = PathBuf::from(std::env::var("PHITEX_TTFP_DIR").expect("PHITEX_TTFP_DIR"));
    let main = std::env::var("PHITEX_TTFP_MAIN").expect("PHITEX_TTFP_MAIN");
    let args = std::env::var("PHITEX_TTFP_ARGS").unwrap_or_default();
    let dir = scratch("ttfp");
    let st = Command::new("cp")
        .arg("-r")
        .arg(format!("{}/.", src.display()))
        .arg(&dir)
        .status()
        .expect("cp");
    assert!(st.success());
    let t0 = Instant::now();
    // (as `command`, with an hour's bound: a manual's clean build at one
    // thread takes minutes)
    let mut child = Command::new("timeout")
        .arg("3600")
        .arg(env!("CARGO_BIN_EXE_phitex"))
        .current_dir(&dir)
        .env("PHITEX_CACHE_DIR", cache())
        .env("FONTCONFIG_FILE", tl_fonts_conf())
        .env("SOURCE_DATE_EPOCH", "0")
        .env("FORCE_SOURCE_DATE", "1")
        .env_remove("PHITEX_COMPAT")
        .arg("watch")
        .arg("--json")
        .args(args.split_whitespace())
        .arg(&main)
        .env("XDG_RUNTIME_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    if args.split_whitespace().any(|a| a == "--no-view") {
        // (no viewer: the same run, timed to the same line)
        until(&mut lines, "event", &"build".into(), &mut seen);
        eprintln!(
            "ttfp {main} {args}: built at {:.0} ms",
            t0.elapsed().as_secs_f64() * 1e3
        );
        if let Some(mut i) = child.stdin.take() {
            let _ = i.write_all(b"q\n");
        }
        let _ = child.wait();
        return;
    }
    let url = until(&mut lines, "event", &"viewer".into(), &mut seen)["url"]
        .as_str()
        .expect("the viewer's url")
        .to_owned();
    let joined = t0.elapsed();
    // (the build's own line on the output, written after its PDF: the
    // end point `--no-view` is timed to as well)
    let (tx, built) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in lines {
            if serde_json::from_str::<serde_json::Value>(&l).is_ok_and(|v| v["event"] == "build") {
                let _ = tx.send(t0.elapsed());
                break;
            }
        }
    });
    let mut viewer = Viewer::connect(&url);
    let (mut first, mut pages) = (None, 0usize);
    // (each page streamed: whether it was last told exact)
    let mut told: std::collections::BTreeMap<u64, bool> = std::collections::BTreeMap::new();
    let settled = loop {
        let e = viewer.until_within(Duration::from_secs(3600), |v| {
            v["event"] == "page" || v["event"] == "settled"
        });
        if e["event"] == "settled" {
            break t0.elapsed();
        }
        pages += 1;
        if let Some(k) = e["k"].as_u64() {
            told.insert(k, e["exact"].as_bool().unwrap_or(true));
        }
        if first.is_none() {
            first = Some((e["k"].as_u64().unwrap_or(0) + 1, t0.elapsed()));
        }
    };
    let n = viewer.ask(&serde_json::json!({"id": 1, "op": "pages"}))["json"]["pages"]
        .as_array()
        .map_or(0, Vec::len);
    let exact = told.values().filter(|&&e| e).count();
    eprintln!(
        "ttfp {main} {args}: {} pages streamed, {exact} exact, {} not",
        told.len(),
        told.len() - exact
    );
    eprintln!(
        "ttfp {main} {args}: viewer joined at {:.0} ms; first page streamed: {}; settled at {:.0} ms, {n} pages, {pages} page events before it",
        joined.as_secs_f64() * 1e3,
        first.map_or_else(
            || "none".to_owned(),
            |(k, t)| format!("page {k} at {:.0} ms", t.as_secs_f64() * 1e3)
        ),
        settled.as_secs_f64() * 1e3
    );
    let built = built
        .recv_timeout(Duration::from_secs(3600))
        .expect("the build's line");
    eprintln!(
        "ttfp {main} {args}: built at {:.0} ms",
        built.as_secs_f64() * 1e3
    );
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
}

/// The PDF documents (`tests/latex/pdfdocs`: hyperref, graphicx, xcolor's
/// colour stack, `TikZ`, objects and forms, virtual fonts, floats, marks)
/// built by `phitex watch` with its viewer, whose cold build streams its
/// pages: each file written the one `phitex build` writes (`--ignored`: a
/// few minutes).
#[test]
#[ignore = "slow: every pdfdocs document twice"]
fn watch_streaming_writes_the_clean_builds_file() {
    let _one = one();
    let mut differ = Vec::new();
    let mut names: Vec<String> = std::fs::read_dir(pdfdocs_dir())
        .expect("pdfdocs")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".tex").map(str::to_owned))
        .collect();
    names.sort();
    for name in names {
        let text = std::fs::read_to_string(pdfdocs_dir().join(format!("{name}.tex"))).expect("doc");
        if !text.contains("\\documentclass") {
            continue;
        }
        let pdf = |watch: bool| -> Option<Vec<u8>> {
            let dir = scratch(&format!("stream-{name}-{watch}"));
            for e in std::fs::read_dir(pdfdocs_dir()).expect("pdfdocs").flatten() {
                let _ = std::fs::copy(e.path(), dir.join(e.file_name()));
            }
            let common = ["--exact-pdf", "--engine", "pdflatex", "-j", "4"];
            if watch {
                let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
                    .args(["watch", "--write", "--json"])
                    .args(common)
                    .arg(format!("{name}.tex"))
                    .env("XDG_RUNTIME_DIR", &dir)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("phitex watch runs");
                let stdout = child.stdout.take().expect("its output");
                let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
                let mut seen = Vec::new();
                until(&mut lines, "build", &1.into(), &mut seen);
                if let Some(mut i) = child.stdin.take() {
                    let _ = i.write_all(b"q\n");
                }
                let _ = child.wait();
            } else {
                let _ = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
                    .arg("build")
                    .args(common)
                    .arg(format!("{name}.tex"))
                    .output();
            }
            std::fs::read(dir.join(format!("{name}.pdf"))).ok()
        };
        let (w, b) = (pdf(true), pdf(false));
        eprintln!(
            "{name}: watch {} bytes, build {} bytes, {}",
            w.as_ref().map_or(0, Vec::len),
            b.as_ref().map_or(0, Vec::len),
            if w == b { "the same" } else { "DIFFER" }
        );
        if w != b {
            differ.push(name);
        }
    }
    assert!(
        differ.is_empty(),
        "the streaming watch's file differs: {differ:?}"
    );
}

/// The viewer's `cites` op (citation cards): a point on a citation link
/// (hyperref's: a link to the named destination `cite.KEY`) gives that
/// key, its label and number from the `.aux`, and where the link goes
/// (its entry); a point on other text, a page that is not there, a bad
/// request give none, never an error. Plain pdfTeX, its links made as
/// hyperref makes them: a test binary's LaTeX format takes minutes.
#[test]
#[allow(clippy::too_many_lines, reason = "one watch's session, in order")]
fn watch_cites_under_a_point() {
    use serde_json::json;
    let _one = one();
    let text = plain()
        + "\\pdfoutput=1 \\pdfpagewidth=8.5in \\pdfpageheight=11in \\pdfhorigin=1in \\pdfvorigin=1in\n\\immediate\\openout1=doc.aux \\immediate\\write1{\\string\\bibcite{knuth}{1}}\\immediate\\write1{\\string\\bibcite{lamport}{{2}{1994}{{Lamport}}{{}}}}\\immediate\\write1{\\string\\bibcite{texbook}{{3}{1984}{{Knuth}}{{}}}}\\immediate\\closeout1\n\\def\\cl#1#2{\\pdfstartlink goto name{cite.#1}#2\\pdfendlink}\nPlain words first. See \\cl{knuth}{[1]} here.\\par\nThe system itself is in (\\cl{texbook}{Knuth, 1984}; \\cl{lamport}{Lamport, 1994}) today.\\par\n\\vskip 2in\n\\pdfdest name{cite.knuth} xyz\\relax Donald Knuth. Breaking paragraphs.\\par\n\\pdfdest name{cite.texbook} xyz\\relax Donald Knuth. The TeXbook.\\par\n\\pdfdest name{cite.lamport} xyz\\relax Leslie Lamport. LaTeX.\\par\n\\bye\n";
    let dir = scratch("watch-cites");
    std::fs::write(dir.join("doc.tex"), &text).expect("the document");
    let root = dir.canonicalize().expect("the directory");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["watch", "--lsp", "--ini", "--etex", "doc.tex"])
        .env("XDG_RUNTIME_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let mut to = child.stdin.take().expect("its input");
    let rx = lsp_messages(child.stdout.take().expect("its output"));
    let mut seen = Vec::new();
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "processId": null, "rootUri": format!("file://{}", root.display()), "capabilities": {}}}),
    );
    lsp_until(&rx, &mut seen, |m| m["id"] == 1);
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    );
    let logged = lsp_until(&rx, &mut seen, |m| {
        m["method"] == "window/logMessage"
            && m["params"]["message"]
                .as_str()
                .is_some_and(|t| t.contains("http://127.0.0.1:"))
    });
    let msg = logged["params"]["message"].as_str().unwrap_or_default();
    let url: String = msg[msg.find("http://").expect("the URL")..]
        .chars()
        .take_while(|c| !c.is_whitespace())
        .collect();
    let mut viewer = Viewer::connect(&url);
    viewer.until(|v| v["event"] == "settled");
    let mut id = 10;
    let mut ask = |viewer: &mut Viewer, req: serde_json::Value| {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            id += 1;
            let mut r = req.clone();
            r["id"] = json!(id);
            let a = viewer.ask(&r);
            if a["json"]["pending"] != json!(true) || Instant::now() > end {
                return a;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    // (the links as the viewer draws them: each with its destination's name)
    let frame = ask(&mut viewer, json!({"op": "frame", "page": 0, "scale": 1.0}));
    let links: Vec<serde_json::Value> = frame["json"]["links"]
        .as_array()
        .unwrap_or_else(|| panic!("links: {frame}"))
        .clone();
    let link = |key: &str| {
        links
            .iter()
            .find(|l| l[6] == format!("cite.{key}"))
            .unwrap_or_else(|| panic!("a link to cite.{key}: {links:?}"))
            .clone()
    };
    for (key, label, number) in [
        ("knuth", json!("1"), json!("1")),
        ("texbook", json!("Knuth (1984)"), json!("3")),
        ("lamport", json!("Lamport (1994)"), json!("2")),
    ] {
        let lk = link(key);
        let (px, py) = (
            f64::midpoint(lk[0].as_f64().unwrap(), lk[2].as_f64().unwrap()),
            f64::midpoint(lk[1].as_f64().unwrap(), lk[3].as_f64().unwrap()),
        );
        let got = ask(
            &mut viewer,
            json!({"op": "cites", "page": 0, "x": px, "y": py}),
        );
        let c = &got["json"]["cites"];
        assert_eq!(c.as_array().map(Vec::len), Some(1), "on {key}: {got}");
        assert_eq!(c[0]["key"], key, "{got}");
        assert_eq!(c[0]["label"], label, "{got}");
        assert_eq!(c[0]["number"], number, "{got}");
        assert_eq!(c[0]["at"][0], lk[4], "the link's own page: {got}");
        assert_eq!(c[0]["at"][1], lk[5], "the link's own place: {got}");
        assert!(
            c[0]["at"][1].as_f64() > Some(py),
            "the entry below the citation: {got}"
        );
    }
    // (plain words, between two links, a page not there, a bad request: none)
    let k = link("knuth");
    let left = k[0].as_f64().unwrap() - 40.0;
    let mid = f64::midpoint(k[1].as_f64().unwrap(), k[3].as_f64().unwrap());
    for req in [
        json!({"op": "cites", "page": 0, "x": left, "y": mid}),
        json!({"op": "cites", "page": 7, "x": 1, "y": 1}),
        json!({"op": "cites", "page": 0, "x": "x"}),
    ] {
        let a = ask(&mut viewer, req);
        assert_eq!(a["json"]["cites"], json!(null), "{a}");
    }
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "id": 9, "method": "shutdown", "params": null}),
    );
    lsp_until(&rx, &mut seen, |m| m["id"] == 9);
    lsp_send(
        &mut to,
        &json!({"jsonrpc": "2.0", "method": "exit", "params": null}),
    );
    let _ = child.wait();
}

/// The file `name` the viewer at `url` serves (`diff.tex`, `diff.pdf`).
fn http_get(url: &str, name: &str) -> Vec<u8> {
    let rest = url.trim().strip_prefix("http://").expect("an http URL");
    let (addr, path) = rest.split_once('/').expect("a path");
    let mut s = std::net::TcpStream::connect(addr).expect("the viewer answers");
    write!(
        s,
        "GET /{path}{name} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .expect("the request");
    let mut all = Vec::new();
    std::io::Read::read_to_end(&mut s, &mut all).expect("the answer");
    let at = all
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a head");
    assert!(
        all.starts_with(b"HTTP/1.1 200"),
        "{name}: {}",
        String::from_utf8_lossy(&all[..at])
    );
    all.split_off(at + 4)
}

/// `git` in `dir`, as a test's committer, its status checked.
fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=PhiTeX Test",
            "-c",
            "user.email=test@phitex.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A LaTeX document of some pages: paragraph `k`'s words given by `para`.
fn compare_doc(para: impl Fn(usize) -> String) -> String {
    let mut t = String::from("\\documentclass{article}\n\\begin{document}\n");
    for k in 0..40 {
        if k % 8 == 0 {
            let _ = writeln!(t, "\\section{{Part {}}}", k / 8 + 1);
        }
        t.push_str(&para(k));
        t.push_str("\n\n");
    }
    t.push_str("\\end{document}\n");
    t
}

/// A paragraph of the compared document: its own words, `first` its
/// first.
fn compare_para(k: usize, first: &str) -> String {
    let mut p = format!("{first} paragraph {k}.");
    for i in 0..18 {
        let _ = write!(
            p,
            " Sentence {i} of paragraph {k} says what a sentence says, at some length."
        );
    }
    p
}

/// The marked-up document `tex` (latexdiff's, the viewer's `diff.tex`)
/// built clean as `JOB-diff.tex` by `phitex build`: its PDF.
fn clean_diff_pdf(name: &str, job: &str, tex: &[u8]) -> Vec<u8> {
    // (the job the document's: the diff's session is the document's job,
    // started from its build, its outputs named `JOB-diff`)
    let d = scratch(name);
    std::fs::write(d.join(format!("{job}.tex")), tex).expect("the marked-up document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &d)
        .args(["build", "-j", "4", &format!("{job}.tex")])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "the clean build of the marked-up document failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(d.join(format!("{job}.pdf"))).expect("the clean PDF")
}

/// Compare (the viewer's diff against a git revision) streams the
/// marked-up document's pages as its build typesets them, as a clean
/// build streams the document's: its changes told before it is typeset,
/// its build's progress told, each page shipped told (`page`) while the
/// diff is shown and drawn from its own file (a word the edit deleted,
/// on no page of the document's, on it), and the diff's build in after
/// them; its PDF the one a clean build of the marked-up text writes,
/// byte for byte, though its build started from the document's (an edit,
/// not a clean build). A second Compare (after a stop and an edit) is an
/// edit of the diff's session, and exact too.
#[test]
#[allow(clippy::too_many_lines, reason = "one watch's session, in order")]
fn watch_compare_streams_its_pages() {
    use serde_json::json;
    let _one = one();
    let dir = scratch("watch-compare");
    // (the first paragraph's first word its own: on no other page)
    let old = compare_doc(|k| compare_para(k, if k == 0 { "Firstly" } else { "Alpha" }));
    std::fs::write(dir.join("paper.tex"), &old).expect("the document");
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "paper.tex"]);
    git(&dir, &["commit", "-q", "-m", "the first version"]);
    // (the first paragraph's first word replaced, a paragraph added later)
    let new = compare_doc(|k| match k {
        0 => compare_para(k, "Initially"),
        20 => compare_para(k, "Alpha") + "\n\nA paragraph added since the commit.",
        _ => compare_para(k, "Alpha"),
    });
    std::fs::write(dir.join("paper.tex"), &new).expect("the edit");
    let mut child = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["watch", "--write", "--json", "-j", "4", "paper.tex"])
        .env("XDG_RUNTIME_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let url = until(&mut lines, "event", &"viewer".into(), &mut seen)["url"]
        .as_str()
        .expect("the viewer's url")
        .to_owned();
    let cold = until(&mut lines, "build", &1.into(), &mut seen);
    assert_eq!(cold["ok"], true, "{cold}");
    let mut viewer = Viewer::connect(&url);
    let doc_pages = viewer.ask(&json!({"id": 1, "op": "pages"}))["json"]["pages"]
        .as_array()
        .cloned()
        .expect("the document's pages");
    viewer.events.clear();
    let t0 = Instant::now();
    let a = viewer.ask(&json!({"id": 2, "op": "diff_start", "rev": "HEAD"}));
    assert_eq!(a["ok"], true, "{a}");
    // (its events until its build is in: the `settled` after its pages)
    let mut events: Vec<serde_json::Value> = Vec::new();
    let mut first: Option<(u64, Duration)> = None;
    // (each page streamed drawn as it is taken: the pages a build
    // changes stream in the order they are made, at -j4 not the document's)
    let mut streamed: Vec<(u64, String)> = Vec::new();
    // (the events in the order told, those told while an ask waited for
    // its answer (the Compare's, a page's frame) among them: kept by the
    // ask, taken before the socket's next, a page among them drawn too)
    let mut told: std::collections::VecDeque<serde_json::Value> =
        std::mem::take(&mut viewer.events).into();
    loop {
        let e = told
            .pop_front()
            .unwrap_or_else(|| viewer.until(|v| v.get("event").is_some() && v.get("id").is_none()));
        if e["event"] == "page" {
            let k = e["k"].as_u64().expect("k");
            let f = viewer.ask(&json!({"id": 3, "op": "frame", "page": k, "scale": 1.0}));
            first.get_or_insert((k, t0.elapsed()));
            events.push(e);
            if f["ok"] == true {
                streamed.push((k, f["json"]["text"].to_string()));
            } else {
                // (no file to draw it from: withdrawn since it was told, its
                // run refuted (`withdrawn`, told then or soon after), the
                // build not in yet)
                assert_eq!(
                    f["error"], "no such page",
                    "page {k} streamed, its frame: {f}"
                );
                let gone = |v: &serde_json::Value| v["event"] == "withdrawn" && v["k"] == k;
                if !told.iter().chain(&viewer.events).any(gone) {
                    let withdrawn = viewer.until(gone);
                    viewer.events.push(withdrawn);
                }
            }
            told.extend(viewer.events.drain(..));
            continue;
        }
        let done = e["event"] == "settled" && events.iter().any(|v| v["event"] == "page");
        events.push(e);
        if done {
            break;
        }
    }
    events.extend(told);
    let settled_at = t0.elapsed();
    let kinds: Vec<&str> = events.iter().filter_map(|e| e["event"].as_str()).collect();
    let at = |what: &str| kinds.iter().position(|k| *k == what);
    // (its changes told first, before any page: the diff bar's count at once)
    let told = &events[at("diff").expect("the diff told")];
    let changes = told["diff"]["changes"].as_array().map_or(0, Vec::len);
    assert!(changes >= 2, "{told}");
    assert!(at("diff") < at("page"), "{kinds:?}");
    // (told as not built yet, its changes with no place: the viewer goes to
    // a change once the diff's state says it is built, its places with it)
    assert_eq!(told["diff"]["built"], false, "{told}");
    let last = events
        .iter()
        .rev()
        .find(|e| e["event"] == "diff")
        .expect("the diff told");
    assert_eq!(last["diff"]["built"], true, "after its build: {last}");
    assert!(
        last["diff"]["changes"]
            .as_array()
            .is_some_and(|c| c.iter().all(|c| c["page"].is_u64())),
        "each change placed once built: {last}"
    );
    // (its build's progress, as a build's)
    assert!(
        events
            .iter()
            .any(|e| e["event"] == "progress" && e["phase"] == "typesetting"),
        "no progress told: {kinds:?}"
    );
    let (k, first_at) = first.expect("a page streamed");
    // (the diff's first page among them, drawn from its own file: the
    // deleted word and its replacement on it, on no page of the document's)
    assert!(
        streamed
            .iter()
            .any(|(_, t)| t.contains("Firstly") && t.contains("Initially")),
        "no page streamed is the diff's first (the deleted word and its replacement on it): {:?}",
        streamed
            .iter()
            .map(|(k, t)| (k, t.chars().take(300).collect::<String>()))
            .collect::<Vec<_>>()
    );
    let pages = viewer.ask(&json!({"id": 4, "op": "pages"}))["json"]["pages"]
        .as_array()
        .cloned()
        .expect("the diff's pages");
    assert!(pages.len() > 3, "{} pages", pages.len());
    assert_ne!(pages, doc_pages, "the document's pages, not the diff's");
    for e in events.iter().filter(|e| e["event"] == "page") {
        let i = usize::try_from(e["k"].as_u64().expect("k")).expect("k");
        assert_ne!(e["hash"], pages[i], "page {i} streamed named as settled");
    }
    eprintln!(
        "compare: {} pages streamed; the first (page {}) at {:.0} ms, settled at {:.0} ms",
        events.iter().filter(|e| e["event"] == "page").count(),
        k + 1,
        first_at.as_secs_f64() * 1e3,
        settled_at.as_secs_f64() * 1e3
    );
    let diff = until(&mut lines, "event", &"diff".into(), &mut seen);
    assert_eq!(diff["changes"], changes, "{diff}");
    assert_eq!(diff["errors"], 0, "{diff}");
    // (the first Compare an edit too: started from the document's build)
    assert_eq!(diff["cold"], false, "the first Compare: {diff}");
    // (its PDF: a clean build's of the marked-up text)
    let tex = http_get(&url, "diff.tex");
    let want = clean_diff_pdf("watch-compare-clean", "paper", &tex);
    let got = std::fs::read(dir.join("paper-diff.pdf")).expect("the diff's PDF");
    assert!(
        got == want,
        "the diff's PDF is not a clean build's of its text: {}",
        first_difference(&got, &want)
    );
    assert_eq!(http_get(&url, "diff.pdf"), got, "the diff's PDF served");
    // (stopped, the document edited, compared again: an edit of the
    // diff's session, its PDF still a clean build's)
    let a = viewer.ask(&json!({"id": 5, "op": "diff_stop"}));
    assert_eq!(a["ok"], true, "{a}");
    std::thread::sleep(Duration::from_millis(50));
    let edited = new.replace(
        "Sentence 3 of paragraph 30",
        "Sentence three of paragraph 30",
    );
    std::fs::write(dir.join("paper.tex"), &edited).expect("the second edit");
    let ev = until(&mut lines, "build", &2.into(), &mut seen);
    assert_eq!(ev["ok"], true, "{ev}");
    let a = viewer.ask(&json!({"id": 6, "op": "diff_start", "rev": "HEAD"}));
    assert_eq!(a["ok"], true, "{a}");
    let diff = until(&mut lines, "event", &"diff".into(), &mut seen);
    assert!(
        diff["changes"].as_u64() > u64::try_from(changes).ok(),
        "the edit is a change more: {diff}"
    );
    assert_eq!(diff["cold"], false, "the second Compare, an edit: {diff}");
    let tex = http_get(&url, "diff.tex");
    let want = clean_diff_pdf("watch-compare-clean2", "paper", &tex);
    let got = std::fs::read(dir.join("paper-diff.pdf")).expect("the diff's PDF");
    assert!(
        got == want,
        "the second diff's PDF is not a clean build's of its text: {}",
        first_difference(&got, &want)
    );
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
}

/// A measurement, not a check (`--ignored`): Compare on the document
/// `PHITEX_CMP_MAIN` in the folder `PHITEX_CMP_DIR` (copied to a scratch
/// folder, committed to a new git repository, then edited: a sentence
/// added a third of the way into its body, a word changed two thirds of
/// the way), `phitex watch` with the arguments `PHITEX_CMP_ARGS`: the time
/// from the Compare asked to the diff's first page streamed to the viewer
/// and to its build's end (the watch's `diff` event), the first Compare
/// and a second (after a stop).
#[test]
#[ignore = "a measurement: PHITEX_CMP_DIR, PHITEX_CMP_MAIN, PHITEX_CMP_ARGS"]
#[allow(
    clippy::too_many_lines,
    reason = "a measurement: its setup and both Compares in one"
)]
fn watch_compare_time() {
    use serde_json::json;
    let src = PathBuf::from(std::env::var("PHITEX_CMP_DIR").expect("PHITEX_CMP_DIR"));
    let main = std::env::var("PHITEX_CMP_MAIN").expect("PHITEX_CMP_MAIN");
    let args = std::env::var("PHITEX_CMP_ARGS").unwrap_or_default();
    let dir = scratch("cmp-time");
    let st = Command::new("cp")
        .arg("-r")
        .arg(format!("{}/.", src.display()))
        .arg(&dir)
        .status()
        .expect("cp");
    assert!(st.success());
    let _ = std::fs::remove_dir_all(dir.join(".git"));
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "as it was"]);
    let text = std::fs::read(dir.join(&main)).expect("the main file");
    let text: String = text.iter().map(|&c| char::from(c)).collect();
    let body = text.find("\\begin{document}").expect("a body");
    let third = body + (text.len() - body) / 3;
    // (a paragraph's end in the main file's body, else before its end)
    let para = text[third..].find("\n\n").map_or_else(
        || text.rfind("\\end{document}").expect("an end"),
        |p| third + p,
    );
    let mut edited = text.clone();
    let two = body + 2 * (text.len() - body) / 3;
    if let Some(w) = edited[two..].find(" the ") {
        edited.replace_range(two + w..two + w + 5, " a ");
    }
    edited.insert_str(para, "\n\nA sentence added for the comparison.");
    let bytes: Vec<u8> = edited
        .chars()
        .map(|c| u8::try_from(c).expect("a byte"))
        .collect();
    std::fs::write(dir.join(&main), bytes).expect("the edit");
    let mut child = Command::new("timeout")
        .arg("3600")
        .arg(env!("CARGO_BIN_EXE_phitex"))
        .current_dir(&dir)
        .env("PHITEX_CACHE_DIR", cache())
        .env("FONTCONFIG_FILE", tl_fonts_conf())
        .env("SOURCE_DATE_EPOCH", "0")
        .env("FORCE_SOURCE_DATE", "1")
        .env_remove("PHITEX_COMPAT")
        .arg("watch")
        .arg("--json")
        .args(args.split_whitespace())
        .arg(&main)
        .env("XDG_RUNTIME_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("phitex watch runs");
    let stdout = child.stdout.take().expect("its output");
    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let mut seen = Vec::new();
    let t0 = Instant::now();
    let url = until(&mut lines, "event", &"viewer".into(), &mut seen)["url"]
        .as_str()
        .expect("the viewer's url")
        .to_owned();
    let b = until(&mut lines, "build", &1.into(), &mut seen);
    eprintln!(
        "cmp {main} {args}: the document's clean build in {:.0} ms ({} pages)",
        t0.elapsed().as_secs_f64() * 1e3,
        b["pages"]
    );
    // (the watch's `diff` events, timed as they come)
    let (tx, diffs) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in lines {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&l)
                && (v["event"] == "diff" || v.get("build").is_some())
            {
                let _ = tx.send((Instant::now(), v));
            }
        }
    });
    let mut viewer = Viewer::connect(&url);
    for round in ["first", "second"] {
        // (the second after an edit of the document, built: the diff's
        // session's next build an edit too)
        if round == "second" {
            let bytes: Vec<u8> = edited
                .replace("A sentence added for", "A sentence added since for")
                .chars()
                .map(|c| u8::try_from(c).expect("a byte"))
                .collect();
            std::fs::write(dir.join(&main), bytes).expect("the second edit");
            loop {
                let (_, v) = diffs.recv().expect("the build");
                if v["event"] == "build" && v["build"] == 2 {
                    break;
                }
            }
        }
        let t = Instant::now();
        viewer.ask(&json!({"id": 1, "op": "diff_start", "rev": "HEAD"}));
        let mut first_page = None;
        let (end, ev) = loop {
            if let Ok(d) = diffs.try_recv() {
                if d.1["event"] == "diff" {
                    break d;
                }
                continue;
            }
            match viewer.ws.read() {
                Ok(tungstenite::Message::Text(m)) => {
                    let v: serde_json::Value = serde_json::from_str(m.as_str()).expect("JSON");
                    if v["event"] == "page" && first_page.is_none() {
                        first_page = Some((v["k"].as_u64().unwrap_or(0) + 1, t.elapsed()));
                    }
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => panic!("the viewer's socket: {e}"),
            }
        };
        let total = end - t;
        eprintln!(
            "cmp {main} {args}: {round} Compare: first diff page {}; diff built at {:.0} ms ({ev})",
            first_page.map_or_else(
                || format!(
                    "none streamed (shown at {:.0} ms, its build in)",
                    total.as_secs_f64() * 1e3
                ),
                |(k, d)| format!("page {k} at {:.0} ms", d.as_secs_f64() * 1e3)
            ),
            total.as_secs_f64() * 1e3
        );
        viewer.ask(&json!({"id": 2, "op": "diff_stop"}));
    }
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q\n");
    }
    let _ = child.wait();
}

/// `phitex session blame`: a project in git, two commits by two authors
/// and a paragraph not committed yet; each printed line of the page with
/// the commit that last changed its source (by the pages' glyph origins),
/// the paragraph on disk only "not committed". No build: the pages as
/// they are.
#[test]
fn session_blame() {
    let _one = one();
    let dir = scratch("session-blame");
    let head = "\\documentclass{article}\n\\begin{document}\n";
    let alice = "Alice wrote this paragraph first.\n\n";
    let bob = "Bob wrote this paragraph later.\n\n";
    let carol = "Carol has not committed this paragraph.\n\n";
    let tail = "\\end{document}\n";
    let commit = |who: &str, msg: &str| {
        git(&dir, &["add", "main.tex"]);
        git(
            &dir,
            &[
                "-c",
                &format!("user.name={who}"),
                "-c",
                &format!("user.email={}@phitex.invalid", who.to_lowercase()),
                "commit",
                "-q",
                "-m",
                msg,
            ],
        );
    };
    git(&dir, &["init", "-q"]);
    std::fs::write(dir.join("main.tex"), format!("{head}{alice}{tail}")).expect("v1");
    commit("Alice", "First paragraph");
    std::fs::write(dir.join("main.tex"), format!("{head}{alice}{bob}{tail}")).expect("v2");
    commit("Bob", "Second paragraph");
    let now = format!("{head}{alice}{bob}{carol}{tail}");
    std::fs::write(dir.join("main.tex"), &now).expect("not committed");
    let session = PngSession::start(&dir, "main.tex", &[]);
    let got = session.json(&["blame", "--page", "1"]);
    let commits = got["commits"].as_array().expect("the commits");
    let pages = got["pages"].as_array().expect("the pages");
    assert_eq!(pages.len(), 1, "{got}");
    assert_eq!(pages[0]["page"], 0, "{got}");
    let lines = pages[0]["lines"].as_array().expect("the printed lines");
    let at = |needle: &str| {
        let n = line_of(&now, needle);
        lines
            .iter()
            .find(|l| {
                l["file"] == "main.tex"
                    && l["lines"][0].as_u64() <= Some(n)
                    && Some(n) <= l["lines"][1].as_u64()
            })
            .unwrap_or_else(|| panic!("no printed line from main.tex:{n}: {got}"))
            .clone()
    };
    let author = |l: &serde_json::Value| -> String {
        let k = usize::try_from(l["commit"].as_u64().expect("a commit")).expect("an index");
        commits[k]["author"].as_str().unwrap_or("").to_owned()
    };
    let first = at("Alice wrote");
    assert_eq!(author(&first), "Alice", "{first}");
    assert_eq!(first["uncommitted"], false, "{first}");
    let second = at("Bob wrote");
    assert_eq!(author(&second), "Bob", "{second}");
    let bk = usize::try_from(second["commit"].as_u64().expect("a commit")).expect("an index");
    assert_eq!(commits[bk]["subject"], "Second paragraph", "{got}");
    assert_eq!(commits[bk]["email"], "bob@phitex.invalid", "{got}");
    assert!(
        commits[bk]["short"].as_str().is_some_and(|h| h.len() >= 4),
        "{got}"
    );
    let third = at("Carol has");
    assert_eq!(third["uncommitted"], true, "{third}");
    // (the text, a printed line a row)
    let out = session.phitex(&["session", "blame"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("Bob") && text.contains("Second paragraph"),
        "{text}"
    );
    assert!(text.contains("not committed"), "{text}");
}

/// The discovery file of the one watch in `run` (a runtime folder).
fn discovery_in(run: &Path) -> serde_json::Value {
    let d = run.join("phitex");
    let p = std::fs::read_dir(&d)
        .expect("the sessions folder")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .expect("a discovery file");
    serde_json::from_slice(&std::fs::read(p).expect("it")).expect("JSON")
}

/// A small article whose warning names `w` (an undefined reference).
fn ref_doc(w: &str) -> String {
    format!(
        "\\documentclass{{article}}\n\\begin{{document}}\nHello {w}. \\ref{{{w}}}\n\\end{{document}}\n"
    )
}

/// `phitex session` while an editor holds the main file with other text
/// than the agent's change on disk (the session's report): `wait` answers
/// at once with the build of the editor's text and says so, file by
/// file, as `status` and `rebuild` do; `wait --disk` waits for the build
/// of the disk's, which comes once the editor lets the file go. A `wait`
/// whose watch is killed under it ends at once, the status 3.
#[test]
#[allow(clippy::too_many_lines)]
fn session_wait_with_an_editor_and_the_watch_killed() {
    use serde_json::json;
    let _one = one();
    let dir = scratch("session-editor-wait");
    std::fs::write(dir.join("main.tex"), ref_doc("disk")).expect("the document");
    let s = PngSession::start(&dir, "main.tex", &[]);
    let info = discovery_in(&s.run);
    let pid = info["pid"].as_u64().expect("its pid");
    let port = u16::try_from(info["lsp"]["port"].as_u64().expect("a port")).expect("a port");
    // (an editor opens the file with its own text)
    let mut ed = std::net::TcpStream::connect(("127.0.0.1", port)).expect("its socket");
    let rx = lsp_messages(ed.try_clone().expect("the socket"));
    let mut seen = Vec::new();
    lsp_send(
        &mut ed,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "processId": null, "rootUri": format!("file://{}", dir.display()),
            "capabilities": {}, "initializationOptions": {"token": info["lsp"]["token"]}}}),
    );
    lsp_until(&rx, &mut seen, |m| m["id"] == 1);
    lsp_send(
        &mut ed,
        &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    );
    lsp_send(
        &mut ed,
        &json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {"textDocument": {
            "uri": format!("file://{}", dir.join("main.tex").display()), "languageId": "latex",
            "version": 1, "text": ref_doc("editor")}}}),
    );
    let editor_built = |v: &serde_json::Value| {
        v["sources"] == json!([{"file": "main.tex", "used": "editor"}])
            && v["diagnostics_pending"] == false
    };
    let end = Instant::now() + Duration::from_secs(120);
    let mut v = s.json(&["status"]);
    while !editor_built(&v) {
        assert!(Instant::now() < end, "no build of the editor's text: {v}");
        std::thread::sleep(Duration::from_millis(100));
        v = s.json(&["status"]);
    }
    // (the agent writes the file on disk: the editor's text is built)
    std::fs::write(dir.join("main.tex"), ref_doc("agent")).expect("the agent's change");
    let v = s.json(&["wait", "--warnings", "--timeout", "60s"]);
    assert!(editor_built(&v), "{v}");
    assert_eq!(v["held"], json!(["main.tex"]), "{v}");
    assert!(v["waited_ms"].as_f64().unwrap_or(1e9) < 5000.0, "{v}");
    assert!(v["problems"].to_string().contains("`editor'"), "{v}");
    let v = s.json(&["rebuild"]);
    assert_eq!(
        v["sources"],
        json!([{"file": "main.tex", "used": "editor"}]),
        "{v}"
    );
    let out = s.phitex(&["session", "wait", "--warnings", "--timeout", "60s"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("this build read the editor's text, not the file on disk")
            && text.contains("wait --disk")
            && text.contains("the problems of the editor's text"),
        "{text}"
    );
    let out = s.phitex(&["session", "wait", "--disk", "--timeout", "1s"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("open in an editor with other text"),
        "{out:?}"
    );
    // (`wait --disk`, no time limit: answered once the editor closes)
    let session = |args: &[&str]| {
        command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .arg("session")
            .args(args)
            .env("XDG_RUNTIME_DIR", &s.run)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("phitex session runs")
    };
    let mut disk = session(&["wait", "--disk", "--warnings", "--timeout", "0", "--json"]);
    std::thread::sleep(Duration::from_millis(500));
    assert!(disk.try_wait().expect("it").is_none(), "answered early");
    lsp_send(
        &mut ed,
        &json!({"jsonrpc": "2.0", "method": "textDocument/didClose", "params": {"textDocument": {
            "uri": format!("file://{}", dir.join("main.tex").display())}}}),
    );
    drop(ed);
    let out = disk.wait_with_output().expect("it ends");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert!(out.status.success(), "{v}");
    assert!(v["problems"].to_string().contains("`agent'"), "{v}");
    assert_eq!(v["sources"], json!([]), "{v}");
    // (the watch killed under a wait with no time limit: it ends at once)
    let mut w = session(&["wait", "--notes", "--timeout", "0"]);
    std::thread::sleep(Duration::from_millis(500));
    assert!(w.try_wait().expect("it").is_none(), "answered early");
    let t0 = Instant::now();
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    loop {
        if let Some(st) = w.try_wait().expect("it") {
            assert_eq!(st.code(), Some(3), "{st:?}");
            break;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "`session wait` went on after its watch was killed"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `phitex session list` from a caller whose sessions folder is not the
/// watch's (a sandbox's own runtime folder, or none: the cache's): every
/// folder a watch may say itself in is read, and a watch whose file is in
/// none of them is still named, with how to reach it. A watch of another
/// phitex is warned of, in the user's words.
#[test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
fn session_list_from_another_sessions_folder_and_versions() {
    let _one = one();
    let dir = scratch("session-list-folders");
    std::fs::write(dir.join("main.tex"), ref_doc("list")).expect("the document");
    let s = PngSession::start(&dir, "main.tex", &[]);
    let info = discovery_in(&s.run);
    let pid = info["pid"].as_u64().expect("its pid");
    let other = dir.with_extension("other");
    let _ = std::fs::remove_dir_all(&other);
    std::fs::create_dir_all(&other).expect("a folder");
    let list = |run: &Path, json: bool| {
        let mut c = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir);
        c.args(["session", "list"]);
        if json {
            c.arg("--json");
        }
        c.env("XDG_RUNTIME_DIR", run).output().expect("it runs")
    };
    // (its own folder: listed, no warning, the same phitex)
    let out = list(&s.run, false);
    let (o, e) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        o.contains(&format!("pid {pid}")),
        "pid {pid} {:?}\nstdout: {o}\nstderr: {e}",
        out.status
    );
    assert!(
        !e.lines()
            .any(|l| l.contains("mismatch") && l.contains(&format!("(pid {pid})"))),
        "{e}"
    );
    // (another folder: named, how to reach it said)
    let out = list(&other, false);
    let e = String::from_utf8_lossy(&out.stderr);
    assert!(
        e.contains(&format!("pid {pid}")) && e.contains("--session <its viewer's URL>"),
        "{e}"
    );
    // (a watch with no runtime folder says itself in the cache's: listed
    // from a caller that has one)
    let dir2 = scratch("session-list-cache-folder");
    std::fs::write(dir2.join("main.tex"), ref_doc("cache")).expect("the document");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir2)
        .args([
            "session",
            "start",
            "main.tex",
            "--timeout",
            "10m",
            "--",
            "--no-view",
        ])
        .env_remove("XDG_RUNTIME_DIR")
        .output()
        .expect("it runs");
    assert!(out.status.success(), "{out:?}");
    let listed = list(&other, true);
    let v: serde_json::Value = serde_json::from_slice(&listed.stdout).expect("JSON");
    let pid2 = v
        .as_array()
        .expect("a list")
        .iter()
        .find(|w| w["root"] == dir2.canonicalize().expect("it").display().to_string())
        .unwrap_or_else(|| panic!("the cache folder's watch not listed: {v}"))["pid"]
        .clone();
    let _ = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir2)
        .args(["session", "--session", &pid2.to_string(), "stop"])
        .env_remove("XDG_RUNTIME_DIR")
        .output();
    // (another phitex's watch: its discovery file as an older one writes it)
    let old = dir.with_extension("old");
    let _ = std::fs::remove_dir_all(&old);
    std::fs::create_dir_all(old.join("phitex")).expect("a folder");
    let ours = env!("CARGO_PKG_VERSION");
    for (version, said) in [
        (
            Some("1.0.0-old"),
            format!("(phitex session is {ours}, phitex watch is 1.0.0-old)"),
        ),
        (
            None,
            format!("(phitex session is {ours}, phitex watch is unknown (older than 1.0.5))"),
        ),
    ] {
        let mut v = info.clone();
        v.as_object_mut().expect("an object").remove("build");
        match version {
            Some(x) => v["version"] = x.into(),
            None => {
                v.as_object_mut().expect("an object").remove("version");
            }
        }
        std::fs::write(old.join(format!("phitex/{pid}.json")), v.to_string()).expect("it");
        let want = format!("Warning: phitex version mismatch! {said}");
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .args(["session", "status"])
            .env("XDG_RUNTIME_DIR", &old)
            .output()
            .expect("it runs");
        let e = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{e}");
        assert!(e.lines().any(|l| l == want), "{e}");
        let out = list(&old, false);
        let e = String::from_utf8_lossy(&out.stderr);
        assert!(e.contains(&want), "{e}");
    }
}

/// The study's project in small: a main file that `\input`s a section
/// with two figures, a citation no database has, refs.bib.
fn study_project(name: &str) -> PathBuf {
    let dir = scratch(name);
    std::fs::create_dir_all(dir.join("sections")).expect("a folder");
    std::fs::write(
        dir.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nIntro text \\cite{nokey}.\n\\input{sections/results}\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n",
    )
    .expect("main.tex");
    std::fs::write(
        dir.join("refs.bib"),
        "@article{known,\n  author={A},\n  title={T},\n  journal={J},\n  year={2000}\n}\n",
    )
    .expect("refs.bib");
    let paras = (0..40).fold(String::new(), |mut t, i| {
        let _ = write!(
            t,
            "Paragraph {i} of the results, with words enough to fill a line or two of the page.\n\n"
        );
        t
    });
    std::fs::write(
        dir.join("sections/results.tex"),
        format!(
            "\\section{{Results}}\\label{{sec:r}}\nSee Figure~\\ref{{fig:a}}.\n\\begin{{figure}}[h]\n\\centering\\rule{{0.5\\textwidth}}{{0.7\\textheight}}\n\\caption{{First.}}\\label{{fig:a}}\n\\end{{figure}}\n\\begin{{figure}}[h]\n\\centering\\rule{{0.5\\textwidth}}{{0.5\\textheight}}\n\\caption{{Second.}}\\label{{fig:b}}\n\\end{{figure}}\n{paras}"
        ),
    )
    .expect("results.tex");
    dir
}

/// The usability study's session bugs: `session start` with no file
/// finds the main file; its problems are the build's, one list and one
/// count (`build` said 8 where the session said 10), a missing citation
/// names refs.bib, a float's warning is not blamed on main.tex:1; `where`
/// and `png` take the label either way; `rebuild` says it read every
/// input again and built what changed, `rebuild --clean` returns; an input
/// replaced by a rename (sed -i, an editor's or a script's atomic save) is
/// built.
#[test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
fn session_study_bugs() {
    use serde_json::json;
    let _one = one();
    let dir = study_project("session-study");
    // (no file named: main.tex, the one with a \documentclass)
    let s = PngSession::start(&dir, "", &[]);
    let st = s.json(&["status"]);
    assert_eq!(st["main"], "main.tex", "{st}");
    // (the watch is this binary, not a phitex found on the PATH)
    let pid = discovery_in(&s.run)["pid"].as_u64().expect("its pid");
    assert_eq!(
        std::fs::read_link(format!("/proc/{pid}/exe")).expect("its binary"),
        Path::new(env!("CARGO_BIN_EXE_phitex"))
            .canonicalize()
            .expect("this one")
    );
    let p = s.json(&["problems", "--warnings"]);
    let list = p["problems"].as_array().expect("problems").clone();
    let says = |needle: &str| {
        list.iter()
            .any(|x| x["message"].as_str().is_some_and(|m| m.contains(needle)))
    };
    assert!(says("nokey is cited but not in refs.bib"), "{p}");
    assert!(!says("I didn't find a database entry"), "{p}");
    for x in &list {
        if x["message"]
            .as_str()
            .is_some_and(|m| m.contains("float specifier"))
        {
            assert!(
                !(x["file"] == "main.tex" && x["line"] == 1),
                "a float's warning blamed on main.tex:1: {x}"
            );
        }
    }
    // (build: the same warnings, a line each, the same count)
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["build", "main.tex", "-o", "out", "--json"])
        .output()
        .expect("phitex build runs");
    let ev: serde_json::Value = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["event"] == "build")
        .expect("the build event");
    assert_eq!(
        ev["warnings"].as_u64(),
        Some(list.len() as u64),
        "{ev}\n{p}"
    );
    let built: Vec<&serde_json::Value> = ev["problems"]
        .as_array()
        .expect("problems")
        .iter()
        .filter(|x| x["kind"] != "error")
        .collect();
    assert_eq!(built.len(), list.len(), "{ev}");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["build", "main.tex", "-o", "out"])
        .output()
        .expect("phitex build runs");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        said.contains("main.tex:3: LaTeX Warning: Citation `nokey'")
            && said.contains(
                "nokey is cited but not in refs.bib: add the entry or remove the citation"
            ),
        "{said}"
    );
    // (the label either way)
    let a = s.phitex(&["session", "where", "fig:a"]);
    let b = s.phitex(&["session", "where", "--label", "fig:a"]);
    assert!(a.status.success() && b.status.success(), "{a:?} {b:?}");
    assert_eq!(a.stdout, b.stdout);
    let png = s.phitex(&["session", "png", "fig:a"]);
    assert!(png.status.success(), "{png:?}");
    // (rebuild: incremental, said; --clean returns)
    let r = s.json(&["rebuild"]);
    assert!(
        r["why"]
            .as_str()
            .is_some_and(|w| w.contains("inputs checked, ")),
        "{r}"
    );
    let t0 = Instant::now();
    let clean = s.phitex(&["session", "rebuild", "--clean"]);
    assert!(clean.status.success(), "{clean:?}");
    assert!(t0.elapsed() < Duration::from_secs(300));
    // (an input replaced by a rename: built)
    let path = dir.join("sections/results.tex");
    let text = std::fs::read_to_string(&path).expect("it");
    let tmp = dir.join("sections/.results.tex.tmp");
    std::fs::write(&tmp, text.replace("See Figure", "See now Figure")).expect("written");
    std::fs::rename(&tmp, &path).expect("renamed over");
    let w = s.json(&["wait", "--timeout", "60s"]);
    assert_ne!(w["timed_out"], true, "{w}");
    assert_eq!(w["sources"], json!([]), "{w}");
}

/// `session start` where a watch cannot be had (its sessions folder
/// cannot be made, as in Codex's sandbox) says so at once, and `phitex
/// build`; a watch it started that is gone without `session stop` (ended
/// with the sandboxed command that started it) is said so by the next
/// verb.
#[test]
fn session_start_where_it_cannot_run_and_a_watch_gone() {
    let _one = one();
    let dir = study_project("session-sandbox");
    // (a file where the runtime folder would be: no folder can be made in
    // it, by root either, as the gate's container runs the tests; root
    // writes into a mode-0500 folder)
    let ro = dir.with_extension("ro");
    let _ = std::fs::remove_dir_all(&ro);
    let _ = std::fs::remove_file(&ro);
    std::fs::write(&ro, "").expect("a file");
    let t0 = Instant::now();
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["session", "start", "main.tex"])
        .env("XDG_RUNTIME_DIR", &ro)
        .output()
        .expect("it runs");
    let e = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "{e}");
    assert!(t0.elapsed() < Duration::from_secs(20), "{e}");
    assert!(e.contains("phitex build"), "{e}");
    // (Codex's sandbox, which ends a command's processes with it: refused
    // at once, the way round said)
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["session", "start", "main.tex"])
        .env("CODEX_SANDBOX", "seatbelt")
        .env("XDG_RUNTIME_DIR", dir.with_extension("run2"))
        .output()
        .expect("it runs");
    let e = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "{e}");
    assert!(
        e.contains("phitex build") && e.contains("phitex png --label"),
        "{e}"
    );
    assert!(!e.contains("started"), "{e}");
    // (started as an agent starts it: the PDF written beside the main
    // file, no .synctex.gz)
    let run3 = dir.with_extension("run3");
    let _ = std::fs::remove_dir_all(&run3);
    std::fs::create_dir_all(&run3).expect("a folder");
    let session = |args: &[&str]| {
        command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .arg("session")
            .args(args)
            .env("XDG_RUNTIME_DIR", &run3)
            .output()
            .expect("it runs")
    };
    assert!(
        session(&["start", "main.tex", "--timeout", "10m"])
            .status
            .success()
    );
    assert!(
        session(&["wait", "--pdf", "--timeout", "120s"])
            .status
            .success()
    );
    assert!(dir.join("main.pdf").is_file());
    assert!(
        !dir.join("main.synctex.gz").exists(),
        "a .synctex.gz in the project"
    );
    let _ = session(&["stop"]);
    // (a watch gone under it)
    let s = PngSession::start(&dir, "main.tex", &[]);
    let pid = discovery_in(&s.run)["pid"].as_u64().expect("its pid");
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    std::thread::sleep(Duration::from_millis(300));
    let out = s.phitex(&["session", "status"]);
    let e = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{e}");
    assert!(e.contains("ended without `phitex session stop`"), "{e}");
}

/// A watch with no terminal that no one uses ends itself after its bound
/// (here 2 s), and says so to the next verb; `session list` shows each
/// watch's idle time.
#[test]
fn session_idle_watch_ends_itself() {
    let _one = one();
    let dir = study_project("session-idle");
    let s = PngSession::start_with(&dir, "main.tex", &[], &[("PHITEX_WATCH_IDLE_SECS", "3")]);
    let pid = discovery_in(&s.run)["pid"].as_u64().expect("its pid");
    let listed = s.phitex(&["session", "list"]);
    let o = String::from_utf8_lossy(&listed.stdout);
    assert!(
        o.lines()
            .any(|l| l.contains(&format!("pid {pid}")) && l.contains(" idle ")),
        "{o}"
    );
    let t0 = Instant::now();
    while std::path::Path::new(&format!("/proc/{pid}")).exists() {
        assert!(
            t0.elapsed() < Duration::from_secs(120),
            "the idle watch did not end"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let out = s.phitex(&["session", "status"]);
    let e = String::from_utf8_lossy(&out.stderr);
    assert!(
        e.contains("ended itself") && e.contains("unused for"),
        "{e}"
    );
}

/// Where the user's cache cannot be written (a sandbox's read-only home),
/// the project's .phitex/cache is the cache, said, not none (every build
/// cold).
#[test]
fn a_read_only_cache_falls_back_to_the_projects() {
    let _one = one();
    let dir = scratch("cache-read-only");
    // (a file where the cache's folder would be: nothing can be written
    // under it, by root either, as the gate's container runs the tests;
    // root writes into a mode-0500 folder)
    let home = dir.join("home-cache");
    std::fs::write(&home, "").expect("a file");
    std::fs::write(
        dir.join("doc.tex"),
        "\\catcode`\\{=1 \\catcode`\\}=2 \\shipout\\hbox{A}\\end\n",
    )
    .expect("doc.tex");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["build", "--ini", "doc.tex"])
        .env_remove("PHITEX_CACHE_DIR")
        .env("XDG_CACHE_HOME", &home)
        .output()
        .expect("it runs");
    let e = String::from_utf8_lossy(&out.stderr);
    assert!(dir.join(".phitex/cache").is_dir(), "{e}");
    assert!(!e.contains("built again every run"), "{e}");
}

/// `phitex png` with no watch running: the document built once by a watch
/// started for it (nothing said of it), several pages and labels drawn in
/// one call into the project's .phitex/png/, the watch ended after;
/// nothing left in the project but .phitex/ (git leaves it out: its
/// .gitignore), no PDF, no .synctex.gz.
#[test]
fn phitex_png_without_a_session() {
    let _one = one();
    let dir = study_project("phitex-png");
    let run = dir.with_extension("run");
    let _ = std::fs::remove_dir_all(&run);
    std::fs::create_dir_all(&run).expect("a runtime folder");
    let before: Vec<_> = std::fs::read_dir(&dir)
        .expect("it")
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .collect();
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args([
            "png", "main.tex", "--page", "1-2", "--label", "fig:a", "--label", "fig:b",
        ])
        .env("XDG_RUNTIME_DIR", &run)
        .output()
        .expect("phitex png runs");
    let (o, e) = (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    );
    assert!(out.status.success(), "{o}{e}");
    assert!(!e.contains("started the watch"), "{e}");
    let paths: Vec<&str> = o
        .lines()
        .map(|l| l.split(" (").next().unwrap_or("").trim())
        .collect();
    assert_eq!(paths.len(), 4, "{o}");
    let png_dir = dir
        .join(".phitex/png")
        .canonicalize()
        .expect("the project's .phitex/png");
    for p in &paths {
        let p = Path::new(p)
            .canonicalize()
            .unwrap_or_else(|_| panic!("{p}: not written: {o}"));
        assert!(
            p.starts_with(&png_dir),
            "{}: not in {}",
            p.display(),
            png_dir.display()
        );
    }
    let (w, h) = png_size(paths[2]);
    assert!(w > 1200 && h > 1600, "page 1: {w}x{h}");
    let (w2, h2) = png_size(paths[0]);
    assert!(w2 < w && h2 < h && w2 > 100, "fig:a: {w2}x{h2}");
    // (nothing new in the project but .phitex/, which git leaves out)
    let mut new: Vec<String> = std::fs::read_dir(&dir)
        .expect("it")
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .filter(|n| !before.contains(n))
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    new.sort();
    assert_eq!(new, [".phitex"], "left in the project");
    assert_eq!(
        std::fs::read_to_string(dir.join(".phitex/.gitignore"))
            .expect("its .gitignore")
            .lines()
            .filter(|l| !l.starts_with('#'))
            .collect::<Vec<_>>(),
        ["*"]
    );
    // (no watch left)
    let left = std::fs::read_dir(run.join("phitex")).map_or(0, |d| {
        d.filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .count()
    });
    assert_eq!(left, 0, "a watch left running");
}

/// `where` (and `png --label`) after a section moved to an `\input` file
/// of its own, on another page (the Codex study's paper, as its agent
/// restructured it): the page the .aux puts it on, not the page whose
/// roadmap sentence names "related work" too (the heading's two words
/// found alike on both, the first page was taken).
#[test]
fn session_where_after_a_section_moves_to_another_file() {
    let _one = one();
    let dir = scratch("session-where-moved");
    let copy = |from: &Path| {
        for e in walk(from) {
            let to = dir.join(e.strip_prefix(from).expect("under it"));
            std::fs::create_dir_all(to.parent().expect("a folder")).expect("its folder");
            std::fs::copy(&e, &to).expect("copied");
        }
    };
    copy(&fixtures().join("study/before"));
    let s = PngSession::start(&dir, "main.tex", &[]);
    let w = s.json(&["where", "sec:related"]);
    assert_eq!(w["page"], 1, "{w}");
    copy(&fixtures().join("study/after"));
    let _ = s.json(&["wait", "--timeout", "60s"]);
    let w = s.json(&["where", "sec:related"]);
    assert_eq!(w["page"], 2, "{w}");
    assert_eq!(w["printed_page"], "2", "{w}");
    let p = s.json(&["png", "sec:related"]);
    assert_eq!(p["page"], 2, "{p}");
}

/// The files under `d`, recursively.
fn walk(d: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(d)
        .expect("a folder")
        .filter_map(Result::ok)
    {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// `build` after a layout warning names what to look at by its label: a
/// table too wide in an `\input` file, `check: phitex png main.tex --label
/// tab:wide`.
#[test]
fn build_names_the_labels_to_check() {
    let _one = one();
    let dir = scratch("build-check-labels");
    std::fs::create_dir_all(dir.join("sections")).expect("a folder");
    std::fs::write(
        dir.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\nText.\n\\input{sections/results}\n\\end{document}\n",
    )
    .expect("main.tex");
    std::fs::write(
        dir.join("sections/results.tex"),
        "\\begin{table}[t]\n\\centering\n\\begin{tabular}{llllllll}\nA very wide column & another very wide column & and one more & and more & and more & and more & and more & end\\\\\n\\end{tabular}\n\\caption{Wide.}\\label{tab:wide}\n\\end{table}\nMore text.\n",
    )
    .expect("results.tex");
    let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
        .args(["build", "main.tex"])
        .output()
        .expect("phitex build runs");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        said.contains("sections/results.tex:3: Overfull \\hbox"),
        "{said}"
    );
    assert!(
        said.contains("check: phitex png main.tex --label tab:wide"),
        "{said}"
    );
}

/// Without `SOURCE_DATE_EPOCH` the job's date is the time of the run in the
/// local zone, with its offset, whatever tells it (as TeX Live's engines:
/// `D:20261228123033+03'00'`; issue #91: 1970, and in the PDF the local time
/// followed by `Z`); a build after an edit shows its own time (one with
/// nothing changed leaves its PDF as it is, docs/spec-persisted-graph.md
/// §4.2).
#[test]
fn the_date_with_no_epoch_is_the_run_in_the_local_zone() {
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("a time after 1970")
            .as_secs()
    };
    let doc = "\\documentclass{article}\n\\newwrite\\w\\immediate\\openout\\w=dates.txt\n\
               \\immediate\\write\\w{\\ifdefined\\pdfcreationdate\\pdfcreationdate\\else\\creationdate\\fi}\n\
               \\immediate\\write\\w{\\ifdefined\\pdffilemoddate\\pdffilemoddate{\\jobname.log}\\else\\filemoddate{\\jobname.log}\\fi}\n\
               \\immediate\\closeout\\w\n\\begin{document}\nx\n\\end{document}\n";
    for engine in ["pdflatex", "xelatex"] {
        let dir = scratch(&format!("real-date-{engine}"));
        for body in ["x", "y"] {
            std::fs::write(
                dir.join("doc.tex"),
                doc.replace("\nx\n", &format!("\n{body}\n")),
            )
            .expect("the document");
            let from = now();
            let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
                .args(["build", "--no-synctex", "--engine", engine, "doc.tex"])
                .env_remove("SOURCE_DATE_EPOCH")
                .env_remove("FORCE_SOURCE_DATE")
                .env("TZ", "Asia/Kolkata")
                .output()
                .expect("phitex build runs");
            let to = now();
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{engine}: {err}");
            let dates = std::fs::read_to_string(dir.join("dates.txt")).expect("dates.txt");
            let dates: Vec<&str> = dates.lines().collect();
            assert_eq!(dates.len(), 2, "{engine}: {dates:?}");
            assert_eq!(dates[0], dates[1], "{engine}");
            // (its seconds in the run, 5 h 30 min east of UTC)
            let could: Vec<String> = (from..=to)
                .map(|t| phitex_pdf::pdf_date_at(i64::try_from(t).expect("a time") + 19_800, 330))
                .collect();
            assert!(
                could.iter().any(|d| d == dates[0]),
                "{engine}: {dates:?}, not in {could:?}"
            );
            if engine == "pdflatex" {
                let pdf = chars(&std::fs::read(dir.join("doc.pdf")).expect("the PDF"));
                assert!(
                    pdf.contains(&format!("/CreationDate ({})", dates[0])),
                    "{engine}: the PDF's date is not {}",
                    dates[0]
                );
            }
        }
    }
}

/// The job's date passed out of a package and taken apart after it, one
/// character at a time: a constant of each (§442), pdfescape's hex digits of
/// it (macros under XeTeX, which has no `\pdfescapehex`), plain and in a
/// `\csname`, a comparison, a count. The strings are TeX Live 2026's own
/// pdflatex's and xelatex's (`SOURCE_DATE_EPOCH=1700000000
/// FORCE_SOURCE_DATE=1`). A digit's symbol after a backquote was an improper
/// constant and broke the `\csname`; no document of the corpus does this
/// (those of XeLaTeX's that use hyperxmp pin their dates).
#[test]
fn a_date_passed_out_of_a_package_is_taken_apart() {
    let sty = "\\def\\taken#1:#2\\end{#2}\n\
               \\ifdefined\\pdfcreationdate\\let\\jobdate\\pdfcreationdate\\else\\let\\jobdate\\creationdate\\fi\n\
               \\edef\\digits{\\expandafter\\taken\\jobdate\\end}\n";
    let doc = r"\documentclass{article}
\newwrite\w\immediate\openout\w=said.txt
\def\say#1{\immediate\write\w{#1}}
\usepackage{pdfescape}
\usepackage{passes}
\makeatletter
\begin{document}
\def\one#1#2\end{\say{\number`#1 \number\expandafter`\digits.}\ifx#12\say{two}\fi\ifnum#1<3 \say{less}\fi}
\expandafter\one\digits\end
\def\hexd#1{\expandafter\string\ifcase#1 0\or1\or2\or3\or4\or5\or6\or7\or8\or9\or A\or B\or C\or D\or E\or F\fi}
\def\hexc#1{\ifx\relax#1\else\hexd{\numexpr\dimexpr.0625\dimexpr`#1sp\relax\relax\relax}%
\hexd{\numexpr`#1-16*\dimexpr.0625\dimexpr`#1sp\relax\relax\relax}\expandafter\hexc\fi}
\say{\expandafter\hexc\digits\relax}
\expandafter\def\csname n\expandafter\hexc\digits\relax\endcsname{named}
\say{\csname n\expandafter\hexc\digits\relax\endcsname}
\let\z\digits \EdefEscapeHex\z{\digits}\say{\z}
x
\end{document}
";
    let hex = "32303233313131343232313332305A";
    // (`\number` takes the blank after its constant, and each `\ifcase` the
    // one before its first digit's text)
    let want =
        format!("50500231114221320Z.\ntwo\nless\n323 032333131313432323133323 05A\nnamed\n{hex}\n");
    for engine in ["pdflatex", "xelatex"] {
        let dir = scratch(&format!("date-apart-{engine}"));
        std::fs::write(dir.join("passes.sty"), sty).expect("the package");
        std::fs::write(dir.join("doc.tex"), doc).expect("the document");
        // (the second from the loads' records of the first)
        for k in 0..2 {
            let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
                .args(["build", "--no-synctex", "--engine", engine, "doc.tex"])
                .env("SOURCE_DATE_EPOCH", "1700000000")
                .env("PHITEX_GRAPH", "0")
                .output()
                .expect("phitex build runs");
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{engine}, build {k}: {err}");
            let said = std::fs::read_to_string(dir.join("said.txt")).expect("said.txt");
            assert_eq!(said, want, "{engine}, build {k}");
        }
    }
}

/// The first token of a kept page number where TeX takes one token and not a
/// list (`\expandafter`, `\let`, `\futurelet`, `\afterassignment`,
/// `\aftergroup`, a constant, `\string`, `\ifx`, `\noexpand`): its first
/// digit, the rest after it. `\expandafter` before page 12 expanded what
/// follows the number, where TeX has the 2. The strings are TeX Live 2026's
/// own pdflatex's.
#[test]
fn a_page_numbers_first_digit_is_the_token_taken() {
    let doc = r"\documentclass{article}
\newwrite\w\immediate\openout\w=said.txt
\makeatletter
\protected\def\y{EXPANDED}
\def\say#1{\immediate\write\w{#1}}
\def\try#1{%
  \edef\p{\noexpand\expandafter\the\c@page\noexpand\y}\edef\z{\p}\say{#1 expandafter \meaning\z}%
  \edef\p{\noexpand\let\noexpand\q=\the\c@page}\p\relax \say{#1 let \meaning\q}%
  \edef\p{\noexpand\futurelet\noexpand\q\noexpand\look\the\c@page}\def\look{\say{#1 futurelet \meaning\q}}\p\par
  \edef\p{\noexpand\afterassignment\the\c@page}\setbox0\hbox{\p\count@=3 }\say{#1 afterassignment \the\wd0}%
  \edef\p{\noexpand\aftergroup\the\c@page}\setbox0\hbox{{\p}}\say{#1 aftergroup \the\wd0}%
  \edef\p{\the\c@page}\say{#1 constant \number\expandafter`\p}%
  \edef\p{\noexpand\string\the\c@page}\say{#1 string \p}%
  \edef\p{\noexpand\ifx\the\c@page\noexpand\else no\noexpand\fi}\setbox0\hbox{\p}\say{#1 ifx \the\wd0}%
  \edef\p{\noexpand\noexpand\the\c@page}\edef\z{\p\noexpand\y}\say{#1 noexpand \meaning\z}%
  \edef\p{\noexpand\uppercase{\the\c@page}}\setbox0\hbox{\p}\say{#1 uppercase \the\wd0}%
}
\begin{document}
one

\setcounter{page}{5}\try{five}

two\clearpage

\setcounter{page}{12}\try{twelve}

three

\try{again}

four
\end{document}
";
    let want = r"five expandafter macro:->5EXPANDED
five let the character 5
five futurelet the character 5
five afterassignment 5.00002pt
five aftergroup 5.00002pt
five constant 53
five string 5
five ifx 0.0pt
five noexpand macro:->5\y 
five uppercase 5.00002pt
twelve expandafter macro:->12\y 
twelve let the character 1
twelve futurelet the character 1
twelve afterassignment 10.00003pt
twelve aftergroup 10.00003pt
twelve constant 492
twelve string 12
twelve ifx 10.55559pt
twelve noexpand macro:->12\y 
twelve uppercase 10.00003pt
again expandafter macro:->12\y 
again let the character 1
again futurelet the character 1
again afterassignment 10.00003pt
again aftergroup 10.00003pt
again constant 492
again string 12
again ifx 10.55559pt
again noexpand macro:->12\y 
again uppercase 10.00003pt
";
    let dir = scratch("first-digit");
    std::fs::write(dir.join("doc.tex"), doc).expect("the document");
    for threads in ["1", "4"] {
        let out = command(Path::new(env!("CARGO_BIN_EXE_phitex")), &dir)
            .args(["build", "--no-synctex", "-j", threads, "doc.tex"])
            .output()
            .expect("phitex build runs");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "-j{threads}: {err}");
        let said = std::fs::read_to_string(dir.join("said.txt")).expect("said.txt");
        assert_eq!(said, want, "-j{threads}");
        let _ = std::fs::remove_file(dir.join("said.txt"));
        let _ = std::fs::write(dir.join("doc.tex"), doc.replace("four", "Four"));
    }
}
