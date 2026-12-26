//! A live document without a loop of its own: the session, its viewer
//! and the editor's buffers, driven by a host that calls in (the
//! frontends' wasm core, from its session thread). The host answers the
//! viewer's requests ([`Document::request`]), pushes the editor's changes
//! ([`Document::push`]), and calls [`Document::step`] to have them built:
//! the step takes what was asked, builds when something changed (the
//! first step always: the cold build), writes the outputs through the
//! session's sink, and returns the events the viewers are told
//! (`building`, `diagnostics`, `settled`, `console`, `reveal`, ...) and
//! `{"event": "build", ...}`, the build's facts; or, made with
//! [`Document::new_with_emit`], gives each event to the host as it
//! happens. The main file's edits reach a build while it runs: every ask
//! of the main file (a request's, a push's, or one from another thread
//! through [`Document::absorber`]) is sent to the session's running build
//! as it comes ([`crate::session::Absorb`]), as `phitex watch` sends them.
//! `phitex watch` runs the same pieces ([`crate::watch`], [`crate::view`])
//! in its own loop, which also takes the disk's changes.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use serde_json::{Value, json};

use crate::host::Host;
use crate::lsp::{LspHost, Server};
use crate::session::{Absorb, Session};
use crate::view::{Ask, Built, Viewer};
use crate::watch::{Applied, Edits, diagnostics, splice_utf16, tex_text, viewer_pdf};

/// Where a document's events go: collected for the step's return, or the
/// host's, each as it happens.
type Emit = Arc<Mutex<Box<dyn FnMut(Value) + Send>>>;

/// The work a step gives the SyncTeX file before it hands back to its
/// host ([`Document::step`]).
const SYNCTEX_SLICE: std::time::Duration = std::time::Duration::from_millis(8);

/// A session with its viewer and the editor's buffers.
pub struct Document {
    session: Session,
    viewer: Arc<Viewer>,
    edits: Edits,
    /// The viewer's events since the last step (none given the host).
    events: Arc<Mutex<Vec<Value>>>,
    emit: Emit,
    builds: usize,
    /// The last build's main output: its extension and bytes.
    output: Option<(&'static str, Arc<Vec<u8>>)>,
    /// Whether the last build's origins are still to be made.
    /// Whether the last build's diagnostics are still to be made
    /// ([`crate::session::Report::diagnostics_pending`]).
    diagnostics_due: bool,
    /// The language server attached ([`Document::lsp`]): told each
    /// build's start, progress and end.
    lsp: Lsp,
}

/// The document's language server, once attached.
type Lsp = Arc<Mutex<Option<Arc<Server>>>>;

/// The main file's buffer as the asks left it, each change of it sent to
/// the session's build ([`Viewer::route_asks`]): an edit's offsets are of
/// the buffer as the asks before it left it, whatever thread sent them.
struct MainFeed {
    main: String,
    path: PathBuf,
    host: Arc<dyn Host>,
    absorb: Absorb,
    /// The editor's buffer (Unicode; none: as on disk).
    buffer: Mutex<Option<String>>,
}

impl MainFeed {
    /// `a` as it is queued: a main-file edit made its whole new buffer
    /// (`SetFile`), sent to the build first.
    fn route(&self, a: Ask) -> Ask {
        let mut b = lock(&self.buffer);
        let disk = || {
            self.host
                .read(&self.path)
                .map(|t| String::from_utf8_lossy(&t).into_owned())
        };
        let a = match a {
            Ask::SetFile { file, text } if file == self.main => {
                *b = Some(text.clone());
                Ask::SetFile { file, text }
            }
            Ask::Edit {
                file,
                start,
                end,
                text,
            } if file == self.main => {
                let cur = b.clone().or_else(disk).unwrap_or_default();
                let new = splice_utf16(&cur, start, end, &text);
                *b = Some(new.clone());
                Ask::SetFile { file, text: new }
            }
            Ask::Closed { file } if file == self.main => {
                *b = None;
                Ask::Closed { file }
            }
            // (changed outside the editor: the disk's text where the
            // editor holds no buffer of it)
            Ask::Changed { file } if file == self.main && b.is_none() => Ask::Changed { file },
            other => return other,
        };
        // (the text sent under the buffer's lock: versions in the asks'
        // order; a main file not there to read is not sent empty)
        if let Some(t) = b.clone().or_else(disk) {
            self.absorb.send(&tex_text(&t), Instant::now());
        }
        a
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Document {
    /// A document of `session` (its main file named `main` from the
    /// project's directory), not built yet.
    /// Its events are collected and returned by [`Document::step`].
    pub fn new(session: Session, main: &str) -> Document {
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let collect = events.clone();
        let mut d = Document::new_with_emit(session, main, move |v| lock(&collect).push(v));
        d.events = events;
        d
    }

    /// A document whose events go to `emit` as they happen (on the thread
    /// that makes them: the step's, the build's), the viewer's
    /// (`building`, `diagnostics`, `settled`, ...) and the document's
    /// (`build`, `failed`); [`Document::step`] returns none. The viewer's
    /// own hook ([`Viewer::on_emit`]) is the document's: a host that sets
    /// it takes the events from the document.
    pub fn new_with_emit(
        session: Session,
        main: &str,
        emit: impl FnMut(Value) + Send + 'static,
    ) -> Document {
        let viewer = Arc::new(Viewer::default());
        let emit: Emit = Arc::new(Mutex::new(Box::new(emit)));
        {
            let emit = emit.clone();
            viewer.on_emit(Box::new(move |text: &str| {
                if let Ok(v) = serde_json::from_str(text) {
                    (*lock(&emit))(v);
                }
            }));
        }
        let path = session.job.path.clone();
        let feed = MainFeed {
            main: main.to_owned(),
            path: path.clone(),
            host: session.host().clone(),
            absorb: session.absorb(),
            buffer: Mutex::new(None),
        };
        viewer.route_asks(Box::new(move |a| feed.route(a)));
        // (the build's progress records: the viewer's `progress` event,
        // the language server's `$/progress` and `phitex/status`)
        let lsp: Lsp = Arc::default();
        {
            let (v, l) = (viewer.clone(), lsp.clone());
            session.status().meter().listen(Box::new(move |p| {
                v.progress(p);
                if let Some(s) = lock(&l).as_ref() {
                    s.progress(p);
                }
            }));
            // (the pages a cold build streams: the viewer's `page` event,
            // each drawn from its own file until the build is in)
            let v = viewer.clone();
            session
                .status()
                .meter()
                .on_streamed(Box::new(move |p, pages| v.streamed(p, pages)));
            let l = lsp.clone();
            session
                .status()
                .meter()
                .on_unreachable(Box::new(move |why| {
                    if let Some(s) = lock(&l).as_ref() {
                        s.trouble(crate::lsp::Trouble::Unreachable, why);
                    }
                }));
        }
        Document {
            session,
            viewer,
            edits: Edits::new(main, &path),
            events: Arc::default(),
            emit,
            builds: 0,
            output: None,
            diagnostics_due: false,
            lsp,
        }
    }

    /// The language server of this document (docs/spec-editor-protocol.md
    /// §4: the wasm core's `ph_lsp`), its messages to `out` (from any
    /// thread), the main file named as the document's; the editor's asks
    /// go to the viewer as a push would, and it is told each build's
    /// start, progress and end. The commands the document cannot run
    /// (`phitex.stop`, `phitex.clearCache`, `phitex.cacheStats`, ...) are
    /// `commands`'s (none: not here). Attached again, it replaces the one
    /// before.
    pub fn lsp(
        &self,
        out: Box<dyn Fn(&Value) + Send + Sync>,
        commands: Option<Commands>,
    ) -> Arc<Server> {
        let host = Arc::new(DocumentHost {
            viewer: self.viewer.clone(),
            commands,
        });
        let server = Arc::new(Server::new(out, host));
        server.set_main(self.edits.main());
        *lock(&self.lsp) = Some(server.clone());
        server
    }

    fn lsp_server(&self) -> Option<Arc<Server>> {
        lock(&self.lsp).clone()
    }

    /// A handle that asks `a` of the document from any thread, as
    /// [`Document::push`] does: a main-file edit (`SetFile`, `Edit`,
    /// `Closed`) reaches a build running in [`Document::step`] at once
    /// (the build takes the latest text between its steps and its result
    /// is for it, as `phitex watch` absorbs an edit), and is taken by the
    /// next step too (no build again when the last one took it).
    pub fn absorber(&self) -> impl Fn(Ask) + Send + Sync + 'static {
        let v = self.viewer.clone();
        move |a| v.push(a)
    }

    fn event(&self, v: Value) {
        (*lock(&self.emit))(v);
    }

    /// The viewer: its state, and where a host's messages go
    /// ([`Viewer::console`]), its source places ([`Viewer::on_goto`]).
    pub fn viewer(&self) -> &Arc<Viewer> {
        &self.viewer
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }

    /// A viewer's request answered (`{"id","op",...}`); what it asks of
    /// the document is taken at the next step.
    pub fn request(&self, req: &Value) -> Value {
        serde_json::from_str(&self.viewer.answer(req)).unwrap_or(Value::Null)
    }

    /// An editor's change (or any ask), taken at the next step.
    pub fn push(&self, a: Ask) {
        self.viewer.push(a);
    }

    /// The last build's main output: its extension (`pdf`, `dvi`) and
    /// bytes (none: no build yet, or no pages).
    pub fn output(&self) -> Option<(&'static str, Arc<Vec<u8>>)> {
        self.output.clone()
    }

    /// What was asked since the last step taken, and built if anything
    /// changed (the first step: the cold build); the events since the
    /// last step.
    pub fn step(&mut self) -> Vec<Value> {
        let came = Instant::now();
        let mut why = Vec::new();
        let mut again = self.builds == 0;
        let mut asked = false;
        for a in self.viewer.take_asks() {
            match self.edits.apply(&mut self.session, Some(&self.viewer), a) {
                Applied::Edited(file) => {
                    why.push(format!("{file} (editor)"));
                    again = true;
                }
                Applied::Rebuild => {
                    // (every file read again: what the host gave since, a
                    // figure replaced in Overleaf, is what this build reads)
                    self.session.reread_all();
                    why.push("asked in the viewer".to_owned());
                    asked = true;
                    again = true;
                }
                Applied::Cold => {
                    why.push("asked: a cold build".to_owned());
                    asked = true;
                    again = true;
                }
                // (a diff is the host's; a painted page says nothing here)
                Applied::Diff(_) | Applied::Painted(_) | Applied::Nothing => {}
            }
        }
        if again && self.builds > 0 && !asked && self.session.up_to_date() {
            again = false;
        }
        if !again {
            self.viewer.nothing_to_build();
        }
        if again {
            self.build(&why.join(", "), came);
        } else if self.session.synctex_due() && !self.viewer.has_asks() {
            // (then the SyncTeX file, off the typing path too, in a step's
            // share: given up between two pages once an ask waits or the
            // step has had `SYNCTEX_SLICE`, the rest the next step's)
            let t = Instant::now();
            let viewer = &self.viewer;
            // (an ask stops it anywhere, the slice only between pages: a
            // page's match longer than a slice is made whole)
            let stop =
                |between: bool| viewer.has_asks() || (between && t.elapsed() >= SYNCTEX_SLICE);
            if let Err(e) = self.session.write_synctex_until(&stop) {
                eprintln!("phitex: {e}");
            }
        } else if self.diagnostics_due && !self.viewer.has_asks() {
            // (then, in a step of their own, the diagnostics the build
            // left for later: low priority, never on the typing path; an
            // edit before them drops them, its build has its own)
            self.diagnostics_now();
        }
        std::mem::take(&mut *lock(&self.events))
    }

    /// Whether work nobody waits for is left (the last build's origins):
    /// [`Document::step`] does it when nothing is asked; a host that
    /// steps the document steps it again, after what waits.
    pub fn pending(&self) -> bool {
        self.session.synctex_due() || self.diagnostics_due
    }

    /// The diagnostics the last build left for later, made and given to
    /// the viewer and the language server; [`Document::step`] makes them
    /// once no ask waits and the origins are made.
    pub fn diagnostics_now(&mut self) {
        if !std::mem::take(&mut self.diagnostics_due) {
            return;
        }
        let d = crate::watch::late_diagnostics(&self.session, &self.session.diagnostics_now());
        self.viewer.set_diagnostics(&d);
        if let Some(l) = self.lsp_server() {
            l.diagnostics(&d);
        }
    }

    /// The pages' origins (glyph to source, SyncTeX's) of the last build,
    /// made and given to the viewer; [`Document::step`] makes them once
    /// no ask waits, a host that needs them at once (a double-click while
    /// edits come) calls this.
    pub fn origins_now(&mut self) {
        if let Some((o, changed)) = self.session.origins_update() {
            self.viewer.set_origins(Some(o), Some(changed));
        }
    }

    fn build(&mut self, why: &str, came: Instant) {
        self.builds += 1;
        let b = self.builds;
        let v = self.viewer.clone();
        let lsp = self.lsp_server();
        if let Some(l) = &lsp {
            l.building();
        }
        v.building(true);
        let s = &mut self.session;
        let r = match crate::panics::catch(|| s.build()) {
            Ok(r) => r,
            Err(m) => {
                let first = m.lines().next().unwrap_or("the engine panicked").to_owned();
                let failed = Built {
                    pdf: v.pdf(),
                    hashes: Vec::new(),
                    history: 2,
                    ms: 0.0,
                    since_ms: None,
                    origins: None,
                    changed: None,
                    diagnostics: Some(vec![
                        json!({"severity": "error", "code": "engine", "kind": "error", "message": first}),
                    ]),
                    parts: serde_json::Map::new(),
                };
                v.built(&failed);
                if let Some(l) = &lsp {
                    l.built(&failed);
                }
                v.building(false);
                self.event(json!({"event": "failed", "build": b, "why": why, "message": first}));
                return;
            }
        };
        let written = if r.internal.is_some() {
            Err(String::new())
        } else {
            // (no page shipped: the last PDF file kept, never one of no
            // bytes)
            s.write(&r, r.pages() > 0)
        };
        let main = written.as_ref().ok().and_then(|w| w.main.clone());
        let pdf = viewer_pdf(s, &r, None, || {
            main.as_deref().and_then(|p: &Path| s.host().read(p))
        });
        let mut errors = r.out.errors.clone();
        let pdf = match pdf {
            Ok(p) => p,
            Err(e) => {
                errors.push(e);
                None
            }
        };
        if let Err(e) = &written
            && !e.is_empty()
        {
            errors.push(e.clone());
        }
        self.output = r.main_output().map(|(e, _)| {
            let bytes = if r.out.pdf.is_empty() {
                r.out.dvi.clone()
            } else {
                r.out.pdf.clone()
            };
            (e, bytes)
        });
        let log = format!("{}.log", s.job.jobname);
        let built = Built {
            pdf,
            hashes: r.out.page_hashes.clone(),
            history: r.history(),
            ms: r.wall.as_secs_f64() * 1e3,
            since_ms: Some(came.elapsed().as_secs_f64() * 1e3),
            // (the origins after the build is announced: never on the
            // typing path, `Document::origins_now`)
            origins: None,
            changed: None,
            // (an edit's at their places later, `Document::diagnostics_now`;
            // its errors at once, the last warnings with them)
            diagnostics: if !r.diagnostics_pending {
                Some(diagnostics(s, &r, &log))
            } else if r.out.errors.is_empty() {
                None
            } else {
                Some(crate::watch::with_last_warnings(
                    diagnostics(s, &r, &log),
                    &v.diagnostics_items(),
                ))
            },
            parts: Built::parts_of(s, &r),
        };
        self.diagnostics_due = r.diagnostics_pending;
        v.built(&built);
        if let Some(l) = &lsp {
            l.built(&built);
        }
        v.building(false);
        // (the records the build changed, stored now: only when a load
        // changed them, compared with what is stored first; no idle timer)
        s.flush_records();
        self.event(json!({
            "event": "build",
            "build": b,
            "why": if why.is_empty() { "cold" } else { why },
            "ok": r.out.errors.is_empty(),
            "pages": r.pages(),
            "pages_changed": r.out.pages_changed,
            "wall_ms": r.wall.as_secs_f64() * 1e3,
            // (the nodes the build ran: none where nothing changed, a
            // loaded graph's first build too)
            "ran": r.runs.iter().map(|x| x.commands_run).sum::<u64>(),
            "errors": errors,
        }));
    }
}

/// The commands a document's host runs (`phitex.stop`, ...): the
/// command's name and argument, its result; none: not the host's.
pub type Commands = Box<dyn Fn(&str, &Value) -> Option<Result<Value, String>> + Send + Sync>;

/// A document's language server's host: the editor's asks pushed to
/// the viewer, `phitex.savePdf` answered with the viewer's PDF (no file
/// system here: the client writes it), the rest the host's
/// ([`Commands`]).
struct DocumentHost {
    viewer: Arc<Viewer>,
    commands: Option<Commands>,
}

impl LspHost for DocumentHost {
    fn ask(&self, a: Ask) {
        self.viewer.push(a);
    }

    fn command(&self, name: &str, arg: &Value) -> Option<Result<Value, String>> {
        if let Some(r) = self.commands.as_ref().and_then(|c| c(name, arg)) {
            return Some(r);
        }
        match name {
            "phitex.savePdf" => Some(match self.viewer.pdf() {
                Some(pdf) => Ok(json!({"bytes": pdf.len(), "data": crate::view::base64(&pdf)})),
                None => Err("no PDF yet".to_owned()),
            }),
            _ => None,
        }
    }

    fn read(&self, name: &str) -> Option<String> {
        self.viewer
            .file(name)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// The settings changed: the host's (a new document where the
    /// threads, the main file or the files' source differ), told as the
    /// command `phitex/configure` with them.
    fn configure(&self, s: &crate::lsp::Settings) {
        if let Some(c) = &self.commands {
            c(
                "phitex/configure",
                &json!({"threads": s.threads, "main": s.main, "follow": s.follow, "files": s.files}),
            );
        }
    }

    fn engine(&self) -> &'static str {
        "wasm"
    }
}

#[cfg(test)]
mod tests {
    /// [`Document::step`], and the pages' files it asked made (beside the
    /// evaluation: `phitex_tex::Progress::stream_page_beside`).
    fn step(d: &mut Document) -> Vec<Value> {
        let e = d.step();
        d.session().wait_streamed();
        e
    }

    use std::collections::HashMap;
    use std::path::PathBuf;

    use super::*;
    use crate::host::{Host, Sink};
    use crate::session::{Job, Status};

    /// No files: an `-ini` job reads none.
    struct Nothing;

    impl Host for Nothing {
        fn locate(&self, _name: &str) -> Option<PathBuf> {
            None
        }
        fn read(&self, _path: &Path) -> Option<Vec<u8>> {
            None
        }
    }

    /// The outputs in memory.
    #[derive(Default)]
    struct Memory(Mutex<HashMap<String, Vec<u8>>>);

    impl Sink for Memory {
        fn begin(&self) -> Result<(), String> {
            Ok(())
        }
        fn put(&self, name: &str, bytes: &[u8], _hash: u64) -> Result<PathBuf, String> {
            lock(&self.0).insert(name.to_owned(), bytes.to_vec());
            Ok(PathBuf::from(name))
        }
        fn put_main(&self, name: &str, bytes: &Arc<Vec<u8>>, hash: u64) -> Result<PathBuf, String> {
            self.put(name, bytes, hash)
        }
        fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
            self.put(name, bytes, 0).map(|_| ())
        }
        fn remove(&self, name: &str) {
            lock(&self.0).remove(name);
        }
        fn get(&self, name: &str) -> Option<Vec<u8>> {
            lock(&self.0).get(name).cloned()
        }
        fn path(&self, name: &str) -> PathBuf {
            PathBuf::from(name)
        }
    }

