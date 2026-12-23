//! Read access to comic archives (CBZ and CBR).

mod cbr;
mod cbz;
pub mod health;

use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Result, bail};

use crate::comicinfo::{self, ComicInfo};
use crate::util::{lower_ext, natural_cmp};

/// Archive container format, detected from the file's magic bytes so that
/// mislabelled files (a `.cbr` that is really a zip) are handled correctly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Cbz,
    Cbr,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Format::Cbz => "CBZ",
            Format::Cbr => "CBR",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "CBZ" => Some(Format::Cbz),
            "CBR" => Some(Format::Cbr),
            _ => None,
        }
    }

    pub fn detect(path: &Path) -> Result<Self> {
        let mut magic = [0u8; 4];
        let read = File::open(path)?.read(&mut magic)?;
        Ok(match &magic[..read] {
            b"PK\x03\x04" => Format::Cbz,
            b"Rar!" => Format::Cbr,
            _ if lower_ext(path) == "cbr" => Format::Cbr,
            _ => Format::Cbz,
        })
    }
}

/// File extensions treated as comic archives when scanning.
pub const COMIC_EXTENSIONS: [&str; 4] = ["cbz", "cbr", "zip", "rar"];

const IMAGE_EXTENSIONS: [&str; 10] = [
    "jpg", "jpeg", "png", "gif", "webp", "avif", "bmp", "jxl", "tif", "tiff",
];

pub fn is_comic_file(path: &Path) -> bool {
    COMIC_EXTENSIONS.contains(&lower_ext(path).as_str())
}

/// Image formats AVIF compression re-encodes. GIF, WebP and AVIF are left alone.
const RECOMPRESSIBLE_EXTENSIONS: [&str; 6] = ["jpg", "jpeg", "png", "bmp", "tiff", "tif"];

fn is_image_entry(name: &str) -> bool {
    IMAGE_EXTENSIONS.contains(&lower_ext(Path::new(name)).as_str())
}

/// An image that's one of the comic's pages, rather than junk such as a
/// macOS resource fork.
fn is_page_entry(name: &str) -> bool {
    is_image_entry(name) && !is_junk_entry(name)
}

/// Files that are never part of a comic: operating system leftovers
/// (`Thumbs.db`, `__MACOSX/…`) and release extras (`.nfo`, web links).
pub fn is_junk_entry(name: &str) -> bool {
    let file = name.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_ascii_lowercase();
    name.starts_with("__MACOSX/")
        || name.contains("/__MACOSX/")
        || file.starts_with("._")
        || ["thumbs.db", ".ds_store", "desktop.ini"].contains(&file.as_str())
        || ["url", "lnk", "webloc", "nfo", "sfv"].contains(&lower_ext(Path::new(&file)).as_str())
}

/// The comic's pages in reading order: natural order (`2.jpg` before `10.jpg`).
pub(crate) fn sorted_pages<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut pages: Vec<String> = names.into_iter().filter(|n| is_page_entry(n)).map(str::to_owned).collect();
    pages.sort_by(|a, b| natural_cmp(a, b));
    pages
}

/// Whether `bytes` start like an image file in one of the formats pages use.
fn looks_like_image(bytes: &[u8]) -> bool {
    let starts = |magic: &[u8]| bytes.starts_with(magic);
    starts(b"\xFF\xD8\xFF")
        || starts(b"\x89PNG")
        || starts(b"GIF8")
        || starts(b"BM")
        || starts(b"II*\0")
        || starts(b"MM\0*")
        || starts(b"\xFF\x0A")
        || starts(b"\0\0\0\x0CJXL ")
        || (starts(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
        // AVIF, and HEIF in general: an ISO media file.
        || bytes.get(4..8) == Some(b"ftyp")
}

/// Whether AVIF compression would re-encode this image.
pub fn is_recompressible(path: impl AsRef<Path>) -> bool {
    RECOMPRESSIBLE_EXTENSIONS.contains(&lower_ext(path.as_ref()).as_str())
}

/// Image counts for an archive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Pages {
    total: u32,
    /// Pages AVIF compression would still re-encode.
    recompressible: u32,
}

impl Pages {
    fn count<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut pages = Self::default();
        for name in names.into_iter().filter(|n| is_page_entry(n)) {
            pages.total += 1;
            pages.recompressible += u32::from(is_recompressible(name));
        }
        pages
    }
}

