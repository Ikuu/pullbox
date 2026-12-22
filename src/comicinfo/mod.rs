//! Reading and writing of `ComicInfo.xml`, the metadata format used by ComicRack.
//!
//! Elements are kept in document order. Simple text elements are exposed by
//! name; complex elements (e.g. `<Pages>`) and elements this app doesn't know
//! about are kept verbatim so that saving never loses data.

pub mod fields;

use std::fmt::Write;

use anyhow::{Context, Result};

/// The file name ComicRack stores metadata under inside an archive.
pub const FILE_NAME: &str = "ComicInfo.xml";

/// The text of a ComicInfo.xml file. It should be UTF-8, but some tools write
/// UTF-16, or Latin-1 with a declaration saying so. An error if it's neither,
/// so that text which can't be read properly isn't edited and saved.
pub fn decode(bytes: &[u8]) -> Result<String> {
    let utf16 = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks().0.iter().map(|&pair| unit(pair)).collect();
        String::from_utf16(&units).context("ComicInfo.xml isn't valid UTF-16")
    };
    match bytes {
        [0xFF, 0xFE, text @ ..] => return utf16(text, u16::from_le_bytes),
        [0xFE, 0xFF, text @ ..] => return utf16(text, u16::from_be_bytes),
        _ => {}
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text.to_owned()),
        Err(_) if declares_latin1(bytes) => Ok(bytes.iter().map(|&b| latin1(b)).collect()),
        Err(e) => Err(e).context("ComicInfo.xml isn't valid UTF-8"),
    }
}

/// Like [`decode`], with anything unreadable replaced: for showing a comic
/// in the library, where most of its metadata is better than none.
pub fn decode_lossy(bytes: &[u8]) -> String {
    decode(bytes).unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned())
}

/// Whether the XML declaration names Latin-1, or Windows' version of it.
fn declares_latin1(bytes: &[u8]) -> bool {
    let start = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).to_ascii_lowercase();
    let declaration = start.split("?>").next().unwrap_or_default();
    declaration.starts_with("<?xml") && ["iso-8859-1", "latin1", "latin-1", "windows-1252"].iter().any(|name| declaration.contains(name))
}

