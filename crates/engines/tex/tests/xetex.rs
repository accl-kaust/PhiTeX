//! XeTeX (docs/spec-xetex.md): the XDV file equals `xetex -no-pdf`'s,
//! at one thread and at eight. The oracles are TeX Live 2026's
//! (`oracle/fixtures/xetex/bless.sh`, `SOURCE_DATE_EPOCH=0`,
//! `FORCE_SOURCE_DATE=1`): `ini/NAME.xdv` from `xetex -ini -etex
//! NAME.tex`; `plain/NAME.xdv` from `xetex -ini -etex` on plain.tex as
//! the plain gates load it followed by `oracle/fixtures/plain/NAME.tex`
//! (`-default`: with `\output={}` between them), one file.
//!
//! `PHITEX_GATE=NAME` runs that case alone; `PHITEX_GATE_OUT=DIR`
//! writes each XDV made there.

use crate::common;
#[path = "fcindex/mod.rs"]
mod fcindex;

use std::path::Path;

use std::sync::{Arc, Mutex, OnceLock};

use phitex_tex::{Finder, FontIndex, FontSource, KpseFormat, Options, XeTeX};

/// The font files as XeTeX finds them: kpathsea as `xetex`, and the
/// bytes of a path.
struct Kpse(Mutex<Option<phitex_kpse::Kpse>>);

impl FontSource for Kpse {
    fn read(&self, path: &str) -> Option<Arc<[u8]>> {
        std::fs::read(path).ok().map(Arc::from)
    }

    fn find_file(&self, name: &str, format: KpseFormat) -> Option<String> {
        let fmt = match format {
            KpseFormat::OpenType => phitex_kpse::Format::OpenType,
            KpseFormat::TrueType => phitex_kpse::Format::TrueType,
            KpseFormat::Type1 => phitex_kpse::Format::Type1,
            KpseFormat::MiscFonts => phitex_kpse::Format::MiscFonts,
        };
        let mut k = self.0.lock().ok()?;
        let p = k.as_mut()?.find_file(name.as_bytes(), fmt, false)?;
        String::from_utf8(p).ok()
    }
}

/// The build's XeTeX: TeX Live's fonts through kpathsea, the name index
/// of `PHITEX_FONT_INDEX` (`phitex-otf`'s `otf-index`, fontconfig's list
/// of the fonts the oracle saw), else made here the same way
/// ([`tex_live_index`]), once.
fn xetex() -> XeTeX {
    static X: OnceLock<XeTeX> = OnceLock::new();
    X.get_or_init(|| {
        let path = std::env::var("PATH").unwrap_or_default();
        let dir = std::env::split_paths(&path).find(|d| d.join("tex").is_file());
        let kpse = dir
            .as_ref()
            .map(|d| phitex_kpse::Kpse::new(d, "xetex", "xetex"));
        let index = match std::env::var("PHITEX_FONT_INDEX") {
            Ok(p) => std::fs::read(p)
                .ok()
                .and_then(|b| FontIndex::from_bytes(&b)),
            Err(_) => dir.as_deref().and_then(tex_live_index),
        }
        .map(Arc::new);
        XeTeX {
            fonts: Some(Arc::new(Kpse(Mutex::new(kpse)))),
            font_index: index,
            pdf: None,
            ..XeTeX::default()
        }
    })
    .clone()
}

/// The name index of TeX Live's fonts under the TeX binaries at `bin`
/// (no `PHITEX_FONT_INDEX` given), made as the gate makes it
/// (`scripts/accl/gate-shard.sh`): fontconfig's list with the
/// repository's `scripts/xetex/fonts.conf`, its tree TeX Live's
/// `TEXMFDIST`. None where `kpsewhich` or `fc-list` is not there.
fn tex_live_index(bin: &Path) -> Option<FontIndex> {
    let out = std::process::Command::new(bin.join("kpsewhich"))
        .args(["-var-value", "TEXMFDIST"])
        .output()
        .ok()?;
    let texmfdist = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    if texmfdist.is_empty() {
        return None;
    }
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let conf = tmp.join("xetex-fonts.conf");
    let text = fcindex::tex_live_conf(
        include_str!("../../../../scripts/xetex/fonts.conf"),
        &texmfdist,
        &tmp.join("xetex-fc-cache").display().to_string(),
    );
    std::fs::write(&conf, text).ok()?;
    match fcindex::from_fontconfig(&conf) {
        Ok(i) => Some(i),
        Err(e) => {
            eprintln!("the font index: {e}");
            None
        }
    }
}

