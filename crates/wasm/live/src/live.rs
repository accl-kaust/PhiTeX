//! The machine phitex-live's session runs on here ([`phitex_live::host`]):
//! the files Shelf's and the host's ([`Shelf`], over [`crate::files`]), the
//! outputs kept in memory for the host to read ([`Memory`]); the store is
//! [`crate::store`]. Nothing is read from or written to a disk: there is
//! none.
//!
//! XeTeX's fonts ([`Shelf`]'s `xetex`) as the native Shelf host
//! gives them (crates/cli/src/shelf.rs): the release's font index, the
//! faces and `[file]` names from Shelf's packs, the project's own first;
//! what Shelf has not, the computer's fonts where the host gives them
//! ([`Installed`]).
//!
//! XeTeX's PDF (xelatex's xdvipdfmx, in process) reads its files through
//! [`Shelf`]'s `dpx_finder` the same way: the project's, else Shelf's.
//!
//! What a native host gives and this one does not (the default): a
//! failure's report file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use phitex_live::host::{Host, Sink};
use phitex_live::session::Job;

use crate::files::{Files, INSTALLED};

/// The files the build reads: Shelf's packs and the host's files
/// ([`Files`]), resolved for `engine` (Shelf's engine name); `\write18`'s
/// allowed commands posted to the host where it has a runner.
pub struct Shelf {
    pub files: Arc<Files>,
    pub engine: &'static str,
    pub shell: Option<Arc<dyn phitex_tex::ShellHook>>,
}

/// Shelf's font index in TeX Live's tree (`FONT_INDEX`,
/// crates/cli/src/shelf.rs: `phitex-otf`'s PXFI, a pack of its own).
const FONT_INDEX: &str = "fonts/misc/partex/fontindex.pxfi";

/// The release's font index ([`FONT_INDEX`]), its relative paths named
/// under TeX Live's tree; none: the release has none, or it is not one.
fn font_index(files: &Arc<Files>, engine: &'static str) -> Option<phitex_tex::FontIndex> {
    let (_, b) = files.shelf_find(&format!("{}{FONT_INDEX}", phitex_shelf::TL), None, engine)?;
    let mut ix = phitex_tex::FontIndex::from_bytes(&b)?;
    for e in &mut ix.entries {
        if !e.path.starts_with('/') {
            e.path = Arc::from(format!("{}{}", phitex_shelf::TL, e.path));
        }
    }
    Some(ix)
}

/// The fonts installed on the computer, as the host gives them
/// ([`Files::installed`]), their paths under [`INSTALLED`].
struct Installed {
    files: Arc<Files>,
    /// Whether the host gave any when last asked.
    given: std::sync::atomic::AtomicBool,
}

impl Installed {
    fn ask(&self) -> Option<Arc<Vec<u8>>> {
        // (a web server may answer any name with a page of its own)
        let b = self
            .files
            .installed()
            .filter(|b| phitex_otf::scan::is_heads(b));
        self.given
            .store(b.is_some(), std::sync::atomic::Ordering::Relaxed);
        b
    }

    /// The path of the font file `targets` names (kpathsea's names of a
    /// `[file]`), the first there is, in any of the font directories (a
    /// native host's `$OSFONTDIR//`).
    fn file(&self, targets: &[String]) -> Option<String> {
        use phitex_tex::SystemFonts as _;
        let ix = self.index()?;
        targets.iter().find_map(|t| {
            ix.entries
                .iter()
                .find(|e| {
                    e.path
                        .strip_suffix(t.as_str())
                        .is_some_and(|d| d.ends_with('/'))
                })
                .map(|e| e.path.to_string())
        })
    }
}

impl phitex_tex::SystemFonts for Installed {
    fn key(&self) -> String {
        self.ask().map_or_else(
            || "none".to_owned(),
            |b| {
                phitex_codecs::sha256::sha256(&b)
                    .iter()
                    .fold(String::new(), |s, x| s + &format!("{x:02x}"))
            },
        )
    }

    fn index(&self) -> Option<Arc<phitex_tex::FontIndex>> {
        let mut ix = phitex_otf::scan::from_heads(&self.ask()?)?;
        for e in &mut ix.entries {
            e.path = Arc::from(format!("{INSTALLED}{}", e.path));
        }
        Some(Arc::new(ix))
    }
}

/// Ghostscript's font `name` (a file name, no directory: `NimbusRoman-Regular`)
/// where Shelf serves Ghostscript 10.08.0's own ([`phitex_shelf::GS_FONTS`]),
/// the bytes the EPS converter embeds as gs does; none before a release has them.
fn gs_font(files: &Arc<Files>, name: &str, engine: &'static str) -> Option<(String, Arc<Vec<u8>>)> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    // (by Shelf's name for it, a path in its tree: not a name searched for)
    files.shelf_find(
        &format!("{}{}/{name}", phitex_shelf::TL, phitex_shelf::GS_FONTS),
        None,
        engine,
    )
}

