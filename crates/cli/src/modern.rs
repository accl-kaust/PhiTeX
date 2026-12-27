//! The modern command line: `phitex build`, `phitex watch`, `phitex
//! clean` (clap: the options anywhere on the line, a coloured sectioned
//! `--help`, typos suggested). What to build comes from the command line, `phitex.toml`
//! and the main file's magic comments (`config.rs`); the build is a
//! a document session (`session.rs`), to the cross-run fixpoint,
//! BibTeX and makeindex included; the terminal is `ui.rs`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::builder::styling::{AnsiColor, Styles};
use clap::{Args, ColorChoice, Parser, Subcommand};

use serde_json::{Value, json};

use crate::config;
use crate::session::{self, Job, Report, Session, Status};
use crate::tex::{self, Output};
pub use crate::ui::{Style, Ui, ms};

const STYLES: Styles = Styles::styled()
    .header(AnsiColor::Green.on_default().bold())
    .usage(AnsiColor::Green.on_default().bold())
    .literal(AnsiColor::Cyan.on_default().bold())
    .placeholder(AnsiColor::Cyan.on_default())
    .error(AnsiColor::Red.on_default().bold())
    .valid(AnsiColor::Green.on_default())
    .invalid(AnsiColor::Yellow.on_default());

const ABOUT: &str = "\
PhiTeX: a fast TeX compiler with a live preview

`phitex build` makes the PDF the way latexmk -pdf does. It runs LaTeX,
BibTeX, biber and makeindex as many times as the document needs (up to 5
passes, like latexmk), and the PDF is byte for byte what pdflatex makes.
`phitex watch` rebuilds as you edit and shows the pages in your
browser. Every PDF it makes is identical to a clean build's. PhiTeX never
stops to ask for input, and never runs an external TeX, BibTeX or \\write18
command.

PhiTeX picks the engine from the document: pdflatex, or xelatex if it
loads fontspec, unicode-math or polyglossia. A `% !TEX program = …`
comment, --engine or the `engine` setting in phitex.toml overrides this.
Each build says which engine it used. LuaLaTeX is not supported yet.

Exit status: 0 if the build succeeded (warnings are fine); 1 if the
document has errors (like pdflatex); 2 if PhiTeX could not start, for
example because of a usage error, a wrong setting, a missing file or no
TeX Live; 3 if PhiTeX itself failed, for example because the engine
stopped, a file could not be written or the network failed (upgrade,
Shelf). Standard error says which. When run as an engine (pdflatex,
--compat), the exit status is web2c's 0 or 1.";

/// `phitex` and `phitex --help`'s last section: the loop an agent edits a
/// document in (a person reads the description and the commands first).
const AGENTS: &str = "\
For agents: phitex session start main.tex; edit; phitex session wait; then look at the pages:
  phitex session png --changed | --page N | --at file:line | --label L; phitex session problems;
  phitex session stop. While a watch runs, the PDF on disk may lag: session png and pdf are live.
  In a sandbox that ends each command's processes: phitex build, then phitex png --page N";

/// `phitex build --help`'s last lines: the session, for builds again and
/// again.
const BUILD_AFTER_HELP: &str = "\
Building again and again while editing? `phitex session start` keeps a watch running: each
rebuild is incremental, `phitex session problems` lists the problems at file:line, `phitex
session png LABEL` draws a figure, table or equation as a PNG.";

/// `phitex session --help`'s last lines: the pages, which watch, and the engine.
const SESSION_AFTER_HELP: &str = "\
The pages: phitex session png --changed (what the last build changed: `wait` and `status` end with
this command), --page N-M, --at FILE:LINE, --label L. While a watch runs, a PDF file on disk may be
older than its build: session png and session pdf are the live build.

Any running `phitex watch` is one, also one started in your own terminal: the one whose folder
holds the current directory (a sandboxed agent needs the sessions folder visible and the host's
127.0.0.1; it is told which is missing). `start` and `status` say the engine and the output folder
and why; the engine is picked from the document (xelatex for fontspec), LuaLaTeX not supported yet.";

