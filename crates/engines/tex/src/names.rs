//! File names between the engine and its client.
//!
//! TeX's file names are its characters: pdfTeX's are bytes, held one a
//! character (`incluido_á.tex` in a UTF-8 document is `Ã¡`'s two), and it
//! prints a name, writes it to the `.aux` or the PDF, and gives it to the
//! file system as those bytes. XeTeX's are Unicode characters, printed
//! and opened as their UTF-8. The client ([`crate::Options::finder`], the
//! names of the files written, a [`crate::Diagnostic`]'s file) names a
//! file by the operating system's name, a Unicode string. The two meet
//! here and nowhere else: [`Options::inward`] wraps what the client
//! gives, and each name [`crate::Build`] takes or returns goes through
//! [`to_tex`] or [`to_host`]. Inside, a name is always TeX's.
//!
//! A pdfTeX name whose bytes are not UTF-8 (a Latin-1 document's `caf\xe9`)
//! has no string of its own: its characters stand for it as they are.
//! No name is normalized: TeX Live opens the bytes the document has, so
//! an NFC name in the document and an NFD one on disk are two files,
//! unless the file system says they are one (macOS's does).

use std::borrow::Cow;
use std::sync::Arc;

use crate::api::{Finder, Options};

/// The client's name `name` as TeX's characters.
pub(crate) fn to_tex(xe: bool, name: &str) -> Cow<'_, str> {
    if xe || name.is_ascii() {
        Cow::Borrowed(name)
    } else {
        Cow::Owned(name.bytes().map(char::from).collect())
    }
}

/// TeX's name `name` (or a message with one) as the client's string.
pub(crate) fn to_host(xe: bool, name: &str) -> Cow<'_, str> {
    if xe || name.is_ascii() {
        return Cow::Borrowed(name);
    }
    name.chars()
        .map(|c| u8::try_from(c).ok())
        .collect::<Option<Vec<u8>>>()
        .and_then(|b| String::from_utf8(b).ok())
        .map_or(Cow::Borrowed(name), Cow::Owned)
}

/// A name read from a file's bytes (an `.aux` file's `\bibdata`) as TeX's
/// characters.
pub(crate) fn of_bytes(xe: bool, b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) if xe || s.is_ascii() => s.to_owned(),
        _ => b.iter().map(|&c| char::from(c)).collect(),
    }
}

/// TeX's name `name` as the bytes of a command line or a file.
pub(crate) fn to_bytes(xe: bool, name: &str) -> Vec<u8> {
    if xe || name.is_ascii() {
        name.as_bytes().to_vec()
    } else {
        name.chars()
            .map(|c| u8::try_from(c).unwrap_or(b'?'))
            .collect()
    }
}

/// The client's finder `f`, asked by TeX's names.
fn inward_finder(f: Finder) -> Finder {
    Arc::new(move |key: &str| {
        let (path, bytes) = f(&to_host(false, key))?;
        Some((to_tex(false, &path).into_owned(), bytes))
    })
}

impl Options {
    /// The options as the engine reads them: every name in them, and
    /// every name their callbacks take and give, TeX's.
    #[must_use]
    pub(crate) fn inward(mut self) -> Options {
        if self.xetex.is_some() {
            return self;
        }
        let tex = |n: &mut String| {
            if !n.is_ascii() {
                *n = to_tex(false, n).into_owned();
            }
        };
        tex(&mut self.name);
        tex(&mut self.jobname);
        for (n, _) in &mut self.wkeys {
            tex(n);
        }
        for (n, _) in &mut self.written_init {
            tex(n);
        }
        self.finder = inward_finder(self.finder);
        self.prelude_finder = self.prelude_finder.map(inward_finder);
        // (the same shape: a name to its path and its key)
        self.content_key = self.content_key.map(inward_finder);
        self.tool_finder = self.tool_finder.map(|f| {
            Arc::new(move |s: crate::ToolSearch, name: &str| {
                let (path, bytes) = f(s, &to_host(false, name))?;
                Some((to_tex(false, &path).into_owned(), bytes))
            }) as crate::ToolFinder
        });
        self.out_name_ok = self
            .out_name_ok
            .map(|f| Arc::new(move |name: &str| f(&to_host(false, name))) as crate::api::OutNameOk);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_there_and_back() {
        // (á composed and decomposed, two names; a character past
        // Latin-1's; a name whose characters look like UTF-8's bytes)
        for n in [
            "a.tex",
            "incluido_\u{e1}.tex",
            "incluido_a\u{301}.tex",
            "\u{4e2d}/\u{e9}.bib",
            "\u{c3}\u{a1}.tex",
        ] {
            let t = to_tex(false, n);
            assert!(t.chars().all(|c| u32::from(c) < 256), "{n}");
            assert_eq!(to_bytes(false, &t), n.as_bytes(), "{n}");
            assert_eq!(of_bytes(false, n.as_bytes()), t, "{n}");
            assert_eq!(to_host(false, &t), n);
            assert_eq!(to_tex(true, n), n);
            assert_eq!(to_host(true, n), n);
            assert_eq!(of_bytes(true, n.as_bytes()), n);
            assert_eq!(to_bytes(true, n), n.as_bytes());
        }
        // (a Latin-1 document's name: no UTF-8, itself)
        assert_eq!(to_host(false, "caf\u{e9}.tex"), "caf\u{e9}.tex");
        assert_eq!(of_bytes(true, b"caf\xe9"), "caf\u{e9}");
    }
}
