//! `phitex watch` sees every file its build read change on disk, on every
//! system (Linux's inotify, macOS's `FSEvents`, Windows's
//! `ReadDirectoryChangesW`): an image, a figure in a subfolder, a file read
//! through a symbolic link to a folder elsewhere and an `\input` file,
//! each saved over in place and by renaming a new file over it (an
//! editor's atomic save), the document's text untouched. Each change is
//! a new build whose PDF is the clean build's of the files as they are
//! then. Headless and as an editor's language server (`--lsp`, the
//! document open in the editor, its folder named through a symbolic
//! link as an editor that opened it so has it). No TeX Live: `-ini`
//! documents, the images pdfTeX's own fixtures, a `texmf.cnf` of one
//! line ([`env`]).

use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long a change may take to reach the PDF.
const CHANGE_LIMIT: Duration = Duration::from_secs(30);

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_phitex")
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../oracle/fixtures/pdf")
        .join(name)
}

/// A fresh directory for a test's run.
fn scratch(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("watch-files")
        .join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("a scratch directory");
    d
}

/// Two images, their PDFs' streams different.
fn images() -> [Vec<u8>; 2] {
    ["png-gray.png", "png-rgb16.png"].map(|n| std::fs::read(fixture(n)).expect("a PNG fixture"))
}

/// The two texts of the `\input` file.
const PARTS: [&str; 2] = ["\\pdfinfo{/Subject (one)}\n", "\\pdfinfo{/Subject (two)}\n"];

/// The files a build reads, as the project names them, and whether the
/// system can make the symbolic link the last one is read through.
fn files() -> Vec<&'static str> {
    let mut f = vec!["part.tex", "fig.png", "figs/sub.png"];
    if cfg!(unix) {
        f.push("linked/far.png");
    }
    f
}

/// The document: `part.tex` input, the images shipped.
fn document() -> String {
    let mut s = String::from(
        "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1 \\pdfcompresslevel=0\n\
         \\pdfpagewidth=100bp \\pdfpageheight=100bp\n\
         \\input part\n\
         \\shipout\\hbox{",
    );
    for f in files().iter().filter(|f| !is_tex(f)) {
        let _ = writeln!(
            s,
            "\\pdfximage width 20bp {{{f}}}\\pdfrefximage\\pdflastximage"
        );
    }
    s.push_str("}\n\\end\n");
    s
}

/// The project in `root`: `doc.tex` and its files, each in its state
/// `state[i]` (0 or 1); `linked` a symbolic link to `../elsewhere`
/// (beside `root`) on Unix.
fn lay_out(root: &Path, state: &[usize]) {
    std::fs::create_dir_all(root.join("figs")).expect("figs");
    std::fs::write(root.join("doc.tex"), document()).expect("the document");
    if cfg!(unix) {
        let far = root.with_file_name(format!(
            "{}-elsewhere",
            root.file_name().unwrap().to_string_lossy()
        ));
        std::fs::create_dir_all(&far).expect("the folder elsewhere");
        if !root.join("linked").exists() {
            link(&far, &root.join("linked"));
        }
    }
    for (f, &k) in files().iter().zip(state) {
        std::fs::write(root.join(f), content(f, k)).expect("a file");
    }
}

/// A symbolic link at `at` to `to` (Unix only: Windows's need a
/// privilege).
fn link(to: &Path, at: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, at).expect("a symbolic link");
    #[cfg(not(unix))]
    unreachable!("no links made off Unix: {} {}", to.display(), at.display());
}

fn is_tex(file: &str) -> bool {
    Path::new(file).extension().is_some_and(|e| e == "tex")
}

fn content(file: &str, k: usize) -> Vec<u8> {
    if is_tex(file) {
        PARTS[k].as_bytes().to_vec()
    } else {
        images()[k].clone()
    }
}