/// `--help`'s last lines: where the settings are, and `--help-all`.
fn short_after_help() -> String {
    let l = STYLES.get_literal();
    format!(
        "Settings: the project's phitex.toml and yours in ~/.config/phitex/phitex.toml (PHITEX_CONFIG).
  Change one with {l}phitex config KEY VALUE{l:#}; {l}phitex config --init{l:#} writes every setting.
Engine: chosen from the document, or set with {l}--engine NAME{l:#}. LuaLaTeX is not supported yet.
All options: {l}phitex --help-all{l:#} · https://phitex.org

{AGENTS}"
    )
}

/// `--help-all`'s sections after the options (styled as clap's headers;
/// the escapes are stripped when colour is off).
fn after_help() -> String {
    let h = STYLES.get_header();
    let l = STYLES.get_literal();
    format!(
        "{h}Examples:{h:#}
  {l}phitex build paper.tex{l:#}              build paper.pdf next to it (pdflatex for LaTeX)
  {l}phitex watch -o out paper.tex{l:#}       rebuild on every change and show the pages in the browser
  {l}phitex watch .{l:#}                       browse a folder in the viewer and open any .tex file in it
  {l}phitex watch --lsp{l:#}                  the same for an editor's LSP client (buffers, problems, cursor)
  {l}phitex build --shelf paper.tex{l:#}      use TeX files from Shelf (v1.shelf.phitex.org) instead of TeX Live
  {l}phitex build --json paper.tex{l:#}       print the build's events as JSON lines
  {l}phitex clean paper.tex{l:#}              remove its outputs and its part of the cache
  {l}phitex clean --all{l:#}                  remove the whole cache for every document

{h}Configuration:{h:#}
  Without a file, `phitex.toml` (here or above) names it:
      main = \"paper.tex\"   engine = \"pdflatex\"   output-dir = \"out\"
      copy-pdf = true   (or a directory, relative to phitex.toml's)
      synctex = false
      editor = \"code\"   viewer = \"zathura\"   shell-escape = true
                          (yours only, `phitex config KEY VALUE`: a project's are ignored,
                          so that a folder someone sent runs nothing it names)
      cache-limit = \"4GB\"   (0: no cache; or PHITEX_CACHE_LIMIT)
      update-check = true   (yours only: a daily check for a newer release)
      files = \"shelf\"   (TeX's files from Shelf's packs, kept in the cache's shelf/;
                          \"texlive\", kpathsea's, the default; one source a run)
  ~/.config/phitex/phitex.toml holds your own defaults (Windows:
  %APPDATA%\\phitex\\phitex.toml; PHITEX_CONFIG names another file); a
  project's phitex.toml wins over it key by key. `phitex config --init`
  writes a phitex.toml with every setting, commented out (--init=yours: yours).
  A `% !TEX program = …` or `% !TEX root = …` comment in the file is honoured.
  latexmk's rc files are read as latexmk reads them (the system's, yours,
  then `.latexmkrc` or `latexmkrc` in the folder phitex is run in), as data:
  no Perl runs. What helps the build find files applies: TEXINPUTS,
  BIBINPUTS and BSTINPUTS ($ENV{{...}}, ensure_path), and @default_files
  when nothing names the file. Any other setting is said once, not applied;
  --exact-latexmk (or `latexmk = \"exact\"`) applies its engine ($pdf_mode),
  output folder ($out_dir) and options too (docs/latexmkrc.md).
      inputs = [\"../common/tex//\"]   (folders TeX searches first, relative to
                          phitex.toml; a .latexmkrc's TEXINPUTS is over them)

{h}TeX's own command line:{h:#}
  run phitex as `pdflatex`, `latex`, `pdftex`, `etex` or `tex` (a link to
  it), or `phitex --compat=NAME …`: web2c's options, one run.

{h}Agents:{h:#}
{AGENTS}"
    )
}

/// `phitex --version`'s text (after `phitex `): the version, its author,
/// the license, and what other versions it works with (docs/spec-distribution.md §6).
pub fn version_text() -> &'static str {
    static TEXT: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "{}{}\n\
             Copyright 2026 Ammar Seliaman (https://github.com/Flinner, flinner <at> nand <dot> sh)\n\
             AGPL-3.0-only: free software, without any warranty. https://phitex.org\n\
             engine {:016x}, records {}, Shelf schema {} (release {}), editor protocol {}",
            crate::version(),
            if crate::source_build() {
                " (source build)"
            } else {
                ""
            },
            phitex_tex::engine_id(),
            phitex_live::host::RECORDS_VERSION,
            phitex_shelf::SCHEMAS.map(|s| s.to_string()).join(", "),
            crate::shelf::RELEASE,
            phitex_live::lsp::PROTOCOL,
        )
    });
    &TEXT
}

#[derive(Parser, Debug)]
#[command(
    name = "phitex",
    bin_name = "phitex",
    version = crate::version(),
    long_version = version_text(),
    about = "PhiTeX: LaTeX that updates as you type",
    long_about = ABOUT,
    after_help = short_after_help(),
    after_long_help = after_help(),
    disable_help_flag = true,
    styles = STYLES,
    color = ColorChoice::Auto,
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Sub>,
    #[command(flatten)]
    global: Global,
}

#[derive(Subcommand, Debug)]
enum Sub {
    /// Build the PDF, including reruns, BibTeX, biber and makeindex
    ///
    /// The document is built until it stops changing, as latexmk does,
    /// with the tools run in process. Warnings are listed as
    /// file:line: message.
    #[command(after_help = BUILD_AFTER_HELP)]
    Build {
        /// The main .tex file (default: phitex.toml's `main`)
        #[arg(value_name = "FILE")]
        file: Option<String>,
        #[command(flatten)]
        build: BuildArgs,
    },
    /// Rebuild on every change and show the pages live in the browser
    ///
    /// Builds, then rebuilds whenever a file the document reads changes.
    /// Keys in a terminal: r rebuilds, q quits, h lists the rest. With
    /// --lsp, it talks to an editor's language client over standard
    /// input and output.
    ///
    /// Given a folder (`phitex watch .`), its address opens a file
    /// browser for the folder. A .tex file you click there opens in its
    /// own tab and rebuilds on every save, as `phitex watch FILE` would,
    /// using its nearest phitex.toml or .latexmkrc. Switch documents with
    /// the viewer's Files panel or Ctrl+P. Nothing is built until you open
    /// a document, and builds run one at a time with all threads. Stop a
    /// document from the page's Running list (Stop, Stop all). A document
    /// no tab shows stops on its own after --auto-stop (5m; -1: never) or
    /// when --memory is exceeded. In the terminal, ↑ ↓ highlight a
    /// document, Enter opens it, x stops it, and r p w s Ctrl-R act on it.
    Watch {
        /// The main .tex file (default: `main` in phitex.toml, or the
        /// editor's with --lsp), or a folder to browse
        #[arg(value_name = "FILE|DIR")]
        file: Option<String>,
        #[command(flatten)]
        build: BuildArgs,
        #[command(flatten)]
        watch: WatchArgs,
    },
    /// Incremental rebuilds for you and your agent: problems, pages and figures
    ///
    /// Each verb finds the watch running in this folder
    /// (docs/spec-editor-protocol.md §9): `phitex session start` runs one
    /// in the background, `wait` returns once a build has read the files
    /// as they are, `notes` and `changes` are the viewer's notes and your
    /// edits under review. Exit status: 0 done, 1 TeX errors, 2 timed
    /// out, 3 no running watch, 4 refused.
    ///
    /// The verbs work on any running `phitex watch`, also one started in
    /// your own terminal: the watch whose folder holds the current
    /// directory (--session PID: that one). Each watch says itself in the
    /// sessions folder ($XDG_RUNTIME_DIR/phitex, else the cache's
    /// sessions/) and serves 127.0.0.1; an agent in a sandbox needs that
    /// folder visible (read-only will do) and the host's 127.0.0.1, and is
    /// told which is missing.
    ///
    /// `start` and `status` say the engine and the output folder and how
    /// each was chosen; the engine is picked from the document (xelatex
    /// for fontspec), LuaLaTeX not supported yet.
    #[command(after_help = SESSION_AFTER_HELP)]
    Session {
        #[command(subcommand)]
        verb: crate::session_cmd::Verb,
        /// The watch to use: its pid, or its viewer's URL (from a sandbox
        /// that cannot see the sessions folder); PHITEX_SESSION the same
        /// (default: the one running here)
        #[arg(long, value_name = "PID|URL", global = true)]
        session: Option<String>,
    },
    /// Render pages, or figures, tables and equations by label, as PNGs
    ///
    /// A look at the pages without a watch to keep: the document built
    /// once (a running watch of it used, else one started for this and
    /// ended after), then pages N-M and what each LABEL labels cropped,
    /// written as PNGs (the project's .phitex/png/, or -o PATH); each
    /// one's path printed. `phitex session png`
    /// does the same in a running session, quicker.
    Png {
        /// The main .tex file (default: phitex.toml's `main`, or the one
        /// with a \documentclass here)
        #[arg(value_name = "FILE")]
        file: Option<String>,
        /// Pages: N, N-M or a list (1-4,6), from 1
        #[arg(long, value_name = "N")]
        page: Option<String>,
        /// What \label{LABEL} labels (a figure or table with its caption,
        /// an equation, a theorem), cropped; again for more
        #[arg(long, value_name = "LABEL", required_unless_present = "page")]
        label: Vec<String>,
        /// Write the PNG to PATH (a folder, for several)
        #[arg(short = 'o', long = "out", value_name = "PATH")]
        out: Option<String>,
        /// Pixels per inch
        #[arg(long, value_name = "N", default_value_t = 150)]
        dpi: u32,
    },
    /// Show what's new in this version
    News,
    /// Check PhiTeX's setup: the program, TeX files, the cache and running watches
    ///
    /// For any editor (Emacs and Neovim have M-x phitex-doctor and
    /// :PhiTeXDoctor) and for a bug report: it names files and folders,
    /// never a document's text, and ends with where to open an issue.
    Doctor,
    /// Print shell completions for bash, zsh or fish (see --help for where to put them)
    ///
    /// The script for SHELL on standard output. bash: into
    /// ~/.local/share/bash-completion/completions/phitex; zsh: a file
    /// _phitex on $fpath; fish: ~/.config/fish/completions/phitex.fish.
    Completions {
        #[arg(value_name = "SHELL")]
        shell: clap_complete::Shell,
    },
    /// Install the latest release
    ///
    /// Checks the signature. Works for installs made with
    /// phitex.org/install.sh (install.ps1 on Windows).
    Upgrade,
    /// Show or change your settings, e.g. phitex config update-check on
    ///
    /// Saved to ~/.config/phitex/phitex.toml. Other lines in the file are kept.
    Config {
        #[arg(value_name = "KEY")]
        key: Option<String>,
        #[arg(value_name = "VALUE")]
        value: Option<String>,
        /// Remove KEY from your settings so its default applies again
        #[arg(long, value_name = "KEY", conflicts_with_all = ["key", "value"])]
        unset: Option<String>,
        /// Write a phitex.toml with every setting commented out, either here
        /// (for the project) or yours
        #[arg(
            long,
            value_name = "WHERE",
            num_args = 0..=1,
            default_missing_value = "here",
            value_parser = ["here", "yours"],
            conflicts_with_all = ["key", "value", "unset"]
        )]
        init: Option<String>,
    },
    /// Remove a build's files, or the whole cache with --all
    Clean {
        /// Remove the whole cache for every document (no file allowed)
        #[arg(long, conflicts_with = "file")]
        all: bool,
        /// Show what would be removed without removing anything
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// Where the build's outputs are (TeX's -output-directory)
        #[arg(
            short = 'o',
            long = "output-dir",
            alias = "output-directory",
            alias = "out-dir",
            value_name = "DIR"
        )]
        output_dir: Option<String>,
        /// The main .tex file (default: phitex.toml's `main`)
        #[arg(value_name = "FILE")]
        file: Option<String>,
    },
}

/// The options of every command: how much is said, how, and whether
/// questions are asked.
#[derive(Args, Debug, Default)]
struct Global {
    /// Show more detail (-vv: the engine's counters too)
    #[arg(
        short,
        long,
        action = clap::ArgAction::Count,
        global = true,
        long_help = "Show more detail: each pass over the document and why it ran, the first \
                     lines of each warning, full failure messages and cache use; -vv adds the \
                     engine's own counters and tables"
    )]
    verbose: u8,
    /// Print only problems and the result
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    quiet: bool,
    /// Answer yes to every question
    #[arg(short = 'y', long = "no-confirm", visible_alias = "yes", global = true)]
    no_confirm: bool,
    /// Print the build's events on standard output as one JSON object per
    /// line (nothing else is printed)
    #[arg(long, global = true, hide_short_help = true)]
    json: bool,
    /// Print help (--help-all: every option)
    #[arg(short = 'h', long = "help", action = clap::ArgAction::HelpShort, global = true)]
    help: Option<bool>,
    /// Print every option, with the details
    #[arg(long = "help-all", action = clap::ArgAction::HelpLong, global = true, hide_short_help = true)]
    help_all: Option<bool>,
    /// When to use colours: auto (on a terminal, unless NO_COLOR), always, never
    #[arg(long, value_name = "WHEN", value_parser = ["auto", "always", "never"], global = true, hide_short_help = true)]
    color: Option<String>,
}

/// What to build and how: `build`'s and `watch`'s options.
#[derive(Args, Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
struct BuildArgs {
    /// The exact PDF file on every edit: a watch writes it each time
    /// (else an edit appends an update section, and the exact file is
    /// written once the editor is idle); a build always writes it, so
    /// there it changes nothing (scripts give it to build and watch alike)
    #[arg(long, alias = "exact-pdf", hide_short_help = true)]
    exact: bool,
    /// Where the outputs go (TeX's -output-directory)
    #[arg(
        short = 'o',
        long = "output-dir",
        alias = "output-directory",
        alias = "out-dir",
        value_name = "DIR"
    )]
    output_dir: Option<String>,
    /// The engine: pdflatex (default), xelatex, latex, pdftex, …
    #[arg(
        long,
        alias = "program",
        value_name = "NAME",
        long_help = "pdflatex (the default for LaTeX), latex, xelatex, pdftex (the default \
                     otherwise), xetex, etex, tex (lualatex is not supported yet)"
    )]
    engine: Option<String>,
    /// dvi or pdf (xdv: XeTeX's XDV file, not made a PDF)
    #[arg(long, value_name = "FORMAT", value_parser = ["dvi", "pdf", "xdv"], hide_short_help = true)]
    output_format: Option<String>,
    /// The file is the whole job: no format (TeX's -ini)
    #[arg(long, hide_short_help = true)]
    ini: bool,
    /// With --ini: e-TeX's extended mode
    #[arg(long, hide_short_help = true)]
    etex: bool,
    /// Threads (default: 1); the output is the same at any count
    #[arg(
        short = 'j',
        long = "jobs",
        alias = "threads",
        value_name = "N",
        long_help = "The engine's threads (default: PHITEX_THREADS, else 1); the output is the \
                     same at any count"
    )]
    jobs: Option<usize>,
    /// Whether the engine runs steps ahead of their inputs: on those an
    /// earlier run predicts (the default), or never. The output is the
    /// same either way.
    #[arg(
        long = "spec",
        value_name = "WHEN",
        value_parser = clap::builder::PossibleValuesParser::new([
            clap::builder::PossibleValue::new("off"),
            clap::builder::PossibleValue::new("predicted"),
            // (on any step: the engine's experiment, not one to offer)
            clap::builder::PossibleValue::new("all").hide(true),
        ]),
        hide_short_help = true
    )]
    spec: Option<String>,
    /// A long piece's readers do not wait for it on the fields an earlier
    /// build learned it defines last before them (they do by default: kept
    /// beside the format). The output is the same either way.
    #[arg(long = "no-wait-long", hide = true)]
    no_wait_long: bool,
    /// The document nodes' records read and stored (off by default; kept
    /// per document in the cache). The output is the same either way.
    #[arg(long = "node-records", hide = true)]
    node_records: bool,
    /// \pdfshellescape 1 instead of TeX Live's restricted default (where
    /// \write18 may name bibtex and makeindex): biber is allowed too. The
    /// tools run in process; no other command runs either way
    #[arg(long, hide_short_help = true)]
    shell_escape: bool,
    /// Apply all of latexmk's rc files that PhiTeX reads: their engine
    /// ($pdf_mode, $pdflatex), output folder ($out_dir), SyncTeX and
    /// -shell-escape, not only their search paths (`latexmk = "exact"` in
    /// phitex.toml, or `phitex config latexmk exact`; -shell-escape only
    /// from this flag)
    #[arg(long, hide_short_help = true)]
    exact_latexmk: bool,
    /// Copy the PDF after each successful build into DIR (default: where
    /// phitex was run)
    #[arg(long, value_name = "DIR", num_args = 0..=1, require_equals = true, default_missing_value = "", hide_short_help = true)]
    copy_pdf: Option<String>,
    #[arg(long, hide = true)]
    no_copy_pdf: bool,
    /// Write <job>.synctex.gz, for a PDF viewer's jumps between source
    /// and pages (`synctex = true` in `phitex.toml`)
    #[arg(long, overrides_with = "no_synctex", hide_short_help = true)]
    synctex: bool,
    /// Write <job>.phitex-report.txt beside the outputs, for a bug report
    /// (no text of the document; `--report=full` adds the .log and the
    /// project's sources)
    #[arg(long, value_name = "full", num_args = 0..=1, require_equals = true, default_missing_value = "", value_parser = ["", "full"], hide_short_help = true)]
    report: Option<String>,
    /// No <job>.synctex.gz (the default)
    #[arg(long, overrides_with = "synctex", hide_short_help = true)]
    no_synctex: bool,
    /// TeX's files from Shelf's packs (fetched once, kept in the cache's
    /// `shelf/`; v1.shelf.phitex.org the server, PHITEX_SHELF_URL another) instead of TeX Live's
    /// (`files = "shelf"` in `phitex.toml`)
    #[arg(long, hide_short_help = true)]
    shelf: bool,
}

/// `watch`'s own options: the viewer, the editor, what is written.
#[derive(Args, Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
struct WatchArgs {
    /// watch: open the viewer in the browser (default when there is a display)
    #[arg(
        long,
        conflicts_with = "no_open",
        long_help = "watch: open the viewer in the browser, or open the output in your `viewer` \
                     setting (such as zathura). This is the default in a terminal with a display \
                     (macOS, Windows, Linux with DISPLAY or WAYLAND_DISPLAY), but not over SSH or \
                     with --lsp or --json. The viewer's address is printed either way"
    )]
    open: bool,
    /// watch: don't open the viewer (its address is printed so you can open it yourself)
    #[arg(long)]
    no_open: bool,
    /// watch: no live viewer (the PDF and its files are then written, as by --write)
    #[arg(long, hide_short_help = true)]
    no_view: bool,
    /// watch: write the PDF (with its .synctex.gz), the log and the aux
    /// files into the folder after each build, as build does; without it
    /// a watch writes nothing there (the pages are in the viewer;
    /// `watch-write = true` in phitex.toml always writes)
    #[arg(long, hide_short_help = true)]
    write: bool,
    /// watch: the diagnostics at their places after every edit too (the
    /// viewer asks for them; else an edit reports the engine's own only)
    #[arg(long, hide_short_help = true)]
    diagnostics: bool,
    /// watch: the time without an edit after which the exact PDF file is
    /// written over the updated one (default 300)
    #[arg(long, value_name = "MS", hide_short_help = true)]
    idle: Option<u64>,
    /// watch: also write the .log file, each time the watch goes idle
    /// (beside the exact PDF). Without it a watch writes no .log; build
    /// always writes one
    #[arg(long, hide_short_help = true)]
    log: bool,
    /// watch: be an editor's language server on standard input and
    /// output (LSP): its unsaved buffers built as you type, the problems
    /// shown in it, a double-click on a page opening it there, its cursor
    /// shown on the page (`phitex/cursor`); nothing else on standard output
    #[arg(long, hide_short_help = true)]
    lsp: bool,
    /// watch: the viewer's port (default: a free one)
    #[arg(long, value_name = "N", hide_short_help = true)]
    port: Option<u16>,
    /// watch: where a double-click on a page opens its source (code,
    /// emacsclient, nvim, … or a command with {file} {line} {col}; else
    /// PHITEX_EDITOR, VISUAL, EDITOR)
    #[arg(long, value_name = "CMD", hide_short_help = true)]
    editor: Option<String>,
    /// watch DIR: the memory the documents opened may keep together
    /// (e.g. 4GB); past it, those no tab shows end, the least recently
    /// viewed first (default: a quarter of this machine's memory)
    #[arg(long, value_name = "SIZE", value_parser = parse_size, hide_short_help = true)]
    memory: Option<u64>,
    /// watch DIR: how long a document keeps running once no tab shows it,
    /// then it stops and its memory is freed (default 5m; 30s, 10m, 1h;
    /// -1: never)
    #[arg(long, value_name = "DURATION", value_parser = parse_auto_stop, allow_hyphen_values = true, hide_short_help = true)]
    auto_stop: Option<AutoStop>,
}

/// `--auto-stop`'s value: a wait, or never (`-1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoStop(pub Option<Duration>);

/// `--auto-stop`'s value: `-1` never, else a time such as 30s or 10m (0:
/// at once).
fn parse_auto_stop(s: &str) -> Result<AutoStop, String> {
    if s.trim() == "-1" {
        return Ok(AutoStop(None));
    }
    crate::session_cmd::duration(s)
        .map(|d| AutoStop(Some(d.unwrap_or(Duration::ZERO))))
        .map_err(|e| format!("{e}; -1: never"))
}

