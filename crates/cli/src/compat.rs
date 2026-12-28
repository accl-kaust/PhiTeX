//! phitex under an engine's name (`tex`, `etex`, `pdftex`, `latex`,
//! `pdflatex`, as links to it), or `phitex --compat=NAME …`: web2c's
//! command line and TeX's terminal output, one run as TeX makes one, for
//! latexmk, editors and scripts. The run is a flow build like any other
//! (`session.rs`), without the fixpoint.

use std::path::{Path, PathBuf};

use crate::session::{self, Job, Session};
use crate::tex::{self, Output};

/// The names that are the modern command line, not an engine's.
const MODERN: &[&str] = &["phitex", "phitex"];

/// What an invocation is.
#[derive(Debug, PartialEq, Eq)]
pub enum Selection {
    /// An engine's command line: the program name and the arguments.
    Compat { progname: String, args: Vec<String> },
    /// The modern command line.
    Modern(Vec<String>),
}

/// How phitex was invoked: `argv0`, the arguments after it, and
/// `PHITEX_COMPAT`.
#[must_use]
pub fn select(argv0: &str, mut args: Vec<String>, env: Option<&str>) -> Selection {
    let stem = Path::new(argv0)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("phitex");
    if !MODERN.contains(&stem) {
        return Selection::Compat {
            progname: stem.to_owned(),
            args,
        };
    }
    if let Some(first) = args.first() {
        let opt = first.strip_prefix("--").or_else(|| first.strip_prefix('-'));
        if let Some(name) = opt.and_then(|o| o.strip_prefix("compat=")) {
            let progname = name.to_owned();
            args.remove(0);
            return Selection::Compat { progname, args };
        }
        if matches!(opt, Some("compat")) && args.len() > 1 {
            let progname = args[1].clone();
            args.drain(..2);
            return Selection::Compat { progname, args };
        }
    }
    match env.filter(|e| !e.is_empty()) {
        Some(name) => Selection::Compat {
            progname: name.to_owned(),
            args,
        },
        None => Selection::Modern(args),
    }
}

/// The options that take a value, which web2c also accepts as the next
/// argument.
const VALUE_OPTIONS: &[&str] = &[
    "default-translate-file",
    "fmt",
    "interaction",
    "jobname",
    "output-comment",
    "output-directory",
    "output-format",
    "progname",
    "synctex",
    "translate-file",
    "threads",
];

/// The interaction mode a name stands for.
pub fn interaction(name: &str) -> Option<i32> {
    Some(match name {
        "batchmode" => 0,
        "nonstopmode" => 1,
        "scrollmode" => 2,
        "errorstopmode" => 3,
        _ => return None,
    })
}

/// The usage line on standard error, exit status 1 (web2c's for a bad
/// option).
fn usage(progname: &str) -> ! {
    eprintln!(
        "usage: {progname} [-ini] [-etex] [-interaction=MODE] [-jobname=NAME] [-output-directory=DIR] \
         [-output-format=dvi|pdf] [-fmt=NAME] [-recorder] [-synctex=N] [-threads=N] [-shell-escape] [&FORMAT] FILE"
    );
    std::process::exit(crate::EXIT_FAILED);
}