/// `c` run as the tests run it: its own home and cache, the dates fixed,
/// the raw file events logged, and a TeX Live of one `texmf.cnf` that
/// names a tree with nothing in it (a `-ini` document reads only its
/// own files).
fn env<'a>(c: &'a mut Command, dir: &Path) -> &'a mut Command {
    let home = dir.join("home");
    let cnf = dir.join("texmf-cnf");
    let tree = dir.join("texmf");
    let _ = std::fs::create_dir_all(&home);
    let _ = std::fs::create_dir_all(&cnf);
    let _ = std::fs::create_dir_all(&tree);
    let _ = std::fs::write(
        cnf.join("texmf.cnf"),
        format!(
            "TEXMF = {}\nTEXINPUTS = .\n",
            tree.to_string_lossy().replace('\\', "/")
        ),
    );
    c.env("PHITEX_CACHE_DIR", dir.join("cache"))
        .env("TEXMFCNF", &cnf)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("APPDATA", &home)
        .env_remove("XDG_CONFIG_HOME")
        .env("XDG_RUNTIME_DIR", &home)
        .env("SOURCE_DATE_EPOCH", "0")
        .env("FORCE_SOURCE_DATE", "1")
        .env("PHITEX_WATCH_EVENTS", "1")
        .env_remove("PHITEX_COMPAT")
        .env_remove("TEXINPUTS")
}

/// The clean build's PDF of the project with its files in `state`.
fn clean(dir: &Path, state: &[usize]) -> Vec<u8> {
    let root = dir.join(format!(
        "clean-{}",
        state.iter().map(ToString::to_string).collect::<String>()
    ));
    let pdf = root.join("doc.pdf");
    if let Ok(b) = std::fs::read(&pdf) {
        return b;
    }
    lay_out(&root, state);
    let out = env(&mut Command::new(bin()), dir)
        .current_dir(&root)
        .args(["build", "--no-synctex", "--ini", "--etex", "doc.tex"])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "the clean build of {state:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(&pdf).expect("the clean PDF")
}

/// A running watch, its standard error kept in a file and its standard
/// output drained (its lines kept), killed when dropped.
struct Watch {
    child: Child,
    err: PathBuf,
    out: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl Watch {
    fn said(&self) -> String {
        format!(
            "its output:\n{}\nits standard error:\n{}",
            self.out.lock().unwrap().join("\n"),
            std::fs::read_to_string(&self.err).unwrap_or_default()
        )
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(dir: &Path, cwd: &Path, args: &[&str], lsp: bool) -> Watch {
    let err = dir.join(if lsp { "lsp.stderr" } else { "watch.stderr" });
    let mut child = env(&mut Command::new(bin()), dir)
        .current_dir(cwd)
        .arg("watch")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&err).expect("a file for its errors"))
        .spawn()
        .expect("phitex watch runs");
    let out: std::sync::Arc<std::sync::Mutex<Vec<String>>> = std::sync::Arc::default();
    let stdout = child.stdout.take().expect("its output");
    let kept = out.clone();
    std::thread::spawn(move || {
        if !lsp {
            for l in BufReader::new(stdout).lines().map_while(Result::ok) {
                kept.lock().unwrap().push(l);
            }
            return;
        }
        // (the server's messages, framed)
        let mut r = BufReader::new(stdout);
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
                if let Some((k, v)) = h.split_once(':')
                    && k.eq_ignore_ascii_case("content-length")
                {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut b = vec![0; len];
            if r.read_exact(&mut b).is_err() {
                return;
            }
            kept.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&b).into_owned());
        }
    });
    Watch { child, err, out }
}

fn lsp_send(w: &mut Watch, v: &serde_json::Value) {
    let b = v.to_string();
    let i = w.child.stdin.as_mut().expect("its input");
    write!(i, "Content-Length: {}\r\n\r\n{b}", b.len()).expect("the server reads");
    i.flush().expect("the server reads");
}