/// A size such as `4GB`, `512MiB` or `1000000` (bytes).
fn parse_size(s: &str) -> Result<u64, String> {
    s.trim()
        .parse::<bytesize::ByteSize>()
        .map(|b| b.as_u64())
        .map_err(|e| format!("{s}: not a size such as 4GB ({e})"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Doctor,
    Build,
    Watch,
    Clean,
    News,
    Upgrade,
    Config,
    Session,
}

/// The modern command line's options, as the rest of the program reads
/// them.
#[derive(Clone, Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Options {
    pub command: Option<Command>,
    /// `phitex session`'s verb and `--session PID`.
    pub session: Option<(crate::session_cmd::Verb, Option<String>)>,
    pub file: Option<String>,
    pub engine: Option<String>,
    pub output: Option<Output>,
    pub ini: bool,
    pub etex: bool,
    pub output_dir: Option<String>,
    pub threads: Option<usize>,
    pub spec: Option<String>,
    pub wait_long: bool,
    pub node_records: bool,
    pub verbose: u8,
    pub quiet: bool,
    /// `--no-confirm`: every question answered yes, none asked.
    pub no_confirm: bool,
    pub json: bool,
    pub shell_escape: bool,
    /// `--exact-latexmk`.
    pub exact_latexmk: bool,
    pub open: bool,
    pub view: bool,
    /// watch: the files written into the folder (`--write`).
    pub write: bool,
    pub diagnostics: bool,
    /// watch: every edit writes the exact PDF file (`--exact`).
    pub exact_file: bool,
    /// watch: the idle time before the exact file is written.
    pub idle: Duration,
    /// watch: the log written with the exact file (`--log`).
    pub log: bool,
    pub port: Option<u16>,
    /// watch: an editor's language server on standard input and output.
    pub lsp: bool,
    /// watch DIR: the memory its sessions may keep together (`--memory`).
    pub memory: Option<u64>,
    /// watch DIR: how long a document no tab shows keeps running
    /// (`--auto-stop`: none given; `Some(None)`: never).
    #[allow(clippy::option_option)]
    pub auto_stop: Option<Option<Duration>>,
    pub editor: Option<String>,
    pub copy_pdf: Option<config::CopyPdf>,
    pub synctex: Option<bool>,
    pub all: bool,
    /// `clean --dry-run`: what would be removed said, nothing removed.
    pub dry_run: bool,
    /// `--shelf`, or the editor's `files` setting (none: `phitex.toml`'s,
    /// else TeX Live).
    pub files: Option<tex::Files>,
    /// `config`'s key and value (none: list them; a key alone: show it).
    pub set: Option<(Option<String>, Option<String>)>,
    /// `--report` (true: `=full`).
    pub report: Option<bool>,
    /// `--color`: always (true), never (false), else by the stream.
    pub color: Option<bool>,
    /// `config --unset KEY`.
    pub unset: Option<String>,
    /// `config --init`: `here` (a project's phitex.toml) or `yours`.
    pub init: Option<String>,
}

impl Cli {
    fn into_options(self) -> Options {
        let g = self.global;
        let mut o = Options {
            verbose: g.verbose,
            quiet: g.quiet,
            no_confirm: g.no_confirm,
            json: g.json,
            color: g.color.as_deref().and_then(|c| match c {
                "always" => Some(true),
                "never" => Some(false),
                _ => None,
            }),
            view: true,
            wait_long: true,
            idle: Duration::from_millis(300),
            ..Options::default()
        };
        match self.command {
            Some(Sub::Build { file, build }) => {
                o.command = Some(Command::Build);
                o.file = file;
                build.apply(&mut o);
            }
            Some(Sub::Watch { file, build, watch }) => {
                o.command = Some(Command::Watch);
                o.file = file;
                build.apply(&mut o);
                watch.apply(&mut o);
            }
            Some(Sub::Clean {
                all,
                dry_run,
                output_dir,
                file,
            }) => {
                o.command = Some(Command::Clean);
                o.file = file;
                o.all = all;
                o.dry_run = dry_run;
                o.output_dir = output_dir;
            }
            Some(Sub::News) => o.command = Some(Command::News),
            Some(Sub::Doctor) => o.command = Some(Command::Doctor),
            Some(Sub::Session { verb, session }) => {
                o.command = Some(Command::Session);
                o.session = Some((verb, session));
            }
            Some(Sub::Png {
                file,
                page,
                label,
                out,
                dpi,
            }) => {
                o.command = Some(Command::Session);
                o.session = Some((
                    crate::session_cmd::Verb::Look {
                        file,
                        page,
                        label,
                        out,
                        dpi,
                    },
                    None,
                ));
            }
            Some(Sub::Completions { shell }) => {
                let mut cmd = <Cli as clap::CommandFactory>::command();
                clap_complete::generate(shell, &mut cmd, "phitex", &mut std::io::stdout());
                std::process::exit(0);
            }
            Some(Sub::Upgrade) => o.command = Some(Command::Upgrade),
            Some(Sub::Config {
                key,
                value,
                unset,
                init,
            }) => {
                o.command = Some(Command::Config);
                o.set = Some((key, value));
                o.unset = unset;
                o.init = init;
            }
            None => {}
        }
        o
    }
}

impl BuildArgs {
    fn apply(self, o: &mut Options) {
        let b = self;
        o.exact_file = b.exact;
        o.engine = b.engine;
        o.output = b.output_format.as_deref().map(|f| match f {
            "dvi" => Output::Dvi,
            "xdv" => Output::XdvFile,
            _ => Output::Pdf,
        });
        o.ini = b.ini;
        o.etex = b.etex;
        o.output_dir = b.output_dir;
        o.threads = b.jobs;
        o.spec = b.spec;
        o.wait_long = !b.no_wait_long;
        o.node_records = b.node_records;
        o.shell_escape = b.shell_escape;
        o.exact_latexmk = b.exact_latexmk;
        o.copy_pdf = if b.no_copy_pdf {
            Some(config::CopyPdf::Off)
        } else {
            b.copy_pdf.map(|d| {
                if d.is_empty() {
                    config::CopyPdf::Invocation
                } else {
                    config::CopyPdf::Dir(d)
                }
            })
        };
        o.synctex = if b.synctex {
            Some(true)
        } else {
            b.no_synctex.then_some(false)
        };
        o.files = b.shelf.then_some(tex::Files::Shelf);
        o.report = b.report.map(|v| v == "full");
    }
}

impl WatchArgs {
    fn apply(self, o: &mut Options) {
        let w = self;
        o.view = !w.no_view;
        o.write = w.write;
        o.diagnostics = w.diagnostics;
        o.idle = Duration::from_millis(w.idle.unwrap_or(300));
        o.log = w.log;
        o.port = w.port;
        o.lsp = w.lsp;
        o.editor = w.editor;
        o.memory = w.memory;
        o.auto_stop = w.auto_stop.map(|a| a.0);
        o.open = w.open
            || (!w.no_open
                && opens_by_default(&Opening {
                    lsp: o.lsp,
                    json: o.json,
                    terminal: std::io::IsTerminal::is_terminal(&std::io::stderr()),
                    desktop: cfg!(any(windows, target_os = "macos")),
                    var: &|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()),
                }));
    }
}

/// What decides whether a watch opens its viewer unasked
/// ([`opens_by_default`]).
pub struct Opening<'a> {
    /// `--lsp`: the editor opens it (its command, its key).
    pub lsp: bool,
    /// `--json`: a program reads the watch, no person at a desk.
    pub json: bool,
    /// Standard error is a terminal: a person started it there (not an
    /// agent's `session start`, a folder watch's document, a script).
    pub terminal: bool,
    /// macOS or Windows: a desktop is there whenever a person is.
    pub desktop: bool,
    /// Whether an environment variable is set (and not empty).
    pub var: &'a dyn Fn(&str) -> bool,
}

/// Whether a watch opens its viewer in the browser when neither `--open`
/// nor `--no-open` says: where a person started it on a terminal with a
/// display to open it on (macOS, Windows; elsewhere `DISPLAY` or
/// `WAYLAND_DISPLAY`), never over SSH (the browser would open on the far
/// machine, or fail), never for an editor (`--lsp`) or a program
/// (`--json`). Its address is printed either way.
pub fn opens_by_default(o: &Opening) -> bool {
    if o.lsp || o.json || !o.terminal {
        return false;
    }
    if (o.var)("SSH_CONNECTION") || (o.var)("SSH_TTY") {
        return false;
    }
    o.desktop || (o.var)("DISPLAY") || (o.var)("WAYLAND_DISPLAY")
}

/// The command line's options (`args` after the program's name).
pub(crate) fn parse_options(args: &[String]) -> Result<Options, clap::Error> {
    parse(args)
}

/// The command line's options (`args` after the program's name).
fn parse(args: &[String]) -> Result<Options, clap::Error> {
    use clap::{CommandFactory as _, FromArgMatches as _};
    let line = std::iter::once("phitex").chain(args.iter().map(String::as_str));
    // (the help's colours as the rest's: NO_COLOR over CLICOLOR_FORCE)
    let mut cmd = Cli::command();
    if std::env::var_os("NO_COLOR").is_some_and(|x| !x.is_empty()) {
        cmd = cmd.color(ColorChoice::Never);
    }
    let m = cmd.try_get_matches_from(line)?;
    Cli::from_arg_matches(&m).map(Cli::into_options)
}

