//! `\write18` through the host's hook (`phitex_tex::ShellHook`,
//! docs/note-shell-hook.md), with a fake hook in the process: the files a
//! command is handed, what it made read after it in TeX's order, its
//! calls memoised by the files it read, the files commands made kept
//! across evaluations as pdflatex's directory across runs, the
//! evaluation going on while a command runs, and a command refused
//! without a hook.

use crate::common;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use phitex_tex::{Options, ShellHook, ShellRan};

/// The jobs of the evaluation `sleep` waits to see finished before it
/// returns.
const SLEEP_JOBS: u64 = 300;
/// How long `sleep` waits for them: a build held by the command finishes
/// none, and this ends the wait so the test can say so (no measure: an
/// unloaded build finishes them in under 2 s).
const SLEEP_HELD: std::time::Duration = std::time::Duration::from_secs(60);

/// The fake commands (`fakecmd WHAT ARGS`, quoted as restricted mode
/// quotes them):
/// - `up IN OUT`: `OUT` is `\gdef\made{TEXT}` with `IN`'s text in capitals;
///   reads `IN`;
/// - `hl IN OUT`: as minted's `highlight`: `OUT` (a cache file) from
///   `IN`'s text in brackets, `IN` removed; reads `IN`;
/// - `sleep`: until the evaluation has finished [`SLEEP_JOBS`] jobs (at
///   most [`SLEEP_HELD`]), noting how many it had when it returned;
/// - `gone`: not run, the host says why (status 127, nothing written);
///   any other: status 127, no why (a command that ran and failed).
#[derive(Default)]
struct Fake {
    /// Each call: the command and the texts of the files it read.
    calls: Mutex<Vec<String>>,
    progress: Mutex<Option<Arc<phitex_tex::Progress>>>,
    /// The jobs the evaluation had finished as each `sleep` returned.
    done_at: Mutex<Vec<u64>>,
    /// `gate` waits until a run has handed an `up` command to a child
    /// (`ShellHook::handed`); `None`: it returns at once.
    gate: Option<Gate>,
}

/// The commands handed to children so far, and the gate's wake.
#[derive(Default)]
struct Gate {
    handed: Mutex<Vec<String>>,
    cv: std::sync::Condvar,
}

impl Fake {
    /// The calls made on their files (a run on files not written yet, a
    /// speculative one thrown away, is not counted).
    fn distinct(&self) -> BTreeSet<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| !c.ends_with("<- None"))
            .cloned()
            .collect()
    }
}

fn file<'a>(files: &'a [(String, Arc<[u8]>)], name: &str) -> Option<&'a [u8]> {
    files.iter().find(|(n, _)| n == name).map(|(_, b)| &b[..])
}

