//! xdvipdfmx a page at a time: dvipdfmx.c's `main` and `do_dvi_pages`,
//! cut where the engine can make each page a node.
//!
//! [`Session::new`] takes the options and the XDV's preamble; each
//! [`Session::page`] takes one page's bytes (from after the previous
//! `eop` through this page's `eop`, font definitions included) and
//! returns the PDF bytes written meanwhile and the page's glyph runs;
//! [`Session::finish`] writes the rest (fonts, the document's objects,
//! the object streams, the xref stream, the trailer). The bytes of all
//! the calls, concatenated, are xdvipdfmx's PDF.
//!
//! A fatal error (C's `ERROR`, which prints its message and exits) is an
//! `Err(`[`Fatal`]`)`: the session is then done, and [`Session::written`]
//! gives the rest of what xdvipdfmx had written to its output file when
//! it exited (`error_cleanup` leaves the file). A malformed `\special`,
//! a broken image or font file stop the run that way, never by a panic.
//!
//! What a page's bytes depend on (for splicing pages): the first page
//! also writes the header (`pdf_open_document`, after the first page's
//! specials chose the version and the paper). A page's content stream is
//! written when the page ends; everything that goes into object streams
//! (resources dicts, annotations, …) is written when an object stream
//! fills (200 objects), which can be during any later page or at the end,
//! so object numbers and object-stream boundaries depend on the earlier
//! pages, and the page dictionaries and the page tree are only written at
//! the end. Fonts get their numbers at first use (`pdf_get_font_reference`)
//! and their subset tags in the order of the end call's font loop, which
//! is the order of first use.

use alloc::sync::Arc;

pub use crate::direct::Op;
use crate::dvi::{ScanSpecials, ScanSpecialsExt};
pub use crate::glyphrun::{ColorSpec, GlyphRun, GlyphSource};
use crate::io::Files;
pub use crate::obj::BatchDeflate;
use crate::obj::Deflate;
use crate::pdfdev::PdfRect;
use crate::pdfdoc::{PdfDevSetting, PdfEncSetting, PdfObjSetting, PdfSetting};
use crate::prelude::*;

/// How xdvipdfmx is run.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// `-o`: the PDF's name (hashed into the subset tags and the ID).
    pub pdf_filename: Option<Vec<u8>>,
    /// The DVI file's name (none: the XDV is piped in, as xelatex does).
    pub dvi_filename: Option<Vec<u8>>,
    /// The other command-line options (xelatex: `-q -E`).
    pub args: Vec<Vec<u8>>,
    /// `SOURCE_DATE_EPOCH`.
    pub source_date_epoch: Option<i64>,
    /// Without it, the time and the zone's offset (minutes) from UTC.
    pub now: i64,
    pub utc_offset_min: i32,
    /// libpaper's system paper name (none: `a4`; `dvipdfmx.cfg` sets
    /// `p a4` anyway).
    pub system_paper: Option<Vec<u8>>,
    /// Whether each page's [`PageOut::glyph_runs`] are made (a viewer's
    /// side output; the PDF is the same either way).
    pub glyph_runs: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            pdf_filename: None,
            dvi_filename: None,
            args: vec![b"-q".to_vec(), b"-E".to_vec()],
            source_date_epoch: None,
            now: 0,
            utc_offset_min: 0,
            system_paper: None,
            glyph_runs: false,
        }
    }
}

/// What a page wrote.
#[derive(Clone, Debug, Default)]
pub struct PageOut {
    /// The PDF bytes written during the call.
    pub pdf: Vec<u8>,
    /// The page's glyphs, as [`crate::glyphrun`] describes them (none
    /// unless [`Options::glyph_runs`]).
    pub glyph_runs: Vec<GlyphRun>,
}

/// A conversion in progress. It may move between threads (an engine's
/// link keeps one, and its snapshots, from one build to the next, run
/// on whichever thread links): the host's files and deflaters are
/// `Send + Sync`, the fonts' shared tables atomics.
pub struct Session {
    dpx: Box<Dpx>,
    argv: Vec<Vec<u8>>,
    /// The next page's number (0-based).
    page_no: i32,
    page_count: i32,
    /// Whether the document is open (its first page's specials read,
    /// `pdf_open_document` done).
    opened: bool,
    init_paper_width: f64,
    init_paper_height: f64,
}

impl Session {
    /// dvipdfmx.c's `main` up to `dvi_init` and the comment: the options,
    /// the config file, the preamble. Nothing is written yet, so a fatal
    /// error here leaves no output.
    pub fn new(
        options: Options,
        files: Arc<dyn Files>,
        deflate: Deflate,
        preamble: &[u8],
    ) -> Result<Self> {
        let mut dpx = Box::new(Dpx::new(Box::new(NoFiles), deflate));
        dpx.files = crate::ctx::FilesRef(files);
        let argv = Self::start(&mut dpx, &options)?;
        dpx.dvi.dvi_file = Some(MemFile::new(Arc::from(preamble), b"stdin"));
        dpx.dvi.peek_after_eop = false;
        let mag = dpx.session.mag;
        let dvi2pts = dpx.dvi_init(None, mag)?;
        if dvi2pts == 0.0 {
            crate::fatal!("dvi_init() failed!");
        }
        dpx.pdf_fontmaps_started();
        Ok(Session {
            dpx,
            argv,
            page_no: 0,
            page_count: 0,
            opened: false,
            init_paper_width: 0.0,
            init_paper_height: 0.0,
        })
    }

    /// A session for pages given as operations ([`Session::page_ops`]),
    /// not as an XDV: [`Session::new`] with XeTeX's preamble (`dvi_mag`,
    /// `comment`) given as it is, not read.
    pub fn direct(
        options: Options,
        files: Arc<dyn Files>,
        deflate: Deflate,
        dvi_mag: u32,
        comment: &[u8],
    ) -> Result<Self> {
        let mut dpx = Box::new(Dpx::new(Box::new(NoFiles), deflate));
        dpx.files = crate::ctx::FilesRef(files);
        let argv = Self::start(&mut dpx, &options)?;
        let mag = dpx.session.mag;
        let dvi2pts = dpx.dvi_init_direct(mag, dvi_mag, comment);
        if dvi2pts == 0.0 {
            crate::fatal!("dvi_init() failed!");
        }
        dpx.pdf_fontmaps_started();
        Ok(Session {
            dpx,
            argv,
            page_no: 0,
            page_count: 0,
            opened: false,
            init_paper_width: 0.0,
            init_paper_height: 0.0,
        })
    }

    /// `main` up to `dvi_init`: the options, the config file. The
    /// arguments.
    fn start(dpx: &mut Dpx, options: &Options) -> Result<Vec<Vec<u8>>> {
        dpx.session.source_date_epoch = options.source_date_epoch;
        dpx.session.now = options.now;
        dpx.session.utc_offset_min = options.utc_offset_min;
        dpx.session.system_paper_name = options.system_paper.clone();
        dpx.runs.on = options.glyph_runs;
        let mut argv = vec![b"xdvipdfmx".to_vec()];
        argv.extend(options.args.iter().cloned());
        if let Some(p) = &options.pdf_filename {
            argv.push(b"-o".to_vec());
            argv.push(p.clone());
        }
        // (C takes the DVI name from argv; dvi_init would add `.xdv` to
        // a name without a suffix: give it with one)
        dpx.dvi_filename = options.dvi_filename.clone();
        dpx.session_args_first_pass(&argv)?;
        dpx.session_system_default()?;
        dpx.pdf_init_fontmaps();
        dpx.read_config_file(crate::session::DPX_CONFIG_FILE)?;
        dpx.session.has_paper_option = 0;
        if dpx.dvi_filename.is_some() && dpx.pdf_filename.is_none() {
            dpx.session_set_default_pdf_filename();
        }
        Ok(argv)
    }

    /// The host's files from now on (a session kept between builds reads
    /// the document's files as they are now).
    pub fn set_files(&mut self, files: Arc<dyn Files>) {
        self.dpx.files = crate::ctx::FilesRef(files);
    }

    /// Page `page_no`'s specials scanned (and its fonts defined), from
    /// the XDV or from its operations.
    fn scan(d: &mut Dpx, page_no: i32, sp: &mut ScanSpecials, ops: Option<&[Op]>) -> Result<()> {
        match ops {
            Some(o) => d.dvi_scan_ops(page_no, sp, o),
            None => d.dvi_scan_specials(page_no, sp),
        }
    }