/// clap's long help (`--help-all`) without the blank lines between the
/// options of a section (clap puts one after every option once any has a
/// long help): a blank line kept only before a line that is not indented
/// (a section's header, the text after the options).
fn compact_help(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::with_capacity(text.len());
    for (k, l) in lines.iter().enumerate() {
        if crate::ui::plain(l).trim().is_empty() {
            let next = lines[k + 1..]
                .iter()
                .map(|n| crate::ui::plain(n))
                .find(|n| !n.trim().is_empty());
            let prev = k.checked_sub(1).map(|j| crate::ui::plain(lines[j]));
            let indented = |t: &str| t.starts_with("  ");
            if next.as_deref().is_some_and(indented) && prev.as_deref().is_some_and(indented) {
                continue;
            }
        }
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// What to build.
#[derive(Clone, Debug)]
pub struct Target {
    /// The main file, as TeX is given it (from the directory the build
    /// runs in).
    pub file: String,
    pub engine: tex::Engine,
    /// How the engine was chosen: "named by --engine", "picked: the
    /// document loads fontspec", "the default for a LaTeX document".
    pub engine_why: String,
    pub output_dir: Option<String>,
    /// Where `output_dir` came from (-o, a .latexmkrc, phitex.toml, the
    /// default).
    pub out_dir_why: String,
    /// Where to copy the PDF after a successful build.
    pub copy_pdf: Option<PathBuf>,
    pub synctex: bool,
    /// Whether `synctex` was asked for or turned off (`--synctex`,
    /// `--no-synctex`, `synctex =`): else a watch that writes the PDF
    /// writes its `.synctex.gz` with it.
    pub synctex_said: bool,
    /// watch: write the files into the folder (`watch-write`).
    pub watch_write: bool,
    /// watch: changes on disk count as accepted (`review-accept-disk`).
    pub review_accept_disk: bool,
    /// Reviewing an agent's edits (`experimental-review`, off by default).
    pub experimental_review: bool,
    /// watch: asked at quit whether to write the PDF (`watch-ask-write`, on by default).
    pub watch_ask_write: bool,
    /// The review mode a watch starts in (`review-mode`: direct, propose).
    pub review_mode: Option<String>,
    /// `\write18` runs commands.
    pub shell_escape: bool,
    /// watch: the editor a double-click opens (`--editor`, `phitex.toml`).
    pub editor: Option<String>,
    /// watch: a program `--open` starts on the output instead of the
    /// browser (`viewer` in `phitex.toml`).
    pub viewer: Option<String>,
    /// The cache's limit (`cache-limit`; none: the default).
    pub cache_limit: Option<u64>,
    /// Whether the build keeps the document's graph in the cache and
    /// starts from the one saved (docs/spec-persisted-graph.md):
    /// `PHITEX_GRAPH` if set, else `graph` (on by default).
    pub graph: bool,
    /// The engine's threads (`threads` in the user's file; none or 0: the default, one
    /// thread), under `-j`.
    pub threads: Option<usize>,
    /// Where TeX's files come from (`--shelf`, `files`; TeX Live by
    /// default).
    pub files: tex::Files,
    /// What reading `phitex.toml` and `.latexmkrc` warned of (unknown
    /// keys, lines not applied).
    pub warnings: Vec<String>,
    /// What the build says before it starts: the main file picked when
    /// none was named, or the document a chapter named is part of.
    pub notes: Vec<String>,
    /// The search paths a `.latexmkrc` set (the job's `inputs`).
    pub inputs: Vec<(String, String)>,
    /// The settings' files read, and those looked for and not there
    /// (absolute): `phitex.toml`, the user's, the `.latexmkrc` files and
    /// those they `do`. A watch resolves its target again when one
    /// changes.
    pub config_files: Vec<PathBuf>,
    /// The main file's length and modification time before it was first
    /// read, and where it is (absolute): a watch reads the file before its
    /// watcher runs, and a write that ends in between is told by no event,
    /// so the watch compares them once it does.
    pub main_read: Option<((u64, std::time::SystemTime), PathBuf)>,
}

impl Target {
    pub fn job(&self) -> String {
        crate::compat::job_of(&self.file)
    }
}

/// Resolve what to build: the command line, then `phitex.toml` (running
/// in its directory), then the file's magic comments. Without a
/// `phitex.toml` the build runs in the main file's directory, as latexmk
/// -cd does.
/// The bytes of the main file its magic comments are looked for in
/// (their twenty lines, [`config::magic_comments`]).
const MAGIC_HEAD: u64 = 1 << 16;

/// The directory phitex was started in (a watch resolves its target
/// again after it entered the build's): where latexmk would be run.
static STARTED_IN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// [`resolve`] again, from the directory phitex was started in (where
/// `o`'s file is named from, and latexmk's rc files are read), as the
/// first time: the target (its job made), and the directory its build
/// runs in. The
/// current directory is left as it was (a watch's session runs on until
/// the next begins there).
pub(crate) fn resolve_again(o: &Options) -> Result<(Target, PathBuf), String> {
    let here = std::env::current_dir().map_err(|e| e.to_string())?;
    if let Some(started) = STARTED_IN.get() {
        std::env::set_current_dir(started)
            .map_err(|e| format!("can't enter {}: {e}", started.display()))?;
    }
    // (its job made there, where its file is named from)
    let t = resolve(o).and_then(|t| job(&t, o).map(|_| t));
    let dir = std::env::current_dir().map_err(|e| e.to_string());
    std::env::set_current_dir(&here).map_err(|e| format!("can't enter {}: {e}", here.display()))?;
    Ok((t?, dir?))
}

pub(crate) fn resolve(o: &Options) -> Result<Target, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let started = STARTED_IN.get_or_init(|| cwd.clone()).clone();
    let found = config::find(&cwd)?;
    let user = config::user()?;
    let (root, cfg, configured) = match (&o.file, found) {
        (None, Some((root, cfg))) => {
            std::env::set_current_dir(&root)
                .map_err(|e| format!("can't enter {}: {e}", root.display()))?;
            (root, cfg, true)
        }
        (Some(_), Some((root, cfg))) if root == cwd => (root, cfg, true),
        _ => (cwd.clone(), config::Config::default(), false),
    };
    // (the project's settings over the user's, key by key; but anything that
    // runs is the user's to allow: a project someone sent can't ask for it)
    // (`inputs`: the project's folders, relative to its phitex.toml, else
    // yours, relative to your file's folder)
    let toml_inputs = match (&cfg.inputs, &user.inputs) {
        (Some(i), _) => Some((i.clone(), root.clone())),
        (None, Some(i)) => config::user_file()
            .and_then(|f| f.parent().map(Path::to_path_buf))
            .map(|d| (i.clone(), d)),
        (None, None) => None,
    };
    let cfg = config::without_permissions(cfg, &root).over(user);
    // (latexmk's rc files, as latexmk run here reads them: the system's,
    // the user's, then this directory's, never a parent's; by default only
    // what helps the build find files applies, the rest is said;
    // `--exact-latexmk` or `latexmk = "exact"` applies the rest too.
    // phitex.toml's `inputs` come first on TEXINPUTS as the rc files see
    // it: a .latexmkrc that sets TEXINPUTS outright is over them)
    let exact = o.exact_latexmk || cfg.latexmk.as_deref() == Some("exact");
    phitex_tex::timeline::lap("target: phitex.toml");
    let start = toml_inputs.map(|(dirs, base)| {
        let base = base.to_string_lossy();
        let mut v: Vec<String> = dirs
            .iter()
            .map(|d| phitex_live::latexmkrc::absolute_elements(d, &base))
            .collect();
        v.push(std::env::var("TEXINPUTS").unwrap_or_default());
        v.join(":")
    });
    let rc = config::latexmkrc(&started, start.as_deref());
    phitex_tex::timeline::lap("target: the .latexmkrc files");
    // (what a change of rereads: the rc files read, those latexmk run here
    // would read if they were there, phitex.toml, the user's)
    let mut config_files: Vec<PathBuf> = rc.read.iter().map(|f| started.join(f)).collect();
    config_files.extend([".latexmkrc", "latexmkrc"].map(|f| started.join(f)));
    config_files.push(if configured {
        root.join(config::FILE)
    } else {
        started.join(config::FILE)
    });
    config_files.extend(config::user_file());
    config_files.sort();
    config_files.dedup();
    let mut inputs = rc.vars.clone();
    if let Some(start) = start
        && rc.var("TEXINPUTS").is_none()
    {
        inputs.push(("TEXINPUTS".into(), start));
    }
    let applied = exact.then(|| rc.exact());
    let copy_pdf = match (&o.copy_pdf, &cfg.copy_pdf) {
        (Some(c), _) => copy_dir(c, &cwd, &cwd),
        (None, Some(c)) => copy_dir(c, &cwd, &root),
        (None, None) => None,
    };
    let mut rc_warnings: Vec<String> = rc.notes.iter().map(ToString::to_string).collect();
    match &applied {
        None => rc_warnings.extend(rc.not_applied(Some("--exact-latexmk"))),
        Some(a) => rc_warnings.extend(a.notes.iter().map(ToString::to_string)),
    }
    // (with --exact-latexmk: a .latexmkrc's engine, output folder, SyncTeX
    // and -shell-escape, each under the command line's own option)
    let rc_engine = applied.as_ref().and_then(|a| a.engine.clone());
    let rc_synctex = applied.as_ref().and_then(|a| a.synctex);
    let rc_out_dir = applied.as_ref().and_then(|a| {
        let (d, at) = a.out_dir.as_ref()?;
        // (a project's folder may be anyone's: outside it, only when you
        // asked on the command line)
        let inside = config::inside(&started, d);
        if !inside && !o.exact_latexmk {
            rc_warnings.push(format!(
                "{at}: $out_dir not applied: it is outside the folder; --exact-latexmk on \
                 the command line applies it"
            ));
            return None;
        }
        Some(started.join(d).to_string_lossy().into_owned())
    });
    let rc_shell_escape = match applied.as_ref().and_then(|a| a.shell_escape.clone()) {
        Some((true, at)) if !o.exact_latexmk => {
            rc_warnings.push(format!(
                "{at}: -shell-escape not applied: a .latexmkrc may be anyone's; \
                 --exact-latexmk on the command line (or --shell-escape) applies it"
            ));
            false
        }
        Some((on, _)) => on,
        None => false,
    };
    // (`@default_files` names the main file when nothing else does: a
    // phitex.toml's `main` is a file named, as one on the command line)
    let from_rc = rc
        .default_files
        .as_ref()
        .and_then(|(files, at)| {
            let first = files.first()?;
            if files.len() > 1 {
                rc_warnings.push(format!(
                    "{at}: @default_files names {} files: phitex builds the first, {first} \
                     (latexmk builds each)",
                    files.len()
                ));
            }
            // (latexmk's are the directory it runs in's)
            let p = started.join(first);
            Some(if started == cwd {
                first.clone()
            } else {
                p.to_string_lossy().into_owned()
            })
        })
        .filter(|_| o.file.is_none() && cfg.main.is_none());
    // (what the build says before it starts: the main file it picked)
    let mut notes = Vec::new();
    let named_file = o.file.clone().or_else(|| cfg.main.clone()).or(from_rc);
    let given = o.file.is_some();
    let mut file = if let Some(f) = named_file {
        f
    } else {
        // (nothing names it: the one .tex file here with a \documentclass,
        // as the editors pick it; several, named by the user)
        let here = std::env::current_dir().map_err(|e| e.to_string())?;
        let verb = match o.command {
            Some(Command::Watch) => "watch",
            Some(Command::Clean) => "clean",
            _ => "build",
        };
        let f = pick_main(&here, verb)?;
        notes.push(format!(
            "no file named: building {f}, the one .tex file here with a \\documentclass"
        ));
        f
    };
    // (the magic comments are in the first lines: the whole file is read
    // only when no engine is named and its text decides)
    let read = |f: &str, whole: bool| {
        let open = |p: &str| -> std::io::Result<Vec<u8>> {
            if whole {
                return std::fs::read(p);
            }
            let mut b = Vec::new();
            std::io::Read::read_to_end(
                &mut std::io::Read::take(std::fs::File::open(p)?, MAGIC_HEAD),
                &mut b,
            )?;
            // (a head without its twenty whole lines: the whole file)
            if b.len() as u64 == MAGIC_HEAD && b.split(|&c| c == b'\n').nth(20).is_none() {
                return std::fs::read(p);
            }
            Ok(b)
        };
        open(f)
            .or_else(|_| open(&format!("{f}.tex")))
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map_err(|e| format!("can't read {f}: {e}"))
    };
    // (the main file's length and time as it was before it was read: a
    // watch compares them once its watcher runs, `Target::main_read`)
    let read_at = |f: &str| {
        let p = [PathBuf::from(f), PathBuf::from(format!("{f}.tex"))]
            .into_iter()
            .find(|p| p.is_file())
            .and_then(|p| std::path::absolute(p).ok())?;
        Some((stamp(&p)?, p))
    };
    let mut main_read = read_at(&file);
    let mut text = read(&file, false)?;
    let (mut program, root_comment) = config::magic_comments(&text);
    if let Some(r) = root_comment {
        let dir = Path::new(&file).parent().unwrap_or(Path::new(""));
        file = dir.join(r).to_string_lossy().into_owned();
        main_read = read_at(&file);
        text = read(&file, false)?;
        program = config::magic_comments(&text).0.or(program);
    } else if given && let Some(main) = main_of_part(&file, &text) {
        // (a chapter named, no document of its own: the document that
        // inputs it built, said; never the chapter alone as plain TeX)
        let at = std::env::current_dir()
            .ok()
            .and_then(|d| d.canonicalize().ok())
            .and_then(|d| main.strip_prefix(d).ok().map(Path::to_path_buf))
            .unwrap_or_else(|| main.clone());
        let shown = |p: &Path| {
            p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        };
        notes.push(format!(
            "{} is part of {}: building {}",
            shown(Path::new(&file)),
            shown(&main),
            at.display()
        ));
        file = at.to_string_lossy().into_owned();
        main_read = read_at(&file);
        text = read(&file, false)?;
        program = config::magic_comments(&text).0;
    }
    phitex_tex::timeline::lap("target: the main file's head");
    // (where the engine was named, for an error that says which to fix)
    let named = o
        .engine
        .clone()
        .map(|e| (e, "--engine".to_owned()))
        .or(rc_engine.map(|e| (e, "the .latexmkrc's $pdf_mode".to_owned())))
        .or(cfg.engine.map(|e| {
            (
                e,
                "engine in phitex.toml (yours or the project's)".to_owned(),
            )
        }))
        .or(program.map(|e| (e, format!("{file}'s % !TEX program"))));
    let engine_why;
    let mut engine = if let Some((e, at)) = named {
        engine_why = format!("named by {at}");
        tex::engine(&e).map_err(|err| format!("{err} (from {at})"))?
    } else {
        // (the main file, the files it inputs by name, and the classes and
        // packages of those beside them: a file that inputs a LaTeX
        // document is one, a second edition's main file setting a switch
        // before its first's; a thesis class may load fontspec)
        let dir = Path::new(&file)
            .parent()
            .unwrap_or(Path::new(""))
            .to_path_buf();
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let main = read(&file, true)?;
        let mut texts: Vec<String> = config::braced_inputs(&main)
            .into_iter()
            .filter_map(|name| read(&at(name), true).ok())
            .collect();
        texts.insert(0, main);
        let own: Vec<String> = texts
            .iter()
            .flat_map(|t| config::packages(t))
            .flat_map(|n| [format!("{n}.cls"), format!("{n}.sty")])
            .collect();
        for f in own {
            if let Ok(t) = std::fs::read(at(&f)) {
                texts.push(String::from_utf8_lossy(&t).into_owned());
            }
        }
        let latex = texts
            .iter()
            .any(|t| config::default_engine(t) == "pdflatex");
        let native = texts.iter().find_map(|t| config::native_engine(t));
        if let Some((n, why)) = native {
            let e = config::native_program(n, latex);
            engine_why = format!("picked: the document {why}");
            if n == "luatex" {
                return Err(format!(
                    "{file} needs {} (it {why}), which PhiTeX does not support yet: it runs \
                         pdflatex and xelatex (and latex, pdftex, xetex, etex, tex); if the document \
                         runs under one of those too, name it (--engine xelatex, or `% !TEX program = xelatex`)",
                    if latex { "LuaLaTeX" } else { "LuaTeX" }
                ));
            }
            tex::engine(e).map_err(|err| {
                format!(
                    "{file} needs {e} (it {why}): {err}; if it runs under pdflatex too, \
                         name that engine (--engine pdflatex, or `% !TEX program = pdflatex`)"
                )
            })?
        } else {
            engine_why = if latex {
                "the default for a LaTeX document".to_owned()
            } else {
                "the default for a plain TeX document".to_owned()
            };
            tex::engine(if latex { "pdflatex" } else { "pdftex" })?
        }
    };
    phitex_tex::timeline::lap("target: the engine");
    if let Some(out) = o.output {
        engine = engine.with_output(out)?;
    }
    let out_dir_why = if o.output_dir.is_some() {
        "-o".to_owned()
    } else if rc_out_dir.is_some() {
        applied
            .as_ref()
            .and_then(|a| a.out_dir.as_ref())
            .map_or_else(
                || "a .latexmkrc's $out_dir".to_owned(),
                |(_, at)| format!("$out_dir in {at}"),
            )
    } else if cfg.output_dir.is_some() {
        "output-dir in phitex.toml".to_owned()
    } else {
        "the default: beside the main file".to_owned()
    };
    let mut output_dir = o.output_dir.clone().or(rc_out_dir).or(cfg.output_dir);
    if !configured
        && let Some(dir) = Path::new(&file)
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
    {
        let dir = dir.to_path_buf();
        output_dir = output_dir.map(|d| cwd.join(d).to_string_lossy().into_owned());
        std::env::set_current_dir(&dir)
            .map_err(|e| format!("can't enter {}: {e}", dir.display()))?;
        file = Path::new(&file)
            .file_name()
            .map_or(file.clone(), |f| f.to_string_lossy().into_owned());
    }
    // (a phitex.toml's build runs in its folder: the main file by its path
    // from there, however it was named. The rest of phitex names the
    // project's files so; an absolute one, joined to a folder of its own
    // to write a copy, was the user's file, issue #81)
    if configured {
        file = crate::dirs::from_root(&root, &file);
    }
    let files = match (o.files, &cfg.files) {
        (Some(f), _) => f,
        (None, Some(f)) => tex::Files::of(f)?,
        (None, None) => tex::Files::TexLive,
    };
    // (TeX Live asked for, none here: said, with the way to Shelf; never
    // a switch to it on our own, one source a run)
    // (`clean` reads no TeX file: it needs none)
    // (its `ls-R` databases as the cache keeps them, as the session's: not
    // parsed for this question alone, 13 ms)
    phitex_kpse::set_db_cache(Some(tex::cache_dir().join("kpse")));
    if files == tex::Files::TexLive && o.command != Some(Command::Clean) && !tex::has_texlive() {
        return Err(
            "no TeX Live found on this machine (kpathsea finds no texmf.cnf); \
             PhiTeX can fetch TeX's files from Shelf instead: phitex config files shelf \
             (or --shelf for this run)"
                .to_owned(),
        );
    }
    phitex_tex::timeline::lap("target: whether TeX Live is there");
    Ok(Target {
        file,
        engine,
        engine_why,
        output_dir,
        out_dir_why,
        copy_pdf,
        // (off unless asked for: the pages' glyph origins it is made
        // from cost the build a little)
        synctex: o.synctex.or(rc_synctex).or(cfg.synctex).unwrap_or(false),
        synctex_said: o.synctex.or(rc_synctex).or(cfg.synctex).is_some(),
        watch_write: cfg.watch_write.unwrap_or(false),
        review_accept_disk: cfg.review_accept_disk.unwrap_or(false),
        experimental_review: cfg.experimental_review.unwrap_or(false),
        watch_ask_write: cfg.watch_ask_write.unwrap_or(true),
        review_mode: cfg.review_mode.clone(),
        shell_escape: o.shell_escape || rc_shell_escape || cfg.shell_escape.unwrap_or(false),
        editor: o.editor.clone().or(cfg.editor),
        viewer: cfg.viewer,
        cache_limit: cfg.cache_limit,
        graph: phitex_live::graph::env().unwrap_or(cfg.graph.unwrap_or(true)),
        threads: cfg.threads.filter(|&n| n > 0),
        files,
        warnings: [cfg.warnings, rc_warnings].concat(),
        notes,
        inputs,
        config_files,
        main_read,
    })
}

/// The `.tex` files in `dir` with a `\documentclass`, sorted.
pub(crate) fn documents_in(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            // (a regular file only: a FIFO or a device named `.tex` would
            // block its read for ever; a link that leads nowhere is none)
            n.ends_with(".tex")
                && dir.join(n).is_file()
                && std::fs::read(dir.join(n))
                    .is_ok_and(|b| config::is_document(&String::from_utf8_lossy(&b)))
        })
        .collect();
    found.sort();
    found
}