impl ShellHook for Fake {
    fn run(&self, command: &str, files: &[(String, Arc<[u8]>)]) -> ShellRan {
        let w: Vec<String> = command
            .split_whitespace()
            .map(|a| a.trim_matches('\'').to_owned())
            .collect();
        let arg = |i: usize| w.get(i).cloned().unwrap_or_default();
        let input = file(files, &arg(2)).map(|b| String::from_utf8_lossy(b).trim_end().to_owned());
        self.calls
            .lock()
            .unwrap()
            .push(format!("{command} <- {input:?}"));
        match arg(1).as_str() {
            "up" => {
                let Some(t) = input else {
                    return ShellRan {
                        status: 1 << 8,
                        ..ShellRan::default()
                    };
                };
                ShellRan {
                    status: 0,
                    wrote: vec![(
                        arg(3),
                        format!("\\gdef\\made{{{}}}\n", t.to_uppercase()).into_bytes(),
                    )],
                    removed: Vec::new(),
                    read: Some(vec![arg(2)]),
                    ..ShellRan::default()
                }
            }
            "hl" => {
                let Some(t) = input else {
                    return ShellRan {
                        status: 1 << 8,
                        ..ShellRan::default()
                    };
                };
                ShellRan {
                    status: 0,
                    wrote: vec![(arg(3), format!("\\gdef\\made{{[{t}]}}\n").into_bytes())],
                    removed: vec![arg(2)],
                    read: Some(vec![arg(2)]),
                    ..ShellRan::default()
                }
            }
            "echo" => ShellRan {
                read: Some(Vec::new()),
                stdout: format!("{}\n", w[2..].join(" ")).into_bytes(),
                ..ShellRan::default()
            },
            "sleep" => {
                let p = self.progress.lock().unwrap().clone();
                let done = || p.as_ref().map_or(0, |p| p.done());
                let held = std::time::Instant::now() + SLEEP_HELD;
                while done() < SLEEP_JOBS && std::time::Instant::now() < held {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                if done() < SLEEP_JOBS {
                    eprintln!("sleep: held, {} jobs finished after {SLEEP_HELD:?}", done());
                }
                self.done_at.lock().unwrap().push(done());
                ShellRan {
                    read: Some(Vec::new()),
                    ..ShellRan::default()
                }
            }
            // (held until a run after it has handed its command to a
            // child: so that run met it with the text before it not
            // settled. Status 99 where none came in a minute)
            "gate" => {
                let status = self.gate.as_ref().map_or(0, |g| {
                    let h = g.handed.lock().unwrap();
                    let (h, t) =
                        g.cv.wait_timeout_while(h, std::time::Duration::from_secs(60), |h| {
                            !h.iter().any(|c| c.contains("'up'"))
                        })
                        .unwrap();
                    drop(h);
                    if t.timed_out() { 99 << 8 } else { 0 }
                });
                ShellRan {
                    status,
                    read: Some(Vec::new()),
                    ..ShellRan::default()
                }
            }
            // (the host could not run it, and says why: a runner not loaded)
            "gone" => ShellRan {
                status: 127 << 8,
                why: "the runner is not loaded".to_owned(),
                ..ShellRan::default()
            },
            _ => ShellRan {
                status: 127 << 8,
                ..ShellRan::default()
            },
        }
    }

    fn handed(&self, command: &str) {
        if let Some(g) = &self.gate {
            g.handed.lock().unwrap().push(command.to_owned());
            g.cv.notify_all();
        }
    }
}

fn options(name: &str, hook: Option<Arc<Fake>>, threads: usize) -> Options {
    let dir = common::fixtures().join("plain");
    let mut cmds = phitex_tex::texlive_commands();
    cmds.push("fakecmd".to_owned());
    Options {
        threads: Some(threads),
        shell_commands: cmds,
        shell_hook: hook.map(|h| h as Arc<dyn ShellHook>),
        ..common::options(&format!("./{name}.tex"), name, "", &dir)
    }
}

/// `\made` written to the log, as `GOT:<made>`.
const SHOW: &str = "\\immediate\\write16{GOT:\\made}";

/// A job writes a file, closes it, runs a command over it and reads what
/// the command wrote, all in one run.
fn up_doc(a: &str, b: &str) -> String {
    format!(
        r"\def\made{{none}}
\immediate\openout3=ina.txt \immediate\write3{{{a}}}\immediate\closeout3
\immediate\openout4=inb.txt \immediate\write4{{{b}}}\immediate\closeout4
Before the commands.
\immediate\write18{{fakecmd up ina.txt outa.tex}}
\openin1=outa.tex \ifeof1 \else\closein1 \input outa.tex \fi
{SHOW}
\par Between them.
\immediate\write18{{fakecmd up inb.txt outb.tex}}
\openin1=outb.tex \ifeof1 \else\closein1 \input outb.tex \fi
{SHOW}
\bye
"
    )
}

fn hits(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| l.strip_prefix("HIT:").map(str::to_owned))
        .collect()
}

fn got(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| l.strip_prefix("GOT:").map(str::to_owned))
        .collect()
}

/// A piped input (`\input|cmd`, `\openin`'s, web2c's `open_in_or_pipe`)
/// reads the command's output as the file's text, the command allowed in
/// restricted mode as a `\write18`'s is (hardwrap.sty's
/// `\@@input"|kpsewhich -var-value=max_print_line"`); one not allowed
/// leaves the stream closed. At -j1 and -j8.
#[test]
fn a_piped_input_reads_the_commands_output() {
    let doc = r#"\count1=\input|"fakecmd echo 79"\relax
\openin2=|"fakecmd echo 42" \read2 to\x \closein2
\openin3=|"rm -rf nothing" \ifeof3 \def\y{closed}\else\def\y{open}\fi
\immediate\write16{GOT:\the\count1,\x,\y}
\bye
"#;
    for threads in [1, 8] {
        let fake = Arc::new(Fake::default());
        let b = common::build(
            options("pipe", Some(fake.clone()), threads),
            Some(&common::plain()),
            doc,
        );
        let (_, log) = b.output();
        assert_eq!(got(&log), ["79,42 ,closed"], "-j{threads}: {log}");
    }
}