    /// The rest of `main` once the first page is in: its specials, the
    /// options again, `pdf_open_document`, `do_dvi_pages`' start.
    fn open(&mut self, ops: Option<&[Op]>) -> Result<()> {
        let d = &mut *self.dpx;
        let creator = d.dvi_comment();
        let mut sp = ScanSpecials {
            page_width: d.session.paper_width,
            page_height: d.session.paper_height,
            x_offset: d.session.x_offset,
            y_offset: d.session.y_offset,
            landscape: d.session.landscape_mode,
            ext: Some(ScanSpecialsExt {
                majorversion: d.session.pdf_version_major,
                minorversion: d.session.pdf_version_minor,
                do_enc: d.session.do_encryption,
                key_bits: d.session.key_bits,
                permission: d.session.permission,
                ..ScanSpecialsExt::default()
            }),
        };
        Self::scan(d, 0, &mut sp, ops)?;
        d.session.paper_width = sp.page_width;
        d.session.paper_height = sp.page_height;
        d.session.x_offset = sp.x_offset;
        d.session.y_offset = sp.y_offset;
        d.session.landscape_mode = sp.landscape;
        let ext = sp.ext.take().expect("ext");
        d.session.pdf_version_major = ext.majorversion;
        d.session.pdf_version_minor = ext.minorversion;
        d.session.do_encryption = ext.do_enc;
        d.session.key_bits = ext.key_bits;
        d.session.permission = ext.permission;
        if d.session.do_encryption != 0 {
            crate::fatal!("Encryption is not supported");
        }
        let argv = self.argv.clone();
        d.session_args_second_pass(&argv)?;
        if d.pdf_filename.as_deref() == Some(b"-") {
            d.pdf_filename = None;
        }
        let font_dpi = d.session.font_dpi;
        d.pdf_font_set_dpi(font_dpi)?;
        let (id1, id2) = if ext.has_id != 0 {
            (ext.id1, ext.id2)
        } else {
            let producer = d.producer_string();
            let (dvi, pdf) = (d.dvi_filename.clone(), d.pdf_filename.clone());
            let id = d.compute_id_string(Some(&producer), dvi.as_deref(), pdf.as_deref());
            (id, id)
        };
        if d.session.landscape_mode != 0 {
            core::mem::swap(&mut d.session.paper_width, &mut d.session.paper_height);
        }
        let s = &d.session;
        let settings = PdfSetting {
            ver_major: s.pdf_version_major,
            ver_minor: s.pdf_version_minor,
            media_width: s.paper_width,
            media_height: s.paper_height,
            annot_grow_amount: (s.annot_grow_x, s.annot_grow_y),
            outline_open_depth: s.bookmark_open,
            check_gotos: i32::from(s.opt_flags & crate::session::OPT_PDFDOC_NO_DEST_REMOVE == 0),
            enable_manual_thumb: s.enable_thumbnail,
            enable_encrypt: 0,
            encrypt: PdfEncSetting::default(),
            device: PdfDevSetting {
                dvi2pts: d.dvi.dvi2pts,
                precision: s.pdfdecimaldigits,
                ignore_colors: s.ignore_colors,
            },
            object: PdfObjSetting {
                enable_objstm: i32::from(s.opt_flags & crate::session::OPT_PDFOBJ_NO_OBJSTM == 0),
                enable_predictor: i32::from(
                    s.opt_flags & crate::session::OPT_PDFOBJ_NO_PREDICTOR == 0,
                ),
                compression_level: s.compression_level,
            },
        };
        let pdf_filename = d.pdf_filename.clone();
        d.pdf_open_document(
            pdf_filename.as_deref(),
            Some(&creator),
            &id1,
            &id2,
            settings,
        )?;
        if d.session.opt_flags & crate::session::OPT_CIDFONT_FIXEDPITCH != 0 {
            d.CIDFont_set_flags(crate::cid::CIDFONT_FORCE_FIXEDPITCH);
        }
        if d.session.opt_flags & crate::session::OPT_TPIC_TRANSPARENT_FILL != 0
            || d.session.translate_origin != 0
        {
            crate::fatal!("tpic and MetaPost options are not supported");
        }
        // (main: the `D` option's distiller, for EPS pictures)
        let filter_template = d.session.filter_template.clone();
        d.set_distiller_template(filter_template.as_deref());
        // do_dvi_pages
        d.spc_exec_at_begin_document()?;
        self.init_paper_width = d.session.paper_width;
        self.init_paper_height = d.session.paper_height;
        let mediabox = PdfRect {
            llx: 0.0,
            lly: 0.0,
            urx: d.session.paper_width,
            ury: d.session.paper_height,
        };
        d.pdf_doc_set_mediabox(0, &mediabox)?;
        self.opened = true;
        Ok(())
    }

    /// One page: `bytes` from after the previous page's `eop` (or the
    /// preamble) through this page's `eop`. After an `Err`, only
    /// [`Session::written`] is left to call.
    pub fn page(&mut self, bytes: &[u8]) -> Result<PageOut> {
        self.dpx.dvi.dvi_file = Some(MemFile::new(Arc::from(bytes), b"stdin"));
        self.page_from(None)
    }

    /// One page given as its operations (`bop` and `eop` not among
    /// them), in a session made by [`Session::direct`]: the bytes as
    /// [`Session::page`] gives them for the XDV page those operations
    /// stand for. After an `Err`, only [`Session::written`] is left to
    /// call.
    pub fn page_ops(&mut self, ops: &[Op]) -> Result<PageOut> {
        self.page_from(Some(ops))
    }

    /// [`crate::direct::PageState`] between pages: what the next page
    /// takes from the pages before it.
    ///
    /// # Errors
    /// None in practice.
    pub fn page_state(&self) -> Result<crate::direct::PageState> {
        self.dpx.page_state()
    }

    /// The values a page is given ([`crate::direct::PageState`]) set as
    /// `st` has them: a page written again ([`Session::reship`]) given
    /// them as the page first was, the last page's set back after it.
    pub fn set_page_state(&mut self, st: &crate::direct::PageState) {
        self.dpx.set_page_state(st);
    }

    /// [`Session::page_state`] as the page of `ops` (the next) finds it:
    /// the document opened first if it is the first page.
    ///
    /// # Errors
    /// The first page's: its specials', `pdf_open_document`'s.
    pub fn state_before(&mut self, ops: &[Op]) -> Result<crate::direct::PageState> {
        if !self.opened {
            self.open(Some(ops))?;
        }
        self.dpx.page_state()
    }

    /// What a page written again does with `special`
    /// ([`crate::specials::Again`]).
    ///
    /// # Errors
    /// The specials' parsers'.
    pub fn again(&mut self, special: &[u8]) -> Result<crate::specials::Again> {
        self.dpx.spc_again(special)
    }

    /// The name of the form `special` begins, if it begins one
    /// ([`crate::specials::Again`]: a page written again makes the form
    /// again under that name).
    ///
    /// # Errors
    /// The specials' parsers'.
    pub fn form_defined(&mut self, special: &[u8]) -> Result<Option<Vec<u8>>> {
        self.dpx.spc_form_defined(special)
    }

    /// The streams written from now on compressed fast (level 1), if
    /// they are compressed (the file's level, `-z`, is not 0).
    pub fn compress_fast(&mut self) {
        if self.dpx.o.compression_level > 0 {
            self.dpx.o.compression_level = 1;
        }
    }

    /// The label the next object would take (after [`Session::finish`]:
    /// the file's `/Size`).
    #[must_use]
    pub fn next_label(&self) -> u32 {
        self.dpx.o.next_label()
    }

    /// Whether a page of `ops` can be written again ([`Session::reship`]).
    ///
    /// # Errors
    /// The specials' parsers'.
    pub fn can_reship(&mut self, ops: &[Op]) -> Result<bool> {
        self.dpx.can_reship(ops)
    }

