//! XeTeX's native fonts for a build (docs/spec-xetex.md §3.1): font
//! files through kpathsea as `xetex` finds them (`[file]` names in the
//! `opentype fonts`, `truetype fonts` and `type1 fonts` formats, the
//! current directory and `OSFONTDIR` among their paths; TECkit mappings),
//! and the font index a name (`"Latin Modern Roman/B"`) is looked up in:
//! the fonts fontconfig lists, in its order, as XeTeX's `FcFontList`
//! sees them — the system's, the user's (`~/.local/share/fonts`,
//! `~/.fonts`), whatever `fonts.conf` names (`FONTCONFIG_FILE` read as
//! fontconfig reads it) — and after them TeX Live's `fonts/opentype` and
//! `fonts/truetype` faces fontconfig does not list (as on a system whose
//! fontconfig has TeX Live's `texlive-fontconfig.conf`, the install TeX
//! Live asks for). The faces are those
//! `crates/fonts/otf/examples/otf-index.rs` indexes for the oracle.
//!
//! The index is made once per font list and kept in the cache by the
//! list's hash, and by a key of fontconfig's configuration files and font
//! directories (their paths and modification times, as fontconfig's
//! cache checks them, [`fc_key`]): while they are the same, a process
//! reads the index without running `fc-list`; a font added to a font
//! directory changes the key.
//!
//! Where `fc-list` is not there or lists nothing on Windows and macOS
//! (XeTeX there has its own list: TeX Live's fontconfig set up by its
//! `texmf.cnf`, Core Text), the same directories are read in process
//! ([`scanned`]): the system's font directories ([`system_dirs`]), then
//! TeX Live's two trees, by path.
//!
//! **The computer's fonts for Shelf** ([`Installed`]): with `files =
//! "shelf"` a name is looked up in the release's index, and only one it
//! has not among the fonts installed here: on Windows and macOS those of
//! the system's font directories, read in process; elsewhere fontconfig's
//! list (without `fc-list`, its directories read in process). Made at
//! the first such name, kept in the cache as the index above is.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use phitex_live::xefonts::{FontsHere, fonts_note};
use phitex_otf::index::FaceEntry;
use phitex_otf::scan;
use phitex_otf::xetex::fontmgr::fc_names;
use phitex_tex::{FontIndex, FontSource, KpseFormat, SystemFonts, XeTeX};

/// Font files by kpathsea as `xetex`.
struct KpseFonts(Mutex<phitex_kpse::Kpse>);

impl FontSource for KpseFonts {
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
        let mut k = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let p = k.find_file(name.as_bytes(), fmt, false)?;
        String::from_utf8(p).ok()
    }
}

/// The builds' XeTeX: made once a process.
pub fn xetex() -> XeTeX {
    static X: OnceLock<XeTeX> = OnceLock::new();
    X.get_or_init(|| {
        let mut k = crate::tex::kpse("xetex", "xetex");
        let index = font_index(&Fonts::with_texlive(&mut k)).map(|(_, ix)| Arc::new(ix));
        XeTeX {
            fonts: Some(Arc::new(KpseFonts(Mutex::new(k)))),
            font_index: index,
            pdf: None,
            fonts_note: Some(Arc::new(|| fonts_note(FontsHere::TexLive))),
            ..XeTeX::default()
        }
    })
    .clone()
}

/// One face as fontconfig lists it.
struct FcFace {
    file: String,
    index: u32,
    weight: u16,
    width: u16,
    slant: u16,
    fullname_empty: bool,
    style_empty: bool,
}

