//! Checking comic archives for damage and clutter: archives that can't be
//! read, pages that aren't images, junk files and a wrong page count.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use zip::ZipArchive;

use super::{Format, cbr, cbz, is_comicinfo_entry, is_junk_entry, looks_like_image, sorted_pages};
use crate::comicinfo::{self, ComicInfo};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The archive couldn't be opened at all.
    Unreadable(String),
    /// Part of the archive is damaged; found by a full check.
    Damaged(String),
    NoPages,
    EmptyPage(String),
    /// A page whose contents aren't an image, e.g. a saved error web page.
    NotAnImage(String),
    Junk(Vec<String>),
    /// ComicInfo.xml's PageCount disagrees with the archive.
    WrongPageCount { tagged: u32, actual: u32 },
    BadComicInfo(String),
}

impl Problem {
    pub fn describe(&self) -> String {
        match self {
            Problem::Unreadable(e) => format!("Can't be read: {e}"),
            Problem::Damaged(e) => format!("Damaged: {e}"),
            Problem::NoPages => "Has no pages".to_owned(),
            Problem::EmptyPage(name) => format!("Page {name} is empty"),
            Problem::NotAnImage(name) => format!("Page {name} isn't an image"),
            Problem::Junk(names) => {
                let shown: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
                let more = names.len().saturating_sub(shown.len());
                let more = if more > 0 { format!(" and {more} more") } else { String::new() };
                format!("Junk files: {}{more}", shown.join(", "))
            }
            Problem::WrongPageCount { tagged, actual } => {
                format!("ComicInfo.xml says {tagged} pages, but there are {actual}")
            }
            Problem::BadComicInfo(e) => format!("ComicInfo.xml can't be read: {e}"),
        }
    }

    /// Fixed by rewriting the archive, which only works for CBZ.
    pub fn is_fixable(&self) -> bool {
        matches!(self, Problem::Junk(_) | Problem::WrongPageCount { .. })
    }

    /// Fixed by removing pages in the page editor.
    pub fn is_bad_page(&self) -> bool {
        matches!(self, Problem::EmptyPage(_) | Problem::NotAnImage(_))
    }
}

/// Checks one comic. A full check reads every page in full, which finds
/// damage anywhere in the archive but reads the whole file.
pub fn check(path: &Path, full: bool) -> Vec<Problem> {
    let result = match Format::detect(path) {
        Ok(Format::Cbz) => check_cbz(path, full),
        Ok(Format::Cbr) => check_cbr(path, full),
        Err(e) => Err(format!("{e:#}")),
    };
    result.unwrap_or_else(|e| vec![Problem::Unreadable(e)])
}

fn check_cbz(path: &Path, full: bool) -> Result<Vec<Problem>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut archive = ZipArchive::new(BufReader::new(file)).map_err(|e| e.to_string())?;
    let names: Vec<String> = cbz::entry_names(&archive).map_err(|e| e.to_string())?;
    let pages = sorted_pages(names.iter().map(String::as_str));

    let mut problems = Vec::new();
    for page in &pages {
        let mut entry = match archive.by_name(page) {
            Ok(entry) => entry,
            Err(e) => {
                problems.push(Problem::Damaged(format!("{page}: {e}")));
                continue;
            }
        };
        if entry.size() == 0 {
            problems.push(Problem::EmptyPage(page.clone()));
            continue;
        }
        let mut start = [0u8; 12];
        let mut bytes = Vec::new();
        // Reading an entry to the end also checks its checksum.
        let read = if full {
            entry.read_to_end(&mut bytes).map(|_| bytes.as_slice())
        } else {
            read_up_to(&mut entry, &mut start).map(|n| &start[..n])
        };
        match read {
            Ok(head) if !looks_like_image(head) => problems.push(Problem::NotAnImage(page.clone())),
            Ok(_) => {}
            Err(e) => problems.push(Problem::Damaged(format!("{page}: {e}"))),
        }
    }

    let info = match names.iter().find(|n| is_comicinfo_entry(n)) {
        Some(name) => {
            let mut xml = Vec::new();
            match archive.by_name(name).map_err(std::io::Error::other).and_then(|mut e| e.read_to_end(&mut xml)) {
                Ok(_) => Some(xml),
                Err(e) => {
                    problems.push(Problem::Damaged(format!("{name}: {e}")));
                    None
                }
            }
        }
        None => None,
    };
    common_checks(&mut problems, &names, pages.len(), info.as_deref());
    Ok(problems)
}