    /// Page `k` (0-based, one of the pages done) written again as `ops`,
    /// after the last page, into a file whose objects are numbered below
    /// `size` (its `/Size`): the page keeps its page object, its new
    /// objects are numbered from `size` on and written directly, a
    /// destination it defines replaces the old one, and its specials
    /// whose effect the document has already (an outline entry, the
    /// document's information, a named object) are not done again
    /// ([`crate::specials::Again`]); the end ([`Session::finish`]) numbers
    /// its objects as before, past the labels the pages written again
    /// took. The page is the one first written when its specials on the
    /// document are the same and it is given what it was given then
    /// ([`crate::direct::PageState`], [`Session::set_page_state`]): the
    /// caller's to check.
    ///
    /// # Errors
    /// A fatal error of xdvipdfmx's, a special that can't be done again.
    pub fn reship(&mut self, k: usize, ops: &[Op], size: u32) -> Result<PageOut> {
        let k32 = i32::try_from(k).unwrap_or(i32::MAX);
        if k32 > self.page_count {
            crate::fatal!("page {} written again, of {}", k + 1, self.page_count);
        }
        // (a page past the last: added, with a page object of its own)
        let added = k32 == self.page_count;
        let (count, no) = (self.page_count, self.page_no);
        let d = &mut *self.dpx;
        let entries = d.doc.pdoc.pages.num_entries;
        d.o.live_begin(size);
        // (the page's annotations and beads as the end would have written
        // them: dropped, the page makes them again)
        if let Some(e) = d.doc.pdoc.pages.entries.get_mut(k) {
            let (a, b) = (e.annots.take(), e.beads.take());
            d.o.release_opt(a)?;
            d.o.release_opt(b)?;
        }
        d.doc.pdoc.pages.num_entries = k;
        d.dvi.buffered_page = -1;
        d.doc.reship = true;
        self.page_count = k32;
        self.page_no = k32;
        let r = self.page_at(Some(ops), true);
        let d = &mut *self.dpx;
        d.o.live_end();
        d.doc.reship = false;
        if !added {
            d.doc.pdoc.pages.num_entries = entries;
            self.page_count = count;
            self.page_no = no;
        }
        r
    }

    /// The pages past the first `n` dropped (the document lost them):
    /// the end writes `n` pages.
    pub fn truncate(&mut self, n: usize) {
        let n32 = i32::try_from(n).unwrap_or(i32::MAX);
        if n32 < self.page_count {
            self.dpx.doc.pdoc.pages.num_entries = n;
            self.page_count = n32;
            self.page_no = n32;
        }
    }

    /// The outline made anew from `outlines`, the document's outline
    /// specials in order ([`crate::specials::Again::Outline`]), as the
    /// pages first made it: a page written again does not make its
    /// entries again, and where the document's outline specials are not
    /// the file's, the outline is made from all of them.
    ///
    /// # Errors
    /// A fatal error of a special's.
    pub fn outlines_again(&mut self, outlines: &[Vec<u8>]) -> Result<()> {
        let d = &mut *self.dpx;
        d.reset_bookmarks()?;
        d.pdfm.lowest_level = 255;
        for o in outlines {
            d.spc_exec_special(o, 0.0, 0.0, 1.0)?;
        }
        Ok(())
    }

    fn page_from(&mut self, ops: Option<&[Op]>) -> Result<PageOut> {
        self.page_at(ops, false)
    }

    fn page_at(&mut self, ops: Option<&[Op]>, again: bool) -> Result<PageOut> {
        if !self.opened && !again {
            self.open(ops)?;
        }
        let d = &mut *self.dpx;
        let page_no = self.page_no;
        let (mut page_width, mut page_height) = (d.session.paper_width, d.session.paper_height);
        let mut sp = ScanSpecials {
            page_width,
            page_height,
            x_offset: d.session.x_offset,
            y_offset: d.session.y_offset,
            landscape: d.session.landscape_mode,
            ext: None,
        };
        Self::scan(d, page_no, &mut sp, ops)?;
        let (mut w, mut h) = (sp.page_width, sp.page_height);
        if sp.landscape != d.session.landscape_mode {
            core::mem::swap(&mut w, &mut h);
            d.session.landscape_mode = sp.landscape;
        }
        if d.session.has_paper_option == 0 && (page_width != w || page_height != h) {
            page_width = w;
            page_height = h;
        }
        if d.session.x_offset != sp.x_offset || d.session.y_offset != sp.y_offset {
            d.session.x_offset = sp.x_offset;
            d.session.y_offset = sp.y_offset;
        }
        if page_width != self.init_paper_width || page_height != self.init_paper_height {
            let mediabox = PdfRect {
                llx: 0.0,
                lly: 0.0,
                urx: page_width,
                ury: page_height,
            };
            d.pdf_doc_set_mediabox((self.page_count + 1) as u32, &mediabox)?;
        }
        d.runs.page_begin();
        let (xo, yo) = (d.session.x_offset, d.session.y_offset);
        match ops {
            Some(o) => d.dvi_do_ops(o, page_height, xo, yo)?,
            None => d.dvi_do_page(page_height, xo, yo)?,
        }
        self.page_count += 1;
        self.page_no += 1;
        Ok(PageOut {
            pdf: d.o.take_output(),
            glyph_runs: core::mem::take(&mut d.runs.runs),
        })
    }

