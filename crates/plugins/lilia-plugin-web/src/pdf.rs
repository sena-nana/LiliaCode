//! Bounded PDF text extraction shared by `web_fetch` and local attachment readers.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Encoding, LoadOptions, Object, ObjectId};

/// Upper bound on the bytes all streams of one document may decompress to per phase
/// (object streams while loading, page content while extracting).
const MAX_TOTAL_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
const MAX_STREAM_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
const MAX_FONT_STREAM_BYTES: usize = 2 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_FONT_WIDTH_ENTRIES: usize = 1 << 17;
const MAX_FORM_DEPTH: usize = 4;
const EXTRACTION_DEADLINE: Duration = Duration::from_secs(20);
/// The parser recurses on nested objects, so it runs on a stack independent of the caller's.
const EXTRACTION_STACK_BYTES: usize = 16 * 1024 * 1024;

/// Gap between two runs, in ems, from which they are treated as separate words.
const WORD_GAP_EM: f64 = 0.15;

thread_local! {
    static LOAD_BUDGET: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PdfText {
    pub title: Option<String>,
    pub text: String,
    /// Set when a size or time limit stopped extraction before the end of the document.
    pub truncated: bool,
}

/// Extracts the document title and page text from PDF `bytes`.
///
/// Damaged, password-protected or image-only documents yield empty text; parser panics are
/// contained and decompressed data, output size and run time are bounded.
pub fn extract_pdf_text(bytes: &[u8]) -> (Option<String>, String) {
    let extracted = extract_pdf(bytes);
    (extracted.title, extracted.text)
}

pub(crate) fn extract_pdf(bytes: &[u8]) -> PdfText {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("lilia-pdf-extract".into())
            .stack_size(EXTRACTION_STACK_BYTES)
            .spawn_scoped(scope, || extract_on_current_thread(bytes))
            .ok()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default()
    })
}

fn extract_on_current_thread(bytes: &[u8]) -> PdfText {
    LOAD_BUDGET.set(MAX_TOTAL_DECOMPRESSED_BYTES);
    let options = LoadOptions {
        filter: Some(charge_object_stream),
        max_decompressed_size: Some(MAX_STREAM_DECOMPRESSED_BYTES),
        ..LoadOptions::default()
    };
    let Ok(document) = Document::load_mem_with_options(bytes, options) else {
        return PdfText::default();
    };
    let title = document_title(&document);
    let mut extractor = TextExtractor {
        document: &document,
        fonts: HashMap::new(),
        text: String::new(),
        budget: MAX_TOTAL_DECOMPRESSED_BYTES,
        deadline: Instant::now() + EXTRACTION_DEADLINE,
        truncated: LOAD_BUDGET.get() == 0,
        last_end: None,
    };
    for page_id in document.page_iter() {
        if extractor.exhausted() {
            extractor.truncated = true;
            break;
        }
        extractor.extract_page(page_id);
    }
    PdfText {
        title,
        text: tidy_text(&extractor.text),
        truncated: extractor.truncated,
    }
}

/// Load filter that drops object streams once their combined decompressed size exceeds the budget.
fn charge_object_stream(id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
    if let Object::Stream(stream) = object
        && stream.dict.has_type(b"ObjStm")
    {
        let remaining = LOAD_BUDGET.get();
        match stream.get_plain_content_with_limit(remaining.min(MAX_STREAM_DECOMPRESSED_BYTES)) {
            Ok(content) => LOAD_BUDGET.set(remaining.saturating_sub(content.len().max(1))),
            Err(lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                ..
            })) => {
                LOAD_BUDGET.set(0);
                return None;
            }
            Err(_) => return None,
        }
    }
    // The loader keeps reading `object` after the filter returns, so it must stay intact.
    Some((id, object.clone()))
}

fn document_title(document: &Document) -> Option<String> {
    let info = document
        .trailer
        .get_deref(b"Info", document)
        .ok()?
        .as_dict()
        .ok()?;
    let title = lopdf::decode_text_string(info.get_deref(b"Title", document).ok()?).ok()?;
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    (!title.is_empty()).then_some(title)
}