/// fontconfig's list of fonts, as XeTeX's `FcFontList` sees it
/// (`XeTeXFontMgr_FC::initialize`: the default configuration,
/// `FONTCONFIG_FILE` and the rest of the environment as they are, the
/// pattern `:outline=true`, its objects; their order is the name
/// matching's), as text.
fn fc_list(conf: Option<&Path>) -> Option<String> {
    let sep = '\u{1f}';
    let fmt = format!(
        "%{{file}}\t%{{index}}\t%{{weight}}\t%{{width}}\t%{{slant}}\t%{{[]family{{%{{family}}{sep}}}}}\t%{{[]style{{%{{style}}{sep}}}}}\t%{{[]fullname{{%{{fullname}}{sep}}}}}\n"
    );
    // (fontconfig takes `SOURCE_DATE_EPOCH` for its caches' time: set,
    // it finds them stale and reads every font again, a second; the list
    // is the same)
    let mut c = Command::new("fc-list");
    if let Some(conf) = conf {
        c.env("FONTCONFIG_FILE", conf);
    }
    let out = c
        .env_remove("SOURCE_DATE_EPOCH")
        .arg("-f")
        .arg(fmt)
        .arg(":outline=true")
        .args([
            "family",
            "style",
            "file",
            "index",
            "fullname",
            "weight",
            "width",
            "slant",
            "fontformat",
        ])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn faces(text: &str) -> Vec<FcFace> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() < 8 {
                return None;
            }
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "fontconfig's small numbers"
            )]
            let num = |s: &str| s.parse::<f64>().map_or(0, |v| v as u16);
            let empty = |s: &str| s.split('\u{1f}').all(str::is_empty);
            Some(FcFace {
                file: f[0].to_string(),
                index: f[1].parse().ok()?,
                weight: num(f[2]),
                width: num(f[3]),
                slant: num(f[4]),
                style_empty: empty(f[6]),
                fullname_empty: empty(f[7]),
            })
        })
        .collect()
}

/// The fonts installed on the computer, for a build whose own are Shelf's
/// ([`phitex_tex::XeTeX::system`]).
pub struct Installed;

impl SystemFonts for Installed {
    fn key(&self) -> String {
        let f = Fonts::installed();
        let conf = fcconf::Config::read();
        format!("{:016x}", fc_key(&conf, &f.watched(&conf)))
    }

    /// The index, made once a process while the key is the same.
    fn index(&self) -> Option<Arc<FontIndex>> {
        static LAST: Mutex<Option<(u64, Arc<FontIndex>)>> = Mutex::new(None);
        let f = Fonts::installed();
        let conf = fcconf::Config::read();
        let key = fc_key(&conf, &f.watched(&conf));
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((k, ix)) = &*last
            && *k == key
        {
            return Some(ix.clone());
        }
        let (key, ix) = font_index(&f)?;
        let ix = Arc::new(ix);
        *last = Some((key, ix.clone()));
        Some(ix)
    }
}

/// The system's font directories where fontconfig is not what XeTeX asks:
/// Windows's (the machine's and the user's own) and macOS's; none
/// elsewhere (fontconfig's configuration names them).
pub fn system_dirs() -> Vec<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(windows) {
        let windows = var("WINDIR")
            .or_else(|| var("SystemRoot"))
            .unwrap_or_else(|| PathBuf::from("C:/Windows"));
        let mut d = vec![windows.join("Fonts")];
        d.extend(var("LOCALAPPDATA").map(|l| l.join("Microsoft/Windows/Fonts")));
        d
    } else if cfg!(target_os = "macos") {
        let mut d = vec![
            PathBuf::from("/System/Library/Fonts"),
            PathBuf::from("/Library/Fonts"),
        ];
        d.extend(crate::dirs::home().map(|h| h.join("Library/Fonts")));
        d
    } else {
        Vec::new()
    }
}

/// `OSFONTDIR`'s directories, where kpathsea's font paths end
/// (`…;$OSFONTDIR//`): an element ending in `//`, and the last, with its
/// subdirectories; unset, the system's ([`system_dirs`]), as TeX Live's
/// installer sets it on Windows.
pub fn os_font_dirs() -> Vec<PathBuf> {
    let Some(v) = std::env::var_os("OSFONTDIR").filter(|v| !v.is_empty()) else {
        return tree(&system_dirs());
    };
    let parts: Vec<PathBuf> = std::env::split_paths(&v)
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        let deep = i + 1 == parts.len() || p.to_string_lossy().ends_with("//");
        if deep {
            out.extend(tree(std::slice::from_ref(p)));
        } else {
            out.push(p.clone());
        }
    }
    out
}

/// The directories there of `roots` and below, by path.
fn tree(roots: &[PathBuf]) -> Vec<PathBuf> {
    walked(roots)
        .into_iter()
        .filter(|(_, t)| *t != u128::MAX)
        .map(|(d, _)| d)
        .collect()
}