/// The main file when nothing names one: the one `.tex` file in `dir`
/// with a `\documentclass`. None or several: an error that says how to
/// name it (`verb`: the command, `phitex VERB FILE`).
fn pick_main(dir: &Path, verb: &str) -> Result<String, String> {
    let mut found = documents_in(dir);
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(format!(
            "no file named, and no .tex file here has a \\documentclass: name the main file \
             (phitex {verb} paper.tex), or put `main = \"paper.tex\"` in a phitex.toml"
        )),
        _ => Err(format!(
            "no file named, and {} .tex files here have a \\documentclass: {}. Name one: \
             phitex {verb} {} (or put `main = \"{}\"` in a phitex.toml)",
            found.len(),
            found.join(", "),
            found[0],
            found[0]
        )),
    }
}

/// The document that inputs `file` when `file` (its text `text`) has no
/// `\documentclass` of its own: a chapter `\include`d or `\input` by a
/// `.tex` file beside it or above ([`crate::lsp::includer`]). None: a
/// document of its own (or plain TeX no LaTeX document inputs).
fn main_of_part(file: &str, text: &str) -> Option<PathBuf> {
    if config::is_document(text) {
        return None;
    }
    let p = [PathBuf::from(file), PathBuf::from(format!("{file}.tex"))]
        .into_iter()
        .find(|p| p.is_file())?;
    crate::lsp::includer(&p)
}

/// A file's length and modification time (none: not there), as a watch
/// compares them ([`Target::main_read`]).
pub fn stamp(p: &Path) -> Option<(u64, std::time::SystemTime)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

fn copy_dir(c: &config::CopyPdf, cwd: &Path, base: &Path) -> Option<PathBuf> {
    match c {
        config::CopyPdf::Off => None,
        config::CopyPdf::Invocation => Some(cwd.to_path_buf()),
        config::CopyPdf::Dir(d) => Some(base.join(d)),
    }
}

/// The session job for target `t`.
pub fn job(t: &Target, o: &Options) -> Result<Job, String> {
    let path = crate::compat::find_main(&t.file).ok_or_else(|| format!("can't find {}", t.file))?;
    Ok(Job {
        engine: t.engine,
        ini: o.ini,
        etex: o.etex,
        file: t.file.clone(),
        path,
        jobname: t.job(),
        out_dir: t
            .output_dir
            .as_ref()
            .map_or_else(|| PathBuf::from("."), PathBuf::from),
        // (batch mode, as the oracles run: the CLI shows the errors itself)
        threads: o.threads.or(t.threads),
        spec: o.spec.clone(),
        wait_long: o.wait_long,
        node_records: o.node_records,
        synctex: t.synctex,
        recorder: false,
        shell_escape: t.shell_escape,
        pdf_date: session::pdf_date(&t.engine),
        // (the files the job reads back, .aux and .toc, to their fixpoint)
        fixpoint: true,
        cache_limit: t.cache_limit,
        // (every watch: editors may attach to any, `attach.rs`, and its
        // terminal says an edit's errors at their places too)
        edit_diagnostics: o.diagnostics || o.view || o.lsp || o.command == Some(Command::Watch),
        origins: o.view || o.lsp,
        inputs: t.inputs.clone(),
    })
}

/// What the spinner says is built: `pdflatex paper.tex`.
pub fn what(t: &Target, job: &Job) -> String {
    if job.ini {
        format!("{} (ini)", t.file)
    } else {
        format!("{} {}", t.engine.name, t.file)
    }
}