fn check_cbr(path: &Path, full: bool) -> Result<Vec<Problem>, String> {
    let names = cbr::list_entries(path).map_err(|e| format!("{e:#}"))?;
    let pages = sorted_pages(names.iter().map(String::as_str));
    let mut problems = Vec::new();
    if full && let Err(e) = cbr::test(path) {
        problems.push(Problem::Damaged(format!("{e:#}")));
    }
    let info = match cbr::read_summary_of(path, &names) {
        Ok((_, xml)) => xml,
        Err(e) => {
            problems.push(Problem::Damaged(format!("{e:#}")));
            None
        }
    };
    common_checks(&mut problems, &names, pages.len(), info.as_deref());
    Ok(problems)
}

/// The checks that only need the archive's listing and ComicInfo.xml.
fn common_checks(problems: &mut Vec<Problem>, names: &[String], page_count: usize, info: Option<&[u8]>) {
    if page_count == 0 {
        problems.push(Problem::NoPages);
    }
    // Folders such as `__MACOSX/` go with the files in them.
    let junk: Vec<String> = names.iter().filter(|n| is_junk_entry(n) && !n.ends_with('/')).cloned().collect();
    if !junk.is_empty() {
        problems.push(Problem::Junk(junk));
    }
    match info.map(|xml| comicinfo::decode(xml).and_then(|xml| ComicInfo::parse(&xml))) {
        Some(Ok(info)) => {
            let actual = u32::try_from(page_count).unwrap_or(u32::MAX);
            if let Some(tagged) = info.get("PageCount").and_then(|v| v.parse::<u32>().ok())
                && tagged != actual
            {
                problems.push(Problem::WrongPageCount { tagged, actual });
            }
        }
        Some(Err(e)) => problems.push(Problem::BadComicInfo(format!("{e:#}"))),
        None => {}
    }
}

/// Fills as much of `buf` as the reader has.
fn read_up_to(reader: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;

    const JPEG: &[u8] = b"\xFF\xD8\xFF\xE0 not really a jpeg";

    fn make_cbz(dir: &Path, entries: &[(&str, &[u8])]) -> std::path::PathBuf {
        let path = dir.join("test.cbz");
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        for (name, bytes) in entries {
            // Stored, like the pages of most comics.
            let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    #[test]
    fn a_tidy_comic_has_no_problems() {
        let dir = tempfile::tempdir().unwrap();
        let info: &[u8] = b"<ComicInfo><PageCount>2</PageCount></ComicInfo>";
        let path = make_cbz(dir.path(), &[("01.jpg", JPEG), ("02.jpg", JPEG), ("ComicInfo.xml", info)]);
        assert_eq!(check(&path, false), vec![]);
        assert_eq!(check(&path, true), vec![]);
    }

    #[test]
    fn finds_bad_pages_junk_and_a_wrong_page_count() {
        let dir = tempfile::tempdir().unwrap();
        let path = make_cbz(
            dir.path(),
            &[
                ("01.jpg", JPEG),
                ("02.jpg", b""),
                ("03.jpg", b"<html>404 Not Found</html>"),
                ("Thumbs.db", b"x"),
                ("__MACOSX/._01.jpg", b"x"),
                ("ComicInfo.xml", b"<ComicInfo><PageCount>5</PageCount></ComicInfo>"),
            ],
        );
        assert_eq!(
            check(&path, false),
            vec![
                Problem::EmptyPage("02.jpg".into()),
                Problem::NotAnImage("03.jpg".into()),
                Problem::Junk(vec!["Thumbs.db".into(), "__MACOSX/._01.jpg".into()]),
                // The resource fork isn't counted as a page.
                Problem::WrongPageCount { tagged: 5, actual: 3 },
            ]
        );
    }

    #[test]
    fn a_full_check_finds_damaged_pages() {
        let dir = tempfile::tempdir().unwrap();
        let path = make_cbz(dir.path(), &[("01.jpg", JPEG)]);
        // Corrupt the stored page's last byte, leaving its checksum stale.
        let mut bytes = std::fs::read(&path).unwrap();
        let at = bytes.windows(JPEG.len()).position(|w| w == JPEG).unwrap() + JPEG.len() - 1;
        bytes[at] ^= 0xFF;
        std::fs::write(&path, bytes).unwrap();

        assert_eq!(check(&path, false), vec![], "a quick check only reads the start of each page");
        assert!(matches!(check(&path, true).as_slice(), [Problem::Damaged(_)]));
    }

    #[test]
    fn unreadable_archives_say_why() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.cbz");
        std::fs::write(&path, b"PK\x03\x04 truncated").unwrap();
        assert!(matches!(check(&path, false).as_slice(), [Problem::Unreadable(_)]));
    }
}
