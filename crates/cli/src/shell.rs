//! The native runner of `\write18`'s commands (`phitex_tex::ShellHook`,
//! docs/note-shell-hook.md): `/bin/sh -c` (Windows: `cmd.exe /c`, as
//! web2c's `system` runs them there) in a fresh scratch directory
//! per call holding only the files the engine hands it, with kpathsea's
//! variables exported (latexminted's `latexrestricted` finds TeX Live by
//! `SELFAUTOLOC`) and the document's directory first on `TEXINPUTS`, so
//! `kpsewhich` finds the project's files (read only, untracked).
//! (Self-contained: the engine's tests run TeX Live's commands with it,
//! `crates/engines/tex/tests/latex.rs`.)

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use phitex_tex::{ShellHook, ShellRan};

/// Runs a command as a process (`/bin/sh -c`).
pub struct ProcessHook {
    /// The variables the command's environment gets.
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
}

impl ProcessHook {
    /// The runner for a document in directory `doc_dir`, the commands'
    /// environment with kpathsea's variables `exported` (its `xputenv`s:
    /// `SELFAUTOLOC` and the others, `progname`, `engine`).
    pub fn new<'a>(
        doc_dir: &Path,
        exported: impl Iterator<Item = (&'a [u8], &'a [u8])>,
    ) -> ProcessHook {
        let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> = exported
            .map(|(a, b)| (os_string(a), os_string(b)))
            .collect();
        env.sort();
        // (the project's files found by kpsewhich, the document's
        // directory first, then the default path: the trailing separator)
        let dir = std::path::absolute(doc_dir).unwrap_or_else(|_| doc_dir.to_path_buf());
        let mut inputs = dir.into_os_string();
        inputs.push(PATH_SEP);
        if let Some(t) = std::env::var_os("TEXINPUTS") {
            inputs.push(t);
        }
        env.push(("TEXINPUTS".into(), inputs));
        ProcessHook { env }
    }

    /// The commands' search variables `vars` (a `.latexmkrc`'s, as latexmk
    /// exports them to the engine and so to its commands): TEXINPUTS's
    /// after the document's directory.
    #[must_use]
    pub fn with_vars(mut self, vars: &[(String, String)]) -> ProcessHook {
        for (name, value) in vars {
            let value: std::ffi::OsString = if name == "TEXINPUTS" {
                let dir = self
                    .env
                    .iter()
                    .find(|(k, _)| k == "TEXINPUTS")
                    .and_then(|(_, v)| v.to_str())
                    .and_then(|v| v.split(PATH_SEP).next())
                    .unwrap_or("")
                    .to_owned();
                format!("{dir}{PATH_SEP}{value}").into()
            } else {
                value.into()
            };
            self.env.retain(|(k, _)| k != name.as_str());
            self.env.push((name.into(), value));
        }
        self
    }
}

/// kpathsea's separator of a search path's elements (`ENV_SEP`).
const PATH_SEP: &str = if cfg!(windows) { ";" } else { ":" };

/// kpathsea's bytes as an operating-system string (Windows: UTF-8).
fn os_string(b: &[u8]) -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(b).to_owned()
    }
    #[cfg(not(unix))]
    String::from_utf8_lossy(b).into_owned().into()
}

/// The shell running `command`, as C's `system` runs it: `/bin/sh -c`;
/// on Windows `cmd.exe /d /s /c "command"` (`/s`: the quotes around it
/// dropped and the rest as typed, Rust's own quoting kept out of it).
fn shell(command: &str) -> std::process::Command {
    #[cfg(unix)]
    {
        let mut c = std::process::Command::new("/bin/sh");
        c.arg("-c").arg(command);
        c
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let cmd = std::env::var_os("COMSPEC")
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| "cmd.exe".into());
        let mut c = std::process::Command::new(cmd);
        c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{command}\""));
        c
    }
}

/// `status` as C's `system` returns it on Unix (the engine's status):
/// Windows's exit code shifted as a wait status's is (one past a byte,
/// an NTSTATUS's, as 255: still a failure). `cmd.exe` says a command it
/// does not find, and exits 1, as Windows's `system` returns it to TeX.
fn wait_status(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.into_raw()
    }
    #[cfg(windows)]
    match status.code() {
        None => 127 << 8,
        Some(c) => i32::from(u8::try_from(c).unwrap_or(255)) << 8,
    }
}

/// A scratch directory of its own per call.
static CALLS: AtomicU64 = AtomicU64::new(0);