/// The fonts an index is of.
struct Fonts {
    /// Its files' names in the cache.
    name: &'static str,
    /// The directories read in process where `fc-list` is not asked or
    /// has nothing.
    dirs: Vec<PathBuf>,
    /// Whether `fc-list` is asked.
    fontconfig: bool,
    /// TeX Live's `fonts/opentype` and `fonts/truetype`, their faces after
    /// the system's.
    trees: Option<[PathBuf; 2]>,
}

impl Fonts {
    /// The build's over TeX Live: fontconfig's, then TeX Live's.
    fn with_texlive(k: &mut phitex_kpse::Kpse) -> Fonts {
        let trees = k
            .var_value("TEXMFDIST")
            .and_then(|d| String::from_utf8(d).ok())
            .map(|d| {
                [
                    PathBuf::from(&d).join("fonts/opentype"),
                    PathBuf::from(&d).join("fonts/truetype"),
                ]
            });
        Fonts {
            name: "xetex-fonts",
            dirs: system_dirs(),
            fontconfig: true,
            trees,
        }
    }

    /// The computer's alone.
    fn installed() -> Fonts {
        let dirs = system_dirs();
        Fonts {
            name: "xetex-installed",
            fontconfig: dirs.is_empty(),
            dirs,
            trees: None,
        }
    }

    /// Where the directories fontconfig lists fonts from that its
    /// configuration's reading did not name are noted.
    fn extra_at(&self, conf: &fcconf::Config) -> PathBuf {
        crate::tex::cache_dir().join(format!("{}-extra-{:016x}.txt", self.name, conf.key()))
    }

    fn extra(&self, conf: &fcconf::Config) -> Vec<PathBuf> {
        std::fs::read_to_string(self.extra_at(conf))
            .map(|t| t.lines().map(PathBuf::from).collect())
            .unwrap_or_default()
    }

    /// The directories beside the configuration's whose change is a
    /// change of the fonts.
    fn watched(&self, conf: &fcconf::Config) -> Vec<PathBuf> {
        let mut w = self.extra(conf);
        w.extend(self.trees.iter().flatten().cloned());
        w.extend(self.dirs.iter().cloned());
        w
    }

    /// Whether a listed file is one of the index: Shelf's tree is where a
    /// TeX Live of this computer may be too, and a path there is Shelf's
    /// (`crate::shelf`): its fonts are no installed ones.
    fn has(&self, file: &str) -> bool {
        self.trees.is_some() || !file.starts_with(phitex_shelf::TL)
    }
}

/// The index of `fonts`, with the key it is good under ([`fc_key`]); from
/// the cache while fontconfig's configuration and the font directories
/// are as they were when it was made, else from the lists.
fn font_index(fonts: &Fonts) -> Option<(u64, FontIndex)> {
    let cache = crate::tex::cache_dir();
    std::fs::create_dir_all(&cache).ok()?;
    let conf = fcconf::Config::read();
    loop {
        let extra = fonts.extra(&conf);
        let watched = fonts.watched(&conf);
        // (before the list: a font installed while it is made moves it)
        let key = fc_key(&conf, &watched);
        let by_dirs = cache.join(format!("{}-fc-{key:016x}.idx", fonts.name));
        let cached = |p: &Path| {
            std::fs::read(p)
                .ok()
                .and_then(|b| FontIndex::from_bytes(&b))
        };
        if let Some(ix) = cached(&by_dirs) {
            return Some((key, ix));
        }
        // (Windows's and macOS's `fc-list` with no configuration of its
        // own lists nothing, where XeTeX has the system's fonts)
        let list = fonts
            .fontconfig
            .then(|| fc_list(None))
            .flatten()
            .filter(|l| fonts.dirs.is_empty() || !faces(l).is_empty());
        let Some(mut list) = list else {
            let mut dirs = if fonts.dirs.is_empty() {
                conf.font_dirs.clone()
            } else {
                fonts.dirs.clone()
            };
            dirs.extend(fonts.trees.iter().flatten().cloned());
            let index = FontIndex {
                entries: scanned(&dirs, &|f| fonts.has(f)),
            };
            put(&cache, &by_dirs, &index.to_bytes());
            return Some((key, index));
        };
        // (a font fontconfig lists from a directory the configuration's
        // reading did not name: that directory watched too from now on,
        // and the list made again under the key it is part of)
        let mut more: Vec<PathBuf> = faces(&list)
            .iter()
            .filter_map(|f| Path::new(&f.file).parent().map(Path::to_path_buf))
            .filter(|d| {
                !conf
                    .font_dirs
                    .iter()
                    .chain(&watched)
                    .any(|r| d.starts_with(r))
            })
            .collect();
        more.sort();
        more.dedup();
        if !more.is_empty() {
            let text = extra.iter().chain(&more).fold(String::new(), |mut t, d| {
                t.push_str(&d.display().to_string());
                t.push('\n');
                t
            });
            put(&cache, &fonts.extra_at(&conf), text.as_bytes());
            if fonts.extra(&conf).len() > extra.len() {
                continue;
            }
        }
        if let Some(trees) = &fonts.trees {
            add_trees(&cache, trees, &mut list);
        }
        let listed: Vec<FcFace> = faces(&list)
            .into_iter()
            .filter(|f| fonts.has(&f.file))
            .collect();
        let of_list = crate::tex::Fnv::new().add(list.as_bytes()).0;
        let path = cache.join(format!("{}-{of_list:016x}.idx", fonts.name));
        let index = cached(&path).unwrap_or_else(|| {
            let ix = index_of(&listed);
            put(&cache, &path, &ix.to_bytes());
            ix
        });
        put(&cache, &by_dirs, &index.to_bytes());
        return Some((key, index));
    }
}

