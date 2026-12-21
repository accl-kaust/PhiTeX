//! The faces of a font file for the index, read by ranges: the header,
//! each face's table directory and the few small tables an index entry
//! is made of ([`TABLES`]), never the outlines. A system's font
//! directories hold gigabytes; their entries take megabytes of reads.
//!
//! Two ways in, one entry ([`FaceEntry::from_tables`], what
//! [`FaceEntry::read`] makes of the whole file):
//! - [`faces`] and [`entry`] over a `read(offset, length)` (the CLI's: a
//!   file's `seek` and `read`);
//! - [`from_heads`], the same tables cut out by a host that has the files
//!   where this crate has not (VS Code's extension host for the wasm
//!   core): a byte string, its format below.
//!
//! ```text
//! "PXFH" u16 version=1, then per face (big-endian), to the end:
//!   u16 len, the file's path (UTF-8)
//!   u32 face index
//!   u16 ntables, then per table: 4 bytes tag, u32 len, bytes
//! ```
//! A face lists every table of its directory it has among [`TABLES`] (its
//! bytes: OS/2's and head's from the file, whatever length the directory
//! gives) and [`PRESENT`] (none of its bytes: that it is there).

use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::face::{rd_u16, rd_u32, sfnt_offset, table_directory_in};
use crate::index::{FaceEntry, FontIndex};
use crate::xetex::fontmgr::fc_names;
use crate::{Tag, tag};

/// The tables an entry reads.
pub const TABLES: [Tag; 7] = [
    tag(b"name"),
    tag(b"OS/2"),
    tag(b"head"),
    tag(b"post"),
    tag(b"maxp"),
    tag(b"fvar"),
    tag(b"GPOS"),
];

/// The tables whose presence says a face has outlines.
pub const PRESENT: [Tag; 4] = [tag(b"glyf"), tag(b"loca"), tag(b"CFF "), tag(b"CFF2")];

/// The bytes at an offset, at most a length of them: fewer where the file
/// ends first, `None` where it can't be read.
pub type ReadAt<'a> = dyn Fn(u64, usize) -> Option<Vec<u8>> + 'a;

/// The longest collection read (its faces' offsets), a damaged file's
/// count aside.
const MAX_FACES: u32 = 4096;

/// How many faces the file has: a collection's count, 1 for a single
/// sfnt, 0 for anything else (a WOFF, a Type 1 font, a damaged file).
#[must_use]
pub fn faces(read: &ReadAt<'_>) -> u32 {
    let Some(h) = read(0, 12) else { return 0 };
    match h.get(0..4) {
        Some(b"ttcf") => rd_u32(&h, 8).unwrap_or(0).min(MAX_FACES),
        Some(b"OTTO" | b"true" | [0, 1, 0, 0]) => 1,
        _ => 0,
    }
}

/// The entry of face `index` (a named instance in its high 16 bits) of
/// the file at `path`, `len` bytes long: [`FaceEntry::read`]'s, for a file
/// that is not a WOFF.
#[must_use]
pub fn entry(path: &str, len: u64, index: u32, read: &ReadAt<'_>) -> FaceEntry {
    let tables = tables_of(len, index & 0xFFFF, read).unwrap_or_default();
    of_tables(path, index, &tables)
}

/// The tables of face `index` an entry is made of: those of [`TABLES`]
/// with their bytes, those of [`PRESENT`] without.
fn tables_of(len: u64, index: u32, read: &ReadAt<'_>) -> Option<Vec<(Tag, Vec<u8>)>> {
    let head = read(0, 12)?;
    let head = if head.starts_with(b"ttcf") {
        read(0, 12 + 4 * rd_u32(&head, 8)?.min(MAX_FACES) as usize)?
    } else {
        head
    };
    let at = sfnt_offset(&head, index)? as u64;
    let d = read(at, 12)?;
    let d = read(at, 12 + 16 * rd_u16(&d, 4)? as usize)?;
    let mut out = Vec::new();
    for (t, off, l) in table_directory_in(&d, 0, len)? {
        if out.iter().any(|(x, _)| *x == t) {
            continue;
        }
        if PRESENT.contains(&t) {
            out.push((t, Vec::new()));
        } else if TABLES.contains(&t) {
            // (OS/2 and head read as FreeType does, past the length the
            // directory gives if need be; of post, its fixed fields)
            let n = match &t.to_be_bytes() {
                b"OS/2" => 100,
                b"head" => 54,
                b"post" => l.min(32),
                b"maxp" => 6,
                _ => l,
            };
            out.push((t, read(u64::from(off), n as usize)?));
        }
    }
    Some(out)
}

