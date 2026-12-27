//! TeX's semantics on the reduction core, shared by every engine.
//!
//! Tokens are a 21-bit character with its catcode, or a control sequence;
//! pdfTeX simply never makes a character above 255. Expansion, macros,
//! conditionals, registers, grouping, modes and the input stack are
//! reductions on `phitex-defuse`; the algorithms they need come from
//! `phitex-typeset`.
//!
//! What differs between engines is asked of an [`Engine`]: how input bytes
//! become characters, which primitives exist, how fonts load, what is
//! written. An engine adds behaviour through it, never by forking what is
//! here.
//!
//! `PRIMITIVES.md` beside this crate catalogues every `TeX82`, e-TeX and
//! pdfTeX primitive as a node spec on the core (reads, defines, scope,
//! claim, unfold, contribution, hazards) and lists what the core lacks.

// tex.web's names (p, q, r, s, t) and its octal and hex codes, kept
#![allow(clippy::many_single_char_names, clippy::unreadable_literal)]

/// What makes an engine that engine.
pub trait Engine: Send + Sync {
    /// Its program name (`pdftex`, `xetex`, `luatex`).
    fn name(&self) -> &'static str;
}

mod align;
mod api;
mod assemble;
mod boxscope;
mod build;
mod call;
mod chunks;
mod collect;
mod context;
mod control;
mod countloop;
mod cut;
mod defer;
mod etex;
mod exec;
mod expand;
mod fields;
mod fmtenv;
mod fonts;
mod getnext;
mod hints;
mod incr;
mod input;
mod inputs;
mod log;
mod math;
mod names;
mod native;
mod nest;
mod nodes;
mod ops;
mod origins;
mod pages;
mod parbreak;
mod pdfout;
mod pdfprim;
mod pic;
mod pkgmemo;
mod pkgrec;
mod prims;
mod print;
mod prof;
mod run;
mod scan;
mod seeds;
mod shell;
mod showbox;
mod skelall;
mod skeleton;
mod skelrun;
mod state;
mod tcx;
pub mod timeline;
mod tools;
mod val;
mod vfreach;
mod vprof;
mod xdvpdf;
mod xetex;
mod xpic;

pub use api::{
    AnalysisStore, Build, ContentKey, Diagnostic, EditSender, EnvReask, FAIL_END, FONT_KEY, Finder,
    Hint, LoadStats, Mktex, Options, PageSettled, PkgrecSource, PreludeSource, RunReport as Report,
    Save, Severity, Speculation, Stats, ToolFinder, ToolSearch, byte_ends, engine_id,
    file_stat_key, font_name, terminal_banner,
};
pub use exec::{
    Progress, SpawnWorker, StreamHook, StreamedPage, cpus as exec_cpus, end_threads,
    set_spawn_worker, start_threads,
};
pub use native::NativeFonts;
pub use pic::PicHook;

/// Whether lists are left open across nodes (`PHITEX_BOXSCOPE`,
/// docs/spec-slices.md §6.1): pictures are then no children, their
/// statements nodes of their own.
#[must_use]
pub fn boxscope_on() -> bool {
    boxscope::on()
}
/// How many control sequence names this process has interned: the
/// internal ones (`\u{10FFFE}…`) numbered as such, and the others.
/// Names live as long as the process (a watch, the language server), so
/// what a session interns must stop growing once its names repeat.
#[must_use]
pub fn interned_names() -> (u32, u32) {
    val::cs_counts()
}
/// The internal names numbered `from` and after, in the order they were
/// first seen (a test's look at what a session minted).
#[doc(hidden)]
#[must_use]
pub fn internal_names_from(from: u32) -> Vec<String> {
    val::internal_names_from(from)
}
/// Interns control sequence `name` in this process's table, as a build
/// meeting it would (a test's way to fill the table first).
#[doc(hidden)]
pub fn intern_name(name: &str) {
    let _ = val::Tok::cs(name);
}
pub use origins::{OriginsCapture, OriginsSnapshot, PageOrigins, StreamedOrigins};
pub use phitex_otf::index::FontIndex;
pub use phitex_otf::{FontSource, KpseFormat};
pub use shell::{ShellHook, ShellRan, TEXLIVE_COMMANDS, texlive_commands};
pub use tcx::translate_file;
pub use xdvpdf::XdvPdf;
pub use xetex::{FontFiles, FontsNote, SystemFonts, XeTeX};

/// Whether this build has the timing and counter lines (`profile`).
pub const PROFILE: bool = cfg!(feature = "profile");
/// Whether this build has the traces, dumps and checks (`observe`).
pub const OBSERVE: bool = cfg!(feature = "observe");

/// Whether the timing lines are asked for: a `profile` build with
/// `PHITEX_TEX_TIME` set (read once).
#[must_use]
pub fn tex_time() -> bool {
    exec::prof_flag!("PHITEX_TEX_TIME")
}
pub use hints::{HintsMode, paragraph_units, set_hints_enabled, set_hints_mode};
pub(crate) use phitex_defuse::FxHashMap;
pub use pkgrec::summary as pkgrec_summary;