/// What a command made is read right after it in TeX's order; a call is
/// made again only when a file it read changed: an edit of one input
/// calls the one command that read it (the other command, the same
/// words over other files, is answered from the memo), and an edit of
/// the text around calls nothing. The edited build equals a cold build
/// of its text. At -j1 and -j8.
#[test]
fn a_command_reads_what_the_job_wrote_and_its_output_is_read_after_it() {
    for threads in [1, 8] {
        let fake = Arc::new(Fake::default());
        let mut b = common::build(
            options("up", Some(fake.clone()), threads),
            Some(&common::plain()),
            &up_doc("alpha", "beta"),
        );
        let (_, log) = b.output();
        assert_eq!(got(&log), ["ALPHA", "BETA"], "-j{threads}: {log}");
        let n0 = fake.distinct().len();
        assert_eq!(n0, 2, "-j{threads}: {:?}", fake.distinct());
        // (each command called once, on the file the job wrote: none on a
        // view TeX's order never had, a file opened and not written yet)
        assert_eq!(
            fake.calls.lock().unwrap().len(),
            2,
            "-j{threads}: {:?}",
            fake.calls.lock().unwrap()
        );
        // (an input edited: one call more)
        b.edit(&up_doc("gamma", "beta"));
        let (dvi, log) = b.output();
        assert_eq!(got(&log), ["GAMMA", "BETA"], "-j{threads}: {log}");
        assert_eq!(
            fake.distinct().len(),
            n0 + 1,
            "-j{threads}: {:?}",
            fake.distinct()
        );
        assert_eq!(
            fake.calls.lock().unwrap().len(),
            3,
            "-j{threads}: {:?}",
            fake.calls.lock().unwrap()
        );
        let cold = common::build(
            options("up", Some(Arc::new(Fake::default())), threads),
            Some(&common::plain()),
            &up_doc("gamma", "beta"),
        );
        assert_eq!(
            common::first_difference(&dvi, &cold.output().0),
            None,
            "-j{threads}"
        );
        // (the text around edited: no call)
        let n1 = fake.distinct().len();
        b.edit(&up_doc("gamma", "beta").replace("Between them.", "Between the two."));
        assert_eq!(got(&b.output().1), ["GAMMA", "BETA"]);
        assert_eq!(
            fake.distinct().len(),
            n1,
            "-j{threads}: {:?}",
            fake.distinct()
        );
    }
}