fn uri(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

/// Waits for `pdf` to be `want`: the watch's PDF after `what`.
fn wait_for(w: &Watch, pdf: &Path, want: &[u8], what: &str) {
    let end = Instant::now() + CHANGE_LIMIT;
    loop {
        if std::fs::read(pdf).is_ok_and(|b| b == want) {
            return;
        }
        assert!(
            Instant::now() < end,
            "{what}: the watch's PDF is not the clean build's after {CHANGE_LIMIT:?} ({}); {}",
            if pdf.exists() {
                "a PDF there"
            } else {
                "no PDF"
            },
            w.said()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The changes, each file in place then by a rename over it, on the
/// watch `w` of the project at `root` (as the watch knows it: `at`).
fn change_each(dir: &Path, w: &Watch, at: &Path) {
    let pdf = at.join("doc.pdf");
    let mut state = vec![0; files().len()];
    wait_for(w, &pdf, &clean(dir, &state), "the first build");
    for (i, f) in files().iter().enumerate() {
        for how in [
            "in place",
            "in place in two writes 0.3 s apart",
            "by a rename over it",
            "removed, a build made without it, and written anew",
        ] {
            let before = clean(dir, &state);
            state[i] = 1 - state[i];
            assert!(
                clean(dir, &state) != before,
                "{f}'s change changes no byte of the clean PDF"
            );
            let p = at.join(f);
            let bytes = content(f, state[i]);
            if how.starts_with("in place") {
                // (truncated and written, the same file; a program that
                // writes a large file in pieces, a pause between them)
                let mut h = std::fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&p)
                    .expect("the file");
                if how == "in place" {
                    h.write_all(&bytes).expect("written");
                } else {
                    let half = bytes.len() / 2;
                    h.write_all(&bytes[..half]).expect("written");
                    h.flush().expect("written");
                    std::thread::sleep(Duration::from_millis(300));
                    h.write_all(&bytes[half..]).expect("written");
                }
            } else if how.starts_with("removed") {
                // (gone longer than a watch waits for a file removed to
                // come back: a build made while it is not there)
                std::fs::remove_file(&p).expect("removed");
                std::thread::sleep(Duration::from_millis(800));
                std::fs::write(&p, &bytes).expect("written anew");
            } else {
                // (a new file beside it, renamed to its name)
                let tmp = p.with_file_name(".phitex-test-save.tmp");
                std::fs::write(&tmp, &bytes).expect("the new file");
                std::fs::rename(&tmp, &p).expect("renamed over");
            }
            wait_for(w, &pdf, &clean(dir, &state), &format!("{f} saved {how}"));
        }
    }
}

/// Headless: `phitex watch --write --exact-pdf doc.tex`.
#[test]
fn watch_rebuilds_on_every_file_saved_over() {
    let dir = scratch("headless");
    let root = dir.join("project");
    lay_out(&root, &vec![0; files().len()]);
    let mut w = start(
        &dir,
        &root,
        &[
            "--write",
            "--exact-pdf",
            "--json",
            "--no-view",
            "--ini",
            "--etex",
            "doc.tex",
        ],
        false,
    );
    change_each(&dir, &w, &root);
    if let Some(i) = w.child.stdin.as_mut() {
        let _ = i.write_all(b"q\n");
    }
}

/// As an editor's language server (`--lsp`), the document open in the
/// editor and its folder named as the editor has it: through a symbolic
/// link to it on Unix (a folder opened by another path: macOS's
/// `/var` for `/private/var`, a synced folder's link).
#[test]
fn watch_lsp_rebuilds_on_every_file_saved_over() {
    use serde_json::json;
    let dir = scratch("lsp");
    let real = dir.join("project");
    lay_out(&real, &vec![0; files().len()]);
    let root = if cfg!(unix) {
        let alias = dir.join("alias");
        link(&real, &alias);
        alias
    } else {
        real.clone()
    };
    let mut w = start(
        &dir,
        &root,
        &[
            "--write",
            "--exact-pdf",
            "--lsp",
            "--ini",
            "--etex",
            "doc.tex",
        ],
        true,
    );
    lsp_send(
        &mut w,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "processId": null,
            "rootUri": uri(&root),
            "capabilities": {"window": {"workDoneProgress": true}},
        }}),
    );
    lsp_send(
        &mut w,
        &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    );
    lsp_send(
        &mut w,
        &json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": uri(&root.join("doc.tex")), "languageId": "latex", "version": 1, "text": document()},
        }}),
    );
    change_each(&dir, &w, &root);
    lsp_send(
        &mut w,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}),
    );
    lsp_send(&mut w, &json!({"jsonrpc": "2.0", "method": "exit"}));
}