/// Run as the engine `progname` with `args`; never returns.
#[allow(clippy::too_many_lines, reason = "one option an arm")]
pub fn main(progname: &str, args: &[String]) -> ! {
    let mut ini = progname == "initex";
    let mut shell_escape = false;
    let mut batch = false;
    let mut etex = false;
    let mut jobname = None;
    let mut out_dir = std::env::var("TEXMF_OUTPUT_DIRECTORY")
        .ok()
        .filter(|d| !d.is_empty());
    let mut output = None;
    let mut fmt = None;
    let mut recorder = false;
    let mut synctex = false;
    let mut threads = None;
    let mut rest: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if !rest.is_empty() {
            rest.push(a.clone());
            continue;
        }
        let Some(opt) = a.strip_prefix("--").or_else(|| a.strip_prefix('-')) else {
            rest.push(a.clone());
            continue;
        };
        let (name, value) = match opt.split_once('=') {
            Some((n, v)) => (n, Some(v.to_owned())),
            None if VALUE_OPTIONS.contains(&opt) => (
                opt,
                Some(it.next().cloned().unwrap_or_else(|| usage(progname))),
            ),
            None => (opt, None),
        };
        let v = || value.clone().unwrap_or_default();
        match name {
            "version" => {
                let (first, rest) = crate::modern::version_text()
                    .split_once('\n')
                    .unwrap_or_default();
                println!("phitex {first} as {progname}\n{rest}");
                std::process::exit(0);
            }
            "help" => {
                println!(
                    "usage: {progname} [-ini] [-etex] [-interaction=MODE] [-jobname=NAME] \
                     [-output-directory=DIR] [-output-format=dvi|pdf] [-fmt=NAME] [-recorder] \
                     [-synctex=N] [-threads=N] [-shell-escape] [&FORMAT] FILE\n\
                     phitex as {progname}: one run, as TeX Live's; `phitex build` runs to the fixpoint as latexmk does"
                );
                std::process::exit(0);
            }
            "ini" => ini = true,
            "etex" => etex = true,
            "interaction" => {
                // (every job runs to its end; batch mode prints nothing
                // past the head on the terminal)
                batch = interaction(&v()).unwrap_or_else(|| usage(progname)) == 0;
            }
            "jobname" => jobname = Some(v()),
            "output-directory" => out_dir = Some(v()),
            "output-format" => {
                output = Some(match v().as_str() {
                    "dvi" => Output::Dvi,
                    "pdf" => Output::Pdf,
                    _ => usage(progname),
                });
            }
            // (xetex's: the XDV file, not made a PDF)
            "no-pdf" => output = Some(Output::XdvFile),
            "fmt" | "progname" => fmt = Some(v()),
            "recorder" => recorder = true,
            "synctex" => synctex = v().trim() != "0",
            "threads" | "j" => threads = v().parse().ok(),
            // (accepted, and as TeX Live's defaults are: no effect here)
            "file-line-error"
            | "no-file-line-error"
            | "halt-on-error"
            | "8bit"
            | "translate-file"
            | "default-translate-file"
            | "parse-first-line"
            | "no-parse-first-line"
            | "output-comment"
            | "shell-restricted"
            | "src-specials"
            | "cnf-line" => {}
            "shell-escape" => shell_escape = true,
            "no-shell-escape" => shell_escape = false,
            "draftmode" | "mktex" | "no-mktex" | "kpathsea-debug" | "ipc" | "ipc-start" | "enc"
            | "mltex" => {
                eprintln!("{progname}: -{name} is not supported by phitex");
                std::process::exit(crate::EXIT_FAILED);
            }
            _ => usage(progname),
        }
    }
    // (`&name` on the first line names the format)
    if let Some(f) = rest.first().and_then(|a| a.strip_prefix('&')) {
        fmt = Some(f.to_owned());
        rest.remove(0);
    }
    let Some(first) = rest.first().cloned() else {
        eprintln!("{progname}: phitex needs a file name on the command line (no terminal input)");
        std::process::exit(crate::EXIT_FAILED);
    };
    if first.starts_with('\\') || rest.len() > 1 {
        eprintln!(
            "{progname}: a first line of TeX commands (`{}`) is not supported: name the main file",
            rest.join(" ")
        );
        std::process::exit(crate::EXIT_FAILED);
    }
    // (`*name`: e-TeX's extended mode, as fmtutil gives it)
    let (file, star) = match first.strip_prefix('*') {
        Some(f) => (f.to_owned(), true),
        None => (first, false),
    };
    let name = fmt.as_deref().unwrap_or(progname);
    let engine = tex::engine(name)
        .and_then(|e| match output {
            Some(o) if !ini => e.with_output(o),
            _ => Ok(e),
        })
        .unwrap_or_else(|e| {
            eprintln!("{progname}: {e}");
            std::process::exit(crate::EXIT_FAILED);
        });
    let path = find_main(&file).unwrap_or_else(|| {
        eprintln!("! I can't find file `{file}'.");
        std::process::exit(1);
    });
    let jobname = jobname.unwrap_or_else(|| job_of(&file));
    let (pdf_date, pdf_zone) = session::pdf_date(&engine);
    let job = Job {
        engine,
        ini,
        etex: etex || star,
        file: file.clone(),
        path,
        jobname,
        out_dir: out_dir.map_or_else(|| PathBuf::from("."), PathBuf::from),
        // (TeX's own default; with no terminal input an error stops the
        // job, as TeX's does when its standard input is at its end)
        threads,
        spec: None,
        wait_long: true,
        node_records: false,
        synctex,
        recorder,
        shell_escape,
        pdf_date,
        pdf_zone,
        file_zone: session::file_zone(),
        // (one run, as the program's)
        fixpoint: false,
        cache_limit: None,
        edit_diagnostics: true,
        // (TeX's command line: no .latexmkrc, as pdflatex reads none)
        inputs: Vec::new(),
        origins: false,
    };
    for n in session::waiting_notes(&job) {
        eprintln!("{progname}: {n}");
    }
    let status = std::sync::Arc::new(session::Status::default());
    let mut s = Session::new(job, crate::tex::Files::TexLive, status, &mut |n: &str| {
        eprintln!("{progname}: {n}");
    })
    .unwrap_or_else(|e| {
        eprintln!("{progname}: {e}");
        std::process::exit(1);
    });
    crate::ui::capture_panics(false);
    let r = crate::ui::catch(|| s.build()).unwrap_or_else(|m| {
        eprintln!(
            "{progname}: phitex failed: {}",
            m.lines().next().unwrap_or("")
        );
        std::process::exit(crate::EXIT_FAILED);
    });
    let head = terminal_head(name, ini, etex || star, shell_escape);
    if batch {
        print!("{head}");
    } else {
        print!("{}", s.terminal(&r, &head));
    }
    // (the engine's own failures and warnings, which TeX's transcript
    // does not have: on standard error, said as sentences)
    for e in r
        .out
        .errors
        .iter()
        .filter(|e| !phitex_live::session::transcript_error(e))
    {
        eprintln!("{progname}: {e}");
    }
    for w in &r.warnings {
        eprintln!("{progname}: warning: {w}");
    }
    if let Err(e) = s.write(&r, true) {
        eprintln!("{progname}: {e}");
        std::process::exit(1);
    }
    s.flush_records();
    // web2c's `do_final_end`: exit status 1 for errors or worse.
    // (a `\\show` is an error with no line of its own, §1293)
    std::process::exit(i32::from(!r.out.errors.is_empty() || r.out.history_error));
}