    /// An editor's cursor and selection over the language server
    /// (`phitex/cursor` with a range) reach the viewer as bytes of the
    /// buffer, the glyph origins' space: a selection as `select` alone
    /// (its range, not the word the cursor at its end stands before), a
    /// cursor with none as `follow` (its word, its line) and an empty
    /// `select` (the last selection cleared).
    #[test]
    fn the_cursor_and_selection_reach_the_viewer_in_bytes() {
        let mut d = Document::new(session(&pages(1), Arc::new(Memory::default())), "doc.tex");
        let server = d.lsp(Box::new(|_| {}), None);
        server.handle(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "rootUri": "file:///p", "capabilities": {}}}),
        );
        server.handle(&json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
        let text = format!("% caf\u{e9} au lait\n{}", pages(1));
        server.handle(
            &json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": "file:///p/doc.tex", "text": text}}}),
        );
        step(&mut d);
        // (a selection over "caf\u{e9} ", its end before "au")
        server.handle(
            &json!({"jsonrpc": "2.0", "method": "phitex/cursor", "params": {
            "textDocument": {"uri": "file:///p/doc.tex"},
            "position": {"line": 0, "character": 7},
            "range": {"start": {"line": 0, "character": 2}, "end": {"line": 0, "character": 7}}}}),
        );
        let ev = step(&mut d);
        let select = ev.iter().find(|e| e["event"] == "select").expect("select");
        assert_eq!(
            select,
            &json!({"event": "select", "file": "doc.tex", "from": 2, "to": 8}),
            "{ev:?}"
        );
        assert!(!ev.iter().any(|e| e["event"] == "follow"), "{ev:?}");
        assert!(!ev.iter().any(|e| e["event"] == "reveal"), "{ev:?}");
        // (the selection ended, the cursor left at "caf\u{e9}": its word)
        server.handle(
            &json!({"jsonrpc": "2.0", "method": "phitex/cursor", "params": {
            "textDocument": {"uri": "file:///p/doc.tex"},
            "position": {"line": 0, "character": 6},
            "range": {"start": {"line": 0, "character": 6}, "end": {"line": 0, "character": 6}}}}),
        );
        let ev = step(&mut d);
        let follow = ev.iter().find(|e| e["event"] == "follow").expect("follow");
        assert_eq!(
            follow,
            &json!({"event": "follow", "file": "doc.tex", "at": 7, "word": [2, 7], "line": [0, 15]}),
            "{ev:?}"
        );
        let select = ev.iter().find(|e| e["event"] == "select").expect("select");
        assert_eq!(
            select,
            &json!({"event": "select", "file": "doc.tex", "from": 7, "to": 7}),
            "{ev:?}"
        );
    }

    /// A store in memory.
    #[derive(Default)]
    struct Kept(Mutex<HashMap<String, Vec<u8>>>);

    impl crate::host::Store for Kept {
        fn get(&self, key: crate::host::Key<'_>) -> Option<Vec<u8>> {
            lock(&self.0).get(&format!("{key:?}")).cloned()
        }
        fn put(&self, key: crate::host::Key<'_>, bytes: &[u8]) {
            lock(&self.0).insert(format!("{key:?}"), bytes.to_vec());
        }
        fn format(&self, _name: &str) -> Option<([u8; 32], Vec<u8>)> {
            None
        }
        fn put_format(&self, _name: &str, _key: &[u8; 32], _bytes: &[u8]) {}
    }

    /// A record is read only under the stamp it was stored with (the
    /// engine's identity and the records' encodings): one another engine
    /// stored, newer or older, or one stored before records were stamped,
    /// is not read, and the session stores its own over it.
    #[test]
    fn records_of_another_engine_are_made_again() {
        use crate::host::{Key, Records, Store};
        let text = "\\catcode`\\{=1 \\catcode`\\}=2 \\immediate\\openout1=doc.aux \\immediate\\write1{x}\\immediate\\closeout1 \\shipout\\hbox{}\\end\n";
        let raw = Arc::new(Kept::default());
        let build = |stamp: u64| {
            let mut s = Session::new(
                job(),
                Arc::from(text),
                Arc::new(Nothing),
                Some(raw.clone() as Arc<dyn Store>),
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            );
            s.stamp_records(stamp);
            let mut d = Document::new(s, "doc.tex");
            let ev = step(&mut d);
            assert!(ev.iter().any(|e| e["event"] == "build"), "{ev:?}");
        };
        build(1);
        let stored = raw
            .get(Key::Doc("wnames"))
            .expect("the written names stored");
        assert_eq!(
            (&stored[..8], &stored[8..]),
            (&1u64.to_le_bytes()[..], &b"doc.aux\n"[..])
        );
        let one = Records::stamped(raw.clone(), 1);
        let two = Records::stamped(raw.clone(), 2);
        assert_eq!(
            one.get(Key::Doc("wnames")).as_deref(),
            Some(&b"doc.aux\n"[..])
        );
        assert_eq!(
            two.get(Key::Doc("wnames")),
            None,
            "another engine's record is not read"
        );
        build(2);
        let stored = raw.get(Key::Doc("wnames")).expect("stored again");
        assert_eq!(
            (&stored[..8], &stored[8..]),
            (&2u64.to_le_bytes()[..], &b"doc.aux\n"[..])
        );
        assert_eq!(
            one.get(Key::Doc("wnames")),
            None,
            "and the older engine's no more"
        );
        // (a record from before the stamps: not read either)
        raw.put(Key::Doc("wkeys"), b"doc.aux\0k\n");
        assert_eq!(two.get(Key::Doc("wkeys")), None);
    }

    /// Shelf's files as a host gives them (the frontends' wasm core, the
    /// CLI's `--shelf`): found through the release's index, their packs
    /// from memory, each pack asked recorded (by its name, the id without
    /// its hash).
    struct ShelfFiles {
        files: Arc<phitex_shelf::Files>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    struct Served(HashMap<String, Vec<u8>>, Arc<Mutex<Vec<String>>>);

    impl phitex_shelf::PackSource for Served {
        fn pack(&self, id: &str) -> Result<Vec<u8>, String> {
            let stem = id.rsplit_once('-').map_or(id, |(s, _)| s);
            lock(&self.1).push(stem.to_owned());
            self.0
                .get(id)
                .cloned()
                .ok_or_else(|| format!("no pack {id}"))
        }
    }

    impl ShelfFiles {
        fn new(release: (phitex_shelf::Index, HashMap<String, Vec<u8>>)) -> ShelfFiles {
            let asked: Arc<Mutex<Vec<String>>> = Arc::default();
            let src = Arc::new(Served(release.1, asked.clone()));
            ShelfFiles {
                files: Arc::new(phitex_shelf::Files::new(Arc::new(release.0), src, "pdftex")),
                asked,
            }
        }

        fn asked(&self) -> Vec<String> {
            let mut a = lock(&self.asked).clone();
            a.sort();
            a
        }
    }

    impl Host for ShelfFiles {
        fn locate(&self, name: &str) -> Option<PathBuf> {
            self.files.locate(name).map(PathBuf::from)
        }
        fn read(&self, path: &Path) -> Option<Vec<u8>> {
            self.files.read(&path.to_string_lossy()).map(|b| b.to_vec())
        }
        fn content_key(&self) -> Option<phitex_tex::ContentKey> {
            let f = self.files.clone();
            Some(Arc::new(move |name: &str| f.key(name)))
        }
        fn published_format(&self, name: &str) -> Option<Vec<u8>> {
            self.files.published_format(name)
        }
    }

    /// A store in memory that keeps formats, counting their puts.
    #[derive(Default)]
    struct Formats(Mutex<HashMap<String, ([u8; 32], Vec<u8>)>>, Mutex<usize>);

    impl crate::host::Store for Formats {
        fn get(&self, _key: crate::host::Key<'_>) -> Option<Vec<u8>> {
            None
        }
        fn put(&self, _key: crate::host::Key<'_>, _bytes: &[u8]) {}
        fn format(&self, name: &str) -> Option<([u8; 32], Vec<u8>)> {
            lock(&self.0).get(name).cloned()
        }
        fn put_format(&self, name: &str, key: &[u8; 32], bytes: &[u8]) {
            *lock(&self.1) += 1;
            lock(&self.0).insert(name.to_owned(), (*key, bytes.to_vec()));
        }
    }

    impl Formats {
        fn only(&self) -> (String, [u8; 32], Vec<u8>) {
            let f = lock(&self.0);
            assert_eq!(f.len(), 1, "one format stored");
            let (n, (k, b)) = f.iter().next().expect("a format");
            (n.clone(), *k, b.clone())
        }
        fn puts(&self) -> usize {
            *lock(&self.1)
        }
    }

    /// A format is good while the files it read are: one made on a Shelf
    /// release stays good on a later release that changed other files
    /// and gave every pack another id, nothing fetched to say so (a
    /// format keyed by pack ids was found stale and made again in the
    /// browser, every hyphenation pack fetched); one whose file changed
    /// is not, and is made again. A release's own format is taken when
    /// the store has none, or a stale one: a download, not a build.
    #[test]
    fn a_format_holds_while_the_files_it_read_do() {
        let ini: &[u8] = b"\\catcode`\\{=1 \\catcode`\\}=2 \\input hyph-de.tex \\dump\n";
        let de = "tex/generic/hyph-utf8/patterns/hyph-de.tex";
        let fr = "tex/generic/hyph-utf8/patterns/hyph-fr.tex";
        let job = || Job {
            engine: crate::tex::engine("tex").unwrap(),
            ini: false,
            etex: false,
            ..job()
        };
        let text = "\\shipout\\hbox{\\pat}\\end\n";
        let build = |host: &Arc<ShelfFiles>, store: &Arc<Formats>| {
            let s = Session::new(
                job(),
                Arc::from(text),
                host.clone(),
                Some(store.clone() as Arc<dyn crate::host::Store>),
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            );
            let mut d = Document::new(s, "doc.tex");
            let ev = step(&mut d);
            let b = ev.iter().find(|e| e["event"] == "build").expect("a build");
            assert_eq!(b["ok"], true, "{ev:?}");
        };
        let a: &[(&str, &[phitex_shelf::PackFile<'_>])] = &[
            ("tex-ini", &[("tex/plain/config/tex.ini", ini)]),
            (
                "hyphen-german",
                &[(de, b"\\def\\pat{1}"), (fr, b"\\def\\x{1}")],
            ),
        ];
        let store = Arc::new(Formats::default());
        let on_a = Arc::new(ShelfFiles::new(phitex_shelf::release("tl-test.1", a, &[])));
        build(&on_a, &store);
        assert_eq!(on_a.asked(), ["hyphen-german", "tex-ini"]);
        let (_, made_a, _) = store.only();
        // (B: another file of the pack changed, the ini's pack renamed:
        // every pack id another, the format's files as they were)
        let b: &[(&str, &[phitex_shelf::PackFile<'_>])] = &[
            ("ini", &[("tex/plain/config/tex.ini", ini)]),
            (
                "hyphen-german",
                &[(de, b"\\def\\pat{1}"), (fr, b"\\def\\x{2}")],
            ),
        ];
        let on_b = Arc::new(ShelfFiles::new(phitex_shelf::release("tl-test.2", b, &[])));
        build(&on_b, &store);
        assert_eq!(
            on_b.asked(),
            Vec::<String>::new(),
            "the format checked by fetching packs"
        );
        assert_eq!(store.puts(), 1, "the format made again");
        // (C: the file the format read changed: made again, on it)
        let c: &[(&str, &[phitex_shelf::PackFile<'_>])] = &[
            ("ini", &[("tex/plain/config/tex.ini", ini)]),
            (
                "hyphen-german",
                &[(de, b"\\def\\pat{3}"), (fr, b"\\def\\x{2}")],
            ),
        ];
        let on_c = Arc::new(ShelfFiles::new(phitex_shelf::release("tl-test.3", c, &[])));
        build(&on_c, &store);
        let (name, made_c, _) = store.only();
        assert_ne!(made_c, made_a, "a stale format kept");
        assert_eq!(on_c.asked(), ["hyphen-german", "ini"]);
        // (D: changed again, its format published: a fresh store and a
        // stale one take it, neither making it nor reading its files)
        let d: &[(&str, &[phitex_shelf::PackFile<'_>])] = &[
            ("ini", &[("tex/plain/config/tex.ini", ini)]),
            (
                "hyphen-german",
                &[(de, b"\\def\\pat{4}"), (fr, b"\\def\\x{2}")],
            ),
        ];
        let made = Arc::new(Formats::default());
        build(
            &Arc::new(ShelfFiles::new(phitex_shelf::release("tl-test.4", d, &[]))),
            &made,
        );
        let (made_name, made_d, state) = made.only();
        assert_eq!(made_name, name);
        let published =
            || phitex_shelf::release("tl-test.4", d, &[(name.as_str(), state.as_slice())]);
        let fresh = Arc::new(Formats::default());
        let on_d = Arc::new(ShelfFiles::new(published()));
        build(&on_d, &fresh);
        assert_eq!(
            on_d.asked(),
            [format!("fmt-{name}")],
            "the format made, not taken"
        );
        assert_eq!(fresh.only().1, made_d, "the published format kept");
        let on_d = Arc::new(ShelfFiles::new(published()));
        build(&on_d, &store);
        // (the stale format's changed file fetched by its check, the ini's
        // not: no build)
        assert_eq!(
            on_d.asked(),
            [format!("fmt-{name}"), "hyphen-german".to_owned()]
        );
        assert_eq!(store.only().1, made_d);
    }

    /// `n` pages, each fired by the page builder (the progress counts
    /// the pages its finishers reach, `phitex_tex::Progress::on_page`).
    fn pages(n: usize) -> String {
        let mut t = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \\output={\\shipout\\box255} ".to_owned();
        for _ in 0..n {
            t.push_str("\\hbox{}\\penalty-10000 ");
        }
        t.push_str("\\end\n");
        t
    }

    fn job() -> Job {
        Job {
            engine: crate::tex::engine("etex").unwrap(),
            ini: true,
            etex: true,
            file: "doc.tex".into(),
            path: PathBuf::from("doc.tex"),
            jobname: "doc".into(),
            out_dir: PathBuf::from("."),
            threads: Some(2),
            spec: None,
            wait_long: false,
            node_records: false,
            synctex: false,
            origins: false,
            recorder: false,
            shell_escape: false,
            pdf_date: 0,
            fixpoint: false,
            cache_limit: None,
            edit_diagnostics: true,
            inputs: Vec::new(),
        }
    }

    fn session(text: &str, sink: Arc<Memory>) -> Session {
        Session::new(
            job(),
            Arc::from(text),
            Arc::new(Nothing),
            None,
            sink,
            Arc::new(Status::default()),
        )
    }

    /// Files on a disk in memory, by name, each at a path of its folder
    /// (`/p/` or another), its key the hash of its bytes (a stat's, here).
    #[derive(Default)]
    struct Disk(Mutex<HashMap<String, (PathBuf, Vec<u8>)>>);

    impl Disk {
        fn put(&self, name: &str, dir: &str, text: &str) {
            self.put_bytes(name, dir, text.as_bytes());
        }
        fn put_bytes(&self, name: &str, dir: &str, bytes: &[u8]) {
            lock(&self.0).insert(
                name.to_owned(),
                (PathBuf::from(format!("{dir}{name}")), bytes.to_vec()),
            );
        }
        fn remove(&self, name: &str) {
            lock(&self.0).remove(name);
        }
    }

    impl Host for Disk {
        fn locate(&self, name: &str) -> Option<PathBuf> {
            let n = name.trim_start_matches("./");
            let m = lock(&self.0);
            m.get(n)
                .or_else(|| m.get(&format!("{n}.tex")))
                .map(|(p, _)| p.clone())
        }
        fn read(&self, path: &Path) -> Option<Vec<u8>> {
            lock(&self.0)
                .values()
                .find(|(p, _)| p == path)
                .map(|(_, b)| b.clone())
        }
        fn stamp(&self, path: &Path) -> Option<Vec<u8>> {
            self.read(path)
                .map(|b| crate::tex::words_hash(&b).to_le_bytes().to_vec())
        }
    }

    /// A store in memory that keeps a graph, and can lose it.
    #[derive(Default)]
    struct Graphs(Mutex<HashMap<String, Vec<u8>>>);

    impl crate::host::Store for Graphs {
        fn get(&self, key: crate::host::Key<'_>) -> Option<Vec<u8>> {
            lock(&self.0).get(&format!("{key:?}")).cloned()
        }
        fn put(&self, key: crate::host::Key<'_>, bytes: &[u8]) {
            lock(&self.0).insert(format!("{key:?}"), bytes.to_vec());
        }
        fn remove(&self, key: crate::host::Key<'_>) {
            lock(&self.0).remove(&format!("{key:?}"));
        }
        fn format(&self, _name: &str) -> Option<([u8; 32], Vec<u8>)> {
            None
        }
        fn put_format(&self, _name: &str, _key: &[u8; 32], _bytes: &[u8]) {}
    }

    /// One session's build of the text on `disk`, keeping graphs in
    /// `store` (none: a clean build, no graph): its output and log, the
    /// nodes it ran, and its graph lines (loaded or not, saved).
    fn graph_build(
        text: &str,
        disk: &Arc<Disk>,
        store: Option<&Arc<Graphs>>,
    ) -> (Vec<u8>, String, u64, Vec<String>) {
        graph_build_as(job(), text, disk, store)
    }

    /// [`graph_build`] of job `job`.
    fn graph_build_as(
        job: Job,
        text: &str,
        disk: &Arc<Disk>,
        store: Option<&Arc<Graphs>>,
    ) -> (Vec<u8>, String, u64, Vec<String>) {
        let mut s = Session::new(
            job,
            Arc::from(text),
            disk.clone(),
            store.map(|s| s.clone() as Arc<dyn crate::host::Store>),
            Arc::new(Memory::default()),
            Arc::new(Status::default()),
        );
        s.keep_graphs(store.is_some());
        let r = s.build();
        assert!(r.internal.is_none(), "{:?}", r.internal);
        s.wait_streamed();
        let _ = s.save_graph();
        let out = r.main_output().map(|(_, b)| b.to_vec()).unwrap_or_default();
        assert!(!out.is_empty(), "no output: {}", r.out.log);
        (
            out,
            r.out.log.clone(),
            r.runs[0].commands_run,
            s.graph_notes(),
        )
    }

    /// The persisted graph (docs/spec-persisted-graph.md, step 3): a
    /// session's build saved, the next session of the document loads it
    /// and builds it as an edit, with the clean build's bytes: unchanged
    /// (no node run, the file kept), after a file it reads changed, after
    /// a file it looked for and did not find came, and after the name it
    /// read is found elsewhere (a file of the project's now shadowing
    /// another's). A file cut or with a bit flipped is refused and
    /// removed: a clean build, the same bytes.
    #[test]
    fn a_session_loads_the_graph_the_last_one_saved() {
        let text = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \\output={\\shipout\\box255} \\hbox{\\vrule width 5pt height 5pt}\\penalty-10000 \\input chap \\openin1=extra \\ifeof1 \\else \\closein1 \\input extra \\fi \\hbox{\\vrule width 7pt height 7pt}\\penalty-10000 \\end\n";
        let disk = Arc::new(Disk::default());
        disk.put(
            "chap.tex",
            "/p/",
            "\\hbox{\\vrule width 10pt height 5pt}\\penalty-10000 ",
        );
        let store = Arc::new(Graphs::default());
        let clean = |disk: &Arc<Disk>| graph_build(text, disk, None);
        let (cold, cold_log, _, notes) = graph_build(text, &disk, Some(&store));
        assert!(
            notes.iter().any(|l| l.contains("not loaded: none saved")),
            "{notes:?}"
        );
        assert!(
            notes.iter().any(|l| l.starts_with("graph: saved")),
            "{notes:?}"
        );
        // (unchanged: loaded, nothing run, the file kept)
        let (out, log, ran, notes) = graph_build(text, &disk, Some(&store));
        assert!(
            notes.iter().any(|l| l.starts_with("graph: loaded")),
            "{notes:?}"
        );
        assert!(
            notes.iter().any(|l| l.contains("unchanged since loaded")),
            "{notes:?}"
        );
        assert_eq!((ran, &out, &log), (0, &cold, &cold_log));
        // (a file read changed)
        disk.put(
            "chap.tex",
            "/p/",
            "\\hbox{\\vrule width 20pt height 5pt}\\penalty-10000 ",
        );
        let (out, log, ran, notes) = graph_build(text, &disk, Some(&store));
        assert!(
            notes
                .iter()
                .any(|l| l.starts_with("graph: loaded") && l.contains("1 files moved (chap.tex)")),
            "{notes:?}"
        );
        assert!(ran > 0);
        let (c, cl, ..) = clean(&disk);
        assert_ne!(c, cold, "the change changes the output");
        assert_eq!((&out, &log), (&c, &cl));
        // (a file looked for and not found comes)
        disk.put(
            "extra.tex",
            "/p/",
            "\\hbox{\\vrule width 30pt height 3pt}\\penalty-10000 ",
        );
        let (out, log, _, notes) = graph_build(text, &disk, Some(&store));
        assert!(
            notes
                .iter()
                .any(|l| l.contains("2 files moved (extra.tex, extra)")),
            "{notes:?}"
        );
        let (c, cl, ..) = clean(&disk);
        assert_eq!((&out, &log), (&c, &cl));
        // (a name found elsewhere now: the project's file over another's)
        disk.put(
            "chap.tex",
            "/q/",
            "\\hbox{\\vrule width 40pt height 4pt}\\penalty-10000 ",
        );
        let (out, log, _, notes) = graph_build(text, &disk, Some(&store));
        assert!(
            notes.iter().any(|l| l.contains("1 files moved (chap.tex)")),
            "{notes:?}"
        );
        let (c, cl, ..) = clean(&disk);
        assert_eq!((&out, &log), (&c, &cl));
        // (the file cut, a bit flipped: refused, removed, a clean build)
        let key = format!("{:?}", crate::host::Key::Doc("graph"));
        let saved = lock(&store.0).get(&key).cloned().expect("a graph saved");
        for bad in [saved[..saved.len() / 2].to_vec(), {
            let mut b = saved.clone();
            let at = b.len() - 100;
            b[at] ^= 4;
            b
        }] {
            lock(&store.0).insert(key.clone(), bad);
            let (out, log, _, notes) = graph_build(text, &disk, Some(&store));
            assert!(
                notes.iter().any(|l| l.starts_with("graph: not loaded")),
                "{notes:?}"
            );
            assert_eq!((&out, &log), (&c, &cl));
            // (and saved again whole)
            assert!(
                notes.iter().any(|l| l.starts_with("graph: saved")),
                "{notes:?}"
            );
        }
        // (the saved file loads again)
        let (out, _, ran, notes) = graph_build(text, &disk, Some(&store));
        assert!(
            notes.iter().any(|l| l.starts_with("graph: loaded")),
            "{notes:?}"
        );
        assert_eq!((ran, &out), (0, &c));
    }

    /// A loaded graph trusts no answer it saved: every file a build read
    /// or looked for and did not find is asked again, the host's keys
    /// those of the bytes (the browser's, VS Code's: the same bytes, the
    /// same key), the files in a folder, a figure's binary bytes among
    /// them (`\openin`, and pdfTeX's `\pdffilesize`). Each session's
    /// build has the bytes of a clean build of the same files: a file
    /// missing at the save that is there now, one there that changed or
    /// went, one that went and came back with the bytes it had (the key
    /// kept for its read at the first save is no key of a file the job
    /// wrote), and another document saved under the same key, which
    /// lacked the files, then this one's again.
    #[test]
    fn a_loaded_graph_asks_every_file_again() {
        const RED8: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8,
            8, 2, 0, 0, 0, 75, 109, 41, 220, 0, 0, 0, 17, 73, 68, 65, 84, 120, 218, 99, 248, 207,
            192, 128, 21, 49, 12, 45, 9, 0, 40, 255, 63, 193, 206, 119, 200, 79, 0, 0, 0, 0, 73,
            69, 78, 68, 174, 66, 96, 130,
        ];
        const BLUE16: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 16, 0, 0, 0, 16,
            8, 2, 0, 0, 0, 144, 145, 104, 54, 0, 0, 0, 21, 73, 68, 65, 84, 120, 218, 99, 96, 96,
            248, 79, 34, 26, 213, 48, 170, 97, 216, 106, 0, 0, 146, 219, 255, 1, 208, 62, 163, 210,
            0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        let head = "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1 \\pdfcompresslevel=0 \\vsize=100pt \\hsize=100pt \\output={\\shipout\\box255} \\hbox{\\vrule width 5pt height 5pt}\\penalty-10000 ";
        // (this document: a file it may not find, and a figure, each in a folder)
        let text = format!(
            "{head}\\openin1=sub/extra \\ifeof1 \\else \\closein1 \\input sub/extra \\fi \\openin2=figs/fig.png \\ifeof2 \\else \\closein2 \\hbox{{\\vrule width \\pdffilesize{{figs/fig.png}}pt height 2pt}}\\penalty-10000 \\fi \\hbox{{\\vrule width 7pt height 7pt}}\\penalty-10000 \\end\n"
        );
        // (another document, saved under the same key: neither file)
        let other = format!("{head}\\input chap \\end\n");
        let pdftex = || Job {
            engine: crate::tex::engine("pdftex").unwrap(),
            ..job()
        };
        let disk = Arc::new(Disk::default());
        disk.put(
            "chap.tex",
            "/p/",
            "\\hbox{\\vrule width 10pt height 5pt}\\penalty-10000 ",
        );
        let extra = "\\hbox{\\vrule width 30pt height 3pt}\\penalty-10000 ";
        let store = Arc::new(Graphs::default());
        let mut seen: Vec<Vec<u8>> = Vec::new();
        // (a session's build of `text` with the graph saved last: loaded,
        // and the clean build's bytes)
        let mut step = |what: &str, text: &str, moved: &[&str]| {
            let (out, log, _, notes) = graph_build_as(pdftex(), text, &disk, Some(&store));
            let (c, cl, ..) = graph_build_as(pdftex(), text, &disk, None);
            assert!(
                notes.iter().any(|l| l.starts_with("graph: loaded")),
                "{what}: {notes:?}"
            );
            let line = notes
                .iter()
                .find(|l| l.starts_with("graph: loaded"))
                .cloned()
                .unwrap_or_default();
            for m in moved {
                assert!(line.contains(m), "{what}: {m} not moved: {line}");
            }
            assert!(out == c, "{what}: not the clean build's bytes: {line}");
            assert_eq!(log, cl, "{what}");
            assert!(
                notes.iter().any(|l| l.starts_with("graph: saved")),
                "{what}: {notes:?}"
            );
            seen.push(c);
        };
        // (saved with the figure there and the file not)
        disk.put_bytes("figs/fig.png", "/p/", RED8);
        let (_, _, _, notes) = graph_build_as(pdftex(), &text, &disk, Some(&store));
        assert!(
            notes.iter().any(|l| l.starts_with("graph: saved")),
            "{notes:?}"
        );
        // (missing then, there now)
        disk.put("sub/extra.tex", "/p/", extra);
        step("the file came", &text, &["sub/extra"]);
        // (the figure's bytes changed)
        disk.put_bytes("figs/fig.png", "/p/", BLUE16);
        step("the figure changed", &text, &["figs/fig.png"]);
        // (both gone)
        disk.remove("figs/fig.png");
        disk.remove("sub/extra.tex");
        step("both went", &text, &["figs/fig.png", "sub/extra"]);
        // (both back, with the bytes they had when last read)
        disk.put_bytes("figs/fig.png", "/p/", BLUE16);
        disk.put("sub/extra.tex", "/p/", extra);
        step("both came back", &text, &["figs/fig.png", "sub/extra"]);
        // (another document under the same key, without them; then this
        // one with them again)
        disk.remove("figs/fig.png");
        disk.remove("sub/extra.tex");
        step("another document", &other, &[]);
        disk.put_bytes("figs/fig.png", "/p/", BLUE16);
        disk.put("sub/extra.tex", "/p/", extra);
        step("this document again", &text, &["figs/fig.png", "sub/extra"]);
        // (each step's output its own: the files reached the pages)
        assert_ne!(seen[0], seen[1], "the figure's change reached the pages");
        assert_ne!(seen[1], seen[2], "the files' going reached the pages");
        assert_eq!(seen[1], seen[3]);
        assert_eq!(seen[3], seen[5]);
    }

    /// What a session's build kept beside its graph (`Session::save_starts`)
    /// is taken by the next session where the graph is gone: the text the same,
    /// edited, or the bytes not what they were, the PDF is a clean build's.
    /// (The braces are set up by number: a text that shows it sets them up is a
    /// format's source, one node, and takes no starts.)
    #[test]
    fn starts_kept_are_taken_where_the_graph_is_gone() {
        let page = |n: usize| {
            format!(
                "\\advance\\count1 by {n} \\hbox{{\\vrule width {n}pt height \\count1pt}}\\penalty-10000\n\n"
            )
        };
        let text = |more: &str| {
            let pages: String = (1..40).map(page).collect();
            format!(
                "\\count9=124 \\advance\\count9 by-1 \\catcode\\count9=1 \\advance\\count9 by2 \\catcode\\count9=2 \\vsize=100pt \\hsize=100pt \\output={{\\shipout\\box255}}\n\n{more}{pages}\\end\n"
            )
        };
        let build = |text: &str, store: &Arc<Graphs>, on: bool| {
            let mut s = Session::new(
                crate::session::Job {
                    threads: Some(4),
                    ..job()
                },
                Arc::from(text),
                Arc::new(Disk::default()),
                Some(store.clone() as Arc<dyn crate::host::Store>),
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            );
            s.keep_graphs(true);
            s.keep_starts(on);
            let r = s.build();
            assert!(r.internal.is_none(), "{:?}", r.internal);
            s.wait_streamed();
            let pdf = r.main_output().map(|(_, b)| b.to_vec()).unwrap_or_default();
            assert!(pdf.len() > 100);
            (s, pdf)
        };
        let store = Arc::new(Graphs::default());
        let key = |k| format!("{:?}", crate::host::Key::Doc(k));
        let (s, first) = build(&text(""), &store, true);
        let took = |s: &Session| {
            s.graph_notes()
                .iter()
                .any(|l| l.contains("of an earlier build"))
        };
        assert!(!took(&s));
        assert!(s.save_starts().is_some_and(|l| l.contains("saved")));
        drop(s);
        let kept = lock(&store.0).get(&key("starts")).cloned().expect("kept");
        for more in ["", "\\advance\\count1 by 3 \\vskip 1pt\n\n"] {
            let clean = build(&text(more), &Arc::new(Graphs::default()), false).1;
            assert_eq!(
                more.is_empty(),
                clean == first,
                "the edit reached the pages"
            );
            for change in [0u8, 1, 2] {
                let mut bytes = kept.clone();
                match change {
                    0 => {}
                    1 => bytes.truncate(kept.len() / 2),
                    _ => bytes.iter_mut().skip(40).step_by(97).for_each(|b| *b ^= 5),
                }
                let store = Arc::new(Graphs::default());
                lock(&store.0).insert(key("starts"), bytes);
                let (s, pdf) = build(&text(more), &store, true);
                assert!(took(&s));
                assert!(
                    pdf == clean,
                    "bytes {change} of an edit {more:?}: another PDF"
                );
            }
        }
    }

    /// A host that builds once (`Session::one_build`: its link keeps
    /// nothing for a next one) and all the same builds again after an edit
    /// has the clean build's file each time.
    #[test]
    fn a_host_of_one_build_may_still_edit() {
        let text = |w: usize| {
            format!(
                "\\catcode`\\{{=1 \\catcode`\\}}=2 \\vsize=100pt \\hsize=100pt \\output={{\\shipout\\box255}} \\pdfoutput=1 \\hbox{{\\vrule width 5pt height 5pt}}\\penalty-10000 \\hbox{{\\vrule width {w}pt height 7pt}}\\penalty-10000 \\end\n"
            )
        };
        let build = |s: &mut Session| {
            let r = s.build();
            assert!(r.internal.is_none(), "{:?}", r.internal);
            s.wait_streamed();
            let out = r.main_output().map(|(_, b)| b.to_vec()).unwrap_or_default();
            assert!(out.starts_with(b"%PDF"), "{}", r.out.log);
            out
        };
        let start = |w: usize, one: bool| {
            let mut s = Session::new(
                Job {
                    engine: crate::tex::engine("pdftex").unwrap(),
                    ..job()
                },
                Arc::from(text(w)),
                Arc::new(Nothing),
                None,
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            );
            s.one_build = one;
            s
        };
        let mut s = start(7, true);
        assert!(build(&mut s) == build(&mut start(7, false)), "the build");
        for w in [8, 30] {
            s.set_text(text(w));
            assert!(
                build(&mut s) == build(&mut start(w, false)),
                "edited to {w}"
            );
        }
    }

    /// A save given up (`Session::save_graph_until`: what a host that
    /// saves at idle does when an edit comes, the wasm core) stores
    /// nothing, at any point it is stopped, and the build stands as it
    /// was: the save after it is whole, and the next session loads it,
    /// nothing run, the clean build's bytes.
    #[test]
    fn a_save_given_up_stores_nothing() {
        let text = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \\output={\\shipout\\box255} \\hbox{\\vrule width 5pt height 5pt}\\penalty-10000 \\input chap \\hbox{\\vrule width 7pt height 7pt}\\penalty-10000 \\end\n";
        let disk = Arc::new(Disk::default());
        disk.put(
            "chap.tex",
            "/p/",
            "\\hbox{\\vrule width 10pt height 5pt}\\penalty-10000 ",
        );
        let store = Arc::new(Graphs::default());
        let key = format!("{:?}", crate::host::Key::Doc("graph"));
        let mut s = Session::new(
            job(),
            Arc::from(text),
            disk.clone(),
            Some(store.clone() as Arc<dyn crate::host::Store>),
            Arc::new(Memory::default()),
            Arc::new(Status::default()),
        );
        s.keep_graphs(true);
        let r = s.build();
        assert!(r.internal.is_none(), "{:?}", r.internal);
        s.wait_streamed();
        let cold = r.main_output().map(|(_, b)| b.to_vec()).unwrap_or_default();
        // (stopped at once, then after 1, 2, ... of its asks: each time nothing stored)
        let mut asks = 0usize;
        for after in 0.. {
            let n = std::sync::atomic::AtomicUsize::new(0);
            let l = s
                .save_graph_until(&|| n.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= after)
                .unwrap_or_default();
            if l.starts_with("graph: saved") {
                asks = after;
                break;
            }
            assert!(l.contains("not saved: given up"), "{l}");
            assert!(
                lock(&store.0).get(&key).is_none(),
                "stored, stopped after {after}"
            );
        }
        assert!(asks > 2, "the save asked {asks} times");
        let saved = lock(&store.0).get(&key).cloned().expect("saved whole");
        assert_eq!(
            s.save_graph()
                .as_deref()
                .map(|l| l.starts_with("graph: saved")),
            Some(true)
        );
        assert_eq!(
            lock(&store.0).get(&key),
            Some(&saved),
            "the same build saves the same bytes"
        );
        drop(s);
        let (out, _, ran, notes) = graph_build(text, &disk, Some(&store));
        assert!(
            notes.iter().any(|l| l.starts_with("graph: loaded")),
            "{notes:?}"
        );
        assert_eq!((ran, &out), (0, &cold));
    }

    /// A save made in slices (`Session::graph_save_start`, `graph_save_more`:
    /// the wasm core without threads, a slice a step, its host's requests
    /// answered between two) stores the bytes the whole save stores, however
    /// small its slices; one given up after any slice stores nothing, and the
    /// build stands as it was.
    #[test]
    fn a_save_in_slices_is_the_whole_save() {
        let text = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \\output={\\shipout\\box255} \\hbox{\\vrule width 5pt height 5pt}\\penalty-10000 \\input chap \\hbox{\\vrule width 7pt height 7pt}\\penalty-10000 \\end\n";
        let disk = Arc::new(Disk::default());
        disk.put(
            "chap.tex",
            "/p/",
            "\\hbox{\\vrule width 10pt height 5pt}\\penalty-10000 ",
        );
        let store = Arc::new(Graphs::default());
        let key = format!("{:?}", crate::host::Key::Doc("graph"));
        let mut s = Session::new(
            job(),
            Arc::from(text),
            disk.clone(),
            Some(store.clone() as Arc<dyn crate::host::Store>),
            Arc::new(Memory::default()),
            Arc::new(Status::default()),
        );
        s.keep_graphs(true);
        let r = s.build();
        assert!(r.internal.is_none(), "{:?}", r.internal);
        s.wait_streamed();
        let cold = r.main_output().map(|(_, b)| b.to_vec()).unwrap_or_default();
        assert!(
            s.save_graph()
                .is_some_and(|l| l.starts_with("graph: saved")),
            "the whole save"
        );
        let whole = lock(&store.0).remove(&key).expect("saved whole");
        // (a slice paused at its first ask: the most slices there can be)
        let mut g = s.graph_save_start().expect("a save to make");
        let mut slices = 1usize;
        let line = loop {
            if let Some(l) = s.graph_save_more(&mut g, &|| true) {
                break l;
            }
            assert!(lock(&store.0).get(&key).is_none(), "stored before its end");
            slices += 1;
        };
        assert!(line.starts_with("graph: saved"), "{line}");
        assert!(line.contains(&format!("in {slices} slices")), "{line}");
        assert!(slices > 20, "{slices} slices");
        assert_eq!(
            lock(&store.0).remove(&key).as_ref(),
            Some(&whole),
            "the slices' bytes are the whole save's"
        );
        // (given up after 1, 2, ... slices: nothing stored)
        for after in (1..slices).step_by(slices / 7 + 1) {
            let mut g = s.graph_save_start().expect("a save to make");
            for _ in 0..after {
                assert!(s.graph_save_more(&mut g, &|| true).is_none());
            }
            let l = s.graph_save_given_up(g);
            assert!(l.contains("not saved: given up"), "{l}");
            assert!(
                lock(&store.0).get(&key).is_none(),
                "stored, given up after {after}"
            );
        }
        // (and saved whole again after them, the same bytes)
        assert!(
            s.save_graph()
                .is_some_and(|l| l.starts_with("graph: saved"))
        );
        assert_eq!(lock(&store.0).get(&key), Some(&whole));
        drop(s);
        let (out, _, ran, notes) = graph_build(text, &disk, Some(&store));
        assert!(
            notes.iter().any(|l| l.starts_with("graph: loaded")),
            "{notes:?}"
        );
        assert_eq!((ran, &out), (0, &cold));
    }

    /// The cold build at the first step, an editor's buffer built at the
    /// next, the viewer's state and events as `phitex watch` gives them.
    #[test]
    fn steps_build_the_buffers() {
        let sink = Arc::new(Memory::default());
        let mut d = Document::new(session(&pages(1), sink.clone()), "doc.tex");
        let ev = step(&mut d);
        let built = ev
            .iter()
            .find(|e| e["event"] == "build")
            .expect("the cold build");
        assert_eq!(built["pages"], 1, "{ev:?}");
        assert_eq!(built["ok"], true, "{ev:?}");
        assert!(ev.iter().any(|e| e["event"] == "settled"), "{ev:?}");
        assert_eq!(d.output().map(|o| o.0), Some("dvi"));
        assert!(sink.get("doc.dvi").is_some(), "the DVI written to the sink");
        // (nothing asked: nothing built)
        assert!(d.step().iter().all(|e| e["event"] != "build"));
        let r = d.request(&json!({"id": 7, "op": "set_file", "file": "doc.tex", "text": pages(3)}));
        assert_eq!(r["id"], 7, "{r}");
        let ev = step(&mut d);
        let built = ev
            .iter()
            .find(|e| e["event"] == "build")
            .expect("the edit's build");
        assert_eq!(built["pages"], 3, "{ev:?}");
        assert_eq!(built["why"], "doc.tex (editor)", "{ev:?}");
        let p = d.request(&json!({"id": 8, "op": "pages"}));
        assert_eq!(p["json"]["pages"].as_array().map(Vec::len), Some(3), "{p}");
    }

    /// An edit's warnings at their places are made after its build, in a
    /// step of their own once nothing is asked (never on the typing
    /// path), and reach the viewer and the language server then; an
    /// edit with an error has its diagnostics at once.
    #[test]
    fn an_edits_warnings_come_after_its_build() {
        let doc = |boxes: usize, error: bool| {
            let mut t = "\\catcode`\\{=1 \\catcode`\\}=2 \\hsize=100pt \\vsize=100pt \\output={\\shipout\\box255} ".to_owned();
            for _ in 0..boxes {
                t.push_str("\\hbox to 10pt{\\vrule width 50pt}\n");
            }
            if error {
                t.push_str("\\undefinedcs\n");
            }
            t.push_str("\\end\n");
            t
        };
        let mut d = Document::new(
            session(&doc(1, false), Arc::new(Memory::default())),
            "doc.tex",
        );
        let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
        let s = sent.clone();
        let server = d.lsp(Box::new(move |v| lock(&s).push(v.clone())), None);
        server.handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"rootUri": "file:///p"}}));
        server.handle(&json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
        let warnings = |e: &Value| {
            e["items"].as_array().map_or(0, |v| {
                v.iter().filter(|d| d["severity"] == "warning").count()
            })
        };
        let ev = step(&mut d);
        let cold = ev
            .iter()
            .find(|e| e["event"] == "diagnostics")
            .expect("the cold build's");
        assert_eq!(warnings(cold), 1, "{ev:?}");
        while d.pending() {
            step(&mut d);
        }
        lock(&sent).clear();
        d.request(&json!({"id": 2, "op": "set_file", "file": "doc.tex", "text": doc(3, false)}));
        let ev = step(&mut d);
        assert!(ev.iter().any(|e| e["event"] == "build"), "{ev:?}");
        assert!(
            ev.iter().all(|e| e["event"] != "diagnostics"),
            "not on the typing path: {ev:?}"
        );
        let status = lock(&sent)
            .iter()
            .rev()
            .find(|m| m["method"] == "phitex/status")
            .cloned();
        assert_eq!(
            status
                .as_ref()
                .map(|m| m["params"]["warnings_updating"].clone()),
            Some(json!(true)),
            "{status:?}"
        );
        assert!(d.pending());
        let mut later = Vec::new();
        while d.pending() {
            later.extend(d.step());
        }
        let late = later
            .iter()
            .find(|e| e["event"] == "diagnostics")
            .expect("made once idle");
        assert_eq!(warnings(late), 3, "{later:?}");
        let got = lock(&sent).clone();
        let published = got
            .iter()
            .rev()
            .find(|m| m["method"] == "textDocument/publishDiagnostics")
            .expect("published");
        assert_eq!(
            published["params"]["diagnostics"].as_array().map(Vec::len),
            Some(3),
            "{published}"
        );
        let status = got
            .iter()
            .rev()
            .find(|m| m["method"] == "phitex/status")
            .expect("a status");
        assert_eq!(status["params"]["warnings"], 3, "{status}");
        assert_eq!(status["params"]["warnings_updating"], false, "{status}");
        // (an error: at once, at its place)
        d.request(&json!({"id": 3, "op": "set_file", "file": "doc.tex", "text": doc(1, true)}));
        let ev = step(&mut d);
        let now = ev
            .iter()
            .find(|e| e["event"] == "diagnostics")
            .expect("with the build");
        assert!(
            now["items"]
                .as_array()
                .is_some_and(|v| v.iter().any(|d| d["severity"] == "error" && d["line"] == 2)),
            "{now}"
        );
    }

    /// A document's language server (the wasm core's): told the cold
    /// build's start, its progress (the same records as the viewer's
    /// `progress` events) and its end; an editor's buffer given by
    /// `didOpen` built at the next step, published.
    #[test]
    fn the_lsp_is_told_each_build() {
        let mut d = Document::new(session(&pages(3), Arc::new(Memory::default())), "doc.tex");
        let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
        let s = sent.clone();
        let server = d.lsp(Box::new(move |v| lock(&s).push(v.clone())), None);
        server.handle(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "rootUri": "file:///p", "capabilities": {"window": {"workDoneProgress": true}}}}),
        );
        server.handle(&json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
        let ev = step(&mut d);
        let progress: Vec<&Value> = ev.iter().filter(|e| e["event"] == "progress").collect();
        assert!(
            progress.iter().any(|e| e["phase"] == "typesetting"
                && e["pass"] == 1
                && e["pages"].as_u64() >= Some(1)),
            "the viewer's progress events: {ev:?}"
        );
        let got = lock(&sent).clone();
        let of = |m: &str| {
            got.iter()
                .filter(|v| v["method"] == m)
                .cloned()
                .collect::<Vec<_>>()
        };
        let p = of("$/progress");
        assert_eq!(p[0]["params"]["value"]["kind"], "begin", "{got:?}");
        assert!(
            p.iter().any(|v| v["params"]["value"]["message"]
                .as_str()
                .is_some_and(|m| m.starts_with("Typesetting page"))),
            "{got:?}"
        );
        let end = &p.last().unwrap()["params"]["value"];
        assert_eq!(end["kind"], "end", "{got:?}");
        assert!(
            end["message"]
                .as_str()
                .is_some_and(|m| m.ends_with(", 3 pages")),
            "{end}"
        );
        let st = of("phitex/status");
        assert_eq!(st[0]["params"]["state"], "starting", "{st:?}");
        let last = &st.last().unwrap()["params"];
        assert_eq!(
            (&last["state"], &last["pages"], &last["engine"]),
            (&json!("ready"), &json!(3), &json!("wasm")),
            "{st:?}"
        );
        assert_eq!(
            of("textDocument/publishDiagnostics")[0]["params"]["uri"],
            "file:///p/doc.tex"
        );
        // (the editor's buffer: a document opened is built at the next step)
        lock(&sent).clear();
        server.handle(
            &json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": "file:///p/doc.tex", "text": pages(1)}}}),
        );
        let ev = step(&mut d);
        let built = ev.iter().find(|e| e["event"] == "build").expect("built");
        assert_eq!(built["pages"], 1, "{ev:?}");
        let got = lock(&sent).clone();
        assert_eq!(got.last().unwrap()["params"]["pages"], 1, "{got:?}");
        // (savePdf: no PDF of a DVI build without dvipdfmx here: said)
        server.handle(
            &json!({"jsonrpc": "2.0", "id": 5, "method": "workspace/executeCommand",
            "params": {"command": "phitex.savePdf", "arguments": [{}]}}),
        );
        assert!(lock(&sent).last().unwrap()["error"]["message"].is_string());
    }

    /// `n` pages after a loop of `k` steps (each an assignment): a build
    /// that takes a while.
    fn slow(k: u32, n: usize) -> String {
        let mut t = format!(
            "\\catcode`\\{{=1 \\catcode`\\}}=2 \\count1=0 \\def\\l{{\\advance\\count1 by1 \\ifnum\\count1<{k} \\expandafter\\l\\fi}}\\l "
        );
        for _ in 0..n {
            t.push_str("\\shipout\\hbox{}");
        }
        t.push_str("\\end\n");
        t
    }

    /// Events given as they happen ([`Document::new_with_emit`]): the same
    /// as a collecting document's step returns, in order, the step itself
    /// returning none.
    #[test]
    fn events_go_to_the_host_as_they_happen() {
        let mut collected =
            Document::new(session(&pages(2), Arc::new(Memory::default())), "doc.tex");
        let want: Vec<Value> = collected.step();
        let got: Arc<Mutex<Vec<Value>>> = Arc::default();
        let g = got.clone();
        let mut d = Document::new_with_emit(
            session(&pages(2), Arc::new(Memory::default())),
            "doc.tex",
            move |v| {
                lock(&g).push(v);
            },
        );
        assert!(d.step().is_empty(), "the events are the host's");
        let kinds = |vs: &[Value]| vs.iter().map(|e| e["event"].clone()).collect::<Vec<_>>();
        let got = lock(&got).clone();
        assert_eq!(kinds(&got), kinds(&want), "{got:?}");
        assert!(kinds(&got).contains(&json!("settled")) && kinds(&got).contains(&json!("build")));
    }

    /// An edit of the main file sent from another thread while a build
    /// runs ([`Document::absorber`]) is taken by that build: its result is
    /// the edited text's (its pages, its output the same as a cold build
    /// of that text), and the next step builds nothing.
    #[test]
    fn an_edit_sent_while_a_build_runs_is_taken_by_it() {
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let tx = Mutex::new(tx);
        let ev = events.clone();
        let sink = Arc::new(Memory::default());
        let mut d = Document::new_with_emit(session(&pages(1), sink), "doc.tex", move |v| {
            if v["event"] == "building" && v["on"] == true {
                let _ = lock(&tx).send(());
            }
            lock(&ev).push(v);
        });
        step(&mut d);
        // (a bound, not a wait for ever: an event never sent fails, named)
        let began = std::time::Duration::from_secs(60);
        assert_eq!(
            rx.recv_timeout(began).ok(),
            Some(()),
            "the cold build's {{\"event\": \"building\", \"on\": true}}"
        );
        let edited = pages(3);
        let absorb = d.absorber();
        let e2 = edited.clone();
        // (sent once the edit's build has run a while)
        let sender = std::thread::spawn(move || {
            rx.recv_timeout(began)
                .expect("the edit's build began: {\"event\": \"building\", \"on\": true}");
            std::thread::sleep(std::time::Duration::from_millis(300));
            absorb(Ask::SetFile {
                file: "doc.tex".into(),
                text: e2,
            });
        });
        lock(&events).clear();
        d.push(Ask::SetFile {
            file: "doc.tex".into(),
            text: slow(4_000_000, 2),
        });
        let t = Instant::now();
        step(&mut d);
        let wall = t.elapsed();
        sender.join().unwrap();
        let ev = lock(&events).clone();
        let builds: Vec<&Value> = ev.iter().filter(|e| e["event"] == "build").collect();
        assert_eq!(builds.len(), 1, "{ev:?}");
        assert_eq!(
            builds[0]["pages"], 3,
            "the edit sent while it ran (the build took {wall:?}): {ev:?}"
        );
        lock(&events).clear();
        step(&mut d);
        assert!(
            lock(&events).iter().all(|e| e["event"] != "build"),
            "built already: {:?}",
            lock(&events)
        );
        let mut cold = Document::new(session(&edited, Arc::new(Memory::default())), "doc.tex");
        cold.step();
        assert_eq!(
            d.output().map(|o| o.1),
            cold.output().map(|o| o.1),
            "the cold build's output"
        );
    }

    /// An editor's ranged edits of the main file, from two threads in
    /// turn and a request between: each spliced into the buffer the asks
    /// before it left, the build of the text they make.
    #[test]
    fn ranged_edits_from_any_thread_splice_in_order() {
        let mut d = Document::new(session(&pages(1), Arc::new(Memory::default())), "doc.tex");
        step(&mut d);
        let text = pages(1);
        d.push(Ask::SetFile {
            file: "doc.tex".into(),
            text: text.clone(),
        });
        let at = text.find("\\end").unwrap();
        let absorb = d.absorber();
        std::thread::spawn(move || {
            absorb(Ask::Edit {
                file: "doc.tex".into(),
                start: at,
                end: at,
                text: "\\shipout\\hbox{}".into(),
            });
        })
        .join()
        .unwrap();
        let r = d.request(&json!({"id": 1, "op": "edit", "file": "doc.tex", "start": at, "end": at, "text": "\\shipout\\hbox{}"}));
        assert_eq!(r["id"], 1, "{r}");
        let ev = step(&mut d);
        let built = ev.iter().find(|e| e["event"] == "build").expect("built");
        assert_eq!(built["pages"], 3, "{ev:?}");
    }

    /// Every edit asked is told its end, `settled`, once, whether it is
    /// built or leaves the text as the last build took it (a character
    /// replaced by itself, an insert and its deletion, the whole file as
    /// it is, a file no job reads named outside the project): the viewer
    /// sends the next edit only then (issue #86: Overleaf's Instant view
    /// stood still for good after `}` was typed over the editor's own).
    /// The edit after each is built, a clean build's output.
    #[test]
    fn an_edit_that_changes_nothing_is_told_its_end() {
        let doc = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \
            \\output={\\shipout\\box255}\n\\hbox{abc}\n\n\\penalty-10000 \\end\n";
        let session = |text: &str| {
            Session::new(
                job(),
                Arc::from(text),
                Arc::new(Nothing),
                None,
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            )
        };
        let ends = |ev: &[Value]| {
            ev.iter()
                .filter(|e| e["event"] == "settled" || e["event"] == "failed")
                .count()
        };
        let built = |ev: &[Value]| ev.iter().any(|e| e["event"] == "build");
        let edit = |s: usize, e: usize, t: &str| json!({"id": 1, "op": "edit", "file": "doc.tex", "start": s, "end": e, "text": t});
        let set = |f: &str, t: &str| json!({"id": 1, "op": "set_file", "file": f, "text": t});
        let mut d = Document::new(session(doc), "doc.tex");
        step(&mut d);
        assert_eq!(d.request(&set("doc.tex", doc))["json"]["queued"], true);
        let ev = step(&mut d);
        assert!(!built(&ev), "the editor's buffer, as on disk: {ev:?}");
        assert_eq!(ends(&ev), 1, "the editor's buffer, as on disk: {ev:?}");
        let mut text = doc.to_owned();
        for k in 0..6 {
            // (typed inside the box: the closing brace after it)
            let at = text.find("}\n\n").unwrap();
            let (what, asks) = match k {
                0 => ("a character by itself", vec![edit(at, at + 1, "}")]),
                1 => (
                    "an insert and its deletion",
                    vec![edit(at, at, "xy"), edit(at, at + 2, "")],
                ),
                2 => ("the whole file", vec![edit(0, text.len(), &text)]),
                3 => ("the whole file set", vec![set("doc.tex", &text)]),
                4 => (
                    "two places, each by itself",
                    vec![edit(0, 1, "\\"), edit(at, at + 1, "}")],
                ),
                _ => ("a file outside the project", vec![set("../x.tex", "x")]),
            };
            for a in &asks {
                assert_eq!(d.request(a)["json"]["queued"], true, "{what}");
            }
            let ev = step(&mut d);
            assert!(!built(&ev), "{what}: nothing to build: {ev:?}");
            assert_eq!(ends(&ev), 1, "{what}: its end told once: {ev:?}");
            // (nothing asked since: nothing told)
            assert_eq!(ends(&step(&mut d)), 0, "{what}: told once");
            // (the edit after it)
            d.request(&edit(at, at, "d"));
            text.insert(at, 'd');
            let ev = step(&mut d);
            assert!(built(&ev), "{what}: the edit after it: {ev:?}");
            assert_eq!(ends(&ev), 1, "{what}: the edit after it: {ev:?}");
            let mut cold = Document::new(session(&text), "doc.tex");
            step(&mut cold);
            assert_eq!(
                d.output().map(|o| o.1),
                cold.output().map(|o| o.1),
                "{what}: the edit after it, a clean build's output"
            );
        }
        // (an edit the running build took, asked before its end was told:
        // that end is its own)
        let absorb = d.absorber();
        let at = text.find("}\n\n").unwrap();
        d.request(&edit(at, at, "e"));
        absorb(Ask::Edit {
            file: "doc.tex".into(),
            start: at,
            end: at + 1,
            text: "e".into(),
        });
        assert_eq!(ends(&step(&mut d)), 1);
        assert_eq!(ends(&step(&mut d)), 0);
    }

    /// The viewer's `edit` counts UTF-16 code units of the buffer, as the
    /// editors give them (LSP's didChange too): a keystroke after Arabic
    /// text is placed there, the next paragraph's macro argument read as
    /// it is written, and the output a cold build's of the editor's text.
    /// Sent in UTF-8 bytes (the viewer did), each keystroke went 12 units
    /// later, into the next paragraph's `\lang{hindi}`, its language
    /// argument then a name no language has: "The language ... is not
    /// loaded" (the frontends' xe-multi scenario, polyglossia's
    /// `\textlang`). The Arabic is a comment here: the edit's place is
    /// the core's, before any engine reads the text.
    #[test]
    fn an_edit_after_wide_characters_is_placed_in_utf16_units() {
        let doc = "\\catcode`\\{=1 \\catcode`\\}=2 \\catcode`\\#=6 \
            \\vsize=100pt \\hsize=100pt \\output={\\shipout\\box255}\n\
            \\def\\lang#1#2{\\expandafter\\ifx\\csname l@#1\\endcsname\\relax \
            \\errmessage{The language #1 is not loaded}\\fi\\hbox{#2}}\n\
            \\expandafter\\def\\csname l@arabic\\endcsname{}\\expandafter\\def\\csname l@hindi\\endcsname{}\n\
            % مرحبا بالعالم\n\\lang{arabic}{abc}\n\n\\lang{hindi}{def}\n\n\\penalty-10000 \\end\n";
        let u16 = |s: &str, byte: usize| s[..byte].encode_utf16().count();
        let session = |text: &str| {
            Session::new(
                job(),
                Arc::from(text),
                Arc::new(Nothing),
                None,
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            )
        };
        // (TeX's errors: the build's other lines are the host's, "no
        // dvipdfmx here")
        let tex_errors = |b: &Value| -> Vec<Value> {
            b["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|e| e.as_str().is_some_and(|e| e.starts_with('!')))
                .cloned()
                .collect()
        };
        let mut d = Document::new(session(doc), "doc.tex");
        step(&mut d);
        // (the editor's buffer, as an open gives it: the edits apply to it)
        d.push(Ask::SetFile {
            file: "doc.tex".into(),
            text: doc.into(),
        });
        let mut text = doc.to_owned();
        for (k, ch) in [" ", "x", "yz"].into_iter().enumerate() {
            // (typed before the first paragraph's closing brace)
            let byte = text.find("}\n\n\\lang{hindi}").unwrap();
            let u = u16(&text, byte);
            let r = d.request(&json!({"id": k, "op": "edit", "file": "doc.tex", "start": u, "end": u, "text": ch}));
            assert_eq!(r["ok"], true, "edit {k}: {r}");
            text.insert_str(byte, ch);
            let ev = step(&mut d);
            let built = ev
                .iter()
                .find(|e| e["event"] == "build")
                .unwrap_or_else(|| panic!("edit {k}: built: {ev:?}"));
            assert_eq!(tex_errors(built), Vec::<Value>::new(), "edit {k}: {built}");
            let mut cold = Document::new(session(&text), "doc.tex");
            let cev = cold.step();
            let cb = cev.iter().find(|e| e["event"] == "build").expect("cold");
            assert_eq!(
                tex_errors(cb),
                Vec::<Value>::new(),
                "edit {k}: the cold build: {cb}"
            );
            assert_eq!(
                d.output().map(|o| o.1),
                cold.output().map(|o| o.1),
                "edit {k}: the cold build's output"
            );
        }
        assert!(
            text.contains("\\lang{arabic}{abc xyz}\n\n\\lang{hindi}{def}"),
            "{text}"
        );
    }

    /// A TFM no font map has an entry for (`oracle/fixtures/pdf`'s
    /// nomap10.tfm, cmr10's metrics), and no other file.
    struct NoMap;

    impl Host for NoMap {
        fn locate(&self, name: &str) -> Option<PathBuf> {
            (name.trim_end_matches(".tfm") == "nomap10").then(|| PathBuf::from("nomap10.tfm"))
        }
        fn read(&self, path: &Path) -> Option<Vec<u8>> {
            (path == Path::new("nomap10.tfm"))
                .then(|| include_bytes!("../../../../oracle/fixtures/pdf/nomap10.tfm").to_vec())
        }
    }

    /// A viewer's PDF kept as update sections where no file is written
    /// (`Session::view_layout`): an edit's file is the last one's bytes
    /// and the objects that changed, and the file made exact when idle
    /// is the one a build from nothing writes.
    #[test]
    fn a_viewers_file_is_updated_then_made_exact() {
        let doc = |w: usize| {
            let mut t =
                "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1 \\pdfcompresslevel=0\n".to_owned();
            for k in 0..3 {
                t.push_str(&format!(
                    "\\shipout\\hbox{{\\vrule width {}pt height 5pt}}\n",
                    10 + k + w
                ));
            }
            t.push_str("\\end\n");
            t
        };
        let session = |text: &str| {
            Session::new(
                Job {
                    engine: crate::tex::engine("pdftex").unwrap(),
                    ..job()
                },
                Arc::from(text),
                Arc::new(Nothing),
                None,
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            )
        };
        let mut s = session(&doc(0));
        s.view_layout = true;
        let mut vf = crate::watch::ViewFile::default();
        let r = s.build();
        assert!(r.out.layout.is_some(), "a layout, not bytes");
        let first = crate::watch::viewer_pdf(&s, &r, Some(&mut vf), || None)
            .unwrap()
            .unwrap();
        assert!(first.starts_with(b"%PDF"));
        s.set_text(doc(7));
        let r = s.build();
        let second = crate::watch::viewer_pdf(&s, &r, Some(&mut vf), || None)
            .unwrap()
            .unwrap();
        assert!(
            second.len() > first.len() && second.starts_with(&first),
            "an update section after the last bytes"
        );
        assert!(vf.to_compact().is_some());
        let exact = vf.compact().unwrap().expect("not exact before");
        assert!(vf.compact().unwrap().is_none(), "exact now");
        let mut cold = session(&doc(7));
        let r = cold.build();
        assert_eq!(
            &*exact,
            r.out.pdf.as_slice(),
            "the exact file a cold build writes"
        );
        // (the same build again: the same bytes, shared)
        let r = s.build();
        let again = crate::watch::viewer_pdf(&s, &r, Some(&mut vf), || None)
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&again, &exact));
    }

    /// A font with no map entry: pdfTeX's fatal error at the end of the
    /// job (`pdftex_fail`), given the viewer and the language server as a
    /// diagnostic at the document's last line, its words exactly; the
    /// build failed, no PDF.
    #[test]
    fn a_font_without_a_map_entry_is_a_diagnostic() {
        let text =
            "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1\n\\font\\r=nomap10 \\r Hello.\\end\n";
        let s = Session::new(
            Job {
                engine: crate::tex::engine("pdftex").unwrap(),
                ..job()
            },
            Arc::from(text),
            Arc::new(NoMap),
            None,
            Arc::new(Memory::default()),
            Arc::new(Status::default()),
        );
        let mut d = Document::new(s, "doc.tex");
        let ev = step(&mut d);
        let line = "!pdfTeX error: pdftex (file nomap10): Font nomap10 at 72 not found";
        let diags = ev
            .iter()
            .rev()
            .find(|e| e["event"] == "diagnostics")
            .expect("the diagnostics");
        let errors: Vec<&Value> = diags["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["severity"] == "error")
            .collect();
        assert_eq!(errors.len(), 1, "{diags}");
        assert_eq!(errors[0]["message"], line[1..], "{diags}");
        assert_eq!(errors[0]["line"], 2, "the document's last line: {diags}");
        assert_eq!(errors[0]["help"], json!([phitex_tex::FAIL_END]), "{diags}");
        let built = ev.iter().find(|e| e["event"] == "build").expect("built");
        assert_eq!(built["ok"], false, "{ev:?}");
        assert_eq!(built["errors"], json!([line]), "{ev:?}");
        assert!(
            d.output().is_none_or(|o| o.1.is_empty()),
            "no PDF: {:?}",
            d.output().map(|o| o.1.len())
        );
    }

    /// No files but dvipdfmx's finder, which finds nothing and counts
    /// what it was asked.
    struct Dpx(Arc<std::sync::atomic::AtomicUsize>);

    impl Host for Dpx {
        fn locate(&self, _name: &str) -> Option<PathBuf> {
            None
        }
        fn read(&self, _path: &Path) -> Option<Vec<u8>> {
            None
        }
        fn dpx_finder(&self) -> Option<Arc<crate::dvipdf::DpxFinder>> {
            let n = self.0.clone();
            Some(Arc::new(crate::dvipdf::DpxFinder::new(
                Box::new(move |_name, _format, _prog| {
                    n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    None
                }),
                Box::new(|_path| None),
            )))
        }
    }

    /// A DVI build's viewer PDF made in process through the host's finder
    /// (no kpathsea): two pages of rules, dvipdfmx's files asked of the
    /// finder; a host without one says so.
    #[test]
    fn a_dvi_build_is_shown_as_a_pdf_through_the_hosts_finder() {
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let text = "\\catcode`\\{=1 \\catcode`\\}=2 \\shipout\\hbox{\\vrule width 20pt height 10pt}\\shipout\\hbox{\\vrule width 5pt height 5pt}\\end\n";
        let s = Session::new(
            job(),
            Arc::from(text),
            Arc::new(Dpx(asked.clone())),
            None,
            Arc::new(Memory::default()),
            Arc::new(Status::default()),
        );
        let mut d = Document::new(s, "doc.tex");
        let ev = step(&mut d);
        let built = ev.iter().find(|e| e["event"] == "build").expect("built");
        assert_eq!(built["errors"], json!([]), "{ev:?}");
        assert_eq!(d.output().map(|o| o.0), Some("dvi"));
        let pdf = d.viewer().pdf().expect("the viewer's PDF");
        assert!(pdf.starts_with(b"%PDF-"), "{:?}", &pdf[..pdf.len().min(16)]);
        let pages = d.request(&json!({"id": 1, "op": "pages"}));
        assert_eq!(
            pages["json"]["pages"].as_array().map(Vec::len),
            Some(2),
            "{pages}"
        );
        assert!(
            asked.load(std::sync::atomic::Ordering::Relaxed) > 0,
            "the finder asked"
        );
        // (a host without a finder: no PDF, said)
        let mut d = Document::new(session(text, Arc::new(Memory::default())), "doc.tex");
        let ev = step(&mut d);
        let built = ev.iter().find(|e| e["event"] == "build").expect("built");
        assert!(
            built["errors"].to_string().contains("no dvipdfmx here"),
            "{ev:?}"
        );
    }

    /// XeTeX's fonts from closures and a relative index, as a wasm host
    /// gives them: TeX Live's Latin Modern Roman indexed with its path
    /// relative to `TEXMFDIST` (kpsewhich's, the test machine's), read by
    /// the host from its copy.
    struct XeHost {
        dist: PathBuf,
        index: Option<Vec<u8>>,
        /// The face's relative path read by XeTeX's fonts.
        read_face: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Host for XeHost {
        fn locate(&self, _name: &str) -> Option<PathBuf> {
            None
        }
        fn read(&self, _path: &Path) -> Option<Vec<u8>> {
            None
        }
        fn xetex(&self) -> Option<phitex_tex::XeTeX> {
            let dist = self.dist.clone();
            let seen = self.read_face.clone();
            crate::xefonts::xetex(
                Box::new(move |p| {
                    assert!(!p.starts_with('/'), "a shipped index's path: {p}");
                    seen.store(true, std::sync::atomic::Ordering::Relaxed);
                    std::fs::read(dist.join(p)).ok().map(Arc::from)
                }),
                Box::new(|_, _| None),
                self.index.as_deref(),
            )
            .ok()
        }
        fn dpx_finder(&self) -> Option<Arc<crate::dvipdf::DpxFinder>> {
            let (d1, d2) = (self.dist.clone(), self.dist.clone());
            Some(Arc::new(crate::dvipdf::DpxFinder::new(
                Box::new(move |name, _format, _prog| {
                    let n = String::from_utf8_lossy(name).into_owned();
                    d1.join(&n).is_file().then(|| n.into_bytes())
                }),
                Box::new(move |path| {
                    std::fs::read(d2.join(String::from_utf8_lossy(path).as_ref()))
                        .ok()
                        .map(Arc::from)
                }),
            )))
        }
    }

    /// An `-ini` XeTeX job loading a font by name: through the host's
    /// shipped index (relative paths) and its reads, the XDV names the
    /// face's relative path and xdvipdfmx, through the host's finder, makes
    /// the PDF with the face embedded; without the index the name is not
    /// found.
    #[test]
    fn xetex_finds_a_font_by_name_in_a_shipped_index() {
        let out = std::process::Command::new("kpsewhich")
            .args(["-var-value", "TEXMFDIST"])
            .output()
            .expect("kpsewhich (TeX Live) on the test machine");
        let dist = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        let rel = "fonts/opentype/public/lm/lmroman10-regular.otf";
        let data: Arc<[u8]> = Arc::from(std::fs::read(dist.join(rel)).expect("Latin Modern Roman"));
        let abs = dist.join(rel).to_string_lossy().into_owned();
        let mut e = phitex_otf::index::FaceEntry::read(&abs, data, 0);
        e.fc_names = Some(phitex_otf::xetex::fontmgr::fc_names(&e));
        let index = phitex_tex::FontIndex { entries: vec![e] }.relative_to(&dist.to_string_lossy());
        assert_eq!(&*index.entries[0].path, rel);
        let bytes = index.to_bytes();
        let text = "\\catcode`\\{=1 \\catcode`\\}=2 \\font\\x=\"Latin Modern Roman\" at 10pt \\x \\setbox0\\hbox{Hi}\\shipout\\box0 \\end\n";
        let read_face = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let run = |index: Option<Vec<u8>>| {
            let job = Job {
                engine: crate::tex::engine("xetex").unwrap(),
                ..job()
            };
            let s = Session::new(
                job,
                Arc::from(text),
                Arc::new(XeHost {
                    dist: dist.clone(),
                    index,
                    read_face: read_face.clone(),
                }),
                None,
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            );
            let mut d = Document::new(s, "doc.tex");
            let ev = step(&mut d);
            let built = ev
                .iter()
                .find(|e| e["event"] == "build")
                .cloned()
                .expect("built");
            (built, d.output())
        };
        let (built, out) = run(Some(bytes));
        assert_eq!(built["errors"], json!([]), "{built}");
        assert_eq!(built["ok"], true, "{built}");
        assert_eq!(built["pages"], 1, "{built}");
        let (ext, pdf) = out.expect("the PDF");
        assert_eq!(ext, "pdf");
        assert!(pdf.starts_with(b"%PDF-"), "the PDF");
        assert!(
            read_face.load(std::sync::atomic::Ordering::Relaxed),
            "the face read by its relative path"
        );
        let (built, _) = run(None);
        assert_eq!(built["ok"], false, "{built}");
    }

    /// The project's files as a browser host has them: those given
    /// (`ph_provide`) and no other, each with the number of its giving
    /// as its stamp.
    #[derive(Default)]
    struct Given(Mutex<(HashMap<String, Vec<u8>>, u64, HashMap<String, u64>)>);

    impl Given {
        fn give(&self, name: &str, bytes: &[u8]) {
            let mut g = lock(&self.0);
            g.1 += 1;
            let n = g.1;
            g.0.insert(name.to_owned(), bytes.to_vec());
            g.2.insert(name.to_owned(), n);
        }
    }

    impl Host for Given {
        fn locate(&self, name: &str) -> Option<PathBuf> {
            let g = lock(&self.0);
            let name = name.strip_prefix("./").unwrap_or(name);
            [format!("{name}.tex"), name.to_owned()]
                .into_iter()
                .find(|n| g.0.contains_key(n))
                .map(|n| PathBuf::from(format!("./{n}")))
        }
        fn read(&self, path: &Path) -> Option<Vec<u8>> {
            let p = path.to_string_lossy();
            lock(&self.0)
                .0
                .get(p.strip_prefix("./").unwrap_or(&p))
                .cloned()
        }
        fn stamp(&self, path: &Path) -> Option<Vec<u8>> {
            let p = path.to_string_lossy();
            lock(&self.0)
                .2
                .get(p.strip_prefix("./").unwrap_or(&p))
                .map(|n| n.to_le_bytes().to_vec())
        }
    }

    /// A file the build looked for and did not find is looked for again
    /// once it may exist: one the editor then opens (`set_file` of a path
    /// new to the session, which the host never gave: Overleaf's new
    /// `late.tex`) is read from its buffer at the next build, and one the
    /// host gives later is read at a `rebuild`; each build as a clean
    /// build of the files then gives it (no error kept, its pages there).
    #[test]
    fn a_file_missing_then_made_is_found() {
        let main = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \\output={\\shipout\\box255} \\hbox{}\\penalty-10000 \\input NAME \\end\n";
        let page = "\\hbox{}\\penalty-10000 \n";
        let run = |name: &str, host: Arc<Given>| {
            Document::new(
                Session::new(
                    job(),
                    Arc::from(main.replace("NAME", name).as_str()),
                    host,
                    None,
                    Arc::new(Memory::default()),
                    Arc::new(Status::default()),
                ),
                "doc.tex",
            )
        };
        let build = |d: &mut Document| {
            let ev = step(d);
            ev.iter()
                .find(|e| e["event"] == "build")
                .cloned()
                .unwrap_or_else(|| panic!("no build: {ev:?}"))
        };
        // (the editor's buffer of a file the host never gave)
        let mut d = run("late", Arc::new(Given::default()));
        let cold = build(&mut d);
        assert_eq!(cold["ok"], false, "late.tex is missing: {cold}");
        d.request(&json!({"id": 2, "op": "set_file", "file": "late.tex", "text": page}));
        let b = build(&mut d);
        assert_eq!(b["ok"], true, "late.tex opened in the editor: {b}");
        assert_eq!(b["pages"], 2, "{b}");
        // (a file the host gives after the build missed it, then a rebuild)
        let host = Arc::new(Given::default());
        let mut d = run("pic", host.clone());
        let cold = build(&mut d);
        assert_eq!(cold["ok"], false, "pic.tex is missing: {cold}");
        host.give("pic.tex", page.as_bytes());
        d.request(&json!({"id": 3, "op": "rebuild"}));
        let b = build(&mut d);
        assert_eq!(b["ok"], true, "pic.tex given, then a rebuild: {b}");
        assert_eq!(b["pages"], 2, "{b}");
    }

    /// A project's files as a host gives them, at their paths (`dir`
    /// and the name: as given, `./`, a compile directory), found by
    /// their names and read by their paths, BibTeX's searches answered
    /// from the same copies, as the browser core's and the CLI's
    /// `tool_finder` answer them: the host's file, never the editor's
    /// buffer of it.
    struct Project {
        dir: &'static str,
        files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    }

    impl Project {
        fn new(dir: &'static str, files: &[(&str, &str)]) -> Project {
            Project {
                dir,
                files: Arc::new(Mutex::new(
                    files
                        .iter()
                        .map(|(n, t)| ((*n).to_owned(), t.as_bytes().to_vec()))
                        .collect(),
                )),
            }
        }
    }

    /// `name` as a project's file is kept (no directory).
    fn kept_name<'a>(dir: &str, name: &'a str) -> &'a str {
        let n = name.strip_prefix(dir).unwrap_or(name);
        n.strip_prefix("./").unwrap_or(n)
    }

    impl Host for Project {
        // (by the name as given, the browser core's lookup: a path, the
        // host's own name for the file, is no name it was given)
        fn locate(&self, name: &str) -> Option<PathBuf> {
            lock(&self.files)
                .contains_key(name)
                .then(|| PathBuf::from(format!("{}{name}", self.dir)))
        }
        fn read(&self, path: &Path) -> Option<Vec<u8>> {
            lock(&self.files)
                .get(kept_name(self.dir, &path.to_string_lossy()))
                .cloned()
        }
        fn same_file(&self, a: &str, b: &str) -> bool {
            kept_name(self.dir, a) == kept_name(self.dir, b)
        }
        fn tool_finder(&self) -> Option<phitex_tex::ToolFinder> {
            let (dir, files) = (self.dir, self.files.clone());
            Some(Arc::new(
                move |search: phitex_tex::ToolSearch, name: &str| {
                    let ext = match search {
                        phitex_tex::ToolSearch::BibStyle => ".bst",
                        phitex_tex::ToolSearch::BibData => ".bib",
                        _ => "",
                    };
                    let n = kept_name(dir, name);
                    let n = if n.ends_with(ext) {
                        n.to_owned()
                    } else {
                        format!("{n}{ext}")
                    };
                    let b = lock(&files).get(&n).cloned()?;
                    Some((format!("{dir}{n}"), b))
                },
            ))
        }
    }

    /// The bibliography's text in the DVI: BibTeX's `.bbl` read in a
    /// box, each entry's title a `\special`.
    fn bib_title(dvi: &[u8]) -> Option<String> {
        let at = dvi.windows(2).position(|w| w == b"T:")?;
        let rest = &dvi[at + 2..];
        let end = rest.iter().position(|&c| c == b'!')?;
        Some(String::from_utf8_lossy(&rest[..end]).into_owned())
    }

    /// A `.bib` edited in the editor (the viewer's `edit` and `set_file`,
    /// the browser's upload of a file over its old copy, diffed in) is
    /// BibTeX's input at the next build: the entry's new title in the
    /// pages, each build's output a clean build's of the same files,
    /// whatever path the host keeps the file at. The tools' searches
    /// answered from the host's copy, the BibTeX run kept the old title
    /// until the session was opened again (the frontends' report).
    #[test]
    fn an_edited_bib_is_bibtexs_input() {
        let bst = "ENTRY { title } {} {}\n\
                   FUNCTION {book} { \"\\special{T:\" title * \"!}\" * write$ newline$ }\n\
                   READ\nITERATE {call.type$}\n";
        let bib = |t: &str| format!("@book{{x, title = {{{t}}}}}\n");
        let doc = "\\catcode`\\{=1 \\catcode`\\}=2 \
                   \\immediate\\openout1=\\jobname.aux \
                   \\immediate\\write1{\\string\\citation{x}}\
                   \\immediate\\write1{\\string\\bibstyle{mine}}\
                   \\immediate\\write1{\\string\\bibdata{refs}}\
                   \\immediate\\closeout1 \
                   \\setbox0\\hbox{\\openin2=\\jobname.bbl \\ifeof2 \\special{none}\\else\\closein2 \\input\\jobname.bbl \\fi}\
                   \\shipout\\box0 \\end\n";
        let dvi_of = |d: &Document| d.output().map(|(_, b)| b.to_vec()).expect("the DVI");
        let built = |ev: &[Value]| {
            let b = ev
                .iter()
                .find(|e| e["event"] == "build")
                .cloned()
                .expect("a build");
            assert_eq!(b["ok"], true, "{ev:?}");
            b
        };
        let open_in = |dir: &'static str, title: &str, kept: Option<(Arc<Kept>, Arc<Memory>)>| {
            let host = Project::new(dir, &[("mine.bst", bst), ("refs.bib", &bib(title))]);
            let (store, sink) = kept.unzip();
            Document::new(
                Session::new(
                    Job {
                        fixpoint: true,
                        ..job()
                    },
                    Arc::from(doc),
                    Arc::new(host),
                    store.map(|s| s as Arc<dyn crate::host::Store>),
                    sink.unwrap_or_default(),
                    Arc::new(Status::default()),
                ),
                "doc.tex",
            )
        };
        let clean = |dir: &'static str, title: &str| {
            let mut d = open_in(dir, title, None);
            built(&d.step());
            dvi_of(&d)
        };
        // (each as a first session, and as a session opened again on the
        // records and files the first left, as a browser's reopen)
        for (dir, again) in [
            ("", false),
            ("./", false),
            ("/compile/", false),
            ("./", true),
        ] {
            let kept = again.then(|| (Arc::new(Kept::default()), Arc::new(Memory::default())));
            let open = |dir, title| open_in(dir, title, kept.clone());
            if again {
                let mut d = open(dir, "Tea");
                built(&d.step());
            }
            let mut d = open(dir, "Tea");
            built(&d.step());
            assert_eq!(
                bib_title(&dvi_of(&d)).as_deref(),
                Some("Tea"),
                "{dir} {again}: cold: {}",
                d.session().transcript()
            );
            // (the title replaced, as the browser diffs an upload in)
            let old = bib("Tea");
            let at = old.find("Tea").expect("the title");
            let r = d.request(&json!({"id": 1, "op": "edit", "file": "refs.bib",
                "start": at, "end": at + 3, "text": "Coffee"}));
            assert_eq!(r["json"]["queued"], true, "{r}");
            built(&d.step());
            let dvi = dvi_of(&d);
            assert_eq!(
                bib_title(&dvi).as_deref(),
                Some("Coffee"),
                "{dir} {again}: the edit"
            );
            assert!(
                dvi == clean(dir, "Coffee"),
                "{dir} {again}: the edit's DVI a clean build's"
            );
            // (the whole file given, the editor's `set_file`)
            d.request(&json!({"id": 2, "op": "set_file", "file": "refs.bib", "text": bib("Milk")}));
            built(&d.step());
            let dvi = dvi_of(&d);
            assert_eq!(
                bib_title(&dvi).as_deref(),
                Some("Milk"),
                "{dir} {again}: set_file"
            );
            assert!(
                dvi == clean(dir, "Milk"),
                "{dir} {again}: set_file's DVI a clean build's"
            );
            // (a Clean rebuild, the editor's buffer kept: read by the tool
            // as by TeX, not the host's copy)
            d.request(&json!({"id": 3, "op": "cold"}));
            built(&d.step());
            let dvi = dvi_of(&d);
            assert_eq!(
                bib_title(&dvi).as_deref(),
                Some("Milk"),
                "{dir} {again}: a Clean rebuild"
            );
            assert!(
                dvi == clean(dir, "Milk"),
                "{dir} {again}: the Clean rebuild's DVI a clean build's"
            );
        }
    }

    /// `n` pages of a PDF, each fired by the page builder and a rule of
    /// its own width, after a loop of `k` steps (a build that takes a
    /// while before its pages).
    fn pdf_pages(k: u32, n: usize) -> String {
        let mut t = format!(
            "\\catcode`\\{{=1 \\catcode`\\}}=2 \\pdfoutput=1 \\pdfcompresslevel=0 \\vsize=100pt \\hsize=100pt \\pdfpagewidth=120pt \\pdfpageheight=120pt \\output={{\\shipout\\box255}} \\count1=0 \\def\\l{{\\advance\\count1 by1 \\ifnum\\count1<{k} \\expandafter\\l\\fi}}\\l "
        );
        for i in 0..n {
            t.push_str(&format!(
                "\\hbox{{\\vrule width {}pt height 5pt}}\\penalty-10000 ",
                10 + i
            ));
        }
        t.push_str("\\end\n");
        t
    }

    /// A cold build streams its pages as they ship, through the viewer's
    /// protocol: `page` events before `settled`, each page drawn from its
    /// file of its own while the build runs exactly as the build's file
    /// draws it when it is in (the same bands, text and links), each
    /// streamed identity replaced by the settled one, and the build's
    /// file the one a build that streams nothing writes. At one thread
    /// and two.
    #[test]
    fn a_cold_build_streams_its_pages_before_it_settles() {
        let n = 12;
        let text = pdf_pages(20_000, n);
        for threads in [1, 2] {
            let session = |text: &str| {
                Session::new(
                    Job {
                        engine: crate::tex::engine("pdftex").unwrap(),
                        threads: Some(threads),
                        ..job()
                    },
                    Arc::from(text),
                    Arc::new(Nothing),
                    None,
                    Arc::new(Memory::default()),
                    Arc::new(Status::default()),
                )
            };
            let events: Arc<Mutex<Vec<Value>>> = Arc::default();
            let frames: Arc<Mutex<HashMap<u64, Value>>> = Arc::default();
            let viewer: Arc<std::sync::OnceLock<Arc<Viewer>>> = Arc::default();
            let (ev, fr, vw) = (events.clone(), frames.clone(), viewer.clone());
            let mut d = Document::new_with_emit(session(&text), "doc.tex", move |e| {
                if e["event"] == "page"
                    && let (Some(v), Some(k)) = (vw.get(), e["k"].as_u64())
                {
                    // (drawn while the build runs, as a viewer asks)
                    let r = v.answer(&json!({"id": 1, "op": "frame", "page": k, "scale": 1.0}));
                    let r: Value = serde_json::from_str(&r).unwrap();
                    assert_eq!(r["ok"], true, "page {k} streamed, its frame: {r}");
                    lock(&fr).insert(k, r["json"].clone());
                }
                lock(&ev).push(e);
            });
            let _ = viewer.set(d.viewer().clone());
            step(&mut d);
            let ev = lock(&events).clone();
            let at = |what: &str| ev.iter().position(|e| e["event"] == what);
            let settled = at("settled").expect("settled");
            let pages: Vec<&Value> = ev.iter().filter(|e| e["event"] == "page").collect();
            assert!(
                !pages.is_empty() && at("page").is_some_and(|p| p < settled),
                "threads {threads}: no page streamed before settled: {ev:?}"
            );
            assert!(
                ev[settled..].iter().all(|e| e["event"] != "page"),
                "threads {threads}: a page streamed after settled: {ev:?}"
            );
            // (every page streamed: the first ones always are)
            let mut ks: Vec<u64> = pages.iter().filter_map(|e| e["k"].as_u64()).collect();
            ks.sort_unstable();
            ks.dedup();
            assert_eq!(
                ks,
                (0..u64::try_from(n).unwrap()).collect::<Vec<_>>(),
                "threads {threads}: {ev:?}"
            );
            let settled_hashes = d.request(&json!({"id": 2, "op": "pages"}))["json"]["pages"]
                .as_array()
                .cloned()
                .unwrap();
            assert_eq!(settled_hashes.len(), n);
            for e in &pages {
                let k = usize::try_from(e["k"].as_u64().unwrap()).unwrap();
                assert_ne!(
                    e["hash"], settled_hashes[k],
                    "threads {threads}: a streamed page named as a settled one"
                );
                assert!(e["pages"].as_u64().unwrap() > u64::try_from(k).unwrap());
            }
            // (each streamed page drawn as the build's file draws it)
            let same = |f: &Value| {
                json!([
                    f["pw"], f["ph"], f["w"], f["h"], f["bands"], f["text"], f["links"]
                ])
            };
            for (k, f) in lock(&frames).iter() {
                let r = d.request(&json!({"id": 3, "op": "frame", "page": k, "scale": 1.0}));
                assert_eq!(r["ok"], true, "{r}");
                assert_eq!(
                    same(f),
                    same(&r["json"]),
                    "threads {threads}: page {k} streamed is not the build's"
                );
            }
            // (nothing streamed once the build is in)
            assert_eq!(d.viewer().streamed_hashes(), Vec::<Option<u64>>::new());
            // (the file a build that streams nothing writes)
            let mut quiet = session(&text);
            let r = quiet.build();
            assert_eq!(
                d.output().map(|o| o.1.to_vec()),
                Some(r.out.pdf.to_vec()),
                "threads {threads}: the streaming build's file"
            );
        }
    }

    /// Files by name, as a job reads them.
    struct Files(HashMap<String, Vec<u8>>);

    impl Host for Files {
        fn locate(&self, name: &str) -> Option<PathBuf> {
            self.0.contains_key(name).then(|| PathBuf::from(name))
        }
        fn read(&self, path: &Path) -> Option<Vec<u8>> {
            self.0.get(path.to_str()?).cloned()
        }
    }

    /// A `w` by `h` PNG, RGBA, each pixel's colour and alpha from `px`
    /// (stored, not compressed, deflate blocks).
    fn png(w: u32, h: u32, px: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        fn crc(b: &[u8]) -> u32 {
            let mut c = 0xffff_ffffu32;
            for &x in b {
                c ^= u32::from(x);
                for _ in 0..8 {
                    c = if c & 1 == 1 {
                        0xedb8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                }
            }
            !c
        }
        fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
            out.extend(u32::try_from(data.len()).unwrap().to_be_bytes());
            let mut c = kind.to_vec();
            c.extend(data);
            out.extend(&c);
            out.extend(crc(&c).to_be_bytes());
        }
        let mut raw = Vec::new();
        for y in 0..h {
            raw.push(0);
            for x in 0..w {
                raw.extend(px(x, y));
            }
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &x in &raw {
            a = (a + u32::from(x)) % 65521;
            b = (b + a) % 65521;
        }
        let mut z = vec![0x78, 0x01];
        let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
        for (i, blk) in blocks.iter().enumerate() {
            z.push(u8::from(i + 1 == blocks.len()));
            let n = u16::try_from(blk.len()).unwrap();
            z.extend(n.to_le_bytes());
            z.extend((!n).to_le_bytes());
            z.extend(*blk);
        }
        z.extend(((b << 16) | a).to_be_bytes());
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = w.to_be_bytes().to_vec();
        ihdr.extend(h.to_be_bytes());
        ihdr.extend([8, 6, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &z);
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// Page `k` of `pdf` as its pixels at `scale`: its size and RGBA,
    /// the frame's bands put in place.
    fn pixels(pdf: &[u8], k: usize, scale: f32) -> (u32, u32, Vec<u8>) {
        let pdf: Arc<[u8]> = Arc::from(pdf);
        let mut r = phitex_render::Renderer::new();
        let f = r.frame(&pdf, k, scale).expect("the page drawn");
        let (w, h) = (f.pw, f.ph);
        let mut out = vec![0u8; (w * h * 4) as usize];
        for b in &f.bands {
            let s = r.strip(b.key).expect("its strip");
            for y in 0..s.h {
                let py = b.y + i32::try_from(y).unwrap();
                if py < 0 || py >= i32::try_from(h).unwrap() {
                    continue;
                }
                for x in 0..s.w {
                    let px = b.x + i32::try_from(x).unwrap();
                    if px < 0 || px >= i32::try_from(w).unwrap() {
                        continue;
                    }
                    let from = ((y * s.w + x) * 4) as usize;
                    let to = ((u32::try_from(py).unwrap() * w + u32::try_from(px).unwrap()) * 4)
                        as usize;
                    if s.rgba[from + 3] != 0 {
                        out[to..to + 4].copy_from_slice(&s.rgba[from..from + 4]);
                    }
                }
            }
        }
        (w, h, out)
    }

    /// What a streaming build of `text` told: each page's last file
    /// streamed and whether it was exact (by page from 0), the events,
    /// and the document once settled.
    #[allow(clippy::type_complexity)]
    fn streamed_build(
        text: &str,
        host: Arc<dyn Host>,
        threads: usize,
    ) -> (Document, Vec<Value>, HashMap<usize, (Vec<u8>, bool)>) {
        streamed_build_with("pdftex", text, host, threads)
    }

    /// [`streamed_build`] with the engine `engine`.
    #[allow(clippy::type_complexity)]
    fn streamed_build_with(
        engine: &str,
        text: &str,
        host: Arc<dyn Host>,
        threads: usize,
    ) -> (Document, Vec<Value>, HashMap<usize, (Vec<u8>, bool)>) {
        let (mut d, events, files) = streaming(engine, text, host, threads);
        step(&mut d);
        let ev = lock(&events).clone();
        let files = lock(&files).clone();
        (d, ev, files)
    }

    /// The pages a build streamed, by page (from 0): the last file of each
    /// and whether it was exact.
    type Streamed = Arc<Mutex<HashMap<usize, (Vec<u8>, bool)>>>;

    /// A document of `text` by `engine` at `threads` threads, nothing
    /// built yet, whose builds stream their pages: the events as they are
    /// told (each page told drawn at once, as a viewer asks), and the pages
    /// streamed.
    fn streaming(
        engine: &str,
        text: &str,
        host: Arc<dyn Host>,
        threads: usize,
    ) -> (Document, Arc<Mutex<Vec<Value>>>, Streamed) {
        let session = Session::new(
            Job {
                engine: crate::tex::engine(engine).unwrap(),
                threads: Some(threads),
                ..job()
            },
            Arc::from(text),
            host,
            None,
            Arc::new(Memory::default()),
            Arc::new(Status::default()),
        );
        let files: Streamed = Arc::default();
        let fs = files.clone();
        session.status().meter().on_streamed(Box::new(move |p, _| {
            let k = usize::try_from(p.page - 1).unwrap();
            let mut fs = lock(&fs);
            if p.pdf.is_empty() {
                if let Some(e) = fs.get_mut(&k) {
                    e.1 |= p.exact;
                }
            } else {
                fs.insert(k, (p.pdf.clone(), p.exact));
            }
        }));
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let viewer: Arc<std::sync::OnceLock<Arc<Viewer>>> = Arc::default();
        let (ev, vw) = (events.clone(), viewer.clone());
        let d = Document::new_with_emit(session, "doc.tex", move |e| {
            if e["event"] == "page"
                && let (Some(v), Some(k)) = (vw.get(), e["k"].as_u64())
            {
                // (drawn while the build runs, as a viewer asks: never
                // refused, whatever the page lacks)
                let r = v.answer(&json!({"id": 1, "op": "frame", "page": k, "scale": 1.0}));
                let r: Value = serde_json::from_str(&r).unwrap();
                assert_eq!(r["ok"], true, "page {k} streamed, its frame: {r}");
            }
            lock(&ev).push(e);
        });
        let _ = viewer.set(d.viewer().clone());
        (d, events, files)
    }

    /// The page events' `exact`, by page (the last told).
    fn exact_told(ev: &[Value]) -> HashMap<u64, bool> {
        ev.iter()
            .filter(|e| e["event"] == "page")
            .map(|e| (e["k"].as_u64().unwrap(), e["exact"].as_bool().unwrap()))
            .collect()
    }

    const PDF_HEAD: &str = "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1 \\pdfcompresslevel=0 \\vsize=100pt \\hsize=100pt \\pdfpagewidth=120pt \\pdfpageheight=120pt \\output={\\shipout\\box255} \\def\\space{ } \\count1=0 \\def\\l{\\advance\\count1 by1 \\ifnum\\count1<20000 \\expandafter\\l\\fi}\\l ";

    /// Pages with images (a PNG with an alpha channel, its soft mask; a
    /// PDF page included), a form showing an image, an object a page's
    /// resources name, written before the pages: each streamed exact, and
    /// its file drawn pixel for pixel as the build's file draws the page.
    /// The build's file the one a build that streams nothing writes. At
    /// one thread and two.
    #[test]
    fn image_and_form_pages_stream_exact() {
        // (the PDF page included: a red square and a black rule)
        let inc = {
            let t = "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1 \\pdfcompresslevel=0 \\pdfpagewidth=40pt \\pdfpageheight=40pt \\hsize=40pt \\vsize=40pt \\output={\\shipout\\box255} \\hbox{\\pdfliteral{1 0 0 rg}\\vrule width 30pt height 30pt}\\end\n";
            let mut q = Session::new(
                Job {
                    engine: crate::tex::engine("pdftex").unwrap(),
                    ..job()
                },
                Arc::from(t),
                Arc::new(Nothing),
                None,
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            );
            q.build().out.pdf.to_vec()
        };
        assert!(inc.starts_with(b"%PDF"), "the included page built");
        let a = png(8, 8, |x, y| {
            [
                u8::try_from(x * 30).unwrap(),
                0,
                u8::try_from(y * 30).unwrap(),
                u8::try_from(40 + x * 25).unwrap(),
            ]
        });
        let host: Arc<dyn Host> = Arc::new(Files(HashMap::from([
            ("a.png".to_owned(), a),
            ("b.pdf".to_owned(), inc),
        ])));
        let mut t = PDF_HEAD.to_owned();
        t.push_str("\\pdfximage width 40pt {a.png}\\edef\\i{\\the\\pdflastximage} \\pdfximage width 30pt {b.pdf}\\edef\\j{\\the\\pdflastximage} \\setbox0\\hbox{\\pdfrefximage\\j\\vrule width 3pt height 30pt}\\pdfxform 0 \\edef\\f{\\the\\pdflastxform} \\immediate\\pdfobj{<< /G1 << /ca 0.5 /CA 0.5 >> >>}\\edef\\g{\\the\\pdflastobj} \\edef\\r{/ExtGState \\g\\space 0 R}\\pdfpageresources\\expandafter{\\r} ");
        for p in [
            "\\pdfrefximage\\i",
            "\\vrule width 10pt height 5pt",
            "\\pdfrefximage\\j",
            "\\pdfrefxform\\f",
            "\\pdfliteral{/G1 gs 0 0 1 rg}\\vrule width 30pt height 30pt",
            "\\pdfrefximage\\i\\pdfrefxform\\f",
        ] {
            t.push_str(&format!("\\hbox{{{p}}}\\penalty-10000 "));
        }
        t.push_str("\\end\n");
        for threads in [1, 2] {
            let (d, ev, files) = streamed_build(&t, host.clone(), threads);
            let told = exact_told(&ev);
            assert_eq!(
                told.len(),
                6,
                "threads {threads}: every page streamed: {ev:?}"
            );
            assert!(
                told.values().all(|&e| e),
                "threads {threads}: every page exact: {told:?}"
            );
            let out = d.output().map(|o| o.1.to_vec()).expect("the build's file");
            for (k, (pdf, exact)) in &files {
                assert!(exact, "threads {threads}: page {k}");
                assert_eq!(
                    pixels(pdf, 0, 2.0),
                    pixels(&out, *k, 2.0),
                    "threads {threads}: page {k} streamed is not drawn as the build's"
                );
            }
            let mut quiet = Session::new(
                Job {
                    engine: crate::tex::engine("pdftex").unwrap(),
                    threads: Some(threads),
                    ..job()
                },
                Arc::from(t.as_str()),
                host.clone(),
                None,
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            );
            assert_eq!(
                Some(out),
                Some(quiet.build().out.pdf.to_vec()),
                "threads {threads}: the streaming build's file"
            );
        }
    }

    /// Pages drawing with what is not made when they ship (pgf's way:
    /// `\\pdfpageresources` naming reserved objects filled by `\\pdfobj
    /// useobjnum` at the end): a graphics state, a shading, a pattern, a
    /// colour space, an external object. Each page streams all the same,
    /// not exact, and is drawn without what it lacks; a page that draws
    /// with none of them (its resources name them all the same) is exact,
    /// drawn as the build's file draws it.
    #[test]
    fn pages_drawing_with_later_objects_stream_inexact() {
        let mut t = PDF_HEAD.to_owned();
        let names = ["gs", "sh", "pat", "cs", "xo"];
        for n in names {
            t.push_str(&format!(
                "\\pdfobj reserveobjnum \\edef\\{n}{{\\the\\pdflastobj}} "
            ));
        }
        // (its text as pgf gives it: the numbers in it, not the macros)
        t.push_str("\\edef\\r{/ExtGState \\gs\\space 0 R /Shading \\sh\\space 0 R /Pattern \\pat\\space 0 R /ColorSpace \\cs\\space 0 R /XObject \\xo\\space 0 R}\\pdfpageresources\\expandafter{\\r} ");
        for p in [
            "\\vrule width 10pt height 5pt",
            "\\pdfliteral{/G1 gs}\\vrule width 30pt height 30pt",
            "\\pdfliteral{q 0 0 30 30 re W n /S1 sh Q}\\vrule width 1pt height 1pt",
            "\\pdfliteral{/Pattern cs /P1 scn 0 0 30 30 re f}\\vrule width 1pt height 1pt",
            "\\pdfliteral{/C1 cs 0.5 scn 0 0 30 30 re f}\\vrule width 1pt height 1pt",
            "\\pdfliteral{q 30 0 0 30 0 0 cm /X1 Do Q}\\vrule width 1pt height 1pt",
        ] {
            t.push_str(&format!("\\hbox{{{p}}}\\penalty-10000 "));
        }
        // (never filled here: in a document, filled at its end, after the
        // pages; a small one's end may come before a page's file is made)
        t.push_str("\\end\n");
        let (d, ev, files) = streamed_build(&t, Arc::new(Nothing), 1);
        let told = exact_told(&ev);
        // (the first draws with none of what its resources name: exact)
        assert_eq!(told.get(&0), Some(&true), "page 0: {ev:?}");
        for k in 1..6u64 {
            assert_eq!(told.get(&k), Some(&false), "page {k}: {ev:?}");
        }
        let out = d.output().map(|o| o.1.to_vec()).expect("the build's file");
        // (drawn without them: the page drawing with none is the build's)
        for (k, (pdf, _)) in &files {
            let (w, h, px) = pixels(pdf, 0, 1.0);
            assert!(w > 0 && h > 0 && !px.is_empty(), "page {k}");
        }
        assert_eq!(pixels(&files[&0].0, 0, 1.0), pixels(&out, 0, 1.0));
        // (the status answer lists them, until the build is in)
        let r = d.request(&json!({"id": 2, "op": "pages"}));
        assert_eq!(r["json"]["inexact"], json!([]), "{r}");
    }

    /// Objects reserved and then given their bodies with `\\immediate`
    /// (pgf's resources, which beamer decks draw with; at the document's
    /// end in one run, known to the next run's pages), written into
    /// object streams: each page drawing with them is exact, drawn as the
    /// build's file draws it. (Its file runs each command at the number
    /// TeX gave its object: a body written at once there opened an object
    /// stream between the reserved numbers, the next reserved object one
    /// past its number, the page not exact.)
    #[test]
    fn reserved_objects_filled_at_once_stream_exact() {
        let mut t = PDF_HEAD.replace(
            "\\pdfcompresslevel=0",
            "\\pdfcompresslevel=9 \\pdfobjcompresslevel=2 \\pdfminorversion=5",
        );
        for n in ["gs", "pat", "cs"] {
            t.push_str(&format!(
                "\\pdfobj reserveobjnum \\edef\\{n}{{\\the\\pdflastobj}} "
            ));
        }
        t.push_str("\\immediate\\pdfobj useobjnum\\gs{<</G1 <</ca 0.5 /CA 0.5>>>>} ");
        t.push_str("\\immediate\\pdfobj useobjnum\\pat{<<>>} ");
        t.push_str("\\immediate\\pdfobj useobjnum\\cs{<</C1 /DeviceRGB>>} ");
        t.push_str("\\edef\\r{/ExtGState \\gs\\space 0 R /Pattern \\pat\\space 0 R /ColorSpace \\cs\\space 0 R}\\pdfpageresources\\expandafter{\\r} ");
        for p in [
            "\\pdfliteral{/G1 gs 1 0 0 rg 0 0 30 30 re f}\\vrule width 1pt height 1pt",
            "\\pdfliteral{/C1 cs 0 0 1 scn 0 0 30 30 re f}\\vrule width 1pt height 1pt",
            "\\pdfliteral{/G1 gs /C1 cs 0 1 0 scn 0 0 40 20 re f}\\vrule width 1pt height 1pt",
        ] {
            t.push_str(&format!("\\hbox{{{p}}}\\penalty-10000 "));
        }
        t.push_str("\\end\n");
        for threads in [1, 2] {
            let (d, ev, files) = streamed_build(&t, Arc::new(Nothing), threads);
            let told = exact_told(&ev);
            for k in 0..3u64 {
                assert_eq!(told.get(&k), Some(&true), "j{threads} page {k}: {ev:?}");
            }
            let out = d.output().map(|o| o.1.to_vec()).expect("the build's file");
            for (k, (pdf, _)) in &files {
                assert_eq!(
                    pixels(pdf, 0, 1.0),
                    pixels(&out, *k, 1.0),
                    "j{threads} page {k}"
                );
            }
        }
    }

    /// A colour pushed on one page and popped on a later one colours the
    /// pages between: their files begin from the colours the pages before
    /// them leave (a page streamed before those are known made again once
    /// they are), and are exact, drawn as the build's file draws them.
    #[test]
    fn a_colour_carried_across_pages_streams_exact() {
        let mut t = PDF_HEAD.to_owned();
        for i in 0..5 {
            let c = match i {
                1 => "\\pdfcolorstack0 push{1 0 0 rg}",
                3 => "\\pdfcolorstack0 pop",
                _ => "",
            };
            t.push_str(&format!(
                "\\hbox{{{c}\\vrule width {}pt height 30pt}}\\penalty-10000 ",
                10 + i
            ));
        }
        t.push_str("\\end\n");
        for threads in [1, 2] {
            let (d, ev, files) = streamed_build(&t, Arc::new(Nothing), threads);
            let told = exact_told(&ev);
            // (a page streamed before the pages before it were known made
            // again from the colours they carry in: every page exact)
            for k in 0..5 {
                assert_eq!(
                    told.get(&k),
                    Some(&true),
                    "threads {threads}: page {k}: {ev:?}"
                );
            }
            let out = d.output().map(|o| o.1.to_vec()).unwrap();
            for (k, (pdf, exact)) in &files {
                if *exact {
                    assert_eq!(
                        pixels(pdf, 0, 1.0),
                        pixels(&out, *k, 1.0),
                        "threads {threads}: page {k}"
                    );
                }
            }
        }
    }

    /// Page `k` (from 0) of `pdf`: its content stream, decoded.
    fn content(pdf: &[u8], k: usize) -> Vec<u8> {
        let data: Arc<[u8]> = Arc::from(pdf);
        let doc = phitex_codecs::pdfread::Doc::open(&data).expect("a PDF");
        let page = doc.page(k + 1).expect("the page");
        phitex_codecs::pdftext::page_content(&doc, &page)
    }

    /// The pages' identities the viewer has once the build is in.
    fn settled_pages(d: &Document) -> Vec<Value> {
        d.request(&json!({"id": 9, "op": "pages"}))["json"]["pages"]
            .as_array()
            .cloned()
            .unwrap()
    }

    /// The pages (from 0) told in `ev` before the build was in and not
    /// withdrawn since (`withdrawn`: a page a refuted run streamed), and
    /// whether none was told or withdrawn after.
    fn told_before_settled(ev: &[Value]) -> (std::collections::BTreeSet<u64>, bool) {
        let settled = ev
            .iter()
            .position(|e| e["event"] == "settled")
            .expect("settled");
        let mut ks = std::collections::BTreeSet::new();
        for e in &ev[..settled] {
            if let Some(k) = e["k"].as_u64() {
                if e["event"] == "page" {
                    ks.insert(k);
                } else if e["event"] == "withdrawn" {
                    ks.remove(&k);
                }
            }
        }
        (
            ks,
            ev[settled..]
                .iter()
                .all(|e| e["event"] != "page" && e["event"] != "withdrawn"),
        )
    }

    /// A document of rules, page `i` a rule `widths[i]` wide, with a
    /// colour pushed on page 2 and popped on page 5 (those between begin
    /// coloured), a literal drawing with an object its resources name on
    /// page 7, and an image on page 9; with `loop_steps` steps of a loop
    /// before the pages (a build that takes a while before them).
    fn streamed_doc(widths: &[usize], loop_steps: u32) -> String {
        let mut t = format!(
            "\\catcode`\\{{=1 \\catcode`\\}}=2 \\pdfoutput=1 \\pdfcompresslevel=9 \\vsize=100pt \\hsize=100pt \\pdfpagewidth=120pt \\pdfpageheight=120pt \\output={{\\shipout\\box255}} \\def\\space{{ }} \\count1=0 \\def\\l{{\\advance\\count1 by1 \\ifnum\\count1<{loop_steps} \\expandafter\\l\\fi}}\\l "
        );
        t.push_str("\\pdfximage width 20pt {a.png}\\edef\\i{\\the\\pdflastximage} \\immediate\\pdfobj{<< /G1 << /ca 0.5 /CA 0.5 >> >>}\\edef\\g{\\the\\pdflastobj} \\edef\\r{/ExtGState \\g\\space 0 R}\\pdfpageresources\\expandafter{\\r} ");
        for (i, w) in widths.iter().enumerate() {
            let c = match i {
                2 => "\\pdfcolorstack0 push{1 0 0 rg}",
                5 => "\\pdfcolorstack0 pop",
                7 => "\\pdfliteral{/G1 gs 0 0 1 rg}",
                9 => "\\pdfrefximage\\i",
                _ => "",
            };
            t.push_str(&format!(
                "\\hbox{{{c}\\vrule width {w}pt height 30pt}}\\penalty-10000 "
            ));
        }
        t.push_str("\\end\n");
        t
    }

    /// The host of [`streamed_doc`]: its image.
    fn streamed_host() -> Arc<dyn Host> {
        let a = png(8, 8, |x, y| {
            [
                u8::try_from(x * 30).unwrap(),
                0,
                u8::try_from(y * 30).unwrap(),
                u8::try_from(40 + x * 25).unwrap(),
            ]
        });
        Arc::new(Files(HashMap::from([("a.png".to_owned(), a)])))
    }

    /// An edit streams the pages it changes, each before its build is in,
    /// and only those: a rule made wider (its page), a page put in (it
    /// and every page after it, each now another's), a page taken out
    /// (every page after it), the colour carried across pages changed
    /// (the pages it colours); an edit that changes no page streams none.
    /// The pages it changed are those whose identities differ once the
    /// build is in. At one thread and two.
    #[test]
    fn an_edit_streams_exactly_the_pages_it_changed() {
        let base: Vec<usize> = (0..20).map(|i| 10 + i).collect();
        let mut wider = base.clone();
        wider[13] = 44;
        let mut more = wider.clone();
        more.insert(15, 50);
        let mut fewer = more.clone();
        fewer.remove(17);
        let green = streamed_doc(&fewer, 2000).replace("push{1 0 0 rg}", "push{0 1 0 rg}");
        let edits = [
            streamed_doc(&wider, 2000),
            streamed_doc(&more, 2000),
            streamed_doc(&fewer, 2000),
            green.clone(),
            green.replacen("\\penalty-10000 ", "\\penalty-10000 % a note\n", 1),
        ];
        for threads in [1, 2] {
            let (mut d, events, _) = streaming(
                "pdftex",
                &streamed_doc(&base, 2000),
                streamed_host(),
                threads,
            );
            step(&mut d);
            for (n, text) in edits.iter().enumerate() {
                let before = settled_pages(&d);
                lock(&events).clear();
                d.push(Ask::SetFile {
                    file: "doc.tex".into(),
                    text: text.clone(),
                });
                step(&mut d);
                let ev = lock(&events).clone();
                let after = settled_pages(&d);
                let changed: std::collections::BTreeSet<u64> = (0..after.len())
                    .filter(|&k| before.get(k) != Some(&after[k]))
                    .map(|k| u64::try_from(k).unwrap())
                    .collect();
                let (told, none_after) = told_before_settled(&ev);
                assert!(
                    none_after,
                    "j{threads} edit {n}: a page told after settled: {ev:?}"
                );
                assert_eq!(
                    told, changed,
                    "j{threads} edit {n}: the pages streamed are the pages it changed"
                );
                if n < 4 {
                    assert!(!changed.is_empty(), "j{threads} edit {n} changed a page");
                } else {
                    assert!(changed.is_empty(), "j{threads} edit {n} changed none");
                }
            }
        }
    }

    /// A clean build of many pages, each quickly made, streams every one
    /// of them, each told before the build is in, the first page's file
    /// as much as the last's (no share of the build's time, no count of
    /// pages streamed whatever they cost). At one thread and two.
    #[test]
    fn a_clean_build_streams_every_page() {
        let n = 120;
        let widths: Vec<usize> = (0..n).map(|i| 10 + i % 80).collect();
        for threads in [1, 2] {
            let (mut d, events, files) = streaming(
                "pdftex",
                &streamed_doc(&widths, 0),
                streamed_host(),
                threads,
            );
            step(&mut d);
            let ev = lock(&events).clone();
            let (told, none_after) = told_before_settled(&ev);
            assert!(none_after, "j{threads}: a page told after settled");
            assert_eq!(
                told,
                (0..u64::try_from(n).unwrap()).collect(),
                "j{threads}: every page streamed"
            );
            assert_eq!(lock(&files).len(), n, "j{threads}: each page's file");
            assert_eq!(settled_pages(&d).len(), n);
        }
    }

    /// Each page streamed and told exact is the page the build's file
    /// has: its content stream the same bytes, drawn the same pixels; a
    /// clean build's pages and every edit's (a colour carried in, an
    /// image, a graphics state its resources name, pages moved). Every
    /// page of the clean build is streamed exact, and every page an edit
    /// changed. At one thread and two.
    #[test]
    fn every_exact_page_streamed_is_the_builds_page() {
        let base: Vec<usize> = (0..16).map(|i| 10 + i).collect();
        let mut wider = base.clone();
        wider[3] = 60;
        let mut more = wider.clone();
        more.insert(1, 33);
        let edits = [
            streamed_doc(&wider, 0),
            streamed_doc(&more, 0),
            streamed_doc(&more, 0).replace("push{1 0 0 rg}", "push{0 0.5 0 rg}"),
        ];
        for threads in [1, 2] {
            let (mut d, events, files) =
                streaming("pdftex", &streamed_doc(&base, 0), streamed_host(), threads);
            let check = |d: &Document, files: &Streamed, what: &str| {
                let out = d.output().map(|o| o.1.to_vec()).expect("the build's file");
                let files = lock(files).clone();
                for (k, (pdf, exact)) in &files {
                    assert!(exact, "j{threads} {what}: page {k} streamed exact");
                    assert_eq!(
                        String::from_utf8_lossy(&content(pdf, 0)),
                        String::from_utf8_lossy(&content(&out, *k)),
                        "j{threads} {what}: page {k}'s content"
                    );
                    assert_eq!(
                        pixels(pdf, 0, 2.0),
                        pixels(&out, *k, 2.0),
                        "j{threads} {what}: page {k} drawn"
                    );
                }
                files.len()
            };
            step(&mut d);
            assert_eq!(
                check(&d, &files, "clean"),
                base.len(),
                "j{threads}: every page"
            );
            for (n, text) in edits.iter().enumerate() {
                let before = settled_pages(&d);
                lock(&files).clear();
                lock(&events).clear();
                d.push(Ask::SetFile {
                    file: "doc.tex".into(),
                    text: text.clone(),
                });
                step(&mut d);
                let after = settled_pages(&d);
                let changed = (0..after.len())
                    .filter(|&k| before.get(k) != Some(&after[k]))
                    .count();
                assert!(changed > 0, "j{threads} edit {n}");
                assert_eq!(
                    check(&d, &files, &format!("edit {n}")),
                    changed,
                    "j{threads} edit {n}: every page it changed"
                );
            }
        }
    }

    /// A page drawing with one entry of a resource dictionary of its own
    /// (pgf's graphics states, every soft mask of the document in one
    /// object) takes the objects that entry names, not the others': each
    /// page's file holds the one form its content shows of the two the
    /// dictionary names, exact, drawn as the build's file draws it. At one
    /// thread and two.
    #[test]
    fn a_page_takes_the_entries_it_draws_with() {
        let mut t = PDF_HEAD.to_owned();
        t.push_str("\\setbox0\\hbox{\\vrule width 20pt height 10pt}\\immediate\\pdfxform 0 \\edef\\fa{\\the\\pdflastxform} \\setbox0\\hbox{\\vrule width 7pt height 25pt}\\immediate\\pdfxform 0 \\edef\\fb{\\the\\pdflastxform} \\immediate\\pdfobj{<< /Fa \\fa\\space 0 R /Fb \\fb\\space 0 R >>}\\edef\\x{\\the\\pdflastobj} \\edef\\r{/XObject \\x\\space 0 R}\\pdfpageresources\\expandafter{\\r} ");
        for p in ["/Fa", "/Fb"] {
            t.push_str(&format!(
                "\\hbox{{\\pdfliteral{{q 1 0 0 1 0 0 cm {p} Do Q}}\\vrule width 1pt height 30pt}}\\penalty-10000 "
            ));
        }
        t.push_str("\\end\n");
        for threads in [1, 2] {
            let (d, ev, files) = streamed_build(&t, Arc::new(Nothing), threads);
            let told = exact_told(&ev);
            assert_eq!(
                told.len(),
                2,
                "threads {threads}: every page streamed: {ev:?}"
            );
            let out = d.output().map(|o| o.1.to_vec()).expect("the build's file");
            for (k, (pdf, exact)) in &files {
                assert!(exact, "threads {threads}: page {k} exact");
                let forms = String::from_utf8_lossy(pdf)
                    .matches("/Subtype /Form")
                    .count();
                assert_eq!(
                    forms, 1,
                    "threads {threads}: page {k}'s file holds its one form"
                );
                assert_eq!(
                    pixels(pdf, 0, 2.0),
                    pixels(&out, *k, 2.0),
                    "threads {threads}: page {k} drawn as the build's"
                );
            }
        }
    }

    /// The glyphs a streamed page's file embeds of a Type 1 font
    /// (its descriptor's `/CharSet`).
    fn charset(pdf: &[u8]) -> std::collections::BTreeSet<String> {
        let s = String::from_utf8_lossy(pdf);
        let at = s.find("/CharSet (").expect("a subset's /CharSet") + 10;
        let end = at + s[at..].find(')').unwrap();
        s[at..end]
            .split('/')
            .filter(|g| !g.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// The files of the pages streamed embed each Type 1 font with every
    /// glyph the pages streamed before them used of it, the font's
    /// program made once for those (not each page's own subset made and
    /// compressed again): a page's file holds the glyphs of the pages
    /// before it, and an edit's page those of every page streamed; each
    /// drawn exactly as the build's file draws the page. At one thread.
    #[test]
    fn streamed_pages_embed_the_glyphs_seen_so_far() {
        let doc = |last: &str| {
            format!(
                "\\catcode`\\{{=1 \\catcode`\\}}=2 \\pdfoutput=1 \\pdfcompresslevel=9 \\vsize=100pt \\hsize=100pt \\pdfpagewidth=120pt \\pdfpageheight=120pt \\output={{\\shipout\\box255}} \\pdfmapline{{cmr10 CMR10 <cmr10.pfb}}\\font\\r=cmr10 \\r \\hbox{{abc}}\\penalty-10000 \\hbox{{xyz}}\\penalty-10000 \\hbox{{{last}}}\\penalty-10000 \\end\n"
            )
        };
        let host: Arc<dyn Host> = Arc::new(Files(HashMap::from([
            (
                "cmr10.tfm".to_owned(),
                include_bytes!("../../../fonts/tfm/tests/fixtures/cmr10.tfm").to_vec(),
            ),
            (
                "cmr10.pfb".to_owned(),
                include_bytes!("../../../output/pdf/tests/fixtures/cmr10.pfb").to_vec(),
            ),
        ])));
        let (mut d, _, files) = streaming("pdftex", &doc("abq"), host, 1);
        let glyphs = |s: &str| -> std::collections::BTreeSet<String> {
            s.chars().map(|c| c.to_string()).collect()
        };
        let check = |d: &Document, files: &Streamed, what: &str| {
            let out = d.output().map(|o| o.1.to_vec()).expect("the build's file");
            let files = lock(files).clone();
            for (k, (pdf, exact)) in &files {
                assert!(exact, "{what}: page {k} streamed exact");
                assert_eq!(
                    pixels(pdf, 0, 4.0),
                    pixels(&out, *k, 4.0),
                    "{what}: page {k} drawn"
                );
            }
            files
        };
        step(&mut d);
        let files_now = check(&d, &files, "clean");
        assert_eq!(files_now.len(), 3, "every page");
        let seen = [glyphs("abc"), glyphs("abcxyz"), glyphs("abcxyzq")];
        for (k, want) in seen.iter().enumerate() {
            let has = charset(&files_now[&k].0);
            assert!(
                want.is_subset(&has),
                "page {k}'s file embeds the glyphs of the pages before it: {has:?}"
            );
        }
        lock(&files).clear();
        d.push(Ask::SetFile {
            file: "doc.tex".into(),
            text: doc("abw"),
        });
        step(&mut d);
        let files_now = check(&d, &files, "edit");
        assert_eq!(
            files_now.keys().copied().collect::<Vec<_>>(),
            vec![2],
            "the page it changed"
        );
        let has = charset(&files_now[&2].0);
        assert!(
            glyphs("abcxyzqw").is_subset(&has),
            "an edit's page embeds every glyph streamed: {has:?}"
        );
    }

    /// The `origins` op's codes of one array (`file`, `start`, ...):
    /// base64 of little-endian words.
    fn words_of(v: &Value, key: &str) -> Vec<u32> {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let s = v[key].as_str().unwrap_or("");
        let mut bits = 0u32;
        let mut n = 0;
        let mut bytes = Vec::new();
        for c in s.bytes().filter(|&c| c != b'=') {
            let d = u32::try_from(A.iter().position(|&a| a == c).unwrap()).unwrap();
            bits = bits << 6 | d;
            n += 6;
            if n >= 8 {
                n -= 8;
                bytes.push(u8::try_from(bits >> n & 0xff).unwrap());
            }
        }
        bytes
            .chunks(4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect()
    }

    /// The pages a clean build streams answer the viewer's sync while it
    /// runs: each page's glyph origins (`origins`) as it is told, and the
    /// pages a paragraph of the source was placed on (`page_of`), with no
    /// wait for the build's end (they waited for it: a long first build's
    /// pages, shown, had no double-click to the source, no cursor marks).
    /// Each page's origins as the build's own answer them once it is in;
    /// a place on a page not streamed yet "pending", not "nowhere". At one
    /// thread and four.
    #[test]
    fn streamed_pages_answer_their_origins_while_the_build_runs() {
        let mut doc = "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1 \\vsize=100pt \\hsize=200pt \\pdfpagewidth=220pt \\pdfpageheight=120pt \\baselineskip=12pt \\tolerance=10000 \\parfillskip=0pt plus 1fil \\output={\\shipout\\box255} \\pdfmapline{cmr10 CMR10 <cmr10.pfb}\\font\\r=cmr10 \\r\n\n".to_owned();
        let names = [
            "apple", "birch", "cedar", "daisy", "ember", "fjord", "grove", "heron", "iris",
            "juniper", "kelp", "lotus", "maple", "nectar", "orchid", "pine", "quill", "reed",
        ];
        for (i, n) in names.iter().enumerate() {
            for j in 0..12 {
                doc.push_str(&format!(
                    "{n} wanders {} by the {n}stone ",
                    names[(i + j) % names.len()]
                ));
            }
            doc.push_str("\n\n");
        }
        let last_at = doc.len() - 40;
        doc.push_str("\\end\n");
        let host: Arc<dyn Host> = Arc::new(Files(HashMap::from([
            (
                "cmr10.tfm".to_owned(),
                include_bytes!("../../../fonts/tfm/tests/fixtures/cmr10.tfm").to_vec(),
            ),
            (
                "cmr10.pfb".to_owned(),
                include_bytes!("../../../output/pdf/tests/fixtures/cmr10.pfb").to_vec(),
            ),
        ])));
        for threads in [1, 4] {
            let session = Session::new(
                Job {
                    engine: crate::tex::engine("pdftex").unwrap(),
                    threads: Some(threads),
                    origins: true,
                    ..job()
                },
                Arc::from(doc.as_str()),
                host.clone(),
                None,
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            );
            // (each page's answers as it is told, while the build runs)
            let told: Arc<Mutex<HashMap<u64, (Value, Value)>>> = Arc::default();
            let viewer: Arc<std::sync::OnceLock<Arc<Viewer>>> = Arc::default();
            let (t, vw) = (told.clone(), viewer.clone());
            let building = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let b = building.clone();
            let mut d = Document::new_with_emit(session, "doc.tex", move |e| {
                if e["event"] == "building" {
                    b.store(e["on"] == true, std::sync::atomic::Ordering::SeqCst);
                }
                if e["event"] == "page"
                    && let (Some(v), Some(k)) = (vw.get(), e["k"].as_u64())
                {
                    assert!(
                        b.load(std::sync::atomic::Ordering::SeqCst),
                        "told while it builds"
                    );
                    let o = v.answer(&json!({"id": 1, "op": "origins", "page": k}));
                    let o: Value = serde_json::from_str(&o).unwrap();
                    // (a word of its own: its pages; and the last
                    // paragraph's, on the last page)
                    let at = words_of(&o["json"], "start")
                        .into_iter()
                        .zip(words_of(&o["json"], "file"))
                        .find(|&(_, f)| f != u32::MAX)
                        .map_or(0, |x| x.0);
                    let page_of = |at: usize| -> Value {
                        let p = v.answer(
                            &json!({"id": 2, "op": "page_of", "file": "doc.tex", "at": at}),
                        );
                        serde_json::from_str::<Value>(&p).unwrap()["json"].clone()
                    };
                    let own = page_of(at as usize);
                    let last = page_of(last_at);
                    lock(&t).insert(
                        k,
                        (
                            o["json"].clone(),
                            json!({"own": own, "at": at, "last": last}),
                        ),
                    );
                }
            });
            let _ = viewer.set(d.viewer().clone());
            step(&mut d);
            let told = lock(&told).clone();
            let v = d.viewer().clone();
            let pages: Value =
                serde_json::from_str(&v.answer(&json!({"id": 4, "op": "pages"}))).unwrap();
            let n = pages["json"]["pages"].as_array().map_or(0, Vec::len);
            assert!(n >= 6, "{threads} threads: a document of pages ({n})");
            assert_eq!(told.len(), n, "{threads} threads: every page streamed");
            // (the build's own answers, once it is in: asked, made by the
            // owner, asked again)
            let mut agree = (0usize, 0usize);
            let mut finals: HashMap<usize, Value> = HashMap::new();
            for (&k, (o, _)) in &told {
                assert!(
                    o["pending"].is_null(),
                    "{threads} threads: page {k} answered while streaming: {o}"
                );
                let req = json!({"id": 3, "op": "origins", "page": k});
                let mut fin: Value = serde_json::from_str(&v.answer(&req)).unwrap();
                for _ in 0..3 {
                    if fin["json"]["pending"] != true {
                        break;
                    }
                    step(&mut d);
                    fin = serde_json::from_str(&v.answer(&req)).unwrap();
                }
                let fin = &fin["json"];
                finals.insert(usize::try_from(k).unwrap(), fin.clone());
                assert_eq!(o["n"], fin["n"], "{threads} threads: page {k}'s codes");
                let name = |a: &Value, i: u32| a["files"][i as usize].as_str().map(str::to_owned);
                let (fs, ss, es) = (
                    words_of(o, "file"),
                    words_of(o, "start"),
                    words_of(o, "end"),
                );
                let (ff, sf, ef) = (
                    words_of(fin, "file"),
                    words_of(fin, "start"),
                    words_of(fin, "end"),
                );
                assert!(
                    fs.iter().any(|&f| name(o, f).as_deref() == Some("doc.tex")),
                    "{threads} threads: page {k} has the document's glyphs"
                );
                for i in 0..fs.len().min(ff.len()) {
                    if ff[i] == u32::MAX {
                        continue;
                    }
                    agree.1 += 1;
                    if name(o, fs[i]) == name(fin, ff[i]) && ss[i] == sf[i] && es[i] == ef[i] {
                        agree.0 += 1;
                    }
                }
            }
            assert!(
                agree.0 * 100 >= agree.1 * 98,
                "{threads} threads: the streamed pages' origins are the build's: {} of {} glyphs",
                agree.0,
                agree.1
            );
            // (`page_of` while streaming: a place on a page streamed
            // answered with that page, as the build's answer has it; the
            // last paragraph's "pending" until its page is streamed)
            // (the pages the build's own origins show a glyph of the
            // paragraph holding `at` on)
            let placed = |at: usize| -> Vec<usize> {
                let a = doc[..at].rfind("\n\n").map_or(0, |x| x + 2);
                let b = doc[at..].find("\n\n").map_or(doc.len(), |x| at + x);
                let mut ks: Vec<usize> = finals
                    .iter()
                    .filter(|(_, f)| {
                        let (ff, sf) = (words_of(f, "file"), words_of(f, "start"));
                        ff.iter().zip(&sf).any(|(&x, &st)| {
                            x != u32::MAX
                                && f["files"][x as usize] == "doc.tex"
                                && (a..b).contains(&(st as usize))
                        })
                    })
                    .map(|(&k, _)| k)
                    .collect();
                ks.sort_unstable();
                ks
            };
            let last_pages = placed(last_at);
            assert!(
                !last_pages.is_empty(),
                "{threads} threads: the last paragraph placed"
            );
            for (&k, (_, p)) in &told {
                let k = usize::try_from(k).unwrap();
                let own = p["own"]["pages"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{threads} threads: page {k}'s own word: {p}"));
                let own: Vec<usize> = own
                    .iter()
                    .map(|x| usize::try_from(x.as_u64().unwrap()).unwrap())
                    .collect();
                assert!(
                    own.contains(&k),
                    "{threads} threads: page {k}'s own word placed on it: {own:?}"
                );
                let at = usize::try_from(p["at"].as_u64().unwrap()).unwrap();
                let want = placed(at);
                assert!(
                    own.iter().all(|x| want.contains(x)),
                    "{threads} threads: page {k}'s word at {at}: {own:?}, the build's {want:?}"
                );
                match p["last"]["pages"].as_array() {
                    Some(ks) => {
                        assert!(
                            ks.iter().all(|x| last_pages
                                .contains(&usize::try_from(x.as_u64().unwrap()).unwrap())),
                            "{threads} threads: the last paragraph: {ks:?}, the build's {last_pages:?}"
                        );
                    }
                    None => assert_eq!(
                        p["last"]["pending"], true,
                        "{threads} threads: page {k}: {p}"
                    ),
                }
            }
            let first = told[&0].1["last"].clone();
            assert_eq!(
                first["pending"], true,
                "{threads} threads: the last paragraph while only the first page is streamed: {first}"
            );
        }
    }

    /// An edit of one paragraph runs again the writer of the page it is on
    /// only, its page streamed again: a page's writer reads its own lines,
    /// those a routine gave back from pieces outside its window too
    /// (`\vsplit`, the rest put back), each by its piece's unit. The
    /// writers of XeTeX's pages read the whole of the pieces' items, and
    /// every page with a line given back ran again on every edit (Grail's
    /// word edit: 10 of 18 page writers, 30 ms). pdfTeX and XeTeX, at one
    /// thread and eight.
    #[test]
    fn an_edit_runs_the_writer_of_its_page_only() {
        let body = |w: usize| {
            let mut t = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \\parindent=0pt \\baselineskip=12pt \\topskip=10pt \\maxdepth=2pt \\output={\\setbox0\\vsplit255 to 50pt \\shipout\\box0 \\unvbox255 }".to_owned();
            for i in 0..40 {
                let width = if i == 20 { w } else { 10 + i };
                t.push_str(&format!(
                    "\\vrule width {width}pt height 5pt depth 1pt\\par "
                ));
            }
            t.push_str("\\end\n");
            t
        };
        let pdf = |w: usize| {
            format!(
                "\\pdfoutput=1 \\pdfpagewidth=120pt \\pdfpageheight=120pt {}",
                body(w)
            )
        };
        let dist = || {
            let out = std::process::Command::new("kpsewhich")
                .args(["-var-value", "TEXMFDIST"])
                .output()
                .expect("kpsewhich (TeX Live) on the test machine");
            PathBuf::from(String::from_utf8_lossy(&out.stdout).trim())
        };
        for threads in [1, 8] {
            for (engine, op) in [("pdftex", "pdfpage"), ("xetex", "xdvpage")] {
                let host: Arc<dyn Host> = if engine == "xetex" {
                    Arc::new(XeHost {
                        dist: dist(),
                        index: None,
                        read_face: Arc::default(),
                    })
                } else {
                    Arc::new(Files(HashMap::new()))
                };
                let text = |w| if engine == "xetex" { body(w) } else { pdf(w) };
                let (mut d, events, _) = streaming(engine, &text(30), host, threads);
                step(&mut d);
                let pages = exact_told(&lock(&events)).len();
                assert!(pages > 4, "{engine} -j{threads}: {pages} pages");
                lock(&events).clear();
                d.push(Ask::SetFile {
                    file: "doc.tex".into(),
                    text: text(31),
                });
                step(&mut d);
                let told = exact_told(&lock(&events)).len();
                let runs = d
                    .session()
                    .runs_by_op()
                    .iter()
                    .find(|x| x.0 == op)
                    .map_or(0, |x| x.1);
                assert!(told >= 1, "{engine} -j{threads}: the edited page streamed");
                assert!(
                    runs <= 1,
                    "{engine} -j{threads}: {runs} page writers ran for an edit of one page ({told} told, {pages} pages)"
                );
            }
        }
    }

    /// The PDF is the same whether the builds stream their pages or not:
    /// a clean build and its edits, streamed (every page an edit changed
    /// told), against the same builds of a session nothing listens to.
    /// At one thread and eight.
    #[test]
    fn streaming_leaves_the_pdf_as_it_is() {
        let base: Vec<usize> = (0..14).map(|i| 10 + i).collect();
        let mut wider = base.clone();
        wider[6] = 70;
        let mut more = wider.clone();
        more.insert(2, 31);
        let texts = [
            streamed_doc(&base, 500),
            streamed_doc(&wider, 500),
            streamed_doc(&more, 500),
            streamed_doc(&more, 500).replace("push{1 0 0 rg}", "push{0 0 1 rg}"),
        ];
        for threads in [1, 8] {
            let (mut d, events, _) = streaming("pdftex", &texts[0], streamed_host(), threads);
            let mut quiet = Session::new(
                Job {
                    engine: crate::tex::engine("pdftex").unwrap(),
                    threads: Some(threads),
                    ..job()
                },
                Arc::from(texts[0].as_str()),
                streamed_host(),
                None,
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            );
            assert!(!quiet.status().meter().streams());
            for (n, text) in texts.iter().enumerate() {
                lock(&events).clear();
                if n > 0 {
                    d.push(Ask::SetFile {
                        file: "doc.tex".into(),
                        text: text.clone(),
                    });
                    quiet.set_text(text.clone());
                }
                step(&mut d);
                let r = quiet.build();
                let ev = lock(&events).clone();
                assert!(
                    ev.iter().any(|e| e["event"] == "page"),
                    "j{threads} build {n}: pages streamed"
                );
                assert_eq!(
                    d.output().map(|o| o.1.to_vec()),
                    Some(r.out.pdf.to_vec()),
                    "j{threads} build {n}: the streaming build's file"
                );
            }
        }
    }

    /// The bytes of the first `CIDFontType0C` font program in `pdf` (its
    /// dictionary to its stream's end, as written).
    fn cff_program(pdf: &[u8]) -> Vec<u8> {
        let at = pdf
            .windows(13)
            .position(|w| w == b"CIDFontType0C")
            .expect("an embedded CFF font");
        let end = at
            + pdf[at..]
                .windows(9)
                .position(|w| w == b"endstream")
                .expect("its stream");
        pdf[at..end].to_vec()
    }

    /// A XeTeX build's pages' files embed each OpenType font with every
    /// glyph the pages streamed before them used, the same program from
    /// page to page while no page brings another (a page showing glyphs
    /// the pages before it showed embeds the program the page before it
    /// did, not a subset of its own); each drawn as the build's file draws
    /// the page; an edit streams the page it changes. At one thread.
    #[test]
    fn xetex_pages_embed_the_glyphs_seen_so_far() {
        let out = std::process::Command::new("kpsewhich")
            .args(["-var-value", "TEXMFDIST"])
            .output()
            .expect("kpsewhich (TeX Live) on the test machine");
        let dist = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        let rel = "fonts/opentype/public/lm/lmroman10-regular.otf";
        let data: Arc<[u8]> = Arc::from(std::fs::read(dist.join(rel)).expect("Latin Modern Roman"));
        let abs = dist.join(rel).to_string_lossy().into_owned();
        let mut e = phitex_otf::index::FaceEntry::read(&abs, data, 0);
        e.fc_names = Some(phitex_otf::xetex::fontmgr::fc_names(&e));
        let index = phitex_tex::FontIndex { entries: vec![e] }.relative_to(&dist.to_string_lossy());
        let doc = |last: &str| {
            format!(
                "\\catcode`\\{{=1 \\catcode`\\}}=2 \\vsize=100pt \\hsize=100pt \\output={{\\shipout\\box255}} \\font\\x=\"Latin Modern Roman\" at 10pt \\x \\hbox{{abc}}\\penalty-10000 \\hbox{{xyz}}\\penalty-10000 \\hbox{{{last}}}\\penalty-10000 \\end\n"
            )
        };
        let host: Arc<dyn Host> = Arc::new(XeHost {
            dist: dist.clone(),
            index: Some(index.to_bytes()),
            read_face: Arc::default(),
        });
        let (mut d, _, files) = streaming("xetex", &doc("abz"), host, 1);
        let check = |d: &Document, files: &Streamed, what: &str| {
            let out = d.output().map(|o| o.1.to_vec()).expect("the build's file");
            let files = lock(files).clone();
            for (k, (pdf, exact)) in &files {
                assert!(exact, "{what}: page {k} streamed exact");
                assert_eq!(
                    pixels(pdf, 0, 4.0),
                    pixels(&out, *k, 4.0),
                    "{what}: page {k} drawn"
                );
            }
            files
        };
        step(&mut d);
        let f = check(&d, &files, "clean");
        assert_eq!(f.len(), 3, "every page");
        assert_eq!(
            cff_program(&f[&1].0),
            cff_program(&f[&2].0),
            "the third page embeds the program the second did: every glyph seen"
        );
        lock(&files).clear();
        d.push(Ask::SetFile {
            file: "doc.tex".into(),
            text: doc("abq"),
        });
        step(&mut d);
        let f = check(&d, &files, "edit");
        assert_eq!(
            f.keys().copied().collect::<Vec<_>>(),
            vec![2],
            "an edit streams the page it changed"
        );
    }

    /// A XeTeX build streams its pages too: each page's file xdvipdfmx's
    /// of that page alone, the colours the pages before it leave pushed at
    /// its start; exact, drawn as the build's file draws it.
    /// The build's file the one a build that streams nothing writes.
    #[test]
    fn a_xetex_build_streams_its_pages() {
        let out = std::process::Command::new("kpsewhich")
            .args(["-var-value", "TEXMFDIST"])
            .output()
            .expect("kpsewhich (TeX Live) on the test machine");
        let dist = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        let host = || -> Arc<dyn Host> {
            Arc::new(XeHost {
                dist: dist.clone(),
                index: None,
                read_face: Arc::default(),
            })
        };
        let mut t = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \\output={\\shipout\\box255} \\count1=0 \\def\\l{\\advance\\count1 by1 \\ifnum\\count1<20000 \\expandafter\\l\\fi}\\l ".to_owned();
        for i in 0..5 {
            // (a named object made on the first page, drawn with on the
            // last: made again first in that page's file)
            let c = match i {
                0 => "\\special{pdf:obj @g << /G1 << /CA 0.5 /ca 0.5 >> >>}",
                1 => "\\special{color push rgb 1 0 0}",
                3 => "\\special{color pop}",
                4 => {
                    "\\special{pdf:put @resources << /ExtGState @g >>}\\special{pdf:literal /G1 gs}"
                }
                _ => "",
            };
            t.push_str(&format!(
                "\\hbox{{{c}\\vrule width {}pt height 30pt}}\\penalty-10000 ",
                10 + i
            ));
        }
        t.push_str("\\end\n");
        let (d, ev, files) = streamed_build_with("xetex", &t, host(), 1);
        let told = exact_told(&ev);
        assert_eq!(told.len(), 5, "every page streamed: {ev:?}");
        // (a colour carried in pushed at its file's start: exact too)
        for k in 0..5 {
            assert_eq!(told.get(&k), Some(&true), "page {k}: {ev:?}");
        }
        let out = d.output().map(|o| o.1.to_vec()).expect("the PDF");
        for (k, (pdf, exact)) in &files {
            let (w, h, px) = pixels(pdf, 0, 1.0);
            assert!(w > 0 && h > 0 && !px.is_empty(), "page {k}");
            if *exact {
                assert_eq!(pixels(pdf, 0, 1.0), pixels(&out, *k, 1.0), "page {k}");
            }
        }
        let mut quiet = Session::new(
            Job {
                engine: crate::tex::engine("xetex").unwrap(),
                threads: Some(1),
                ..job()
            },
            Arc::from(t.as_str()),
            host(),
            None,
            Arc::new(Memory::default()),
            Arc::new(Status::default()),
        );
        assert_eq!(Some(out), Some(quiet.build().out.pdf.to_vec()));
    }

    /// A project over a distribution, as the browser core has them: the
    /// project's files as the host gave them (`./name`, each keyed by the
    /// number of its giving), and the distribution's under `/dist/`
    /// (Shelf's, keyed the same for ever), the project's first; TeX's
    /// names and the tools' searches alike. A file given again, taken
    /// away (withdrawn) or given for the first time is what a Rebuild, or
    /// the viewer's `changed`, reads.
    #[derive(Default)]
    struct Layers {
        project: Mutex<(HashMap<String, (Vec<u8>, u64)>, u64)>,
        dist: HashMap<String, Vec<u8>>,
    }

    impl Layers {
        fn with_dist(dist: &[(&str, &str)]) -> Arc<Layers> {
            Arc::new(Layers {
                project: Mutex::default(),
                dist: dist
                    .iter()
                    .map(|(n, t)| ((*n).to_owned(), t.as_bytes().to_vec()))
                    .collect(),
            })
        }
        fn give(&self, name: &str, text: &str) {
            let mut p = lock(&self.project);
            p.1 += 1;
            let n = p.1;
            p.0.insert(name.to_owned(), (text.as_bytes().to_vec(), n));
        }
        fn take(&self, name: &str) {
            lock(&self.project).0.remove(name);
        }
        fn find(&self, name: &str) -> Option<PathBuf> {
            let name = name.strip_prefix("./").unwrap_or(name);
            let p = lock(&self.project);
            for n in [name.to_owned(), format!("{name}.tex")] {
                if p.0.contains_key(&n) {
                    return Some(PathBuf::from(format!("./{n}")));
                }
                if self.dist.contains_key(&n) {
                    return Some(PathBuf::from(format!("/dist/{n}")));
                }
            }
            None
        }
    }

    impl Host for Layers {
        fn locate(&self, name: &str) -> Option<PathBuf> {
            self.find(name)
        }
        fn read(&self, path: &Path) -> Option<Vec<u8>> {
            let p = path.to_string_lossy();
            if let Some(n) = p.strip_prefix("/dist/") {
                return self.dist.get(n).cloned();
            }
            let n = p.strip_prefix("./").unwrap_or(&p);
            lock(&self.project).0.get(n).map(|(b, _)| b.clone())
        }
        fn stamp(&self, path: &Path) -> Option<Vec<u8>> {
            let p = path.to_string_lossy();
            if let Some(n) = p.strip_prefix("/dist/") {
                return self.dist.contains_key(n).then(|| b"dist".to_vec());
            }
            let n = p.strip_prefix("./").unwrap_or(&p);
            lock(&self.project)
                .0
                .get(n)
                .map(|(_, k)| k.to_le_bytes().to_vec())
        }
        fn distribution(&self, path: &Path) -> bool {
            path.starts_with("/dist")
        }
    }

    /// [`Layers`] with its tools' searches: a style's or a database's
    /// name with its suffix added where it has none, the project's first.
    struct Tooled(Arc<Layers>);

    impl Host for Tooled {
        fn locate(&self, name: &str) -> Option<PathBuf> {
            self.0.locate(name)
        }
        fn read(&self, path: &Path) -> Option<Vec<u8>> {
            self.0.read(path)
        }
        fn stamp(&self, path: &Path) -> Option<Vec<u8>> {
            self.0.stamp(path)
        }
        fn distribution(&self, path: &Path) -> bool {
            self.0.distribution(path)
        }
        fn tool_finder(&self) -> Option<phitex_tex::ToolFinder> {
            let l = self.0.clone();
            Some(Arc::new(
                move |search: phitex_tex::ToolSearch, name: &str| {
                    let ext = match search {
                        phitex_tex::ToolSearch::BibStyle => ".bst",
                        phitex_tex::ToolSearch::BibData => ".bib",
                        _ => "",
                    };
                    let n = name.strip_prefix("./").unwrap_or(name);
                    let n = if n.ends_with(ext) {
                        n.to_owned()
                    } else {
                        format!("{n}{ext}")
                    };
                    let p = l.find(&n)?;
                    Some((p.to_string_lossy().into_owned(), l.read(&p)?))
                },
            ))
        }
    }

    /// One document on `host`, a DVI job (`fixpoint`: its tools run).
    fn layered(text: &str, host: Arc<dyn Host>) -> Document {
        Document::new(
            Session::new(
                Job {
                    fixpoint: true,
                    ..job()
                },
                Arc::from(text),
                host,
                None,
                Arc::new(Memory::default()),
                Arc::new(Status::default()),
            ),
            "doc.tex",
        )
    }

    /// The build event of a step, which must have built.
    fn built_ok(d: &mut Document) -> Value {
        let ev = step(d);
        let b = ev
            .iter()
            .find(|e| e["event"] == "build")
            .cloned()
            .unwrap_or_else(|| panic!("no build: {ev:?}"));
        assert_eq!(b["ok"], true, "{ev:?}");
        b
    }

    /// A tool's files changed outside the editor (BibTeX's `.bib` given
    /// again, the project's `.bst` withdrawn so the distribution's is
    /// found, a `.bib` made where none was found) are read again by a
    /// Rebuild, as TeX's own: BibTeX runs again and the pages change,
    /// each build's DVI a clean build's of the same files; then a Rebuild
    /// with nothing changed reads nothing. The viewer's `changed` of a
    /// file does the same for that file. The frontends' disk test: the
    /// `.bib` edited on disk, a Rebuild, the old title kept.
    #[test]
    fn a_tools_file_changed_outside_is_read_by_a_rebuild() {
        let bst = |tag: &str| {
            format!(
                "ENTRY {{ title }} {{}} {{}}\n\
                 FUNCTION {{book}} {{ \"\\special{{T:{tag}\" title * \"!}}\" * write$ newline$ }}\n\
                 READ\nITERATE {{call.type$}}\n"
            )
        };
        let bib = |t: &str| format!("@book{{x, title = {{{t}}}}}\n");
        let doc = |data: &str| {
            format!(
                "\\catcode`\\{{=1 \\catcode`\\}}=2 \
                 \\immediate\\openout1=\\jobname.aux \
                 \\immediate\\write1{{\\string\\citation{{x}}}}\
                 \\immediate\\write1{{\\string\\bibstyle{{mine}}}}\
                 \\immediate\\write1{{\\string\\bibdata{{{data}}}}}\
                 \\immediate\\closeout1 \
                 \\setbox0\\hbox{{\\openin2=\\jobname.bbl \\ifeof2 \\special{{none}}\\else\\closein2 \\input\\jobname.bbl \\fi}}\
                 \\shipout\\box0 \\end\n"
            )
        };
        let dist_bst = bst("dist-");
        let make = |files: &[(&str, &str)]| {
            let l = Layers::with_dist(&[("mine.bst", &dist_bst)]);
            for (n, t) in files {
                l.give(n, t);
            }
            l
        };
        let dvi_of = |d: &Document| d.output().map(|(_, b)| b.to_vec()).expect("the DVI");
        let clean = |data: &str, files: &[(&str, &str)]| {
            let mut d = layered(&doc(data), Arc::new(Tooled(make(files))));
            built_ok(&mut d);
            dvi_of(&d)
        };
        let mine = bst("");
        let l = make(&[("mine.bst", &mine), ("refs.bib", &bib("Tea"))]);
        let mut d = layered(&doc("refs"), Arc::new(Tooled(l.clone())));
        built_ok(&mut d);
        assert_eq!(bib_title(&dvi_of(&d)).as_deref(), Some("Tea"));
        // (the database given again, a Rebuild)
        l.give("refs.bib", &bib("Coffee"));
        d.request(&json!({"id": 1, "op": "rebuild"}));
        built_ok(&mut d);
        assert_eq!(bib_title(&dvi_of(&d)).as_deref(), Some("Coffee"));
        assert!(
            dvi_of(&d) == clean("refs", &[("mine.bst", &mine), ("refs.bib", &bib("Coffee"))]),
            "the Rebuild's DVI a clean build's"
        );
        // (nothing changed: nothing read again)
        assert_eq!(d.session_mut().reread_all().1, 0, "nothing moved");
        // (the database given again, the viewer's `changed` of it)
        l.give("refs.bib", &bib("Milk"));
        let r = d.request(&json!({"id": 2, "op": "changed", "files": ["refs.bib"]}));
        assert_eq!(r["json"]["queued"], 1, "{r}");
        built_ok(&mut d);
        assert_eq!(bib_title(&dvi_of(&d)).as_deref(), Some("Milk"));
        // (the project's style withdrawn: the distribution's again)
        l.take("mine.bst");
        d.request(&json!({"id": 3, "op": "rebuild"}));
        built_ok(&mut d);
        assert_eq!(bib_title(&dvi_of(&d)).as_deref(), Some("dist-Milk"));
        assert!(
            dvi_of(&d) == clean("refs", &[("refs.bib", &bib("Milk"))]),
            "the distribution's style: a clean build's DVI"
        );
        assert_eq!(d.session_mut().reread_all().1, 0, "nothing moved since");
        // (the project's style given again: it shadows the distribution's;
        // told by `changed`, as a Rebuild keys only the files found)
        l.give("mine.bst", &mine);
        d.request(&json!({"id": 4, "op": "changed", "files": ["mine.bst"]}));
        built_ok(&mut d);
        assert_eq!(bib_title(&dvi_of(&d)).as_deref(), Some("Milk"));
        // (a database not found, then made)
        let l = make(&[("mine.bst", &mine)]);
        let mut d = layered(&doc("late"), Arc::new(Tooled(l.clone())));
        built_ok(&mut d);
        assert_eq!(bib_title(&dvi_of(&d)), None, "no database, no entry");
        l.give("late.bib", &bib("Tea"));
        d.request(&json!({"id": 5, "op": "rebuild"}));
        built_ok(&mut d);
        assert_eq!(bib_title(&dvi_of(&d)).as_deref(), Some("Tea"));
        // (and removed again)
        l.take("late.bib");
        d.request(&json!({"id": 6, "op": "rebuild"}));
        built_ok(&mut d);
        assert_eq!(bib_title(&dvi_of(&d)), None, "the database removed");
    }

    /// A file the build looked for and did not find, given later and found
    /// by a Rebuild, then removed: gone from the pages at the next
    /// Rebuild (and by the viewer's `changed` of it), as one found by the
    /// clean build is. Found first by a Rebuild's staging, its name was
    /// never marked found, so its removal was no change and its page
    /// stayed (the frontends' disk test, "that file removed").
    #[test]
    fn a_file_found_by_a_rebuild_then_removed_is_gone() {
        let main = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \\output={\\shipout\\box255} \\hbox{\\vrule width 5pt height 5pt}\\penalty-10000 \\openin1=late \\ifeof1 \\else \\closein1 \\input late \\fi \\end\n";
        let page = "\\hbox{\\vrule width 9pt height 9pt}\\penalty-10000 \n";
        let clean = |with: bool| {
            let l = Layers::with_dist(&[]);
            if with {
                l.give("late.tex", page);
            }
            let mut d = layered(main, l);
            built_ok(&mut d);
            d.output().map(|(_, b)| b.to_vec()).expect("the DVI")
        };
        for by in ["rebuild", "changed"] {
            let ask = |d: &mut Document| {
                if by == "rebuild" {
                    d.request(&json!({"id": 1, "op": "rebuild"}));
                } else {
                    d.request(&json!({"id": 1, "op": "changed", "files": ["late.tex"]}));
                }
            };
            for cold_has in [false, true] {
                let l = Layers::with_dist(&[]);
                if cold_has {
                    l.give("late.tex", page);
                }
                let mut d = layered(main, l.clone());
                let b = built_ok(&mut d);
                assert_eq!(b["pages"], if cold_has { 2 } else { 1 }, "{by}: cold: {b}");
                for round in 0..2 {
                    if !cold_has || round > 0 {
                        l.give("late.tex", page);
                        ask(&mut d);
                        let b = built_ok(&mut d);
                        assert_eq!(b["pages"], 2, "{by} {cold_has} {round}: given: {b}");
                    }
                    l.take("late.tex");
                    ask(&mut d);
                    let b = built_ok(&mut d);
                    assert_eq!(b["pages"], 1, "{by} {cold_has} {round}: removed: {b}");
                    let out = d.output().map(|(_, b)| b.to_vec());
                    assert!(
                        out == Some(clean(false)),
                        "{by} {cold_has} {round}: a clean build's"
                    );
                    assert_eq!(d.session_mut().reread_all().1, 0, "nothing moved since");
                }
                assert_ne!(clean(true), clean(false), "the file shows");
            }
        }
    }

    /// Files whose names (or folders) have letters past ASCII, given by
    /// the host by their names as a browser's or VS Code's host gives
    /// them (issue #79: `\\input{incluido_á.tex}` was asked of it as
    /// `incluido_Ã¡.tex`, its bytes one a character): found by `\\input`,
    /// changed on disk and in the editor, one the job writes read back
    /// and given to the host under its name, BibTeX's files; a missing
    /// one and an error in one named as the user knows them. A name in
    /// another Unicode normalization is another file, as it is to TeX
    /// Live where the file system keeps the two apart.
    #[test]
    fn names_past_ascii_are_the_hosts() {
        const HEAD: &str = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \\output={\\shipout\\box255} ";
        let page = |w: u32| format!("\\hbox{{\\vrule width {w}pt height 9pt}}\\penalty-10000 \n");
        let open = |body: &str, l: &Arc<Layers>| {
            let text = format!("{HEAD}{body}\\end\n");
            layered(
                &crate::tex::chars(text.as_bytes()),
                Arc::new(Tooled(l.clone())),
            )
        };
        let dvi_of = |d: &Document| d.output().map(|(_, b)| b.to_vec()).expect("the DVI");
        let body = "\\input incluido_á.tex \\input dír/中文 \
                    \\immediate\\openout1=écrit.txt \\immediate\\write1{\\string\\hbox{}\\string\\penalty-10000}\\immediate\\closeout1 \
                    \\input écrit.txt \\openin1=a\u{301} \\ifeof1 \\else \\undefined \\fi ";
        let l = Layers::with_dist(&[]);
        let clean = |first: &str, second: &str| {
            let l = Layers::with_dist(&[]);
            l.give("incluido_á.tex", first);
            l.give("dír/中文.tex", second);
            let mut d = open(body, &l);
            built_ok(&mut d);
            dvi_of(&d)
        };
        l.give("incluido_á.tex", &page(5));
        l.give("dír/中文.tex", &page(6));
        // (composed: not the document's decomposed name)
        l.give("\u{e1}.tex", &page(7));
        let mut d = open(body, &l);
        let b = built_ok(&mut d);
        assert_eq!(b["pages"], 3, "{b}");
        assert!(
            d.session().bib_databases().is_empty(),
            "no bibliography named"
        );
        // (changed on disk, then a Rebuild and the viewer's `changed`)
        l.give("incluido_á.tex", &page(15));
        d.request(&json!({"id": 1, "op": "rebuild"}));
        built_ok(&mut d);
        assert!(dvi_of(&d) == clean(&page(15), &page(6)), "a Rebuild");
        l.give("dír/中文.tex", &page(16));
        let r = d.request(&json!({"id": 2, "op": "changed", "files": ["dír/中文.tex"]}));
        assert_eq!(r["json"]["queued"], 1, "{r}");
        built_ok(&mut d);
        assert!(dvi_of(&d) == clean(&page(15), &page(16)), "changed");
        // (typed in the editor, its buffer over the host's file)
        let typed = format!("% é\n{}", page(25));
        d.request(&json!({"id": 3, "op": "set_file", "file": "incluido_á.tex", "text": typed}));
        built_ok(&mut d);
        assert!(dvi_of(&d) == clean(&typed, &page(16)), "typed");
        // (an error in it: at its line, by its name)
        let bad = format!("\n\\nicht\n{}", page(25));
        d.request(&json!({"id": 4, "op": "set_file", "file": "incluido_á.tex", "text": bad}));
        let ev = format!("{:?}", step(&mut d));
        assert!(
            ev.contains("incluido_á.tex") && !ev.contains('Ã'),
            "the error's file: {ev}"
        );
        // (a file that is not there: said by its name)
        let mut d = open("\\errmessage{no ñandú.tex}\\input ñandú.tex ", &l);
        let ev = format!("{:?}", step(&mut d));
        assert!(ev.contains("ñandú.tex") && !ev.contains('Ã'), "{ev}");
        // (BibTeX's database and style, and the .aux they are named in)
        let l = Layers::with_dist(&[]);
        l.give(
            "stÿle.bst",
            "ENTRY { title } {} {}\nFUNCTION {book} { \"\\special{T:\" title * \"!}\" * write$ newline$ }\nREAD\nITERATE {call.type$}\n",
        );
        l.give("réfs.bib", "@book{x, title = {Tea}}\n");
        let bibbed = "\\immediate\\openout1=\\jobname.aux \
             \\immediate\\write1{\\string\\citation{x}}\\immediate\\write1{\\string\\bibstyle{stÿle}}\
             \\immediate\\write1{\\string\\bibdata{réfs}}\\immediate\\closeout1 \
             \\setbox0\\hbox{\\openin2=\\jobname.bbl \\ifeof2 \\special{none}\\else\\closein2 \\input\\jobname.bbl \\fi}\\shipout\\box0 ";
        let mut d = open(bibbed, &l);
        built_ok(&mut d);
        assert_eq!(bib_title(&dvi_of(&d)).as_deref(), Some("Tea"));
        assert_eq!(d.session().bib_databases(), ["réfs.bib"]);
        l.give("réfs.bib", "@book{x, title = {Milk}}\n");
        d.request(&json!({"id": 5, "op": "rebuild"}));
        built_ok(&mut d);
        assert_eq!(bib_title(&dvi_of(&d)).as_deref(), Some("Milk"));
    }

    /// A distribution's file the project had a copy of (a class shipped
    /// beside the document, `llncs.cls`), the copy withdrawn: the
    /// distribution's read at the next Rebuild, as a fresh session reads
    /// it, and nothing read again after (its place now the
    /// distribution's, not the copy's that has no key).
    #[test]
    fn a_projects_copy_withdrawn_is_the_distributions_again() {
        let main = "\\catcode`\\{=1 \\catcode`\\}=2 \\vsize=100pt \\hsize=100pt \\output={\\shipout\\box255} \\input llncs \\end\n";
        let ours = "\\hbox{\\vrule width 10pt height 5pt}\\penalty-10000 \n";
        let theirs =
            "\\hbox{\\vrule width 20pt height 5pt}\\penalty-10000 \\hbox{}\\penalty-10000 \n";
        let fresh = |copy: bool| {
            let l = Layers::with_dist(&[("llncs.tex", theirs)]);
            if copy {
                l.give("llncs.tex", ours);
            }
            l
        };
        let clean = |copy: bool| {
            let mut d = layered(main, fresh(copy));
            built_ok(&mut d);
            d.output().map(|(_, b)| b.to_vec()).expect("the DVI")
        };
        let l = fresh(true);
        let mut d = layered(main, l.clone());
        let b = built_ok(&mut d);
        assert_eq!(b["pages"], 1, "the project's: {b}");
        l.take("llncs.tex");
        d.request(&json!({"id": 1, "op": "rebuild"}));
        let b = built_ok(&mut d);
        assert_eq!(b["pages"], 2, "the distribution's: {b}");
        assert_eq!(
            d.output().map(|(_, b)| b.to_vec()),
            Some(clean(false)),
            "a fresh session's"
        );
        assert_eq!(d.session_mut().reread_all().1, 0, "nothing moved since");
        // (given again: the project's shadows it once more, told by
        // `changed`: a Rebuild keys the files found where they were found)
        l.give("llncs.tex", ours);
        d.request(&json!({"id": 2, "op": "changed", "files": ["llncs.tex"]}));
        let b = built_ok(&mut d);
        assert_eq!(b["pages"], 1, "the project's again: {b}");
        assert_eq!(
            d.output().map(|(_, b)| b.to_vec()),
            Some(clean(true)),
            "a fresh session's"
        );
    }

    /// A 2×2 PNG of one colour (stored deflate, no compression).
    fn png_of(rgb: [u8; 3]) -> Vec<u8> {
        fn crc(b: &[u8]) -> u32 {
            let mut c = 0xffff_ffff_u32;
            for &x in b {
                c ^= u32::from(x);
                for _ in 0..8 {
                    c = if c & 1 == 1 {
                        0xedb8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                }
            }
            !c
        }
        let chunk = |out: &mut Vec<u8>, ty: &[u8], data: &[u8]| {
            out.extend_from_slice(&u32::try_from(data.len()).expect("small").to_be_bytes());
            let mut body = ty.to_vec();
            body.extend_from_slice(data);
            out.extend_from_slice(&body);
            out.extend_from_slice(&crc(&body).to_be_bytes());
        };
        // (two rows, each its filter byte and two samples)
        let row = [&[0][..], &rgb, &rgb].concat();
        let raw = [&row[..], &row].concat();
        let (mut a, mut b) = (1_u32, 0_u32);
        for &x in &raw {
            a = (a + u32::from(x)) % 65521;
            b = (b + a) % 65521;
        }
        let n = u16::try_from(raw.len()).expect("small");
        let mut z = vec![0x78, 0x01, 0x01];
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(&raw);
        z.extend_from_slice(&((b << 16) | a).to_be_bytes());
        let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&2_u32.to_be_bytes());
        ihdr.extend_from_slice(&2_u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &z);
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// A picture saved over again and again, each time a Rebuild: each
    /// build's PDF a clean build's of the picture then (the frontends'
    /// disk test, "an image replaced by a rename (its second change)":
    /// the second change kept the first's picture).
    #[test]
    fn a_picture_saved_over_twice_is_drawn_each_time() {
        let main = "\\catcode`\\{=1 \\catcode`\\}=2 \\pdfoutput=1 \\pdfcompresslevel=0 \\pdfpagewidth=50pt \\pdfpageheight=50pt \\hoffset=-1in \\voffset=-1in \\shipout\\hbox{\\pdfximage width 20pt {fig.png}\\pdfrefximage\\pdflastximage}\\end\n";
        let give = |l: &Layers, rgb: [u8; 3]| {
            let b = png_of(rgb);
            let mut p = lock(&l.project);
            p.1 += 1;
            let n = p.1;
            p.0.insert("fig.png".to_owned(), (b, n));
        };
        let clean = |rgb: [u8; 3]| {
            let l = Layers::with_dist(&[]);
            give(&l, rgb);
            let mut d = layered(main, l);
            built_ok(&mut d);
            d.output().map(|(_, b)| b.to_vec()).expect("the PDF")
        };
        // (the colour the viewer draws the picture in: its page's frame and
        // strips, as the preview shows it)
        let drawn = |d: &Document| {
            let f = d.viewer().frame_with(0, 1.0, "").expect("a frame");
            [[220, 30, 30], [30, 30, 220], [30, 200, 30], [200, 200, 30]]
                .into_iter()
                .filter(|c: &[u8; 3]| f.windows(4).any(|w| w[..3] == c[..] && w[3] == 255))
                .collect::<Vec<_>>()
        };
        let l = Layers::with_dist(&[]);
        give(&l, [220, 30, 30]);
        let mut d = layered(main, l.clone());
        built_ok(&mut d);
        for (k, rgb) in [[30, 30, 220], [30, 200, 30], [200, 200, 30]]
            .into_iter()
            .enumerate()
        {
            give(&l, rgb);
            d.request(&json!({"id": k, "op": "rebuild"}));
            built_ok(&mut d);
            let out = d.output().map(|(_, b)| b.to_vec()).expect("the PDF");
            assert!(
                out == clean(rgb),
                "change {}: not a clean build's PDF",
                k + 1
            );
            assert_eq!(drawn(&d), [rgb], "change {}: the picture drawn", k + 1);
        }
    }
}