/// What a build did, for the terminal: each run (verbose), the tools, the
/// errors as reports, the warnings, the result line.
/// With `summary`, the `build` event and the result line too (a watch
/// prints its own).
pub fn report(
    t: &Target,
    s: &Session,
    r: &Report,
    wrote: Option<&Path>,
    o: &Options,
    ui: &Ui,
    summary: bool,
) {
    let st = ui.st;
    let job = &s.job;
    let verbose = o.verbose.max(ui.verbose);
    // (-v: each pass over the document, in a reader's words; -vv: the
    // engine's own counters and tables too)
    if verbose > 0 {
        for (k, run) in r.runs.iter().enumerate() {
            let engine = if verbose > 1 {
                format!(
                    ", {} nodes{}",
                    run.commands_run,
                    run.parallel().map(|p| format!(", {p}")).unwrap_or_default()
                )
            } else {
                String::new()
            };
            ui.line(&st.dim(&format!(
                "  pass {}: {} ({}){engine}",
                k + 1,
                ms(run.wall),
                crate::ui::said_why(&run.why),
            )));
        }
    }
    if verbose > 1 {
        for n in &r.notes {
            ui.line(&st.dim(&format!("  {n}")));
        }
    }
    if let (Some(d), true) = (&r.internal, verbose > 1) {
        ui.line(&st.dim(&format!("  the engine's details: {d}")));
    }
    let log = job.out_dir.join(format!("{}.log", job.jobname));
    let text = r.log_text();
    // (the engine's failures — a deadline, no fixpoint, an evaluation
    // error — each on its own line first: the result is not the
    // document's, whatever TeX's errors and pages say)
    for f in r
        .out
        .errors
        .iter()
        .filter(|e| !phitex_live::session::transcript_error(e))
    {
        ui.error(f);
    }
    phitex_tex::timeline::lap("report: the log's text");
    // (the engine's places when it gave them, else the transcript's)
    let placed = crate::problems::rendered(s, r, false, st.color, o.verbose > 0 || ui.verbose > 0);
    if placed.is_empty() {
        crate::problems::show(ui, &r.out.errors, &text, &t.file);
    } else {
        let max = if o.verbose > 0 || ui.verbose > 0 {
            100
        } else {
            10
        };
        for p in placed.iter().take(max) {
            ui.line(p);
        }
    }
    if r.out.errors.len() > 10 && o.verbose == 0 {
        ui.line(&format!(
            "  … {} errors in all (-v shows more; the log: {})",
            r.out.errors.len(),
            log.display()
        ));
    }
    for w in &r.warnings {
        ui.warning(w);
    }
    // (the engine's own checks, never the document's problems: -v)
    if o.verbose > 0 || ui.verbose > 0 {
        for d in r
            .diagnostics
            .iter()
            .filter(|d| d.severity == phitex_tex::Severity::Diagnostic)
        {
            ui.line(&st.dim(&format!(
                "  the engine's check: {}:{}: {}",
                d.file.trim_start_matches("./"),
                d.line,
                d.message
            )));
        }
    }
    phitex_tex::timeline::lap("report: the errors rendered");
    // (the problems as `phitex session problems` has them: the engine's,
    // each at its file and line, one count for both)
    let problems = phitex_live::watch::diagnostics(s, r, &log.display().to_string());
    phitex_tex::timeline::lap("report: the problems placed");
    let warned: Vec<&Value> = problems
        .iter()
        .filter(|p| p["severity"] == "warning")
        .collect();
    let warnings = warned.len();
    let run = r.runs.last().cloned().unwrap_or_default();
    if summary {
        let listed: Vec<Value> = problems
            .iter()
            .filter(|p| p["severity"] == "warning" || p["severity"] == "error")
            .map(|p| {
                json!({"file": p["file"].as_str().map(|f| f.trim_start_matches("./")),
                       "line": p["line"], "kind": p["kind"], "message": p["message"]})
            })
            .collect();
        ui.event(&json!({
        "event": "build",
        "why": run.why,
        "ok": r.out.errors.is_empty(),
        "output": wrote.map(|p| p.display().to_string()),
        "pages": r.pages(),
        "wall_ms": r.wall.as_secs_f64() * 1e3,
        "nodes_run": run.commands_run,
        "rounds": run.rounds,
        "errors": r.out.errors,
        "warnings": warnings,
        "problems": listed,
        "diagnostics": r.engine_diagnostics(),
        "engine_warnings": r.warnings,
        "log": log.display().to_string(),
        }));
    }
    // (the warnings a line each, `file:line: message`: the first
    // WARNINGS_SHOWN, -v every one)
    if !warned.is_empty() && !o.quiet {
        let all = o.verbose > 0 || ui.verbose > 0;
        let shown = if all { warned.len() } else { WARNINGS_SHOWN };
        for p in warned.iter().take(shown) {
            ui.line(&warning_line(p, st));
        }
        if warned.len() > shown {
            ui.line(&st.dim(&format!(
                "  … {} more warnings (-v lists them all; the log: {})",
                warned.len() - shown,
                log.display()
            )));
        }
        // (the layout's: what to look at, by its labels where it has them)
        let layout: Vec<&Value> = warned
            .iter()
            .copied()
            .filter(|p| {
                p["kind"] == "overfull"
                    || p["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("float specifier changed"))
            })
            .collect();
        if !layout.is_empty() {
            let labels = layout_labels(s, &layout);
            phitex_tex::timeline::lap("report: the layout's labels");
            ui.line(&st.dim(&if labels.is_empty() {
                format!(
                    "  see the pages: phitex png {} --page N draws one as a PNG",
                    t.file
                )
            } else {
                format!(
                    "  check: phitex png {}{}",
                    t.file,
                    labels.iter().fold(String::new(), |mut o, l| {
                        o.push_str(" --label ");
                        o.push_str(l);
                        o
                    })
                )
            }));
        }
    }
    if !summary {
        return;
    }
    ui.result(&crate::ui::Outcome {
        output: wrote,
        file: &t.file,
        pages: r.pages(),
        bytes: r.main_output().map(|(_, b)| b.len()),
        wall: r.wall,
        errors: r.out.errors.len(),
        warnings,
        diagnostics: r.engine_diagnostics(),
        runs: r.runs.len(),
        engine: (!job.ini).then_some(t.engine.name),
    });
}

/// The labels of what the layout warnings `layout` are about: for a box
/// too wide (`file:line`), the innermost environment around that line
/// with a `\label` (a table, a figure, an equation); for a float moved
/// (`h` changed to `ht`, its file alone), the floats of that file placed
/// `[h]`. In their order, each once.
fn layout_labels(s: &Session, layout: &[&Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // (each file read and looked through once, not once a warning)
    let mut files: BTreeMap<&str, Option<(String, Vec<Env>)>> = BTreeMap::new();
    for p in layout {
        let Some(file) = p["file"].as_str() else {
            continue;
        };
        let read = files.entry(file).or_insert_with(|| {
            let text = String::from_utf8_lossy(&s.source(file)?).into_owned();
            let envs = environments(&text);
            Some((text, envs))
        });
        let Some((text, envs)) = read else {
            continue;
        };
        let found: Vec<String> = match p["line"].as_u64() {
            Some(line) => {
                let at = text
                    .split_inclusive('\n')
                    .take(usize::try_from(line).unwrap_or(1).saturating_sub(1))
                    .map(str::len)
                    .sum::<usize>();
                envs.iter()
                    .filter(|e| e.begin <= at && at < e.end && e.label.is_some())
                    .min_by_key(|e| e.end - e.begin)
                    .and_then(|e| e.label.clone())
                    .into_iter()
                    .collect()
            }
            None => envs
                .iter()
                .filter(|e| {
                    ["figure", "table", "figure*", "table*"].contains(&e.name.as_str())
                        && text[e.begin..]
                            .split_once('}')
                            .is_some_and(|(_, r)| r.starts_with("[h]"))
                })
                .filter_map(|e| e.label.clone())
                .collect(),
        };
        for l in found {
            if !out.contains(&l) {
                out.push(l);
            }
        }
    }
    out
}

/// An environment of a source text ([`environments`]).
struct Env {
    name: String,
    /// Its `\begin`'s first byte and its `\end`'s last byte past.
    begin: usize,
    end: usize,
    /// Its `\label`: the first in it that no environment inside it holds.
    label: Option<String>,
}

/// The environments of `text`, comments skipped, each with its label.
fn environments(text: &str) -> Vec<Env> {
    let mut out: Vec<Env> = Vec::new();
    let mut open: Vec<(String, usize)> = Vec::new();
    let b = text.as_bytes();
    let mut i = 0;
    // (only a `%` or a backslash begins anything)
    while let Some(k) = text[i..].find(['%', '\\']) {
        i += k;
        if b[i] == b'%' && (i == 0 || b[i - 1] != b'\\') {
            i = text[i..].find('\n').map_or(b.len(), |k| i + k);
            continue;
        }
        let rest = &text[i..];
        let name = |r: &str| r.split_once('}').map(|(n, _)| n.to_owned());
        if let Some(n) = rest.strip_prefix("\\begin{").and_then(name) {
            open.push((n, i));
        } else if let Some(n) = rest.strip_prefix("\\end{").and_then(name)
            && let Some(k) = open.iter().rposition(|(o, _)| *o == n)
        {
            let (n, begin) = open.remove(k);
            open.truncate(k);
            let end = i + "\\end{".len() + n.len() + 1;
            out.push(Env {
                name: n,
                begin,
                end,
                label: None,
            });
        }
        i += 1;
    }
    let labels: Vec<(usize, String)> = text
        .match_indices("\\label{")
        .filter_map(|(k, _)| {
            text[k + 7..]
                .split_once('}')
                .map(|(l, _)| (k, l.to_owned()))
        })
        .collect();
    let spans: Vec<(usize, usize)> = out.iter().map(|e| (e.begin, e.end)).collect();
    for e in &mut out {
        // (a label inside an inner environment is that one's)
        e.label = labels
            .iter()
            .find(|(k, _)| {
                e.begin < *k
                    && *k < e.end
                    && !spans
                        .iter()
                        .any(|&(a, z)| e.begin < a && z < e.end && a < *k && *k < z)
            })
            .map(|(_, l)| l.clone());
    }
    out
}

/// How many warnings `build` lists (`-v`: every one).
const WARNINGS_SHOWN: usize = 20;

/// A warning as `build` lists it, as `phitex session problems` does:
/// `file:line: message` (its first line; a warning TeX gives no line,
/// `file: message`).
fn warning_line(p: &Value, st: crate::ui::Style) -> String {
    let file = p["file"].as_str().unwrap_or("").trim_start_matches("./");
    let place = match (file, p["line"].as_u64()) {
        ("", _) => String::new(),
        (f, Some(l)) => format!("{f}:{l}: "),
        (f, None) => format!("{f}: "),
    };
    let m = p["message"].as_str().unwrap_or("");
    format!("{place}{}", st.yellow(m.lines().next().unwrap_or("")))
}

/// Copy the written PDF into `dir`.
fn copy_pdf(main: &Path, dir: &Path, ui: &Ui) {
    if main.extension().is_none_or(|e| e != "pdf") {
        return;
    }
    let Some(name) = main.file_name() else { return };
    let to = dir.join(name);
    if let Err(e) = std::fs::copy(main, &to) {
        ui.warning(&format!("can't copy the PDF to {}: {e}", to.display()));
    }
}

/// `phitex build`: one session to the fixpoint. The exit status.
fn build(t: &Target, o: &Options, ui: &Ui) -> i32 {
    let job = match job(t, o) {
        Ok(j) => j,
        Err(e) => {
            ui.error(&e);
            return crate::EXIT_USAGE;
        }
    };
    for n in session::waiting_notes(&job) {
        ui.line(&format!("{}: {n}", ui.st.yellow("note")));
        ui.event(&json!({"event": "note", "message": n}));
    }
    let status = Arc::new(Status::default());
    let spin = ui.spin(what(t, &job), status.clone());
    phitex_tex::timeline::lap("cli: the job, the spinner");
    let starts = t.graph && starts_asked(job.threads);
    let mut s = match Session::new(job, t.files, status.clone(), &mut |n: &str| ui.note(n)) {
        Ok(s) => s,
        Err(e) => {
            spin.done();
            ui.error(&e);
            return crate::EXIT_INTERNAL;
        }
    };
    s.keep_graphs(t.graph);
    s.keep_starts(starts);
    s.one_build = true;
    // (a package that could not be had, `--shelf`: said)
    {
        let ui = std::sync::Mutex::new(ui.clone());
        s.status().meter().on_unreachable(Box::new(move |why| {
            ui.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .warning(why);
        }));
    }
    let r = match crate::ui::catch(|| s.build()) {
        Ok(r) => r,
        Err(m) => {
            spin.done();
            ui.failed("the build", &m);
            return crate::EXIT_INTERNAL;
        }
    };
    spin.built(r.pages(), &r.out.pages_changed);
    status.set("writing the outputs");
    phitex_tex::timeline::lap("cli: the build returned");
    // (no page shipped: no PDF file written, the last one kept; pdfTeX's
    // file of no bytes, hyperref's opened at read time, is no output)
    let main = match s.write(&r, r.pages() > 0) {
        Ok(w) => w.main,
        Err(e) => {
            spin.done();
            ui.error(&e);
            return crate::EXIT_INTERNAL;
        }
    };
    spin.done();
    phitex_tex::timeline::lap("cli: the spinner stopped");
    report(t, &s, &r, main.as_deref(), o, ui, true);
    phitex_tex::timeline::lap("cli: the report");
    if let (Some(m), Some(d), true) = (&main, &t.copy_pdf, r.out.errors.is_empty()) {
        copy_pdf(m, d, ui);
    }
    // (the records the build changed, stored once it is done: by a worker
    // of `build_detached` once it has said so, below)
    // (a worker whose settings keep no graph leaves nothing to do after its
    // caller has gone, and ends as any build does)
    let worker = std::env::var_os(GRAPH_DONE).filter(|_| t.graph);
    if worker.is_none() {
        s.flush_records();
        phitex_tex::timeline::lap("cli: the records stored");
    }
    // (the persisted graph's load, or why not)
    graph_notes(&s, o, ui);
    // (observe, docs/spec-persisted-graph.md §9: an edit with nothing
    // changed in this process, then the persisted graph's probe; the
    // bytes to the file the variable names)
    if let Some(dest) = std::env::var_os("PHITEX_PERSIST_PROBE") {
        for k in 0..3 {
            let t0 = std::time::Instant::now();
            let r2 = s.build();
            let wall = t0.elapsed();
            let runs: u64 = s.runs_by_op().iter().map(|(_, n)| *n).sum();
            eprintln!(
                "persist-probe: in-process edit with nothing changed #{k}: {:.2} ms, runs {runs}, pages {}",
                wall.as_secs_f64() * 1e3,
                r2.pages()
            );
        }
        if let Some((line, bytes)) = s.persist_probe() {
            eprintln!("{line}");
            if dest != "1" {
                let t0 = std::time::Instant::now();
                let _ = std::fs::write(&dest, &bytes);
                eprintln!(
                    "persist-probe: written {} B in {:.2} ms",
                    bytes.len(),
                    t0.elapsed().as_secs_f64() * 1e3
                );
            }
        }
    }
    cache_summary(t, ui);
    phitex_tex::timeline::lap("cli: the cache's summary");
    if let Some(full) = o.report {
        let mut a = crate::report::Report::new(t, o, full);
        a.build(&s, &r, "clean build", &r.log_text());
        match a.write(&s, t) {
            Ok(p) => ui.line(&format!(
                "report: {} · file an issue: {}",
                p.display(),
                crate::report::ISSUES
            )),
            Err(e) => ui.warning(&format!("the report: {e}")),
        }
    }
    if !o.lsp && !o.json && !o.quiet {
        crate::upgrade::check(ui);
    }
    if r.out.errors.is_empty() {
        crate::star::built(Path::new(&t.file), ui, o.lsp);
    }
    // (the engine's own failure, not the document's errors: 3)
    let code = if r
        .out
        .errors
        .iter()
        .any(|e| !phitex_live::session::transcript_error(e))
    {
        crate::EXIT_INTERNAL
    } else {
        i32::from(!r.out.errors.is_empty())
    };
    // (the persisted graph, `PHITEX_GRAPH`, docs/spec-persisted-graph.md
    // step 3: saved after everything is said; a worker of `build_detached`
    // tells the process waiting for it first, holding the file so that
    // the next load waits for the save)
    if let Some(done) = worker {
        let held = s.lock_graph();
        done_with(Path::new(&done), code);
        phitex_tex::timeline::lap("cli: the exit status told");
        s.flush_records();
        let _ = s.save_graph_locked();
        drop(held);
        s.flush_runs(&|| false);
        let _ = s.save_starts();
    } else {
        let _ = s.save_graph();
        // (a build that waits for its save waits for these too; one that
        // keeps no graph has no moment that is not its caller's: none)
        if t.graph {
            s.flush_runs(&|| false);
            let _ = s.save_starts();
        }
        phitex_tex::timeline::lap("cli: the graph saved");
        graph_notes(&s, o, ui);
    }
    // (the process exits next: the session's engine and tables, hundreds
    // of megabytes, are left to it instead of freed one by one)
    std::mem::forget(s);
    std::mem::forget(r);
    phitex_tex::timeline::end("cold build");
    code
}

/// The variable a worker of [`build_detached`] is given: the file it
/// writes its exit status to once its outputs are written and its
/// report said.
const GRAPH_DONE: &str = "PHITEX_GRAPH_DONE";

/// `phitex build`, where its graph may be kept (the default, `graph` in
/// `phitex.toml`, which the worker reads;
/// docs/spec-persisted-graph.md §6: the save off the build's wall): the
/// build in a worker, this program again with the same arguments and
/// [`GRAPH_DONE`] (its terminal this one's), which saves the graph after
/// it has told its exit status; this process exits with that status at
/// once, or as the worker ends where it keeps no graph. None: no worker
/// could be started (the build runs here).
fn build_detached() -> Option<i32> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let done = std::env::temp_dir().join(format!("phitex-graph-{}-{nanos:x}", std::process::id()));
    let mut cmd = std::process::Command::new(std::env::current_exe().ok()?);
    let mut child = cmd
        .args(std::env::args_os().skip(1))
        .env(GRAPH_DONE, &done)
        .spawn()
        .ok()?;
    let code = loop {
        if let Ok(t) = std::fs::read_to_string(&done)
            && let Ok(c) = t.trim().parse::<i32>()
        {
            break c;
        }
        match child.try_wait() {
            Ok(Some(st)) => {
                // (its word written as it ended)
                if let Some(c) = std::fs::read_to_string(&done)
                    .ok()
                    .and_then(|t| t.trim().parse::<i32>().ok())
                {
                    break c;
                }
                break st.code().unwrap_or(crate::EXIT_INTERNAL);
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(2)),
            Err(_) => break crate::EXIT_INTERNAL,
        }
    };
    let _ = std::fs::remove_file(&done);
    Some(code)
}

/// A worker's word to [`build_detached`]: its exit status, written whole.
fn done_with(done: &Path, code: i32) {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    let tmp = done.with_extension("tmp");
    if std::fs::write(&tmp, code.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, done);
    }
}