/// dvipdfmx's kpathsea format name for `format`, as Shelf's index has it.
fn dpx_format(format: phitex_live::dvipdf::Format) -> &'static str {
    use phitex_live::dvipdf::Format as F;
    match format {
        F::Fontmap => "map",
        F::Type1 => "type1",
        F::TrueType => "truetype",
        F::OpenType => "opentype",
        F::Enc => "enc",
        F::Tfm => "tfm",
        F::Vf => "vf",
        F::Sfd => "sfd",
        F::Ofm => "ofm",
        F::Ovf => "ovf",
        F::Cmap => "cmap",
        F::Pict => "pict",
        F::Tex => "tex",
        F::ProgramText => "other text files",
        F::ProgramBinary => "other binary files",
        F::Pk => "pk",
    }
}

/// The suffix kpathsea adds in dvipdfmx's `format` to a name without one.
fn dpx_suffix(format: phitex_live::dvipdf::Format) -> &'static str {
    use phitex_live::dvipdf::Format as F;
    match format {
        F::Fontmap => ".map",
        F::Type1 => ".pfb",
        F::TrueType => ".ttf",
        F::OpenType => ".otf",
        F::Enc => ".enc",
        F::Tfm => ".tfm",
        F::Vf => ".vf",
        F::Sfd => ".sfd",
        F::Ofm => ".ofm",
        F::Ovf => ".ovf",
        // (a PK font's request names its resolution: cmr10.600pk)
        F::Cmap | F::Pict | F::Tex | F::ProgramText | F::ProgramBinary | F::Pk => "",
    }
}

impl Host for Shelf {
    fn locate(&self, name: &str) -> Option<PathBuf> {
        let found = self.files.locate(name, self.engine).map(PathBuf::from);
        // (the host's turn, without threads: the files' locks let go)
        crate::session::let_host_in();
        found
    }

    fn read(&self, path: &Path) -> Option<Vec<u8>> {
        let b = self.files.read(&path.to_string_lossy()).map(|b| b.to_vec());
        crate::session::let_host_in();
        b
    }

    /// Without threads, the host's turns while the cold build runs: the
    /// engine's tick ([`crate::session::let_host_in`]).
    fn progress(&self, progress: &Arc<phitex_tex::Progress>) {
        if !crate::THREADED {
            progress.on_tick(Box::new(crate::session::let_host_in));
        }
    }

    /// [`Files::look_again`]: a name the host said was nowhere asked of
    /// it again at its next lookup.
    fn look_again(&self, name: &str) {
        self.files.look_again(name);
    }

    /// [`Files::stamp`]: a Rebuild reads again only what the host gave
    /// since with other bytes, as `r` in the watch reads only what changed
    /// on disk; a loaded graph stages only those.
    fn stamp(&self, path: &Path) -> Option<Vec<u8>> {
        self.files.stamp(&path.to_string_lossy())
    }

    /// [`Files::relocate`]: where a loaded graph's input is now, from
    /// what the host gave and Shelf's index, nothing fetched.
    fn relocate(&self, key: &str) -> Option<PathBuf> {
        let name = phitex_tex::font_name(key).unwrap_or(key);
        let found = self.files.relocate(name, self.engine).map(PathBuf::from);
        crate::session::let_host_in();
        found
    }

    /// Shelf's files are the distribution's; the host's are the project's.
    fn distribution(&self, path: &Path) -> bool {
        path.to_string_lossy().starts_with(phitex_shelf::TL)
    }

    /// Shelf's release, which keys a persisted graph (`phitex_live::graph`)
    /// as the CLI's `--shelf` keys it.
    fn release(&self) -> String {
        self.files
            .release()
            .map(|r| format!("Shelf {r}"))
            .unwrap_or_default()
    }

    /// Shelf's files keyed by their own content (the index's sums) and
    /// path, none read: a warm start checks the format against them
    /// without fetching them ([`Files::key`]).
    fn content_key(&self) -> Option<phitex_tex::ContentKey> {
        let (f, e) = (self.files.clone(), self.engine);
        // (a font's key, `phitex_tex::FONT_KEY` and its file's name, as
        // the format's files are found (`format_finder`) and as the CLI
        // keys them: taken whole, no font of a format had a key, each
        // read and hashed, its pack fetched, on every warm start)
        Some(Arc::new(move |key: &str| {
            match phitex_tex::font_name(key) {
                Some(n) => f.key_in(n, phitex_shelf::format_of(n), e),
                None => f.key_in(key, "tex", e),
            }
        }))
    }

