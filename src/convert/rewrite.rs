//! Copying a CBZ's entries into a new one with its pages reordered or
//! removed, or without junk files. Entries are copied as they are, without
//! decompressing them.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::archive::{entry_names, is_comicinfo_entry, is_junk_entry, sorted_pages};
use crate::comicinfo::{self, ComicInfo};
use crate::util::natural_cmp;

#[derive(Clone, Debug, Default)]
pub struct Rewrite {
    /// The pages to keep, by entry name, in their new order; the first is
    /// the cover. `None` keeps every page where it is.
    pub pages: Option<Vec<String>>,
    pub remove_junk: bool,
}

/// Writes `path`, rewritten, to `out`. ComicInfo.xml's page list and page
/// count are kept in step.
pub(super) fn write(path: &Path, rewrite: &Rewrite, out: impl Write + Seek) -> Result<()> {
    let mut archive = ZipArchive::new(BufReader::new(File::open(path)?)).context("not a valid zip archive")?;
    let names = entry_names(&archive)?;
    let pages = sorted_pages(names.iter().map(String::as_str));
    let position: HashMap<&str, usize> = pages.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();

    let order = rewrite.pages.as_ref().unwrap_or(&pages);
    let kept = order
        .iter()
        .map(|name| position.get(name.as_str()).copied().with_context(|| format!("{name} isn't a page of this comic")))
        .collect::<Result<Vec<usize>>>()?;
    if kept.is_empty() {
        bail!("a comic needs at least one page");
    }
    if kept.iter().collect::<HashSet<_>>().len() != kept.len() {
        bail!("a page can only be used once");
    }

    // Readers put pages in name order, so moved pages need new names.
    let in_name_order = order.windows(2).all(|w| natural_cmp(&w[0], &w[1]) == Ordering::Less);
    let new_names: Vec<String> = if in_name_order { order.clone() } else { numbered(order) };

    let others: Vec<&String> = names
        .iter()
        .filter(|n| !position.contains_key(n.as_str()) && !is_comicinfo_entry(n))
        .filter(|n| !(rewrite.remove_junk && is_junk_entry(n)))
        .collect();
    if let Some(clash) = new_names.iter().find(|n| others.contains(n)) {
        bail!("can't rename a page to {clash}: there's already a file of that name");
    }

    let mut writer = ZipWriter::new(BufWriter::new(out));
    let index = |archive: &ZipArchive<_>, name: &str| archive.index_for_name(name).with_context(|| format!("{name} is missing"));
    for (old, new) in order.iter().zip(&new_names) {
        let i = index(&archive, old)?;
        writer.raw_copy_file_rename(archive.by_index_raw(i)?, new)?;
    }
    for name in others {
        let i = index(&archive, name)?;
        writer.raw_copy_file(archive.by_index_raw(i)?)?;
    }

    if let Some(name) = names.iter().find(|n| is_comicinfo_entry(n)) {
        let mut xml = Vec::new();
        archive.by_name(name)?.read_to_end(&mut xml)?;
        match comicinfo::decode(&xml).and_then(|xml| ComicInfo::parse(&xml)) {
            Ok(mut info) => {
                info.remap_pages(&kept);
                let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
                writer.start_file(comicinfo::FILE_NAME, options)?;
                let xml = info.to_xml();
                roxmltree::Document::parse(&xml).context("invalid generated ComicInfo.xml")?;
                writer.write_all(xml.as_bytes())?;
            }
            // Kept as it is rather than lost.
            Err(_) => {
                let i = index(&archive, name)?;
                writer.raw_copy_file(archive.by_index_raw(i)?)?;
            }
        }
    }
    writer.finish()?.flush()?;
    Ok(())
}