/// The document of [`watch_goes_on_past_entries_it_cannot_read`]: its
/// `\input` file and an image read through a link to a file.
#[cfg(unix)]
fn linked_document() -> String {
    "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1 \\pdfcompresslevel=0\n\
     \\pdfpagewidth=100bp \\pdfpageheight=100bp\n\
     \\input part\n\
     \\shipout\\hbox{\\pdfximage width 20bp {lnk.png}\\pdfrefximage\\pdflastximage\
     \\pdfximage width 20bp {figs/sub.png}\\pdfrefximage\\pdflastximage}\n\
     \\end\n"
        .to_owned()
}

/// The clean build's PDF of [`linked_document`] with `part.tex`, the
/// image behind `lnk.png` and `figs/sub.png` in states `s` (0 or 1).
#[cfg(unix)]
fn linked_clean(dir: &Path, s: [usize; 3]) -> Vec<u8> {
    let root = dir.join(format!("clean-{}{}{}", s[0], s[1], s[2]));
    let pdf = root.join("doc.pdf");
    if let Ok(b) = std::fs::read(&pdf) {
        return b;
    }
    std::fs::create_dir_all(root.join("figs")).expect("figs");
    std::fs::write(root.join("doc.tex"), linked_document()).expect("the document");
    std::fs::write(root.join("part.tex"), PARTS[s[0]]).expect("part");
    std::fs::write(root.join("lnk.png"), &images()[s[1]]).expect("the image");
    std::fs::write(root.join("figs/sub.png"), &images()[s[2]]).expect("the image");
    let out = env(&mut Command::new(bin()), dir)
        .current_dir(&root)
        .args(["build", "--no-synctex", "--ini", "--etex", "doc.tex"])
        .output()
        .expect("phitex build runs");
    assert!(
        out.status.success(),
        "the clean build of {s:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(&pdf).expect("the clean PDF")
}

/// What can't be read, all over the tree at `root` ([`watch_goes_on_past_entries_it_cannot_read`]):
/// links to nowhere, loops, a link to itself, one up and one out, a folder
/// and a file not readable, a FIFO, a socket (kept while it is held), long,
/// Unicode and non-UTF-8 names.
#[cfg(unix)]
fn lay_unreadable(dir: &Path, root: &Path) -> Option<std::os::unix::net::UnixListener> {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    // (what can't be read, all over the tree)
    std::fs::create_dir_all(root.join("archive")).expect("archive");
    link(Path::new("missing.tex"), &root.join("archive/stale.tex"));
    link(Path::new("no-such-folder"), &root.join("gone"));
    link(Path::new("loop-b"), &root.join("loop-a"));
    link(Path::new("loop-a"), &root.join("loop-b"));
    link(Path::new("self"), &root.join("self"));
    link(Path::new(".."), &root.join("figs/up"));
    let far = dir.join("elsewhere");
    std::fs::create_dir_all(&far).expect("elsewhere");
    std::fs::write(far.join("x.tex"), "x").expect("x");
    link(&far, &root.join("out"));
    std::fs::create_dir_all(root.join("locked/inner")).expect("locked");
    std::fs::write(root.join("locked/inner/a.tex"), "a").expect("a");
    std::fs::write(root.join("locked.tex"), "secret").expect("locked.tex");
    let fifo = Command::new("mkfifo").arg(root.join("pipe.tex")).status();
    assert!(fifo.is_ok_and(|s| s.success()), "mkfifo");
    // (a socket, where its path is short enough: macOS's take 104 bytes)
    let sock = std::os::unix::net::UnixListener::bind(root.join("sock.tex")).ok();
    let long = "l".repeat(255);
    std::fs::create_dir_all(root.join(&long)).expect("a long name");
    std::fs::write(root.join(&long).join("x.tex"), "x").expect("x");
    std::fs::create_dir_all(root.join("thèse #1 ü/ä b")).expect("Unicode names");
    // (a name not UTF-8, where the file system takes one: macOS's refuses it)
    let bad = std::ffi::OsStr::from_bytes(b"bad-\xff\xfe");
    if std::fs::create_dir_all(root.join(bad)).is_ok() {
        std::fs::write(root.join(bad).join("y.tex"), "y").expect("y");
    }
    std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000))
        .expect("chmod");
    std::fs::set_permissions(
        root.join("locked.tex"),
        std::fs::Permissions::from_mode(0o000),
    )
    .expect("chmod");
    sock
}