    /// The format's files: Shelf's only, as the CLI's `--shelf` builds a format
    /// (not the bundled kernel's, named otherwise): a format the release
    /// publishes, made by `phitex build --shelf`, read the same files.
    fn format_finder(&self) -> Option<phitex_tex::Finder> {
        let (f, e) = (self.files.clone(), self.engine);
        Some(Arc::new(move |key: &str| {
            let (name, format) = match phitex_tex::font_name(key) {
                Some(n) => (n, phitex_shelf::format_of(n)),
                None => (key, "tex"),
            };
            f.shelf_find(name, Some(format), e)
                .map(|(p, b)| (p, b.to_vec()))
        }))
    }

    /// The release's own format of that name, when the store's is none or stale.
    fn published_format(&self, name: &str) -> Option<Vec<u8>> {
        self.files.published_format(name, self.engine)
    }

    fn publishes_format(&self, name: &str) -> bool {
        self.files.publishes_format(name, self.engine)
    }

    /// BibTeX's and makeindex's files, as kpathsea finds them in their
    /// formats (the format's suffix added where the name has none): the
    /// project's, else Shelf's.
    fn tool_finder(&self) -> Option<phitex_tex::ToolFinder> {
        let (f, e) = (self.files.clone(), self.engine);
        Some(Arc::new(
            move |search: phitex_tex::ToolSearch, name: &str| {
                let ext = match search {
                    phitex_tex::ToolSearch::BibStyle => ".bst",
                    phitex_tex::ToolSearch::BibData => ".bib",
                    phitex_tex::ToolSearch::IndexStyle => ".ist",
                    // (Ghostscript's fonts by their file names, where Shelf serves them)
                    phitex_tex::ToolSearch::GsFont => {
                        return gs_font(&f, name, e).map(|(p, b)| (p, b.to_vec()));
                    }
                    // (METAFONT's inputs and web2c's files for a font the engine
                    // makes, mktex: in their formats whatever the suffix, mf.ini,
                    // cp227.tcx; METAFONT's with the project's own first)
                    phitex_tex::ToolSearch::Mf => {
                        if let Some(p) = f.job_file(name) {
                            return f.read(&p).map(|b| (p, b.to_vec()));
                        }
                        return f
                            .shelf_find(name, Some("mf"), e)
                            .map(|(p, b)| (p, b.to_vec()));
                    }
                    phitex_tex::ToolSearch::Web2c => {
                        return f
                            .shelf_find(name, Some("web2c"), e)
                            .map(|(p, b)| (p, b.to_vec()));
                    }
                };
                let name = if name.ends_with(ext) {
                    name.to_owned()
                } else {
                    format!("{name}{ext}")
                };
                let p = f.locate(&name, e)?;
                let b = f.read(&p)?;
                Some((p, b.to_vec()))
            },
        ))
    }

    fn shell_hook(&self, _job: &Job) -> Option<Arc<dyn phitex_tex::ShellHook>> {
        self.shell.clone()
    }

    /// dvipdfmx's files (XeTeX's PDF): the project's (pictures), else
    /// Shelf's by name in its format (its suffix added where the name has
    /// none).
    fn dpx_finder(&self) -> Option<Arc<phitex_live::dvipdf::DpxFinder>> {
        let (f1, f2, f3, e) = (
            self.files.clone(),
            self.files.clone(),
            self.files.clone(),
            self.engine,
        );
        Some(Arc::new(
            phitex_live::dvipdf::DpxFinder::new(
                Box::new(move |name, format, _prog| {
                    let n = String::from_utf8_lossy(name).into_owned();
                    if n.starts_with(INSTALLED) {
                        return f1.installed_file(&n).map(|_| n.into_bytes());
                    }
                    // (a path the build found, `./` and the project's path; else a
                    // name, the project's file from the job's folder)
                    let found = match n.strip_prefix("./") {
                        Some(r) => f1.given(r).or_else(|| f1.job_file(&n)),
                        None => f1.job_file(&n),
                    };
                    if let Some(p) = found {
                        return Some(p.into_bytes());
                    }
                    let suffix = dpx_suffix(format);
                    let n = if suffix.is_empty() || n.contains('.') {
                        n
                    } else {
                        format!("{n}{suffix}")
                    };
                    f1.shelf_find(&n, Some(dpx_format(format)), e)
                        .map(|(p, _)| p.into_bytes())
                }),
                Box::new(move |path| {
                    let p = String::from_utf8_lossy(path).into_owned();
                    match f2.read(&p) {
                        Some(b) => Some(Arc::from(b.as_slice())),
                        None if p.starts_with(phitex_shelf::TL) => f2
                            .shelf_find(&p, None, e)
                            .map(|(_, b)| Arc::from(b.as_slice())),
                        None => f2.installed_file(&p).map(|b| Arc::from(b.as_slice())),
                    }
                }),
            )
            // (the `D` line's distiller: Ghostscript's fonts, where Shelf serves them)
            .with_gs_font(Box::new(move |name| {
                gs_font(&f3, std::str::from_utf8(name).ok()?, e)
                    .map(|(_, b)| Arc::from(b.as_slice()))
            })),
        ))
    }