/// `001.jpg`, `002.avif`, … for pages in this order, keeping their types.
fn numbered(order: &[String]) -> Vec<String> {
    let width = order.len().to_string().len().max(3);
    order
        .iter()
        .enumerate()
        .map(|(i, name)| match Path::new(name).extension() {
            Some(ext) => format!("{:0width$}.{}", i + 1, ext.to_string_lossy()),
            None => format!("{:0width$}", i + 1),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_cbz(path: &Path, entries: &[(&str, &str)]) {
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        for (name, text) in entries {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    /// Every entry, in order, with its contents.
    fn entries(path: &Path) -> Vec<(String, String)> {
        let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
        (0..zip.len())
            .map(|i| {
                let mut entry = zip.by_index(i).unwrap();
                let mut text = String::new();
                entry.read_to_string(&mut text).unwrap();
                (entry.name().unwrap().into_owned(), text)
            })
            .collect()
    }

    fn rewritten(entries_in: &[(&str, &str)], rewrite: &Rewrite) -> Result<Vec<(String, String)>> {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("in.cbz"), dir.path().join("out.cbz"));
        make_cbz(&src, entries_in);
        write(&src, rewrite, &mut File::create(&dst).unwrap())?;
        Ok(entries(&dst))
    }

    const INFO: &str = r#"<ComicInfo><PageCount>3</PageCount><Pages><Page Image="2" Type="Story" /></Pages></ComicInfo>"#;

    #[test]
    fn reordered_pages_are_renumbered() {
        let pages = Some(vec!["p/3.jpg".to_owned(), "p/1.jpg".to_owned()]);
        let out = rewritten(
            &[("p/1.jpg", "one"), ("p/2.jpg", "two"), ("p/3.jpg", "three"), ("ComicInfo.xml", INFO), ("notes.txt", "n")],
            &Rewrite { pages, remove_junk: false },
        )
        .unwrap();
        let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["001.jpg", "002.jpg", "notes.txt", "ComicInfo.xml"]);
        assert_eq!(out[0].1, "three");
        assert_eq!(out[1].1, "one");
        let info = ComicInfo::parse(&out[3].1).unwrap();
        assert_eq!(info.get("PageCount"), Some("2"));
        assert!(out[3].1.contains(r#"<Page Image="0" Type="FrontCover" />"#), "{}", out[3].1);
    }

    #[test]
    fn removing_pages_keeps_the_rest_as_they_are() {
        let pages = Some(vec!["1.jpg".to_owned(), "10.jpg".to_owned()]);
        let out = rewritten(&[("1.jpg", "a"), ("2.jpg", "b"), ("10.jpg", "c")], &Rewrite { pages, remove_junk: false }).unwrap();
        let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["1.jpg", "10.jpg"]);
    }

    #[test]
    fn removes_junk_and_corrects_the_page_count() {
        let out = rewritten(
            &[("1.jpg", "a"), ("Thumbs.db", "x"), ("__MACOSX/._1.jpg", "x"), ("ComicInfo.xml", INFO), ("info.txt", "i")],
            &Rewrite { pages: None, remove_junk: true },
        )
        .unwrap();
        let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["1.jpg", "info.txt", "ComicInfo.xml"]);
        assert_eq!(ComicInfo::parse(&out[2].1).unwrap().get("PageCount"), Some("1"));
    }

    #[test]
    fn refuses_bad_page_lists() {
        let entries = [("1.jpg", "a"), ("2.jpg", "b")];
        let rewrite = |pages: &[&str]| Rewrite { pages: Some(pages.iter().map(|p| p.to_string()).collect()), remove_junk: false };
        assert!(rewritten(&entries, &rewrite(&[])).is_err());
        assert!(rewritten(&entries, &rewrite(&["1.jpg", "1.jpg"])).is_err());
        assert!(rewritten(&entries, &rewrite(&["3.jpg"])).is_err());
    }

    #[test]
    fn keeps_unreadable_comicinfo_as_it_is() {
        let out = rewritten(&[("1.jpg", "a"), ("ComicInfo.xml", "<broken")], &Rewrite::default()).unwrap();
        assert_eq!(out[1], ("ComicInfo.xml".to_owned(), "<broken".to_owned()));
    }
}