/// A folder whose tree holds entries that can't be read (issue #61):
/// links that lead nowhere (to a file and to a folder), a loop of two
/// links and one to itself, a link back up to the folder and one out of
/// it, a folder and a file not readable, a FIFO and a socket, a name of
/// 255 bytes, names in Unicode, with spaces and `#`, and one not UTF-8.
/// The watch starts, says once what it can't read, builds, and sees every
/// change after: a file saved over, the folder of a figure removed and
/// made again, the file behind a link removed (the link dangling) and
/// written again, a folder made after it began.
#[cfg(unix)]
#[test]
fn watch_goes_on_past_entries_it_cannot_read() {
    use std::os::unix::fs::PermissionsExt as _;
    // (a run stopped midway left its folder unreadable: readable again, removed)
    let _ = std::fs::set_permissions(
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("watch-files/unreadable/project/locked"),
        std::fs::Permissions::from_mode(0o755),
    );
    let dir = scratch("unreadable");
    let root = dir.join("project");
    std::fs::create_dir_all(root.join("figs")).expect("figs");
    std::fs::write(root.join("doc.tex"), linked_document()).expect("the document");
    std::fs::write(root.join("part.tex"), PARTS[0]).expect("part");
    std::fs::write(root.join("real.png"), &images()[0]).expect("the image");
    std::fs::write(root.join("figs/sub.png"), &images()[0]).expect("the image");
    link(Path::new("real.png"), &root.join("lnk.png"));
    let _sock = lay_unreadable(&dir, &root);
    // (a user who reads it anyway, root: nothing here is unreadable to test)
    let readable = std::fs::read_dir(root.join("locked")).is_ok();
    let w = start(
        &dir,
        &root,
        &[
            "--write",
            "--exact-pdf",
            "--json",
            "--no-view",
            "--ini",
            "--etex",
            "doc.tex",
        ],
        false,
    );
    let pdf = root.join("doc.pdf");
    wait_for(&w, &pdf, &linked_clean(&dir, [0, 0, 0]), "the first build");
    let said = w.said();
    // (where the watch walks its tree itself, Linux's inotify: what it can't
    // read named once; macOS's and Windows's watch the tree whole, nothing skipped)
    if !readable && cfg!(any(target_os = "linux", target_os = "android")) {
        let notes: Vec<&str> = said
            .lines()
            .filter(|l| l.contains("not watched, can't be read"))
            .collect();
        assert_eq!(notes.len(), 1, "said once: {said}");
        for n in ["locked", "gone", "loop-a", "self"] {
            assert!(notes[0].contains(n), "{n} named: {}", notes[0]);
        }
    }
    // (a file saved over)
    std::fs::write(root.join("part.tex"), PARTS[1]).expect("part");
    wait_for(
        &w,
        &pdf,
        &linked_clean(&dir, [1, 0, 0]),
        "part.tex saved over",
    );
    // (the file behind the link removed: the link dangles; then written again)
    std::fs::remove_file(root.join("real.png")).expect("removed");
    std::thread::sleep(Duration::from_millis(800));
    std::fs::write(root.join("real.png"), &images()[1]).expect("written again");
    wait_for(
        &w,
        &pdf,
        &linked_clean(&dir, [1, 1, 0]),
        "the link's file back",
    );
    // (the figure's folder removed and made again: the new folder watched)
    std::fs::remove_dir_all(root.join("figs")).expect("figs removed");
    std::thread::sleep(Duration::from_millis(800));
    std::fs::create_dir_all(root.join("figs")).expect("figs again");
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(root.join("figs/sub.png"), &images()[1]).expect("the image");
    wait_for(&w, &pdf, &linked_clean(&dir, [1, 1, 1]), "figs made again");
    // (a change in it after: its watch holds)
    std::fs::write(root.join("figs/sub.png"), &images()[0]).expect("the image");
    wait_for(
        &w,
        &pdf,
        &linked_clean(&dir, [1, 1, 0]),
        "figs/sub.png saved over",
    );
    let _ = std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o755));
}