/// Whether reading a file moves its access time here (not `noatime`):
/// probed once, on a file of the process's own, read as this process
/// reads and as a command reads it (`cat` copying it: coreutils copies
/// with `copy_file_range`, which leaves the access time alone on some
/// file systems, overlayfs among them, so a command's reads there are
/// not seen and the files it read would be taken for unread).
fn atime_moves() -> bool {
    static MOVES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *MOVES.get_or_init(|| {
        let d = scratch();
        let ok = (|| -> std::io::Result<bool> {
            std::fs::create_dir_all(&d)?;
            let p = d.join("probe");
            std::fs::write(&p, b"probe")?;
            unread(&p)?;
            let _ = std::fs::read(&p)?;
            if !was_read(&p) {
                return Ok(false);
            }
            unread(&p)?;
            let copied = shell(if cfg!(windows) {
                "type probe > copy"
            } else {
                "cat probe > copy"
            })
            .current_dir(&d)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
            Ok(copied.success() && was_read(&p))
        })()
        .unwrap_or(false);
        let _ = std::fs::remove_dir_all(&d);
        ok
    })
}

fn scratch() -> PathBuf {
    let n = CALLS.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("phitex-shell-{}-{n}", std::process::id()))
}

/// The access time of `p` set to the epoch: a read moves it (relatime
/// moves an access time older than a day).
fn unread(p: &Path) -> std::io::Result<()> {
    let f = std::fs::File::open(p)?;
    f.set_times(std::fs::FileTimes::new().set_accessed(SystemTime::UNIX_EPOCH))
}

fn was_read(p: &Path) -> bool {
    std::fs::metadata(p)
        .and_then(|m| m.accessed())
        .is_ok_and(|t| t != SystemTime::UNIX_EPOCH)
}

/// The files under `root` by their `/`-separated paths relative to it,
/// and the directories (hidden ones skipped; at most 100 000 entries).
fn tree(root: &Path) -> (Vec<String>, Vec<PathBuf>) {
    let (mut files, mut dirs) = (Vec::new(), vec![root.to_path_buf()]);
    let mut todo = vec![(root.to_path_buf(), String::new())];
    let mut seen = 0usize;
    while let Some((d, rel)) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            seen += 1;
            if seen > 100_000 {
                return (files, dirs);
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                if !name.starts_with('.') {
                    dirs.push(e.path());
                    todo.push((e.path(), r));
                }
            } else if t.is_file() {
                files.push(r);
            }
        }
    }
    files.sort();
    (files, dirs)
}

/// Why the shell did not run the command at all: its own 127 (not
/// found) and 126 (found but not runnable), its message the why; any
/// other status is the command's own, which says its errors (empty).
fn shell_why(status: i32, stderr: &[u8]) -> String {
    #[cfg(unix)]
    let code = {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(status).code()
    };
    // (Windows: [`wait_status`]'s, never signalled)
    #[cfg(not(unix))]
    let code = Some(status >> 8);
    match code {
        Some(c @ (126 | 127)) => {
            let said = String::from_utf8_lossy(stderr);
            let said = said.lines().rev().find(|l| !l.trim().is_empty());
            said.map_or_else(
                || format!("the shell could not run it (status {c})"),
                |l| l.trim().to_owned(),
            )
        }
        _ => String::new(),
    }
}

