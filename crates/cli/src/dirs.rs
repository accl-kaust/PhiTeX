//! The user's directories for phitex's files: XDG's (`$XDG_CONFIG_HOME`
//! and the others, else under the home directory) on Unix; on Windows
//! the same variables where set, else the known folders, `%APPDATA%`
//! (settings, which roam with the user) and `%LOCALAPPDATA%` (the rest).

use std::path::{Component, Path, PathBuf};

/// What a directory holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Settings (`phitex.toml`).
    Config,
    /// What can be made again (`phitex clean --all` empties it).
    Cache,
    /// What phitex remembers (the news last shown).
    State,
    /// What an installer records (`install.json`).
    Data,
}

fn env(k: &str) -> Option<PathBuf> {
    std::env::var_os(k)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The home directory: `HOME`, else (Windows) `USERPROFILE`; a folder
/// that is there.
pub fn home() -> Option<PathBuf> {
    env("HOME")
        .or_else(|| {
            if cfg!(windows) {
                env("USERPROFILE")
            } else {
                None
            }
        })
        .filter(|h| h.is_dir())
}

/// phitex's directory of kind `k`: `$XDG_…_HOME/phitex`, else
/// `~/.config/phitex`, `~/.cache/phitex`, `~/.local/state/phitex`,
/// `~/.local/share/phitex`; on Windows `%APPDATA%\phitex` for settings,
/// else `%LOCALAPPDATA%\phitex` (data), `…\phitex\cache`, `…\phitex\state`.
pub fn phitex(k: Kind) -> Option<PathBuf> {
    let xdg = match k {
        Kind::Config => "XDG_CONFIG_HOME",
        Kind::Cache => "XDG_CACHE_HOME",
        Kind::State => "XDG_STATE_HOME",
        Kind::Data => "XDG_DATA_HOME",
    };
    if let Some(d) = env(xdg) {
        return Some(d.join("phitex"));
    }
    if cfg!(windows) {
        let d = match k {
            Kind::Config => env("APPDATA")?.join("phitex"),
            Kind::Data => env("LOCALAPPDATA")?.join("phitex"),
            Kind::Cache => env("LOCALAPPDATA")?.join("phitex").join("cache"),
            Kind::State => env("LOCALAPPDATA")?.join("phitex").join("state"),
        };
        return Some(d);
    }
    let h = home()?;
    Some(
        match k {
            Kind::Config => h.join(".config"),
            Kind::Cache => h.join(".cache"),
            Kind::State => h.join(".local").join("state"),
            Kind::Data => h.join(".local").join("share"),
        }
        .join("phitex"),
    )
}

/// Where the copy of a build's file `name` goes in `dir`, one of
/// phitex's own folders (`.phitex/compare/tex`, `.phitex/rejected`):
/// always under `dir`, whatever the name, which may be absolute (joined
/// as it is, it would be the user's own file) or climb out with `..`. A
/// project's file has its own name there; one from outside the project,
/// its path under `_outside`, its `..` as `_up`, so that two files never
/// share a copy.
#[must_use]
pub fn under(dir: &Path, name: &str) -> PathBuf {
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    let mut outside = false;
    for c in Path::new(name).components() {
        match c {
            Component::Normal(s) => parts.push(s.to_owned()),
            Component::CurDir => {}
            Component::RootDir => outside = true,
            // (Windows's drive or share, `C:`: its letters)
            Component::Prefix(p) => {
                outside = true;
                let p = p.as_os_str().to_string_lossy();
                parts.push(p.replace(['\\', '/', ':', '?'], "_").into());
            }
            Component::ParentDir => {
                if parts.last().is_some_and(|p| p != "_up") {
                    parts.pop();
                } else {
                    outside = true;
                    parts.push("_up".into());
                }
            }
        }
    }
    let mut out = dir.to_path_buf();
    if outside {
        out.push("_outside");
    }
    out.extend(parts);
    out
}

/// `file` (as the user or an editor named it) by its path from the
/// project's folder `root`, the current directory, where it is in it:
/// what the build, the viewer, the notes and the editors name it by. An
/// absolute path, one through a link to the folder and one with `..` are
/// all the same file's; the file itself may be a link (its own name is
/// kept). One that is not in the folder stays as it is.
#[must_use]
pub fn from_root(root: &Path, file: &str) -> String {
    let p = Path::new(file);
    if crate::shell::inside(file) {
        return file.to_owned();
    }
    let Some(name) = p.file_name() else {
        return file.to_owned();
    };
    let dir = root.join(p.parent().unwrap_or(Path::new("")));
    // (as written, which keeps a linked folder's name in the project;
    // else where the folders really are)
    let rel = dir
        .strip_prefix(root)
        .ok()
        .filter(|r| r.components().all(|c| matches!(c, Component::Normal(_))))
        .map(Path::to_path_buf)
        .or_else(|| {
            let (dir, root) = (dir.canonicalize().ok()?, root.canonicalize().ok()?);
            dir.strip_prefix(root).ok().map(Path::to_path_buf)
        });
    match rel {
        Some(r) => r
            .iter()
            .chain([name])
            .map(|c| c.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
        None => file.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_stays_under_its_folder() {
        let d = Path::new("/p/.phitex/compare/tex");
        // (compared as paths: Windows's separator is another)
        let at = |n: &str, copy: &str| {
            let p = under(d, n);
            assert!(
                p.starts_with(d) && p.components().all(|c| c != Component::ParentDir),
                "{n}: {}",
                p.display()
            );
            assert_eq!(p.strip_prefix(d).unwrap(), Path::new(copy), "{n}");
        };
        at("main.tex", "main.tex");
        at("./ch/one.tex", "ch/one.tex");
        at("ch/../main.tex", "main.tex");
        at("/p/main.tex", "_outside/p/main.tex");
        at("../common/x.tex", "_outside/_up/common/x.tex");
        at("../../x.tex", "_outside/_up/_up/x.tex");
        at("a/../../x.tex", "_outside/_up/x.tex");
        at("/../x.tex", "_outside/_up/x.tex");
        #[cfg(windows)]
        {
            at(r"C:\p\main.tex", "_outside/C_/p/main.tex");
            at(r"ch\..\..\x.tex", "_outside/_up/x.tex");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_file_by_its_path_from_a_windows_root() {
        let root = Path::new(r"C:\phitex-no-such\p");
        let at = |f: &str| from_root(root, f);
        assert_eq!(at(r"C:\phitex-no-such\p\main.tex"), "main.tex");
        assert_eq!(at("C:/phitex-no-such/p/sub/main.tex"), "sub/main.tex");
        let out = r"C:\phitex-no-such\away\main.tex";
        assert_eq!(at(out), out);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_by_its_path_from_the_root() {
        let top = std::env::temp_dir().join(format!("phitex-from-root-{}", std::process::id()));
        let (root, away) = (top.join("root"), top.join("away"));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&away).unwrap();
        std::os::unix::fs::symlink(&root, top.join("link")).unwrap();
        std::os::unix::fs::symlink(&away, root.join("linked")).unwrap();
        let abs = |p: PathBuf| from_root(&root, &p.to_string_lossy());
        assert_eq!(from_root(&root, "sub/main.tex"), "sub/main.tex");
        assert_eq!(from_root(&root, "sub/../main.tex"), "main.tex");
        assert_eq!(from_root(&root, "../root/main.tex"), "main.tex");
        assert_eq!(abs(root.join("main.tex")), "main.tex");
        assert_eq!(abs(root.join("sub/main.tex")), "sub/main.tex");
        assert_eq!(abs(top.join("link/sub/main.tex")), "sub/main.tex");
        // (a folder of the project that is a link: named as the project does)
        assert_eq!(abs(root.join("linked/main.tex")), "linked/main.tex");
        // (not in the project: as it was named)
        let out = away.join("main.tex").to_string_lossy().into_owned();
        assert_eq!(from_root(&root, &out), out);
        assert_eq!(from_root(&root, "../away/main.tex"), "../away/main.tex");
        let _ = std::fs::remove_dir_all(&top);
    }
}