/// The entry of a face whose tables were read ([`tables_of`]).
fn of_tables(path: &str, index: u32, tables: &[(Tag, Vec<u8>)]) -> FaceEntry {
    let table = |t: Tag| {
        tables
            .iter()
            .find(|(x, _)| *x == t)
            .map(|(_, b)| b.as_slice())
    };
    let has = |t: &[u8; 4]| table(tag(t)).is_some();
    // (what `Face::new` asks of a file: head, maxp, outlines)
    let loadable = table(tag(b"head")).is_some_and(|h| h.len() >= 54)
        && table(tag(b"maxp")).is_some_and(|m| m.len() >= 6)
        && ((has(b"glyf") && has(b"loca")) || has(b"CFF ") || has(b"CFF2"));
    FaceEntry::from_tables(path, index, loadable && index >> 16 == 0, &table)
}

/// `e` as a list without fontconfig has it: its names as fontconfig
/// derives them, and where the face has no OS/2 weight and width
/// fontconfig's from head's `macStyle` (`FcFreeTypeQueryFace`: medium or
/// bold, normal width, roman or italic).
#[must_use]
pub fn unlisted(mut e: FaceEntry) -> FaceEntry {
    if e.os2.is_none_or(|(w, wd, _)| w == 0 && wd == 0) {
        let s = e.mac_style.unwrap_or(0);
        e.fc_style = Some((
            if s & 1 == 0 { 100 } else { 200 },
            100,
            if s & 2 == 0 { 0 } else { 100 },
        ));
    }
    e.fc_names = Some(fc_names(&e));
    e
}

/// Whether `b` begins as the format above.
#[must_use]
pub fn is_heads(b: &[u8]) -> bool {
    b.starts_with(b"PXFH\0\x01")
}