    /// The end: `do_dvi_pages`' end, `pdf_close_document` and the rest of
    /// `main`. The bytes written. After it (`Ok` or `Err`), only
    /// [`Session::written`] is left to call.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        self.finish_timed(&|| 0).map(|x| x.0)
    }

    /// [`Session::finish`], its steps timed by `clock` (each step's name
    /// and the clock's ticks; the streams' deflating, deferred to the
    /// end, in `flush`).
    ///
    /// # Errors
    /// As [`Session::finish`].
    pub fn finish_timed(
        &mut self,
        clock: &dyn Fn() -> u64,
    ) -> Result<(Vec<u8>, Vec<(&'static str, u64)>)> {
        self.finish_with(clock, crate::pdfdoc::EndMode::Plain)
    }

    /// [`Session::finish`], the fonts', colours' and resources' objects
    /// recorded: another session's [`Session::finish_replaying`] writes
    /// them again from the record where it stands as this one stood.
    ///
    /// # Errors
    /// As [`Session::finish`].
    pub fn finish_recorded(&mut self) -> Result<(Vec<u8>, crate::pdfdoc::EndRec)> {
        let mut rec = None;
        let (bytes, _) = self.finish_with(&|| 0, crate::pdfdoc::EndMode::Record(&mut rec))?;
        Ok((bytes, rec.expect("the end recorded")))
    }

    /// [`Session::finish_timed`], the fonts', colours' and resources'
    /// objects written from `rec` if what they depend on is the same as
    /// where it was recorded (the bytes as if made again); whether they
    /// were.
    ///
    /// # Errors
    /// As [`Session::finish`].
    pub fn finish_replaying(
        &mut self,
        clock: &dyn Fn() -> u64,
        rec: &crate::pdfdoc::EndRec,
    ) -> Result<(Vec<u8>, Vec<(&'static str, u64)>, bool)> {
        let mut done = false;
        let (bytes, times) =
            self.finish_with(clock, crate::pdfdoc::EndMode::Replay(rec, &mut done))?;
        Ok((bytes, times, done))
    }

    /// [`Session::finish`], the fonts', colours' and resources' objects
    /// written from `rec` if what they depend on is the same as where it
    /// was recorded, else written and recorded: the bytes, and the new
    /// record (none: replayed from `rec`).
    ///
    /// # Errors
    /// As [`Session::finish`].
    pub fn finish_again(
        &mut self,
        rec: &crate::pdfdoc::EndRec,
    ) -> Result<(Vec<u8>, Option<crate::pdfdoc::EndRec>)> {
        let mut new = None;
        let (bytes, _) = self.finish_with(&|| 0, crate::pdfdoc::EndMode::Again(rec, &mut new))?;
        Ok((bytes, new))
    }

    fn finish_with(
        &mut self,
        clock: &dyn Fn() -> u64,
        end: crate::pdfdoc::EndMode<'_>,
    ) -> Result<(Vec<u8>, Vec<(&'static str, u64)>)> {
        if self.page_count < 1 {
            crate::fatal!("No pages fall in range!");
        }
        let d = &mut *self.dpx;
        // (the streams of the end, the fonts' above all, compressed in
        // one batch if the host gave a batch deflater)
        d.o.defer_streams();
        let r = (|| {
            d.spc_exec_at_end_document()?;
            let times = d.pdf_close_document_timed(clock, end)?;
            d.pdf_close_fontmaps();
            d.dvi_close();
            Ok(times)
        })();
        match r {
            Ok(times) => Ok((d.o.take_output(), times)),
            Err(e) => {
                // (what was written, the pending streams in place)
                let _ = d.o.resolve_pending();
                Err(e)
            }
        }
    }

    /// Compresses the streams of [`Session::finish`] (the fonts', the
    /// last object streams) with `batch`, all at once, which the host
    /// may run in parallel; the bytes are the same as with the
    /// session's deflater alone.
    pub fn set_batch_deflate(&mut self, batch: BatchDeflate) {
        self.dpx.o.set_batch_deflate(batch);
    }

    /// The file's cross-reference section as [`Session::finish`] wrote
    /// it: each object's place, the trailer's entries (none before).
    #[must_use]
    pub fn xref_written(&self) -> Option<&crate::obj::XrefWritten> {
        self.dpx.o.xref_written.as_ref()
    }

    /// What was written but not yet taken: after an `Err`, the output
    /// file's rest as the fatal error left it (`pdf_error_cleanup` closes
    /// the file, which `error_cleanup` then does not remove).
    pub fn written(&mut self) -> Vec<u8> {
        self.dpx.o.take_output()
    }

    /// A whole XDV, as [`Session::new`], [`Session::page`] for each page
    /// and [`Session::finish`] do it. (On an `Err`, the bytes written
    /// before it are dropped: [`Session`] keeps them.)
    pub fn convert(
        options: Options,
        files: Arc<dyn Files>,
        deflate: Deflate,
        xdv: &[u8],
    ) -> Result<Vec<u8>> {
        let (pre, pages) = split_xdv(xdv);
        let mut s = Session::new(options, files, deflate, &xdv[..pre])?;
        let mut out = Vec::new();
        for (a, b) in pages {
            out.extend(s.page(&xdv[a..b])?.pdf);
        }
        out.extend(s.finish()?);
        Ok(out)
    }
}

/// No files: a session's files until the host's are put in.
struct NoFiles;

impl Files for NoFiles {
    fn find(&self, _: &[u8], _: crate::io::Format, _: &[u8]) -> Option<Vec<u8>> {
        None
    }
    fn read(&self, _: &[u8]) -> Option<Arc<[u8]>> {
        None
    }
}

const _: () = {
    const fn send<T: Send>() {}
    send::<Session>();
};

/// Conversions that start alike, as a watch's builds of a document do:
/// the start [`Session::new`] makes (the options, the config file, the
/// font maps it reads, the preamble) is kept, and each conversion goes on
/// from a copy of it ([`Session::snapshot`]) while the options and the
/// preamble are the same. The copies share the kept start's files and
/// deflater (the host's).
#[derive(Default)]
pub struct Starts {
    kept: Option<(Options, Vec<u8>, Session)>,
}

impl Starts {
    /// A session as `Session::new(options, files, deflate, preamble)`
    /// starts it: a copy of the kept start if it was made with the same
    /// options and preamble (`files` and `deflate` then unused), else a
    /// new start, kept.
    pub fn session(
        &mut self,
        options: Options,
        files: Arc<dyn Files>,
        deflate: Deflate,
        preamble: &[u8],
    ) -> Result<Session> {
        if let Some((o, p, s)) = &self.kept
            && *o == options
            && p.as_slice() == preamble
        {
            return Ok(s.snapshot());
        }
        self.kept = None;
        let s = Session::new(options.clone(), files, deflate, preamble)?;
        let copy = s.snapshot();
        self.kept = Some((options, preamble.to_vec(), s));
        Ok(copy)
    }
}

/// An XDV's preamble's end and each page's span (from after the previous
/// page through its `eop`); the postamble is left out, and so is a page
/// the bytes end in (the driver then stops where C's would: at the
/// preamble's or that page's end).
#[must_use]
pub fn split_xdv(x: &[u8]) -> (usize, Vec<(usize, usize)>) {
    use crate::dvi::*;
    let be = |p: usize, n: usize| -> Option<usize> {
        Some(
            x.get(p..p.checked_add(n)?)?
                .iter()
                .fold(0usize, |a, &b| (a << 8) | usize::from(b)),
        )
    };
    // pre i[1] num[4] den[4] mag[4] k[1] x[k]
    let pre = x
        .get(14)
        .map_or(x.len(), |&k| (15 + usize::from(k)).min(x.len()));
    let mut pages = Vec::new();
    let mut p = pre;
    let mut start = pre;
    // The next opcode's operands skipped: none at the end of the bytes.
    let mut step = |p: &mut usize| -> Option<bool> {
        let op = *x.get(*p)?;
        *p += 1;
        let skip = match op {
            0..=127
            | FNT_NUM_0..=FNT_NUM_63
            | NOP
            | PUSH
            | POP
            | W0
            | X0
            | Y0
            | Z0
            | BEGIN_REFLECT
            | END_REFLECT => 0,
            SET1..=SET4 => usize::from(op - SET1 + 1),
            PUT1..=PUT4 => usize::from(op - PUT1 + 1),
            RIGHT1..=RIGHT4 => usize::from(op - RIGHT1 + 1),
            W1..=W4 => usize::from(op - W1 + 1),
            X1..=X4 => usize::from(op - X1 + 1),
            DOWN1..=DOWN4 => usize::from(op - DOWN1 + 1),
            Y1..=Y4 => usize::from(op - Y1 + 1),
            Z1..=Z4 => usize::from(op - Z1 + 1),
            FNT1..=FNT4 => usize::from(op - FNT1 + 1),
            SET_RULE | PUT_RULE => 8,
            BOP => 44,
            EOP => {
                pages.push((start, *p));
                start = *p;
                0
            }
            XXX1..=XXX4 => {
                let n = usize::from(op - XXX1 + 1);
                n + be(*p, n)?
            }
            FNT_DEF1..=FNT_DEF4 => {
                let n = usize::from(op - FNT_DEF1 + 1) + 12;
                let (a, l) = (be(*p + n, 1)?, be(*p + n + 1, 1)?);
                n + 2 + a + l
            }
            XDV_NATIVE_FONT_DEF => {
                let flags = be(*p + 8, 2)? as u16;
                let len = be(*p + 10, 1)?;
                let extra = [
                    XDV_FLAG_COLORED,
                    XDV_FLAG_EXTEND,
                    XDV_FLAG_SLANT,
                    XDV_FLAG_EMBOLDEN,
                ]
                .iter()
                .filter(|&&f| flags & f != 0)
                .count();
                11 + len + 4 + 4 * extra
            }
            XDV_GLYPHS => 6 + be(*p + 4, 2)? * 10,
            XDV_TEXT_AND_GLYPHS => {
                let n = be(*p, 2)?;
                let q = 2 + n * 2 + 4;
                q + 2 + be(*p + q, 2)? * 10
            }
            PTEXDIR => 1,
            _ => return Some(false), // POST
        };
        *p += skip;
        Some(true)
    };
    while p < x.len() && step(&mut p) == Some(true) {}
    (pre, pages)
}

impl Session {
    /// Each font the pages so far used given the characters (and a CID
    /// font's vertical ones) `seen` keeps of the same font too (its name,
    /// file, index, kind and encoding), and `seen` given its own: a page's
    /// file of its own (a page streamed) embeds each font with every glyph
    /// the pages written before it used, the same subset for each page
    /// (its compression found made), not each page's own made and
    /// compressed again. A font shows the glyphs its page uses either way.
    pub fn widen_used(&mut self, seen: &mut alloc::collections::BTreeMap<Vec<u8>, Vec<u8>>) {
        for f in &self.dpx.font.fonts {
            if f.reference.is_none() {
                continue;
            }
            for (which, uc) in [(0u8, &f.usedchars), (1, &f.cid.usedchars_v)] {
                let Some(uc) = uc else {
                    continue;
                };
                let key = alloc::format!(
                    "{:?}",
                    (
                        which,
                        &f.ident,
                        &f.filename,
                        f.index,
                        f.subtype,
                        f.encoding_id
                    )
                )
                .into_bytes();
                let mut cur = uc.to_vec();
                let e = seen.entry(key).or_default();
                if e.len() < cur.len() {
                    e.resize(cur.len(), 0);
                }
                let mut more = false;
                for (a, b) in cur.iter_mut().zip(e.iter_mut()) {
                    more |= *b & !*a != 0;
                    *a |= *b;
                    *b = *a;
                }
                if more {
                    uc.store(&cur);
                }
            }
        }
    }

    /// What `from` read that this session would read alike, kept here
    /// for its snapshots: the glyph list's map ([`crate::agl::Read`]). A
    /// session its pages' files are snapshots of takes it from the first
    /// file's, so that each later one opens its document without reading
    /// the lists again.
    pub fn adopt_memos(&mut self, from: &Session) {
        if self.dpx.agl.read.0.is_none() {
            self.dpx.agl.read = from.dpx.agl.read.clone();
        }
    }

    /// A copy of the session as it is (between pages), to go on from
    /// later: the incremental link. A page that changed is done again
    /// from the snapshot taken before it, then the pages after it and the
    /// end (their object numbers follow from the pages before them); the
    /// pages before it keep their bytes. The copy shares only the host's
    /// files and deflater; the fonts' used-glyph tables (shared within a
    /// session, as C shares the pointers) are copied with their sharing.
    #[must_use]
    pub fn snapshot(&self) -> Session {
        let mut dpx = Box::new((*self.dpx).clone());
        let mut map: Vec<(*const crate::pdffont::Used, crate::pdffont::UsedChars)> = Vec::new();
        let mut fresh = |uc: &mut Option<crate::pdffont::UsedChars>| {
            if let Some(old) = uc.take() {
                let p = Arc::as_ptr(&old);
                let new = match map.iter().find(|(q, _)| *q == p) {
                    Some((_, n)) => n.clone(),
                    None => {
                        let n = crate::pdffont::Used::of(&old.to_vec());
                        map.push((p, n.clone()));
                        n
                    }
                };
                *uc = Some(new);
            }
        };
        for f in &mut dpx.font.fonts {
            fresh(&mut f.usedchars);
            fresh(&mut f.cid.usedchars_v);
        }
        for f in &mut dpx.dev.pdev.fonts {
            fresh(&mut f.used_chars);
        }
        Session {
            dpx,
            argv: self.argv.clone(),
            page_no: self.page_no,
            page_count: self.page_count,
            opened: self.opened,
            init_paper_width: self.init_paper_width,
            init_paper_height: self.init_paper_height,
        }
    }

    /// The number of pages done.
    #[must_use]
    pub fn pages_done(&self) -> i32 {
        self.page_no
    }

    /// Whether the glyphs each page marks used are recorded
    /// ([`Session::take_usage`]).
    pub fn record_usage(&mut self, on: bool) {
        let p = &mut self.dpx.dev.pdev.page_used;
        if on != p.is_some() {
            *p = on.then(Vec::new);
        }
    }

    /// The glyphs marked used since the last call (a page's), each once,
    /// in order ([`crate::pdfdev::usage_key`]).
    pub fn take_usage(&mut self) -> Vec<u64> {
        let mut x = self
            .dpx
            .dev
            .pdev
            .page_used
            .as_mut()
            .map(core::mem::take)
            .unwrap_or_default();
        x.sort_unstable();
        x.dedup();
        x
    }

    /// The glyphs of `rec` ([`Session::take_usage`]) marked used again.
    pub fn apply_usage(&mut self, rec: &[u64]) {
        let fonts = &self.dpx.dev.pdev.fonts;
        for &k in rec {
            let (fi, composite, code) = (
                (k >> 33) as usize,
                k & (1 << 32) != 0,
                (k & 0xffff_ffff) as u32,
            );
            if let Some(Some(uc)) = fonts.get(fi).map(|f| f.used_chars.as_ref()) {
                if composite {
                    uc.add2(code);
                } else {
                    uc.set(code as usize, 1);
                }
            }
        }
    }

    /// The fonts' used-glyph tables, in the order [`Session::snapshot`]
    /// takes them (a shared one as often as it is shared; none where a
    /// font has none).
    fn used_tables(&self) -> Vec<(UsedKey, Option<crate::pdffont::UsedChars>)> {
        let d = &*self.dpx;
        let mut out = Vec::new();
        for (i, f) in d.font.fonts.iter().enumerate() {
            out.push(((0, i, 0), f.usedchars.clone()));
            out.push(((0, i, 1), f.cid.usedchars_v.clone()));
        }
        for (i, f) in d.dev.pdev.fonts.iter().enumerate() {
            out.push(((1, i, 0), f.used_chars.clone()));
        }
        out
    }

    /// Whether the pages after this point are written as `base`'s are
    /// after the same point, `base` a session of the same document there
    /// whose pages before it went otherwise (an edit's): the same state,
    /// the bytes written so far aside ([`crate::obj::PdfOut`]'s
    /// equality; the glyphs used compared apart, given the end from this
    /// way's and the pages' after, [`Graft`]), and the values of objects
    /// that differ only those of objects `base`'s
    /// pages after the point left as they were (`post`, `base`'s state
    /// after its last page, and the grafts of each: the end writes such
    /// an object, with this way's value; a destination's place, an
    /// outline entry's title).
    /// Then the pages after are `base`'s, each object `delta` bytes
    /// further, and the end is the end of `base`'s session after them
    /// with this way's glyphs ([`Session::graft`] of the [`Graft`]); else
    /// `None`. `base`'s state is compared whole, every field of every
    /// part of xdvipdfmx's (its fonts, objects, resources, colours,
    /// annotations, outline, ...), so no part a page reads is missed.
    pub fn converged(
        &mut self,
        base: &Session,
        grafts: &[alloc::sync::Arc<Graft>],
        post: &Session,
        post_grafts: &[alloc::sync::Arc<Graft>],
    ) -> Option<Graft> {
        if (self.argv != base.argv)
            || (self.page_no, self.page_count, self.opened)
                != (base.page_no, base.page_count, base.opened)
            || (self.init_paper_width, self.init_paper_height)
                != (base.init_paper_width, base.init_paper_height)
        {
            return None;
        }
        let (mine, theirs) = (self.used_tables(), base.used_tables());
        if mine.len() != theirs.len() || mine.iter().zip(&theirs).any(|(a, b)| a.0 != b.0) {
            return None;
        }
        // (the glyphs used, compared apart: they are written at the end
        // only, and the graft gives the end this way's, [`Graft::used`])
        let mut used = Vec::new();
        let mut kept: Vec<Vec<u8>> = Vec::with_capacity(mine.len());
        for ((k, a), (_, b)) in mine.iter().zip(&theirs) {
            match (a, b) {
                (None, None) => kept.push(Vec::new()),
                (Some(a), Some(b)) => {
                    let x = a.to_vec();
                    if x.len() != b.to_vec().len() {
                        return None;
                    }
                    used.push((*k, x.clone()));
                    kept.push(x);
                }
                _ => return None,
            }
        }
        // (the rest compared with the glyphs set as `base`'s, then set back)
        for ((_, a), (_, b)) in mine.iter().zip(&theirs) {
            if let (Some(a), Some(b)) = (a, b) {
                a.store(&b.to_vec());
            }
        }
        let same = self.dpx.same_but_objects(&base.dpx);
        for ((_, a), x) in mine.iter().zip(&kept) {
            if let Some(a) = a {
                a.store(x);
            }
        }
        if !same {
            return None;
        }
        // (the objects whose values differ: each one the base's pages
        // after here left as it was here, to the end's state, which
        // writes it: the same pages after with this way's value)
        let over = |gs: &[alloc::sync::Arc<Graft>]| {
            let mut m = alloc::collections::BTreeMap::new();
            for g in gs {
                for (k, x) in &g.objects {
                    m.insert(*k, x.clone());
                }
            }
            m
        };
        let (at_over, post_over) = (over(grafts), over(post_grafts));
        let differ = self.dpx.o.objects_differing(&base.dpx.o, &at_over);
        let mut objects = Vec::with_capacity(differ.len());
        for k in differ {
            if base.dpx.o.kept(k, &at_over) != post.dpx.o.kept(k, &post_over) {
                return None;
            }
            objects.push((k, self.dpx.o.kept_slot(k)?));
        }
        // (where `base` stands and its objects' places, as its grafts made
        // them)
        let (mut xref, at) = base.dpx.o.places();
        let mut there = i64::try_from(at).unwrap_or(i64::MAX);
        for g in grafts {
            crate::obj::graft_xref(&mut xref, g.delta, &g.direct, &g.moved);
            there += g.delta;
        }
        let delta = i64::try_from(self.dpx.o.file_position).unwrap_or(i64::MAX) - there;
        Some(Graft {
            delta,
            direct: base.dpx.o.direct_labels(),
            moved: self.dpx.o.moved_from(&xref),
            used,
            from: self.page_no,
            after: alloc::sync::Arc::from(Vec::new()),
            objects,
        })
    }

    /// A session of the other way's made after the point `g` is from
    /// ([`Session::converged`]) made this way's: where it stands and the
    /// objects written directly since moved by the graft's bytes, the
    /// objects written before placed as this way placed them, and the
    /// glyphs this way used added.
    pub fn graft(&mut self, g: &Graft) {
        self.dpx.o.graft(g.delta, &g.direct, &g.moved);
        for (k, x) in &g.objects {
            self.dpx.o.set_kept(*k, x);
        }
        // (the glyphs: those of the fonts there as this way used them, and
        // those the pages after it used, up to here)
        let tables = self.used_tables();
        for (k, x) in &g.used {
            if let Some((_, Some(t))) = tables.iter().find(|t| t.0 == *k) {
                t.store(x);
            }
        }
        let n = usize::try_from(self.page_no - g.from).unwrap_or(0);
        for rec in g.after.iter().take(n) {
            self.apply_usage(rec);
        }
    }

    /// (observe) The objects whose values keep this state from being
    /// `base`'s ([`Session::converged`]): this one's, `base`'s here and
    /// `base`'s after its last page.
    pub fn moved_objects(&self, base: &Session, post: &Session) -> Vec<String> {
        let none = alloc::collections::BTreeMap::new();
        let short = |x: Option<&crate::obj::Slot>| {
            let s = alloc::format!("{x:?}");
            s.chars().take(700).collect::<String>()
        };
        self.dpx
            .o
            .objects_differing(&base.dpx.o, &none)
            .into_iter()
            .filter(|&k| base.dpx.o.kept(k, &none) != post.dpx.o.kept(k, &none))
            .map(|k| {
                alloc::format!(
                    "{k}: {}\n   base {}\n   post {}",
                    short(self.dpx.o.kept(k, &none)),
                    short(base.dpx.o.kept(k, &none)),
                    short(post.dpx.o.kept(k, &none))
                )
            })
            .collect()
    }

    /// The time `clock` gives each part of the state's comparison with
    /// `o`'s ([`Session::converged`]'s), by part.
    #[must_use]
    pub fn compare_timed(&self, o: &Session, clock: &dyn Fn() -> u64) -> Vec<(&'static str, u64)> {
        let (a, b) = (&*self.dpx, &*o.dpx);
        let mut out = Vec::new();
        macro_rules! time {
            ($($f:ident),*) => {
                $({
                    let t = clock();
                    let _ = core::hint::black_box(a.$f == b.$f);
                    out.push((stringify!($f), clock().saturating_sub(t)));
                })*
            };
        }
        time!(
            o,
            conf,
            dvi_filename,
            pdf_filename,
            dvi,
            dev,
            doc,
            draw,
            color,
            resource,
            font,
            fontmap,
            tfm,
            vf,
            agl,
            encoding,
            cmap,
            cid,
            ximage,
            spc,
            pdfm,
            xtx,
            misc,
            html,
            dvips,
            mpost,
            t1_char,
            cs_type2,
            session,
            runs
        );
        out
    }

    /// The time `clock` gives each part of the state's copy
    /// ([`Session::snapshot`]'s), by part (a diagnostic).
    #[must_use]
    pub fn clone_timed(&self, clock: &dyn Fn() -> u64) -> Vec<(&'static str, u64)> {
        let a = &*self.dpx;
        let mut out = Vec::new();
        macro_rules! time {
            ($($f:ident),*) => {
                $({
                    let t = clock();
                    let _ = core::hint::black_box(a.$f.clone());
                    out.push((stringify!($f), clock().saturating_sub(t)));
                })*
            };
        }
        time!(
            o,
            conf,
            dvi_filename,
            pdf_filename,
            dvi,
            dev,
            doc,
            draw,
            color,
            resource,
            font,
            fontmap,
            tfm,
            vf,
            agl,
            encoding,
            cmap,
            cid,
            ximage,
            spc,
            pdfm,
            xtx,
            misc,
            html,
            dvips,
            mpost,
            t1_char,
            cs_type2,
            session,
            runs
        );
        out
    }

    /// The parts of the state in which this session and `o` differ,
    /// named (a diagnostic of [`Session::converged`]).
    #[must_use]
    pub fn differs(&self, o: &Session) -> String {
        let (a, b) = (&*self.dpx, &*o.dpx);
        let mut out = Vec::new();
        macro_rules! cmp {
            ($($f:ident),*) => {
                $(if a.$f != b.$f { out.push(stringify!($f)); })*
            };
        }
        if let Some(w) = a.o.differs_first(&b.o) {
            out.push(w);
        }
        cmp!(
            conf,
            dvi_filename,
            pdf_filename,
            dvi,
            dev,
            doc,
            draw,
            color,
            resource,
            font,
            fontmap,
            tfm,
            vf,
            agl,
            encoding,
            cmap,
            cid,
            ximage,
            spc,
            pdfm,
            xtx,
            misc,
            html,
            dvips,
            mpost,
            t1_char,
            cs_type2,
            session,
            runs
        );
        if (self.page_no, self.page_count, self.opened) != (o.page_no, o.page_count, o.opened) {
            out.push("pages");
        }
        out.join(", ")
    }
}

/// A used-glyph table's place: the fonts' (0) or the device's (1) list,
/// the font's index there, which of its tables.
type UsedKey = (u8, usize, u8);

/// What a session that went another way to a page boundary and came to
/// the same state there, but for where it stands, changes in the
/// sessions the other way made after it ([`Session::converged`],
/// [`Session::graft`]).
#[derive(Clone, Debug)]
pub struct Graft {
    /// Bytes further on (negative: back).
    delta: i64,
    /// The objects the other way had written directly by then, a bit
    /// each.
    direct: Vec<u64>,
    /// Those of them this way placed elsewhere, with this way's entries.
    moved: Vec<(u32, crate::obj::XrefEntry)>,
    /// The glyphs of the fonts there as this way had used them, by
    /// used-glyph table ([`Session::used_tables`], by font: a session with
    /// more fonts after the point numbers the same tables alike).
    used: Vec<(UsedKey, Vec<u8>)>,
    /// The page the point is before, and the glyphs each page from there
    /// on used the other way ([`Session::take_usage`]): a session that
    /// many pages further has them too.
    from: i32,
    after: alloc::sync::Arc<[alloc::sync::Arc<[u64]>]>,
    /// The objects whose values this way gave otherwise, which no page
    /// after changed the other way: this way's values.
    objects: Vec<(u32, crate::obj::Kept)>,
}

impl Graft {
    /// Bytes further on (negative: back).
    #[must_use]
    pub fn delta(&self) -> i64 {
        self.delta
    }

    /// With the glyphs each page from the point on used the other way, in
    /// order ([`Session::take_usage`]).
    #[must_use]
    pub fn with_after(mut self, after: Vec<alloc::sync::Arc<[u64]>>) -> Graft {
        self.after = after.into();
        self
    }
}

impl Session {
    /// [`Session::written`].
    pub fn take_output(&mut self) -> Vec<u8> {
        self.dpx.o.take_output()
    }
}

#[cfg(test)]
mod tests {
    //! Corrupt input stops the run with an `Err` (C's `ERROR`) or C's
    //! warning, never a panic.

    use super::*;
    use alloc::string::ToString;

    /// The files by name, found as themselves.
    struct MemFiles(Vec<(&'static [u8], Vec<u8>)>);

    impl Files for MemFiles {
        fn find(&self, name: &[u8], _: crate::io::Format, _: &[u8]) -> Option<Vec<u8>> {
            self.0
                .iter()
                .any(|(n, _)| *n == name)
                .then(|| name.to_vec())
        }
        fn read(&self, path: &[u8]) -> Option<Arc<[u8]>> {
            self.0
                .iter()
                .find(|(n, _)| *n == path)
                .map(|(_, d)| Arc::from(d.as_slice()))
        }
    }

    /// An XDV preamble (`pre`, XDV id 7, TeX's units, no comment).
    fn preamble() -> Vec<u8> {
        let mut p = vec![crate::dvi::PRE, crate::dvi::XDV_ID];
        p.extend(25_400_000u32.to_be_bytes());
        p.extend(473_628_672u32.to_be_bytes());
        p.extend(1000u32.to_be_bytes());
        p.push(0);
        p
    }

    /// A page (`bop` .. `eop`) with one `\special`.
    fn page(special: &[u8]) -> Vec<u8> {
        let mut p = vec![crate::dvi::BOP];
        p.extend([0u8; 40]);
        p.extend((-1i32).to_be_bytes());
        p.push(crate::dvi::XXX4);
        p.extend(u32::try_from(special.len()).unwrap().to_be_bytes());
        p.extend_from_slice(special);
        p.push(crate::dvi::EOP);
        p
    }

    /// The fatal error of a one-page run, and the bytes written before
    /// it.
    fn run(
        special: &[u8],
        files: Vec<(&'static [u8], Vec<u8>)>,
    ) -> Result<Vec<u8>, (Fatal, Vec<u8>)> {
        let options = Options {
            source_date_epoch: Some(0),
            ..Options::default()
        };
        let deflate: Deflate = Box::new(|_, d: &[u8]| d.to_vec());
        let mut s = Session::new(options, Arc::new(MemFiles(files)), deflate, &preamble())
            .map_err(|e| (e, Vec::new()))?;
        let mut out = Vec::new();
        let r = s.page(&page(special)).map(|p| out.extend(p.pdf));
        match r.and_then(|()| s.finish()) {
            Ok(rest) => {
                out.extend(rest);
                Ok(out)
            }
            Err(e) => {
                out.extend(s.written());
                Err((e, out))
            }
        }
    }

    const PNG: &[u8] = include_bytes!("../../../../tests/e2e/png-rgb8.png");
    const JPEG: &[u8] = include_bytes!("../../../../tests/e2e/xpic-exif300.jpg");
    const PDF: &[u8] = include_bytes!("../../../../tests/e2e/xpic-three.pdf");

    const CMR10_TFM: &[u8] = include_bytes!("../../../fonts/tfm/tests/fixtures/cmr10.tfm");
    const CMR10_PFB: &[u8] = include_bytes!("../../pdf/tests/fixtures/cmr10.pfb");

    /// One page showing "A" in cmr10, and the PDF and the page's glyph
    /// runs with `glyph_runs` as given; the end's streams compressed in a
    /// batch (backwards, as a parallel host may) if `batch`.
    fn cmr10_page(glyph_runs: bool, batch: bool) -> (Vec<u8>, Vec<GlyphRun>, usize) {
        let (mut s, batched) = cmr10_session(glyph_runs, batch);
        let page = s
            .page(&cmr10_shows(b"A"))
            .unwrap_or_else(|e| panic!("page: {e}"));
        let mut pdf = page.pdf;
        pdf.extend(s.finish().unwrap_or_else(|e| panic!("finish: {e}")));
        (
            pdf,
            page.glyph_runs,
            batched.load(core::sync::atomic::Ordering::Relaxed),
        )
    }

    /// A page showing `chars` in cmr10.
    fn cmr10_shows(chars: &[u8]) -> Vec<u8> {
        // (the map line first: the font embedded from its Type 1 file)
        let mut p = page(b"pdf:mapline cmr10 CMR10 <cmr10.pfb");
        p.pop();
        p.extend([crate::dvi::FNT_DEF1, 0]);
        p.extend_from_slice(&CMR10_TFM[24..28]);
        p.extend(655_360u32.to_be_bytes());
        p.extend(655_360u32.to_be_bytes());
        p.extend([0, 5]);
        p.extend_from_slice(b"cmr10");
        p.push(crate::dvi::FNT_NUM_0);
        p.extend_from_slice(chars);
        p.push(crate::dvi::EOP);
        p
    }

    /// A session that finds cmr10's files, the end's streams compressed
    /// in a batch (backwards, as a parallel host may) if `batch`, and how
    /// many streams the batches had.
    fn cmr10_session(
        glyph_runs: bool,
        batch: bool,
    ) -> (Session, Arc<core::sync::atomic::AtomicUsize>) {
        /// cmr10's metrics and Type 1 program, whatever the suffix asked.
        struct Cmr10;
        impl Files for Cmr10 {
            fn find(&self, name: &[u8], f: crate::io::Format, _: &[u8]) -> Option<Vec<u8>> {
                use crate::io::Format;
                if !name.starts_with(b"cmr10") {
                    return None;
                }
                match f {
                    Format::Tfm => Some(b"cmr10.tfm".to_vec()),
                    Format::Type1 => Some(b"cmr10.pfb".to_vec()),
                    _ => None,
                }
            }
            fn read(&self, path: &[u8]) -> Option<Arc<[u8]>> {
                match path {
                    b"cmr10.tfm" => Some(Arc::from(CMR10_TFM)),
                    b"cmr10.pfb" => Some(Arc::from(CMR10_PFB)),
                    _ => None,
                }
            }
        }
        let files = Cmr10;
        let options = Options {
            source_date_epoch: Some(0),
            glyph_runs,
            ..Options::default()
        };
        let deflate: Deflate = Box::new(|l, d: &[u8]| phitex_codecs::deflate::compress(d, l));
        let mut s = Session::new(options, Arc::new(files), deflate, &preamble()).expect("starts");
        let batched = Arc::new(core::sync::atomic::AtomicUsize::new(0));
        if batch {
            let n = batched.clone();
            s.set_batch_deflate(Box::new(move |jobs: &[(i32, &[u8])]| {
                n.fetch_add(jobs.len(), core::sync::atomic::Ordering::Relaxed);
                let mut out: Vec<Vec<u8>> = jobs
                    .iter()
                    .rev()
                    .map(|&(l, d)| phitex_codecs::deflate::compress(d, l))
                    .collect();
                out.reverse();
                out
            }));
        }
        (s, batched)
    }

    /// The end's fonts, colours and resources written from another
    /// session's record are the bytes the session writes itself, when the
    /// pages left what they depend on the same; a page that used another
    /// character writes them whole, as without a record.
    #[test]
    fn end_replayed_from_a_record() {
        for batch in [false, true] {
            let (mut s, _) = cmr10_session(false, batch);
            s.page(&cmr10_shows(b"AB")).expect("page");
            let post = s.snapshot();
            let (whole, rec) = s.finish_recorded().expect("finish");
            // (another session from the same pages: replayed, the same)
            let mut t = post.snapshot();
            let (again, _, replayed) = t.finish_replaying(&|| 0, &rec).expect("finish");
            assert!(replayed, "batch {batch}: not replayed");
            assert!(again == whole, "batch {batch}: the replayed end differs");
            // (a page with a character the record's did not use: written whole)
            let mut u = post.snapshot();
            u.page(&cmr10_shows(b"C")).expect("page");
            let mut v = u.snapshot();
            let (got, _, replayed) = u.finish_replaying(&|| 0, &rec).expect("finish");
            assert!(
                !replayed,
                "batch {batch}: replayed with another character used"
            );
            let want = v.finish().expect("finish");
            assert!(got == want, "batch {batch}: the end written whole differs");
            // (a page with the same characters: replayed, as written whole)
            let mut u = post.snapshot();
            u.page(&cmr10_shows(b"BA")).expect("page");
            let mut v = u.snapshot();
            let (got, _, replayed) = u.finish_replaying(&|| 0, &rec).expect("finish");
            let want = v.finish().expect("finish");
            assert!(
                !replayed || got == want,
                "batch {batch}: a page more, the replayed end differs"
            );
        }
    }

    /// A fold that went another way through page 2 of 3 (other
    /// characters, one glyph no longer used and one new, a destination
    /// elsewhere on it) and came back to the base's state before page 3:
    /// the base's page 3 and its end grafted give the file the fold
    /// written to the end gives, byte for byte; a fold whose state differs
    /// there (a page more of objects) does not converge.
    #[test]
    fn a_converged_fold_writes_the_file_a_whole_fold_writes() {
        use crate::direct::Op;
        let font = || Op::FontDef {
            id: 0,
            checksum: u32::from_be_bytes(CMR10_TFM[24..28].try_into().unwrap()),
            size: 655_360,
            design_size: 655_360,
            name: b"cmr10".to_vec(),
        };
        let shows = |first: bool, chars: &[u8], dest: Option<u32>| {
            let mut ops = Vec::new();
            if first {
                ops.push(Op::Special(b"pdf:mapline cmr10 CMR10 <cmr10.pfb".to_vec()));
                ops.push(font());
            }
            ops.extend([Op::Push, Op::Font(0)]);
            ops.extend(chars.iter().map(|&c| Op::Set(i32::from(c))));
            if let Some(y) = dest {
                let sp = alloc::format!("pdf:dest (d) [@thispage /XYZ 0 {y} null]");
                ops.push(Op::Special(sp.into_bytes()));
            }
            // (a footer, as a page of TeX's ends: what the device's text
            // state is left at is the same)
            ops.extend([
                Op::Pop,
                Op::Push,
                Op::Down(30_000_000),
                Op::Font(0),
                Op::Set(57),
                Op::Pop,
            ]);
            ops
        };
        let (s0, _) = cmr10_session(false, false);
        let mut s = Session::direct(
            Options {
                source_date_epoch: Some(0),
                ..Options::default()
            },
            s0.dpx.files.0.clone(),
            Box::new(|l, d: &[u8]| phitex_codecs::deflate::compress(d, l)),
            1000,
            b"",
        )
        .expect("starts");
        s.record_usage(true);
        let base_pages = [
            shows(true, b"AB", None),
            shows(false, b"CDQ", Some(100)),
            shows(false, b"EF", None),
        ];
        let mut snaps = Vec::new();
        let mut usage = Vec::new();
        let mut chunks = Vec::new();
        for p in &base_pages {
            snaps.push(s.snapshot());
            chunks.push(s.page_ops(p).expect("page").pdf);
            usage.push(alloc::sync::Arc::<[u64]>::from(s.take_usage()));
        }
        let post = s.snapshot();
        for new in [
            shows(false, b"CDZ", Some(200)),
            shows(false, b"CD", Some(100)),
            shows(false, b"QQ", Some(300)),
        ] {
            // (the fold from page 2: its page, then the base's from page 3)
            let mut f = snaps[1].snapshot();
            let p2 = f.page_ops(&new).expect("page").pdf;
            let _ = f.take_usage();
            let g = f
                .converged(&snaps[2], &[], &post, &[])
                .unwrap_or_else(|| panic!("{new:?}: no graft: {}", f.differs(&snaps[2])));
            let g = g.with_after(usage[2..].to_vec());
            let mut end = post.snapshot();
            end.graft(&g);
            let mut kept = p2.clone();
            kept.extend_from_slice(&chunks[2]);
            kept.extend(end.finish().expect("finish"));
            // (the fold to the end)
            let mut whole = p2;
            whole.extend(f.page_ops(&base_pages[2]).expect("page").pdf);
            whole.extend(f.finish().expect("finish"));
            assert!(kept == whole, "{new:?}: the converged file differs");
        }
        // (a page more: another state, no graft)
        let mut f = snaps[1].snapshot();
        f.page_ops(&base_pages[1]).expect("page");
        f.page_ops(&shows(false, b"Q", None)).expect("page");
        assert!(f.converged(&snaps[2], &[], &post, &[]).is_none());
    }

    #[test]
    fn glyph_runs_only_when_asked() {
        let (pdf_on, runs_on, _) = cmr10_page(true, false);
        let (pdf_off, runs_off, _) = cmr10_page(false, false);
        assert_eq!(runs_on.len(), 1, "{runs_on:?}");
        assert!(
            matches!(&runs_on[0].source, GlyphSource::Type1 { glyph_name, .. } if glyph_name == b"A"),
            "{runs_on:?}"
        );
        assert!(runs_off.is_empty());
        assert!(pdf_on == pdf_off, "the PDF does not depend on the runs");
    }

    #[test]
    fn batch_deflate_same_bytes() {
        let (one, _, _) = cmr10_page(false, false);
        let (batch, _, n) = cmr10_page(false, true);
        assert!(one == batch, "the batch's PDF differs");
        // (the font program and the last object stream, at least)
        assert!(n >= 2, "{n} streams in the batch");
    }

    #[test]
    fn truncated_xdv() {
        let mut xdv = preamble();
        xdv.extend(page(b"pdf:literal 0 g"));
        for n in 0..xdv.len() {
            let options = Options::default();
            let deflate: Deflate = Box::new(|_, d: &[u8]| d.to_vec());
            let r = Session::convert(options, Arc::new(MemFiles(Vec::new())), deflate, &xdv[..n]);
            // (no page: "No pages fall in range!"; no preamble: dvi_init's)
            assert!(r.is_err(), "{n}");
        }
    }

    #[test]
    fn whole_images() {
        for (name, data) in [(&b"a.png"[..], PNG), (b"a.jpg", JPEG), (b"a.pdf", PDF)] {
            let mut s = b"pdf:image (".to_vec();
            s.extend_from_slice(name);
            s.push(b')');
            let pdf = run(&s, vec![(name, data.to_vec())]).expect("converts");
            assert!(pdf.starts_with(b"%PDF-1.5\n") && pdf.ends_with(b"%%EOF\n"));
        }
    }

    #[test]
    fn truncated_png() {
        let (e, out) = run(
            b"pdf:image (a.png)",
            vec![(b"a.png", PNG[..PNG.len() / 2].to_vec())],
        )
        .expect_err("fatal");
        assert_eq!(e.message, "libpng error: Read Error");
        assert_eq!(e.to_string(), "xdvipdfmx:fatal: libpng error: Read Error");
        // the header, written when the first page began
        assert!(out.starts_with(b"%PDF-1.5\n"));
    }

    #[test]
    fn truncated_jpeg() {
        let (e, _) =
            run(b"pdf:image (a.jpg)", vec![(b"a.jpg", JPEG[..40].to_vec())]).expect_err("fatal");
        assert_eq!(e.message, "Image inclusion failed for \"a.jpg\"");
    }

    #[test]
    fn bad_pdf_xref() {
        // the xref's first entry no longer a number: no object is found
        let at = PDF.windows(4).position(|w| w == b"xref").unwrap() + 5;
        let mut bad = PDF.to_vec();
        bad[at..at + 3].copy_from_slice(b"x y");
        let (e, _) = run(b"pdf:image (a.pdf)", vec![(b"a.pdf", bad)]).expect_err("fatal");
        assert_eq!(e.message, "Image inclusion failed for \"a.pdf\" (page=1).");
    }

    #[test]
    fn page_out_of_range() {
        let (e, _) =
            run(b"pdf:image page 9 (a.pdf)", vec![(b"a.pdf", PDF.to_vec())]).expect_err("fatal");
        assert_eq!(e.message, "Image inclusion failed for \"a.pdf\" (page=9).");
    }

    #[test]
    fn malformed_pdf_specials() {
        // C's warnings: the special is skipped, the run goes on
        for s in [
            &b"pdf:put @nothing << /A 1 >>"[..],
            b"pdf:obj @a << /A [1 2",
            b"pdf:literal",
            b"pdf:bcolor [1 0",
            b"pdf:image",
            b"pdf:dest (x) [@thispage /XYZ",
            b"pdf:ann width 1x << >>",
        ] {
            run(s, Vec::new()).unwrap_or_else(|(e, _)| panic!("{s:?}: {e}"));
        }
        // C's ERRORs
        let (e, _) = run(b"pdf:bxobj @x width 1pt height 1pt", Vec::new()).expect_err("fatal");
        assert_eq!(e.message, "A pending form XObject at the end of page.");
        let (e, _) = run(b"pdf:bc /Pattern @nope", Vec::new()).expect_err("fatal");
        assert_eq!(e.message, "pdf_link_obj(): passed invalid object.");
        let (e, _) = run(b"pdf:obj @z [@prevpage]", Vec::new()).expect_err("fatal");
        assert_eq!(
            e.message,
            "Reference to previous page, but no pages have been completed yet."
        );
    }
}