/// A command whose output the job reads only where it is missing, as
/// minted reads its cache: the first evaluation runs the commands (the
/// cache is empty), they remove their input, and the build evaluates
/// again from the files they made, as pdflatex's second run reads the
/// directory its first left (`Stats::shell_passes` 1); that evaluation
/// runs none. One listing edited: one call. At -j1 and -j8.
fn cache_doc(keys: &[(&str, &str)]) -> String {
    let mut s = String::from(
        r"\def\made{none}
\def\listing#1#2{\openin1=cache/#1.tex
  \ifeof1
    \immediate\openout3=data.tmp \immediate\write3{#2}\immediate\closeout3
    \immediate\write18{fakecmd hl data.tmp cache/#1.tex}%
  \else \closein1 \immediate\write16{HIT:#1}\fi
  \openin1=cache/#1.tex \ifeof1 \gdef\made{MISSING}\else\closein1 \input cache/#1.tex \fi
  \immediate\write16{GOT:\made}\par}
",
    );
    for (k, t) in keys {
        let _ = write!(s, "Text before {k}.\n\\listing{{{k}}}{{{t}}}\n\n");
    }
    s.push_str("\\bye\n");
    s
}

#[test]
fn files_commands_make_stay_for_the_next_evaluation() {
    let keys = [("k1", "one"), ("k2", "two"), ("k3", "three")];
    // (with the files the job writes read back at their fixpoint, as
    // latexmk runs it, and without)
    for (threads, fixpoint) in [(1, false), (8, false), (1, true), (8, true)] {
        let opts = |h: Arc<Fake>| Options {
            fixpoint,
            ..options("cache", Some(h), threads)
        };
        let fake = Arc::new(Fake::default());
        let mut b = common::build(
            opts(fake.clone()),
            Some(&common::plain()),
            &cache_doc(&keys),
        );
        let (_, log) = b.output();
        assert_eq!(
            got(&log),
            ["[one]", "[two]", "[three]"],
            "-j{threads}: {log}"
        );
        // (at a fixpoint the last evaluation read the files the first
        // made, as pdflatex's second run; one run from nothing reads none
        // before its command, as TeX's first run)
        let want: &[&str] = if fixpoint { &["k1", "k2", "k3"] } else { &[] };
        assert_eq!(hits(&log), want, "-j{threads} fixpoint {fixpoint}: {log}");
        assert_eq!(
            b.stats.shell_passes,
            u64::from(fixpoint),
            "-j{threads} fixpoint {fixpoint}"
        );
        assert_eq!(
            fake.distinct().len(),
            3,
            "-j{threads}: {:?}",
            fake.distinct()
        );
        let files = b.shell_files();
        assert!(
            files
                .iter()
                .any(|(n, t)| n == "cache/k2.tex" && t.is_some()),
            "{files:?}"
        );
        // (one listing edited: its call alone, then read from the store)
        let edited = [("k1", "one"), ("k2b", "deux"), ("k3", "three")];
        b.edit(&cache_doc(&edited));
        let (dvi, log) = b.output();
        assert_eq!(
            got(&log),
            ["[one]", "[deux]", "[three]"],
            "-j{threads}: {log}"
        );
        let want: &[&str] = if fixpoint { &["k1", "k2b", "k3"] } else { &[] };
        assert_eq!(hits(&log), want, "-j{threads} fixpoint {fixpoint}: {log}");
        assert_eq!(
            b.stats.shell_passes,
            u64::from(fixpoint),
            "-j{threads} fixpoint {fixpoint}"
        );
        assert_eq!(
            fake.distinct().len(),
            4,
            "-j{threads}: {:?}",
            fake.distinct()
        );
        let cold = common::build(
            opts(Arc::new(Fake::default())),
            Some(&common::plain()),
            &cache_doc(&edited),
        );
        assert_eq!(
            common::first_difference(&dvi, &cold.output().0),
            None,
            "-j{threads}"
        );
    }
}

/// A read of a name before the command that makes it, in TeX's order,
/// finds no file in one run from nothing, as TeX's first run does
/// (`pdftex -shell-restricted` once: minted's placeholders before its
/// `batch` at the end); a read after it finds the file. At a fixpoint
/// (latexmk's runs) the read before it finds what the run before made,
/// as pdflatex's second run finds it in the directory. At -j1 and -j8.
#[test]
fn a_read_before_the_command_finds_its_file_only_in_the_next_run() {
    let doc = r"\def\made{none}
\openin1=outa.tex \ifeof1 \immediate\write16{EARLY:missing}\else\closein1 \immediate\write16{EARLY:found}\fi
Text before.\par
\immediate\openout3=ina.txt \immediate\write3{alpha}\immediate\closeout3
\immediate\write18{fakecmd up ina.txt outa.tex}
\openin1=outa.tex \ifeof1 \immediate\write16{LATE:missing}\else\closein1 \immediate\write16{LATE:found}\fi
\bye
";
    let lines = |log: &str, p: &str| -> Vec<String> {
        log.lines()
            .filter_map(|l| l.strip_prefix(p).map(str::to_owned))
            .collect()
    };
    for threads in [1, 8] {
        for fixpoint in [false, true] {
            let opts = Options {
                fixpoint,
                ..options("early", Some(Arc::new(Fake::default())), threads)
            };
            let b = common::build(opts, Some(&common::plain()), doc);
            let (_, log) = b.output();
            let early = if fixpoint { "found" } else { "missing" };
            assert_eq!(
                lines(&log, "EARLY:"),
                [early],
                "-j{threads} fixpoint {fixpoint}: {log}"
            );
            assert_eq!(
                lines(&log, "LATE:"),
                ["found"],
                "-j{threads} fixpoint {fixpoint}: {log}"
            );
            assert!(
                b.shell_files()
                    .iter()
                    .any(|(n, t)| n == "outa.tex" && t.is_some()),
                "-j{threads} fixpoint {fixpoint}: {:?}",
                b.shell_files()
            );
        }
    }
}

/// Without a hook, a command the engine has no in-process version of is
/// refused with a diagnostic, and nothing it would make is read.
#[test]
fn a_command_is_refused_without_a_hook() {
    let b = common::build(
        options("up", None, 1),
        Some(&common::plain()),
        &up_doc("alpha", "beta"),
    );
    let (_, log) = b.output();
    assert_eq!(got(&log), ["none", "none"], "{log}");
    assert!(
        b.diagnostics()
            .iter()
            .any(|d| d.message.contains("fakecmd") && d.message.contains("not run")),
        "{:?}",
        b.diagnostics()
            .iter()
            .map(|d| &d.message)
            .collect::<Vec<_>>()
    );
}

/// A command the host could not run, and said why (status 127, nothing
/// written: minted's runner not loaded in the browser), is one plain
/// diagnostic naming the program and the why, the log's line as web2c
/// writes it; a command that failed without a why (latexminted's own
/// failure) adds none. At -j1 and -j8.
#[test]
fn a_command_the_host_could_not_run_is_said_once_with_why() {
    let doc = r"\immediate\write18{fakecmd gone x.txt}
\immediate\write18{fakecmd broke x.txt}
\immediate\write16{GOT:done}
\bye
";
    for threads in [1, 8] {
        let b = common::build(
            options("gone", Some(Arc::new(Fake::default())), threads),
            Some(&common::plain()),
            doc,
        );
        let (_, log) = b.output();
        assert_eq!(got(&log), ["done"], "-j{threads}: {log}");
        assert!(
            log.contains("runsystem(fakecmd gone x.txt)...executed safely (allowed)."),
            "-j{threads}: {log}"
        );
        let said: Vec<String> = b
            .diagnostics()
            .iter()
            .filter(|d| d.message.contains("could not run"))
            .map(|d| d.message.clone())
            .collect();
        assert_eq!(
            said,
            ["`fakecmd' could not run here: the runner is not loaded"],
            "-j{threads}"
        );
    }
}

/// A command not in the restricted list is not run, hook or not.
#[test]
fn a_command_not_allowed_is_not_run() {
    let fake = Arc::new(Fake::default());
    let opts = Options {
        shell_commands: phitex_tex::texlive_commands(),
        ..options("up", Some(fake.clone()), 1)
    };
    let b = common::build(opts, Some(&common::plain()), &up_doc("alpha", "beta"));
    assert_eq!(got(&b.output().1), ["none", "none"]);
    assert!(fake.distinct().is_empty());
}

/// A slow command holds nothing the other workers need: the 300
/// paragraphs after it are run before it returns, at -j8. The command
/// (`sleep`) returns once the evaluation has finished [`SLEEP_JOBS`] jobs:
/// an order, not a time; a command that held the workers would see them
/// never finish, and returns after [`SLEEP_HELD`] to say so. It had slept
/// 2 s and counted the jobs finished from its start, on a loaded machine
/// (8 copies on 16 CPUs) 192 to 291 of them, the build going on all the
/// while (wall 2.2 s, as unloaded): the count measured the machine's
/// speed, and when the command's child ran: handed to a child at the
/// paragraph's run, it runs once the text before it has settled, by then
/// (mc 87762, 177 ms in) most of the text after it had run too, 162 jobs
/// left to do beside it.
#[test]
fn the_evaluation_goes_on_while_a_command_runs() {
    let (src, _) = common::plain_paragraphs(300, false);
    let src = src.replacen(
        "\\parindent=20pt\n",
        "\\parindent=20pt\nFirst.\\immediate\\write18{fakecmd sleep}\\par\n",
        1,
    );
    let fake = Arc::new(Fake::default());
    let progress = Arc::new(phitex_tex::Progress::new(8));
    *fake.progress.lock().unwrap() = Some(progress.clone());
    let opts = Options {
        progress: Some(progress),
        ..options("sleep", Some(fake.clone()), 8)
    };
    let t = std::time::Instant::now();
    let b = common::build(opts, Some(&common::plain()), &src);
    let wall = t.elapsed();
    let done_at = fake.done_at.lock().unwrap().clone();
    eprintln!(
        "sleep: wall {wall:?}, jobs finished as the command returned {done_at:?}, {} pages",
        b.pages().len()
    );
    assert!(!done_at.is_empty(), "the command never ran");
    assert!(
        done_at.iter().any(|&n| n >= SLEEP_JOBS),
        "jobs finished as it returned: {done_at:?} (it returns at {SLEEP_JOBS}, or after {SLEEP_HELD:?} with fewer)"
    );
}

/// A command after a page shipped as PDF (`\pdfoutput=1`), whose PDF side
/// is a node that runs only once the line is quiet, standing before the
/// command: the command runs once, on the file the job wrote, and the
/// build ends. Before, the command waited for that node, which never ran
/// before the quiet point, and the quiet point let the command go only to
/// wait again, for ever (minted's `\write18` at the end of a document:
/// `latexmk_minted` past 300 s at -j1 and -j8, lectures and handin-doc). At
/// -j1 and -j8.
#[test]
fn a_command_after_a_pdf_page_runs_once() {
    let doc = r"\pdfoutput=1 \def\made{none}
Page one.\vfill\eject
\immediate\openout3=ina.txt \immediate\write3{alpha}\immediate\closeout3
\immediate\write18{fakecmd up ina.txt outa.tex}
\openin1=outa.tex \ifeof1 \else\closein1 \input outa.tex \fi
\immediate\write16{GOT:\made}
\bye
";
    for threads in [1, 8] {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let fake = Arc::new(Fake::default());
            let b = common::build(
                options("pdfpage", Some(fake.clone()), threads),
                Some(&common::plain()),
                doc,
            );
            let (_, log) = b.output();
            let calls = fake.calls.lock().unwrap().len();
            let _ = tx.send((got(&log), calls, log));
        });
        let (got, calls, log) = rx
            .recv_timeout(std::time::Duration::from_secs(120))
            .unwrap_or_else(|_| panic!("-j{threads}: the build did not end in 120 s"));
        assert_eq!(got, ["ALPHA"], "-j{threads}: {log}");
        assert_eq!(calls, 1, "-j{threads}");
    }
}