/// The index of the faces a host cut out (the format above), in its
/// order; `None` if `b` is not one.
#[must_use]
pub fn from_heads(b: &[u8]) -> Option<FontIndex> {
    let mut at = 6usize;
    if !is_heads(b) {
        return None;
    }
    let mut take = |n: usize| {
        let s = b.get(at..at.checked_add(n)?)?;
        at += n;
        Some(s)
    };
    let mut entries = Vec::new();
    while let Some(n) = take(2) {
        let path = core::str::from_utf8(take(rd_u16(n, 0)? as usize)?).ok()?;
        let path: Arc<str> = Arc::from(path);
        let index = rd_u32(take(4)?, 0)?;
        let n = rd_u16(take(2)?, 0)?;
        let mut tables = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let t = rd_u32(take(4)?, 0)?;
            let l = rd_u32(take(4)?, 0)? as usize;
            tables.push((t, take(l)?.to_vec()));
        }
        entries.push(unlisted(of_tables(&path, index, &tables)));
    }
    Some(FontIndex { entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;
    use alloc::vec;

    /// A name record: platform 3, encoding 1.
    fn record(lang: u16, id: u16, s: &str) -> (u16, u16, Vec<u8>) {
        (
            lang,
            id,
            s.encode_utf16().flat_map(u16::to_be_bytes).collect(),
        )
    }

    fn name_table(records: &[(u16, u16, Vec<u8>)]) -> Vec<u8> {
        let (mut t, mut strings) = (Vec::new(), Vec::new());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&(records.len() as u16).to_be_bytes());
        t.extend_from_slice(&((6 + 12 * records.len()) as u16).to_be_bytes());
        for (lang, id, s) in records {
            for v in [3, 1, *lang, *id, s.len() as u16, strings.len() as u16] {
                t.extend_from_slice(&v.to_be_bytes());
            }
            strings.extend_from_slice(s);
        }
        t.extend_from_slice(&strings);
        t
    }

    /// The faces' tables: a family of an English and a Chinese name.
    fn face(en: &str, zh: &str) -> Vec<(Tag, Vec<u8>)> {
        let ps: String = en.chars().filter(|c| *c != ' ').collect();
        vec![
            (tag(b"glyf"), vec![0; 4]),
            (tag(b"head"), vec![0; 54]),
            (tag(b"loca"), vec![0; 4]),
            (tag(b"maxp"), vec![0, 1, 0, 0, 0, 1]),
            (
                tag(b"name"),
                name_table(&[
                    record(0x409, 1, en),
                    record(0x409, 2, "Regular"),
                    record(0x409, 4, en),
                    record(0x409, 6, &ps),
                    record(0x804, 1, zh),
                    record(0x804, 4, zh),
                ]),
            ),
        ]
    }

    /// A collection of `faces`.
    fn ttc(faces: &[Vec<(Tag, Vec<u8>)>]) -> Vec<u8> {
        let mut d = b"ttcf".to_vec();
        d.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        d.extend_from_slice(&(faces.len() as u32).to_be_bytes());
        let mut at = 12 + 4 * faces.len();
        for f in faces {
            d.extend_from_slice(&(at as u32).to_be_bytes());
            at += 12 + 16 * f.len();
        }
        let mut data = Vec::new();
        for f in faces {
            d.extend_from_slice(&0x0001_0000u32.to_be_bytes());
            d.extend_from_slice(&(f.len() as u16).to_be_bytes());
            d.extend_from_slice(&[0; 6]);
            for (t, b) in f {
                for v in [*t, 0, (at + data.len()) as u32, b.len() as u32] {
                    d.extend_from_slice(&v.to_be_bytes());
                }
                data.extend_from_slice(b);
            }
        }
        d.extend_from_slice(&data);
        d
    }

    /// A collection's faces by ranges, by a host's cut and by the whole
    /// file: the same entries, each found by its English and its
    /// localized family name.
    #[test]
    fn a_collections_faces_by_their_localized_names() {
        let faces_in = [face("Scan Song", "扫描宋体"), face("Scan Hei", "扫描黑体")];
        let file = ttc(&faces_in);
        let read = |o: u64, n: usize| {
            let o = (o as usize).min(file.len());
            Some(file[o..(o + n).min(file.len())].to_vec())
        };
        assert_eq!(faces(&read), 2);
        let mut index = FontIndex::default();
        for i in 0..2 {
            let e = entry("/f/scan.ttc", file.len() as u64, i, &read);
            assert_ne!(e.flags & crate::index::LOADABLE, 0);
            index.entries.push(unlisted(e));
        }
        let mut cut = b"PXFH\0\x01".to_vec();
        for (i, f) in faces_in.iter().enumerate() {
            cut.extend_from_slice(&11u16.to_be_bytes());
            cut.extend_from_slice(b"/f/scan.ttc");
            cut.extend_from_slice(&(i as u32).to_be_bytes());
            cut.extend_from_slice(&(f.len() as u16).to_be_bytes());
            for (t, b) in f {
                let b: &[u8] = if PRESENT.contains(t) { &[] } else { b };
                cut.extend_from_slice(&t.to_be_bytes());
                cut.extend_from_slice(&(b.len() as u32).to_be_bytes());
                cut.extend_from_slice(b);
            }
        }
        assert_eq!(from_heads(&cut).as_ref(), Some(&index));
        assert_eq!(from_heads(&cut[..cut.len() - 1]), None, "cut short");
        assert_eq!(from_heads(b"PXFI\0\x01"), None);
        for (name, at) in [
            ("Scan Song", 0),
            ("扫描宋体", 0),
            ("Scan Hei", 1),
            ("扫描黑体", 1),
        ] {
            let mut m = crate::xetex::fontmgr::FontManager::new(Arc::new(index.clone()));
            let f = m.find_font(name, None, 10.0).expect(name);
            assert_eq!(m.entry(f.font).index, at, "{name}");
        }
        assert_eq!(faces(&|_, _| Some(b"wOFFxxxxxxxx".to_vec())), 0);
    }
}