/// A Windows-1252 character. That's Latin-1 with punctuation in place of
/// control characters, and what files declaring either usually are.
fn latin1(byte: u8) -> char {
    const PUNCTUATION: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•',
        '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
    ];
    match byte {
        0x80..=0x9F => PUNCTUATION[usize::from(byte - 0x80)],
        _ => char::from(byte),
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Text { tag: String, text: String },
    /// Original XML of an element that has child elements.
    Raw(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComicInfo {
    root: String,
    elements: Vec<(String, Value)>,
}

impl ComicInfo {
    pub fn parse(xml: &str) -> Result<Self> {
        // Some writers emit a BOM, which roxmltree rejects.
        let xml = xml.trim_start_matches('\u{feff}');
        let doc = roxmltree::Document::parse(xml).context("invalid ComicInfo.xml")?;

        let root = opening_tag(&xml[doc.root_element().range()]);
        let elements = doc
            .root_element()
            .children()
            .filter(roxmltree::Node::is_element)
            .map(|node| {
                let tag = opening_tag(&xml[node.range()]);
                let name = tag[1..].split(['>', ' ', '\n', '\r', '\t']).next().unwrap().to_owned();
                let value = if name.contains(':') || node.children().any(|c| c.is_element()) {
                    Value::Raw(xml[node.range()].to_owned())
                } else {
                    let text: String = node.children().filter(|c| c.is_text()).filter_map(|c| c.text()).collect();
                    Value::Text { tag, text: text.trim().to_owned() }
                };
                (name, value)
            })
            .collect();

        Ok(Self { root, elements })
    }

    /// Text of a simple element, if present and non-empty.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.elements.iter().find_map(|(n, v)| match v {
            Value::Text { text, .. } if n == name && !text.is_empty() => Some(text.as_str()),
            _ => None,
        })
    }

    pub fn get_i32(&self, name: &str) -> Option<i32> {
        self.get(name)?.parse().ok()
    }

    /// Sets a simple element. An empty (or whitespace) value removes it.
    pub fn set(&mut self, name: &str, value: &str) {
        let value = value.trim();
        let existing = self.elements.iter().position(|(n, _)| n == name);
        match (existing, value.is_empty()) {
            (Some(i), true) => {
                self.elements.remove(i);
            }
            (Some(i), false) => {
                if let Value::Text { text, .. } = &mut self.elements[i].1 {
                    *text = value.to_owned();
                }
            }
            (None, true) => {}
            (None, false) => self.elements.push((name.to_owned(), Value::Text { tag: format!("<{name}>"), text: value.to_owned() })),
        }
    }

    /// Keeps the metadata in step with pages that were reordered or removed:
    /// page `i` is now what was page `kept[i]`. `<Pages>` entries move with
    /// their pages, and those of removed pages go. If another page is now
    /// first, it becomes the front cover. A PageCount is corrected.
    pub fn remap_pages(&mut self, kept: &[usize]) {
        if self.get("PageCount").is_some() {
            self.set("PageCount", &kept.len().to_string());
        }
        let Some(slot) = self.elements.iter_mut().find(|(name, _)| name == "Pages") else { return };
        let Value::Raw(raw) = &slot.1 else { return };
        // Parse with the original namespace declarations. Edit just Image and
        // Type in the original page markup so extensions survive reordering.
        let wrapped = format!("{}{raw}</ComicInfo>", self.root);
        let Ok(doc) = roxmltree::Document::parse(&wrapped) else { return };
        let Some(list) = doc.root_element().first_element_child() else { return };
        let mut pages = vec![None; kept.len()];
        let mut extra = String::new();
        let moved_cover = kept.first().is_some_and(|&old| old != 0);
        for page in list.children().filter(|n| n.is_element()) {
            let original = &wrapped[page.range()];
            let Some(old) = page.attribute("Image").and_then(|s| s.parse::<usize>().ok())
                .filter(|_| page.has_tag_name("Page") && page.tag_name().namespace() == list.tag_name().namespace())
            else {
                extra.push_str(original);
                continue;
            };
            let Some(new) = kept.iter().position(|&k| k == old) else { continue };
            let mut entry = original.to_owned();
            let offset = page.range().start;
            for attr in page.attributes().rev() {
                let change_type = moved_cover && attr.name() == "Type" && (new == 0 || attr.value() == "FrontCover");
                if attr.namespace().is_none() && (attr.name() == "Image" || change_type) {
                    let start = entry[..attr.range().start - offset].trim_end().len();
                    entry.replace_range(start..attr.range().end - offset, "");
                }
            }
            let cover = if moved_cover && new == 0 { " Type=\"FrontCover\"" } else { "" };
            let end = entry.find([' ', '\t', '\r', '\n', '/', '>']).unwrap();
            entry.insert_str(end, &format!(" Image=\"{new}\"{cover}"));
            pages[new] = Some(entry);
        }
        if moved_cover && pages[0].is_none() {
            pages[0] = Some(r#"<Page Image="0" Type="FrontCover" />"#.into());
        }
        let mut xml = opening_tag(raw);
        for entry in pages.into_iter().flatten() {
            let _ = write!(xml, "\n    {entry}");
        }
        let _ = write!(xml, "{extra}\n  </Pages>");
        slot.1 = Value::Raw(xml);
    }

    /// Serialises to XML: known fields in ComicRack's order, then unknown
    /// simple elements, then complex elements such as `<Pages>`.
    pub fn to_xml(&self) -> String {
        let mut simple: Vec<_> = self.elements.iter().filter_map(|(name, value)| {
            let Value::Text { tag, text } = value else { return None };
            Some((name, tag, text))
        }).collect();
        simple.sort_by_key(|(name, ..)| fields::order_of(name).unwrap_or(usize::MAX));
        let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
        let root = if self.root.is_empty() {
            r#"<ComicInfo xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">"#
        } else {
            &self.root
        };
        let _ = writeln!(xml, "{root}");
        for (name, tag, text) in simple {
            let _ = writeln!(xml, "  {tag}{}</{name}>", escape(text));
        }
        for (_, value) in &self.elements {
            if let Value::Raw(raw) = value {
                let _ = writeln!(xml, "  {raw}");
            }
        }
        xml.push_str("</ComicInfo>\n");
        xml
    }
}