/// One document, its XDV against the oracle's at `threads`.
fn gate(dir: &Path, name: &str, src: &str, want: &[u8], threads: usize) -> Result<String, String> {
    let opts = Options {
        epoch: Some(0),
        threads: Some(threads),
        xetex: Some(xetex()),
        ..common::options(
            &format!("./{name}.tex"),
            name,
            &common::dvi_comment(want),
            dir,
        )
    };
    let b = common::build(opts, None, src);
    let (xdv, log) = b.output();
    if let Ok(d) = std::env::var("PHITEX_GATE_OUT") {
        let _ = std::fs::write(format!("{d}/{name}-j{threads}.xdv"), &xdv);
        let _ = std::fs::write(format!("{d}/{name}-j{threads}.log"), log.as_bytes());
    }
    match common::first_difference(&xdv, want) {
        None => Ok(format!("{name} -j{threads}: {} bytes", xdv.len())),
        Some(d) => {
            let diags: Vec<String> = b
                .diagnostics()
                .iter()
                .take(12)
                .map(|d| {
                    format!(
                        "  {}:{} {}",
                        d.file,
                        d.line,
                        d.message.chars().take(300).collect::<String>()
                    )
                })
                .collect();
            let tail: String = log
                .chars()
                .rev()
                .take(1500)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            Err(format!(
                "{name} -j{threads}: FAIL {d}\n{}\n--- log tail ---\n{tail}",
                diags.join("\n")
            ))
        }
    }
}