fn tidy_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut blank_pending = false;
    for line in raw.lines() {
        let mut words = line.split_whitespace();
        let Some(first) = words.next() else {
            blank_pending = !out.is_empty();
            continue;
        };
        if !out.is_empty() {
            out.push_str(if blank_pending { "\n\n" } else { "\n" });
        }
        blank_pending = false;
        out.push_str(first);
        for word in words {
            out.push(' ');
            out.push_str(word);
        }
    }
    out
}

enum GlyphWidths {
    Simple {
        first: usize,
        widths: Vec<f64>,
    },
    Cid {
        widths: HashMap<u16, f64>,
        default: f64,
    },
    Unknown,
}

struct Font<'a> {
    encoding: Option<Encoding<'a>>,
    widths: GlyphWidths,
}

impl<'a> Font<'a> {
    fn load(dict: &'a Dictionary, document: &'a Document) -> Self {
        Self {
            encoding: dict
                .get_font_encoding_with_limit(document, MAX_FONT_STREAM_BYTES)
                .ok(),
            widths: glyph_widths(dict, document),
        }
    }

    /// Advance of `bytes` in text space: glyph widths in ems, character count and space count.
    fn measure(&self, bytes: &[u8]) -> (f64, usize, usize) {
        let spaces = bytes.iter().filter(|byte| **byte == b' ').count();
        match &self.widths {
            GlyphWidths::Simple { first, widths } => {
                let total: f64 = bytes
                    .iter()
                    .map(|byte| {
                        usize::from(*byte)
                            .checked_sub(*first)
                            .and_then(|index| widths.get(index))
                            .copied()
                            .unwrap_or(500.0)
                    })
                    .sum();
                (total / 1000.0, bytes.len(), spaces)
            }
            GlyphWidths::Cid { widths, default } => {
                let (codes, _) = bytes.as_chunks::<2>();
                let total: f64 = codes
                    .iter()
                    .map(|code| {
                        widths
                            .get(&u16::from_be_bytes(*code))
                            .copied()
                            .unwrap_or(*default)
                    })
                    .sum();
                (total / 1000.0, codes.len(), 0)
            }
            GlyphWidths::Unknown => (bytes.len() as f64 * 0.5, bytes.len(), spaces),
        }
    }
}

fn number(object: &Object) -> Option<f64> {
    object.as_float_f64().ok().filter(|value| value.is_finite())
}

fn is_subtype(dict: &Dictionary, subtype: &[u8]) -> bool {
    dict.get(b"Subtype")
        .and_then(Object::as_name)
        .is_ok_and(|name| name == subtype)
}

fn glyph_widths(font: &Dictionary, document: &Document) -> GlyphWidths {
    let resolve = |object| document.dereference(object).ok().map(|(_, value)| value);
    let array = |dict: &Dictionary, key: &[u8]| {
        dict.get_deref(key, document)
            .and_then(Object::as_array)
            .cloned()
            .ok()
    };
    if let Some(descendants) = array(font, b"DescendantFonts") {
        let Some(descendant) = descendants
            .first()
            .and_then(resolve)
            .and_then(|object| object.as_dict().ok())
        else {
            return GlyphWidths::Unknown;
        };
        let default = descendant
            .get_deref(b"DW", document)
            .ok()
            .and_then(number)
            .unwrap_or(1000.0);
        let entries = array(descendant, b"W").unwrap_or_default();
        let mut widths = HashMap::new();
        let mut index = 0;
        while index + 1 < entries.len() && widths.len() < MAX_FONT_WIDTH_ENTRIES {
            let code = |at: usize| {
                entries
                    .get(at)
                    .and_then(resolve)
                    .and_then(number)
                    .map(|value| value as u16)
            };
            let Some(first) = code(index) else { break };
            if let Some(list) = resolve(&entries[index + 1]).and_then(|o| o.as_array().ok()) {
                for (cid, width) in (first..=u16::MAX).zip(list) {
                    if let Some(width) = resolve(width).and_then(number) {
                        widths.insert(cid, width);
                    }
                }
                index += 2;
            } else {
                let last = code(index + 1);
                let width = entries.get(index + 2).and_then(resolve).and_then(number);
                let (Some(last), Some(width)) = (last, width) else {
                    break;
                };
                widths.extend((first..=last).map(|cid| (cid, width)));
                index += 3;
            }
        }
        return GlyphWidths::Cid { widths, default };
    }
    // Type 3 widths use the font's own glyph space rather than thousandths of an em.
    if is_subtype(font, b"Type3") {
        return GlyphWidths::Unknown;
    }
    let Some(widths) = array(font, b"Widths") else {
        return GlyphWidths::Unknown;
    };
    GlyphWidths::Simple {
        first: font
            .get_deref(b"FirstChar", document)
            .and_then(Object::as_i64)
            .ok()
            .and_then(|first| usize::try_from(first).ok())
            .unwrap_or(0),
        widths: widths
            .iter()
            .map(|width| resolve(width).and_then(number).unwrap_or(500.0))
            .collect(),
    }
}