/// The persisted graph's lines since last told (loaded, or why not;
/// saved): with `-v`, and as `graph` events.
pub fn graph_notes(s: &Session, o: &Options, ui: &Ui) {
    for n in s.graph_notes() {
        if o.verbose.max(ui.verbose) > 0 {
            ui.line(&ui.st.dim(&format!("  {n}")));
        }
        ui.event(&json!({"event": "graph", "message": n}));
    }
}

/// The files a build of job `job` writes (`clean`).
const CLEAN: &[&str] = &[
    "pdf",
    "dvi",
    "xdv",
    "log",
    "fls",
    "synctex.gz",
    "aux",
    "toc",
    "lof",
    "lot",
    "out",
    "bbl",
    "blg",
    "idx",
    "ind",
    "ilg",
    "nav",
    "snm",
    "vrb",
    "bcf",
    "run.xml",
    "glo",
    "gls",
    "glg",
    "loa",
    "thm",
];

/// The cache's line (dim; with -v, or the cache past 80% of its limit)
/// and `cache` event: after a build, and when a watch ends.
pub fn cache_summary(t: &Target, ui: &Ui) {
    match crate::cache::Cache::open(t.cache_limit) {
        Ok(c) => {
            let full = c.limit > 0 && c.usage() > c.limit / 5 * 4;
            if !ui.quiet && (ui.verbose > 0 || full) {
                let (text, on) = c.summary();
                let st = ui.st;
                if on {
                    ui.line(&format!(
                        "{}{}{}",
                        st.dim(&format!("{text} · run ")),
                        st.cyan(crate::cache::Cache::EMPTY_IT),
                        st.dim(" to empty it")
                    ));
                } else {
                    ui.line(&st.dim(&text));
                }
            }
            ui.event(&json!({
                "event": "cache",
                "dir": c.dir.display().to_string(),
                "bytes": c.usage(),
                "limit": c.limit,
            }));
        }
        Err(e) => ui.warning(&e),
    }
}

/// `phitex clean`: the document's outputs and its part of the cache;
/// `dry`: said, not removed.
fn clean(t: &Target, ui: &Ui, dry: bool) -> i32 {
    let dir = t
        .output_dir
        .as_ref()
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    let there: Vec<PathBuf> = CLEAN
        .iter()
        .map(|ext| dir.join(format!("{}.{ext}", t.job())))
        .filter(|p| p.is_file())
        .collect();
    let cache = crate::cache::Cache::open(t.cache_limit);
    let st = ui.st;
    if dry {
        for p in &there {
            ui.line(&format!("{} {}", st.dim("would remove"), p.display()));
        }
        let held = cache
            .as_ref()
            .map_or(0, |c| c.doc_bytes(Path::new(&t.file)));
        ui.line(&format!(
            "{} {} of cache {}",
            st.dim("would remove"),
            crate::cache::size(held),
            st.dim(&format!("({}'s)", t.file))
        ));
        ui.line(&format!(
            "{} {} {}",
            st.dim("nothing removed: run"),
            st.cyan(&format!("phitex clean {}", t.file)),
            st.dim("to remove them")
        ));
        ui.event(&json!({"event": "clean", "dry_run": true, "files": there.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(), "cache_bytes": held}));
        return 0;
    }
    let n = there
        .iter()
        .filter(|p| std::fs::remove_file(p).is_ok())
        .count();
    let freed = match cache {
        Ok(c) => c.clear_doc(Path::new(&t.file)).unwrap_or_else(|e| {
            ui.warning(&format!("the document's cache: {e}"));
            0
        }),
        Err(e) => {
            ui.warning(&e);
            0
        }
    };
    ui.line(&st.green(&format!(
        "removed {n} file{} and {} of cache",
        if n == 1 { "" } else { "s" },
        crate::cache::size(freed)
    )));
    ui.event(&json!({"event": "clean", "removed": n, "cache_bytes": freed}));
    0
}

/// A bare `phitex clean` (no file, no `--all`): nothing removed; the
/// cache's status and what each form of the command removes, `main` the
/// project's main file where its phitex.toml names one.
fn clean_status(ui: &Ui, main: Option<&str>) -> ! {
    let st = ui.st;
    match crate::cache::Cache::open(None) {
        Ok(c) => {
            ui.line(&c.summary().0);
            ui.event(&json!({"event": "cache", "dir": c.dir.display().to_string(), "bytes": c.usage(), "limit": c.limit}));
        }
        Err(e) => ui.warning(&e),
    }
    let file = main.unwrap_or("paper.tex");
    let rows = [
        (
            format!("phitex clean {file}"),
            "removes its outputs and its cache",
        ),
        (
            format!("phitex clean -n {file}"),
            "says what that would remove, removes nothing",
        ),
        (
            crate::cache::Cache::EMPTY_IT.to_owned(),
            "empties the whole cache (-n: says how much)",
        ),
    ];
    let w = rows
        .iter()
        .map(|(c, _)| c.chars().count())
        .max()
        .unwrap_or(0);
    for (cmd, what) in &rows {
        ui.line(&format!(
            "  {}  {}",
            st.cyan(&crate::ui::pad(cmd, w, false)),
            st.dim(what)
        ));
    }
    std::process::exit(0);
}

/// `phitex clean --all`: the whole cache, every document's (`dry`: said,
/// not removed).
fn clean_all(ui: &Ui, dry: bool) -> ! {
    let c = crate::cache::Cache::open(None).unwrap_or_else(|e| {
        ui.error(&e);
        std::process::exit(crate::EXIT_INTERNAL);
    });
    let dir = crate::cache::home_relative(&c.dir);
    if dry {
        let st = ui.st;
        ui.line(&format!(
            "{} {} of cache ({dir})",
            st.dim("would remove"),
            crate::cache::size(c.usage())
        ));
        ui.line(&format!(
            "{} {} {}",
            st.dim("nothing removed: run"),
            st.cyan(crate::cache::Cache::EMPTY_IT),
            st.dim("to empty it")
        ));
        ui.event(&json!({"event": "clean", "dry_run": true, "cache_bytes": c.usage()}));
        std::process::exit(0);
    }
    match c.clear_all() {
        Ok(b) => {
            ui.line(&ui.st.green(&format!(
                "removed {} of cache ({dir})",
                crate::cache::size(b)
            )));
            ui.event(&json!({"event": "clean", "cache_bytes": b}));
        }
        Err(e) => {
            ui.error(&format!("{dir}: {e}"));
            std::process::exit(crate::EXIT_INTERNAL);
        }
    }
    std::process::exit(0);
}

/// Run the modern command line with `args`.
pub fn main(args: &[String]) -> ! {
    // (clap's own exit status for a usage error is 2: pdflatex's is 1)
    let mut o = match parse(args) {
        Ok(o) => o,
        // (`--help-all`: clap's long help without its blank line between
        // every two options)
        Err(e)
            if e.kind() == clap::error::ErrorKind::DisplayHelp
                && args.iter().any(|a| a == "--help-all") =>
        {
            use std::io::IsTerminal as _;
            let styled = e.render();
            let color = std::io::stdout().is_terminal()
                && std::env::var_os("NO_COLOR").is_none_or(|x| x.is_empty());
            let text = if color {
                styled.ansi().to_string()
            } else {
                styled.to_string()
            };
            print!("{}", compact_help(&text));
            std::process::exit(0);
        }
        Err(e) => {
            let _ = e.print();
            std::process::exit(if e.use_stderr() { crate::EXIT_USAGE } else { 0 });
        }
    };
    crate::ui::set_color(o.color);
    let ui = Ui::new(Style::detect(), o.verbose, o.quiet, o.json);
    crate::ui::capture_panics(o.verbose > 0);
    if o.all {
        clean_all(&ui, o.dry_run);
    }
    // (`PHITEX_TEX_TIME`: a cold build's phases from the process's start)
    if matches!(o.command, Some(Command::Build))
        && let Some(&t0) = crate::START.get()
    {
        phitex_tex::timeline::begin_at(t0);
    }
    let Some(command) = o.command else {
        ui.error(
            "no command given: build, watch, clean, config, doctor, news or upgrade (`phitex --help`)",
        );
        std::process::exit(crate::EXIT_USAGE);
    };
    // (a watch's SIGINT, SIGTERM and SIGHUP taken by a thread of their
    // own before any other thread starts: they end it as `q` does)
    if command == Command::Watch {
        crate::keys::take_signals();
    }
    if command == Command::News {
        crate::news::print(o.json);
        std::process::exit(0);
    }
    if command == Command::Doctor {
        std::process::exit(crate::doctor::main(o.json));
    }
    if command == Command::Session
        && let Some((verb, pid)) = &o.session
    {
        std::process::exit(crate::session_cmd::main(verb, pid.as_deref(), o.json, &ui));
    }
    if command == Command::Config {
        if let Some(w) = &o.init {
            let yours = w == "yours";
            let path = if yours {
                crate::config::user_file()
            } else {
                Some(PathBuf::from(crate::config::FILE))
            };
            let Some(path) = path else {
                ui.error("no home directory found for your phitex.toml. Set PHITEX_CONFIG to a file instead.");
                std::process::exit(crate::EXIT_USAGE);
            };
            match crate::config::init(&path, yours) {
                Ok(()) => {
                    let st = ui.st;
                    ui.line(&format!(
                        "{} {}",
                        st.green(&format!("wrote {}:", crate::cache::home_relative(&path))),
                        st.dim("every setting, commented out; uncomment a line to set it")
                    ));
                    ui.event(&json!({"event": "config", "init": path.display().to_string()}));
                    std::process::exit(0);
                }
                Err(e) => {
                    ui.error(&e);
                    std::process::exit(crate::EXIT_USAGE);
                }
            }
        }
        if let Some(k) = &o.unset {
            match crate::config::unset_user(k) {
                Ok(p) => {
                    ui.line(&format!(
                        "{k} taken out of {}",
                        crate::cache::home_relative(&p)
                    ));
                    ui.event(&json!({"event": "config", "key": k, "value": null, "file": p.display().to_string()}));
                    std::process::exit(0);
                }
                Err(e) => {
                    ui.error(&e);
                    std::process::exit(crate::EXIT_USAGE);
                }
            }
        }
        let (k, v) = o.set.clone().unwrap_or_default();
        let (Some(k), Some(v)) = (k.clone(), v) else {
            // (the listing is the command's answer: standard output, as
            // `git config`'s; `--json` one object)
            let cwd = std::env::current_dir().unwrap_or_default();
            let shown = if o.json {
                crate::config::listing_json(k.as_deref(), &cwd).map(|v| vec![v.to_string()])
            } else {
                crate::config::listing(k.as_deref(), &cwd, Style::stdout())
            };
            match shown {
                Ok(lines) => lines.iter().for_each(|l| println!("{l}")),
                Err(e) => {
                    ui.error(&e);
                    std::process::exit(crate::EXIT_USAGE);
                }
            }
            std::process::exit(0);
        };
        match crate::config::set_user(&k, &v) {
            Ok(p) => {
                ui.line(&format!("{k} = {v} in {}", crate::cache::home_relative(&p)));
                ui.event(&json!({"event": "config", "key": k, "value": v, "file": p.display().to_string()}));
            }
            Err(e) => {
                ui.error(&e);
                std::process::exit(crate::EXIT_USAGE);
            }
        }
        std::process::exit(0);
    }
    if command == Command::Upgrade {
        std::process::exit(crate::upgrade::upgrade(&ui, o.no_confirm));
    }
    // (a build keeping its graph runs in a worker, which says all a build
    // says: this process nothing, and it finds nothing out either, the
    // settings and the main file read there alone, once, not here first,
    // the worker begun only then: 15 ms of every build, 50 of one whose
    // main file is 3 MB)
    if command == Command::Build
        && phitex_live::graph::env() != Some(false)
        && !phitex_live::graph::sync()
        && std::env::var_os(GRAPH_DONE).is_none()
        && let Some(code) = build_detached()
    {
        std::process::exit(code);
    }
    // (a folder watch's session: its folder watch said them)
    if !o.lsp && !o.json && !o.quiet && !ui.relay {
        crate::news::once(&ui);
        crate::upgrade::begin();
        // (a build's after its result: `build`)
        if command == Command::Watch {
            crate::upgrade::check(&ui);
        }
    }
    // (an editor's language server: its `initialize` first, which says
    // where the watch runs and may name the main file)
    let lsp = if o.lsp && command == Command::Watch {
        if o.json {
            ui.error("--lsp and --json both use standard output. Use only one of them.");
            std::process::exit(crate::EXIT_USAGE);
        }
        let l = crate::lsp::Lsp::begin(&mut o.file);
        if l.wants_main() {
            o.file = Some(l.main_from_open());
        }
        // (the editor's settings given with `initialize`: over the
        // command line's and phitex.toml's)
        if let Some(n) = l.settings().threads {
            o.threads = Some(n);
        }
        if let Some(f) = l
            .settings()
            .files
            .as_deref()
            .and_then(|f| tex::Files::of(f).ok())
        {
            o.files = Some(f);
        }
        Some(l)
    } else {
        None
    };
    // (a folder: a file manager of it in the viewer, each document opened
    // there a watch of its own)
    if command == Command::Watch
        && lsp.is_none()
        && let Some(d) = o.file.as_deref().map(Path::new).filter(|d| d.is_dir())
    {
        crate::dirwatch::main(d, &o, args, &ui);
    }
    // (a bare `clean`: nothing removed, the cache's status and the
    // commands, the project's main file named where phitex.toml has one)
    if command == Command::Clean && o.file.is_none() {
        let main = resolve(&o).ok().map(|t| t.file);
        clean_status(&ui, main.as_deref());
    }
    let t = resolve(&o).unwrap_or_else(|e| {
        if let Some(l) = &lsp {
            l.refuse(&e);
        }
        ui.error(&e);
        std::process::exit(crate::EXIT_USAGE);
    });
    for n in &t.notes {
        ui.note(n);
    }
    for w in &t.warnings {
        ui.warning(w);
    }
    phitex_tex::timeline::lap("cli: the arguments, the target (configuration read)");
    match command {
        Command::Build => std::process::exit(build(&t, &o, &ui)),
        Command::Clean => std::process::exit(clean(&t, &ui, o.dry_run)),
        Command::Watch => crate::watch::main(&t, &o, &ui, lsp),
        // (answered before the target)
        Command::News | Command::Upgrade | Command::Config | Command::Session | Command::Doctor => {
            unreachable!()
        }
    }
}