/// A command answered from the memo reads only the files the call kept
/// read: an edit of another file the job writes runs neither the command
/// nor the run that makes it again (minted's commands on Grail read
/// every file the job wrote, so each `.aux` change ran the run of every
/// listing again). The run that called the host read every file it
/// handed it, so the first edit runs it again, answered from the memo
/// reading `inb.txt` alone; the edits after it do not. The edited builds
/// equal cold builds of their texts.
#[test]
fn a_command_does_not_run_again_on_a_file_it_did_not_read() {
    let fake = Arc::new(Fake::default());
    let mut b = common::build(
        options("upr", Some(fake.clone()), 1),
        Some(&common::plain()),
        &up_doc("alpha", "beta"),
    );
    assert_eq!(got(&b.output().1), ["ALPHA", "BETA"]);
    for (k, a) in ["gamma", "delta", "epsilon"].into_iter().enumerate() {
        b.edit(&up_doc(a, "beta"));
        let reran: Vec<String> = b
            .stats
            .reruns
            .iter()
            .map(|(n, op, why)| format!("{op} {why} [{}]", b.describe_node(*n)))
            .collect();
        for r in &reran {
            eprintln!("  {a}: rerun {r}");
        }
        let (dvi, log) = b.output();
        assert_eq!(got(&log), [a.to_uppercase().as_str(), "BETA"], "{log}");
        let cold = common::build(
            options("upr", Some(Arc::new(Fake::default())), 1),
            Some(&common::plain()),
            &up_doc(a, "beta"),
        );
        assert_eq!(
            common::first_difference(&dvi, &cold.output().0),
            None,
            "{a}"
        );
        assert!(
            k == 0 || !reran.iter().any(|r| r.contains("Between them.")),
            "{a}: the run of the command on inb.txt ran again: {reran:?}"
        );
    }
    // (the command on inb.txt called once, in the first build)
    assert_eq!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains("inb.txt"))
            .count(),
        1,
        "{:?}",
        fake.calls.lock().unwrap()
    );
}