/// What TeX Live's engine `format` (`pdflatex`, `tex`, ...) prints on
/// the terminal before the log opens: the banner and the format (`(INITEX)`
/// with `-ini`), whether `\write18` runs (restricted, TeX Live's default),
/// and e-TeX's `entering extended mode`.
fn terminal_head(format: &str, ini: bool, etex: bool, shell_escape: bool) -> String {
    let knuth = format == "tex";
    let banner = if knuth {
        "This is TeX, Version 3.141592653 (TeX Live 2026/Arch Linux)".to_owned()
    } else {
        phitex_tex::terminal_banner().to_owned()
    };
    let fmt = if ini {
        " (INITEX)".to_owned()
    } else {
        format!(" (preloaded format={format})")
    };
    let shell = if shell_escape {
        " \\write18 enabled.\n"
    } else {
        " restricted \\write18 enabled.\n"
    };
    let extended = if (ini && etex) || (!ini && !knuth) {
        "entering extended mode\n"
    } else {
        ""
    };
    format!("{banner}{fmt}\n{shell}{extended}")
}

/// The main file TeX finds for `name`: `name.tex`, else `name` (here, as
/// TeX's first `\input`).
pub fn find_main(name: &str) -> Option<PathBuf> {
    let with = format!("{name}.tex");
    let mut tries = Vec::new();
    if Path::new(name).extension().is_none_or(|e| e != "tex") {
        tries.push(with);
    }
    tries.push(name.to_owned());
    tries.into_iter().map(PathBuf::from).find(|p| p.is_file())
}

/// The job's name: the main file's, as found ([`find_main`]: `a.b`
/// is `a.b.tex` when that exists), without its directory and extension.
pub fn job_of(file: &str) -> String {
    let found = find_main(file).map(|p| p.to_string_lossy().into_owned());
    let name = found.as_deref().unwrap_or(file);
    // (as TeX scans a file name, §516-§517 with web2c's change: the area
    // ends at the last `/` (`IS_DIR_SEP`: on Windows `\\` too), the
    // extension starts at the last `.` after it, whatever follows; §537:
    // the job is the name without either)
    let base = name
        .rsplit(|c| c == '/' || cfg!(windows) && c == '\\')
        .next()
        .unwrap_or(name);
    base.rfind('.').map_or(base, |k| &base[..k]).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|&s| s.to_owned()).collect()
    }

    #[test]
    fn job_names_drop_any_extension() {
        assert_eq!(job_of("a.tex"), "a");
        assert_eq!(job_of("dir/x.ltx"), "x");
        assert_eq!(job_of("d.v/a.b.dtx"), "a.b");
        assert_eq!(job_of("plain"), "plain");
        assert_eq!(job_of("d.v/plain"), "plain");
        // (a name found with `.tex` appended keeps its own dots)
        let dir = std::env::temp_dir().join(format!("phitex-job-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.b.tex");
        std::fs::write(&f, "").unwrap();
        let given = dir.join("a.b").to_string_lossy().into_owned();
        assert_eq!(job_of(&given), "a.b");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn selection() {
        assert_eq!(
            select("/x/bin/pdflatex", v(&["a.tex"]), None),
            Selection::Compat {
                progname: "pdflatex".into(),
                args: v(&["a.tex"])
            }
        );
        assert_eq!(
            select("target/release/phitex", v(&["build", "x.tex"]), None),
            Selection::Modern(v(&["build", "x.tex"]))
        );
        assert_eq!(
            select("phitex", v(&["--compat=tex", "-ini", "x"]), None),
            Selection::Compat {
                progname: "tex".into(),
                args: v(&["-ini", "x"])
            }
        );
        assert_eq!(
            select("phitex", v(&["x"]), Some("latex")),
            Selection::Compat {
                progname: "latex".into(),
                args: v(&["x"])
            }
        );
        assert_eq!(job_of("dir/paper.tex"), "paper");
    }
}