fn run(cases: &[(&str, String, Vec<u8>, &Path)]) {
    let only = std::env::var("PHITEX_GATE").ok();
    let mut failed = Vec::new();
    for (name, src, want, dir) in cases {
        if only.as_ref().is_some_and(|o| o != name) {
            continue;
        }
        for threads in [1, 8] {
            match gate(dir, name, src, want, threads) {
                Ok(r) => eprintln!("ok {r}"),
                Err(r) => {
                    eprintln!("{r}");
                    failed.push(format!("{name} -j{threads}"));
                }
            }
        }
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
}

fn ini_cases(names: &[&'static str]) -> Vec<(&'static str, String, Vec<u8>, std::path::PathBuf)> {
    let x = common::fixtures().join("xetex");
    names
        .iter()
        .map(|&n| {
            let src = common::read(&x.join(format!("ini/{n}.tex")));
            let want = std::fs::read(x.join(format!("oracle/ini/{n}.xdv"))).expect("the oracle");
            (n, src, want, x.join("ini"))
        })
        .collect()
}

fn run_owned(cases: &[(&'static str, String, Vec<u8>, std::path::PathBuf)]) {
    let c: Vec<(&str, String, Vec<u8>, &Path)> = cases
        .iter()
        .map(|(n, s, w, d)| (*n, s.clone(), w.clone(), d.as_path()))
        .collect();
    run(&c);
}

/// TFM fonts only: the writer's XDV opcodes, two pages.
#[test]
fn ini_tfm() {
    run_owned(&ini_cases(&["tfm"]));
}

/// The Unicode reader, `^^^^`, wide codes, `\Uchar`, `\Ucharcat`.
#[test]
fn ini_chars() {
    run_owned(&ini_cases(&["chars"]));
}

/// Native fonts: words in Latin Modern, interword glue, the merge of
/// words, discretionaries and hyphens, patterns, `\XeTeXglyph`, actual
/// text, glyph metrics, interword space shaping, the font queries.
#[test]
fn ini_native() {
    run_owned(&ini_cases(&["native"]));
}

/// Fonts by name through the index, styles, features, `TECkit`'s
/// tex-text, letterspace, colour, extend, slant, sizes.
#[test]
fn ini_features() {
    run_owned(&ini_cases(&["features"]));
}

/// `\XeTeXinputencoding`: bytes, UTF-8 again, a malformed sequence.
#[test]
fn ini_encoding() {
    run_owned(&ini_cases(&["encoding"]));
}

/// `\XeTeXinterchartoks`.
#[test]
fn ini_interchar() {
    run_owned(&ini_cases(&["interchar"]));
}

/// `\XeTeXinterchartoks` whose tokens begin with a character of the
/// class they go before: read from the inserted list, not the backed-up
/// one, that character has the tokens inserted before it again, without
/// end. XeTeX ends it where its input stack is full (§321): "TeX capacity
/// exceeded, sorry [input stack size=10000]", no page. The inserts made
/// no such check, nor any check of the run's reads: the build went on
/// for good, 100 MB a second (zhlineskip at -j4, its resume on a guess of
/// the tokens before an `=`, every other worker idle).
#[test]
fn interchar_tokens_inserted_without_end_fill_the_input_stack() {
    const SRC: &str = "\\catcode`\\{=1 \\catcode`\\}=2\n\
\\hsize=300pt \\vsize=300pt \\parindent=0pt \\tolerance=10000\n\
\\font\\x=\"[lmroman10-regular]\" at 10pt \\x\n\
\\XeTeXinterchartokenstate=1 \\XeTeXcharclass`\\==1\n\
\\XeTeXinterchartoks 4095 1 {=}\n\
a =b\\par\n\
\\end\n";
    for threads in [1, 4] {
        let dir = common::scratch(&format!("interchar-loop-{threads}"));
        let opts = Options {
            epoch: Some(0),
            threads: Some(threads),
            xetex: Some(xetex()),
            // (past this the build ends stuck: the inserts never ended)
            stuck_after: Some(std::time::Duration::from_secs(60)),
            ..common::options("./icloop.tex", "icloop", "", &dir)
        };
        let t = std::time::Instant::now();
        let b = common::build(opts, None, SRC);
        let took = t.elapsed();
        let (_, log) = b.output();
        assert!(
            log.contains("! TeX capacity exceeded, sorry [input stack size=10000]."),
            "-j{threads}: {log}"
        );
        assert!(b.fatal(), "-j{threads}: the job ended on the error");
        assert!(
            took < std::time::Duration::from_secs(30),
            "-j{threads}: {took:?}"
        );
    }
}

/// Right-to-left and mixed text: the bidi runs of a word.
#[test]
fn ini_bidi() {
    run_owned(&ini_cases(&["bidi"]));
}

/// `\XeTeXlinebreaklocale`: the breaks between words of scripts
/// without spaces.
#[test]
fn ini_linebreak() {
    run_owned(&ini_cases(&["linebreak", "linebreak-cj"]));
}

/// OpenType math: `\Umathchar`, the font's constants, variants and
/// assemblies.
#[test]
fn ini_math() {
    run_owned(&ini_cases(&["math"]));
}

/// `\XeTeXpicfile` and `\XeTeXpdffile`.
#[test]
fn ini_pics() {
    run_owned(&ini_cases(&["pics"]));
}

/// `\pdfsavepos` after native words: `\pdflastxpos` counts their widths.
#[test]
fn ini_savepos() {
    run_owned(&ini_cases(&["savepos"]));
}

/// plain.tex's documents under XeTeX (TFM fonts).
#[test]
fn plain_docs() {
    let fx = common::fixtures();
    let plain = common::plain();
    let x = fx.join("xetex/oracle/plain");
    let mut cases = Vec::new();
    for body in ["story", "pages", "display", "table", "hyphens"] {
        let b = common::read(&fx.join(format!("plain/{body}.tex")));
        for default in [false, true] {
            let name: &'static str = Box::leak(
                if default {
                    format!("{body}-default")
                } else {
                    body.to_owned()
                }
                .into_boxed_str(),
            );
            let src = if default {
                format!("{plain}\\output={{}}\n{b}")
            } else {
                format!("{plain}{b}")
            };
            let want = std::fs::read(x.join(format!("{name}.xdv"))).expect("the oracle");
            cases.push((name, src, want, fx.join("plain")));
        }
    }
    run_owned(&cases);
}

/// kpathsea as `xelatex` (`TEXINPUTS.xelatex`, engine `xetex`).
fn xelatex_kpse() -> &'static Mutex<Option<phitex_kpse::Kpse>> {
    static K: OnceLock<Mutex<Option<phitex_kpse::Kpse>>> = OnceLock::new();
    K.get_or_init(|| {
        let path = std::env::var("PATH").unwrap_or_default();
        let dir = std::env::split_paths(&path).find(|d| d.join("tex").is_file());
        Mutex::new(dir.map(|d| phitex_kpse::Kpse::new(&d, "xelatex", "xetex")))
    })
}

/// Files from the document's directories (printed as `./name`), the
/// rest through kpathsea as `xelatex` finds them.
fn xelatex_finder(dirs: Vec<std::path::PathBuf>) -> Finder {
    Arc::new(move |key: &str| {
        // (the font side's lookup in the format its extension names,
        // TeX's own in the `tex` format, `phitex_tex::FONT_KEY`)
        let (name, font) = match phitex_tex::font_name(key) {
            Some(n) => (n, true),
            None => (key, false),
        };
        for dir in &dirs {
            let p = dir.join(name);
            if p.is_file() {
                return Some((format!("./{name}"), std::fs::read(&p).ok()?));
            }
        }
        let ext = font
            .then(|| Path::new(name).extension())
            .flatten()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let fmt = match ext.as_str() {
            "tfm" => phitex_kpse::Format::Tfm,
            "map" => phitex_kpse::Format::FontMap,
            "pfb" | "pfa" => phitex_kpse::Format::Type1,
            "enc" => phitex_kpse::Format::Enc,
            "ttf" | "ttc" => phitex_kpse::Format::TrueType,
            "otf" => phitex_kpse::Format::OpenType,
            "vf" => phitex_kpse::Format::Vf,
            _ => phitex_kpse::Format::Tex,
        };
        let mut k = xelatex_kpse().lock().ok()?;
        let path = k.as_mut()?.find_file(name.as_bytes(), fmt, false)?;
        let path = String::from_utf8(path).ok()?;
        Some((path.clone(), std::fs::read(&path).ok()?))
    })
}

/// LaTeX documents under `xelatex` (the format from `xelatex.ini`, the
/// first run, no `.aux`): `oracle/fixtures/xetex/docs` and
/// `oracle/fixtures/latex/docs`, against `oracle/docs/NAME.xdv`. Heavy:
/// ignored by default, `PHITEX_GATE=NAME` for one. With `TEXMFHOME` set
/// (a tree holding TeX Live's xecjk, ctex, fandol, zhnumber, cjk,
/// cjkpunct and l3packages, which TeX Live's scheme on accl lacks, and
/// the font index made with its fonts: `scripts/xetex/cjk.sh`) also
/// `oracle/fixtures/xetex/cjk`.
#[test]
#[ignore = "the xelatex format: run with --ignored"]
fn xelatex_docs() {
    let fx = common::fixtures();
    let x = fx.join("xetex");
    let only = std::env::var("PHITEX_GATE").ok();
    let mut failed = Vec::new();
    let mut names: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut dirs = vec![x.join("docs"), fx.join("latex/docs")];
    if std::env::var_os("TEXMFHOME").is_some() {
        dirs.push(x.join("cjk"));
    }
    for d in dirs {
        for e in std::fs::read_dir(&d).expect("the documents").flatten() {
            let f = e.file_name().to_string_lossy().into_owned();
            if let Some(n) = f.strip_suffix(".tex")
                && n != "umath-body"
                && x.join(format!("oracle/docs/{n}.xdv")).is_file()
                && only.as_ref().is_none_or(|o| o.split(',').any(|x| x == n))
            {
                names.push((n.to_owned(), d.clone()));
            }
        }
    }
    names.sort();
    for (name, dir) in &names {
        let want = std::fs::read(x.join(format!("oracle/docs/{name}.xdv"))).expect("the oracle");
        let src = common::read(&dir.join(format!("{name}.tex")));
        for threads in [1, 8] {
            let opts = Options {
                epoch: Some(0),
                threads: Some(threads),
                xetex: Some(xetex()),
                prelude_jobname: "xelatex".to_owned(),
                finder: xelatex_finder(vec![dir.clone()]),
                ..common::options(
                    &format!("./{name}.tex"),
                    name,
                    &common::dvi_comment(&want),
                    dir,
                )
            };
            let b = common::build(opts, Some("\\input xelatex.ini\n"), &src);
            let (xdv, log) = b.output();
            if let Ok(d) = std::env::var("PHITEX_GATE_OUT") {
                let _ = std::fs::write(format!("{d}/{name}-j{threads}.xdv"), &xdv);
                let _ = std::fs::write(format!("{d}/{name}-j{threads}.log"), log.as_bytes());
            }
            match common::first_difference(&xdv, &want) {
                None => eprintln!("ok {name} -j{threads}: {} bytes", xdv.len()),
                Some(d) => {
                    let diags: Vec<String> = b
                        .diagnostics()
                        .iter()
                        .take(12)
                        .map(|d| {
                            format!(
                                "  {}:{} {}",
                                d.file,
                                d.line,
                                d.message.chars().take(300).collect::<String>()
                            )
                        })
                        .collect();
                    let tail: String = log
                        .chars()
                        .rev()
                        .take(1500)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    eprintln!(
                        "{name} -j{threads}: FAIL {d}\n{}\n--- log tail ---\n{tail}",
                        diags.join("\n")
                    );
                    failed.push(format!("{name} -j{threads}"));
                }
            }
        }
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
}

/// Glyph origins of XeLaTeX's documents (`xelatex_docs`' set, with
/// TeX Live's PDF of each, xdvipdfmx's of the oracle's XDV): the XDV
/// writer's tap gives each page as many codes as the PDF's page shows
/// (`pdftext::page_codes`), every glyph has an origin (its source bytes
/// or a call's range synthesized), the same at -j1 and -j8, the XDV the same with them on
/// (docs/note-origins.md). Ignored by default, `PHITEX_GATE=NAME` for
/// one.
#[test]
#[ignore = "the xelatex format: run with --ignored"]
fn xelatex_glyph_origins() {
    let fx = common::fixtures();
    let x = fx.join("xetex");
    let only = std::env::var("PHITEX_GATE").ok();
    let mut failed = Vec::new();
    let mut names: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut dirs = vec![x.join("docs"), fx.join("latex/docs")];
    if std::env::var_os("TEXMFHOME").is_some() {
        dirs.push(x.join("cjk"));
    }
    for d in dirs {
        for e in std::fs::read_dir(&d).expect("the documents").flatten() {
            let f = e.file_name().to_string_lossy().into_owned();
            if let Some(n) = f.strip_suffix(".tex")
                && n != "umath-body"
                && x.join(format!("oracle/docs/{n}.pdf")).is_file()
                && only.as_ref().is_none_or(|o| o.split(',').any(|x| x == n))
            {
                names.push((n.to_owned(), d.clone()));
            }
        }
    }
    names.sort();
    for (name, dir) in &names {
        let want = std::fs::read(x.join(format!("oracle/docs/{name}.xdv"))).expect("the oracle");
        let pdf = Arc::new(
            std::fs::read(x.join(format!("oracle/docs/{name}.pdf"))).expect("the oracle's PDF"),
        );
        let src = common::read(&dir.join(format!("{name}.tex")));
        let build = |threads: usize| {
            let opts = Options {
                epoch: Some(0),
                threads: Some(threads),
                xetex: Some(xetex()),
                origins: true,
                prelude_jobname: "xelatex".to_owned(),
                finder: xelatex_finder(vec![dir.clone()]),
                ..common::options(
                    &format!("./{name}.tex"),
                    name,
                    &common::dvi_comment(&want),
                    dir,
                )
            };
            let b = common::build(opts, Some("\\input xelatex.ini\n"), &src);
            b.set_origins_pdf(pdf.clone());
            b
        };
        let b = build(1);
        if let Some(d) = common::first_difference(&b.output().0, &want) {
            eprintln!("{name}: the XDV with origins on: {d}");
            failed.push(format!("{name} xdv"));
            continue;
        }
        let f = common::origin_failures_in(&b, &pdf, &src, &format!("{name}.tex"), false, false);
        let pages = b.all_page_origins();
        let codes: usize = pages.iter().flatten().map(|p| p.len()).sum();
        if f.is_empty() {
            eprintln!("ok {name}: {} pages, {codes} codes", pages.len());
        } else {
            eprintln!("{name}: origins:\n{}", f.join("\n"));
            failed.push(name.clone());
        }
        let b8 = build(8);
        if b8.all_page_origins() != pages {
            eprintln!("{name}: -j8's origins are not -j1's");
            failed.push(format!("{name} -j8"));
        }
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
}

/// Right-to-left Arabic in a left-to-right paragraph, Arabic repeated
/// (a word in its segment, a paragraph whole), and an undefined control
/// sequence after Arabic on its line, the file's text held as the CLI and
/// the browser's core hold it (a character a byte): the error is at the
/// name's bytes on its line, and each word's glyphs at their own
/// occurrence. The error was at the document's first line (its column
/// counted XeTeX's characters as bytes, a place inside a character), and
/// the segment's words matched the wrong way round, the repeated
/// paragraphs both the first.
#[test]
fn right_to_left_places_and_origins() {
    let dir = common::fixtures().join("xetex/ini");
    let text = "\\catcode`\\{=1 \\catcode`\\}=2 \\TeXXeTstate=1\n\\hsize=300pt \\vsize=600pt \\parindent=0pt \\baselineskip=18pt \\tolerance=10000\n\\parfillskip=0pt plus 1fil\n\\font\\ar=\"[Amiri-Regular.ttf]:script=arab\" at 12pt\n\\font\\la=\"[lmroman10-regular]\" at 10pt\n\\la word \\beginR\\ar كلمة أخرى كلمة\\endR\\ word.\\par\n\\beginR\\ar يكتب الحاسوب الصفحة\\endR\\par\n\\beginR\\ar يكتب الحاسوب الصفحة\\endR\\par\n\\beginR\\ar يكتب \\undefinedcs الحاسوب\\endR\\par\n\\end\n";
    let opts = Options {
        epoch: Some(0),
        threads: Some(1),
        xetex: Some(xetex()),
        origins: true,
        ..common::options("./rtl.tex", "rtl", "", &dir)
    };
    let b = common::build(opts, None, &common::held(text));
    let src = text.as_bytes();
    let ds = b.diagnostics();
    let d = ds
        .iter()
        .find(|d| d.message == "Undefined control sequence")
        .unwrap_or_else(|| panic!("the error: {ds:#?}"));
    let at = text.find("\\undefinedcs").expect("the name");
    assert_eq!(
        (d.line, d.range),
        (9, (at, at + "\\undefinedcs".len())),
        "{d:#?}"
    );
    assert!(
        d.context.starts_with("l.9 \\beginR\\ar يكتب \\undefinedcs"),
        "{}",
        d.context
    );
    let w = |t: &str, k: usize| {
        (
            text.match_indices(t).nth(k).expect("the word").0,
            t.to_owned(),
        )
    };
    assert_eq!(
        common::page_words(&b, 0, src, "rtl.tex"),
        [
            w("word", 0),
            w("كلمة", 1),
            w("أخرى", 0),
            w("كلمة", 0),
            w("word.", 0),
            w("الصفحة", 0),
            w("الحاسوب", 0),
            w("يكتب", 0),
            w("الصفحة", 1),
            w("الحاسوب", 1),
            w("يكتب", 1),
            w("الحاسوب", 2),
            w("يكتب", 2),
        ]
    );
}

/// The native runner of `\write18`'s commands, as the CLI has it.
/// (the tests use part of it: what only the CLI calls is not dead code)
#[allow(dead_code)]
#[path = "../../../cli/src/shell.rs"]
mod process_hook;

/// With `PHITEX_SHELL_ESCAPE=1`, TeX Live's commands (minted's
/// `latexminted`) run as processes for a document in `dir`, as the CLI
/// runs them; else none.
fn shell_hook(dir: &Path) -> Option<Arc<dyn phitex_tex::ShellHook>> {
    if std::env::var("PHITEX_SHELL_ESCAPE").ok().as_deref() != Some("1") {
        return None;
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let bin = std::env::split_paths(&path).find(|d| d.join("kpsewhich").is_file())?;
    let k = phitex_kpse::Kpse::new(&bin, "xelatex", "xetex");
    Some(Arc::new(process_hook::ProcessHook::new(dir, k.exported())))
}

/// A document of the client's under `xelatex` (the first run): the
/// directory `PHITEX_DOC_DIR` (its main file `PHITEX_DOC`, default
/// `main`), against `oracle/NAME.xdv` in it. Ignored by default.
#[test]
#[ignore = "a document of the client's: PHITEX_DOC_DIR"]
fn xelatex_document() {
    let Ok(dir) = std::env::var("PHITEX_DOC_DIR") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let name = std::env::var("PHITEX_DOC").unwrap_or_else(|_| "main".to_owned());
    let want = std::fs::read(dir.join(format!("oracle/{name}.xdv"))).unwrap_or_default();
    let src = common::read(&dir.join(format!("{name}.tex")));
    for threads in [1, 8] {
        let t0 = std::time::Instant::now();
        let opts = Options {
            epoch: Some(0),
            threads: Some(threads),
            xetex: Some(xetex()),
            prelude_jobname: "xelatex".to_owned(),
            finder: xelatex_finder(vec![dir.clone()]),
            shell_hook: shell_hook(&dir),
            ..common::options(
                &format!("./{name}.tex"),
                &name,
                &common::dvi_comment(&want),
                &dir,
            )
        };
        let b = common::build(opts, Some("\\input xelatex.ini\n"), &src);
        let (xdv, log) = b.output();
        if let Ok(d) = std::env::var("PHITEX_GATE_OUT") {
            let _ = std::fs::write(format!("{d}/{name}-j{threads}.xdv"), &xdv);
            let _ = std::fs::write(format!("{d}/{name}-j{threads}.log"), log.as_bytes());
        }
        let diags: Vec<String> = b
            .diagnostics()
            .iter()
            .take(20)
            .map(|d| {
                format!(
                    "  {}:{} {}",
                    d.file,
                    d.line,
                    d.message.chars().take(300).collect::<String>()
                )
            })
            .collect();
        match common::first_difference(&xdv, &want) {
            None => eprintln!(
                "ok {name} -j{threads}: {} bytes, {:?}",
                xdv.len(),
                t0.elapsed()
            ),
            Some(d) => eprintln!(
                "{name} -j{threads}: FAIL {d} ({:?})\n{}",
                t0.elapsed(),
                diags.join("\n")
            ),
        }
        if b.stats.shell_passes > 0 {
            eprintln!(
                "{name} -j{threads}: {} evaluations again for the commands' files, {} of them",
                b.stats.shell_passes,
                b.shell_files().len()
            );
        }
    }
}

/// XeTeX's font files as a host gives them before and after its fonts
/// have come (a browser's core fetching a pack): none while `open` is
/// false, else TeX Live's through kpathsea.
struct Gated {
    open: bool,
    kpse: Kpse,
}

impl FontSource for Gated {
    fn read(&self, path: &str) -> Option<Arc<[u8]>> {
        self.open.then(|| self.kpse.read(path)).flatten()
    }

    fn find_file(&self, name: &str, format: KpseFormat) -> Option<String> {
        self.open
            .then(|| self.kpse.find_file(name, format))
            .flatten()
    }
}

/// A build's native fonts are its own XeTeX's (`NativeFonts`): a build
/// whose font files and index give no Latin Modern (a host before its
/// fonts came), dropped, then a build with new files and an index that
/// give it, made right after (so allocated where the first one's were,
/// as a long-running core allocates them: the first `xelatex` session
/// after a `pdflatex` one in the browser never shipped a page). The
/// second build finds both fonts, by file and by name, and its XDV is the
/// one a build with those files gives first.
#[test]
fn a_dropped_builds_fonts_are_not_a_later_ones() {
    let text = "\\catcode`\\{=1 \\catcode`\\}=2 \\font\\x=\"[lmroman10-regular.otf]\" at 10pt \\font\\y=\"Latin Modern Roman\" at 12pt \\setbox0\\hbox{\\x Hi \\y there}\\shipout\\box0 \\end\n";
    let kpse = || {
        let path = std::env::var("PATH").unwrap_or_default();
        let dir = std::env::split_paths(&path).find(|d| d.join("tex").is_file());
        Kpse(Mutex::new(
            dir.map(|d| phitex_kpse::Kpse::new(&d, "xetex", "xetex")),
        ))
    };
    let face = kpse()
        .find_file("lmroman10-regular.otf", KpseFormat::OpenType)
        .expect("TeX Live's Latin Modern Roman");
    let data: Arc<[u8]> = Arc::from(std::fs::read(&face).expect("its bytes"));
    let index = || {
        let mut e = phitex_otf::index::FaceEntry::read(&face, data.clone(), 0);
        e.fc_names = Some(phitex_otf::xetex::fontmgr::fc_names(&e));
        FontIndex { entries: vec![e] }
    };
    let xe = |open: bool| XeTeX {
        fonts: Some(Arc::new(Gated { open, kpse: kpse() })),
        font_index: Some(Arc::new(if open { index() } else { FontIndex::default() })),
        ..XeTeX::default()
    };
    let dir = common::fixtures().join("xetex");
    let build = |xe: &XeTeX| {
        let opts = Options {
            epoch: Some(0),
            threads: Some(1),
            xetex: Some(xe.clone()),
            ..common::options("./fonts.tex", "fonts", "", &dir)
        };
        common::build(opts, None, text)
    };
    let first = xe(true);
    let want = build(&first).output().0;
    drop(first);
    for round in 0..3 {
        let none = xe(false);
        let at = Arc::as_ptr(none.fonts.as_ref().expect("files")).cast::<u8>() as usize;
        let b = build(&none);
        let (_, log) = b.output();
        assert!(
            log.contains("not loadable"),
            "round {round}: without the files the fonts are not found:\n{log}"
        );
        drop(b);
        drop(none);
        let fonts = xe(true);
        let again = Arc::as_ptr(fonts.fonts.as_ref().expect("files")).cast::<u8>() as usize;
        let (xdv, log) = build(&fonts).output();
        eprintln!(
            "round {round}: the second build's files {} the first's address",
            if at == again { "at" } else { "not at" }
        );
        assert!(
            common::first_difference(&xdv, &want).is_none(),
            "round {round}: the build with the files gives the XDV a first build with them gives:\n{log}"
        );
    }
}