/// A `\write` more to a file a run writes already leaves the names of
/// the files the job writes as they were (a name once a run): a command
/// answered from the memo, which reads those names, does not run again
/// (on Grail a `\cite` of a cited key, a `\citation` more in the `.aux`,
/// ran a minted listing's run again). The edited builds equal cold
/// builds of their texts.
#[test]
fn a_write_more_to_a_written_file_does_not_run_a_command_again() {
    let doc = |n: usize| {
        format!(
            r"\def\made{{none}}
\immediate\openout5=other.txt {}\immediate\closeout5

\immediate\openout4=inb.txt \immediate\write4{{beta}}\immediate\closeout4

Between them.
\immediate\write18{{fakecmd up inb.txt outb.tex}}
\openin1=outb.tex \ifeof1 \else\closein1 \input outb.tex \fi
{SHOW}
\bye
",
            "\\immediate\\write5{x}".repeat(n)
        )
    };
    let fake = Arc::new(Fake::default());
    let mut b = common::build(
        options("upw", Some(fake.clone()), 1),
        Some(&common::plain()),
        &doc(1),
    );
    assert_eq!(got(&b.output().1), ["BETA"]);
    for n in [2, 3, 4] {
        b.edit(&doc(n));
        let reran: Vec<String> = b
            .stats
            .reruns
            .iter()
            .map(|(n, op, why)| format!("{op} {why} [{}]", b.describe_node(*n)))
            .collect();
        for r in &reran {
            eprintln!("  {n}: rerun {r}");
        }
        let (dvi, log) = b.output();
        assert_eq!(got(&log), ["BETA"], "{log}");
        let cold = common::build(
            options("upw", Some(Arc::new(Fake::default())), 1),
            Some(&common::plain()),
            &doc(n),
        );
        assert_eq!(
            common::first_difference(&dvi, &cold.output().0),
            None,
            "{n}"
        );
        // (the first edit runs it again: its run handed the host every
        // file, `a_command_does_not_run_again_on_a_file_it_did_not_read`)
        assert!(
            n == 2 || !reran.iter().any(|r| r.contains("Between them.")),
            "{n}: the run of the command ran again: {reran:?}"
        );
    }
}