// Preserve namespace declarations and attribute spelling from the parsed XML.
fn opening_tag(raw: &str) -> String {
    let mut quote = None;
    for (i, c) in raw.char_indices() {
        match (quote, c) {
            (Some(q), _) if q == c => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return format!("{}>", raw[..i].trim_end_matches('/')),
            _ => {}
        }
    }
    unreachable!("parsed element has an opening tag")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0"?>
<ComicInfo xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <Series>Saga</Series>
  <Number>12</Number>
  <Year>2013</Year>
  <Summary></Summary>
  <GTIN>123</GTIN>
  <Pages><Page Image="0" Type="FrontCover"/></Pages>
</ComicInfo>"#;

    #[test]
    fn reads_other_text_encodings() {
        let xml = "<ComicInfo><Series>Astérix</Series><Title>L’Odyssée</Title></ComicInfo>";
        let series = |bytes: &[u8]| ComicInfo::parse(&decode(bytes).unwrap()).unwrap().get("Series").map(str::to_owned);
        assert_eq!(series(xml.as_bytes()).as_deref(), Some("Astérix"));
        let le: Vec<u8> = [0xFF, 0xFE].into_iter().chain(xml.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(series(&le).as_deref(), Some("Astérix"));
        let be: Vec<u8> = [0xFE, 0xFF].into_iter().chain(xml.encode_utf16().flat_map(u16::to_be_bytes)).collect();
        assert_eq!(series(&be).as_deref(), Some("Astérix"));

        let latin1 = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><ComicInfo><Title>L\x92Odyss\xe9e</Title></ComicInfo>";
        assert_eq!(ComicInfo::parse(&decode(latin1).unwrap()).unwrap().get("Title"), Some("L’Odyssée"));

        // Nothing says what this is: fine to list, but not to edit and save.
        let unknown = b"<ComicInfo><Series>Ast\xe9rix</Series></ComicInfo>";
        assert!(decode(unknown).is_err());
        assert_eq!(ComicInfo::parse(&decode_lossy(unknown)).unwrap().get("Series"), Some("Ast\u{fffd}rix"));
    }

    #[test]
    fn parses_simple_and_complex_elements() {
        let info = ComicInfo::parse(SAMPLE).unwrap();
        assert_eq!(info.get("Series"), Some("Saga"));
        assert_eq!(info.get_i32("Year"), Some(2013));
        assert_eq!(info.get("Summary"), None);
        assert_eq!(info.get("Pages"), None);
    }

    #[test]
    fn remapping_pages_moves_their_entries_and_the_cover() {
        let mut info = ComicInfo::parse(
            r#"<ComicInfo><PageCount>4</PageCount><Pages>
                <Page Image="0" Type="FrontCover" ImageSize="10" />
                <Page Image="1" Type="Advertisement" />
                <Page Image="2" DoublePage="True" Key="a&amp;b" />
                <Page Image="3" Type="Story" />
            </Pages></ComicInfo>"#,
        )
        .unwrap();
        // Page 2 made the cover, page 1 removed.
        info.remap_pages(&[2, 0, 3]);
        assert_eq!(info.get("PageCount"), Some("3"));
        let xml = info.to_xml();
        assert!(xml.contains(r#"<Page Image="0" Type="FrontCover" DoublePage="True" Key="a&amp;b" />"#), "{xml}");
        assert!(xml.contains(r#"<Page Image="1" ImageSize="10" />"#), "{xml}");
        assert!(xml.contains(r#"<Page Image="2" Type="Story" />"#), "{xml}");
        assert!(!xml.contains("Advertisement"), "{xml}");
        assert!(ComicInfo::parse(&xml).is_ok());
    }

    #[test]
    fn remapping_without_a_page_list_only_fixes_the_count() {
        let mut info = ComicInfo::parse("<ComicInfo><Series>X</Series></ComicInfo>").unwrap();
        info.remap_pages(&[1, 0]);
        assert_eq!(info.get("PageCount"), None, "not added where there wasn't one");
        assert!(!info.to_xml().contains("Pages"));
    }

    #[test]
    fn preserves_page_extensions_and_repeated_field_attributes() {
        let mut info = ComicInfo::parse(r#"<ComicInfo xmlns:e="urn:test"><Custom id="1">a</Custom><Custom id="2">b</Custom><Pages e:key="1"><Page Image="1" e:id="9"><e:Note/></Page></Pages></ComicInfo>"#).unwrap();
        info.remap_pages(&[1]);
        let xml = info.to_xml();
        ComicInfo::parse(&xml).unwrap();
        assert!(xml.contains(r#"<Custom id="1">a</Custom>"#));
        assert!(xml.contains(r#"<Custom id="2">b</Custom>"#));
        assert!(xml.contains(r#"<Page Image="0" Type="FrontCover" e:id="9"><e:Note/></Page>"#));
    }

    #[test]
    fn keeps_extensions_and_attributes() {
        let mut info = ComicInfo::parse(r#"<ComicInfo xmlns:ext="urn:test"><Series label="a>b">A</Series><ext:Custom><ext:Child/></ext:Custom></ComicInfo>"#).unwrap();
        info.set("Series", "B");
        let xml = info.to_xml();
        assert!(xml.contains(r#"<Series label="a>b">B</Series>"#));
        assert_eq!(ComicInfo::parse(&xml).unwrap().get("Series"), Some("B"));
    }

    #[test]
    fn round_trip_keeps_unknown_and_complex_elements() {
        let mut info = ComicInfo::parse(SAMPLE).unwrap();
        info.set("Title", "Chapter <Twelve> & more");
        info.set("Year", "");

        let reparsed = ComicInfo::parse(&info.to_xml()).unwrap();
        assert_eq!(reparsed.get("Title"), Some("Chapter <Twelve> & more"));
        assert_eq!(reparsed.get("Year"), None);
        assert_eq!(reparsed.get("GTIN"), Some("123"));
        assert!(info.to_xml().contains(r#"<Page Image="0" Type="FrontCover"/>"#));

        // Title comes before Series in ComicRack's order.
        let xml = info.to_xml();
        assert!(xml.find("<Title>").unwrap() < xml.find("<Series>").unwrap());
    }
}
