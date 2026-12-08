//! A downloaded PDF's name: the document's title where its PDF has one
//! (the Info dictionary's `/Title`: `\pdfinfo`, hyperref's `pdftitle`),
//! else its job's (`thesis.tex`'s `thesis`), made a file name every
//! system takes. The viewer's hosts name theirs by the same rule
//! (`viewer/src/filename.ts`).

/// The longest name kept, in characters, and in UTF-8 bytes (most file
/// systems take 255 bytes, the extension and a browser's " (2)" after it).
const MAX_CHARS: usize = 120;
const MAX_BYTES: usize = 200;

/// Windows' device names, which no file there may be named.
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// `text` as a file name's stem: the characters Windows, macOS or Linux
/// refuse (`/ \ : * ? " < > |`, control characters) each a space, runs of
/// white space one space, no dots or spaces at its ends, at most
/// [`MAX_CHARS`] characters and [`MAX_BYTES`] bytes (cut at a space near
/// the end where there is one); empty where nothing is left.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let bad = matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || c.is_control()
            || c.is_whitespace();
        if bad {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    let trim = |s: &str| s.trim_matches(|c| c == ' ' || c == '.').to_owned();
    let mut out = trim(&out);
    if out.chars().count() > MAX_CHARS || out.len() > MAX_BYTES {
        let mut cut = String::new();
        for c in out.chars() {
            if cut.chars().count() == MAX_CHARS || cut.len() + c.len_utf8() > MAX_BYTES {
                break;
            }
            cut.push(c);
        }
        // (a word cut in two: the name ends at the space before it, if near)
        if let Some(i) = cut.rfind(' ')
            && cut[i..].chars().count() <= 30
        {
            cut.truncate(i);
        }
        out = trim(&cut);
    }
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(&out)) {
        out.push('_');
    }
    out
}

/// A download's stem: `title`'s, else `fallback`'s (the job, the
/// project), else "document"; never empty.
pub fn file_stem(title: Option<&str>, fallback: &str) -> String {
    [title.unwrap_or(""), fallback]
        .iter()
        .map(|t| clean(t))
        .find(|t| !t.is_empty())
        .unwrap_or_else(|| "document".to_owned())
}

/// `name`, its stem and extension (`thesis (changes).pdf`), for HTTP's
/// `Content-Disposition`: an ASCII `filename` (the others each `_`) and
/// the whole name, percent-encoded UTF-8, as `filename*` (RFC 6266).
pub fn content_disposition(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && c != '"' && c != '\\' && !c.is_ascii_control() {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut pct = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            pct.push(char::from(b));
        } else {
            pct.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{pct}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_unicode_kept() {
        assert_eq!(
            file_stem(Some("Über die Primzahlen — ζ(s)"), "thesis"),
            "Über die Primzahlen — ζ(s)"
        );
        assert_eq!(file_stem(Some("量子 計算"), "x"), "量子 計算");
    }

    #[test]
    fn unsafe_characters_go() {
        assert_eq!(
            file_stem(Some("A/B\\C: *what?* \"x\" <y> |z|"), "t"),
            "A B C what x y z"
        );
        assert_eq!(
            file_stem(Some("  tab\there\nnew\u{0}line\u{7f}  "), "t"),
            "tab here new line"
        );
        assert_eq!(file_stem(Some("...hidden."), "t"), "hidden");
        assert_eq!(file_stem(Some("con"), "t"), "con_");
    }

    #[test]
    fn no_title_the_job() {
        assert_eq!(file_stem(None, "thesis"), "thesis");
        assert_eq!(file_stem(Some(""), "thesis"), "thesis");
        assert_eq!(file_stem(Some(" ?*/ "), "thesis"), "thesis");
        assert_eq!(file_stem(None, ""), "document");
        assert_eq!(file_stem(Some("::"), "//"), "document");
    }

    #[test]
    fn a_long_title_cut() {
        let t = "word ".repeat(60);
        let s = file_stem(Some(&t), "t");
        assert!(
            s.chars().count() <= 120 && s.ends_with("word") && !s.ends_with(' '),
            "{s:?}"
        );
        // (no space to cut at: at the bound)
        let s = file_stem(Some(&"x".repeat(500)), "t");
        assert_eq!(s.chars().count(), 120);
        // (bytes bound too: 3 bytes a character)
        let s = file_stem(Some(&"漢".repeat(500)), "t");
        assert!(s.len() <= 200 && s.chars().count() == 66, "{}", s.len());
    }

    #[test]
    fn header() {
        assert_eq!(
            content_disposition("thesis.pdf"),
            "attachment; filename=\"thesis.pdf\"; filename*=UTF-8''thesis.pdf"
        );
        assert_eq!(
            content_disposition("Café (changes).pdf"),
            "attachment; filename=\"Caf_ (changes).pdf\"; filename*=UTF-8''Caf%C3%A9%20%28changes%29.pdf"
        );
    }
}