/// A command met while the text before it has not settled is handed to a
/// child that calls it once that text settles, and the run goes on without
/// its result: the paragraph after the command reads, on that guess, that
/// the command wrote nothing, and once the child has called it, reads what
/// it wrote. The gate (the first paragraph's command, held until the
/// second paragraph has handed its command over) makes that order at -j8
/// in every build. The output is -j1's, and each command is called once,
/// `up` on the `ina.txt` TeX's order has there.
///
/// Who makes that call is not the test's: the hand-over the gate waits
/// for is on no `ina.txt` (no run of the `up` line saw it before the
/// gate's call returned, 0 of 3200 builds on n11), and the run of the `up`
/// line on the settled text calls the command itself where the text
/// before it has settled by then (`Run::shell_child`: a child would only
/// add a run), its earlier child no longer placed; else it hands it to a
/// child of that view. Both, loaded on n11: the run itself in 1963 of
/// 3200 builds. A `shell` run counted (`runs_of`) was no witness of the
/// child's call: the child that stops in its wait for the settled text
/// is counted, the one removed before it began is not (the 1.0.5 gate's
/// red, 'the command's child ran').
#[test]
fn a_command_met_before_the_text_settles_runs_once_and_its_output_is_read() {
    let doc = format!(
        r"\def\made{{none}}
\immediate\write18{{fakecmd gate}}
First paragraph.
\par
\immediate\openout3=ina.txt \immediate\write3{{alpha}}\immediate\closeout3
\immediate\write18{{fakecmd up ina.txt outa.tex}}
\openin1=outa.tex \ifeof1 \else\closein1 \input outa.tex \fi
Second paragraph: \made.
{SHOW}
\bye
"
    );
    let one = common::build(
        options("handed", Some(Arc::new(Fake::default())), 1),
        Some(&common::plain()),
        &doc,
    );
    let (dvi1, log1) = one.output();
    assert_eq!(got(&log1), ["ALPHA"], "-j1: {log1}");
    let fake = Arc::new(Fake {
        gate: Some(Gate::default()),
        ..Fake::default()
    });
    let b = common::build(
        options("handed", Some(fake.clone()), 8),
        Some(&common::plain()),
        &doc,
    );
    let (dvi, log) = b.output();
    assert_eq!(got(&log), ["ALPHA"], "-j8: {log}");
    let handed = fake.gate.as_ref().unwrap().handed.lock().unwrap().clone();
    assert!(
        handed
            .iter()
            .any(|c| c == "fakecmd 'up' 'ina.txt' 'outa.tex'"),
        "-j8: {handed:?}"
    );
    let calls = fake.calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        [
            "fakecmd 'gate' <- None",
            "fakecmd 'up' 'ina.txt' 'outa.tex' <- Some(\"alpha\")"
        ],
        "-j8: each command called once, on the settled view"
    );
    assert_eq!(
        common::first_difference(&dvi, &dvi1),
        None,
        "-j8 against -j1"
    );
}