    /// XeTeX's fonts: the release's font index ([`font_index`]), the faces
    /// and `[file]` names from Shelf's packs (the project's own first);
    /// what Shelf has not, the computer's ([`Installed`]).
    fn xetex(&self) -> Option<phitex_tex::XeTeX> {
        let ix = font_index(&self.files, self.engine)?;
        let (f1, f2, e) = (self.files.clone(), self.files.clone(), self.engine);
        let installed = Arc::new(Installed {
            files: self.files.clone(),
            given: std::sync::atomic::AtomicBool::new(false),
        });
        let (i1, i2) = (installed.clone(), installed.clone());
        let mut x = phitex_live::xefonts::xetex_of(
            Box::new(move |path| match f1.read(path) {
                Some(b) => Some(Arc::from(b.as_slice())),
                None if path.starts_with(phitex_shelf::TL) => f1
                    .shelf_find(path, None, e)
                    .map(|(_, b)| Arc::from(b.as_slice())),
                None => f1.installed_file(path).map(|b| Arc::from(b.as_slice())),
            }),
            // (kpathsea's lookup: each name it tries among the project's
            // given files, its `.`, then in Shelf's tree, then asked of
            // the host)
            Box::new(move |name, format| {
                let targets = phitex_live::xefonts::kpse_targets(name, format);
                if let Some(p) = targets.iter().find_map(|t| f2.project_font(t, false)) {
                    return Some(p);
                }
                let kind = phitex_live::xefonts::kpse_kind(format);
                // (a name Shelf has not: the host asked for it, a project
                // file it had not given)
                targets
                    .iter()
                    .find_map(|t| f2.shelf_find(t, Some(kind), e))
                    .map(|(p, _)| p)
                    .or_else(|| targets.iter().find_map(|t| f2.project_font(t, true)))
                    .or_else(|| {
                        // (a TECkit mapping is no font)
                        (format != phitex_tex::KpseFormat::MiscFonts)
                            .then(|| i1.file(&targets))
                            .flatten()
                    })
            }),
            Some(ix),
        );
        x.system = Some(installed);
        x.fonts_note = Some(Arc::new(move || {
            use phitex_live::xefonts::{FontsHere, fonts_note};
            fonts_note(if i2.given.load(std::sync::atomic::Ordering::Relaxed) {
                FontsHere::ShelfAndInstalled
            } else {
                FontsHere::Shelf
            })
        }));
        Some(x)
    }
}

/// The outputs, by name, in memory: the main output shared with the
/// engine's bytes (not copied), the rest as written. Read by the host
/// (`ph_file`) from its thread 0.
#[derive(Default)]
pub struct Memory(Mutex<HashMap<String, Arc<Vec<u8>>>>);

impl Memory {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<Vec<u8>>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// File `name` as last written (none: not written).
    pub fn file(&self, name: &str) -> Option<Arc<Vec<u8>>> {
        self.lock()
            .get(name.strip_prefix("./").unwrap_or(name))
            .cloned()
    }
}

impl Sink for Memory {
    fn begin(&self) -> Result<(), String> {
        Ok(())
    }

    fn put(&self, name: &str, bytes: &[u8], _hash: u64) -> Result<PathBuf, String> {
        self.lock()
            .insert(name.to_owned(), Arc::new(bytes.to_vec()));
        Ok(PathBuf::from(name))
    }

    fn put_main(&self, name: &str, bytes: &Arc<Vec<u8>>, _hash: u64) -> Result<PathBuf, String> {
        self.lock().insert(name.to_owned(), bytes.clone());
        Ok(PathBuf::from(name))
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        self.put(name, bytes, 0).map(|_| ())
    }

    fn remove(&self, name: &str) {
        self.lock().remove(name);
    }

    fn get(&self, name: &str) -> Option<Vec<u8>> {
        self.file(name).map(|b| b.to_vec())
    }

    fn path(&self, name: &str) -> PathBuf {
        PathBuf::from(name)
    }
}