/// `list` with TeX Live's `trees` after it, as fontconfig lists them by
/// themselves, their faces not in the list already (docs/spec-xetex.md
/// §3.1: TeX Live's fonts by name, as on a system whose fontconfig has
/// TeX Live's `texlive-fontconfig.conf`).
fn add_trees(cache: &Path, [ot, tt]: &[PathBuf; 2], list: &mut String) {
    let tl_conf = cache.join("xetex-fonts.conf");
    let text = format!(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"fonts.dtd\">\n<fontconfig>\n  <dir>{}</dir>\n  <dir>{}</dir>\n  <cachedir>{}</cachedir>\n</fontconfig>\n",
        ot.display(),
        tt.display(),
        cache.join("fontconfig").display()
    );
    if std::fs::read_to_string(&tl_conf).ok().as_deref() != Some(text.as_str()) {
        put(cache, &tl_conf, text.as_bytes());
    }
    let Some(tl_list) = fc_list(Some(&tl_conf)) else {
        return;
    };
    // (a face by its file's real path: fontconfig may list TeX Live's
    // through a link, `/usr/share/fonts/texlive`)
    let real = |f: &str| std::fs::canonicalize(f).unwrap_or_else(|_| PathBuf::from(f));
    let have: std::collections::HashSet<(PathBuf, u32)> = faces(list)
        .into_iter()
        .map(|f| (real(&f.file), f.index))
        .collect();
    for line in tl_list.lines() {
        let mut f = line.splitn(3, '\t');
        let (Some(file), Some(index)) = (f.next(), f.next()) else {
            continue;
        };
        if !have.contains(&(real(file), index.parse().unwrap_or(u32::MAX))) {
            list.push_str(line);
            list.push('\n');
        }
    }
}

/// The index of the faces fontconfig listed.
fn index_of(listed: &[FcFace]) -> FontIndex {
    let mut index = FontIndex::default();
    for f in listed {
        let Some(mut e) = FontFile::open(Path::new(&f.file)).and_then(|o| o.face(&f.file, f.index))
        else {
            continue;
        };
        // (fontconfig's pattern for a variable font itself)
        if f.index == 0 && f.style_empty && f.fullname_empty && !e.names.is_empty() {
            e.flags |= phitex_otf::index::VARIABLE;
        }
        // (XeTeX reads fontconfig's weight, width and slant where the
        // face has no OS/2 weight and width)
        if e.os2.is_none_or(|(w, wd, _)| w == 0 && wd == 0) {
            e.fc_style = Some((f.weight, f.width, f.slant));
        }
        e.fc_names = Some(fc_names(&e));
        index.entries.push(e);
    }
    index
}

/// A font file read by ranges (`phitex_otf::scan`).
struct FontFile {
    file: std::fs::File,
    len: u64,
}

impl FontFile {
    fn open(p: &Path) -> Option<FontFile> {
        let file = std::fs::File::open(p).ok()?;
        let len = file
            .metadata()
            .ok()
            .filter(std::fs::Metadata::is_file)?
            .len();
        Some(FontFile { file, len })
    }