/// PDF transformation matrix `[a b c d e f]`.
type Matrix = [f64; 6];
const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn multiply(m: Matrix, n: Matrix) -> Matrix {
    [
        m[0] * n[0] + m[1] * n[2],
        m[0] * n[1] + m[1] * n[3],
        m[2] * n[0] + m[3] * n[2],
        m[2] * n[1] + m[3] * n[3],
        m[4] * n[0] + m[5] * n[2] + n[4],
        m[4] * n[1] + m[5] * n[3] + n[5],
    ]
}

/// Moves the origin of `m` by an offset given in its own coordinate system.
fn translate(m: Matrix, tx: f64, ty: f64) -> Matrix {
    multiply([1.0, 0.0, 0.0, 1.0, tx, ty], m)
}

#[derive(Clone)]
struct TextState<'a> {
    ctm: Matrix,
    font: Option<Rc<Font<'a>>>,
    size: f64,
    leading: f64,
    char_space: f64,
    word_space: f64,
}

struct TextExtractor<'a> {
    document: &'a Document,
    /// Keyed by the address of the font dictionary, which the loaded document keeps in place.
    fonts: HashMap<*const Dictionary, Rc<Font<'a>>>,
    text: String,
    budget: usize,
    deadline: Instant,
    truncated: bool,
    /// Device-space end of the last shown run.
    last_end: Option<(f64, f64)>,
}

impl<'a> TextExtractor<'a> {
    fn exhausted(&self) -> bool {
        self.budget == 0 || self.text.len() >= MAX_TEXT_BYTES || Instant::now() >= self.deadline
    }

    fn extract_page(&mut self, page_id: ObjectId) {
        if !self.text.is_empty() {
            self.text.push_str("\n\n");
        }
        self.last_end = None;
        let limit = self.budget.min(MAX_STREAM_DECOMPRESSED_BYTES);
        let content = match self.document.get_page_content_with_limit(page_id, limit) {
            Ok(content) => content,
            Err(_) => {
                self.truncated = true;
                self.budget = self.budget.saturating_sub(limit);
                return;
            }
        };
        self.budget = self.budget.saturating_sub(content.len());
        let mut resources: Vec<&'a Dictionary> = Vec::new();
        if let Ok((inline, referenced)) = self.document.get_page_resources(page_id) {
            resources.extend(inline);
            resources.extend(
                referenced
                    .into_iter()
                    .filter_map(|id| self.document.get_dictionary(id).ok()),
            );
        }
        self.run_content(&content, &resources, IDENTITY, &mut HashSet::new());
    }

    fn resource(
        &self,
        resources: &[&'a Dictionary],
        category: &[u8],
        name: &[u8],
    ) -> Option<&'a Object> {
        resources.iter().find_map(|dict| {
            dict.get_deref(category, self.document)
                .and_then(Object::as_dict)
                .and_then(|entries| entries.get_deref(name, self.document))
                .ok()
        })
    }