/// The cover page: the first page in natural order.
fn cover_entry<'a>(names: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    names.filter(|name| is_page_entry(name)).min_by(|a, b| natural_cmp(a, b))
}

/// True when an archive entry is the ComicInfo.xml metadata file.
pub(crate) fn is_comicinfo_entry(name: &str) -> bool {
    name.eq_ignore_ascii_case(comicinfo::FILE_NAME)
}

/// What the library needs to know about an archive.
#[derive(Debug)]
pub struct Summary {
    pub format: Format,
    pub page_count: u32,
    /// Pages AVIF compression would still re-encode (JPEG, PNG, …).
    pub recompressible_pages: u32,
    pub comic_info: Option<ComicInfo>,
}

pub fn read_summary(path: &Path) -> Result<Summary> {
    let (format, pages, xml) = read_raw(path)?;
    // A malformed ComicInfo.xml shouldn't stop the comic from being listed.
    let comic_info = xml.and_then(|xml| ComicInfo::parse(&comicinfo::decode_lossy(&xml)).ok());
    Ok(Summary {
        format,
        page_count: pages.total,
        recompressible_pages: pages.recompressible,
        comic_info,
    })
}

/// Reads the full metadata for editing. A comic without a ComicInfo.xml yields
/// an empty `ComicInfo`; a malformed one is an error, so it isn't overwritten.
pub fn read_comic_info(path: &Path) -> Result<ComicInfo> {
    let (_, _, xml) = read_raw(path)?;
    Ok(match xml {
        Some(xml) => ComicInfo::parse(&comicinfo::decode(&xml)?)?,
        None => ComicInfo::default(),
    })
}

/// Replaces the archive's ComicInfo.xml. Only CBZ archives can be written.
/// `progress` is told how much is done, from 0 to 1.
pub fn write_comic_info(path: &Path, info: &ComicInfo, progress: &dyn Fn(f32)) -> Result<()> {
    match Format::detect(path)? {
        Format::Cbz => cbz::write_comic_info(path, &info.to_xml(), progress),
        Format::Cbr => bail!("CBR archives are read-only; convert to CBZ first"),
    }
}

/// Raw bytes of the cover image, or `None` if the archive has no images.
pub fn read_cover(path: &Path) -> Result<Option<Vec<u8>>> {
    match Format::detect(path)? {
        Format::Cbz => cbz::read_cover(path),
        Format::Cbr => cbr::read_cover(path),
    }
}

/// Extracts every entry of the archive into `dest`. `progress` is told how
/// much is done, from 0 to 1.
pub fn extract_all(path: &Path, dest: &Path, progress: &dyn Fn(f32)) -> Result<()> {
    match Format::detect(path)? {
        Format::Cbz => cbz::extract_all(path, dest, progress),
        Format::Cbr => cbr::extract_all(path, dest, progress),
    }
}

pub(crate) use cbz::entry_names;
pub use cbz::{Reader as CbzReader, pack_directory};

/// The names of a CBZ's pages, in reading order.
pub fn page_names(path: &Path) -> Result<Vec<String>> {
    match Format::detect(path)? {
        Format::Cbz => cbz::page_names(path),
        Format::Cbr => bail!("CBR archives are read-only; convert to CBZ first"),
    }
}

/// Format, image counts and raw ComicInfo.xml.
fn read_raw(path: &Path) -> Result<(Format, Pages, Option<Vec<u8>>)> {
    let format = Format::detect(path)?;
    let (pages, xml) = match format {
        Format::Cbz => cbz::read_summary(path)?,
        Format::Cbr => cbr::read_summary(path)?,
    };
    Ok((format, pages, xml))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn every_page_compression_handles_counts_as_a_page() {
        for extension in RECOMPRESSIBLE_EXTENSIONS {
            assert!(IMAGE_EXTENSIONS.contains(&extension), "{extension}");
        }
    }

    #[test]
    fn lists_a_comic_whose_metadata_is_not_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.cbz");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, contents) in [("1.jpg", &b"page"[..]), ("ComicInfo.xml", b"<ComicInfo><Series>Ast\xe9rix</Series></ComicInfo>")] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(contents).unwrap();
        }
        zip.finish().unwrap();
        let summary = read_summary(&path).unwrap();
        assert_eq!(summary.page_count, 1);
        assert!(summary.comic_info.unwrap().get("Series").unwrap().starts_with("Ast"));
        assert!(read_comic_info(&path).is_err(), "saving it would lose the é");
    }
}