    fn at(&self, offset: u64, n: usize) -> Option<Vec<u8>> {
        use std::io::{Read as _, Seek as _};
        let mut f = &self.file;
        f.seek(std::io::SeekFrom::Start(offset)).ok()?;
        let mut b = Vec::new();
        f.take(n as u64).read_to_end(&mut b).ok()?;
        Some(b)
    }

    /// The entry of its face `index`, named at `path`.
    fn face(&self, path: &str, index: u32) -> Option<FaceEntry> {
        // (a WOFF: unpacked whole)
        if matches!(self.at(0, 4)?.as_slice(), b"wOFF" | b"wOF2") {
            let b = self.at(0, usize::try_from(self.len).ok()?)?;
            return Some(FaceEntry::read(path, Arc::from(b), index));
        }
        Some(scan::entry(path, self.len, index, &|o, n| self.at(o, n)))
    }
}

/// The faces of the font files (`.ttf`, `.otf`, `.ttc`, `.otc`) in `dirs`
/// and their subdirectories, by directory and path, a collection's in its
/// order; those `has` takes. A path with `/` on every system, as the
/// engine writes it.
fn scanned(dirs: &[PathBuf], has: &dyn Fn(&str) -> bool) -> Vec<FaceEntry> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for root in dirs {
        let mut files: Vec<PathBuf> = tree(std::slice::from_ref(root))
            .iter()
            .filter_map(|d| std::fs::read_dir(d).ok())
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|e| {
                    ["ttf", "otf", "ttc", "otc"]
                        .iter()
                        .any(|x| e.eq_ignore_ascii_case(x))
                })
            })
            .collect();
        files.sort();
        for p in files {
            let Some(name) = p.to_str().map(slashed).filter(|n| has(n)) else {
                continue;
            };
            let Some(f) = FontFile::open(&p) else {
                continue;
            };
            if !seen.insert(name.clone()) {
                continue;
            }
            for i in 0..scan::faces(&|o, n| f.at(o, n)) {
                out.extend(f.face(&name, i).map(scan::unlisted));
            }
        }
    }
    out
}

/// A path with `/` between its folders (Windows's `\` too).
pub fn slashed(p: &str) -> String {
    if cfg!(windows) {
        p.replace('\\', "/")
    } else {
        p.to_owned()
    }
}

/// `bytes` written at `path` in the cache, through a temporary file
/// renamed.
fn put(cache: &Path, path: &Path, bytes: &[u8]) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = cache.join(format!(".{name}.tmp"));
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// The file or directory at `p`, and its modification time.
fn mtime(p: &Path) -> Option<(std::fs::Metadata, u128)> {
    let m = std::fs::metadata(p).ok()?;
    let t = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |t| t.as_nanos());
    Some((m, t))
}

/// `roots` and the directories below them, each with its modification
/// time (`u128::MAX`: not there), by path.
fn walked(roots: &[PathBuf]) -> Vec<(PathBuf, u128)> {
    let mut seen = Vec::new();
    let mut stack: Vec<PathBuf> = roots.to_vec();
    // (a directory once, by its device and inode where there are such:
    // links to directories followed, as fontconfig follows them, without
    // a loop)
    let mut walked = std::collections::HashSet::new();
    while let Some(d) = stack.pop() {
        let Some((m, t)) = mtime(&d) else {
            seen.push((d, u128::MAX));
            continue;
        };
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt as _;
            (m.dev(), m.ino(), PathBuf::new())
        };
        #[cfg(not(unix))]
        let id = (0, 0, d.clone());
        if !walked.insert(id) {
            continue;
        }
        seen.push((d.clone(), t));
        if m.is_dir()
            && let Ok(rd) = std::fs::read_dir(&d)
        {
            for e in rd.flatten() {
                // (the entry's type from the directory, a link's by `stat`)
                let dir = e.file_type().is_ok_and(|t| {
                    t.is_dir()
                        || (t.is_symlink() && std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir()))
                });
                if dir {
                    stack.push(e.path());
                }
            }
        }
    }
    seen.sort();
    seen
}

