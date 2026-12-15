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

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Text(String),
    /// Original XML of an element that has child elements.
    Raw(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComicInfo {
    root: String,
    tags: std::collections::HashMap<String, String>,
    elements: Vec<(String, Value)>,
}

impl ComicInfo {
    pub fn parse(xml: &str) -> Result<Self> {
        // Some writers emit a BOM, which roxmltree rejects.
        let xml = xml.trim_start_matches('\u{feff}');
        let doc = roxmltree::Document::parse(xml).context("invalid ComicInfo.xml")?;

        let root = opening_tag(&xml[doc.root_element().range()]);
        let mut tags = std::collections::HashMap::new();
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
                    tags.insert(name.clone(), tag);
                    Value::Text(node.text().unwrap_or_default().trim().to_owned())
                };
                (name, value)
            })
            .collect();

        Ok(Self { root, tags, elements })
    }

    /// Text of a simple element, if present and non-empty.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.elements.iter().find_map(|(n, v)| match v {
            Value::Text(text) if n == name && !text.is_empty() => Some(text.as_str()),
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
            (Some(i), false) => self.elements[i].1 = Value::Text(value.to_owned()),
            (None, true) => {}
            (None, false) => self.elements.push((name.to_owned(), Value::Text(value.to_owned()))),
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
        let Ok(doc) = roxmltree::Document::parse(raw) else { return };

        // Attributes other than Image, by each page's new position.
        let mut pages: Vec<Option<Vec<(String, String)>>> = vec![None; kept.len()];
        for page in doc.root_element().children().filter(|n| n.has_tag_name("Page")) {
            let Some(old) = page.attribute("Image").and_then(|i| i.parse::<usize>().ok()) else { continue };
            if let Some(new) = kept.iter().position(|&k| k == old) {
                let attributes = page.attributes().filter(|a| a.name() != "Image");
                pages[new] = Some(attributes.map(|a| (a.name().to_owned(), a.value().to_owned())).collect());
            }
        }

        if kept.first().is_some_and(|&first| first != 0) {
            for attributes in pages.iter_mut().flatten() {
                attributes.retain(|(k, v)| !(k == "Type" && v == "FrontCover"));
            }
            let first = pages[0].get_or_insert_with(Vec::new);
            first.retain(|(k, _)| k != "Type");
            first.insert(0, ("Type".to_owned(), "FrontCover".to_owned()));
        }

        let mut xml = String::from("<Pages>\n");
        for (i, attributes) in pages.iter().enumerate() {
            let Some(attributes) = attributes else { continue };
            let _ = write!(xml, "    <Page Image=\"{i}\"");
            for (name, value) in attributes {
                let _ = write!(xml, " {name}=\"{}\"", escape(value).replace('"', "&quot;"));
            }
            xml.push_str(" />\n");
        }
        xml.push_str("  </Pages>");
        slot.1 = Value::Raw(xml);
    }

    /// Serialises to XML: known fields in ComicRack's order, then unknown
    /// simple elements, then complex elements such as `<Pages>`.
    pub fn to_xml(&self) -> String {
        let mut known: Vec<_> = self
            .elements
            .iter()
            .filter_map(|(name, value)| match value {
                Value::Text(text) => fields::order_of(name).map(|order| (order, name, text)),
                Value::Raw(_) => None,
            })
            .collect();
        known.sort_by_key(|(order, ..)| *order);

        let mut xml = String::from(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
             <ComicInfo xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" \
             xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n",
        );
        if !self.root.is_empty() {
            xml.truncate(xml.find("<ComicInfo").unwrap());
            let _ = writeln!(xml, "{}", self.root);
        }
        for (_, name, text) in known {
            write_text_element(&mut xml, name, text, self.tags.get(name));
        }
        for (name, value) in &self.elements {
            if let Value::Text(text) = value
                && fields::order_of(name).is_none()
            {
                write_text_element(&mut xml, name, text, self.tags.get(name));
            }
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

fn write_text_element(xml: &mut String, name: &str, text: &str, tag: Option<&String>) {
    if let Some(tag) = tag {
        let _ = writeln!(xml, "  {tag}{}</{name}>", escape(text));
    } else if !text.is_empty() {
        let _ = writeln!(xml, "  <{name}>{}</{name}>", escape(text));
    }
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