    fn font(&mut self, resources: &[&'a Dictionary], name: &[u8]) -> Option<Rc<Font<'a>>> {
        let dict = self.resource(resources, b"Font", name)?.as_dict().ok()?;
        let document = self.document;
        Some(Rc::clone(
            self.fonts
                .entry(std::ptr::from_ref(dict))
                .or_insert_with(|| Rc::new(Font::load(dict, document))),
        ))
    }

    fn run_content(
        &mut self,
        content: &[u8],
        resources: &[&'a Dictionary],
        base: Matrix,
        active_forms: &mut HashSet<*const Object>,
    ) {
        let mut state = TextState {
            ctm: base,
            font: None,
            size: 0.0,
            leading: 0.0,
            char_space: 0.0,
            word_space: 0.0,
        };
        let mut saved = Vec::new();
        let mut line = IDENTITY;
        let mut cursor = IDENTITY;
        for (index, operation) in Content::decode_iter(content).enumerate() {
            let Ok(Operation { operator, operands }) = operation else {
                break;
            };
            if index % 256 == 0 && self.exhausted() {
                self.truncated = true;
                break;
            }
            let num = |at: usize| operands.get(at).and_then(number).unwrap_or(0.0);
            let matrix = || [num(0), num(1), num(2), num(3), num(4), num(5)];
            match operator.as_str() {
                "q" if saved.len() < 256 => saved.push(state.clone()),
                "Q" => {
                    if let Some(previous) = saved.pop() {
                        state = previous;
                    }
                }
                "cm" => state.ctm = multiply(matrix(), state.ctm),
                "BT" => {
                    line = IDENTITY;
                    cursor = IDENTITY;
                }
                "Tf" => {
                    state.font = operands
                        .first()
                        .and_then(|name| name.as_name().ok())
                        .and_then(|name| self.font(resources, name));
                    state.size = num(1);
                }
                "TL" => state.leading = num(0),
                "Tc" => state.char_space = num(0),
                "Tw" => state.word_space = num(0),
                "Td" => {
                    line = translate(line, num(0), num(1));
                    cursor = line;
                }
                "TD" => {
                    state.leading = -num(1);
                    line = translate(line, num(0), num(1));
                    cursor = line;
                }
                "T*" => {
                    line = translate(line, 0.0, -state.leading);
                    cursor = line;
                }
                "Tm" => {
                    line = matrix();
                    cursor = line;
                }
                "Tj" => self.show(&state, &mut cursor, &operands),
                "TJ" => {
                    if let Some(items) = operands.first().and_then(|items| items.as_array().ok()) {
                        self.show(&state, &mut cursor, items);
                    }
                }
                "'" => {
                    line = translate(line, 0.0, -state.leading);
                    cursor = line;
                    self.show(&state, &mut cursor, &operands);
                }
                "\"" => {
                    state.word_space = num(0);
                    state.char_space = num(1);
                    line = translate(line, 0.0, -state.leading);
                    cursor = line;
                    self.show(&state, &mut cursor, operands.get(2..).unwrap_or_default());
                }
                "Do" => {
                    if let Some(form) = operands
                        .first()
                        .and_then(|name| name.as_name().ok())
                        .and_then(|name| self.resource(resources, b"XObject", name))
                    {
                        self.run_form(form, resources, state.ctm, active_forms);
                    }
                }
                _ => {}
            }
        }
    }

    fn run_form(
        &mut self,
        form: &'a Object,
        inherited: &[&'a Dictionary],
        ctm: Matrix,
        active_forms: &mut HashSet<*const Object>,
    ) {
        let Ok(stream) = form.as_stream() else { return };
        if !is_subtype(&stream.dict, b"Form")
            || active_forms.len() >= MAX_FORM_DEPTH
            || !active_forms.insert(std::ptr::from_ref(form))
        {
            return;
        }
        let limit = self.budget.min(MAX_STREAM_DECOMPRESSED_BYTES);
        if let Ok(content) = stream.get_plain_content_with_limit(limit) {
            self.budget = self.budget.saturating_sub(content.len().max(1));
            let own = stream
                .dict
                .get_deref(b"Resources", self.document)
                .and_then(Object::as_dict)
                .ok();
            let mut form_matrix = IDENTITY;
            if let Ok(values) = stream
                .dict
                .get_deref(b"Matrix", self.document)
                .and_then(Object::as_array)
                && values.len() == 6
            {
                for (slot, value) in form_matrix.iter_mut().zip(values) {
                    *slot = number(value).unwrap_or(0.0);
                }
            }
            let resources = own.map_or_else(|| inherited.to_vec(), |own| vec![own]);
            self.run_content(
                &content,
                &resources,
                multiply(form_matrix, ctm),
                active_forms,
            );
        } else {
            self.truncated = true;
        }
        active_forms.remove(&std::ptr::from_ref(form));
    }

    fn show(&mut self, state: &TextState<'a>, cursor: &mut Matrix, items: &[Object]) {
        let Some(font) = state.font.as_deref() else {
            return;
        };
        for item in items {
            if let Object::String(bytes, _) = item {
                let decoded = font
                    .encoding
                    .as_ref()
                    .and_then(|encoding| encoding.bytes_to_string(bytes).ok())
                    .unwrap_or_default();
                if !decoded.is_empty() {
                    self.break_before_run(multiply(*cursor, state.ctm), state.size);
                    self.text.push_str(&decoded);
                }
                let (ems, chars, spaces) = font.measure(bytes);
                let advance = ems * state.size
                    + chars as f64 * state.char_space
                    + spaces as f64 * state.word_space;
                *cursor = translate(*cursor, advance, 0.0);
                if !decoded.is_empty() {
                    let end = multiply(*cursor, state.ctm);
                    self.last_end = Some((end[4], end[5]));
                }
            } else if let Some(adjustment) = number(item) {
                let shift = -adjustment / 1000.0 * state.size;
                *cursor = translate(*cursor, shift, 0.0);
            }
            if self.text.len() >= MAX_TEXT_BYTES {
                self.truncated = true;
                return;
            }
        }
    }

    /// Separates the next run from the previous one by comparing their page positions, since
    /// producers split words into runs and encode word gaps as plain offsets.
    fn break_before_run(&mut self, start: Matrix, size: f64) {
        let Some((end_x, end_y)) = self.last_end else {
            return;
        };
        let em = (size * start[0].hypot(start[1])).abs().max(f64::EPSILON);
        let (gap, drop) = (start[4] - end_x, start[5] - end_y);
        if drop.abs() > em * 0.5 {
            self.text.push('\n');
        } else if gap > em * WORD_GAP_EM || gap < -em {
            self.text.push(' ');
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use lopdf::{Dictionary, Document, Object, SaveOptions, Stream, StringFormat, dictionary};

    use super::*;

    const TO_UNICODE: &str = "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
        /CMapName /Test def\n/CMapType 2 def\n\
        1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n\
        2 beginbfchar\n<0001> <4F60>\n<0002> <597D>\nendbfchar\n\
        endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n";

    /// Builds a document with one Flate-compressed content stream per page, a plain font `/F1`
    /// and a composite font `/F2` that is only readable through its ToUnicode CMap.
    pub(crate) fn compressed_pdf(title: &str, pages: &[Vec<u8>], object_streams: bool) -> Vec<u8> {
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let simple = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier",
            "Encoding" => "WinAnsiEncoding", "FirstChar" => 0,
            "Widths" => vec![Object::from(600); 256],
        });
        let to_unicode = document.add_object(flate(TO_UNICODE.as_bytes().to_vec()));
        let descendant = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "Test", "DW" => 1000,
        });
        let composite = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "Test",
            "Encoding" => "Identity-H", "ToUnicode" => to_unicode,
            "DescendantFonts" => vec![Object::from(descendant)],
        });
        let kids: Vec<Object> = pages
            .iter()
            .map(|content| {
                let content = document.add_object(flate(content.clone()));
                document
                    .add_object(dictionary! {
                        "Type" => "Page", "Parent" => pages_id, "Contents" => content,
                        "Resources" => dictionary! {
                            "Font" => dictionary! { "F1" => simple, "F2" => composite },
                        },
                    })
                    .into()
            })
            .collect();
        document.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids },
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        let info = document.add_object(dictionary! {
            "Title" => Object::String(title.as_bytes().to_vec(), StringFormat::Literal),
        });
        document.trailer.set("Root", catalog);
        document.trailer.set("Info", info);
        let mut out = Vec::new();
        let options = SaveOptions::builder()
            .use_object_streams(object_streams)
            .use_xref_streams(object_streams)
            .build();
        document
            .save_with_options(&mut out, options)
            .expect("save pdf");
        out
    }

    fn flate(content: Vec<u8>) -> Stream {
        let mut stream = Stream::new(Dictionary::new(), content);
        stream.compress().expect("compress stream");
        stream
    }

    #[test]
    fn reads_flate_pages_object_streams_and_to_unicode_fonts() {
        let pages = [
            b"BT /F1 10 Tf 72 700 Td (Hel) Tj ET BT /F1 10 Tf 90 700 Td (lo) Tj 18 0 Td (world) Tj \
              0 -14 Td [(Second)-600(li)20(ne)] TJ ET                                         "
                .to_vec(),
            b"BT /F2 12 Tf 72 700 Td <00010002> Tj ET".to_vec(),
        ];
        for object_streams in [false, true] {
            let bytes = compressed_pdf("Quarterly Report", &pages, object_streams);
            assert!(!bytes.windows(5).any(|window| window == b"world"));
            let (title, text) = extract_pdf_text(&bytes);
            assert_eq!(title.as_deref(), Some("Quarterly Report"));
            assert_eq!(text, "Hello world\nSecond line\n\n\u{4f60}\u{597d}");
        }
    }

    #[test]
    fn decompression_bombs_are_rejected_without_losing_other_pages() {
        let mut bomb = b"BT /F1 10 Tf (hidden) Tj ET".to_vec();
        bomb.resize(MAX_STREAM_DECOMPRESSED_BYTES + 1024, b' ');
        let readable = b"BT /F1 10 Tf 72 700 Td (readable) Tj ET".to_vec();
        let bytes = compressed_pdf("Bomb", &[bomb, readable], false);
        assert!(bytes.len() < 256 * 1024);
        let extracted = extract_pdf(&bytes);
        assert_eq!(extracted.text, "readable");
        assert!(extracted.truncated);
    }

    #[test]
    fn total_decompressed_size_is_bounded_across_pages() {
        let page: Vec<u8> = {
            let mut page = b"BT /F1 10 Tf 72 700 Td (page) Tj ET".to_vec();
            page.resize(MAX_STREAM_DECOMPRESSED_BYTES / 2, b' ');
            page
        };
        let extracted = extract_pdf(&compressed_pdf("Many", &vec![page; 12], false));
        assert!(extracted.truncated);
        let readable = extracted.text.matches("page").count();
        let ceiling = MAX_TOTAL_DECOMPRESSED_BYTES / (MAX_STREAM_DECOMPRESSED_BYTES / 2);
        assert!((1..=ceiling).contains(&readable));
    }

    #[test]
    fn damaged_documents_yield_empty_text() {
        let intact = compressed_pdf("Cut", &[b"BT /F1 10 Tf (x) Tj ET".to_vec()], true);
        for bytes in [
            &b"%PDF-1.7\n%\x80\x81\n"[..],
            b"",
            &intact[..intact.len() / 3],
        ] {
            assert_eq!(extract_pdf_text(bytes).1, "");
        }
    }
}