/// A key of fontconfig's font list as its own cache would see it: the
/// configuration's files and the directories that hold them, each font
/// directory under the configuration's (and `extra`'s) with its
/// subdirectories, by path and modification time (a font added,
/// removed or renamed changes its directory's, as fontconfig's cache
/// checks it; a file or directory not there yet counts as absent), the
/// environment fontconfig reads, and `fc-list`'s file.
fn fc_key(conf: &fcconf::Config, extra: &[PathBuf]) -> u64 {
    let mut h = crate::tex::Fnv::new().add(&conf.key().to_le_bytes());
    let mut seen: Vec<(PathBuf, u128)> = Vec::new();
    for f in conf.files.iter().chain(&conf.conf_dirs) {
        seen.push((f.clone(), mtime(f).map_or(u128::MAX, |(_, t)| t)));
    }
    let dirs: Vec<PathBuf> = conf.font_dirs.iter().chain(extra).cloned().collect();
    seen.extend(walked(&dirs));
    seen.sort();
    for (d, t) in &seen {
        h = h
            .add(d.as_os_str().as_encoded_bytes())
            .add(&t.to_le_bytes());
    }
    let fc = std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join("fc-list"))
            .find(|f| f.is_file())
    });
    if let Some(f) = fc {
        let t = mtime(&f).map_or(0, |(_, t)| t);
        h = h
            .add(f.as_os_str().as_encoded_bytes())
            .add(&t.to_le_bytes());
    }
    h.0
}

/// fontconfig's configuration as far as its font list depends on it:
/// the files it reads and the font directories they name, found as
/// fontconfig finds them (`FcConfigFilename`, `<include>`, `<dir>`).
/// Read for [`fc_key`] alone: a directory or file named here that
/// fontconfig does not read only makes the key change more often, never
/// the list.
mod fcconf {
    use std::path::{Path, PathBuf};

    /// The environment fontconfig's configuration reads.
    const ENV: [&str; 6] = [
        "FONTCONFIG_FILE",
        "FONTCONFIG_PATH",
        "FONTCONFIG_SYSROOT",
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ];

    /// fontconfig's own configuration directory (its `FONTCONFIG_PATH`
    /// as built: `/etc/fonts` on Linux distributions, `/usr/local/etc/fonts`
    /// for a build of its own).
    const DEFAULT_DIRS: [&str; 2] = ["/etc/fonts", "/usr/local/etc/fonts"];

    #[derive(Default)]
    pub struct Config {
        /// The configuration files read (or looked for: `ignore_missing`).
        pub files: Vec<PathBuf>,
        /// The directories included whole (a `conf.d`): a file added there
        /// changes the directory's time.
        pub conf_dirs: Vec<PathBuf>,
        /// The font directories (`<dir>`), as named.
        pub font_dirs: Vec<PathBuf>,
    }