/// A name that stays inside the directory it is joined to (the scratch
/// directory of a command, the review's workspace).
pub(crate) fn inside(name: &str) -> bool {
    let p = Path::new(name);
    !name.is_empty()
        && !p.is_absolute()
        && p.components().all(|c| {
            matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
}

impl ShellHook for ProcessHook {
    fn run(&self, command: &str, files: &[(String, Arc<[u8]>)]) -> ShellRan {
        let track = atime_moves();
        let dir = scratch();
        // (not run at all: `system`'s 127, and why, which the engine says)
        let fail = |why: String| ShellRan {
            status: 127 << 8,
            why,
            ..ShellRan::default()
        };
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return fail(format!("its working directory could not be made: {e}"));
        }
        let given: Vec<&(String, Arc<[u8]>)> = files.iter().filter(|(n, _)| inside(n)).collect();
        for (n, b) in &given {
            let p = dir.join(n);
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&p, &b[..]);
        }
        // (every access time at the epoch, files and directories, after
        // all are written)
        let (_, dirs) = tree(&dir);
        let mut track = track;
        for p in given
            .iter()
            .map(|(n, _)| dir.join(n))
            .chain(dirs.iter().cloned())
        {
            track &= unread(&p).is_ok();
        }
        let mut cmd = shell(command);
        cmd.current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        // (`system`'s status: the shell's own 127 when it cannot start)
        // (and its standard output, which a piped input reads)
        let (status, stdout, stderr) = match cmd.output() {
            Ok(o) => (wait_status(o.status), o.stdout, o.stderr),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                return fail(format!("the shell could not start: {e}"));
            }
        };
        let why = shell_why(status, &stderr);
        // (what it read, before this reads anything back: a directory
        // listed, all of it)
        let read = if track && !dirs.iter().any(|d| d.is_dir() && was_read(d)) {
            Some(
                given
                    .iter()
                    .filter(|(n, _)| was_read(&dir.join(n)))
                    .map(|(n, _)| n.clone())
                    .collect(),
            )
        } else {
            None
        };
        let (after, _) = tree(&dir);
        // (a given file it removed or changed counts as read: what it did
        // may hang on what it was)
        let read = read.map(|mut r: Vec<String>| {
            for (n, b) in &given {
                let gone = !dir.join(n).is_file();
                let changed = !gone && std::fs::read(dir.join(n)).is_ok_and(|x| x[..] != b[..]);
                if (gone || changed) && !r.contains(n) {
                    r.push(n.clone());
                }
            }
            r
        });
        let mut wrote = Vec::new();
        for n in &after {
            let Ok(b) = std::fs::read(dir.join(n)) else {
                continue;
            };
            if given
                .iter()
                .any(|(m, g)| m.strip_prefix("./").unwrap_or(m) == n && g[..] == b[..])
            {
                continue;
            }
            wrote.push((n.clone(), b));
        }
        let removed = given
            .iter()
            .map(|(n, _)| n.strip_prefix("./").unwrap_or(n).to_owned())
            .filter(|n| !after.contains(n))
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        ShellRan {
            status,
            wrote,
            removed,
            read,
            stdout,
            why,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command over the files it is handed: what it wrote, changed and
    /// removed, and what it read.
    #[test]
    #[cfg(unix)]
    fn runs_over_the_files_given() {
        let h = ProcessHook::new(Path::new("."), std::iter::empty());
        let files: Vec<(String, Arc<[u8]>)> = vec![
            ("a.txt".into(), Arc::from(&b"alpha\n"[..])),
            ("b.txt".into(), Arc::from(&b"beta\n"[..])),
            ("sub/c.txt".into(), Arc::from(&b"gamma\n"[..])),
        ];
        let r = h.run(
            "cat a.txt > out/../made.txt; rm sub/c.txt; echo x >> b.txt",
            &files,
        );
        // (`out/` does not exist: the shell fails that redirection)
        assert_eq!(r.removed, vec!["sub/c.txt".to_owned()]);
        assert!(
            r.wrote
                .iter()
                .any(|(n, b)| n == "b.txt" && b == b"beta\nx\n")
        );
        let r = h.run("cat a.txt > made.txt", &files);
        assert_eq!(r.status, 0);
        assert_eq!(r.wrote, vec![("made.txt".to_owned(), b"alpha\n".to_vec())]);
        assert_eq!(r.removed, Vec::<String>::new());
        if let Some(read) = &r.read {
            assert_eq!(read, &vec!["a.txt".to_owned()]);
        }
        let r = h.run("exit 3", &files);
        assert_eq!((r.status, r.why.as_str()), (3 << 8, ""));
        // (a program not found never ran: the shell's 127, its message the why)
        let r = h.run("phitex-no-such-program-here 'x'", &files);
        assert_eq!(r.status, 127 << 8);
        assert!(
            r.why.contains("phitex-no-such-program-here") && r.why.contains("not found"),
            "{:?}",
            r.why
        );
    }

    /// Windows: `cmd.exe`'s commands over the files handed, its exit
    /// codes as wait statuses, a command not found a failure.
    #[test]
    #[cfg(windows)]
    fn runs_in_cmd() {
        let h = ProcessHook::new(Path::new("."), std::iter::empty());
        let files: Vec<(String, Arc<[u8]>)> = vec![
            ("a.txt".into(), Arc::from(&b"alpha\r\n"[..])),
            ("sub/c.txt".into(), Arc::from(&b"gamma\r\n"[..])),
        ];
        let r = h.run("type a.txt > made.txt && del sub\\c.txt", &files);
        assert_eq!(r.status, 0, "{:?}", r.why);
        assert_eq!(
            r.wrote,
            vec![("made.txt".to_owned(), b"alpha\r\n".to_vec())]
        );
        assert_eq!(r.removed, vec!["sub/c.txt".to_owned()]);
        let r = h.run("exit 3", &files);
        assert_eq!((r.status, r.why.as_str()), (3 << 8, ""));
        let r = h.run("phitex-no-such-program-here x", &files);
        assert_ne!(r.status, 0);
    }
}