/// A main file in a folder, named from a common parent (issue #62): TeX
/// runs in the main file's folder, as latexmk -cd does, so its names are
/// from there: its own `format.tex` over the parent's, `../shared/` and a
/// folder beside it; its PDF beside it. `phitex build` once, then `phitex
/// watch` on it, which sees `../shared/x.tex` change.
#[test]
fn a_main_file_in_a_folder_reads_its_names_from_there() {
    let dir = scratch("nested-main");
    let root = dir.join("ws");
    let a = root.join("notes/paper-a");
    std::fs::create_dir_all(a.join("sub")).expect("paper-a");
    std::fs::create_dir_all(root.join("notes/shared")).expect("shared");
    let doc = "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1 \\pdfcompresslevel=0\n\
               \\pdfpagewidth=100bp \\pdfpageheight=100bp\n\
               \\input format \\input ../shared/x \\input sub/y\n\
               \\pdfinfo{/Subject (\\fmt-\\shared-\\sub)}\n\
               \\shipout\\hbox{x}\n\\end\n";
    std::fs::write(a.join("doc.tex"), doc).expect("doc");
    std::fs::write(a.join("format.tex"), "\\def\\fmt{FMTA}").expect("format");
    std::fs::write(root.join("format.tex"), "\\def\\fmt{ROOTWRONG}").expect("format");
    std::fs::write(root.join("notes/shared/x.tex"), "\\def\\shared{SHARED1}").expect("x");
    std::fs::write(a.join("sub/y.tex"), "\\def\\sub{SUBY}").expect("y");
    let out = env(&mut Command::new(bin()), &dir)
        .current_dir(&root)
        .args([
            "build",
            "--no-synctex",
            "--ini",
            "--etex",
            "notes/paper-a/doc.tex",
        ])
        .output()
        .expect("phitex build runs");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "the build: {said}");
    let pdf = std::fs::read(a.join("doc.pdf")).expect("the PDF beside the main file");
    let has = |b: &[u8], s: &str| b.windows(s.len()).any(|w| w == s.as_bytes());
    assert!(has(&pdf, "FMTA-SHARED1-SUBY"), "its own names: {said}");
    std::fs::remove_file(a.join("doc.pdf")).expect("removed");
    let w = start(
        &dir,
        &root,
        &[
            "--write",
            "--exact-pdf",
            "--json",
            "--no-view",
            "--ini",
            "--etex",
            "notes/paper-a/doc.tex",
        ],
        false,
    );
    let wait = |want: &str| {
        let end = Instant::now() + CHANGE_LIMIT;
        while !std::fs::read(a.join("doc.pdf")).is_ok_and(|b| has(&b, want)) {
            assert!(
                Instant::now() < end,
                "{want} not in the watch's PDF; {}",
                w.said()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    wait("FMTA-SHARED1-SUBY");
    std::fs::write(root.join("notes/shared/x.tex"), "\\def\\shared{SHARED2}").expect("x");
    wait("FMTA-SHARED2-SUBY");
}

/// Whether the file system at `dir` finds a name in another case
/// (macOS's and Windows's by default).
fn case_insensitive(dir: &Path) -> bool {
    let probe = dir.join("case-probe");
    std::fs::write(&probe, "x").expect("a probe");
    let folds = dir.join("CASE-PROBE").exists();
    let _ = std::fs::remove_file(probe);
    folds
}

/// A file renamed in case only on a case-insensitive file system (macOS,
/// Windows: the `checks` workflow's runners): `part.tex` to `Part.tex`,
/// `fig.png` to `FIG.PNG`, each then saved over. The build still reads
/// each (TeX's `part` is `Part.tex` there), and the watch sees each save,
/// though its events name the file in its new case. Where names are
/// case-sensitive (Linux), there is no such rename: nothing to check.
#[test]
fn watch_sees_a_file_renamed_in_case_only() {
    let dir = scratch("case-only");
    if !case_insensitive(&dir) {
        eprintln!("a case-sensitive file system here: nothing to check");
        return;
    }
    let root = dir.join("project");
    std::fs::create_dir_all(&root).expect("the project");
    let doc = "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1 \\pdfcompresslevel=0\n\
               \\pdfpagewidth=100bp \\pdfpageheight=100bp\n\
               \\input part\n\
               \\shipout\\hbox{\\pdfximage width 20bp {fig.png}\\pdfrefximage\\pdflastximage}\n\\end\n";
    let lay = |at: &Path, part: usize, fig: usize, names: (&str, &str)| {
        std::fs::create_dir_all(at).expect("a folder");
        std::fs::write(at.join("doc.tex"), doc).expect("doc");
        std::fs::write(at.join(names.0), PARTS[part]).expect("part");
        std::fs::write(at.join(names.1), &images()[fig]).expect("fig");
    };
    // (the clean builds, each in a folder of its own with the files' first names)
    let clean = |part: usize, fig: usize| {
        let at = dir.join(format!("clean-{part}{fig}"));
        lay(&at, part, fig, ("part.tex", "fig.png"));
        let out = env(&mut Command::new(bin()), &dir)
            .current_dir(&at)
            .args(["build", "--no-synctex", "--ini", "--etex", "doc.tex"])
            .output()
            .expect("phitex build runs");
        assert!(
            out.status.success(),
            "the clean build: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::read(at.join("doc.pdf")).expect("the clean PDF")
    };
    lay(&root, 0, 0, ("part.tex", "fig.png"));
    let w = start(
        &dir,
        &root,
        &[
            "--write",
            "--exact-pdf",
            "--json",
            "--no-view",
            "--ini",
            "--etex",
            "doc.tex",
        ],
        false,
    );
    let pdf = root.join("doc.pdf");
    wait_for(&w, &pdf, &clean(0, 0), "the first build");
    std::fs::rename(root.join("part.tex"), root.join("Part.tex")).expect("renamed in case");
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(root.join("Part.tex"), PARTS[1]).expect("Part.tex saved over");
    wait_for(
        &w,
        &pdf,
        &clean(1, 0),
        "Part.tex, renamed in case, saved over",
    );
    std::fs::rename(root.join("fig.png"), root.join("FIG.PNG")).expect("renamed in case");
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(root.join("FIG.PNG"), &images()[1]).expect("FIG.PNG saved over");
    wait_for(
        &w,
        &pdf,
        &clean(1, 1),
        "FIG.PNG, renamed in case, saved over",
    );
}