    fn var(name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|v| !v.is_empty())
    }

    fn home() -> Option<PathBuf> {
        var("HOME").map(PathBuf::from)
    }

    /// `~/x` as fontconfig expands it.
    fn tilde(s: &str) -> Option<PathBuf> {
        match s.strip_prefix('~') {
            Some(r) => Some(home()?.join(r.trim_start_matches('/'))),
            None => Some(PathBuf::from(s)),
        }
    }

    /// `$XDG_CONFIG_HOME` or `~/.config`; `$XDG_DATA_HOME` or `~/.local/share`.
    fn xdg(config: bool) -> Option<PathBuf> {
        let (v, d) = if config {
            ("XDG_CONFIG_HOME", ".config")
        } else {
            ("XDG_DATA_HOME", ".local/share")
        };
        var(v).map(PathBuf::from).or_else(|| Some(home()?.join(d)))
    }

    /// The text's XML entities fontconfig's parser (expat) decodes.
    fn unescape(s: &str) -> String {
        s.trim()
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    }

    /// An attribute's value in a start tag's text.
    fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
        let mut rest = tag;
        while let Some(i) = rest.find(name) {
            let before = rest[..i].chars().last();
            let after = rest[i + name.len()..].trim_start();
            rest = &rest[i + name.len()..];
            if !before.is_some_and(char::is_whitespace) {
                continue;
            }
            let Some(v) = after.strip_prefix('=') else {
                continue;
            };
            let v = v.trim_start();
            let q = v.chars().next()?;
            if q != '"' && q != '\'' {
                continue;
            }
            let v = &v[1..];
            return Some(&v[..v.find(q)?]);
        }
        None
    }

    impl Config {
        /// The configuration of this process's environment.
        pub fn read() -> Config {
            let mut c = Config::default();
            let path: Vec<PathBuf> = var("FONTCONFIG_PATH")
                .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
                .unwrap_or_default()
                .into_iter()
                .chain(DEFAULT_DIRS.iter().map(PathBuf::from))
                .collect();
            let name = var("FONTCONFIG_FILE").unwrap_or_else(|| "fonts.conf".to_owned());
            // (`FcConfigFilename`: `~/…`, an absolute name, else the first
            // directory of the configuration path that has it)
            let main = if name.starts_with('~') || name.starts_with('/') {
                tilde(&name)
            } else {
                path.iter()
                    .map(|d| d.join(&name))
                    .find(|p| p.is_file())
                    .or_else(|| path.first().map(|d| d.join(&name)))
            };
            let sysroot = var("FONTCONFIG_SYSROOT").map(PathBuf::from);
            if let Some(main) = main {
                let main = match &sysroot {
                    Some(r) if main.is_absolute() && !main.starts_with(r) => {
                        r.join(main.strip_prefix("/").unwrap_or(&main))
                    }
                    _ => main,
                };
                c.file(&main, 0);
            }
            if let Some(r) = &sysroot {
                c.font_dirs = c
                    .font_dirs
                    .iter()
                    .map(|d| {
                        if d.is_absolute() && !d.starts_with(r) {
                            r.join(d.strip_prefix("/").unwrap_or(d))
                        } else {
                            d.clone()
                        }
                    })
                    .collect();
            }
            c
        }

        /// The key of what was read: the files, the directories, the
        /// environment.
        pub fn key(&self) -> u64 {
            let mut h = crate::tex::Fnv::new();
            for v in ENV {
                h = h
                    .add(v.as_bytes())
                    .add(&[0])
                    .add(var(v).unwrap_or_default().as_bytes())
                    .add(&[0]);
            }
            for (k, list) in [
                (b'f', &self.files),
                (b'c', &self.conf_dirs),
                (b'd', &self.font_dirs),
            ] {
                for p in list {
                    h = h.add(&[k]).add(p.as_os_str().as_encoded_bytes()).add(&[0]);
                }
            }
            h.0
        }

        /// One configuration file (or a directory of them) read, at
        /// include depth `depth`.
        pub(super) fn file(&mut self, p: &Path, depth: usize) {
            if depth > 16 || self.files.iter().any(|f| f == p) {
                return;
            }
            if p.is_dir() {
                self.conf_dirs.push(p.to_path_buf());
                // (`FcConfigParseAndLoadDir`: the `*.conf` files in name order)
                let mut names: Vec<PathBuf> = std::fs::read_dir(p)
                    .map(|rd| rd.flatten().map(|e| e.path()).collect())
                    .unwrap_or_default();
                names.retain(|n| n.extension().is_some_and(|e| e == "conf"));
                names.sort();
                for n in names {
                    self.file(&n, depth + 1);
                }
                return;
            }
            self.files.push(p.to_path_buf());
            let Ok(text) = std::fs::read_to_string(p) else {
                return;
            };
            let here = p.parent().unwrap_or(Path::new("/")).to_path_buf();
            let mut rest = text.as_str();
            while let Some(i) = rest.find('<') {
                rest = &rest[i..];
                if let Some(r) = rest.strip_prefix("<!--") {
                    rest = r.find("-->").map_or("", |e| &r[e + 3..]);
                    continue;
                }
                let Some(close) = rest.find('>') else { break };
                let tag = &rest[1..close];
                rest = &rest[close + 1..];
                let elem = tag.split_whitespace().next().unwrap_or("");
                if (elem != "dir" && elem != "include") || tag.ends_with('/') {
                    continue;
                }
                let Some(end) = rest.find(&format!("</{elem}")) else {
                    break;
                };
                let body = unescape(&rest[..end]);
                rest = &rest[end..];
                if body.is_empty() {
                    continue;
                }
                let prefix = attr(tag, "prefix");
                let target = match prefix {
                    Some("xdg") => xdg(elem == "include").map(|b| b.join(&body)),
                    Some("relative") => Some(here.join(&body)),
                    _ if body.starts_with('~') => tilde(&body),
                    // (absolute as fontconfig takes it, `FcStrIsAbsFilename`:
                    // a leading `/` on every host, a drive's path on
                    // Windows too; `Path::is_absolute` alone on Windows
                    // took `/usr/share/fonts` as relative and joined it to
                    // the current directory's drive, `D:/usr/share/fonts`)
                    _ if body.starts_with('/') || Path::new(&body).is_absolute() => {
                        Some(PathBuf::from(&body))
                    }
                    // (a relative `<include>`: the configuration
                    // directory's; a relative `<dir>`: the current
                    // directory's, fontconfig's "default" and "cwd")
                    _ if elem == "include" => Some(here.join(&body)),
                    _ => std::env::current_dir().ok().map(|d| d.join(&body)),
                };
                let Some(target) = target else { continue };
                if elem == "include" {
                    self.file(&target, depth + 1);
                } else if !self.font_dirs.contains(&target) {
                    self.font_dirs.push(target);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fcconf::Config;

    /// fontconfig's configuration read for the key: `<include>`d files
    /// and directories (their `*.conf` in name order), `<dir>`s as
    /// fontconfig expands them, comments skipped.
    #[test]
    fn the_configuration_names_its_files_and_font_dirs() {
        let d = std::env::temp_dir().join(format!("phitex-fcconf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("conf.d")).expect("conf.d");
        let main = d.join("fonts.conf");
        std::fs::write(
            &main,
            "<?xml version=\"1.0\"?>\n<fontconfig>\n<!-- <dir>/not/this</dir> -->\n<dir>/usr/share/fonts</dir>\n<dir prefix=\"relative\">local-fonts</dir>\n<include ignore_missing=\"yes\">conf.d</include>\n<include ignore_missing=\"yes\">/no/such.conf</include>\n</fontconfig>\n",
        )
        .expect("fonts.conf");
        std::fs::write(
            d.join("conf.d/20-b.conf"),
            "<fontconfig><dir>/b &amp; c</dir></fontconfig>",
        )
        .expect("b");
        std::fs::write(
            d.join("conf.d/10-a.conf"),
            "<fontconfig><dir>/a</dir></fontconfig>",
        )
        .expect("a");
        std::fs::write(d.join("conf.d/README"), "<dir>/not/read</dir>").expect("readme");
        let mut c = Config::default();
        c.file(&main, 0);
        let s = |v: &[std::path::PathBuf]| {
            v.iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            s(&c.font_dirs),
            [
                "/usr/share/fonts".to_owned(),
                d.join("local-fonts").display().to_string(),
                "/a".to_owned(),
                "/b & c".to_owned()
            ]
        );
        assert_eq!(
            s(&c.files),
            [
                main.display().to_string(),
                d.join("conf.d").join("10-a.conf").display().to_string(),
                d.join("conf.d").join("20-b.conf").display().to_string(),
                "/no/such.conf".to_owned()
            ]
        );
        assert_eq!(s(&c.conf_dirs), [d.join("conf.d").display().to_string()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Every font of TeX Live's two trees read by ranges as from its
    /// whole file, each face: the same entry, a font the engine opens
    /// `LOADABLE` and no other.
    #[test]
    #[ignore = "heavy: reads every font of TeX Live"]
    fn a_font_by_ranges_is_the_font() {
        let out = std::process::Command::new("kpsewhich")
            .args(["-var-value", "TEXMFDIST"])
            .output()
            .expect("kpsewhich (TeX Live) on the test machine");
        let dist = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let dirs = ["opentype", "truetype"].map(|t| format!("{dist}/fonts/{t}").into());
        let (mut n, mut bad) = (0, Vec::new());
        let mut last: Option<(String, std::sync::Arc<[u8]>)> = None;
        for e in super::scanned(&dirs, &|_| true) {
            if last.as_ref().is_none_or(|(p, _)| *p != *e.path) {
                let b = std::fs::read(&*e.path).expect("a font");
                last = Some((e.path.to_string(), b.into()));
            }
            let b = last.as_ref().expect("read").1.clone();
            let whole = phitex_otf::index::FaceEntry::read(&e.path, b, e.index);
            n += 1;
            if phitex_otf::scan::unlisted(whole) != e {
                bad.push(format!("{} {}", e.path, e.index));
            }
        }
        assert!(n > 1000, "{n} faces");
        assert!(bad.is_empty(), "{} of {n}: {bad:?}", bad.len());
    }
}