/// Whether builds keep their starts and take an earlier build's
/// (`Session::keep_starts`), on `threads` (`-j`): with more than one. On one
/// thread every node runs on the line, and a document of long pictures lost 2%
/// by them (docs/spec-settled-checks.md §6). `PHITEX_STARTS`: 0 never, 1 always.
pub(crate) fn starts_asked(threads: Option<usize>) -> bool {
    starts_wanted(
        std::env::var("PHITEX_STARTS").ok().as_deref(),
        session::threads(threads),
    )
}

fn starts_wanted(said: Option<&str>, threads: usize) -> bool {
    match said {
        Some("0") => false,
        Some("1") => true,
        _ => threads > 1 && !cfg!(target_family = "wasm"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_are_for_more_than_one_thread_unless_said() {
        assert!(starts_wanted(None, 8) && !starts_wanted(None, 1));
        assert!(!starts_wanted(Some("0"), 8) && starts_wanted(Some("1"), 1));
    }

    /// A watch opens its viewer where a person started it on a terminal
    /// with a display; never over SSH, for an editor or a program.
    #[test]
    fn the_viewer_opens_by_default() {
        let at = |vars: &[&str], lsp: bool, json: bool, terminal: bool, desktop: bool| {
            let has = |k: &str| vars.contains(&k);
            opens_by_default(&Opening {
                lsp,
                json,
                terminal,
                desktop,
                var: &has,
            })
        };
        assert!(at(&["DISPLAY"], false, false, true, false));
        assert!(at(&["WAYLAND_DISPLAY"], false, false, true, false));
        assert!(at(&[], false, false, true, true), "macOS, Windows");
        assert!(!at(&[], false, false, true, false), "no display");
        assert!(!at(
            &["DISPLAY", "SSH_CONNECTION"],
            false,
            false,
            true,
            false
        ));
        assert!(!at(&["SSH_TTY"], false, false, true, true));
        assert!(!at(&["DISPLAY"], true, false, true, false), "--lsp");
        assert!(!at(&["DISPLAY"], false, true, true, false), "--json");
        assert!(!at(&["DISPLAY"], false, false, false, false), "no terminal");
        // (--open and --no-open say it outright)
        let o = parse(&v(&["watch", "--no-open", "x.tex"])).unwrap();
        assert!(!o.open);
        let o = parse(&v(&["watch", "--open", "x.tex"])).unwrap();
        assert!(o.open);
        assert!(parse(&v(&["watch", "--open", "--no-open", "x.tex"])).is_err());
    }

    /// A chapter is no document of its own; a commented-out class is none.
    #[test]
    fn documents_and_chapters() {
        assert!(config::is_document("\\documentclass{article}\n"));
        assert!(config::is_document(
            "\\input{preamble}\n\\begin{document}\n"
        ));
        assert!(!config::is_document("\\chapter{Intro}\nText.\n"));
        assert!(!config::is_document("% \\documentclass{article}\n"));
        assert!(config::is_document("50\\% done \\documentclass{article}\n"));
    }

    /// `build`'s check line names the environment a layout warning is in
    /// by its label: a table's, not its tabular's (which has none); an
    /// equation's; a float's around a figure inside it that has its own.
    #[test]
    fn a_warnings_environment_by_its_label() {
        let text = "\\begin{table}[h]\n\\centering\n\\begin{tabular}{ll}\na & b \\\\\n\\end{tabular}\n\\caption{T}\\label{tab:t}\n\\end{table}\n% \\begin{figure}\\label{fig:no}\\end{figure}\n\\begin{equation}\\label{eq:e}\nx\n\\end{equation}\n";
        let envs = environments(text);
        let label = |n: &str| {
            envs.iter()
                .find(|e| e.name == n)
                .and_then(|e| e.label.clone())
        };
        assert_eq!(label("table").as_deref(), Some("tab:t"));
        assert_eq!(label("tabular"), None);
        assert_eq!(label("equation").as_deref(), Some("eq:e"));
        assert!(envs.iter().all(|e| e.name != "figure"), "a comment's");
        // (the innermost with a label around the tabular's line 4)
        let at = text
            .split_inclusive('\n')
            .take(3)
            .map(str::len)
            .sum::<usize>();
        let around = envs
            .iter()
            .filter(|e| e.begin <= at && at < e.end && e.label.is_some())
            .min_by_key(|e| e.end - e.begin)
            .and_then(|e| e.label.clone());
        assert_eq!(around.as_deref(), Some("tab:t"));
    }

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|&s| s.to_owned()).collect()
    }

    #[test]
    fn options() {
        let o = parse(&v(&["build", "-j", "4", "--output-format=dvi", "x.tex"])).unwrap();
        assert_eq!(o.command, Some(Command::Build));
        assert_eq!(o.threads, Some(4));
        assert_eq!(o.output, Some(Output::Dvi));
        assert_eq!(o.file.as_deref(), Some("x.tex"));
        assert!(parse(&v(&["build", "--frob"])).is_err());
        let o = parse(&v(&["watch", "--no-view", "--ini", "--etex", "a.tex"])).unwrap();
        assert!(o.ini && o.etex);
        assert!(!o.view);
        let o = parse(&v(&["build", "--json", "--shell-escape", "x.tex"])).unwrap();
        assert!(o.json && o.shell_escape && o.view);
        for gone in [
            &["b", "x.tex"][..],
            &["check", "x.tex"],
            &["sync", "a.tex:3"],
            &["outline", "x.tex"],
            &["x.tex"],
            &["build", "--interaction=nonstopmode", "x.tex"],
            &["watch", "--view", "x.tex"],
        ] {
            assert!(parse(&v(gone)).is_err(), "{gone:?}");
        }
    }

    /// `--auto-stop`: a time, or `-1` for never (not taken for a flag).
    #[test]
    fn auto_stop_values() {
        let a = |x: &[&str]| parse(&v(x)).map(|o| o.auto_stop);
        assert_eq!(a(&["watch", "--auto-stop", "-1", "."]).unwrap(), Some(None));
        assert_eq!(a(&["watch", "--auto-stop=-1", "."]).unwrap(), Some(None));
        assert_eq!(
            a(&["watch", "--auto-stop", "10m", "."]).unwrap(),
            Some(Some(Duration::from_secs(600)))
        );
        assert_eq!(
            a(&["watch", ".", "--auto-stop", "30s"]).unwrap(),
            Some(Some(Duration::from_secs(30)))
        );
        assert_eq!(a(&["watch", "."]).unwrap(), None);
        assert!(a(&["watch", "--auto-stop", "-2", "."]).is_err());
        assert!(a(&["watch", "--auto-stop", "soon", "."]).is_err());
        // (`--idle` keeps its meaning: the exact PDF's wait, in ms)
        let o = parse(&v(&["watch", "--idle", "500", "--auto-stop", "-1", "."])).unwrap();
        assert_eq!(o.idle, Duration::from_millis(500));
    }

    /// Each option where it means something: a build's after `build` or
    /// `watch` (before or after the file), the watch's after `watch`
    /// alone; one where it means nothing is refused, not ignored. -v,
    /// -q, -y, --json and --color anywhere.
    #[test]
    fn options_where_they_mean_something() {
        for line in [
            ["watch", "-o", "out", "-j", "2", "f.tex"],
            ["watch", "f.tex", "-o", "out", "-j", "2"],
        ] {
            let o = parse(&v(&line)).unwrap();
            assert_eq!(o.command, Some(Command::Watch), "{line:?}");
            assert_eq!(o.output_dir.as_deref(), Some("out"), "{line:?}");
            assert_eq!(o.threads, Some(2), "{line:?}");
            assert_eq!(o.file.as_deref(), Some("f.tex"), "{line:?}");
        }
        // (the editors' lines: VS Code's, Neovim's and Emacs's, the file after)
        for line in [
            &["watch", "paper.tex", "--lsp"][..],
            &["watch", "--lsp"],
            &["watch", "--lsp", "paper.tex"],
        ] {
            let o = parse(&v(line)).unwrap();
            assert!(o.lsp, "{line:?}");
            assert_eq!(o.file.is_some(), line.contains(&"paper.tex"), "{line:?}");
        }
        let o = parse(&v(&["build", "--copy-pdf", "--no-synctex", "-vv", "x.tex"])).unwrap();
        assert_eq!(o.verbose, 2);
        assert_eq!(parse(&v(&["-v", "build", "x.tex"])).unwrap().verbose, 1);
        assert!(matches!(o.copy_pdf, Some(config::CopyPdf::Invocation)));
        assert_eq!(o.synctex, Some(false));
        assert_eq!(o.file.as_deref(), Some("x.tex"));
        let e = parse(&v(&["build", "--frob", "x.tex"]))
            .unwrap_err()
            .to_string();
        assert!(e.contains("--frob"), "{e}");
        assert!(parse(&v(&["clean", "--all"])).unwrap().all);
        assert!(parse(&v(&["-y", "upgrade"])).unwrap().no_confirm);
        assert!(parse(&v(&["news", "--json"])).unwrap().json);
        for meaningless in [
            &["build", "--lsp", "x.tex"][..],
            &["build", "--open", "x.tex"],
            &["build", "--port", "1", "x.tex"],
            &["news", "--shelf"],
            &["news", "-j", "9"],
            &["config", "--engine", "tex"],
            &["upgrade", "-o", "out"],
            &["clean", "--all", "x.tex"],
            &["-o", "out", "build", "x.tex"],
            &["build", "-q", "-v", "x.tex"],
        ] {
            assert!(parse(&v(meaningless)).is_err(), "{meaningless:?} accepted");
        }
    }
}
